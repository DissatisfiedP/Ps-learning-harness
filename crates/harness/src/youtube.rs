//! YouTube as text. A video, for `page_fetch` (`web.rs`): title, channel,
//! length, description and the captions tagged by time (`[4:10] …`), the way
//! a PDF comes back tagged by page. A link's own `t=` starts the transcript
//! there, which is how a long video is read past the character cap. Also a
//! playlist's videos in order ([`playlist`], for importing a course's
//! lectures as a library) and a video search ([`search`], for the
//! researcher).
//!
//! No key and no sign-in. The route is YouTube's own interface as its apps
//! call it (verified 2026-12-06): the player as the Android app asks, one
//! POST for a video's details and caption tracks and one GET for the chosen
//! track; playlists and search as the website asks. It is undocumented and
//! changes: the track links the web page hands out already answer with an
//! empty body unless the request carries a browser-made token, which is why
//! the player is asked as Android, and a playlist comes in one of two
//! shapes, both read here. When it breaks, the errors below say so and
//! nothing else is affected.
//!
//! Captions are the spoken words only. What a video shows (a figure, a
//! board, a demonstration) is not in them, automatic captions mishear names
//! and terms ("the Burke housing Criterion" for Barkhausen's) and often
//! lack punctuation, and a video without captions reads as its description
//! alone. The text says which of these applies, so the model reading it
//! can't mistake it for more than it is.

use std::fmt::Write as _;

use reqwest::Url;
use serde_json::{json, Value};

use crate::web::{decode_entities, read_body, save, GuardedClient, Stopped, MAX_BYTES, MAX_CHARS};

/// Where the interface lives; tests name a local server instead.
pub(crate) const API: &str = "https://www.youtube.com/youtubei/v1";
/// The app versions the requests name: the ones the routes were verified
/// with.
const ANDROID_VERSION: &str = "20.10.38";
const ANDROID_SDK: u32 = 34;
const WEB_VERSION: &str = "2.20251201.00.00";
/// An answer is 0.3–0.8 MB of mostly page furniture.
const API_BYTES: usize = 8 * 1024 * 1024;
const CHANGED: &str = "YouTube's answer could not be read; its interface may have changed";
/// Captions come a line at a time, every two to four seconds; lines are
/// joined under one time tag for this long.
const BLOCK_MS: u64 = 30_000;
const DESCRIPTION_CHARS: usize = 1_500;
/// Most videos read from one playlist (a page holds 100).
pub(crate) const MAX_PLAYLIST_VIDEOS: usize = 300;
/// Videos one search lists.
const SEARCH_HITS: usize = 10;

/// The parsed link when it is YouTube's, and whether its host is the short
/// `youtu.be`.
fn youtube_url(url: &str) -> Option<(Url, bool)> {
    let url = Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let host = ["www.", "m.", "music."]
        .iter()
        .find_map(|p| host.strip_prefix(p))
        .unwrap_or(&host);
    let short = match host {
        "youtu.be" => true,
        "youtube.com" | "youtube-nocookie.com" => false,
        _ => return None,
    };
    Some((url, short))
}

/// POST `request` to the interface's `route` and parse the answer.
async fn call(
    client: &GuardedClient,
    api: &str,
    route: &str,
    request: &Value,
) -> Result<Value, String> {
    let url = format!("{api}/{route}?prettyPrint=false");
    let (resp, _) = client.post_json(&url, request).await?;
    let (body, capped) = read_body(resp, API_BYTES).await?;
    if capped {
        return Err(CHANGED.into());
    }
    serde_json::from_slice(&body).map_err(|_| CHANGED.into())
}

/// A request as the website sends it, with one field of its own.
fn web_request(field: &str, value: &str) -> Value {
    json!({
        "context": { "client": {
            "clientName": "WEB",
            "clientVersion": WEB_VERSION,
            "hl": "en",
        }},
        field: value,
    })
}

/// A video named by a link, and where in it the link points (seconds).
#[derive(Debug, PartialEq, Eq)]
pub struct Video {
    pub id: String,
    pub start: u64,
}

impl Video {
    /// The video a YouTube link names (`watch?v=`, `youtu.be/`, `shorts/`,
    /// `embed/`, `live/`), or `None` for any other URL, playlists and
    /// channels included.
    pub fn from_url(url: &str) -> Option<Self> {
        let (url, short) = youtube_url(url)?;
        let mut segments = url.path_segments()?;
        let id = if short {
            segments.next()?.to_owned()
        } else {
            match segments.next()? {
                "watch" => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
                "shorts" | "embed" | "live" | "v" => segments.next()?.to_owned(),
                _ => return None,
            }
        };
        // `embed/videoseries` is a playlist, and happens to be eleven
        // characters long.
        let valid = id.len() == 11
            && id != "videoseries"
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !valid {
            return None;
        }
        let start = url
            .query_pairs()
            .find(|(k, _)| k == "t" || k == "start")
            .and_then(|(_, v)| seconds(&v))
            .unwrap_or(0);
        Some(Self { id, start })
    }

    /// The link to this video at `at` seconds.
    fn link(&self, at: u64) -> String {
        let id = &self.id;
        if at == 0 {
            format!("https://www.youtube.com/watch?v={id}")
        } else {
            format!("https://www.youtube.com/watch?v={id}&t={at}s")
        }
    }
}

/// A link's `t` value in seconds: `754`, `754s` or `12m34s`.
fn seconds(t: &str) -> Option<u64> {
    if let Ok(n) = t.parse() {
        return Some(n);
    }
    let mut total = 0u64;
    let mut digits = String::new();
    for c in t.chars() {
        let unit = match c {
            '0'..='9' => {
                digits.push(c);
                continue;
            }
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        let n: u64 = digits.parse().ok()?;
        digits.clear();
        total = total.saturating_add(n.saturating_mul(unit));
    }
    digits.is_empty().then_some(total)
}

/// `754` as `12:34`; an hour or more as `1:02:03`.
pub(crate) fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

struct Details {
    title: String,
    channel: String,
    seconds: u64,
    description: String,
    tracks: Vec<Track>,
}

struct Track {
    url: String,
    /// The language as YouTube names it ("English").
    language: String,
    /// Its code (`en`, `pt-BR`).
    code: String,
    /// Made by speech recognition, not written by a person.
    auto: bool,
}

/// One caption line: when it starts (ms) and what is said.
struct Cue {
    at: u64,
    text: String,
}

impl Details {
    /// The track to read. The automatic track is always in the language
    /// spoken, so a written track in that language is the best there is,
    /// then the automatic one; a video with neither is read in English when
    /// it has it, else in its first track.
    fn track(&self) -> Option<&Track> {
        let primary = |code: &str| code.split('-').next().unwrap_or_default().to_owned();
        let auto = self.tracks.iter().find(|t| t.auto);
        auto.and_then(|a| {
            let spoken = primary(&a.code);
            (self.tracks.iter()).find(|t| !t.auto && primary(&t.code) == spoken)
        })
        .or(auto)
        .or_else(|| self.tracks.iter().find(|t| primary(&t.code) == "en"))
        .or_else(|| self.tracks.first())
    }
}

/// The video as text, capped like any fetched page. Errors are written for
/// the model.
pub async fn transcript(client: &GuardedClient, video: &Video) -> Result<String, String> {
    read(client, video, API, MAX_CHARS).await
}

/// A whole video as text, however long: one lecture of an imported playlist.
pub(crate) async fn lecture(client: &GuardedClient, id: &str, api: &str) -> Result<String, String> {
    let video = Video {
        id: id.to_owned(),
        start: 0,
    };
    read(client, &video, api, usize::MAX).await
}

async fn read(
    client: &GuardedClient,
    video: &Video,
    api: &str,
    budget: usize,
) -> Result<String, String> {
    let details = details(client, &video.id, api).await?;
    let captions = match details.track() {
        Some(track) => Some((track, cues(client, &track.url).await?)),
        None => None,
    };
    let captions = captions.as_ref().map(|(t, c)| (*t, c.as_slice()));
    Ok(render(video, &details, captions, budget))
}

/// The player's answer for a video that can be played, as the Android app
/// gets it.
async fn playable(client: &GuardedClient, id: &str, api: &str) -> Result<Value, String> {
    let request = json!({
        "context": { "client": {
            "clientName": "ANDROID",
            "clientVersion": ANDROID_VERSION,
            "androidSdkVersion": ANDROID_SDK,
            "hl": "en",
        }},
        "videoId": id,
    });
    let v = call(client, api, "player", &request).await?;
    let status = v
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str);
    match status {
        Some("OK") => Ok(v),
        Some(_) => {
            let reason = v
                .pointer("/playabilityStatus/reason")
                .and_then(Value::as_str);
            Err(match reason {
                Some(reason) => format!("YouTube says: {reason}"),
                None => "YouTube won't play this video and gives no reason".into(),
            })
        }
        None => Err(CHANGED.into()),
    }
}

async fn details(client: &GuardedClient, id: &str, api: &str) -> Result<Details, String> {
    let v = playable(client, id, api).await?;
    let text = |pointer: &str| v.pointer(pointer).and_then(Value::as_str);
    let tracks = v
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
        .map(|tracks| tracks.iter().filter_map(track).collect())
        .unwrap_or_default();
    Ok(Details {
        title: text("/videoDetails/title").ok_or(CHANGED)?.to_owned(),
        channel: text("/videoDetails/author").unwrap_or("unknown").to_owned(),
        seconds: text("/videoDetails/lengthSeconds")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        description: text("/videoDetails/shortDescription")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        tracks,
    })
}

/// A video as one file with picture and sound together, which is all this
/// module downloads. YouTube keeps one such file per video, at 360p;
/// sharper pictures come as separate picture and sound streams, which
/// `ytdlp.rs` fetches and joins when yt-dlp and ffmpeg are installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// Where the file is, for this device's address and a few hours.
    pub url: String,
    pub title: String,
    pub seconds: u64,
    /// The picture's height in lines.
    pub height: u64,
    /// Its size as the player's answer gives or implies it (bit rate times
    /// length); the download learns the exact one.
    pub bytes: u64,
}

/// The whole-file stream of a video. Errors are written for the model.
pub(crate) async fn stream(client: &GuardedClient, id: &str, api: &str) -> Result<Stream, String> {
    // Now and then the player answers without the list of whole files;
    // asking again gets it.
    let mut v = playable(client, id, api).await?;
    if whole_file(&v).is_none() {
        v = playable(client, id, api).await?;
    }
    let Some(format) = whole_file(&v) else {
        return Err(
            "YouTube offers this video only as separate picture and sound streams, so it can't be downloaded as one file".into(),
        );
    };
    let text = |pointer: &str| v.pointer(pointer).and_then(Value::as_str);
    let number = |key: &str| {
        let field = format.get(key)?;
        field.as_u64().or_else(|| field.as_str()?.parse().ok())
    };
    let seconds = text("/videoDetails/lengthSeconds")
        .and_then(|s| s.parse().ok())
        .or_else(|| number("approxDurationMs").map(|ms| ms / 1000))
        .unwrap_or(0);
    Ok(Stream {
        url: format["url"].as_str().unwrap_or_default().to_owned(),
        title: text("/videoDetails/title").ok_or(CHANGED)?.to_owned(),
        seconds,
        height: number("height").unwrap_or(0),
        bytes: number("contentLength")
            .unwrap_or_else(|| number("bitrate").unwrap_or(0) / 8 * seconds),
    })
}

/// The MP4 with picture and sound that has a plain link: the smallest of at
/// least 360 lines (what a video model needs), else the largest there is.
fn whole_file(player: &Value) -> Option<&Value> {
    let height = |f: &Value| f.get("height").and_then(Value::as_u64).unwrap_or(0);
    let files: Vec<&Value> = player
        .pointer("/streamingData/formats")?
        .as_array()?
        .iter()
        .filter(|f| f.get("url").is_some_and(Value::is_string))
        .filter(|f| {
            let mime = f.get("mimeType").and_then(Value::as_str);
            mime.is_some_and(|m| m.starts_with("video/mp4"))
        })
        .collect();
    let sharp = files.iter().copied().filter(|f| height(f) >= 360);
    sharp
        .min_by_key(|f| height(f))
        .or_else(|| files.iter().copied().max_by_key(|f| height(f)))
}

/// The bytes one request asks YouTube for. A request for a whole file is
/// slowed until it stops (measured 2026-12-06: 3 MB of 25 in two and a half
/// minutes, then nothing for 20 s); pieces came at 0.15 to 0.9 MB/s.
const PIECE: u64 = 10 * 1024 * 1024;
/// Requests in a row that bring nothing before a download gives up. A
/// piece that breaks off part-way (one download in three had one, the same
/// day) is not such a request: the download goes on from the byte reached.
const MAX_STALLS: u32 = 4;

/// Download a [`Stream`] into `file`, which must be empty, refusing one
/// over `max_bytes`: before anything is fetched when YouTube says how large
/// it is, else as soon as the download passes the limit. Returns the bytes
/// written.
pub(crate) async fn fetch(
    client: &GuardedClient,
    url: &str,
    file: &mut tokio::fs::File,
    max_bytes: u64,
) -> Result<u64, Stopped> {
    fetch_in(client, url, file, max_bytes, PIECE).await
}

async fn fetch_in(
    client: &GuardedClient,
    url: &str,
    file: &mut tokio::fs::File,
    max_bytes: u64,
    piece_bytes: u64,
) -> Result<u64, Stopped> {
    // One byte, to learn the size: `Content-Range: bytes 0-0/84643714`.
    let (first, _) = client.open(url, Some((0, 0))).await?;
    let partial = first.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let total = (first.headers().get("content-range"))
        .and_then(|range| range.to_str().ok()?.rsplit('/').next()?.parse::<u64>().ok());
    let total = match (partial, total) {
        // A server that ignores the range is already sending the file.
        (false, _) => return save(first, file, max_bytes).await,
        (true, Some(total)) => total,
        (true, None) => {
            return Err(Stopped::Failed(
                "YouTube didn't say how large the video is".into(),
            ))
        }
    };
    drop(first);
    if total > max_bytes {
        return Err(Stopped::TooLarge(Some(total)));
    }
    let (mut at, mut stalls) = (0, 0);
    while at < total {
        let last = (at + piece_bytes).min(total) - 1;
        let piece = match client.open(&format!("{url}&range={at}-{last}"), None).await {
            Ok((piece, _)) => save(piece, file, total - at).await,
            Err(why) => Err(Stopped::Failed(why)),
        };
        // What arrived before a failure is in the file: go on from there.
        let reached = written(file).await?;
        match piece {
            Err(Stopped::TooLarge(_)) => {
                return Err(Stopped::Failed(
                    "YouTube sent more than the size it gave".into(),
                ))
            }
            Err(Stopped::Failed(why)) if reached == at => {
                stalls += 1;
                if stalls == MAX_STALLS {
                    return Err(Stopped::Failed(why));
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            Ok(_) if reached == at => {
                return Err(Stopped::Failed(
                    "YouTube stopped sending the video part-way".into(),
                ))
            }
            _ => stalls = 0,
        }
        at = reached;
    }
    Ok(total)
}

/// The bytes in `file`, with everything written so far counted.
async fn written(file: &mut tokio::fs::File) -> Result<u64, Stopped> {
    use tokio::io::AsyncWriteExt as _;
    let unreadable = |e: std::io::Error| format!("the download can't be written ({e})");
    file.flush().await.map_err(unreadable)?;
    Ok(file.metadata().await.map_err(unreadable)?.len())
}

fn track(v: &Value) -> Option<Track> {
    let code = v.get("languageCode")?.as_str()?;
    let language = v
        .pointer("/name/runs/0/text")
        .or_else(|| v.pointer("/name/simpleText"))
        .and_then(Value::as_str)
        .unwrap_or(code);
    Some(Track {
        url: v.get("baseUrl")?.as_str()?.to_owned(),
        language: language.to_owned(),
        code: code.to_owned(),
        auto: v.get("kind").and_then(Value::as_str) == Some("asr"),
    })
}

async fn cues(client: &GuardedClient, url: &str) -> Result<Vec<Cue>, String> {
    let (resp, _) = client.get(url).await?;
    let (body, capped) = read_body(resp, MAX_BYTES).await?;
    if capped {
        return Err("the video's captions are over the 2 MB fetch cap".into());
    }
    let xml = String::from_utf8_lossy(&body);
    let cues = parse_cues(&xml);
    if !cues.is_empty() {
        return Ok(cues);
    }
    Err(if xml.trim().is_empty() {
        "YouTube sent empty captions for this video, as it does when it wants proof of a browser; what is said in it can't be read"
    } else {
        "the video's captions came in a form this app doesn't read; YouTube's caption format may have changed"
    }
    .into())
}

/// The lines of a caption file in YouTube's format 3:
/// `<p t="14980" d="1480">text</p>`, times in milliseconds. An automatic
/// track splits a line into `<s>` words and puts an empty `<p>` between
/// lines.
fn parse_cues(xml: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find("<p ") {
        rest = &rest[open + 3..];
        let Some(gt) = rest.find('>') else { break };
        let attrs = &rest[..gt];
        rest = &rest[gt + 1..];
        if attrs.ends_with('/') {
            continue;
        }
        // A line cut off by the end of the file is dropped.
        let Some(close) = rest.find("</p>") else {
            break;
        };
        let body = &rest[..close];
        rest = &rest[close + 4..];
        let at = attrs
            .split_whitespace()
            .find_map(|a| a.strip_prefix("t=\"")?.strip_suffix('"')?.parse().ok());
        let text = cue_text(body);
        if let (Some(at), false) = (at, text.is_empty()) {
            cues.push(Cue { at, text });
        }
    }
    cues
}

/// A caption line's words: tags dropped, entities decoded, one line.
fn cue_text(body: &str) -> String {
    let mut text = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(lt) = rest.find('<') {
        text.push_str(&rest[..lt]);
        rest = &rest[lt..];
        rest = rest.find('>').map_or("", |gt| &rest[gt + 1..]);
    }
    text.push_str(rest);
    decode_entities(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The text `page_fetch` returns: what the video is, which captions these
/// are and what they leave out, then the transcript from `video.start`, cut
/// at about `budget` characters with the link that continues it.
fn render(
    video: &Video,
    details: &Details,
    captions: Option<(&Track, &[Cue])>,
    budget: usize,
) -> String {
    let length = clock(details.seconds);
    // `library/playlist.rs` finds a lecture file's video by the link that
    // closes this second line.
    let mut out = format!(
        "# {}\n\nYouTube video by {}, {length} long: {}\n",
        details.title,
        details.channel,
        video.link(0)
    );
    if let Some((track, _)) = captions {
        let made = if track.auto {
            "generated automatically: names and technical terms are often misheard, and punctuation may be missing"
        } else {
            "written by a person"
        };
        let _ = writeln!(out, "Captions: {}, {made}.", track.language);
        out.push_str(
            "Below is only what is said. What the video shows (figures, a board, a demonstration) is not here.\n",
        );
    }
    if !details.description.is_empty() {
        out.push_str("\n## Description\n\n");
        match details.description.char_indices().nth(DESCRIPTION_CHARS) {
            Some((cut, _)) => {
                out.push_str(&details.description[..cut]);
                out.push('…');
            }
            None => out.push_str(&details.description),
        }
        out.push('\n');
    }
    let Some((_, cues)) = captions else {
        out.push_str(
            "\n## Transcript\n\n(This video has no captions. Nothing said in it can be read here, so nothing in it can be quoted or relied on.)",
        );
        return out;
    };
    if video.start == 0 {
        out.push_str("\n## Transcript\n\n");
    } else {
        let _ = write!(out, "\n## Transcript from {}\n\n", clock(video.start));
    }
    let mut used = out.chars().count();
    let mut block: Option<u64> = None;
    for cue in cues.iter().filter(|c| c.at >= video.start * 1000) {
        match block {
            Some(at) if cue.at < at + BLOCK_MS => out.push(' '),
            _ => {
                if used >= budget {
                    let at = cue.at / 1000;
                    let _ = write!(
                        out,
                        "\n\n[truncated at {} of {length}: fetch {} for the rest]",
                        clock(at),
                        video.link(at)
                    );
                    return out;
                }
                if block.is_some() {
                    out.push('\n');
                }
                let tag = format!("[{}] ", clock(cue.at / 1000));
                used += tag.len() + 1;
                out.push_str(&tag);
                block = Some(cue.at);
            }
        }
        out.push_str(&cue.text);
        used += cue.text.chars().count() + 1;
    }
    if block.is_none() {
        let _ = write!(out, "(Nothing is said after {}.)", clock(video.start));
    }
    out
}

/// A playlist named by a link.
#[derive(Debug, PartialEq, Eq)]
pub struct Playlist {
    pub id: String,
}

impl Playlist {
    /// The playlist a YouTube link names by its `list=`: a playlist's page,
    /// or a video opened from one.
    pub fn from_url(url: &str) -> Option<Self> {
        let (url, _) = youtube_url(url)?;
        let id = url.query_pairs().find(|(k, _)| k == "list")?.1.into_owned();
        // The two-letter lists (`WL`, `LL`) are a signed-in viewer's own.
        let valid = (13..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        valid.then_some(Self { id })
    }

    pub fn link(&self) -> String {
        format!("https://www.youtube.com/playlist?list={}", self.id)
    }
}

/// A playlist's videos, in its order.
#[derive(Debug)]
pub struct PlaylistInfo {
    pub title: String,
    /// Who made the playlist; empty when YouTube doesn't say.
    pub owner: String,
    pub videos: Vec<Entry>,
    /// The playlist holds more than [`MAX_PLAYLIST_VIDEOS`]; the rest were
    /// left out.
    pub more: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    /// `39:49`; empty when YouTube doesn't say.
    pub length: String,
}

/// The value of the first `key` anywhere in `v`, depth first.
fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|v| find(v, key))),
        Value::Array(items) => items.iter().find_map(|v| find(v, key)),
        _ => None,
    }
}

/// A piece of text in any of the interface's spellings.
fn text_of(v: &Value) -> Option<String> {
    let plain = v.get("simpleText").or_else(|| v.get("content"));
    if let Some(s) = plain.and_then(Value::as_str) {
        return Some(s.to_owned());
    }
    let runs = v.get("runs")?.as_array()?;
    Some(
        runs.iter()
            .filter_map(|r| r.get("text")?.as_str())
            .collect(),
    )
}

/// The token that asks for the next page, inside a "load more" item.
fn token(v: &Value) -> Option<&str> {
    match v {
        Value::Object(map) => map
            .get("continuationCommand")
            .and_then(|c| c.get("token")?.as_str())
            .or_else(|| map.values().find_map(token)),
        Value::Array(items) => items.iter().find_map(token),
        _ => None,
    }
}

/// One video of a playlist's list, in either shape YouTube serves: the
/// older `playlistVideoRenderer`, or a `lockupViewModel` of a video.
fn entry(item: &Value) -> Option<Entry> {
    let text = |v: &Value, pointer: &str| v.pointer(pointer).and_then(text_of);
    if let Some(v) = item.get("playlistVideoRenderer") {
        return Some(Entry {
            id: v.get("videoId")?.as_str()?.to_owned(),
            title: text(v, "/title")?,
            length: text(v, "/lengthText").unwrap_or_default(),
        });
    }
    let v = item.get("lockupViewModel")?;
    if v.get("contentType")?.as_str()? != "LOCKUP_CONTENT_TYPE_VIDEO" {
        return None;
    }
    Some(Entry {
        id: v.get("contentId")?.as_str()?.to_owned(),
        title: text(v, "/metadata/lockupMetadataViewModel/title")?,
        length: (v.get("contentImage"))
            .and_then(|image| find(image, "thumbnailBadgeViewModel"))
            .and_then(|badge| badge.get("text")?.as_str())
            .unwrap_or_default()
            .to_owned(),
    })
}

/// Gather a page's videos in order, and the next page's token: the "load
/// more" item that closes the array the videos sit in. Other such items on
/// the page (comments, suggestions) continue something else.
fn collect<'a>(v: &'a Value, videos: &mut Vec<Entry>, next: &mut Option<&'a str>) {
    match v {
        Value::Array(items) => {
            let mut listed = false;
            for item in items {
                if let Some(e) = entry(item) {
                    listed = true;
                    if !videos.iter().any(|v| v.id == e.id) {
                        videos.push(e);
                    }
                } else if listed {
                    *next = token(item);
                } else {
                    collect(item, videos, next);
                }
            }
        }
        Value::Object(map) => map.values().for_each(|v| collect(v, videos, next)),
        _ => {}
    }
}

/// A playlist's title, owner and videos, at most [`MAX_PLAYLIST_VIDEOS`].
/// Errors are written for the learner.
pub(crate) async fn playlist(
    client: &GuardedClient,
    list: &Playlist,
    api: &str,
) -> Result<PlaylistInfo, String> {
    let first = web_request("browseId", &format!("VL{}", list.id));
    let mut page = call(client, api, "browse", &first).await?;
    let title = page
        .pointer("/metadata/playlistMetadataRenderer/title")
        .and_then(Value::as_str);
    let Some(title) = title.map(str::to_owned) else {
        let why = find(&page, "alertRenderer").and_then(|a| text_of(a.get("text")?));
        return Err(match why {
            Some(why) => format!("the playlist can't be read: {why}"),
            None => CHANGED.into(),
        });
    };
    let owner = find(&page, "videoOwnerRenderer")
        .and_then(|o| text_of(o.get("title")?))
        .map(|o| o.strip_prefix("by ").unwrap_or(&o).to_owned())
        .unwrap_or_default();
    let mut videos = Vec::new();
    let mut more = false;
    loop {
        let before = videos.len();
        let mut next = None;
        for part in ["contents", "onResponseReceivedActions"] {
            if let Some(part) = page.get(part) {
                collect(part, &mut videos, &mut next);
            }
        }
        // A page that adds nothing ends the list, whatever it offers next.
        let Some(next) = next.filter(|_| videos.len() > before) else {
            break;
        };
        if videos.len() >= MAX_PLAYLIST_VIDEOS {
            more = true;
            break;
        }
        let request = web_request("continuation", next);
        page = call(client, api, "browse", &request).await?;
    }
    if videos.len() > MAX_PLAYLIST_VIDEOS {
        videos.truncate(MAX_PLAYLIST_VIDEOS);
        more = true;
    }
    Ok(PlaylistInfo {
        title,
        owner,
        videos,
        more,
    })
}

/// A playlist's link as text, for `page_fetch`: its title, who made it and
/// its videos in order, each with its length and link.
pub async fn listing(client: &GuardedClient, list: &Playlist) -> Result<String, String> {
    listing_at(client, list, API).await
}

async fn listing_at(client: &GuardedClient, list: &Playlist, api: &str) -> Result<String, String> {
    let info = playlist(client, list, api).await?;
    let mut out = format!("# {}\n\nYouTube playlist", info.title);
    if !info.owner.is_empty() {
        let _ = write!(out, " by {}", info.owner);
    }
    let _ = writeln!(out, ", {} videos: {}\n", info.videos.len(), list.link());
    for (i, v) in info.videos.iter().enumerate() {
        let _ = write!(out, "{}. {}", i + 1, v.title);
        if !v.length.is_empty() {
            let _ = write!(out, " ({})", v.length);
        }
        let _ = writeln!(out, " https://www.youtube.com/watch?v={}", v.id);
    }
    if info.more {
        let _ = write!(
            out,
            "\n[The playlist holds more; these are its first {MAX_PLAYLIST_VIDEOS} videos.]"
        );
    }
    out.truncate(out.trim_end().len());
    Ok(out)
}

/// Videos for `query`, numbered for the model: title, link, then channel,
/// length, views and age as YouTube words them. A listing says nothing
/// about what a video contains; `page_fetch` on its link does.
pub async fn search(client: &GuardedClient, query: &str) -> Result<String, String> {
    search_at(client, query, API).await
}

async fn search_at(client: &GuardedClient, query: &str, api: &str) -> Result<String, String> {
    let page = call(client, api, "search", &web_request("query", query)).await?;
    let results = page.get("contents").ok_or(CHANGED)?;
    let mut hits = Vec::new();
    found(results, &mut hits);
    let mut out = String::new();
    for hit in hits {
        let text = |key: &str| hit.get(key).and_then(text_of);
        let (Some(id), Some(title)) = (hit.get("videoId").and_then(Value::as_str), text("title"))
        else {
            continue;
        };
        let facts: Vec<String> = [
            "ownerText",
            "lengthText",
            "viewCountText",
            "publishedTimeText",
        ]
        .iter()
        .filter_map(|key| text(key))
        .collect();
        let n = out.lines().count() / 3 + 1;
        let _ = writeln!(
            out,
            "[{n}] {title}\n    https://www.youtube.com/watch?v={id}\n    {}",
            facts.join(" · ")
        );
    }
    if out.is_empty() {
        return Ok(format!("No videos found for `{query}`."));
    }
    out.truncate(out.trim_end().len());
    Ok(out)
}

/// The first [`SEARCH_HITS`] `videoRenderer`s of a search answer, in order.
fn found<'a>(v: &'a Value, hits: &mut Vec<&'a Value>) {
    match v {
        Value::Object(map) => {
            for (key, v) in map {
                if key != "videoRenderer" {
                    found(v, hits);
                } else if hits.len() < SEARCH_HITS {
                    hits.push(v);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| found(v, hits)),
        _ => {}
    }
}

/// A stand-in for YouTube's interface: for this module's tests, and for the
/// tests of what is built on it.
#[cfg(test)]
pub(crate) mod fixtures {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use serde_json::{json, Value};

    use crate::web::GuardedClient;

    pub(crate) type Route = (&'static str, u16, String);
    /// The requests a server got, each as `(path, body)`.
    pub(crate) type Seen = Arc<Mutex<Vec<(String, String)>>>;

    /// A loopback HTTP server: `path` (query string ignored) → status and
    /// body, `{base}` in a body replaced by the server's base URL. Returns
    /// the base URL and the requests it got.
    pub(crate) fn serve(routes: Vec<Route>) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, at) = (Arc::clone(&seen), base.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    if let Some(i) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break req.len(),
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                    .unwrap_or(0);
                while req.len() < head_end + length {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&req);
                let target = line.split(' ').nth(1).unwrap_or("/");
                let path = target.split('?').next().unwrap_or("/").to_owned();
                let sent = String::from_utf8_lossy(&req[head_end..]).into_owned();
                // `/path#needle` answers only a request whose body holds
                // `needle`; the first route that fits wins.
                let (status, body) = routes
                    .iter()
                    .find(|(p, ..)| match p.split_once('#') {
                        Some((p, needle)) => p == path && sent.contains(needle),
                        None => *p == path,
                    })
                    .map(|(_, s, b)| (*s, b.replace("{base}", &at)))
                    .unwrap_or((404, "not found".into()));
                log.lock().unwrap().push((path, sent));
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        (base, seen)
    }

    /// The player's answer for a 17-minute video with these caption tracks.
    pub(crate) fn player(tracks: Value) -> String {
        json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "title": "The essence of calculus",
                "author": "3Blue1Brown",
                "lengthSeconds": "1024",
                "shortDescription": "What might it feel like to invent calculus?\n",
            },
            "captions": { "playerCaptionsTracklistRenderer": { "captionTracks": tracks } },
        })
        .to_string()
    }

    /// A written caption track: lines at 0:14, 0:16, 0:19, 0:46 and 1:02:05.
    pub(crate) const WRITTEN: &str = r#"<?xml version="1.0" encoding="utf-8" ?><timedtext format="3">
<body>
<p t="14980" d="1480">Hey everyone, Grant here.</p>
<p t="16820" d="3008">This is the first video in a series,</p>
<p t="19828" d="3772">and I&#39;ll publish one &amp; then
another.</p>
<p t="46000" d="2000">The goal here is the heart of the subject.</p>
<p t="3725000" d="2000">Past the hour.</p>
</body></timedtext>"#;

    pub(crate) const AUTOMATIC: &str = r#"<?xml version="1.0" encoding="utf-8" ?><timedtext format="3">
<head><ws id="0"/><wp id="1" ap="6"/></head>
<body>
<w t="0" id="1" wp="1" ws="1"/>
<p t="15240" d="3760" w="1"><s>hey</s><s t="120"> everyone</s><s t="640"> grant</s><s t="920"> here</s></p>
<p t="17150" d="1850" w="1" a="1">
</p>
<p t="17160" d="3640" w="1"><s>first</s><s t="240"> video</s></p>
</body></timedtext>"#;

    /// A client that may reach the local server.
    pub(crate) fn web() -> GuardedClient {
        GuardedClient::exempting("127.0.0.1".parse().unwrap()).unwrap()
    }

    /// One item of a playlist's list in the newer shape (`kind`: `VIDEO`).
    pub(crate) fn lockup(kind: &str, id: &str, title: &str, badge: &str) -> Value {
        json!({ "lockupViewModel": {
            "contentId": id,
            "contentType": format!("LOCKUP_CONTENT_TYPE_{kind}"),
            "contentImage": { "thumbnailViewModel": { "overlays": [{
                "thumbnailBottomOverlayViewModel": { "badges": [{
                    "thumbnailBadgeViewModel": { "text": badge }
                }]}
            }]}},
            "metadata": { "lockupMetadataViewModel": { "title": { "content": title } } },
        }})
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn a_link_names_a_video_and_where_in_it() {
        let video = |id: &str, start| {
            Some(Video {
                id: id.to_owned(),
                start,
            })
        };
        for (url, want) in [
            (
                "https://www.youtube.com/watch?v=WUvTyaaNkzM",
                video("WUvTyaaNkzM", 0),
            ),
            (
                "https://youtube.com/watch?feature=share&v=WUvTyaaNkzM&t=754s",
                video("WUvTyaaNkzM", 754),
            ),
            (
                " https://youtu.be/ZK3O402wf1c?t=1h2m3s ",
                video("ZK3O402wf1c", 3723),
            ),
            (
                "https://m.youtube.com/shorts/a-b_c1D2E3F",
                video("a-b_c1D2E3F", 0),
            ),
            (
                "https://www.youtube-nocookie.com/embed/ZK3O402wf1c?start=90",
                video("ZK3O402wf1c", 90),
            ),
            (
                "https://www.youtube.com/live/ZK3O402wf1c?t=12m",
                video("ZK3O402wf1c", 720),
            ),
            // Not one video: a playlist, a playlist embed, a channel, a
            // search, an id of the wrong shape, another site.
            (
                "https://www.youtube.com/playlist?list=PL49CF3715CB9EF31D",
                None,
            ),
            (
                "https://www.youtube.com/embed/videoseries?list=PL49CF",
                None,
            ),
            ("https://www.youtube.com/@3blue1brown", None),
            ("https://www.youtube.com/results?search_query=op+amp", None),
            ("https://www.youtube.com/watch?v=short", None),
            ("https://notyoutube.com/watch?v=WUvTyaaNkzM", None),
            ("https://example.org/watch?v=WUvTyaaNkzM", None),
            ("ftp://youtu.be/WUvTyaaNkzM", None),
        ] {
            assert_eq!(Video::from_url(url), want, "{url}");
        }
        // A `t` that isn't a time is ignored, not an error.
        assert_eq!(
            Video::from_url("https://youtu.be/WUvTyaaNkzM?t=soon"),
            video("WUvTyaaNkzM", 0)
        );
    }

    fn video(start: u64) -> Video {
        Video {
            id: "WUvTyaaNkzM".into(),
            start,
        }
    }

    #[tokio::test]
    async fn a_video_reads_as_what_is_said_tagged_by_time() {
        // A translation, the automatic track and a written track in the
        // language spoken: the written one is read.
        let tracks = json!([
            { "baseUrl": "{base}/captions/de", "languageCode": "de",
              "name": { "runs": [{ "text": "German" }] } },
            { "baseUrl": "{base}/captions/auto", "languageCode": "en", "kind": "asr",
              "name": { "runs": [{ "text": "English (auto-generated)" }] } },
            { "baseUrl": "{base}/captions/en", "languageCode": "en-US",
              "name": { "runs": [{ "text": "English" }] } },
        ]);
        let (base, seen) = serve(vec![
            ("/player", 200, player(tracks)),
            ("/captions/en", 200, WRITTEN.into()),
        ]);
        let text = read(&web(), &video(0), &base, MAX_CHARS).await.unwrap();
        assert!(
            text.starts_with(
                "# The essence of calculus\n\nYouTube video by 3Blue1Brown, 17:04 long: https://www.youtube.com/watch?v=WUvTyaaNkzM\nCaptions: English, written by a person.\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("## Description\n\nWhat might it feel like to invent calculus?\n"),
            "{text}"
        );
        // Lines within thirty seconds share a tag; entities and the line
        // break inside a caption are gone.
        assert!(
            text.ends_with(
                "## Transcript\n\n[0:14] Hey everyone, Grant here. This is the first video in a series, and I'll publish one & then another.\n[0:46] The goal here is the heart of the subject.\n[1:02:05] Past the hour."
            ),
            "{text}"
        );
        // The player was asked for this video as the Android app asks.
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, "/player");
        let asked: Value = serde_json::from_str(&seen[0].1).unwrap();
        assert_eq!(asked["videoId"], "WUvTyaaNkzM");
        assert_eq!(asked["context"]["client"]["clientName"], "ANDROID");
        assert_eq!(seen[1].0, "/captions/en");
    }

    #[tokio::test]
    async fn automatic_captions_are_read_and_say_what_they_are() {
        let tracks = json!([
            { "baseUrl": "{base}/captions/fr", "languageCode": "fr",
              "name": { "simpleText": "French" } },
            { "baseUrl": "{base}/captions/auto", "languageCode": "en", "kind": "asr",
              "name": { "simpleText": "English (auto-generated)" } },
        ]);
        let (base, _) = serve(vec![
            ("/player", 200, player(tracks)),
            ("/captions/auto", 200, AUTOMATIC.into()),
        ]);
        let text = read(&web(), &video(0), &base, MAX_CHARS).await.unwrap();
        assert!(
            text.contains(
                "Captions: English (auto-generated), generated automatically: names and technical terms are often misheard"
            ),
            "{text}"
        );
        assert!(
            text.ends_with("[0:15] hey everyone grant here first video"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn what_cannot_be_read_says_why() {
        let gone = json!({ "playabilityStatus": {
            "status": "ERROR", "reason": "This video is unavailable" } });
        let one = json!([{ "baseUrl": "{base}/captions/empty", "languageCode": "en" }]);
        let (base, _) = serve(vec![
            ("/gone/player", 200, gone.to_string()),
            ("/silent/player", 200, player(json!([]))),
            ("/empty/player", 200, player(one)),
            ("/captions/empty", 200, String::new()),
            ("/html/player", 200, "<html>consent</html>".into()),
        ]);
        let fetch = |route: &'static str| {
            let api = format!("{base}/{route}");
            async move { read(&web(), &video(0), &api, MAX_CHARS).await }
        };
        let err = fetch("gone").await.unwrap_err();
        assert_eq!(err, "YouTube says: This video is unavailable");
        // No captions is not an error: the video's details are still worth
        // having, with the gap stated.
        let text = fetch("silent").await.unwrap();
        assert!(text.contains("# The essence of calculus"), "{text}");
        assert!(!text.contains("Captions:"), "{text}");
        assert!(
            text.ends_with("nothing in it can be quoted or relied on.)"),
            "{text}"
        );
        // A track that comes back empty (the browser-token refusal) and an
        // answer that isn't the player's are errors.
        let err = fetch("empty").await.unwrap_err();
        assert!(err.contains("empty captions"), "{err}");
        let err = fetch("html").await.unwrap_err();
        assert!(err.contains("may have changed"), "{err}");
        let err = fetch("missing").await.unwrap_err();
        assert!(err.contains("404"), "{err}");
    }

    /// A transcript over the cap stops at a time tag and names the link that
    /// continues it; that link's transcript starts where the first stopped.
    #[test]
    fn a_long_transcript_is_cut_at_a_time_and_continued_by_its_link() {
        let details = Details {
            title: "Lecture".into(),
            channel: "MIT".into(),
            seconds: 3000,
            description: String::new(),
            tracks: Vec::new(),
        };
        let track = Track {
            url: String::new(),
            language: "English".into(),
            code: "en".into(),
            auto: false,
        };
        let cues: Vec<Cue> = (0..100)
            .map(|i| Cue {
                at: i * 30_000,
                text: format!("line {i} {}", "word ".repeat(20).trim_end()),
            })
            .collect();
        let first = render(&video(0), &details, Some((&track, &cues)), 1_000);
        let (body, note) = first.rsplit_once("\n\n").unwrap();
        let last = body.lines().last().unwrap();
        let n: u64 = last.split(' ').nth(2).unwrap().parse().unwrap();
        let next = (n + 1) * 30;
        assert!(body.chars().count() < 1_200, "{}", body.len());
        assert_eq!(
            note,
            format!(
                "[truncated at {} of 50:00: fetch https://www.youtube.com/watch?v=WUvTyaaNkzM&t={next}s for the rest]",
                clock(next)
            )
        );

        let from = Video::from_url(note.split(' ').nth(6).unwrap()).unwrap();
        assert_eq!(from.start, next);
        let rest = render(&from, &details, Some((&track, &cues)), usize::MAX);
        assert!(
            rest.contains(&format!(
                "## Transcript from {}\n\n[{}] line {} word",
                clock(next),
                clock(next),
                n + 1
            )),
            "{rest}"
        );
        assert!(rest.contains("] line 99 word"), "{rest}");
        // A start past the last line says so.
        let past = render(&video(4000), &details, Some((&track, &cues)), usize::MAX);
        assert!(past.ends_with("(Nothing is said after 1:06:40.)"), "{past}");
    }

    #[test]
    fn a_link_names_a_playlist_by_its_list() {
        let list = |id: &str| Some(Playlist { id: id.to_owned() });
        for (url, want) in [
            (
                "https://www.youtube.com/playlist?list=PL49CF3715CB9EF31D",
                list("PL49CF3715CB9EF31D"),
            ),
            (
                "https://youtu.be/ZK3O402wf1c?list=PLUl4u3cNGP61Oq3tWYp6V_F-5jb5L2iHb",
                list("PLUl4u3cNGP61Oq3tWYp6V_F-5jb5L2iHb"),
            ),
            (
                "https://www.youtube.com/watch?v=ZK3O402wf1c&list=PL49CF3715CB9EF31D&index=2",
                list("PL49CF3715CB9EF31D"),
            ),
            ("https://www.youtube.com/watch?v=ZK3O402wf1c", None),
            ("https://www.youtube.com/playlist?list=WL", None),
            (
                "https://www.youtube.com/playlist?list=PL49CF3715/../x",
                None,
            ),
            ("https://example.org/playlist?list=PL49CF3715CB9EF31D", None),
        ] {
            assert_eq!(Playlist::from_url(url), want, "{url}");
        }
    }

    /// A "load more" item as each shape spells it.
    fn more_new(token: &str) -> Value {
        json!({ "continuationItemViewModel": { "continuationCommand": { "innertubeCommand": {
            "continuationCommand": { "token": token, "request": "CONTINUATION_REQUEST_TYPE_BROWSE" }
        }}}})
    }

    fn more_old(token: &str) -> Value {
        json!({ "continuationItemRenderer": { "continuationEndpoint": {
            "commandExecutorCommand": { "commands": [
                { "clickTrackingParams": "x" },
                { "continuationCommand": { "token": token } },
            ]}
        }}})
    }

    #[tokio::test]
    async fn a_playlist_lists_its_videos_in_order_across_pages_and_shapes() {
        // The first page in the newer shape: the list, the item that
        // continues it, and beside them things that are neither (a
        // suggested playlist, a "load more" for something else).
        let first = json!({
            "metadata": { "playlistMetadataRenderer": { "title": "18.06 Linear Algebra" } },
            "sidebar": { "videoOwnerRenderer": { "title": { "runs": [{ "text": "by MIT OCW" }] } } },
            "contents": { "sectionListRenderer": { "contents": [
                { "itemSectionRenderer": { "contents": [
                    lockup("VIDEO", "aaaaaaaaaaa", "Lec 1 | Geometry", "39:49"),
                    lockup("VIDEO", "bbbbbbbbbbb", "Lec 2 | Elimination", "47:42"),
                    more_new("NEXT"),
                ]}},
                lockup("PLAYLIST", "PLsuggested", "Another course", "12 videos"),
                more_new("SUGGESTIONS"),
            ]}},
            "panels": [more_old("COMMENTS")],
        });
        // The second in the older shape, repeating a video and offering a
        // third page that holds nothing new.
        let second = json!({ "onResponseReceivedActions": [{ "appendContinuationItemsAction": {
            "continuationItems": [
                { "playlistVideoRenderer": { "videoId": "bbbbbbbbbbb",
                    "title": { "runs": [{ "text": "Lec 2 | Elimination" }] } } },
                { "playlistVideoRenderer": { "videoId": "ccccccccccc",
                    "title": { "runs": [{ "text": "Lec 3 | " }, { "text": "Inverses" }] },
                    "lengthText": { "simpleText": "46:48" } } },
                { "playlistVideoRenderer": { "videoId": "ddddddddddd",
                    "title": { "simpleText": "[Private video]" } } },
                more_old("LAST"),
            ]
        }}]});
        let (base, seen) = serve(vec![
            ("/browse#NEXT", 200, second.to_string()),
            ("/browse#LAST", 200, second.to_string()),
            ("/browse#VLPL49CF3715CB9EF31D", 200, first.to_string()),
            (
                "/gone/browse",
                200,
                json!({ "alerts": [{ "alertRenderer": { "type": "ERROR",
                    "text": { "runs": [{ "text": "The playlist does not exist." }] } } }] })
                .to_string(),
            ),
        ]);
        let list = Playlist {
            id: "PL49CF3715CB9EF31D".into(),
        };
        let info = playlist(&web(), &list, &base).await.unwrap();
        assert_eq!(info.title, "18.06 Linear Algebra");
        assert_eq!(info.owner, "MIT OCW");
        assert!(!info.more);
        let got: Vec<_> = (info.videos.iter())
            .map(|v| (v.id.as_str(), v.title.as_str(), v.length.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("aaaaaaaaaaa", "Lec 1 | Geometry", "39:49"),
                ("bbbbbbbbbbb", "Lec 2 | Elimination", "47:42"),
                ("ccccccccccc", "Lec 3 | Inverses", "46:48"),
                ("ddddddddddd", "[Private video]", ""),
            ]
        );
        // Three requests: the list, its two continuations, and no other.
        let asked: Vec<Value> = (seen.lock().unwrap().iter())
            .map(|(_, body)| serde_json::from_str(body).unwrap())
            .collect();
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert_eq!(asked[0]["context"]["client"]["clientName"], "WEB");
        assert_eq!(asked[1]["continuation"], "NEXT");
        assert_eq!(asked[2]["continuation"], "LAST");
        // The same link through `page_fetch` is this list as text.
        assert_eq!(
            listing_at(&web(), &list, &base).await.unwrap(),
            "# 18.06 Linear Algebra\n\nYouTube playlist by MIT OCW, 4 videos: https://www.youtube.com/playlist?list=PL49CF3715CB9EF31D\n\n1. Lec 1 | Geometry (39:49) https://www.youtube.com/watch?v=aaaaaaaaaaa\n2. Lec 2 | Elimination (47:42) https://www.youtube.com/watch?v=bbbbbbbbbbb\n3. Lec 3 | Inverses (46:48) https://www.youtube.com/watch?v=ccccccccccc\n4. [Private video] https://www.youtube.com/watch?v=ddddddddddd"
        );

        let err = playlist(&web(), &list, &format!("{base}/gone"))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "the playlist can't be read: The playlist does not exist."
        );
    }

    #[tokio::test]
    async fn a_search_lists_videos_with_what_youtube_says_of_them() {
        let results = json!({ "contents": { "sectionListRenderer": { "contents": [
            { "itemSectionRenderer": { "contents": [
                { "videoRenderer": {
                    "videoId": "B_V9fF7tqn0",
                    "title": { "runs": [{ "text": "Negative Feedback in Op-Amps" }] },
                    "ownerText": { "runs": [{ "text": "All About Circuits" }] },
                    "lengthText": { "simpleText": "2:46" },
                    "viewCountText": { "simpleText": "13,111 views" },
                    "publishedTimeText": { "simpleText": "6 years ago" },
                }},
                { "channelRenderer": { "title": { "simpleText": "A channel" } } },
                // A live stream has no length or age.
                { "videoRenderer": {
                    "videoId": "ua4eMZTxpQ0",
                    "title": { "runs": [{ "text": "Feedback" }] },
                    "ownerText": { "runs": [{ "text": "Khan Academy" }] },
                    "viewCountText": { "runs": [{ "text": "12" }, { "text": " watching" }] },
                }},
            ]}},
        ]}}});
        let (base, seen) = serve(vec![
            ("/search#op amp feedback", 200, results.to_string()),
            (
                "/search#nothing",
                200,
                json!({ "contents": {} }).to_string(),
            ),
            ("/search", 200, json!({ "error": {} }).to_string()),
        ]);
        let text = search_at(&web(), "op amp feedback", &base).await.unwrap();
        assert_eq!(
            text,
            "[1] Negative Feedback in Op-Amps\n    https://www.youtube.com/watch?v=B_V9fF7tqn0\n    All About Circuits · 2:46 · 13,111 views · 6 years ago\n[2] Feedback\n    https://www.youtube.com/watch?v=ua4eMZTxpQ0\n    Khan Academy · 12 watching"
        );
        let asked: Value = serde_json::from_str(&seen.lock().unwrap()[0].1).unwrap();
        assert_eq!(asked["query"], "op amp feedback");
        assert_eq!(
            search_at(&web(), "nothing", &base).await.unwrap(),
            "No videos found for `nothing`."
        );
        let err = search_at(&web(), "anything else", &base).await.unwrap_err();
        assert!(err.contains("may have changed"), "{err}");
    }

    /// YouTube's file server in small: a one-byte range request is answered
    /// with the file's size, a `range=a-b` in the link with those bytes.
    /// The first request for the piece that starts at byte 10 breaks off
    /// after three bytes, as a connection YouTube drops does. Returns the
    /// base URL and each request's target (plus ` ranged` when it carried a
    /// `Range` header).
    fn file_server(body: &'static [u8]) -> (String, Seen) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Default::default();
        let log = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
                let target = head.split(' ').nth(1).unwrap_or("/").to_owned();
                let ranged = head.contains("\r\nrange: bytes=0-0\r\n");
                let asked = target.split("range=").nth(1).and_then(|range| {
                    let (from, to) = range.split_once('-')?;
                    Some((from.parse::<usize>().ok()?, to.parse::<usize>().ok()?))
                });
                let (status, extra, part) = match (ranged, asked) {
                    (true, _) => (
                        206,
                        format!("content-range: bytes 0-0/{}\r\n", body.len()),
                        &body[..1],
                    ),
                    (false, Some((from, to))) => (200, String::new(), &body[from..=to]),
                    (false, None) => (200, String::new(), body),
                };
                let note = if ranged { " ranged" } else { "" };
                let mut log = log.lock().unwrap();
                let breaks =
                    target.ends_with("range=10-19") && !log.iter().any(|(seen, _)| *seen == target);
                log.push((format!("{target}{note}"), String::new()));
                drop(log);
                let head = format!(
                    "HTTP/1.1 {status} X\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n",
                    part.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(if breaks { &part[..3] } else { part });
            }
        });
        (base, seen)
    }

    async fn scratch(name: &str) -> (std::path::PathBuf, tokio::fs::File) {
        let path = std::env::temp_dir().join(format!("lh-yt-{name}-{}", std::process::id()));
        let file = tokio::fs::File::create(&path).await.unwrap();
        (path, file)
    }

    #[tokio::test]
    async fn a_video_file_is_fetched_in_pieces_past_a_break_and_refused_when_too_large() {
        const FILE: &[u8] = b"0123456789abcdefghijKLMNO";
        let (base, seen) = file_server(FILE);
        let url = format!("{base}/videoplayback?itag=18");
        let (path, mut file) = scratch("pieces").await;
        let got = fetch_in(&web(), &url, &mut file, 25, 10).await.unwrap();
        drop(file);
        assert_eq!(got, 25);
        assert_eq!(std::fs::read(&path).unwrap(), FILE);
        // The size first, then pieces; the one that broke off after three
        // bytes is continued from the fourth, not asked for again.
        let asked: Vec<String> = (seen.lock().unwrap().drain(..))
            .map(|(target, _)| target)
            .collect();
        assert_eq!(
            asked,
            [
                "/videoplayback?itag=18 ranged",
                "/videoplayback?itag=18&range=0-9",
                "/videoplayback?itag=18&range=10-19",
                "/videoplayback?itag=18&range=13-22",
                "/videoplayback?itag=18&range=23-24",
            ]
        );
        // One byte over the limit: refused on its size, nothing fetched.
        let (large, mut file) = scratch("large").await;
        let err = fetch_in(&web(), &url, &mut file, 24, 10).await.unwrap_err();
        assert_eq!(err, Stopped::TooLarge(Some(25)));
        assert_eq!(seen.lock().unwrap().len(), 1);
        for scratch in [path, large] {
            let _ = std::fs::remove_file(scratch);
        }
    }
}
