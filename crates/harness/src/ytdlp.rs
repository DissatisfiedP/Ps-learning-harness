//! Downloading a YouTube video with yt-dlp (docs/video.md §6).
//!
//! The app's own downloader (`youtube::stream`) gets the one file YouTube
//! keeps with picture and sound together, at 360p, over an interface
//! YouTube slows and breaks. yt-dlp answers YouTube's checks (it runs
//! YouTube's player script in a JavaScript runtime) and reaches the sharper
//! pictures, which come as separate picture and sound streams that ffmpeg
//! joins. When `yt-dlp` is on `PATH` a YouTube video is downloaded through
//! it, and the app's own downloader is what is left when it is missing or
//! fails.
//!
//! Three programs, each looked for on `PATH`:
//! - `yt-dlp`: without it this module does nothing.
//! - `ffmpeg`: without it only a file that already has picture and sound
//!   can be taken, which on YouTube is the 360p one.
//! - `qjs` (QuickJS-NG): the JavaScript runtime handed to yt-dlp. Without
//!   it yt-dlp uses Deno when that is installed, and otherwise lists fewer
//!   files or none.
//!
//! Two runs per video. The first writes what yt-dlp learned (title, length,
//! the files on offer) to a file; the app picks among the files with the
//! learner's size limit; the second run downloads the pick from that same
//! file, so YouTube's checks are answered once.
//!
//! yt-dlp is only ever given a link this code built from a video id. It
//! follows links itself and has no guard against addresses on this device
//! or network, so a link a model wrote is never passed to it.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::plugins::native::exec;

/// The sharpest picture asked for. A video model samples frames; above this
/// the file grows faster than what it can read from them **[inference]**.
pub(crate) const MAX_HEIGHT: u64 = 720;
/// The least a video model takes.
const MIN_HEIGHT: u64 = 360;
/// The first run: YouTube's player script is fetched and run, which an old
/// QuickJS takes minutes over.
const PROBE_TIMEOUT: Duration = Duration::from_secs(300);
/// Environment the programs need to reach the network as the app does.
const PASSED: [&str; 10] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NIX_SSL_CERT_FILE",
];
const INFO: &str = "v.info.json";
pub(crate) const FILE: &str = "v.mp4";
/// In `<config>/video/`, beside the videos' folders.
const CACHE: &str = "yt-dlp-cache";

/// The programs found on this device.
#[derive(Debug, Clone)]
pub(crate) struct Tools {
    pub ytdlp: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    pub js: Option<PathBuf>,
}

/// What Settings → Video says about downloading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Downloader {
    /// yt-dlp's version when it is installed and runs.
    pub ytdlp: Option<String>,
    pub ffmpeg: bool,
    /// QuickJS-NG (`qjs`) is installed.
    pub js: bool,
    /// The sharpest picture a YouTube video is downloaded at.
    pub max_height: u64,
}

impl Tools {
    pub(crate) fn find() -> Option<Self> {
        Some(Self {
            ytdlp: exec::which("yt-dlp")?,
            ffmpeg: exec::which("ffmpeg"),
            js: exec::which("qjs"),
        })
    }

    /// One run of yt-dlp with the arguments every run has. `dir` is the
    /// video's own folder; what yt-dlp keeps between videos (YouTube's
    /// player script and what solving it gave) goes beside it.
    fn spec(&self, timeout: Duration, dir: &Path) -> exec::Spec {
        let cache = dir.with_file_name(CACHE);
        let mut spec = exec::Spec::new(&self.ytdlp)
            .no_isolation()
            .timeout(timeout)
            .args([
                "--ignore-config",
                "--no-playlist",
                "--quiet",
                "--no-warnings",
                "--no-progress",
                "--cache-dir",
            ])
            .args([cache.display().to_string()]);
        if let Some(js) = &self.js {
            let runtime = format!("quickjs:{}", js.display());
            spec = spec.args(["--js-runtimes".to_owned(), runtime]);
        }
        for key in PASSED {
            if let Ok(value) = std::env::var(key) {
                spec = spec.env(key, &value);
            }
        }
        spec
    }

    /// What this device downloads with. Runs `yt-dlp --version`.
    pub(crate) fn status() -> Downloader {
        let tools = Self::find();
        let version = tools.as_ref().and_then(|tools| {
            let spec = exec::Spec::new(&tools.ytdlp)
                .no_isolation()
                .timeout(Duration::from_secs(20))
                .args(["--version"]);
            let out = exec::run(&spec, &[], "").ok()?;
            let version = out.stdout.trim();
            (out.success() && !version.is_empty()).then(|| version.to_owned())
        });
        let ffmpeg = tools.as_ref().is_some_and(|t| t.ffmpeg.is_some());
        Downloader {
            max_height: if version.is_some() && ffmpeg {
                MAX_HEIGHT
            } else {
                MIN_HEIGHT
            },
            ytdlp: version,
            ffmpeg,
            js: tools.is_some_and(|t| t.js.is_some()),
        }
    }
}

/// One file yt-dlp lists for a video.
#[derive(Debug, Clone, PartialEq)]
struct Format {
    id: String,
    ext: String,
    picture: bool,
    sound: bool,
    h264: bool,
    height: u64,
    /// The size YouTube states, else the one its bit rate implies.
    bytes: u64,
    /// kbit/s.
    rate: f64,
    /// Served as a plain file, not as a playlist of pieces.
    plain: bool,
    /// yt-dlp's rank of the sound's language; the original is highest.
    language: i64,
}

impl Format {
    fn from(f: &Value, seconds: f64) -> Option<Self> {
        let text = |key: &str| f.get(key).and_then(Value::as_str).unwrap_or_default();
        let number = |key: &str| f.get(key).and_then(Value::as_f64);
        let has = |key: &str| !matches!(text(key), "" | "none");
        // YouTube lists pictures it enlarged by machine (`398-sr`, noted
        // "AI-upscaled"): three times the bytes of the original and nothing
        // more to read in them.
        let id = f.get("format_id")?.as_str()?;
        if id.ends_with("-sr")
            || text("format_note")
                .to_ascii_lowercase()
                .contains("upscaled")
        {
            return None;
        }
        let rate = number("tbr").unwrap_or(0.0);
        let stated = number("filesize").or_else(|| number("filesize_approx"));
        Some(Self {
            id: f.get("format_id")?.as_str()?.to_owned(),
            ext: text("ext").to_owned(),
            picture: has("vcodec"),
            sound: has("acodec"),
            h264: text("vcodec").starts_with("avc1"),
            height: number("height").unwrap_or(0.0) as u64,
            bytes: stated.unwrap_or(rate * 125.0 * seconds) as u64,
            rate,
            plain: text("protocol").starts_with("http"),
            language: number("language_preference").unwrap_or(-1.0) as i64,
        })
    }
}

/// What to download: yt-dlp's name for it (`136+140`, or one file's id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    pub format: String,
    pub height: u64,
    pub bytes: u64,
}

/// Why nothing was chosen.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoChoice {
    /// Every file is over the limit; the smallest is this large.
    TooLarge(u64),
    /// No file a video model can be sent is listed.
    Nothing,
}

/// What yt-dlp learned about a video, with the folder its answer is in.
#[derive(Debug)]
pub(crate) struct Probe {
    pub title: String,
    pub seconds: u64,
    formats: Vec<Format>,
}

impl Probe {
    fn read(info: &Value) -> Result<Self, String> {
        if info.get("is_live").and_then(Value::as_bool) == Some(true) {
            return Err("that is a live stream; it can be sent once it has ended".into());
        }
        let seconds = info.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        let formats = info.get("formats").and_then(Value::as_array);
        Ok(Self {
            title: info
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("untitled")
                .to_owned(),
            seconds: seconds.round() as u64,
            formats: formats
                .map(|list| {
                    list.iter()
                        .filter_map(|f| Format::from(f, seconds))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    /// The sharpest picture up to 720p that fits in `max` bytes with its
    /// sound. With `merge` (ffmpeg is there) that is a picture stream and a
    /// sound stream to join: H.264 before other codecs at the same height,
    /// since it is what every reader of MP4 takes, and the sound in the
    /// video's own language, as AAC near 128 kbit/s, as recorded rather
    /// than with its loudness evened out (`-drc`). Otherwise, or when no
    /// such pair is listed, a file that has both.
    pub(crate) fn choose(&self, max: u64, merge: bool) -> Result<Choice, NoChoice> {
        let plain = || self.formats.iter().filter(|f| f.plain);
        let sized = |f: &&Format| (MIN_HEIGHT..=MAX_HEIGHT).contains(&f.height);
        let mut smallest: Option<u64> = None;
        let mut over = |bytes: u64| smallest = Some(smallest.map_or(bytes, |s| s.min(bytes)));

        let sound = plain().filter(|f| f.sound && !f.picture).max_by_key(|f| {
            let off = ((f.rate - 128.0).abs() * 10.0) as u64;
            let recorded = !f.id.ends_with("-drc");
            (f.language, f.ext == "m4a", recorded, Reverse(off))
        });
        if let (true, Some(sound)) = (merge, sound) {
            let mut pictures: Vec<&Format> = plain()
                .filter(|f| f.picture && !f.sound)
                .filter(sized)
                .collect();
            pictures.sort_by_key(|f| (Reverse(f.height), !f.h264, f.bytes));
            for picture in pictures {
                // Joined, the two came out 1.8% larger than their sum
                // (measured once, docs/video.md §7); 3% is allowed for.
                let bytes = (picture.bytes + sound.bytes) / 100 * 103;
                if bytes <= max {
                    return Ok(Choice {
                        format: format!("{}+{}", picture.id, sound.id),
                        height: picture.height,
                        bytes,
                    });
                }
                over(bytes);
            }
        }
        let mut whole: Vec<&Format> = plain()
            .filter(|f| f.picture && f.sound)
            .filter(sized)
            .collect();
        whole.sort_by_key(|f| (Reverse(f.height), f.bytes));
        for file in whole {
            if file.bytes <= max {
                return Ok(Choice {
                    format: file.id.clone(),
                    height: file.height,
                    bytes: file.bytes,
                });
            }
            over(file.bytes);
        }
        Err(smallest.map_or(NoChoice::Nothing, NoChoice::TooLarge))
    }
}

/// Run yt-dlp in `dir`. An error is its own last word on what went wrong.
async fn run(spec: exec::Spec, dir: &Path) -> Result<(), String> {
    let minutes = spec.timeout.as_secs().div_ceil(60);
    let dir = dir.to_owned();
    let out = tokio::task::spawn_blocking(move || exec::run_in(&spec, &dir, ""))
        .await
        .map_err(|e| format!("yt-dlp could not be run ({e})"))??;
    if out.success() {
        return Ok(());
    }
    if out.timed_out {
        return Err(format!("yt-dlp didn't finish within {minutes} min"));
    }
    let said = out
        .stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty());
    Err(match said {
        Some(line) => {
            let line = line.trim().trim_start_matches("ERROR:").trim();
            format!("yt-dlp says: {}", exec::clip(line, 300))
        }
        None => "yt-dlp failed and gave no reason".to_owned(),
    })
}

fn link(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// Ask yt-dlp about the YouTube video `id`, leaving its answer in `dir` for
/// [`fetch`].
pub(crate) async fn probe(tools: &Tools, id: &str, dir: &Path) -> Result<Probe, String> {
    let spec = tools.spec(PROBE_TIMEOUT, dir).args([
        "--skip-download".to_owned(),
        "--write-info-json".to_owned(),
        "-o".to_owned(),
        dir.join("v.%(ext)s").display().to_string(),
        link(id),
    ]);
    run(spec, dir).await?;
    let unread = |e: String| format!("yt-dlp's answer could not be read ({e})");
    let text = tokio::fs::read(dir.join(INFO))
        .await
        .map_err(|e| unread(e.to_string()))?;
    let info: Value = serde_json::from_slice(&text).map_err(|e| unread(e.to_string()))?;
    Probe::read(&info)
}

/// Download `choice` of the video [`probe`] asked about in `dir`, as an MP4
/// of at most `max` bytes. Returns the file.
pub(crate) async fn fetch(
    tools: &Tools,
    dir: &Path,
    choice: &Choice,
    max: u64,
) -> Result<PathBuf, String> {
    // Two minutes, and the time the file takes at 100 kB/s: slower than the
    // slowest download measured (docs/video.md §7).
    let timeout = Duration::from_secs(120 + choice.bytes / 100_000);
    let mut spec = tools.spec(timeout, dir).args([
        "--load-info-json".to_owned(),
        dir.join(INFO).display().to_string(),
        "-f".to_owned(),
        choice.format.clone(),
        "--merge-output-format".to_owned(),
        "mp4".to_owned(),
        "--max-filesize".to_owned(),
        max.to_string(),
        "-o".to_owned(),
        dir.join("v.%(ext)s").display().to_string(),
    ]);
    if let Some(ffmpeg) = &tools.ffmpeg {
        spec = spec.args(["--ffmpeg-location".to_owned(), ffmpeg.display().to_string()]);
    }
    run(spec, dir).await?;
    let file = dir.join(FILE);
    if file.is_file() {
        Ok(file)
    } else {
        Err("yt-dlp finished without leaving the video".into())
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use serde_json::{json, Value};

    /// What yt-dlp writes about a 20-minute lecture: the 360p file with
    /// picture and sound, pictures at 360p to 1080p in H.264 and at 720p
    /// in VP9, sound in the lecture's language and a dubbed one, and a
    /// playlist of pieces.
    pub(crate) fn info() -> Value {
        let picture = |id: &str, height: u64, vcodec: &str, mb: u64| {
            json!({ "format_id": id, "ext": "mp4", "vcodec": vcodec, "acodec": "none",
                "height": height, "filesize": mb * 1024 * 1024, "protocol": "https" })
        };
        let sound = |id: &str, ext: &str, tbr: f64, language: i64| {
            json!({ "format_id": id, "ext": ext, "vcodec": "none", "acodec": "mp4a.40.2",
                "tbr": tbr, "protocol": "https", "language_preference": language })
        };
        json!({
            "title": "Negative Feedback in Op-Amps",
            "duration": 1200.4,
            "formats": [
                { "format_id": "sb0", "ext": "mhtml", "vcodec": "none", "acodec": "none", "protocol": "mhtml" },
                sound("140-dub", "m4a", 129.5, -1),
                sound("139", "m4a", 48.8, 10),
                sound("140", "m4a", 129.5, 10),
                sound("140-drc", "m4a", 129.5, 10),
                sound("251", "webm", 131.0, 10),
                { "format_id": "18", "ext": "mp4", "vcodec": "avc1.42001E", "acodec": "mp4a.40.2",
                  "height": 360, "filesize_approx": 40 * 1024 * 1024, "protocol": "https" },
                { "format_id": "95", "ext": "mp4", "vcodec": "avc1.64001F", "acodec": "mp4a.40.2",
                  "height": 720, "tbr": 1500.0, "protocol": "m3u8_native" },
                picture("134", 360, "avc1.4d401e", 25),
                picture("135", 480, "avc1.4d401f", 45),
                picture("247", 720, "vp09.00.31.08", 70),
                picture("136", 720, "avc1.64001f", 90),
                picture("137", 1080, "avc1.640028", 170),
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn pick(max_mb: u64, merge: bool) -> Result<(String, u64), NoChoice> {
        let probe = Probe::read(&fixtures::info()).unwrap();
        probe
            .choose(max_mb * MB, merge)
            .map(|choice| (choice.format, choice.height))
    }

    #[test]
    fn the_sharpest_picture_that_fits_is_chosen_with_the_lectures_own_sound() {
        let probe = Probe::read(&fixtures::info()).unwrap();
        assert_eq!(
            (probe.title.as_str(), probe.seconds),
            ("Negative Feedback in Op-Amps", 1200)
        );
        // Room for anything: 720p, never 1080p, H.264 though the VP9 file
        // is smaller, and the sound that is neither the dub nor the 48
        // kbit/s one nor in a WebM.
        assert_eq!(pick(200, true), Ok(("136+140".into(), 720)));
        // The sound's size is its bit rate over the video's length (19 MB),
        // so 100 MB holds the H.264 file no longer, and the VP9 one does.
        assert_eq!(pick(100, true), Ok(("247+140".into(), 720)));
        assert_eq!(pick(70, true), Ok(("135+140".into(), 480)));
        // Under what any pair takes, the file with both is what is left.
        assert_eq!(pick(42, true), Ok(("18".into(), 360)));
        assert_eq!(pick(30, true), Err(NoChoice::TooLarge(40 * MB)));
        // Without ffmpeg nothing can be joined; the 720p playlist of
        // pieces is not a file.
        assert_eq!(pick(200, false), Ok(("18".into(), 360)));
        assert_eq!(pick(30, false), Err(NoChoice::TooLarge(40 * MB)));
    }

    #[test]
    fn a_live_stream_and_a_video_with_no_usable_file_are_not_chosen() {
        let mut info = fixtures::info();
        info["is_live"] = true.into();
        assert!(Probe::read(&info).unwrap_err().contains("live stream"));
        // Only a 240p picture and a 4K one: neither is sent.
        info["is_live"] = false.into();
        info["formats"] = serde_json::json!([
            { "format_id": "133", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 240, "protocol": "https" },
            { "format_id": "313", "ext": "webm", "vcodec": "vp9", "acodec": "none", "height": 2160, "protocol": "https" },
            { "format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a", "tbr": 129.0, "protocol": "https" },
        ]);
        let probe = Probe::read(&info).unwrap();
        assert_eq!(probe.choose(200 * MB, true), Err(NoChoice::Nothing));
        // An old lecture filmed at 480p, which YouTube also lists enlarged
        // to 720p: the picture as filmed is sent.
        info["formats"] = serde_json::json!([
            { "format_id": "135", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 480, "filesize": 60 * MB, "protocol": "https" },
            { "format_id": "398-sr", "ext": "mp4", "vcodec": "av01", "acodec": "none", "height": 720, "filesize": 150 * MB, "protocol": "https" },
            { "format_id": "136", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 720, "filesize": 150 * MB, "protocol": "https", "format_note": "720p, AI-upscaled" },
            { "format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a", "filesize": 10 * MB, "protocol": "https" },
        ]);
        let probe = Probe::read(&info).unwrap();
        let choice = probe.choose(200 * MB, true).unwrap();
        assert_eq!((choice.format.as_str(), choice.height), ("135+140", 480));
    }
}
