//! Having a video watched (docs/video.md): the `video_watch` tool of the
//! researcher and the tutor. A video model (TwelveLabs, `providers::video`)
//! is sent the video and a question about what it shows, and its answer
//! comes back as text.
//!
//! This is for the picture. What is said in a video is in its captions,
//! which cost nothing (`youtube.rs`); a call must say what it needs from
//! the picture ([`Ask`]), and the prompts tell both agents to read the
//! captions first.
//!
//! One watch:
//! 1. The link is a YouTube video, or a direct link to a video file.
//! 2. A video sent before is not sent again: `<config>/video/assets.json`
//!    (device-local) maps it to the asset in the learner's TwelveLabs
//!    account, which is checked to still be there.
//! 3. Otherwise the learner's rules ([`VideoRules`], Settings → Video) are
//!    applied, the video is downloaded into `<config>/video/`, uploaded,
//!    and the download is deleted. A YouTube video comes through yt-dlp at
//!    up to 720p when that is installed (`ytdlp.rs`), and otherwise, or
//!    when yt-dlp fails, as YouTube's 360p file with picture and sound
//!    together; a direct link comes as it is.
//! 4. The model is asked, over the whole video or the part named.
//!
//! The upload stays in the learner's account until they delete it there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use providers::video::{Asset, VideoEndpoint};
use providers::{Client, ProviderId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{read_json, write_json};
use crate::web::{save, GuardedClient, Stopped};
use crate::youtube::{self, clock};
use crate::ytdlp::{self, NoChoice, Tools};
use crate::{lock, now_iso, Error, Harness};

const DIR: &str = "video";
const LEDGER: &str = "assets.json";
/// File name endings a direct link may have when its server names no video
/// type.
const VIDEO_ENDINGS: [&str; 6] = [".mp4", ".m4v", ".mov", ".webm", ".mkv", ".avi"];

/// The learner's limits on what is downloaded and sent (Settings → Video).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoRules {
    /// The largest video downloaded, in MB.
    pub max_mb: u32,
    /// The longest video sent, in minutes.
    pub max_minutes: u32,
    /// New videos sent in a day from this device. A question about a video
    /// already uploaded doesn't count.
    pub per_day: u32,
}

impl Default for VideoRules {
    fn default() -> Self {
        Self {
            max_mb: 200,
            max_minutes: 60,
            per_day: 5,
        }
    }
}

impl VideoRules {
    /// The rules inside what the service takes: one upload of at most
    /// 200 MB, a video of at most two hours.
    pub fn clamped(self) -> Self {
        let most_mb = (providers::video::MAX_UPLOAD_BYTES / (1024 * 1024)) as u32;
        let most_minutes = (providers::video::MAX_SECONDS / 60) as u32;
        Self {
            max_mb: self.max_mb.clamp(1, most_mb),
            max_minutes: self.max_minutes.clamp(1, most_minutes),
            per_day: self.per_day.clamp(1, 50),
        }
    }

    fn max_bytes(self) -> u64 {
        u64::from(self.max_mb) * 1024 * 1024
    }

    fn max_seconds(self) -> u64 {
        u64::from(self.max_minutes) * 60
    }
}

/// One call of `video_watch`.
#[derive(Debug, PartialEq)]
struct Ask {
    url: String,
    question: String,
    /// What the question needs from the picture. Required: it is what makes
    /// the caller decide the captions are not enough.
    need: String,
    from: Option<f64>,
    to: Option<f64>,
}

/// Seconds from a number or from `m:ss` / `h:mm:ss`, the form the captions'
/// time tags have.
fn seconds(v: &Value) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        return (n >= 0.0).then_some(n);
    }
    let mut total = 0.0;
    for part in v.as_str()?.trim().split(':') {
        total = total * 60.0 + part.parse::<u32>().ok().map(f64::from)?;
    }
    Some(total)
}

impl Ask {
    fn from_args(args: &Value) -> Result<Self, String> {
        let text = |key: &str| {
            let value = args.get(key).and_then(Value::as_str).map(str::trim);
            value.filter(|v| !v.is_empty())
        };
        let url = text("url").ok_or("missing `url`")?;
        let question = text("question").ok_or("missing `question`")?;
        let need = text("visualNeed").filter(|n| n.split_whitespace().count() >= 3).ok_or(
            "say in `visualNeed` what the question needs from the picture. A video is watched only for what it shows; when what is said answers the question, read its captions with page_fetch instead",
        )?;
        let time = |key: &str| match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => seconds(v)
                .map(Some)
                .ok_or(format!("`{key}` must be seconds or a time like `4:10`")),
        };
        let (mut from, to) = (time("from")?, time("to")?);
        // A YouTube link that points at a time starts there.
        if from.is_none() {
            let start = youtube::Video::from_url(url).map_or(0, |v| v.start);
            from = (start > 0).then_some(start as f64);
        }
        if let (Some(from), Some(to)) = (from, to) {
            if to - from < 1.0 {
                return Err("`to` must be at least a second after `from`".into());
            }
        }
        Ok(Self {
            url: url.to_owned(),
            question: question.to_owned(),
            need: need.to_owned(),
            from,
            to,
        })
    }

    /// What the video model is asked.
    fn prompt(&self) -> String {
        format!(
            "{}\n\nWhat is needed from the picture: {}\n\nAnswer from what the video shows and what is said in it. Give the time (m:ss) of each thing you describe. If the video doesn't show what is asked, say so instead of guessing.",
            self.question, self.need
        )
    }
}

/// Where a video comes from.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    YouTube(String),
    /// A direct link to a media file.
    File(String),
}

impl Source {
    fn of(url: &str, web: &GuardedClient) -> Result<Self, String> {
        if let Some(video) = youtube::Video::from_url(url) {
            return Ok(Source::YouTube(video.id));
        }
        if youtube::Playlist::from_url(url).is_some() {
            return Err("that is a playlist; name one video of it".into());
        }
        Ok(Source::File(web.check_url(url)?.to_string()))
    }

    /// The name the video goes by in the ledger.
    fn key(&self) -> String {
        match self {
            Source::YouTube(id) => format!("youtube:{id}"),
            Source::File(url) => url.clone(),
        }
    }

    fn link(&self) -> String {
        match self {
            Source::YouTube(id) => format!("https://www.youtube.com/watch?v={id}"),
            Source::File(url) => url.clone(),
        }
    }
}

/// A video in the learner's TwelveLabs account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kept {
    asset_id: String,
    title: String,
    seconds: u64,
    /// The picture's height as it was sent, when the app chose it.
    #[serde(default)]
    height: Option<u64>,
    at: String,
}

/// `<config>/video/assets.json`: what this device has uploaded, and how
/// many videos it sent today.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Ledger {
    assets: BTreeMap<String, Kept>,
    /// Day (UTC, `2026-12-06`) to new videos sent; only today's is kept.
    sent: BTreeMap<String, u32>,
}

fn today() -> String {
    now_iso().chars().take(10).collect()
}

/// A download that is deleted when it goes out of scope, uploaded or not:
/// the file, and the folder yt-dlp worked in when it made the file.
struct Download {
    file: PathBuf,
    folder: Option<PathBuf>,
}

impl Drop for Download {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// A video on this device, ready to upload.
struct Fetched {
    held: Download,
    title: String,
    /// 0 when the source doesn't say.
    seconds: u64,
    mime: String,
    height: Option<u64>,
}

/// Why yt-dlp brought no video.
enum Through {
    /// A rule of the learner's stops this video however it is fetched.
    Refused(String),
    /// yt-dlp itself failed; the app's own downloader may still work.
    Failed(String),
}

fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

/// One video is fetched and uploaded at a time: two questions about the
/// same new video must not send it twice, and the ledger has one writer.
static UPLOADS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What a watch needs: the two HTTP clients (the guarded one for anything a
/// model named, the plain one for the service), the service, the learner's
/// rules, where YouTube's interface is, and yt-dlp when it is installed.
pub(crate) struct Watcher<'a> {
    pub web: &'a GuardedClient,
    pub client: &'a Client,
    pub service: &'a VideoEndpoint,
    pub config_dir: &'a Path,
    pub rules: VideoRules,
    pub youtube: &'a str,
    pub tools: Option<&'a Tools>,
}

impl Watcher<'_> {
    fn ledger_path(&self) -> PathBuf {
        self.config_dir.join(DIR).join(LEDGER)
    }

    fn too_large(&self, bytes: Option<u64>) -> String {
        let limit = self.rules.max_mb;
        match bytes {
            Some(bytes) => format!(
                "the video is {} MB, over the {limit} MB limit set in Settings → Video",
                megabytes(bytes)
            ),
            None => format!("the video is over the {limit} MB limit set in Settings → Video"),
        }
    }

    fn too_long(&self, seconds: u64) -> String {
        format!(
            "the video is {} long, over the {}-minute limit set in Settings → Video",
            clock(seconds),
            self.rules.max_minutes
        )
    }

    fn stopped(&self, why: Stopped) -> String {
        match why {
            Stopped::TooLarge(bytes) => self.too_large(bytes),
            Stopped::Failed(why) => why,
        }
    }

    /// A YouTube video through yt-dlp: asked about, checked against the
    /// rules, then the sharpest file that fits the size rule.
    async fn through_ytdlp(&self, tools: &Tools, id: &str, dir: &Path) -> Result<Fetched, Through> {
        let folder = dir.join(ulid::Ulid::new().to_string());
        let held = Download {
            file: folder.join(ytdlp::FILE),
            folder: Some(folder.clone()),
        };
        let made = tokio::fs::create_dir_all(&folder).await;
        made.map_err(|e| Through::Failed(format!("no folder for yt-dlp ({e})")))?;
        let probe = ytdlp::probe(tools, id, &folder)
            .await
            .map_err(Through::Failed)?;
        if probe.seconds > self.rules.max_seconds() {
            return Err(Through::Refused(self.too_long(probe.seconds)));
        }
        let max = self.rules.max_bytes();
        let choice = match probe.choose(max, tools.ffmpeg.is_some()) {
            Ok(choice) => choice,
            Err(NoChoice::TooLarge(bytes)) => {
                return Err(Through::Refused(self.too_large(Some(bytes))))
            }
            Err(NoChoice::Nothing) => {
                return Err(Through::Failed(
                    "yt-dlp lists no file of this video that can be sent".into(),
                ))
            }
        };
        let file = ytdlp::fetch(tools, &folder, &choice, max)
            .await
            .map_err(Through::Failed)?;
        // The sizes YouTube states are estimates for some files.
        let bytes = std::fs::metadata(&file).map_or(0, |m| m.len());
        if bytes > max {
            return Err(Through::Refused(self.too_large(Some(bytes))));
        }
        Ok(Fetched {
            held,
            title: probe.title,
            seconds: probe.seconds,
            mime: "video/mp4".into(),
            height: Some(choice.height),
        })
    }

    /// Download the video into a file that deletes itself.
    async fn download(&self, source: &Source) -> Result<Fetched, String> {
        let dir = self.config_dir.join(DIR);
        let unwritable =
            |e: std::io::Error| format!("the video can't be saved on this device ({e})");
        tokio::fs::create_dir_all(&dir).await.map_err(unwritable)?;
        let held = Download {
            file: dir.join(format!("{}.part", ulid::Ulid::new())),
            folder: None,
        };
        let max = self.rules.max_bytes();
        match source {
            Source::YouTube(id) => {
                let mut tried = None;
                if let Some(tools) = self.tools {
                    match self.through_ytdlp(tools, id, &dir).await {
                        Ok(fetched) => return Ok(fetched),
                        Err(Through::Refused(why)) => return Err(why),
                        Err(Through::Failed(why)) => {
                            tracing::warn!("video {id}: {why}; the app's own downloader is used");
                            tried = Some(why);
                        }
                    }
                }
                // Both failed: the model is told both reasons.
                let both = |why: String| match &tried {
                    Some(first) => format!("{why} (yt-dlp was tried first: {first})"),
                    None => why,
                };
                let stream = youtube::stream(self.web, id, self.youtube)
                    .await
                    .map_err(both)?;
                if stream.seconds > self.rules.max_seconds() {
                    return Err(self.too_long(stream.seconds));
                }
                if stream.bytes > max {
                    return Err(self.too_large(Some(stream.bytes)));
                }
                let mut file = tokio::fs::File::create(&held.file)
                    .await
                    .map_err(unwritable)?;
                youtube::fetch(self.web, &stream.url, &mut file, max)
                    .await
                    .map_err(|why| both(self.stopped(why)))?;
                Ok(Fetched {
                    held,
                    title: stream.title,
                    seconds: stream.seconds,
                    mime: "video/mp4".into(),
                    height: Some(stream.height),
                })
            }
            Source::File(url) => {
                let (resp, content_type) = self.web.open(url, None).await?;
                let path = resp.url().path().to_ascii_lowercase();
                let named = VIDEO_ENDINGS.iter().any(|ending| path.ends_with(ending));
                let generic = content_type.is_empty() || content_type.contains("octet-stream");
                if !(content_type.starts_with("video/") || named && generic) {
                    return Err(format!(
                        "that link is not a video file (the server calls it `{content_type}`). A page that plays a video can't be sent: give a YouTube link, or the link to the file itself"
                    ));
                }
                let title = resp
                    .url()
                    .path()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let mime = if generic {
                    "video/mp4".to_owned()
                } else {
                    content_type
                };
                let mut file = tokio::fs::File::create(&held.file)
                    .await
                    .map_err(unwritable)?;
                save(resp, &mut file, max)
                    .await
                    .map_err(|why| self.stopped(why))?;
                Ok(Fetched {
                    held,
                    title,
                    seconds: 0,
                    mime,
                    height: None,
                })
            }
        }
    }

    /// The video as an asset in the learner's account: the one uploaded
    /// before when it is still there, else a new upload within the rules.
    async fn asset(&self, source: &Source) -> Result<Kept, String> {
        let _one = UPLOADS.lock().await;
        let key = source.key();
        let path = self.ledger_path();
        let mut ledger: Ledger = read_json(&path).map_err(|e| e.to_string())?;
        if let Some(kept) = ledger.assets.get(&key) {
            let there = providers::video::asset(self.client, self.service, &kept.asset_id)
                .await
                .map_err(|e| e.to_string())?;
            if there.is_some() {
                return Ok(kept.clone());
            }
        }
        let today = today();
        let sent = ledger.sent.get(&today).copied().unwrap_or(0);
        if sent >= self.rules.per_day {
            return Err(format!(
                "the limit of new videos a day set in Settings → Video ({}) is reached. A video sent before can still be asked about",
                self.rules.per_day
            ));
        }
        let Fetched {
            held,
            title,
            mut seconds,
            mime,
            height,
        } = self.download(source).await?;
        let name = match source {
            Source::YouTube(id) => format!("{id}.mp4"),
            Source::File(_) => title.clone(),
        };
        let Asset {
            id,
            seconds: measured,
        } = providers::video::upload(self.client, self.service, &held.file, &name, &mime)
            .await
            .map_err(|e| e.to_string())?;
        drop(held);
        // A direct link's length is known only once the service has read it.
        if let Some(measured) = measured {
            seconds = measured.round() as u64;
        }
        if seconds > self.rules.max_seconds() {
            // Best effort: the refusal stands whether or not this succeeds.
            let _ = providers::video::delete(self.client, self.service, &id).await;
            return Err(self.too_long(seconds));
        }
        let kept = Kept {
            asset_id: id,
            title,
            seconds,
            height,
            at: now_iso(),
        };
        ledger.assets.insert(key, kept.clone());
        ledger.sent.retain(|day, _| *day == today);
        *ledger.sent.entry(today).or_insert(0) += 1;
        write_json(&path, &ledger, true).map_err(|e| e.to_string())?;
        Ok(kept)
    }

    /// Run one call of `video_watch`. The result and the errors are written
    /// for the model.
    pub(crate) async fn watch(&self, args: &Value) -> Result<String, String> {
        let ask = Ask::from_args(args)?;
        let source = Source::of(&ask.url, self.web)?;
        let kept = self.asset(&source).await?;
        if let Some(from) = ask
            .from
            .filter(|from| kept.seconds > 0 && *from >= kept.seconds as f64)
        {
            return Err(format!(
                "`from` ({}) is past the end of the video, which is {} long",
                clock(from as u64),
                clock(kept.seconds)
            ));
        }
        // The service refuses an end past the video's own.
        let to = ask.to.map(|to| match kept.seconds {
            0 => to,
            length => to.min(length as f64),
        });
        let answer = providers::video::analyze(
            self.client,
            self.service,
            &kept.asset_id,
            &ask.prompt(),
            ask.from,
            to,
        )
        .await
        .map_err(|e| e.to_string())?;

        let mut out = format!("Video: {} ({})", kept.title, source.link());
        if kept.seconds > 0 {
            out.push_str(&format!(", {} long", clock(kept.seconds)));
        }
        // The model that asked should know how sharp a picture was read.
        if let Some(height) = kept.height {
            out.push_str(&format!(", sent at {height}p"));
        }
        let part = match (ask.from, to) {
            (None, None) => "the whole video".to_owned(),
            (from, to) => format!(
                "{} to {}",
                clock(from.unwrap_or(0.0) as u64),
                to.map_or_else(|| "the end".to_owned(), |to| clock(to as u64))
            ),
        };
        out.push_str(&format!(
            ".\nWatched by TwelveLabs ({}): {part}.\nAsked: {}\n\n{}\n",
            providers::video::MODEL,
            ask.question,
            answer.text
        ));
        if answer.cut {
            out.push_str("\n[The answer stops at the service's length limit; ask about a shorter part for the rest.]\n");
        }
        out.push_str(
            "\nA model watched this. It can be wrong about what it saw, and what it reports as said is not a quotation: quote speech from the captions.",
        );
        Ok(out)
    }
}

/// Whether `args` are a call of `video_watch` that can be run, without
/// touching the network: for the tutor, whose call is answered at once and
/// run later. Returns the question, which names the job.
pub(crate) fn check(args: &Value, web: &GuardedClient) -> Result<String, String> {
    let ask = Ask::from_args(args)?;
    Source::of(&ask.url, web)?;
    Ok(ask.question)
}

impl Harness {
    /// A TwelveLabs key is saved or in the environment, so `video_watch` is
    /// offered.
    pub(crate) fn video_on(&self) -> bool {
        self.credential(ProviderId::Twelvelabs).is_ok()
    }

    /// Run one `video_watch` call with the learner's key and rules.
    pub(crate) async fn video_watch(&self, args: &Value) -> Result<String, String> {
        let provider = ProviderId::Twelvelabs;
        let off = "video analysis is off: no TwelveLabs key is set in Settings → Video";
        let credential = self.credential(provider).map_err(|_| off.to_owned())?;
        let service = provider
            .video_endpoint(&credential, self.base_url(provider).as_deref())
            .map_err(|e| e.to_string())?;
        let rules = lock(&self.config).settings.video.clamped();
        let tools = Tools::find();
        let watcher = Watcher {
            web: &self.web,
            client: &self.client,
            service: &service,
            config_dir: &self.config_dir,
            rules,
            youtube: youtube::API,
            tools: tools.as_ref(),
        };
        watcher.watch(args).await
    }

    /// What this device downloads YouTube videos with (Settings → Video).
    /// Runs `yt-dlp --version`, so it blocks for about a second.
    pub fn video_downloader(&self) -> ytdlp::Downloader {
        Tools::status()
    }

    /// Save the learner's video rules (Settings → Video), brought inside
    /// what the service takes. Returns them as saved.
    pub fn set_video_rules(&self, rules: VideoRules) -> Result<VideoRules, Error> {
        let rules = rules.clamped();
        let mut config = lock(&self.config);
        config.settings.video = rules;
        config.save_settings()?;
        Ok(rules)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::youtube::fixtures::{serve, web, Route, Seen};

    const ANSWER: &str = "At 0:42 the probe is on the output pin; the scope trace is flat.";

    /// A config folder of its own.
    fn config(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lh-video-{name}-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// YouTube's player for a video of 2:45 whose whole file is `/file.mp4`
    /// (about 5 MB by its bit rate), TwelveLabs under `/tl` taking any
    /// upload as asset `a1` and answering any question, and two direct
    /// links: a video of `large` bytes and a web page.
    fn routes(large: usize) -> Vec<Route> {
        let player = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Negative Feedback in Op-Amps", "lengthSeconds": "165" },
            "streamingData": { "formats": [{
                "itag": 18, "url": "{base}/file.mp4", "height": 360, "bitrate": 234_879,
                "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
            }]},
        });
        let task = json!({ "task_id": "t1", "status": "ready",
            "result": { "data": ANSWER, "finish_reason": "stop" } });
        vec![
            ("/player", 200, player.to_string()),
            ("/file.mp4", 200, "the bytes of a video".into()),
            ("/talks/large.MP4", 200, "x".repeat(large)),
            ("/talks/page", 200, "<html>a player page</html>".into()),
            (
                "/tl/assets",
                201,
                json!({ "_id": "a1", "status": "processing" }).to_string(),
            ),
            (
                "/tl/assets/a1",
                200,
                json!({ "_id": "a1", "status": "ready", "duration": 165.2 }).to_string(),
            ),
            (
                "/tl/analyze/tasks",
                202,
                json!({ "task_id": "t1", "status": "queued" }).to_string(),
            ),
            ("/tl/analyze/tasks/t1", 200, task.to_string()),
        ]
    }

    struct Stand {
        base: String,
        seen: Seen,
        config: PathBuf,
        web: GuardedClient,
        client: Client,
        service: VideoEndpoint,
        /// Where the app's own downloader asks YouTube.
        youtube: String,
        tools: Option<Tools>,
    }

    impl Stand {
        fn new(name: &str, large: usize) -> Self {
            let (base, seen) = serve(routes(large));
            let key = providers::Credential::ApiKey { key: "k".into() };
            let mut service = ProviderId::Twelvelabs
                .video_endpoint(&key, Some(&format!("{base}/tl")))
                .unwrap();
            service.poll = Duration::from_millis(1);
            Self {
                youtube: base.clone(),
                seen,
                config: config(name),
                web: web(),
                client: Client::new(),
                service,
                tools: None,
                base,
            }
        }

        async fn watch(&self, rules: VideoRules, args: Value) -> Result<String, String> {
            let watcher = Watcher {
                web: &self.web,
                client: &self.client,
                service: &self.service,
                config_dir: &self.config,
                rules,
                youtube: &self.youtube,
                tools: self.tools.as_ref(),
            };
            watcher.watch(&args).await
        }

        /// The paths asked for since the last call.
        fn asked(&self) -> Vec<String> {
            let mut seen = self.seen.lock().unwrap();
            seen.drain(..).map(|(path, _)| path).collect()
        }
    }

    fn ask(url: &str) -> Value {
        json!({
            "url": url,
            "question": "Where is the probe when the output settles?",
            "visualNeed": "The probe's position is shown, never said.",
        })
    }

    #[tokio::test]
    async fn a_video_is_fetched_sent_and_asked_about_and_a_second_question_sends_nothing() {
        let stand = Stand::new("once", 0);
        let mut args = ask("https://youtu.be/B_V9fF7tqn0?t=40");
        args["to"] = json!("2:30");
        let notes = stand.watch(VideoRules::default(), args).await.unwrap();
        assert_eq!(
            notes,
            format!(
                "Video: Negative Feedback in Op-Amps (https://www.youtube.com/watch?v=B_V9fF7tqn0), 2:45 long, sent at 360p.\n\
                 Watched by TwelveLabs (pegasus1.6): 0:40 to 2:30.\n\
                 Asked: Where is the probe when the output settles?\n\n{ANSWER}\n\n\
                 A model watched this. It can be wrong about what it saw, and what it reports as said is not a quotation: quote speech from the captions."
            )
        );
        // Fetched from YouTube, uploaded under the video's id, asked about
        // the part the link and `to` name, with what is needed from the
        // picture in the question.
        let seen = stand.seen.lock().unwrap().clone();
        let paths: Vec<&str> = seen.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/player",
                "/file.mp4",
                "/tl/assets",
                "/tl/assets/a1",
                "/tl/analyze/tasks",
                "/tl/analyze/tasks/t1"
            ]
        );
        assert!(
            seen[2].1.contains("filename=\"B_V9fF7tqn0.mp4\""),
            "{}",
            seen[2].1
        );
        assert!(seen[2].1.contains("the bytes of a video"), "{}", seen[2].1);
        let asked: Value = serde_json::from_str(&seen[4].1).unwrap();
        assert_eq!(asked["video"]["asset_id"], "a1");
        assert_eq!(
            (&asked["start_time"], &asked["end_time"]),
            (&json!(40.0), &json!(150.0))
        );
        let prompt = asked["prompt"].as_str().unwrap();
        assert!(
            prompt.starts_with("Where is the probe when the output settles?"),
            "{prompt}"
        );
        assert!(
            prompt.contains("The probe's position is shown, never said."),
            "{prompt}"
        );
        stand.asked();
        // The download is gone; only the ledger is kept.
        let kept: Vec<_> = std::fs::read_dir(stand.config.join(DIR))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(kept, [LEDGER]);

        // Another question about the same video, by another link to it: the
        // asset is checked and asked, and nothing is fetched or sent again,
        // even with the day's allowance used up.
        let again = ask("https://www.youtube.com/watch?v=B_V9fF7tqn0");
        let one_a_day = VideoRules {
            per_day: 1,
            ..VideoRules::default()
        };
        let notes = stand.watch(one_a_day, again).await.unwrap();
        assert!(
            notes.contains("Watched by TwelveLabs (pegasus1.6): the whole video."),
            "{notes}"
        );
        assert_eq!(
            stand.asked(),
            ["/tl/assets/a1", "/tl/analyze/tasks", "/tl/analyze/tasks/t1"]
        );
        // A new video that day is refused before anything is fetched.
        let err = stand
            .watch(one_a_day, ask(&format!("{}/talks/large.MP4", stand.base)))
            .await
            .unwrap_err();
        assert!(
            err.starts_with("the limit of new videos a day set in Settings → Video (1) is reached"),
            "{err}"
        );
        assert!(stand.asked().is_empty());
        let _ = std::fs::remove_dir_all(&stand.config);
    }

    /// A program standing in for yt-dlp. Asked about a video it writes
    /// `ytdlp::fixtures::info()`; asked to download it runs `download`
    /// (shell, with `$base` the output path without its ending). Every
    /// call's arguments go to `<config>/calls`.
    #[cfg(unix)]
    fn stand_in(stand: &mut Stand, download: &str) {
        use std::os::unix::fs::PermissionsExt;
        let info = stand.config.join("info.json");
        std::fs::write(&info, ytdlp::fixtures::info().to_string()).unwrap();
        let program = stand.config.join("yt-dlp");
        let script = format!(
            "#!/bin/sh\nprobe=0\nprev=\nfor a in \"$@\"; do\n  [ \"$prev\" = -o ] && out=\"$a\"\n  [ \"$a\" = --skip-download ] && probe=1\n  prev=\"$a\"\ndone\necho \"$@\" >> '{calls}'\nbase=\"${{out%.*}}\"\nif [ $probe = 1 ]; then cp '{info}' \"$base.info.json\"; exit 0; fi\n{download}\n",
            calls = stand.config.join("calls").display(),
            info = info.display(),
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        stand.tools = Some(Tools {
            ytdlp: program,
            ffmpeg: Some("ffmpeg".into()),
            js: None,
        });
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn with_yt_dlp_a_sharper_video_is_sent_inside_the_same_rules() {
        let mut stand = Stand::new("ytdlp", 0);
        stand_in(&mut stand, "printf 'a sharper video' > \"$base.mp4\"");
        let video = "https://youtu.be/B_V9fF7tqn0";
        // Twenty minutes by yt-dlp's account: over a ten-minute rule, and
        // nothing is downloaded by either downloader.
        let short = VideoRules {
            max_minutes: 10,
            ..VideoRules::default()
        };
        let err = stand.watch(short, ask(video)).await.unwrap_err();
        assert_eq!(
            err,
            "the video is 20:00 long, over the 10-minute limit set in Settings → Video"
        );
        // Its smallest file is 40 MB: over a 30 MB rule.
        let small = VideoRules {
            max_mb: 30,
            ..VideoRules::default()
        };
        let err = stand.watch(small, ask(video)).await.unwrap_err();
        assert_eq!(
            err,
            "the video is 40 MB, over the 30 MB limit set in Settings → Video"
        );
        assert!(stand.asked().is_empty());
        let calls = std::fs::read_to_string(stand.config.join("calls")).unwrap();
        assert!(!calls.contains("--load-info-json"), "{calls}");

        // Within the rules: the 720p picture with the lecture's own sound
        // is what is uploaded, YouTube's player is never asked, and the
        // notes say how sharp a picture the model read.
        let notes = stand
            .watch(VideoRules::default(), ask(video))
            .await
            .unwrap();
        assert!(
            notes.starts_with("Video: Negative Feedback in Op-Amps (https://www.youtube.com/watch?v=B_V9fF7tqn0), 2:45 long, sent at 720p.\n"),
            "{notes}"
        );
        let seen = stand.seen.lock().unwrap().clone();
        assert_eq!(seen[0].0, "/tl/assets");
        assert!(seen[0].1.contains("a sharper video"), "{}", seen[0].1);
        let calls = std::fs::read_to_string(stand.config.join("calls")).unwrap();
        let download = calls.lines().last().unwrap();
        assert!(download.contains("-f 136+140 "), "{download}");
        // yt-dlp is given the link built from the id, never the model's.
        assert!(
            calls.contains(" https://www.youtube.com/watch?v=B_V9fF7tqn0\n"),
            "{calls}"
        );
        assert!(!calls.contains("youtu.be"), "{calls}");
        // The folder it worked in is gone.
        let kept: Vec<_> = std::fs::read_dir(stand.config.join(DIR))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(kept, [LEDGER]);
        let _ = std::fs::remove_dir_all(&stand.config);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn when_yt_dlp_fails_the_apps_own_downloader_is_used() {
        let mut stand = Stand::new("fallback", 0);
        let refused =
            "echo 'ERROR: [youtube] B_V9fF7tqn0: Sign in to confirm you are not a bot' >&2; exit 1";
        stand_in(&mut stand, refused);
        let video = "https://youtu.be/B_V9fF7tqn0";
        let notes = stand
            .watch(VideoRules::default(), ask(video))
            .await
            .unwrap();
        assert!(notes.contains(", sent at 360p.\n"), "{notes}");
        let asked = stand.asked();
        assert_eq!(asked[..3], ["/player", "/file.mp4", "/tl/assets"]);

        // Both fail (another video, YouTube's player not answering): the
        // model is told why by both.
        stand.youtube = format!("{}/gone", stand.base);
        let other = "https://youtu.be/dQw4w9WgXcQ";
        let err = stand
            .watch(VideoRules::default(), ask(other))
            .await
            .unwrap_err();
        assert!(
            err.ends_with("(yt-dlp was tried first: yt-dlp says: [youtube] B_V9fF7tqn0: Sign in to confirm you are not a bot)"),
            "{err}"
        );
        let left = std::fs::read_dir(stand.config.join(DIR)).unwrap().count();
        assert_eq!(left, 1, "only the ledger");
        let _ = std::fs::remove_dir_all(&stand.config);
    }

    #[tokio::test]
    async fn the_learners_rules_stop_a_video_before_it_is_sent() {
        let stand = Stand::new("rules", 1_300_000);
        let youtube = "https://www.youtube.com/watch?v=B_V9fF7tqn0";
        // Too long: known from the player, so nothing is downloaded.
        let short = VideoRules {
            max_minutes: 2,
            ..VideoRules::default()
        };
        let err = stand.watch(short, ask(youtube)).await.unwrap_err();
        assert_eq!(
            err,
            "the video is 2:45 long, over the 2-minute limit set in Settings → Video"
        );
        assert_eq!(stand.asked(), ["/player"]);
        // Too large by YouTube's own figures (bit rate times length).
        let small = VideoRules {
            max_mb: 1,
            ..VideoRules::default()
        };
        let err = stand.watch(small, ask(youtube)).await.unwrap_err();
        assert_eq!(
            err,
            "the video is 5 MB, over the 1 MB limit set in Settings → Video"
        );
        assert_eq!(stand.asked(), ["/player"]);
        // A direct link: refused on the size its server states, and nothing
        // reaches the service.
        let large = format!("{}/talks/large.MP4", stand.base);
        let err = stand.watch(small, ask(&large)).await.unwrap_err();
        assert_eq!(
            err,
            "the video is 2 MB, over the 1 MB limit set in Settings → Video"
        );
        assert_eq!(stand.asked(), ["/talks/large.MP4"]);
        // A direct link's length is known only after the upload: over the
        // limit, it is not asked about.
        let err = stand.watch(short, ask(&large)).await.unwrap_err();
        assert_eq!(
            err,
            "the video is 2:45 long, over the 2-minute limit set in Settings → Video"
        );
        let asked = stand.asked();
        assert!(
            !asked.iter().any(|path| path.starts_with("/tl/analyze")),
            "{asked:?}"
        );
        // Nothing was recorded as sent, and no download is left behind.
        let ledger: Ledger = read_json(&stand.config.join(DIR).join(LEDGER)).unwrap();
        assert!(
            ledger.assets.is_empty() && ledger.sent.is_empty(),
            "{ledger:?}"
        );
        let left = std::fs::read_dir(stand.config.join(DIR)).unwrap().count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&stand.config);
    }

    #[tokio::test]
    async fn a_call_must_say_what_it_needs_from_the_picture_and_name_a_video() {
        let stand = Stand::new("ask", 0);
        let rules = VideoRules::default();
        let video = "https://youtu.be/B_V9fF7tqn0";
        // No reason, or a token one: refused before anything is fetched.
        for need in [json!(null), json!(""), json!("to see"), json!("   ")] {
            let mut args = ask(video);
            args["visualNeed"] = need.clone();
            let err = stand.watch(rules, args).await.unwrap_err();
            assert!(
                err.contains("read its captions with page_fetch instead"),
                "{need}: {err}"
            );
        }
        // A playlist, a page that plays a video, and an address on this
        // device are not videos that can be sent.
        for (url, why) in [
            (
                "https://www.youtube.com/playlist?list=PL49CF3715CB9EF31D",
                "that is a playlist",
            ),
            (&format!("{}/talks/page", stand.base), "is not a video file"),
            ("http://127.0.0.2/lecture.mp4", "refused:"),
            ("file:///home/me/lecture.mp4", "only http(s)"),
        ] {
            let err = stand.watch(rules, ask(url)).await.unwrap_err();
            assert!(err.contains(why), "{url}: {err}");
        }
        assert_eq!(stand.asked(), ["/talks/page"]);
        // Times are seconds or the captions' own form; an end before the
        // start is refused.
        let mut args = ask(video);
        args["from"] = json!("1:02:05");
        args["to"] = json!(3800);
        assert_eq!(
            Ask::from_args(&args).map(|a| (a.from, a.to)),
            Ok((Some(3725.0), Some(3800.0)))
        );
        args["to"] = json!("1:00");
        assert!(Ask::from_args(&args).unwrap_err().contains("after `from`"));
        args["to"] = json!("soon");
        assert!(Ask::from_args(&args)
            .unwrap_err()
            .contains("`to` must be seconds"));
        let _ = std::fs::remove_dir_all(&stand.config);
    }

    #[test]
    fn rules_stay_inside_what_the_service_takes() {
        let wild = VideoRules {
            max_mb: 4096,
            max_minutes: 0,
            per_day: 500,
        };
        assert_eq!(
            wild.clamped(),
            VideoRules {
                max_mb: 200,
                max_minutes: 1,
                per_day: 50
            }
        );
        // A settings file written before the rules existed reads as the
        // defaults, and a partial one keeps what it has.
        let old: VideoRules = serde_json::from_str("{}").unwrap();
        assert_eq!(old, VideoRules::default());
        let partial: VideoRules = serde_json::from_str(r#"{ "maxMb": 50 }"#).unwrap();
        assert_eq!((partial.max_mb, partial.max_minutes), (50, 60));
    }
}
