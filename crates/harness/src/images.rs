//! Images from the web: found, downloaded through the URL guard, and
//! embedded as `data:` URIs (the only image source the artifact sanitizer
//! and the view CSP allow, so nothing is fetched when a figure is shown).
//!
//! Two users share the code here:
//!
//! - the `live-search` plugin (`plugins/native/live_search.rs`), which shows
//!   a numbered grid of up to six images and splits [`EMBED_BUDGET`] across
//!   them, and the `image-set` plugin, which encodes its set images with
//!   [`encode_fit`];
//! - the core tools [`SEARCH_TOOL`] and [`SHOW_TOOL`], offered to the tutor
//!   and the coach exactly where a drawing question is
//!   (`Harness::draw_available`, `docs/learning-system.md` §16).
//!
//! **The core tools.** `image_search { query }` returns up to
//! [`CANDIDATES`] candidates to the model alone: each picture as an image
//! block after the tool result ([`candidate_blocks`], called from
//! `replay::conversation_with`) and its caption, source page and credit as
//! text. The learner is shown nothing. `image_show { image }` puts one
//! candidate in front of the learner as an ordinary artifact whose fallback
//! SVG embeds it, with its source and credit; the picture then follows that
//! result as the learner sees it ([`shown_blocks`]). The agent has to look
//! before it shows, because a rubric about a picture can only be written by
//! an agent that saw the picture.
//!
//! **Where candidates live.** In this process's memory ([`Held`]), the last
//! [`HELD`] of them, keyed by a hash of the embedded bytes. Nothing a search
//! found is written to the data repo, so pictures the learner never saw are
//! not synced and not kept. The cost: after a restart, or when the session
//! is opened on another device, a candidate is gone. Replay then says so in
//! place of the picture and `image_show` refuses the id with the reason;
//! the agent searches again. The chosen image is in the artifact, which is
//! in the session log, so it survives both.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use providers::ContentBlock;
use research_search::{Endpoints, ImageSource};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::agent::{clip, done, refuse, Exec};
use crate::attachments::NO_VISION;
use crate::sessions::{self, Op};
use crate::tools::req_str;
use crate::web::GuardedClient;
use crate::{lock, now_iso, Harness};

/// Longest side of an image that shares a figure with others.
pub const DISPLAY_PX: u32 = 360;
/// Longest side of an image shown alone.
pub const SINGLE_PX: u32 = 1024;
/// Total bytes of `data:` URIs one figure may embed: under the 256 KiB caps
/// on the fallback SVG and on artifact data, with room for the markup.
pub const EMBED_BUDGET: usize = 232 * 1024;
/// Longest sides tried below the wanted one, in order, when an image must
/// shrink to its budget.
const SIDES: [u32; 10] = [800, 640, 512, DISPLAY_PX, 280, 220, 170, 130, 100, 80];
/// Largest image download.
const MAX_DOWNLOAD_BYTES: usize = 4 * 1024 * 1024;

/// The core tool that searches. Replay knows both tools by name.
pub(crate) const SEARCH_TOOL: &str = "image_search";
/// The core tool that shows one candidate to the learner.
pub(crate) const SHOW_TOOL: &str = "image_show";
/// Candidates one search returns.
pub const CANDIDATES: usize = 4;
/// Searches one agent turn may run, failed ones included.
pub const SEARCHES_PER_TURN: usize = 2;
/// Candidates kept in memory: six full searches.
pub const HELD: usize = 24;
/// Longest side of a candidate as the model is sent it.
pub const LOOK_PX: u32 = 512;

/// Starts the line of a search result that names its candidates;
/// [`candidate_blocks`] reads it back.
const CANDIDATES_LINE: &str = "candidates: ";
/// Starts the line of a show result that names the artifact;
/// [`shown_blocks`] reads it back.
const SHOWN_LINE: &str = "shown: ";
/// What stands in for a candidate this process no longer holds.
const GONE: &str = "no longer held on this device; search again to see it";
/// What stands in for a candidate in a request of an agent that chooses no
/// image (the planner reading the tutor's conversation).
const NOT_YOURS: &str = "a candidate of the tutor's image search, not sent here";

pub(crate) fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// An image as opaque RGB. Transparent parts become white: a line drawing
/// on a transparent ground would otherwise turn black on black as a JPEG.
fn on_white(img: &image::DynamicImage) -> image::RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let a = u32::from(a);
        let over = |c: u8| ((u32::from(c) * a + 255 * (255 - a)) / 255) as u8;
        image::Rgb([over(r), over(g), over(b)])
    })
}

fn jpeg(picture: &image::RgbImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode_image(picture)
        .map_err(|e| format!("the image can't be re-encoded ({e})"))?;
    Ok(out)
}

/// Image bytes as a `data:` URI of at most `budget` bytes. A PNG or JPEG
/// that is small enough in both pixels (`max_side`) and bytes is kept as it
/// is; otherwise it becomes a JPEG at `max_side`, or at the largest of
/// [`SIDES`] below it that fits. GIF and WebP (not decodable here) are kept
/// only when they fit.
pub(crate) fn encode_fit(
    bytes: &[u8],
    mime: &str,
    budget: usize,
    max_side: u32,
) -> Result<String, String> {
    let uri_len = |n: usize, mime: &str| "data:;base64,".len() + mime.len() + n.div_ceil(3) * 4;
    if !matches!(mime, "image/png" | "image/jpeg") {
        if uri_len(bytes.len(), mime) <= budget {
            return Ok(format!("data:{mime};base64,{}", B64.encode(bytes)));
        }
        return Err("a GIF or WebP image too large to show here; use a PNG or JPEG".into());
    }
    let img =
        image::load_from_memory(bytes).map_err(|e| format!("the image can't be decoded ({e})"))?;
    let longest = img.width().max(img.height());
    if longest <= max_side && uri_len(bytes.len(), mime) <= budget {
        return Ok(format!("data:{mime};base64,{}", B64.encode(bytes)));
    }
    let sides = std::iter::once(max_side).chain(SIDES.into_iter().filter(|s| *s < max_side));
    for side in sides {
        let side = side.min(longest);
        let out = jpeg(&on_white(&img.thumbnail(side, side)))?;
        if uri_len(out.len(), "image/jpeg") <= budget {
            return Ok(format!("data:image/jpeg;base64,{}", B64.encode(&out)));
        }
    }
    Err("the image can't be shrunk enough to show here".into())
}

/// How large the images of one search are wanted.
#[derive(Debug, Clone, Copy)]
pub struct Fit {
    /// Bytes one image's `data:` URI may take.
    pub budget: usize,
    /// Longest side of an embedded image.
    pub max_side: u32,
    /// Thumbnail width asked of a service that sizes its thumbnails.
    pub width: u32,
}

impl Fit {
    /// One of `count` images of a grid figure.
    pub fn grid(count: usize) -> Self {
        Self {
            budget: EMBED_BUDGET / count.max(1),
            max_side: DISPLAY_PX,
            width: 480,
        }
    }

    /// An image shown alone: the whole artifact budget.
    pub const SINGLE: Self = Self {
        budget: EMBED_BUDGET,
        max_side: SINGLE_PX,
        width: SINGLE_PX,
    };
}

/// The network side of image search, separate from its users so tests can
/// point it at local servers.
#[derive(Clone)]
pub struct Finder {
    /// For the search APIs (fixed hosts, not model-chosen URLs).
    pub client: providers::Client,
    /// For every model- or result-chosen URL.
    pub web: GuardedClient,
    pub endpoints: Endpoints,
    /// Search keys saved in Settings, shared with the host.
    pub keys: research_search::Keys,
}

/// One downloaded image, ready to embed.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub source: ImageSource,
    pub data_uri: String,
}

impl Finder {
    /// Download one image through the guard (PNG, JPEG, GIF or WebP by
    /// content) and encode it as a `data:` URI that fits `fit`.
    async fn download(&self, url: &str, fit: Fit) -> Result<String, String> {
        let (resp, _) = self.web.get(url).await?;
        let (bytes, capped) = crate::web::read_body(resp, MAX_DOWNLOAD_BYTES).await?;
        if capped {
            return Err("image over the 4 MiB download cap".into());
        }
        let mime = image_mime(&bytes).ok_or("not a PNG, JPEG, GIF or WebP image")?;
        tokio::task::spawn_blocking(move || encode_fit(&bytes, mime, fit.budget, fit.max_side))
            .await
            .map_err(|e| format!("image encoding failed ({e})"))?
    }

    /// One hit's image. Where more than a grid cell is wanted and the
    /// service's thumbnail has a fixed small size, the original is tried
    /// first and the thumbnail stands in when it fails (too large, not an
    /// image, refused by its host).
    async fn fetch(&self, source: &ImageSource, fit: Fit) -> Result<String, String> {
        if fit.max_side > DISPLAY_PX {
            if let Some(full) = &source.full_url {
                if let Ok(uri) = self.download(full, fit).await {
                    return Ok(uri);
                }
            }
        }
        self.download(&source.image_url, fit).await
    }

    /// Search and download up to `count` images, in search order. Twice
    /// `count` hits are asked for and every hit downloads at once; a hit
    /// whose download fails is skipped and named in the second list, so a
    /// dead thumbnail doesn't sink the call.
    pub async fn find(
        &self,
        query: &str,
        count: usize,
        fit: Fit,
    ) -> Result<(Vec<Fetched>, Vec<String>), String> {
        let resp = research_search::search_images(
            &self.client,
            query,
            count * 2,
            fit.width,
            &self.endpoints,
            &self.keys,
        )
        .await
        .map_err(|e| format!("image search failed: {e}"))?;
        let mut downloads = tokio::task::JoinSet::new();
        for (i, source) in resp.images.iter().enumerate() {
            let this = self.clone();
            let source = source.clone();
            downloads.spawn(async move { (i, this.fetch(&source, fit).await) });
        }
        let mut results: Vec<Option<Result<String, String>>> = vec![None; resp.images.len()];
        while let Some(done) = downloads.join_next().await {
            if let Ok((i, r)) = done {
                results[i] = Some(r);
            }
        }
        let mut found = Vec::new();
        let mut failed = Vec::new();
        for (source, result) in resp.images.into_iter().zip(results) {
            if found.len() == count {
                break;
            }
            match result.unwrap_or_else(|| Err("download task failed".into())) {
                Ok(data_uri) => found.push(Fetched { source, data_uri }),
                Err(e) => failed.push(format!("{} ({e})", source.page_url)),
            }
        }
        if found.is_empty() {
            return Err(format!(
                "no image could be downloaded: {}",
                failed.join("; ")
            ));
        }
        Ok((found, failed))
    }
}

/// Text for a figure or a result as one line: whitespace runs become one
/// space, and control characters (which XML refuses) are dropped.
fn one_line(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `(media type, base64)` of a `data:` URI made by [`encode_fit`].
fn uri_parts(uri: &str) -> Option<(&str, &str)> {
    uri.strip_prefix("data:")?.split_once(";base64,")
}

/// One image a search found, held until the agent shows it or it ages out.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// `img-` and ten hex digits of the SHA-256 of [`Candidate::data_uri`]:
    /// an id names these exact bytes, so a stale id can be refused and can
    /// never show another picture.
    pub id: String,
    pub source: ImageSource,
    /// The image as the learner will get it.
    pub data_uri: String,
    /// Pixel size of that image, when it could be read.
    size: Option<(u32, u32)>,
    /// `(media type, base64)` of the picture the model is sent: the image
    /// itself, or a JPEG of at most [`LOOK_PX`] when it is larger.
    look: (String, String),
}

impl Candidate {
    /// Decodes the image once, for its size and the model's smaller copy.
    pub fn new(fetched: Fetched) -> Self {
        let Fetched { source, data_uri } = fetched;
        let id = {
            let digest = Sha256::digest(data_uri.as_bytes());
            let hex: String = digest[..5].iter().map(|b| format!("{b:02x}")).collect();
            format!("img-{hex}")
        };
        let (mime, b64) = uri_parts(&data_uri).unwrap_or_default();
        let mut size = None;
        let mut look = (mime.to_owned(), b64.to_owned());
        if let Ok(bytes) = B64.decode(b64) {
            match mime {
                "image/png" | "image/jpeg" => {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        size = Some((img.width(), img.height()));
                        if img.width().max(img.height()) > LOOK_PX {
                            if let Ok(small) = jpeg(&on_white(&img.thumbnail(LOOK_PX, LOOK_PX))) {
                                look = ("image/jpeg".into(), B64.encode(small));
                            }
                        }
                    }
                }
                // A GIF states its canvas size in its header.
                "image/gif" if bytes.len() >= 10 => {
                    let side =
                        |at: usize| u32::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
                    size = Some((side(6), side(8))).filter(|(w, h)| *w > 0 && *h > 0);
                }
                _ => {}
            }
        }
        Self {
            id,
            source,
            data_uri,
            size,
            look,
        }
    }
}

/// The candidates this process holds, oldest first.
#[derive(Default)]
pub struct Held(Mutex<VecDeque<Arc<Candidate>>>);

impl Held {
    /// Keeps `candidate` as the newest; the oldest goes once [`HELD`] are
    /// kept. The same image found again moves to the newest place.
    pub fn keep(&self, candidate: Candidate) {
        let mut held = lock(&self.0);
        held.retain(|c| c.id != candidate.id);
        while held.len() >= HELD {
            held.pop_front();
        }
        held.push_back(Arc::new(candidate));
    }

    pub fn get(&self, id: &str) -> Option<Arc<Candidate>> {
        lock(&self.0).iter().find(|c| c.id == id).cloned()
    }
}

/// The host of a source page, for a credit line that stays short.
fn host(page_url: &str) -> String {
    reqwest::Url::parse(page_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Whose picture it is, as the source reports it.
fn credit_line(source: &ImageSource) -> String {
    let credit = source
        .credit
        .as_deref()
        .map(one_line)
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "credit not reported by the source".into());
    match host(&source.page_url) {
        h if h.is_empty() => format!("Image: {credit}"),
        h => format!("Image: {credit} · {h}"),
    }
}

/// Width of a shown figure in its own units, and the tallest its picture is
/// drawn. Text is set at 16 units, so it reads at about 14 px in a 700 px
/// column. A picture is drawn at its own pixel size, or smaller to fit these
/// bounds, never larger: a search thumbnail enlarged is only blurrier.
const FIGURE_W: f64 = 800.0;
const FIGURE_MAX_H: f64 = 1000.0;
const LINE_H: f64 = 24.0;
/// Longest caption and credit line under a shown image, in characters.
const LINE_CHARS: usize = 76;

/// The figure of one shown image: the picture on white, at its own size
/// (shrunk to the figure's width and height when larger), and under it the
/// source's caption (unless withheld) and
/// the credit line. The UI shows the same lines as text beside the figure
/// (`ui/artifacts.js`); they are in the SVG so that the fallback alone, and
/// the picture a learner draws on, still say whose image it is.
pub(crate) fn figure_svg(c: &Candidate, caption: bool) -> String {
    let (iw, ih) = c.size.map_or((4.0, 3.0), |(w, h)| {
        (f64::from(w.max(1)), f64::from(h.max(1)))
    });
    // An image of unknown size (a WebP) fills the figure as a 4:3 guess.
    let k = (FIGURE_W / iw).min(FIGURE_MAX_H / ih);
    let k = if c.size.is_some() { k.min(1.0) } else { k };
    let (w, h) = ((iw * k).round().max(1.0), (ih * k).round().max(1.0));
    let x = ((FIGURE_W - w) / 2.0).round();
    let mut lines = Vec::new();
    if caption {
        lines.push(clip(&one_line(&c.source.caption), LINE_CHARS));
    }
    lines.push(clip(&credit_line(&c.source), LINE_CHARS));
    let height = h + 8.0 + LINE_H * lines.len() as f64;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {FIGURE_W} {height}" width="{FIGURE_W}" height="{height}" font-family="sans-serif" font-size="16">"#
    );
    let _ = write!(
        svg,
        r##"<rect x="{x}" y="0" width="{w}" height="{h}" fill="#ffffff"/><image x="{x}" y="0" width="{w}" height="{h}" preserveAspectRatio="xMidYMid meet" href="{}"/>"##,
        esc(&c.data_uri)
    );
    for (i, line) in lines.iter().enumerate() {
        let _ = write!(
            svg,
            r#"<text x="0" y="{}" fill="currentColor">{}</text>"#,
            h + 8.0 + LINE_H * (i as f64) + 17.0,
            esc(line)
        );
    }
    svg.push_str("</svg>");
    svg
}

/// What the model reads after a search: one entry per candidate, and the
/// [`CANDIDATES_LINE`] the pictures are rebuilt from.
fn listing(query: &str, candidates: &[Candidate], failed: &[String]) -> String {
    let mut out = format!(
        "{} candidate image(s) for \"{query}\" follow this result, for you only: the learner has been shown nothing. Look at each picture before you choose. Captions, source pages and credits are what the source reports; nothing has checked them.\n",
        candidates.len()
    );
    for c in candidates {
        let _ = write!(
            out,
            "[{}] {}\n    source: {}\n",
            c.id,
            one_line(&c.source.caption),
            c.source.page_url
        );
        match &c.source.credit {
            Some(credit) => {
                let _ = writeln!(out, "    credit: {}", one_line(credit));
            }
            None => out.push_str("    credit: not reported\n"),
        }
    }
    if !failed.is_empty() {
        let _ = writeln!(out, "Skipped (download failed): {}", failed.join("; "));
    }
    let ids: Vec<&str> = candidates.iter().map(|c| c.id.as_str()).collect();
    let _ = write!(
        out,
        "To put one in front of the learner, call {SHOW_TOOL} with its id. Candidates are held in the app's memory only: after a restart, or on another device, search again.\n{CANDIDATES_LINE}{}",
        json!(ids)
    );
    out
}

/// What the model gets after a search result: per candidate, one line and
/// its picture, or a line saying why it isn't there (`withheld`: the model
/// can't see images, or the search's section is done; or this process no
/// longer holds it; or `held` is `None`, for an agent that chooses no
/// image). Empty for any other text. The withheld rules are those of a
/// learner's drawing (`attachments::sketch_blocks`).
pub(crate) fn candidate_blocks(
    held: Option<&Held>,
    withheld: Option<&str>,
    content: &str,
) -> Vec<ContentBlock> {
    let Some(ids) = content
        .lines()
        .find_map(|l| l.strip_prefix(CANDIDATES_LINE))
        .and_then(|l| serde_json::from_str::<Vec<String>>(l).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in ids {
        let found = match withheld {
            None => held.and_then(|h| h.get(&id)),
            Some(_) => None,
        };
        match found {
            Some(c) => {
                out.push(ContentBlock::text(format!("[candidate image `{id}`]")));
                out.push(ContentBlock::Image {
                    media_type: c.look.0.clone(),
                    data: c.look.1.clone(),
                });
            }
            None => out.push(ContentBlock::text(format!(
                "[candidate image `{id}`] ({})",
                withheld.unwrap_or(if held.is_some() { GONE } else { NOT_YOURS })
            ))),
        }
    }
    out
}

/// The embedded raster images of a figure, in document order, each as
/// `(media type, base64)`.
fn embedded_all(svg: &str) -> Vec<(String, String)> {
    const OPEN: &str = "href=\"data:image/";
    let mut out = Vec::new();
    let mut rest = svg;
    while let Some(found) = rest.find(OPEN) {
        let at = found + "href=\"".len();
        let Some(len) = rest[at..].find('"') else {
            break;
        };
        if let Some((mime, b64)) = uri_parts(&rest[at..at + len]) {
            out.push((mime.to_owned(), b64.to_owned()));
        }
        rest = &rest[at + len..];
    }
    out
}

/// The embedded raster image of a shown figure, as `(media type, base64)`.
fn embedded(svg: &str) -> Option<(String, String)> {
    embedded_all(svg).into_iter().next()
}

/// The `live-search` plugin's tool that shows the learner a numbered grid
/// of images. Replay knows it by name, as it knows the core tools.
pub(crate) const GRID_TOOL: &str = "live_search_images";

/// What the model gets after a grid's result: each picture of the figure,
/// numbered as the learner sees it, read from the artifact in the session
/// log; or a line saying why they aren't sent. The grid reaches the learner
/// with the call, so the agent looks at what it has already shown: enough
/// to ask only about what is in a picture, not to choose before showing
/// (that is [`SEARCH_TOOL`] and [`SHOW_TOOL`]). Empty for a result that
/// names no figure.
pub(crate) fn grid_blocks(ops: &[Op], withheld: Option<&str>, content: &str) -> Vec<ContentBlock> {
    let Some(id) = crate::artifacts::placed_id(content) else {
        return Vec::new();
    };
    let pictures = match withheld {
        None => ops
            .iter()
            .find_map(|o| match o {
                Op::Artifact(a) if a.artifact_id == id => Some(embedded_all(&a.fallback_svg)),
                _ => None,
            })
            .unwrap_or_default(),
        Some(_) => Vec::new(),
    };
    if pictures.is_empty() {
        return vec![ContentBlock::text(format!(
            "[the images of figure `{id}`] ({})",
            withheld.unwrap_or("not in this session's log")
        ))];
    }
    let mut out = Vec::with_capacity(pictures.len() * 2);
    for (i, (media_type, data)) in pictures.into_iter().enumerate() {
        out.push(ContentBlock::text(format!(
            "[image {} of figure `{id}`, as the learner sees it]",
            i + 1
        )));
        out.push(ContentBlock::Image { media_type, data });
    }
    out
}

/// What the model gets after a show result: the picture as the learner has
/// it, read from the artifact in the session log (so it is there after a
/// restart and on every device), or a line saying why it isn't sent. Empty
/// for any other text.
pub(crate) fn shown_blocks(ops: &[Op], withheld: Option<&str>, content: &str) -> Vec<ContentBlock> {
    let Some(id) = content
        .lines()
        .find_map(|l| l.strip_prefix(SHOWN_LINE))
        .map(str::trim)
    else {
        return Vec::new();
    };
    let image = match withheld {
        None => ops.iter().find_map(|o| match o {
            Op::Artifact(a) if a.artifact_id == id => embedded(&a.fallback_svg),
            _ => None,
        }),
        Some(_) => None,
    };
    match image {
        Some((media_type, data)) => vec![
            ContentBlock::text(format!("[figure `{id}` as the learner sees it]")),
            ContentBlock::Image { media_type, data },
        ],
        None => vec![ContentBlock::text(format!(
            "[figure `{id}`] ({})",
            withheld.unwrap_or(NO_VISION)
        ))],
    }
}

/// Who shows an image, and whether it can be drawn on: what the result of
/// [`SHOW_TOOL`] tells the agent to do with the figure.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Shower {
    /// The practice coach; otherwise the tutor.
    pub coach: bool,
    /// The drawing format is offered, so the figure can be a `figure`.
    pub draw: bool,
}

impl Harness {
    /// A new agent turn starts in `session_id`: its searches are counted
    /// from here ([`SEARCHES_PER_TURN`]).
    pub(crate) fn image_turn_start(&self, session_id: &str) {
        lock(&self.image_searches).remove(session_id);
    }

    /// Point web image search at a local stand-in at `base` (Brave images
    /// under `/brave/images`, Commons under `/commons/api.php`) and let
    /// downloads reach 127.0.0.1. How tests run without the network. Not for
    /// the app.
    #[doc(hidden)]
    pub fn stand_in_image_search(&self, base: &str) -> Result<(), crate::Error> {
        let loopback = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        *lock(&self.image_finder) = Finder {
            client: self.client.clone(),
            web: GuardedClient::exempting(loopback).map_err(crate::Error::Invalid)?,
            endpoints: Endpoints::local(base),
            keys: self.search_keys.clone(),
        };
        Ok(())
    }

    /// `image_search`: candidates for the agent to look at. Nothing is
    /// written but the tool ops; the learner is shown nothing.
    pub(crate) async fn image_search(&self, session_id: &str, args: &Value) -> Exec {
        let name = SEARCH_TOOL;
        let query = match req_str(args, "query") {
            Ok(q) => clip(&one_line(q), 200),
            Err(e) => return refuse(name, e),
        };
        {
            let mut turns = lock(&self.image_searches);
            let ran = turns.entry(session_id.to_owned()).or_default();
            if *ran >= SEARCHES_PER_TURN {
                return refuse(
                    name,
                    format!(
                        "this turn has already searched {SEARCHES_PER_TURN} times. Choose from the candidates you were sent, or go on without an image"
                    ),
                );
            }
            *ran += 1;
        }
        let finder = lock(&self.image_finder).clone();
        let (fetched, failed) = match finder.find(&query, CANDIDATES, Fit::SINGLE).await {
            Ok(found) => found,
            Err(e) => {
                return refuse(
                    name,
                    format!(
                        "{e}. Nothing was shown to the learner. Search once more with other words (the plain name of the thing, as an encyclopedia files it), or go on without an image"
                    ),
                )
            }
        };
        let made = tokio::task::spawn_blocking(move || {
            fetched
                .into_iter()
                .map(Candidate::new)
                .collect::<Vec<Candidate>>()
        })
        .await;
        let candidates = match made {
            Ok(candidates) => candidates,
            Err(e) => return refuse(name, format!("the images couldn't be read ({e})")),
        };
        let text = listing(&query, &candidates, &failed);
        for candidate in candidates {
            self.image_candidates.keep(candidate);
        }
        done(text)
    }

    /// `image_show`: one candidate becomes a figure of the session, an
    /// ordinary artifact whose fallback SVG embeds the image. The same
    /// image shown again the same way is the figure it already is: a
    /// repeated call adds nothing to the lesson or the log. `shower` picks
    /// the sentences that say how the figure is used next.
    pub(crate) fn image_show(&self, session_id: &str, args: &Value, shower: Shower) -> Exec {
        let name = SHOW_TOOL;
        let id = match req_str(args, "image") {
            Ok(id) => id,
            Err(e) => return refuse(name, e),
        };
        let Some(candidate) = self.image_candidates.get(id) else {
            return refuse(
                name,
                format!(
                    "`{}` is not an image this app still holds. Candidates live in memory (the last {HELD}) and are gone after a restart or on another device. Call {SEARCH_TOOL} again and choose from its result; nothing was shown",
                    clip(id, 40)
                ),
            );
        };
        let caption = args.get("hideCaption").and_then(Value::as_bool) != Some(true);
        let svg = match crate::artifacts::sanitize_svg(&figure_svg(&candidate, caption)) {
            Ok(svg) => svg,
            Err(e) => return refuse(name, e),
        };
        let source = &candidate.source;
        let shown_caption = caption.then(|| one_line(&source.caption));
        let already = match self.store.ops(session_id) {
            Ok(ops) => ops.iter().find_map(|o| match o {
                Op::Artifact(a)
                    if a.plugin_id == crate::artifacts::CORE && a.fallback_svg == svg =>
                {
                    Some(a.artifact_id.clone())
                }
                _ => None,
            }),
            Err(e) => return refuse(name, format!("couldn't read the session ({e})")),
        };
        let new = already.is_none();
        let artifact_id = already.unwrap_or_else(|| ulid::Ulid::new().to_string());
        let mut data = json!({
            "title": shown_caption
                .as_deref()
                .map_or_else(|| "Image from the web".to_owned(), |c| clip(c, 80)),
            "image": {
                "caption": shown_caption,
                "pageUrl": source.page_url,
                "imageUrl": source.image_url,
                "credit": source.credit.as_deref().map(one_line),
            },
        });
        // Only its SVG: no plugin view draws it and it takes no view answer.
        data[crate::artifacts::STATIC] = json!(true);
        let op = sessions::ArtifactOp {
            op_id: sessions::op_id(),
            at: now_iso(),
            artifact_id: artifact_id.clone(),
            plugin_id: crate::artifacts::CORE.into(),
            plugin_version: String::new(),
            package_hash: String::new(),
            tool: name.into(),
            input: args.clone(),
            data,
            fallback_svg: svg,
            platforms: None,
        };
        if new {
            if let Err(e) = self.append(session_id, Op::Artifact(op)) {
                return refuse(name, format!("couldn't store the figure ({e})"));
            }
        }
        let credit = credit_line(source);
        let said = match &shown_caption {
            Some(c) => format!("its caption (\"{}\") and \"{credit}\"", clip(c, LINE_CHARS)),
            None => format!("\"{credit}\" and no caption"),
        };
        let mut next = crate::artifacts::placement_line(&artifact_id);
        if shower.coach {
            next.push_str(" (in the problem's statement, or in your message)");
        }
        if shower.draw {
            let _ = write!(
                next,
                "\nTo have the learner draw on it, give `figure: \"{artifact_id}\"` in {}",
                if shower.coach {
                    "problem_commit with `type: \"draw\"`: the app then shows it under the statement and lays it under their strokes."
                } else {
                    "question_ask with `format: \"draw\"`."
                }
            );
        }
        let has = if new { "now has" } else { "already has" };
        done(format!(
            "The learner {has} this image as a figure, with {said} under it. The picture follows this result as they see it; write about it only what you can see in it.\n{next}\n{SHOWN_LINE}{artifact_id}"
        ))
    }
}

/// Stand-ins for the image services, for this crate's tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use serde_json::{json, Value};

    /// A loopback HTTP server: `path` (query string ignored) → (status,
    /// content type, body). `{base}` in a body becomes the server's base URL.
    pub(crate) fn serve(routes: Vec<(&'static str, u16, &'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Vec<_> = routes
            .into_iter()
            .map(|(p, s, t, b)| {
                let b = match String::from_utf8(b.clone()) {
                    Ok(text) => text.replace("{base}", &base).into_bytes(),
                    Err(_) => b,
                };
                (p, s, t, b)
            })
            .collect();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&req)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let path = line
                    .split(' ')
                    .nth(1)
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_owned();
                let (status, ctype, body) = routes
                    .iter()
                    .find(|(p, ..)| *p == path)
                    .map(|(_, s, t, b)| (*s, *t, b.clone()))
                    .unwrap_or((404, "text/plain", b"not found".to_vec()));
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        base
    }

    /// A PNG of the given size: a smooth gradient, or noise that does not
    /// compress.
    pub(crate) fn png(w: u32, h: u32, noisy: bool) -> Vec<u8> {
        let mut s: u32 = 0x9E37_79B9;
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            if !noisy {
                return image::Rgb([x as u8, y as u8, 90]);
            }
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let b = s.to_le_bytes();
            image::Rgb([b[0], b[1], b[2]])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// One page of a Commons answer; its thumbnail is `{base}{path}`.
    pub(crate) fn commons_page(
        index: u32,
        title: &str,
        mime: &str,
        path: &str,
        desc: &str,
    ) -> Value {
        json!({
            "index": index,
            "title": format!("File:{title}"),
            "imageinfo": [{
                "mime": mime,
                "url": format!("{{base}}/orig{path}"),
                "thumburl": format!("{{base}}{path}"),
                "descriptionurl": format!("https://commons.example/wiki/File:{title}"),
                "extmetadata": {
                    "ImageDescription": { "value": desc },
                    "Artist": { "value": "<a href=\"x\">A. Painter</a>" },
                    "LicenseShortName": { "value": "CC BY-SA 4.0" },
                },
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{png, serve};
    use super::*;

    fn decoded(uri: &str) -> image::DynamicImage {
        let (_, b64) = uri_parts(uri).unwrap();
        image::load_from_memory(&B64.decode(b64).unwrap()).unwrap()
    }

    fn source(image_url: String, full_url: Option<String>) -> ImageSource {
        ImageSource {
            image_url,
            full_url,
            page_url: "https://commons.example/wiki/File:Heart.png".into(),
            caption: "Diagram of the <human> heart".into(),
            credit: Some("A. Painter, CC BY-SA 4.0".into()),
        }
    }

    fn candidate(bytes: &[u8]) -> Candidate {
        let data_uri = encode_fit(bytes, "image/png", Fit::SINGLE.budget, SINGLE_PX).unwrap();
        Candidate::new(Fetched {
            source: source("https://up.example/heart.png".into(), None),
            data_uri,
        })
    }

    /// An image shown alone is the one the learner draws on: it must keep
    /// far more of its pixels than a grid cell does, and still fit the
    /// artifact cap with its markup.
    #[test]
    fn an_image_shown_alone_is_larger_than_a_grid_cell_and_fits_the_artifact_cap() {
        let photo = png(1600, 1200, true);
        let grid =
            decoded(&encode_fit(&photo, "image/png", Fit::grid(4).budget, DISPLAY_PX).unwrap());
        assert!(grid.width() <= DISPLAY_PX);

        let c = candidate(&photo);
        assert!(c.data_uri.len() <= EMBED_BUDGET, "{}", c.data_uri.len());
        let alone = decoded(&c.data_uri);
        assert!(
            alone.width() > DISPLAY_PX && alone.width() <= SINGLE_PX,
            "{} px wide",
            alone.width()
        );
        assert_eq!(c.size, Some((alone.width(), alone.height())));

        let svg = figure_svg(&c, true);
        assert!(
            svg.len() <= crate::artifacts::MAX_SVG_BYTES,
            "{}",
            svg.len()
        );
        let clean = crate::artifacts::sanitize_svg(&svg).unwrap();
        assert_eq!(clean.matches("href=\"data:image/").count(), 1);
        // The caption is the source's, escaped; the credit names the author,
        // the licence and the host.
        assert!(
            clean.contains("Diagram of the &lt;human&gt; heart"),
            "{clean:.300}"
        );
        assert!(
            clean.contains("Image: A. Painter, CC BY-SA 4.0 · commons.example"),
            "the credit line is missing"
        );
        // A picture that compresses keeps the full side for the learner,
        // and the model's copy of it is the smaller one.
        let diagram = candidate(&png(1600, 1200, false));
        assert_eq!(decoded(&diagram.data_uri).width(), SINGLE_PX);
        let look = image::load_from_memory(&B64.decode(&diagram.look.1).unwrap()).unwrap();
        assert_eq!(look.width(), LOOK_PX);

        // With the caption withheld the figure still says whose image it is.
        let bare = figure_svg(&c, false);
        let lines = bare.rsplit("/>").next().unwrap();
        assert!(!lines.contains("heart"), "{lines}");
        assert!(bare.contains("Image: A. Painter"));
    }

    /// Diagrams on Commons are often black lines on a transparent ground.
    /// Re-encoded as a JPEG without a ground they would be black on black.
    #[test]
    fn a_transparent_drawing_lands_on_white_when_it_is_re_encoded() {
        let mut s: u32 = 7;
        let img = image::RgbaImage::from_fn(1400, 900, |x, _| {
            // Noise in the colour of fully transparent pixels keeps the PNG
            // over the budget, so it has to be re-encoded.
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let b = s.to_le_bytes();
            if x % 100 < 4 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([b[0], b[1], b[2], 0])
            }
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let uri = encode_fit(bytes.get_ref(), "image/png", EMBED_BUDGET, SINGLE_PX).unwrap();
        assert!(
            uri.starts_with("data:image/jpeg"),
            "kept as a PNG: the test image is too small"
        );
        let out = decoded(&uri).to_rgb8();
        let ground = out.get_pixel(out.width() / 2 + 20, out.height() / 2).0;
        assert!(ground.iter().all(|c| *c > 230), "the ground is {ground:?}");
    }

    fn finder(base: &str) -> Finder {
        Finder {
            client: providers::Client::new(),
            web: GuardedClient::exempting("127.0.0.1".parse().unwrap()).unwrap(),
            endpoints: Endpoints::local(base),
            keys: Default::default(),
        }
    }

    /// Brave's thumbnail has one small size. For an image shown alone the
    /// original is tried first; when it is not an image, too large or
    /// missing, the thumbnail stands in, and a grid never asks for it.
    #[tokio::test]
    async fn the_original_is_used_for_an_image_shown_alone_and_the_thumbnail_stands_in() {
        let base = serve(vec![
            ("/thumb.png", 200, "image/png", png(300, 200, false)),
            ("/full.png", 200, "image/png", png(900, 600, false)),
            ("/moved", 200, "text/html", b"<html>moved</html>".to_vec()),
        ]);
        let f = finder(&base);
        let hit = |full: &str| source(format!("{base}/thumb.png"), Some(format!("{base}{full}")));

        let alone = f.fetch(&hit("/full.png"), Fit::SINGLE).await.unwrap();
        assert_eq!(decoded(&alone).width(), 900);
        let grid = f.fetch(&hit("/full.png"), Fit::grid(4)).await.unwrap();
        assert_eq!(decoded(&grid).width(), 300);
        for dead in ["/moved", "/missing"] {
            let uri = f.fetch(&hit(dead), Fit::SINGLE).await.unwrap();
            assert_eq!(decoded(&uri).width(), 300, "{dead}");
        }
        // The production guard refuses the loopback server.
        let guarded = Finder {
            web: GuardedClient::new().unwrap(),
            ..f
        };
        let err = guarded
            .fetch(&hit("/full.png"), Fit::SINGLE)
            .await
            .unwrap_err();
        assert!(err.contains("refused"), "{err}");
    }

    /// The key saved in Settings (not the environment's) sends the search to
    /// Google images: its hit, a page nobody else serves, is the one named when
    /// the download fails.
    #[tokio::test]
    async fn a_key_saved_in_settings_sends_the_search_to_google_images() {
        let hits = json!({ "images": [{
            "title": "Linen suit",
            "imageUrl": "http://127.0.0.1:9/o.jpg",
            "thumbnailUrl": "http://127.0.0.1:9/t.jpg",
            "link": "https://pinterest.example/pin/1",
            "source": "Pinterest",
        }]});
        let base = serve(vec![(
            "/serper/images",
            200,
            "application/json",
            hits.to_string().into_bytes(),
        )]);
        let f = finder(&base);
        f.keys.set_serper(Some("saved-key".into()));
        let err = f.find("linen suit", 1, Fit::grid(1)).await.unwrap_err();
        assert!(err.contains("https://pinterest.example/pin/1"), "{err}");
    }

    fn images(blocks: &[ContentBlock]) -> usize {
        blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count()
    }

    fn text(blocks: &[ContentBlock]) -> String {
        blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A candidate is sent while it is held and may be seen. One that aged
    /// out (or was never held here: a restart, another device) is named as
    /// gone, so the agent never chooses a picture it was not sent.
    #[test]
    fn a_candidate_is_sent_while_held_and_said_to_be_gone_afterwards() {
        let held = Held::default();
        let first = candidate(&png(40, 30, false));
        let listed = listing("heart", std::slice::from_ref(&first), &[]);
        held.keep(first.clone());

        let sent = candidate_blocks(Some(&held), None, &listed);
        assert_eq!(images(&sent), 1);
        assert!(text(&sent).contains(&first.id));

        let blind = candidate_blocks(Some(&held), Some(NO_VISION), &listed);
        assert_eq!(images(&blind), 0);
        assert!(text(&blind).contains(NO_VISION));

        let elsewhere = candidate_blocks(Some(&Held::default()), None, &listed);
        assert_eq!(images(&elsewhere), 0);
        assert!(
            text(&elsewhere).contains("no longer held"),
            "{}",
            text(&elsewhere)
        );

        // Later searches push the oldest candidate out.
        for i in 0..HELD as u32 {
            held.keep(candidate(&png(41 + i, 30, false)));
        }
        assert!(held.get(&first.id).is_none());
        let aged = candidate_blocks(Some(&held), None, &listed);
        assert_eq!(images(&aged), 0);
        assert!(candidate_blocks(Some(&held), None, "an ordinary result").is_empty());
    }

    /// A search thumbnail is small; drawn larger it is only blurrier.
    #[test]
    fn a_figure_draws_a_picture_at_its_own_size_or_smaller() {
        let small = figure_svg(&candidate(&png(387, 516, false)), false);
        assert!(
            small.contains(r#"width="387" height="516""#),
            "{small:.300}"
        );
        let large = figure_svg(&candidate(&png(1600, 1200, false)), false);
        assert!(
            large.contains(r#"width="800" height="600""#),
            "{large:.300}"
        );
    }

    /// The chosen image is read back from the session's own artifact, so
    /// the agent still sees what it showed after a restart.
    #[test]
    fn a_shown_figure_is_read_back_from_the_session_log() {
        let c = candidate(&png(40, 30, false));
        let svg = crate::artifacts::sanitize_svg(&figure_svg(&c, true)).unwrap();
        let ops = [Op::Artifact(sessions::ArtifactOp {
            op_id: "o1".into(),
            at: "2026-12-07T10:00:00Z".into(),
            artifact_id: "A1".into(),
            plugin_id: crate::artifacts::CORE.into(),
            plugin_version: String::new(),
            package_hash: String::new(),
            tool: SHOW_TOOL.into(),
            input: Value::Null,
            data: Value::Null,
            fallback_svg: svg,
            platforms: None,
        })];
        let result = format!("The learner now has this image.\n{SHOWN_LINE}A1");
        let sent = shown_blocks(&ops, None, &result);
        let [_, ContentBlock::Image { media_type, data }] = &sent[..] else {
            panic!("no picture after the result: {}", text(&sent));
        };
        let (mime, b64) = uri_parts(&c.data_uri).unwrap();
        assert_eq!((media_type.as_str(), data.as_str()), (mime, b64));

        let done = shown_blocks(&ops, Some(crate::attachments::SECTION_DONE), &result);
        assert_eq!(images(&done), 0);
        assert!(text(&done).contains("finished section"));
        let other = shown_blocks(&[], None, &result);
        assert_eq!(images(&other), 0);
        assert!(shown_blocks(&ops, None, "an ordinary result").is_empty());
    }

    /// The grid a plugin search showed the learner is sent to the agent
    /// too, picture by picture in the figure's order, so it does not ask
    /// about images it has only read captions of.
    #[test]
    fn the_images_of_a_shown_grid_follow_its_result_in_order() {
        let cell = |bytes: &[u8]| Fetched {
            source: source("https://up.example/a.png".into(), None),
            data_uri: encode_fit(bytes, "image/png", Fit::grid(2).budget, DISPLAY_PX).unwrap(),
        };
        let shown = [cell(&png(40, 30, false)), cell(&png(30, 40, true))];
        let grid = crate::plugins::native::live_search::figure(&shown, &[]);
        let at = |s: u32| format!("2026-12-07T10:00:{s:02}.000Z");
        let result = format!(
            "2 images for \"heart\"\n\n{}",
            crate::artifacts::placement_line("A1")
        );
        let lines = [
            json!({ "op": "message", "opId": "o1", "at": at(0), "role": "user", "content": "hearts" }),
            json!({ "op": "tool", "opId": "o2", "at": at(1), "callId": "g1", "name": GRID_TOOL,
                "args": { "query": "heart" }, "plugin": "live-search", "platforms": ["desktop", "mobile"] }),
            json!({ "op": "artifact", "opId": "o3", "at": at(2), "artifactId": "A1", "pluginId": "live-search",
                "pluginVersion": "0.1.0", "packageHash": "h", "tool": GRID_TOOL, "input": {}, "data": {},
                "fallbackSvg": crate::artifacts::sanitize_svg(&grid).unwrap(),
                "platforms": ["desktop", "mobile"] }),
            json!({ "op": "tool", "opId": "o4", "at": at(3), "callId": "g1", "name": GRID_TOOL,
                "result": { "content": result, "isError": false } }),
        ];
        let ops: Vec<Op> = lines
            .into_iter()
            .map(|line| serde_json::from_value(line).unwrap())
            .collect();
        let sent = |vision: bool| {
            let messages = crate::replay::conversation_with(&ops, None, vision, true, &[], None);
            let blocks: Vec<ContentBlock> = messages.into_iter().flat_map(|m| m.content).collect();
            blocks
        };
        let seen = sent(true);
        let pictures: Vec<(&str, &str)> = seen
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Image { media_type, data } => {
                    Some((media_type.as_str(), data.as_str()))
                }
                _ => None,
            })
            .collect();
        let expected: Vec<(&str, &str)> = shown
            .iter()
            .map(|f| uri_parts(&f.data_uri).unwrap())
            .collect();
        assert_eq!(pictures, expected);
        assert!(text(&seen).contains("[image 2 of figure `A1`"));
        // A model that can't see gets the reason, not the pictures.
        let blind = sent(false);
        assert_eq!(images(&blind), 0);
        assert!(text(&blind).contains(NO_VISION), "{}", text(&blind));
    }

    /// A Learn session written before web images existed: a plugin's
    /// figure, and that plugin's result, which happens to hold lines shaped
    /// like this module's. Every line still parses, and the conversation
    /// replays as it did: pictures follow only this module's two tools.
    #[test]
    fn a_session_from_before_web_images_loads_and_replays_as_it_did() {
        let at = |s: u32| format!("2026-12-06T10:00:{s:02}.000Z");
        let lines = [
            json!({ "op": "message", "opId": "o1", "at": at(0), "role": "user", "content": "dividers" }),
            json!({ "op": "tool", "opId": "o2", "at": at(1), "callId": "d1", "name": "circuit_draw",
                "args": { "r2": 1000 }, "plugin": "circuit", "platforms": ["desktop", "mobile"] }),
            json!({ "op": "artifact", "opId": "o3", "at": at(2), "artifactId": "A1", "pluginId": "circuit",
                "pluginVersion": "1.0.0", "packageHash": "h", "tool": "circuit_draw", "input": {}, "data": {},
                "fallbackSvg": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"/>",
                "platforms": ["desktop", "mobile"] }),
            json!({ "op": "tool", "opId": "o4", "at": at(3), "callId": "d1", "name": "circuit_draw",
                "result": { "content": "Drawn.\ncandidates: [\"img-0000000000\"]\nshown: A1", "isError": false } }),
        ];
        let ops: Vec<Op> = lines
            .into_iter()
            .map(|line| serde_json::from_value(line).expect("an older line parses"))
            .collect();
        let held = Held::default();
        let messages = crate::replay::conversation_with(&ops, None, true, true, &[], Some(&held));
        let blocks: Vec<&ContentBlock> = messages.iter().flat_map(|m| &m.content).collect();
        assert_eq!(blocks.len(), 3, "{blocks:?}");
        assert!(matches!(blocks[0], ContentBlock::Text { text } if text == "dividers"));
        assert!(matches!(blocks[1], ContentBlock::ToolCall { name, .. } if name == "circuit_draw"));
        assert!(
            matches!(blocks[2], ContentBlock::ToolResult { content, .. } if content.contains("shown: A1"))
        );
        // The plugin's figure is still the plugin's: a phone that lacks it
        // applies its mobile rule, which a core image never triggers.
        let Op::Artifact(figure) = &ops[2] else {
            panic!("not an artifact");
        };
        assert_ne!(figure.plugin_id, crate::artifacts::CORE);
    }
}
