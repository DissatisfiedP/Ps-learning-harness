//! `image-set`: labelled image drills (docs/plugins.md §12.2).
//!
//! **Where sets live.** `<repo>/image-sets/<setId>/<label>/<image>`: the
//! folder name is the label. Sets sit in the synced data repo, like message
//! images (architecture §4.25), because a drill must work on every device;
//! a learner's own labelled folder is copied in once with [`import`]
//! (desktop, the source is never touched). An optional
//! `<setId>/set.json` `{ "title": "…" }` names the set. Only PNG, JPEG, GIF
//! and WebP files up to [`MAX_IMAGE_BYTES`] count; hidden entries and
//! symlinks are skipped.
//!
//! **Drill.** `image_set_drill` picks interleaved items and embeds each image
//! as a `data:` URI (the only image source the artifact sanitizer and the
//! view CSP allow) in an answer-mode figure. Images are shrunk to fit
//! [`EMBED_BUDGET`] split across the drill's images, so the fallback SVG and
//! the artifact `data` each stay under the 256 KiB artifact caps. The answer
//! key goes back as `target` text for the tutor only (with a checksum, so a
//! miscopied target is refused); the `data` the view gets has no labels.
//! `grade` scores the view's `{ answers }` against the target and returns
//! per-item results plus the confusion pairs. Each item names its images
//! (`{ label, image }`, the file's name in its label folder) from the
//! target's `images`, so the tutor can point at the exact one that was
//! missed; file names usually spell the label, so they travel with the key
//! and never in the view's `data`.
//!
//! **Show.** `image_set_show` puts one image, or two side by side, in front
//! of the learner with its label and the deciding feature outlined on the
//! picture (a description tied to its place in the image teaches; the same
//! words as a caption don't: Miyatsu, Gouravajhala, Nosofsky & McDaniel
//! 2019, doi:10.1037/xlm0000538). To place an outline the tutor must see
//! the image, so the same tool called with `look: true` sends it the image
//! instead: downscaled, with a lettered 4×4 grid drawn over it, as an image
//! block after the tool result ([`look_blocks`], called from
//! `replay::conversation_with`). Marks name grid cells. The figure is a
//! static SVG; its `data` is marked `artifacts::STATIC` so the drill view
//! is not opened for it.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde::Serialize;
use serde_json::{json, Value};

use super::{blocking, done, fail, ready, NativeEnv, NativePackage};
use crate::attachments::NO_VISION;
use crate::plugins::{ArtifactPayload, Plugin, PluginContext, PluginManifest, ToolFuture};
use providers::{ContentBlock, ToolSpec};

/// Folder under the data repo holding the sets.
pub const ROOT: &str = "image-sets";
/// Largest image file a set may use (the attachment cap, §4.25).
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// Longest side of an image as embedded in a figure.
pub const DISPLAY_PX: u32 = 360;
/// Total bytes of `data:` URIs one figure may embed: under the 256 KiB caps
/// on the fallback SVG and on artifact data, with room for the markup.
pub const EMBED_BUDGET: usize = 232 * 1024;
/// Longest sides tried, in order, when an image must shrink to its budget.
const SIDES: [u32; 7] = [DISPLAY_PX, 280, 220, 170, 130, 100, 80];
/// Most images one drill embeds.
const MAX_DRILL_IMAGES: usize = 36;
/// Most images [`import`] copies.
const MAX_IMPORT_IMAGES: usize = 2000;

/// One set as `image_set_list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetInfo {
    pub id: String,
    pub title: String,
    pub labels: Vec<LabelInfo>,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelInfo {
    pub label: String,
    pub count: usize,
}

/// A set's images by label, labels sorted, files sorted within a label.
type Set = BTreeMap<String, Vec<PathBuf>>;

fn hidden(name: &str) -> bool {
    name.starts_with('.')
}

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

fn has_image_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        )
    })
}

/// Regular, visible, non-symlink entries of `dir`, sorted by name.
fn entries(dir: &Path) -> Vec<(String, PathBuf, std::fs::Metadata)> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<_> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = std::fs::symlink_metadata(e.path()).ok()?;
            (!hidden(&name) && !meta.file_type().is_symlink()).then(|| (name, e.path(), meta))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Usable images of one label folder.
fn label_images(dir: &Path) -> Vec<PathBuf> {
    entries(dir)
        .into_iter()
        .filter(|(_, p, m)| {
            m.is_file() && m.len() > 0 && m.len() <= MAX_IMAGE_BYTES && has_image_ext(p)
        })
        .map(|(_, p, _)| p)
        .collect()
}

fn read_set(dir: &Path) -> Set {
    entries(dir)
        .into_iter()
        .filter(|(_, _, m)| m.is_dir())
        .filter_map(|(label, p, _)| {
            let images = label_images(&p);
            (!images.is_empty()).then_some((label, images))
        })
        .collect()
}

fn set_title(dir: &Path, id: &str) -> String {
    std::fs::read_to_string(dir.join("set.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("title")?.as_str().map(str::trim).map(str::to_owned))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| id.to_owned())
}

/// Every set with at least one label, sorted by id.
pub fn list_sets(repo: &Path) -> Vec<SetInfo> {
    entries(&repo.join(ROOT))
        .into_iter()
        .filter(|(_, _, m)| m.is_dir())
        .filter_map(|(id, dir, _)| {
            let set = read_set(&dir);
            if set.is_empty() {
                return None;
            }
            let labels: Vec<LabelInfo> = set
                .iter()
                .map(|(label, images)| LabelInfo {
                    label: label.clone(),
                    count: images.len(),
                })
                .collect();
            Some(SetInfo {
                title: set_title(&dir, &id),
                size: labels.iter().map(|l| l.count).sum(),
                labels,
                id,
            })
        })
        .collect()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !hidden(id) && !id.contains(['/', '\\']) && id != ".."
}

fn load_set(repo: &Path, id: &str) -> Result<Set, String> {
    let known = || {
        let ids: Vec<String> = list_sets(repo).into_iter().map(|s| s.id).collect();
        if ids.is_empty() {
            format!("no image sets exist yet (the learner adds labelled folders under `{ROOT}/`)")
        } else {
            format!("available sets: {}", ids.join(", "))
        }
    };
    if !valid_id(id) {
        return Err(format!("no image set `{id}`; {}", known()));
    }
    let set = read_set(&repo.join(ROOT).join(id));
    if set.is_empty() {
        return Err(format!("no image set `{id}`; {}", known()));
    }
    Ok(set)
}

/// The drill formats of `image_set_drill`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Classify,
    SameOrDifferent,
    OddOneOut,
}

impl Format {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "classify" => Some(Self::Classify),
            "same-or-different" => Some(Self::SameOrDifferent),
            "odd-one-out" => Some(Self::OddOneOut),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Classify => "classify",
            Self::SameOrDifferent => "same-or-different",
            Self::OddOneOut => "odd-one-out",
        }
    }

    fn per_item(self) -> usize {
        match self {
            Self::Classify => 1,
            Self::SameOrDifferent => 2,
            Self::OddOneOut => 3,
        }
    }
}

/// Small xorshift PRNG: drills need variety, not cryptographic randomness.
pub struct Rng(u64);

impl Rng {
    pub fn seeded(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn fresh() -> Self {
        Self::seeded(ulid::Ulid::new().random() as u64)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i + 1));
        }
    }
}

/// Draws images of each label without repeats until a label runs out, then
/// starts that label's shuffled deck again.
struct Decks<'a> {
    set: &'a Set,
    decks: HashMap<&'a str, Vec<&'a PathBuf>>,
}

impl<'a> Decks<'a> {
    fn new(set: &'a Set) -> Self {
        Self {
            set,
            decks: HashMap::new(),
        }
    }

    fn draw(&mut self, label: &'a str, rng: &mut Rng) -> &'a PathBuf {
        let deck = self.decks.entry(label).or_default();
        if deck.is_empty() {
            deck.extend(self.set[label].iter());
            rng.shuffle(deck);
        }
        deck.pop().expect("labels in a set have images")
    }

    /// Two different images of `label` (the label has at least two).
    fn draw_two(&mut self, label: &'a str, rng: &mut Rng) -> [&'a PathBuf; 2] {
        let a = self.draw(label, rng);
        let mut b = self.draw(label, rng);
        while b == a {
            b = self.draw(label, rng);
        }
        [a, b]
    }
}

/// One drill item: its images with their labels, and the key.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub images: Vec<(String, PathBuf)>,
    pub key: Value,
}

/// Interleaved label order: a random label each time, never the previous
/// one when another is available.
fn pick_other(labels: &[&str], prev: Option<&str>, rng: &mut Rng) -> usize {
    let candidates: Vec<usize> = (0..labels.len())
        .filter(|&i| Some(labels[i]) != prev)
        .collect();
    if candidates.is_empty() {
        rng.below(labels.len())
    } else {
        candidates[rng.below(candidates.len())]
    }
}

/// The labels a drill uses: `labels` (deduplicated, each must exist) or
/// every label of the set. At least two must remain.
pub fn chosen_labels<'a>(set: &'a Set, labels: Option<&[String]>) -> Result<Vec<&'a str>, String> {
    let all: Vec<&str> = set.keys().map(String::as_str).collect();
    let chosen: Vec<&str> = match labels {
        Some(wanted) => {
            let mut out = Vec::new();
            for w in wanted {
                let Some(l) = all.iter().find(|l| **l == w.as_str()) else {
                    return Err(format!(
                        "the set has no label `{w}`; its labels: {}",
                        all.join(", ")
                    ));
                };
                if !out.contains(l) {
                    out.push(*l);
                }
            }
            out
        }
        None => all.clone(),
    };
    if chosen.len() < 2 {
        return Err(format!(
            "a drill needs at least two labels; this set has: {}",
            all.join(", ")
        ));
    }
    Ok(chosen)
}

/// Choose the drill items over [`chosen_labels`].
pub fn plan_drill(
    set: &Set,
    labels: Option<&[String]>,
    n: usize,
    format: Format,
    rng: &mut Rng,
) -> Result<Vec<Item>, String> {
    let chosen = chosen_labels(set, labels)?;
    if n == 0 {
        return Err("`n` must be at least 1".into());
    }
    if n * format.per_item() > MAX_DRILL_IMAGES {
        return Err(format!(
            "at most {} {} items per drill",
            MAX_DRILL_IMAGES / format.per_item(),
            format.as_str()
        ));
    }
    let mut decks = Decks::new(set);
    let entry = |label: &str, path: &PathBuf| (label.to_owned(), path.clone());
    let mut items = Vec::with_capacity(n);
    let mut prev: Option<&str> = None;
    match format {
        Format::Classify => {
            for _ in 0..n {
                let label = chosen[pick_other(&chosen, prev, rng)];
                let img = decks.draw(label, rng);
                items.push(Item {
                    images: vec![entry(label, img)],
                    key: json!(label),
                });
                prev = Some(label);
            }
        }
        Format::SameOrDifferent => {
            let pairable: Vec<&str> = chosen
                .iter()
                .copied()
                .filter(|l| set[*l].len() >= 2)
                .collect();
            // Half the items are "same" pairs when any label has two images.
            let same_count = if pairable.is_empty() {
                0
            } else {
                n / 2 + (n % 2) * rng.below(2)
            };
            let mut kinds: Vec<bool> = (0..n).map(|i| i < same_count).collect();
            rng.shuffle(&mut kinds);
            for same in kinds {
                if same {
                    let label = pairable[pick_other(&pairable, prev, rng)];
                    let [a, b] = decks.draw_two(label, rng);
                    items.push(Item {
                        images: vec![entry(label, a), entry(label, b)],
                        key: json!("same"),
                    });
                    prev = Some(label);
                } else {
                    let first = pick_other(&chosen, prev, rng);
                    let mut second = rng.below(chosen.len() - 1);
                    if second >= first {
                        second += 1;
                    }
                    let (la, lb) = (chosen[first], chosen[second]);
                    let a = decks.draw(la, rng);
                    let b = decks.draw(lb, rng);
                    items.push(Item {
                        images: vec![entry(la, a), entry(lb, b)],
                        key: json!("different"),
                    });
                    prev = Some(lb);
                }
            }
        }
        Format::OddOneOut => {
            let majority: Vec<&str> = chosen
                .iter()
                .copied()
                .filter(|l| set[*l].len() >= 2)
                .collect();
            if majority.is_empty() {
                return Err("odd-one-out needs a label with at least two images".into());
            }
            for _ in 0..n {
                let main = majority[pick_other(&majority, prev, rng)];
                let others: Vec<&str> = chosen.iter().copied().filter(|l| *l != main).collect();
                let odd = others[rng.below(others.len())];
                let [a, b] = decks.draw_two(main, rng);
                let o = decks.draw(odd, rng);
                let pos = rng.below(3);
                let mut images = vec![entry(main, a), entry(main, b)];
                images.insert(pos, entry(odd, o));
                items.push(Item {
                    images,
                    key: json!(pos),
                });
                prev = Some(main);
            }
        }
    }
    Ok(items)
}

/// An image file as a `data:` URI of at most `budget` bytes, for the figure
/// and the view (see [`encode_fit`]).
pub fn data_uri(path: &Path, budget: usize) -> Result<String, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bytes = std::fs::read(path).map_err(|e| format!("can't read `{name}` ({e})"))?;
    let mime = image_mime(&bytes)
        .ok_or_else(|| format!("`{name}` is not a PNG, JPEG, GIF or WebP image"))?;
    encode_fit(&bytes, mime, budget).map_err(|e| format!("`{name}`: {e}"))
}

/// Image bytes as a `data:` URI of at most `budget` bytes. A PNG or JPEG
/// that is small enough in both pixels ([`DISPLAY_PX`]) and bytes is kept
/// as it is; otherwise it becomes a JPEG at the largest of [`SIDES`] that
/// fits. GIF and WebP (not decodable here) are kept only when they fit.
pub(crate) fn encode_fit(bytes: &[u8], mime: &str, budget: usize) -> Result<String, String> {
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let uri_len = |n: usize, mime: &str| "data:;base64,".len() + mime.len() + n.div_ceil(3) * 4;
    if !matches!(mime, "image/png" | "image/jpeg") {
        if uri_len(bytes.len(), mime) <= budget {
            return Ok(format!("data:{mime};base64,{}", b64(bytes)));
        }
        return Err("a GIF or WebP image too large to show here; use a PNG or JPEG".into());
    }
    let img =
        image::load_from_memory(bytes).map_err(|e| format!("the image can't be decoded ({e})"))?;
    let longest = img.width().max(img.height());
    if longest <= DISPLAY_PX && uri_len(bytes.len(), mime) <= budget {
        return Ok(format!("data:{mime};base64,{}", b64(bytes)));
    }
    for side in SIDES {
        let side = side.min(longest);
        let thumb = img.thumbnail(side, side).to_rgb8();
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
            .encode_image(&thumb)
            .map_err(|e| format!("the image can't be re-encoded ({e})"))?;
        if uri_len(out.len(), "image/jpeg") <= budget {
            return Ok(format!("data:image/jpeg;base64,{}", b64(&out)));
        }
    }
    Err("the image can't be shrunk enough to show here".into())
}

/// An image's name in its label folder: how graded items and
/// `image_set_show` refer to it. ([`entries`] only lists UTF-8 names.)
fn file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The static figure: one row per item, numbered, images in fixed boxes
/// (odd-one-out images lettered A–C), drawn from the artifact `data`.
pub fn render(data: &Value) -> Result<String, String> {
    const BOX_W: usize = 160;
    const BOX_H: usize = 120;
    const ROW: usize = BOX_H + 30;
    let items = data
        .get("items")
        .and_then(Value::as_array)
        .ok_or("drill data has no items")?;
    let odd = data.get("format").and_then(Value::as_str) == Some("odd-one-out");
    let widest = items
        .iter()
        .map(|i| {
            i.get("images")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        })
        .max()
        .unwrap_or(1)
        .max(1);
    let width = 40 + widest * (BOX_W + 10);
    let height = 10 + items.len().max(1) * ROW;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" width="{width}" height="{height}" font-family="sans-serif" font-size="14">"#
    );
    for (i, item) in items.iter().enumerate() {
        let y = 10 + i * ROW;
        let _ = write!(
            svg,
            r#"<text x="4" y="{}" fill="currentColor">{}.</text>"#,
            y + 18,
            i + 1
        );
        let images = item
            .get("images")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (j, src) in images.iter().enumerate() {
            let Some(src) = src.as_str().filter(|s| s.starts_with("data:image/")) else {
                continue;
            };
            let x = 40 + j * (BOX_W + 10);
            let _ = write!(
                svg,
                r#"<image x="{x}" y="{y}" width="{BOX_W}" height="{BOX_H}" preserveAspectRatio="xMidYMid meet" href="{}"/>"#,
                esc(src)
            );
            if odd {
                let letter = char::from(b'A' + j as u8);
                let _ = write!(
                    svg,
                    r#"<text x="{}" y="{}" text-anchor="middle" fill="currentColor">{letter}</text>"#,
                    x + BOX_W / 2,
                    y + BOX_H + 18
                );
            }
        }
    }
    svg.push_str("</svg>");
    Ok(svg)
}

/// The built drill: the view's `data` (no labels), the tutor's `target`.
pub struct Drill {
    pub data: Value,
    pub target: Value,
}

/// The integrity check stored in a target: a miscopied `key` or `labels`
/// would grade the learner against the wrong answers.
fn target_check(format: &str, key: &Value, labels: &Value) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{format}\n{key}\n{labels}").as_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

pub fn build_drill(
    set_id: &str,
    items: &[Item],
    format: Format,
    choices: &[String],
) -> Result<Drill, String> {
    let slots = items.iter().map(|i| i.images.len()).sum::<usize>().max(1);
    let budget = EMBED_BUDGET / slots;
    let mut cache: HashMap<&PathBuf, String> = HashMap::new();
    let mut view_items = Vec::with_capacity(items.len());
    for item in items {
        let mut images = Vec::with_capacity(item.images.len());
        for (_, path) in &item.images {
            let uri = match cache.get(path) {
                Some(u) => u.clone(),
                None => {
                    let u = data_uri(path, budget)?;
                    cache.insert(path, u.clone());
                    u
                }
            };
            images.push(uri);
        }
        view_items.push(json!({ "images": images }));
    }
    let mut data = json!({ "setId": set_id, "format": format.as_str(), "items": view_items });
    if format == Format::Classify {
        data["choices"] = json!(choices);
    }
    let key = json!(items.iter().map(|i| i.key.clone()).collect::<Vec<_>>());
    let labels = json!(items
        .iter()
        .map(|i| i.images.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>())
        .collect::<Vec<_>>());
    let check = target_check(format.as_str(), &key, &labels);
    // Outside `check` on purpose: a miscopied file name only makes a later
    // `image_set_show` say the image is unknown, and must not turn answers
    // the learner already gave into an ungradable drill.
    let images = json!(items
        .iter()
        .map(|i| i
            .images
            .iter()
            .map(|(_, p)| file_name(p))
            .collect::<Vec<_>>())
        .collect::<Vec<_>>());
    let target = json!({ "format": format.as_str(), "key": key, "labels": labels, "images": images, "check": check });
    Ok(Drill { data, target })
}

/// Score `{ answers: [...] }` from the view against a drill `target`.
///
/// Returns `{ correct, score, total, detail, items: [{ item, expected,
/// given, correct, images? }], confusions: [{ expected, given, count }] }`.
/// An item's `images` is `[{ label, image }]`, what `image_set_show` takes,
/// present when the target carries `images`. A
/// confusion is a label taken for another: in `classify` the given label for
/// the true one; in `same-or-different` a "same" on a different pair (both
/// labels); in `odd-one-out` the label of the image picked for the true odd
/// one's label. A target whose `check` doesn't match its `format`, `key`
/// and `labels` (the tutor miscopied it) is refused rather than graded.
pub fn grade(answer: &Value, target: &Value) -> Result<Value, String> {
    let format = target
        .get("format")
        .and_then(Value::as_str)
        .and_then(Format::parse)
        .ok_or("the target is not an image-set drill target (no valid `format`)")?;
    let key_value = target.get("key").cloned().unwrap_or(Value::Null);
    let labels_value = target.get("labels").cloned().unwrap_or(Value::Null);
    if target.get("check").and_then(Value::as_str)
        != Some(target_check(format.as_str(), &key_value, &labels_value).as_str())
    {
        return Err("the drill's answer key was not copied exactly from image_set_drill, so it can't be trusted; ask the drill again".into());
    }
    let key = key_value.as_array().ok_or("the target has no `key`")?;
    let labels = labels_value
        .as_array()
        .filter(|l| l.len() == key.len())
        .ok_or("the target's `labels` don't match its `key`")?;
    let images = target
        .get("images")
        .and_then(Value::as_array)
        .filter(|all| all.len() == key.len());
    let given = answer
        .get("answers")
        .and_then(Value::as_array)
        .ok_or("the answer has no `answers` list")?;
    if given.len() != key.len() {
        return Err(format!(
            "expected {} answers, got {}",
            key.len(),
            given.len()
        ));
    }
    let label_at = |i: usize, j: usize| {
        labels[i]
            .get(j)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut confusions: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut rows = Vec::with_capacity(key.len());
    let mut score = 0;
    for (i, (k, g)) in key.iter().zip(given).enumerate() {
        let correct = k == g || (k.as_u64().is_some() && k.as_u64() == g.as_u64());
        let (expected, shown) = match format {
            Format::Classify => (k.clone(), g.clone()),
            Format::SameOrDifferent => (k.clone(), g.clone()),
            Format::OddOneOut => {
                let letter = |v: &Value| {
                    v.as_u64()
                        .filter(|&p| p < 3)
                        .map(|p| {
                            json!(format!(
                                "{} ({})",
                                char::from(b'A' + p as u8),
                                label_at(i, p as usize)
                            ))
                        })
                        .unwrap_or_else(|| v.clone())
                };
                (letter(k), letter(g))
            }
        };
        if correct {
            score += 1;
        } else {
            let pair = match format {
                Format::Classify => g.as_str().map(|g| (label_at(i, 0), g.to_owned())),
                Format::SameOrDifferent => {
                    (g.as_str() == Some("same")).then(|| (label_at(i, 0), label_at(i, 1)))
                }
                Format::OddOneOut => k
                    .as_u64()
                    .zip(g.as_u64().filter(|&p| p < 3))
                    .map(|(k, g)| (label_at(i, k as usize), label_at(i, g as usize))),
            };
            if let Some(pair) = pair {
                *confusions.entry(pair).or_default() += 1;
            }
        }
        let mut row =
            json!({ "item": i + 1, "expected": expected, "given": shown, "correct": correct });
        if let Some(names) = images.and_then(|all| all[i].as_array()) {
            row["images"] = names
                .iter()
                .enumerate()
                .map(|(j, name)| json!({ "label": label_at(i, j), "image": name }))
                .collect();
        }
        rows.push(row);
    }
    let mut pairs: Vec<((String, String), usize)> = confusions.into_iter().collect();
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total = key.len();
    let mut detail = format!("{score}/{total} correct");
    if !pairs.is_empty() {
        let list: Vec<String> = pairs
            .iter()
            .map(|((e, g), c)| format!("{e} → {g} ×{c}"))
            .collect();
        let _ = write!(detail, "; confused: {}", list.join(", "));
    }
    Ok(json!({
        "correct": score == total,
        "score": score,
        "total": total,
        "detail": detail,
        "items": rows,
        "confusions": pairs
            .iter()
            .map(|((e, g), c)| json!({ "expected": e, "given": g, "count": c }))
            .collect::<Vec<_>>(),
    }))
}

/// What [`import`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetImportReport {
    pub set: SetInfo,
    /// Files skipped: not an image by content, over the size cap, or past
    /// the image limit.
    pub skipped: usize,
}

/// A set id from a learner-chosen name: lowercase ASCII letters, digits and
/// `-`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Copy a learner's labelled folder (one subfolder per label) into
/// `<repo>/image-sets/<slug(name)>/`, replacing a set with that id. Only
/// files whose bytes are PNG, JPEG, GIF or WebP and at most
/// [`MAX_IMAGE_BYTES`] are copied; the source is never modified.
pub fn import(repo: &Path, src: &Path, name: &str) -> Result<SetImportReport, String> {
    let id = slug(name);
    if id.is_empty() {
        return Err("give the set a name with letters or digits".into());
    }
    if !src.is_dir() {
        return Err(format!("`{}` is not a folder", src.display()));
    }
    let mut plan: Vec<(String, String, Vec<u8>)> = Vec::new();
    let mut skipped = 0;
    for (label, dir, meta) in entries(src) {
        if !meta.is_dir() {
            continue;
        }
        for (file, path, meta) in entries(&dir) {
            if !meta.is_file() {
                continue;
            }
            if meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES || plan.len() >= MAX_IMPORT_IMAGES {
                skipped += 1;
                continue;
            }
            match std::fs::read(&path) {
                Ok(bytes) if image_mime(&bytes).is_some() => {
                    plan.push((label.clone(), file, bytes))
                }
                _ => skipped += 1,
            }
        }
    }
    let labels: std::collections::BTreeSet<&str> =
        plan.iter().map(|(l, _, _)| l.as_str()).collect();
    if labels.len() < 2 {
        return Err(format!(
            "`{}` needs at least two subfolders of images (folder name = label); found {}",
            src.display(),
            labels.len()
        ));
    }
    let dest = repo.join(ROOT).join(&id);
    let staging = repo.join(ROOT).join(format!(".{id}.importing"));
    let io = |e: std::io::Error| format!("can't write the set ({e})");
    let _ = std::fs::remove_dir_all(&staging);
    for (label, file, bytes) in &plan {
        let dir = staging.join(label);
        std::fs::create_dir_all(&dir).map_err(io)?;
        let mut path = dir.join(file);
        if !has_image_ext(&path) {
            let ext = match image_mime(bytes) {
                Some("image/png") => "png",
                Some("image/gif") => "gif",
                Some("image/webp") => "webp",
                _ => "jpg",
            };
            path.set_extension(ext);
        }
        std::fs::write(&path, bytes).map_err(io)?;
    }
    std::fs::write(
        staging.join("set.json"),
        json!({ "title": name.trim() }).to_string(),
    )
    .map_err(io)?;
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(io)?;
    }
    std::fs::rename(&staging, &dest).map_err(io)?;
    let set = list_sets(repo)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or("the imported set has no usable images")?;
    Ok(SetImportReport { set, skipped })
}

// ---------------------------------------------------------------------------
// image_set_show: look at one image or a pair, then show it marked
// ---------------------------------------------------------------------------

/// The tool behind the look and the marked figure. Replay knows it by name:
/// a look's pictures are rebuilt from its result ([`look_blocks`]).
pub(crate) const SHOW_TOOL: &str = "image_set_show";
/// Longest side of an image a look sends to the model: enough to place a
/// feature in the grid, small enough to cost little context.
pub const LOOK_PX: u32 = 512;
/// Columns (A–D) and rows (1–4) of the look grid. Coarse on purpose: a
/// vision model places a region in a named cell far more reliably than it
/// gives a pixel box.
pub const GRID: u32 = 4;
/// Longest note on a mark, in characters: it names the feature.
pub const MAX_NOTE_CHARS: usize = 40;
/// Most marks on one image.
const MAX_MARKS: usize = 3;
/// Longest caption under a shown figure, in characters.
const MAX_CAPTION_CHARS: usize = 120;
/// Starts the line of a look's result that names what it sent.
/// [`look_blocks`] reads it back, as `attachments::sketch_blocks` reads an
/// answer's `sketches`.
const LOOKED: &str = "looked at: ";
/// What a model that can't see images is told when it asks to look or mark.
const BLIND: &str = "this model can't see images, so it can't look at set images or choose cells to mark. Call image_set_show without `look` and without `marks` to show the image or the pair unmarked, and say in words where to look.";

/// One outlined region of a shown image: grid cells as 0-based
/// `(column, row)`, and the note that names the feature (may be empty).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mark {
    cells: Vec<(u32, u32)>,
    note: String,
}

/// One image of an `image_set_show` call, found in the set.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    label: String,
    image: String,
    path: PathBuf,
    marks: Vec<Mark>,
}

/// A grid cell as 0-based `(column, row)` from its name: `B2` is `(1, 1)`.
fn parse_cell(name: &str) -> Option<(u32, u32)> {
    let mut chars = name.trim().chars();
    let (col, row) = (chars.next()?, chars.next()?);
    if chars.next().is_some() {
        return None;
    }
    let col = u32::from(col.to_ascii_uppercase()).checked_sub(u32::from('A'))?;
    let row = row.to_digit(10)?.checked_sub(1)?;
    (col < GRID && row < GRID).then_some((col, row))
}

/// Text as one line for a figure or a result: whitespace runs become one
/// space, and control characters (which XML refuses) are dropped.
fn one_line(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The set and the one or two image references of a show call (also the
/// shape of the [`LOOKED`] line).
fn show_refs(args: &Value) -> Result<(&str, &[Value]), String> {
    let set_id = args
        .get("setId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("`setId` is required")?;
    let images = args
        .get("images")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .filter(|a| matches!(a.len(), 1 | 2))
        .ok_or("`images` must list one or two images, each `{ label, image }`")?;
    Ok((set_id, images))
}

/// The label and the file name of one image reference.
fn ref_names(item: &Value) -> Result<(&str, &str), String> {
    let name = |key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    name("label").zip(name("image")).ok_or_else(|| {
        "each image needs `label` and `image`, as a graded drill item's `images` gives them".into()
    })
}

/// The marks of one image: at most [`MAX_MARKS`], each with at least one
/// cell and a note of at most [`MAX_NOTE_CHARS`] characters.
fn parse_marks(value: Option<&Value>) -> Result<Vec<Mark>, String> {
    let list = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(v) => v
            .as_array()
            .ok_or("`marks` must be a list of `{ cells, note? }`")?,
    };
    if list.len() > MAX_MARKS {
        return Err(format!(
            "at most {MAX_MARKS} marks on an image; mark only what decides the label"
        ));
    }
    let mut marks = Vec::with_capacity(list.len());
    for mark in list {
        let names = mark
            .get("cells")
            .and_then(Value::as_array)
            .filter(|c| !c.is_empty())
            .ok_or("each mark needs `cells`, for example [\"B2\", \"C2\"]")?;
        let mut cells = Vec::with_capacity(names.len());
        for name in names {
            let cell = name.as_str().and_then(parse_cell).ok_or_else(|| {
                format!(
                    "{name} is not a grid cell; a cell is a column A–D and a row 1–4, for example \"B2\""
                )
            })?;
            cells.push(cell);
        }
        let note = match mark.get("note") {
            None | Some(Value::Null) => String::new(),
            Some(v) => one_line(v.as_str().ok_or("a mark's `note` must be text")?),
        };
        let len = note.chars().count();
        if len > MAX_NOTE_CHARS {
            return Err(format!(
                "a note is at most {MAX_NOTE_CHARS} characters (this one has {len}); name the feature in a few words"
            ));
        }
        marks.push(Mark { cells, note });
    }
    Ok(marks)
}

/// A show call's set and images, each found in the set. The label a figure
/// prints over a picture is the folder its file is in, so the tutor can't
/// show an image under a label the set doesn't give it.
fn parse_show(repo: &Path, args: &Value) -> Result<(String, Vec<Shown>), String> {
    let (set_id, items) = show_refs(args)?;
    let set = load_set(repo, set_id)?;
    let mut shown = Vec::with_capacity(items.len());
    for item in items {
        let (label, image) = ref_names(item)?;
        let Some(files) = set.get(label) else {
            let labels: Vec<&str> = set.keys().map(String::as_str).collect();
            return Err(format!(
                "the set has no label `{label}`; its labels: {}",
                labels.join(", ")
            ));
        };
        // Matched against the folder's listing, never joined into a path:
        // no spelling of `image` can name a file outside its label folder.
        let Some(path) = files.iter().find(|p| file_name(p) == image) else {
            let known: Vec<&str> = files.iter().take(8).map(|p| file_name(p)).collect();
            return Err(format!(
                "label `{label}` has no image `{image}`; use an `image` name from a graded drill item, or one of: {}{}",
                known.join(", "),
                if files.len() > known.len() { ", …" } else { "" }
            ));
        };
        shown.push(Shown {
            label: label.to_owned(),
            image: image.to_owned(),
            path: path.clone(),
            marks: parse_marks(item.get("marks"))?,
        });
    }
    if shown.len() == 2 && shown[0].path == shown[1].path {
        return Err("both images are the same one; a pair needs two different images".into());
    }
    Ok((set_id.to_owned(), shown))
}

/// The file of `image` under `label` in set `set_id`, for replay: found by
/// listing the three folders on the way (as [`parse_show`] finds it, never
/// by joining a name into a path) without reading the rest of the set.
fn locate(repo: &Path, set_id: &str, label: &str, image: &str) -> Option<PathBuf> {
    let dir = |parent: &Path, name: &str| {
        entries(parent)
            .into_iter()
            .find(|(n, _, m)| n == name && m.is_dir())
            .map(|(_, p, _)| p)
    };
    let label_dir = dir(&dir(&repo.join(ROOT), set_id)?, label)?;
    label_images(&label_dir)
        .into_iter()
        .find(|p| file_name(p) == image)
}

/// 5×7 bitmaps of the cell-name characters `A B C D 1 2 3 4`, one row per
/// byte, the left pixel in bit 4. The `image` crate as built here draws no
/// text, and eight glyphs don't justify a font dependency.
const GLYPHS: [[u8; 7]; 8] = [
    [
        0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
    ], // A
    [
        0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
    ], // B
    [
        0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
    ], // C
    [
        0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
    ], // D
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ], // 1
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ], // 2
    [
        0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
    ], // 3
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ], // 4
];

/// Paint a rectangle, clipped to the image.
fn fill(img: &mut image::RgbImage, x: u32, y: u32, w: u32, h: u32, colour: [u8; 3]) {
    for py in y..(y + h).min(img.height()) {
        for px in x..(x + w).min(img.width()) {
            img.put_pixel(px, py, image::Rgb(colour));
        }
    }
}

/// How many image pixels one glyph pixel covers in a `cw`×`ch` grid cell: 2
/// when the name plate (13×9 glyph pixels) then takes at most half the cell
/// each way, else 1, else no plate (the look's text explains the grid too).
fn plate_unit(cw: u32, ch: u32) -> Option<u32> {
    [2, 1].into_iter().find(|u| 26 * u <= cw && 18 * u <= ch)
}

/// Draw the look grid over `img`: the lines between the [`GRID`] columns and
/// rows, and each cell's name on a plate in its top-left corner. Lines and
/// plates are black and white together, so they show on any picture.
fn draw_grid(img: &mut image::RgbImage) {
    const WHITE: [u8; 3] = [255; 3];
    const BLACK: [u8; 3] = [0; 3];
    let (w, h) = img.dimensions();
    for k in 1..GRID {
        let (x, y) = (w * k / GRID, h * k / GRID);
        fill(img, x.saturating_sub(1), 0, 1, h, WHITE);
        fill(img, x, 0, 1, h, BLACK);
        fill(img, 0, y.saturating_sub(1), w, 1, WHITE);
        fill(img, 0, y, w, 1, BLACK);
    }
    let Some(unit) = plate_unit(w / GRID, h / GRID) else {
        return;
    };
    for col in 0..GRID {
        for row in 0..GRID {
            // Clear of the grid lines along the cell's top and left edges.
            let (x, y) = (w * col / GRID + 2, h * row / GRID + 2);
            fill(img, x, y, 13 * unit, 9 * unit, BLACK);
            let name = [GLYPHS[col as usize], GLYPHS[(GRID + row) as usize]];
            for (i, glyph) in (0u32..).zip(name) {
                for (r, bits) in (0u32..).zip(glyph) {
                    for c in (0..5u32).filter(|&c| bits & (0b10000 >> c) != 0) {
                        let gx = x + unit * (1 + 6 * i + c);
                        fill(img, gx, y + unit * (1 + r), unit, unit, WHITE);
                    }
                }
            }
        }
    }
}

/// The picture a look sends: the image fitted to [`LOOK_PX`] on its long
/// side (a small one is enlarged, so the grid stays readable) with the grid
/// drawn over it, as JPEG bytes.
fn look_image(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if !matches!(image_mime(bytes), Some("image/png" | "image/jpeg")) {
        return Err(
            "a GIF or WebP image can't be looked at here (no grid can be drawn on it); show it without marks"
                .into(),
        );
    }
    let img =
        image::load_from_memory(bytes).map_err(|e| format!("the image can't be decoded ({e})"))?;
    let fitted = if img.width().max(img.height()) > LOOK_PX {
        img.thumbnail(LOOK_PX, LOOK_PX)
    } else {
        img.resize(LOOK_PX, LOOK_PX, image::imageops::FilterType::Triangle)
    };
    let mut picture = fitted.into_rgb8();
    draw_grid(&mut picture);
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode_image(&picture)
        .map_err(|e| format!("the image can't be re-encoded ({e})"))?;
    Ok(out)
}

/// A set file as it was when its look picture was made.
type LookKey = (PathBuf, u64, Option<std::time::SystemTime>);
/// The last few look pictures, base64. Replay stores no image bytes: a look
/// is rebuilt for every request until its section is done, and decoding a
/// large photo each time would be work thrown away.
static LOOKS: Mutex<Vec<(LookKey, String)>> = Mutex::new(Vec::new());
const LOOKS_KEPT: usize = 8;

/// The look picture of a set file, as base64 JPEG.
fn look_data(path: &Path) -> Result<String, String> {
    let read = |e: std::io::Error| format!("can't read the image ({e})");
    let meta = std::fs::metadata(path).map_err(read)?;
    let key: LookKey = (path.to_owned(), meta.len(), meta.modified().ok());
    if let Some((_, data)) = crate::lock(&LOOKS).iter().find(|(k, _)| *k == key) {
        return Ok(data.clone());
    }
    let bytes = std::fs::read(path).map_err(read)?;
    let data = base64::engine::general_purpose::STANDARD.encode(look_image(&bytes)?);
    let mut kept = crate::lock(&LOOKS);
    if kept.len() >= LOOKS_KEPT {
        kept.remove(0);
    }
    kept.push((key, data.clone()));
    Ok(data)
}

/// The text result of a look. Its last line ([`LOOKED`]) names the images,
/// for the model to reuse and for [`look_blocks`] to send.
fn look_text(set_id: &str, shown: &[Shown]) -> Result<String, String> {
    for s in shown {
        // Made now: a picture that can't be made is this call's error, and
        // the request that follows finds it ready.
        look_data(&s.path).map_err(|e| format!("`{}`: {e}", s.image))?;
    }
    let images: Vec<Value> = shown
        .iter()
        .map(|s| json!({ "label": s.label, "image": s.image }))
        .collect();
    let count = if shown.len() == 1 {
        "1 image follows"
    } else {
        "2 images follow"
    };
    Ok(format!(
        "Look: {count} this result, for you only; the learner has been shown nothing. A grid is drawn over each image: columns A–D left to right, rows 1–4 top to bottom, every cell named in its top-left corner (A1 is the top-left cell, D4 the bottom-right). To show the learner, call image_set_show again with the same `setId` and `images`, without `look`, adding to each image `marks: [{{ cells, note }}]`: the cells that cover the deciding feature, and a note of at most {MAX_NOTE_CHARS} characters that names it.\n{LOOKED}{}",
        json!({ "setId": set_id, "images": images })
    ))
}

/// What the model gets after a look's result: per image, one line and the
/// gridded picture, or a line saying why it isn't there (`withheld`: the
/// model can't see images, or the look's section is done; or the set no
/// longer has the file). Empty for any other result. The same two rules as
/// a learner's drawing (`attachments::sketch_blocks`).
pub(crate) fn look_blocks(
    repo: Option<&Path>,
    withheld: Option<&str>,
    content: &str,
) -> Vec<ContentBlock> {
    let Some(looked) = content
        .lines()
        .find_map(|l| l.strip_prefix(LOOKED))
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
    else {
        return Vec::new();
    };
    let Ok((set_id, items)) = show_refs(&looked) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Ok((label, image)) = ref_names(item) else {
            continue;
        };
        let data = match withheld {
            None => repo
                .and_then(|r| locate(r, set_id, label, image))
                .and_then(|p| look_data(&p).ok()),
            Some(_) => None,
        };
        match data {
            Some(data) => {
                out.push(ContentBlock::text(format!(
                    "[set image `{label}` {image}, with the A–D × 1–4 grid]"
                )));
                out.push(ContentBlock::Image {
                    media_type: "image/jpeg".into(),
                    data,
                });
            }
            None => out.push(ContentBlock::text(format!(
                "[set image `{label}` {image}] ({})",
                withheld.unwrap_or(NO_VISION)
            ))),
        }
    }
    out
}

/// A rectangle in a figure's units.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Canvas width of a show figure. One picture and a pair use the same
/// canvas, so labels and notes come out the same size in both.
const SHOW_W: f64 = 516.0;
const SHOW_MARGIN: f64 = 12.0;
/// Frame width of a picture shown alone, and of each picture of a pair.
const SINGLE_W: f64 = 320.0;
const PAIR_W: f64 = 240.0;
/// Tallest a picture is drawn.
const FRAME_H: f64 = 300.0;
/// Height of the label line above the pictures.
const LABEL_H: f64 = 24.0;

/// Where a `width`×`height` picture sits in `frame`: scaled to fit, centred
/// across, against the top. The rest of the frame is padding, so a mark is
/// mapped onto this area and not onto the frame.
fn picture_area(width: u32, height: u32, frame: Rect) -> Rect {
    let (pw, ph) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (frame.w / pw).min(frame.h / ph);
    let (w, h) = (pw * scale, ph * scale);
    Rect {
        x: frame.x + (frame.w - w) / 2.0,
        y: frame.y,
        w,
        h,
    }
}

/// The bounding box of `cells` (at least one) on a picture occupying `area`.
fn cells_rect(cells: &[(u32, u32)], area: Rect) -> Rect {
    let (mut c0, mut c1, mut r0, mut r1) = (GRID, 0, GRID, 0);
    for &(c, r) in cells {
        c0 = c0.min(c);
        c1 = c1.max(c + 1);
        r0 = r0.min(r);
        r1 = r1.max(r + 1);
    }
    let (cw, ch) = (area.w / f64::from(GRID), area.h / f64::from(GRID));
    Rect {
        x: area.x + f64::from(c0) * cw,
        y: area.y + f64::from(r0) * ch,
        w: f64::from(c1.saturating_sub(c0)) * cw,
        h: f64::from(r1.saturating_sub(r0)) * ch,
    }
}

/// The frame of each picture of a show figure: one centred, or two side by
/// side, all as tall as the tallest picture comes out.
fn show_frames(sizes: &[(u32, u32)]) -> Vec<Rect> {
    let w = if sizes.len() > 1 { PAIR_W } else { SINGLE_W };
    let n = sizes.len() as f64;
    let left = (SHOW_W - n * w - (n - 1.0) * SHOW_MARGIN) / 2.0;
    let tallest = Rect {
        x: 0.0,
        y: 0.0,
        w,
        h: FRAME_H,
    };
    let h = sizes
        .iter()
        .map(|&(pw, ph)| picture_area(pw, ph, tallest).h)
        .fold(0.0, f64::max);
    (0..sizes.len())
        .map(|i| Rect {
            x: left + i as f64 * (w + SHOW_MARGIN),
            y: SHOW_MARGIN + LABEL_H,
            w,
            h,
        })
        .collect()
}

/// Rough drawn width of a character at `font` px. SVG can't measure text; a
/// plate a little too wide is better than text running out of it.
fn char_width(c: char, font: f64) -> f64 {
    font * if c.is_ascii() { 0.6 } else { 1.0 }
}

fn text_width(text: &str, font: f64) -> f64 {
    text.chars().map(|c| char_width(c, font)).sum()
}

/// `text` in lines of at most `max` px at `font` px, broken between words;
/// a word wider than a line (text without spaces) breaks where it must.
fn wrap(text: &str, font: f64, max: f64) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let space = if line.is_empty() {
            0.0
        } else {
            char_width(' ', font)
        };
        if text_width(&line, font) + space + text_width(word, font) <= max {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        for c in word.chars() {
            if !line.is_empty() && text_width(&line, font) + char_width(c, font) > max {
                lines.push(std::mem::take(&mut line));
            }
            line.push(c);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// `text` cut to `max` px at `font` px, ending in an ellipsis when cut.
fn fit_text(text: &str, font: f64, max: f64) -> String {
    if text_width(text, font) <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut width = char_width('…', font);
    for c in text.chars() {
        width += char_width(c, font);
        if width > max {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// One picture of a show figure.
struct Panel<'a> {
    label: &'a str,
    /// The picture as a `data:` URI.
    uri: String,
    /// Its pixel size, for the aspect ratio.
    size: (u32, u32),
    marks: &'a [Mark],
}

/// The learner's figure: each picture under its label, an outline around
/// each mark's cells with the note right under the outline, the caption
/// below. No grid: that is the tutor's aid, not part of the picture.
fn show_svg(panels: &[Panel<'_>], caption: &str) -> String {
    // Ink on paper (ui-design §5.3, light theme) in either theme: outlines
    // and notes sit on the picture, not on the page. The pale halo under
    // the dark outline keeps it visible on a dark picture.
    const INK: &str = "#1C1B19";
    const PAPER: &str = "#FBFAF7";
    const NOTE_FONT: f64 = 13.0;
    const NOTE_LINE: f64 = 16.0;
    const NOTE_W: f64 = 150.0;
    let sizes: Vec<(u32, u32)> = panels.iter().map(|p| p.size).collect();
    let mut body = String::new();
    let mut bottom: f64 = 0.0;
    for (panel, frame) in panels.iter().zip(show_frames(&sizes)) {
        let area = picture_area(panel.size.0, panel.size.1, frame);
        bottom = bottom.max(area.y + area.h);
        let _ = write!(
            body,
            r#"<text x="{:.1}" y="{:.1}" text-anchor="middle" font-size="15" font-weight="600" fill="currentColor">{}</text><image x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" preserveAspectRatio="xMidYMid meet" href="{}"/>"#,
            frame.x + frame.w / 2.0,
            SHOW_MARGIN + 15.0,
            esc(&fit_text(&one_line(panel.label), 15.0, frame.w)),
            area.x,
            area.y,
            area.w,
            area.h,
            esc(&panel.uri)
        );
        let outlines: Vec<Rect> = panel
            .marks
            .iter()
            .map(|m| cells_rect(&m.cells, area))
            .collect();
        for o in &outlines {
            for (stroke, width) in [(PAPER, 5), (INK, 2)] {
                let _ = write!(
                    body,
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="none" stroke="{stroke}" stroke-width="{width}" stroke-linejoin="round"/>"#,
                    o.x, o.y, o.w, o.h
                );
            }
        }
        // Notes go on after every outline, so no outline crosses a note.
        let mut plates: Vec<Rect> = Vec::new();
        for (mark, o) in panel.marks.iter().zip(&outlines) {
            let lines = wrap(&mark.note, NOTE_FONT, NOTE_W);
            if lines.is_empty() {
                continue;
            }
            let widest = lines
                .iter()
                .map(|l| text_width(l, NOTE_FONT))
                .fold(0.0, f64::max);
            let (w, h) = (widest + 10.0, lines.len() as f64 * NOTE_LINE + 6.0);
            let x = o.x.min(frame.x + frame.w - w).max(frame.x);
            let mut y = o.y + o.h + 5.0;
            // A note that would land on an earlier one goes below it.
            while let Some(hit) = plates
                .iter()
                .find(|p| x < p.x + p.w && p.x < x + w && y < p.y + p.h && p.y < y + h)
            {
                y = hit.y + hit.h + 3.0;
            }
            let _ = write!(
                body,
                r#"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" rx="3" fill="{PAPER}" stroke="{INK}" stroke-width="1"/>"#
            );
            for (i, line) in lines.iter().enumerate() {
                let _ = write!(
                    body,
                    r#"<text x="{:.1}" y="{:.1}" font-size="{NOTE_FONT}" fill="{INK}">{}</text>"#,
                    x + 5.0,
                    y + 15.0 + i as f64 * NOTE_LINE,
                    esc(line)
                );
            }
            plates.push(Rect { x, y, w, h });
            bottom = bottom.max(y + h);
        }
    }
    let mut height = bottom + SHOW_MARGIN;
    for line in wrap(caption, 13.0, SHOW_W - 2.0 * SHOW_MARGIN) {
        let _ = write!(
            body,
            r#"<text x="{SHOW_MARGIN}" y="{:.1}" fill="currentColor">{}</text>"#,
            height + 12.0,
            esc(&line)
        );
        height += 18.0;
    }
    let height = height.ceil();
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {SHOW_W} {height}" width="{SHOW_W}" height="{height}" font-family="sans-serif" font-size="13">{body}</svg>"#
    )
}

/// The pixel size of a PNG or JPEG, read from its header. `None` for GIF
/// and WebP, which this build can't decode.
fn pixel_size(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// `image_set_show`: a look's text and no figure, or the text and the
/// learner's figure. `vision` is whether the calling model can see images.
pub fn show_tool(
    repo: &Path,
    args: &Value,
    vision: bool,
) -> Result<(String, Option<ArtifactPayload>), String> {
    let look = args.get("look").and_then(Value::as_bool) == Some(true);
    // Said first: a model that can't see has no use for a corrected name.
    if look && !vision {
        return Err(BLIND.into());
    }
    let (set_id, shown) = parse_show(repo, args)?;
    let marks: usize = shown.iter().map(|s| s.marks.len()).sum();
    if look && marks > 0 {
        return Err(
            "`look` and `marks` don't go together: look first, then call again without `look`, with the marks"
                .into(),
        );
    }
    // A mark from a model that never saw the picture would be a guess drawn
    // as fact.
    if marks > 0 && !vision {
        return Err(BLIND.into());
    }
    if look {
        return Ok((look_text(&set_id, &shown)?, None));
    }
    let caption = match args.get("caption") {
        None | Some(Value::Null) => String::new(),
        Some(v) => one_line(v.as_str().ok_or("`caption` must be text")?),
    };
    if caption.chars().count() > MAX_CAPTION_CHARS {
        return Err(format!(
            "a caption is at most {MAX_CAPTION_CHARS} characters"
        ));
    }
    let budget = EMBED_BUDGET / shown.len();
    let mut panels = Vec::with_capacity(shown.len());
    for s in &shown {
        let bytes =
            std::fs::read(&s.path).map_err(|e| format!("can't read `{}` ({e})", s.image))?;
        let mime = image_mime(&bytes)
            .ok_or_else(|| format!("`{}` is not a PNG, JPEG, GIF or WebP image", s.image))?;
        let size = pixel_size(&bytes);
        if size.is_none() && !s.marks.is_empty() {
            return Err(format!(
                "`{}` is a GIF or WebP image, which can't be marked here; show it without marks",
                s.image
            ));
        }
        panels.push(Panel {
            label: &s.label,
            uri: encode_fit(&bytes, mime, budget).map_err(|e| format!("`{}`: {e}", s.image))?,
            // Unknown size: the frame's shape, and the image fits itself in.
            size: size.unwrap_or((4, 3)),
            marks: &s.marks,
        });
    }
    let labels: Vec<String> = shown.iter().map(|s| one_line(&s.label)).collect();
    let names: Vec<String> = shown
        .iter()
        .zip(&labels)
        .map(|(s, label)| format!("`{label}` {}", s.image))
        .collect();
    let text = format!(
        "Figure ready: {}, {}, {}.",
        names.join(" beside "),
        if shown.len() == 1 {
            "under its label"
        } else {
            "each under its label"
        },
        match marks {
            0 => "no marks".to_owned(),
            1 => "1 feature outlined".to_owned(),
            n => format!("{n} features outlined"),
        }
    );
    let title = if caption.is_empty() {
        labels.join(" and ")
    } else {
        caption.clone()
    };
    let images: Vec<Value> = shown
        .iter()
        .map(|s| json!({ "label": s.label, "image": s.image }))
        .collect();
    let mut data = json!({ "setId": set_id, "title": title, "images": images });
    data[crate::artifacts::STATIC] = json!(true);
    Ok((
        text,
        Some(ArtifactPayload {
            kind: "svg".into(),
            svg: show_svg(&panels, &caption),
            data,
        }),
    ))
}

/// The `image-set` built-in.
pub struct ImageSetPlugin {
    pkg: NativePackage,
    repo: PathBuf,
}

impl ImageSetPlugin {
    pub fn new(env: &NativeEnv) -> Self {
        Self::at(env.repo.clone())
    }

    pub fn at(repo: PathBuf) -> Self {
        let pkg = NativePackage::parse(
            include_str!("image-set/plugin.toml"),
            &[
                (
                    "schemas/image_set_list.json",
                    include_str!("image-set/schemas/image_set_list.json"),
                ),
                (
                    "schemas/image_set_drill.json",
                    include_str!("image-set/schemas/image_set_drill.json"),
                ),
                (
                    "schemas/image_set_show.json",
                    include_str!("image-set/schemas/image_set_show.json"),
                ),
                (
                    "prompts/tutor.md",
                    include_str!("image-set/prompts/tutor.md"),
                ),
                (
                    "prompts/practice.md",
                    include_str!("image-set/prompts/practice.md"),
                ),
                (
                    "views/drill.html",
                    include_str!("image-set/views/drill.html"),
                ),
            ],
        )
        .expect("the image-set package is valid");
        Self { pkg, repo }
    }
}

/// `image_set_list`: the sets as JSON, or how the learner adds one.
pub fn list_tool(repo: &Path) -> String {
    let sets = list_sets(repo);
    if sets.is_empty() {
        return format!(
            "No image sets yet. The learner adds one on a desktop with Settings → Libraries → Import image set… (a folder with one subfolder of images per label); it is copied into `{ROOT}/` in their data and syncs."
        );
    }
    serde_json::to_string_pretty(&sets).unwrap_or_default()
}

/// `image_set_drill`: the tool text (with the target) and the figure.
pub fn drill_tool(
    repo: &Path,
    args: &Value,
    rng: &mut Rng,
) -> Result<(String, ArtifactPayload), String> {
    let set_id = args
        .get("setId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("`setId` is required")?;
    let n = args
        .get("n")
        .and_then(Value::as_u64)
        .ok_or("`n` must be a whole number")? as usize;
    let format = args
        .get("format")
        .and_then(Value::as_str)
        .and_then(Format::parse)
        .ok_or("`format` must be classify, same-or-different or odd-one-out")?;
    let labels: Option<Vec<String>> = match args.get("labels") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|_| "`labels` must be a list of label names")?,
        ),
    };
    let set = load_set(repo, set_id)?;
    let choices: Vec<String> = chosen_labels(&set, labels.as_deref())?
        .into_iter()
        .map(str::to_owned)
        .collect();
    let items = plan_drill(&set, labels.as_deref(), n, format, rng)?;
    let drill = build_drill(set_id, &items, format, &choices)?;
    let svg = render(&drill.data)?;
    let text = format!(
        "Drill ready: {} {} item(s) from `{set_id}` over {}. Ask it with question_ask, view: {{ artifactId: <the id below>, task, target }}, with this target copied exactly (it is the answer key; never show or hint it):\ntarget: {}",
        items.len(),
        format.as_str(),
        choices.join(", "),
        drill.target
    );
    Ok((
        text,
        ArtifactPayload {
            kind: "svg".into(),
            svg,
            data: drill.data,
        },
    ))
}

impl Plugin for ImageSetPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.pkg.manifest
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.pkg.tools.clone()
    }

    fn fragment(&self, agent: &str) -> String {
        self.pkg.fragment(agent)
    }

    fn view_html(&self) -> Result<String, String> {
        self.pkg.view_html()
    }

    fn grade(&self, answer: &Value, target: &Value) -> Result<Value, String> {
        grade(answer, target)
    }

    fn call(self: Arc<Self>, name: &str, args: &Value, ctx: PluginContext) -> ToolFuture {
        let repo = self.repo.clone();
        match self.pkg.entry(name) {
            Some("list") => blocking(move || done(list_tool(&repo))),
            Some("drill") => {
                let args = args.clone();
                blocking(move || match drill_tool(&repo, &args, &mut Rng::fresh()) {
                    Ok((text, artifact)) => {
                        let mut out = done(text);
                        out.artifact = Some(artifact);
                        out
                    }
                    Err(e) => fail(e),
                })
            }
            Some("show") => {
                let args = args.clone();
                blocking(move || match show_tool(&repo, &args, ctx.vision) {
                    Ok((text, artifact)) => {
                        let mut out = done(text);
                        out.artifact = artifact;
                        out
                    }
                    Err(e) => fail(e),
                })
            }
            _ => ready(fail(format!("image-set has no tool `{name}`"))),
        }
    }
}

impl crate::Harness {
    /// The labelled image sets in the data repo (`image_set_list`'s view).
    pub fn image_sets(&self) -> Vec<SetInfo> {
        list_sets(&self.repo)
    }

    /// Copy a learner's labelled folder (subfolder name = label) into the
    /// data repo as an image set named `name` (default: the folder name).
    /// Desktop only, like library import; blocking.
    pub fn image_set_import(
        &self,
        path: &str,
        name: Option<&str>,
    ) -> Result<SetImportReport, crate::Error> {
        use crate::Error;
        if self.is_mobile() {
            return Err(Error::Invalid(
                "image sets are imported on a desktop; this device uses the synced copies".into(),
            ));
        }
        let raw = crate::files::expand_home(path.trim());
        if !raw.is_absolute() {
            return Err(Error::Invalid(format!("`{path}` is not an absolute path")));
        }
        let source = raw
            .canonicalize()
            .map_err(|e| Error::Invalid(format!("can't open `{path}` ({e})")))?;
        let repo = self
            .repo
            .canonicalize()
            .unwrap_or_else(|_| self.repo.clone());
        if repo.starts_with(&source) || source.starts_with(&repo) {
            return Err(Error::Invalid(format!(
                "`{path}` contains or is inside the app's data folder; pick the labelled folder itself"
            )));
        }
        let folder = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&folder);
        import(&self.repo, &source, name).map_err(Error::Invalid)
    }

    /// Delete image set `id` from the data repo (every device, at the next
    /// sync). The folder it was imported from is not touched.
    pub fn image_set_remove(&self, id: &str) -> Result<(), crate::Error> {
        let dir = self.repo.join(ROOT).join(id);
        if !valid_id(id) || !dir.is_dir() {
            return Err(crate::Error::NotFound(format!("image set `{id}`")));
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lh-imageset-{name}-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png(w: u32, h: u32, shade: u8) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([shade, 0, 0]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// `<repo>/image-sets/<id>/<label>/<label>-<i>.png`, `per` images each.
    fn make_set(repo: &Path, id: &str, labels: &[&str], per: usize) {
        for (li, label) in labels.iter().enumerate() {
            let dir = repo.join(ROOT).join(id).join(label);
            std::fs::create_dir_all(&dir).unwrap();
            for i in 0..per {
                std::fs::write(
                    dir.join(format!("{label}-{i}.png")),
                    png(4, 4, (li * 40 + i) as u8),
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn listing_counts_usable_images_per_label_and_skips_the_rest() {
        let repo = scratch("list");
        make_set(&repo, "birds", &["crow", "raven"], 3);
        let set = repo.join(ROOT).join("birds");
        std::fs::write(set.join("crow/notes.txt"), "x").unwrap();
        std::fs::write(set.join("crow/.hidden.png"), png(2, 2, 1)).unwrap();
        std::fs::write(set.join("crow/empty.png"), b"").unwrap();
        std::fs::create_dir_all(set.join("empty-label")).unwrap();
        std::fs::create_dir_all(set.join(".git/objects")).unwrap();
        std::fs::write(set.join("set.json"), r#"{"title":"Corvids"}"#).unwrap();
        std::fs::create_dir_all(repo.join(ROOT).join("nothing/also-nothing")).unwrap();
        make_set(&repo, "art", &["baroque"], 1);

        let sets = list_sets(&repo);
        assert_eq!(sets.len(), 2, "{sets:?}");
        assert_eq!(sets[0].id, "art");
        assert_eq!(sets[0].title, "art");
        assert_eq!(sets[1].title, "Corvids");
        assert_eq!(sets[1].size, 6);
        assert_eq!(
            sets[1].labels,
            vec![
                LabelInfo {
                    label: "crow".into(),
                    count: 3
                },
                LabelInfo {
                    label: "raven".into(),
                    count: 3
                }
            ]
        );
        assert!(list_sets(&scratch("none")).is_empty());
        let err = load_set(&repo, "../birds").unwrap_err();
        assert!(err.contains("available sets: art, birds"), "{err}");
    }

    #[test]
    fn classify_interleaves_labels_and_keys_each_image_with_its_folder() {
        let repo = scratch("classify");
        make_set(&repo, "s", &["a", "b", "c"], 2);
        let set = load_set(&repo, "s").unwrap();
        for seed in 1..20 {
            let items =
                plan_drill(&set, None, 10, Format::Classify, &mut Rng::seeded(seed)).unwrap();
            assert_eq!(items.len(), 10);
            for w in items.windows(2) {
                assert_ne!(w[0].key, w[1].key, "consecutive items share a label");
            }
            for it in &items {
                let (label, path) = &it.images[0];
                assert_eq!(it.key, json!(label));
                assert_eq!(
                    path.parent()
                        .unwrap()
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap(),
                    label
                );
            }
        }
        // A label filter keeps only those labels.
        let only: Vec<String> = vec!["a".into(), "c".into()];
        let items =
            plan_drill(&set, Some(&only), 6, Format::Classify, &mut Rng::seeded(3)).unwrap();
        assert!(items.iter().all(|i| i.key != json!("b")));
        let err = plan_drill(
            &set,
            Some(&["a".into(), "z".into()]),
            2,
            Format::Classify,
            &mut Rng::seeded(1),
        )
        .unwrap_err();
        assert!(err.contains("no label `z`"), "{err}");
        let err = plan_drill(
            &set,
            Some(&["a".into()]),
            2,
            Format::Classify,
            &mut Rng::seeded(1),
        )
        .unwrap_err();
        assert!(err.contains("at least two labels"), "{err}");
        let err = plan_drill(&set, None, 13, Format::OddOneOut, &mut Rng::seeded(1)).unwrap_err();
        assert!(err.contains("at most 12 odd-one-out items"), "{err}");
    }

    #[test]
    fn pair_and_triple_keys_match_the_labels_shown() {
        let repo = scratch("pairs");
        make_set(&repo, "s", &["a", "b"], 3);
        let set = load_set(&repo, "s").unwrap();
        let items =
            plan_drill(&set, None, 8, Format::SameOrDifferent, &mut Rng::seeded(7)).unwrap();
        let same = items.iter().filter(|i| i.key == json!("same")).count();
        assert_eq!(same, 4, "half the pairs are same-label");
        for it in &items {
            let [(la, pa), (lb, pb)] = [&it.images[0], &it.images[1]];
            assert_eq!(it.key == json!("same"), la == lb);
            assert_ne!(pa, pb, "a pair never shows one image twice");
        }
        let items = plan_drill(&set, None, 6, Format::OddOneOut, &mut Rng::seeded(9)).unwrap();
        for it in &items {
            let odd = it.key.as_u64().unwrap() as usize;
            let labels: Vec<&String> = it.images.iter().map(|(l, _)| l).collect();
            let others: Vec<&&String> = labels
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != odd)
                .map(|(_, l)| l)
                .collect();
            assert_eq!(others[0], others[1]);
            assert_ne!(labels[odd], *others[0]);
        }
    }

    #[test]
    fn drill_data_hides_labels_and_large_images_are_downscaled() {
        let repo = scratch("data");
        make_set(&repo, "s", &["secretalpha", "secretbeta"], 2);
        std::fs::write(
            repo.join(ROOT).join("s/secretalpha/big.png"),
            png(1200, 800, 9),
        )
        .unwrap();
        let set = load_set(&repo, "s").unwrap();
        let items = plan_drill(&set, None, 6, Format::Classify, &mut Rng::seeded(5)).unwrap();
        let choices: Vec<String> = set.keys().cloned().collect();
        let drill = build_drill("s", &items, Format::Classify, &choices).unwrap();
        // The view sees the choices but not which image is which.
        let mut data = drill.data.clone();
        data["choices"] = json!([]);
        assert!(
            !data.to_string().contains("secret"),
            "labels leaked into the view data"
        );
        assert_eq!(drill.target["key"].as_array().unwrap().len(), 6);
        // The image references travel with the key (file names spell the
        // label here, as they often do), each naming a file under its label.
        let names = drill.target["images"].as_array().unwrap();
        assert_eq!(names.len(), 6);
        for (i, name) in names.iter().enumerate() {
            let label = drill.target["labels"][i][0].as_str().unwrap();
            let file = name[0].as_str().unwrap();
            assert!(
                repo.join(ROOT).join("s").join(label).join(file).is_file(),
                "{label}/{file}"
            );
        }
        assert!(
            !data.to_string().contains(".png"),
            "image names leaked into the view data"
        );
        // A graded item names its image the way `image_set_show` takes it.
        let graded = grade(&json!({ "answers": drill.target["key"] }), &drill.target).unwrap();
        assert_eq!(
            graded["items"][2]["images"],
            json!([{ "label": drill.target["labels"][2][0], "image": names[2][0] }])
        );

        let uri = data_uri(&repo.join(ROOT).join("s/secretalpha/big.png"), EMBED_BUDGET).unwrap();
        let b64 = uri
            .strip_prefix("data:image/jpeg;base64,")
            .expect("downscaled to JPEG");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        let img = image::load_from_memory(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (DISPLAY_PX, 240));
        let small = data_uri(
            &repo.join(ROOT).join("s/secretbeta/secretbeta-0.png"),
            EMBED_BUDGET,
        )
        .unwrap();
        assert!(small.starts_with("data:image/png;base64,"));
        std::fs::write(repo.join("fake.png"), b"not an image").unwrap();
        assert!(data_uri(&repo.join("fake.png"), EMBED_BUDGET).is_err());

        let svg = render(&drill.data).unwrap();
        assert_eq!(svg.matches("<image ").count(), 6);
        let clean = crate::artifacts::sanitize_svg(&svg).unwrap();
        assert_eq!(
            clean.matches("data:image/").count(),
            6,
            "the sanitizer keeps data: images"
        );
        assert!(
            !svg.contains("secret") && !svg.contains(".png"),
            "labels or image names leaked into the figure"
        );
    }

    /// Pixel noise compresses badly, so it exercises the size budget.
    fn noise_png(w: u32, h: u32, seed: u32) -> Vec<u8> {
        let mut s = seed.wrapping_mul(2_654_435_761) | 1;
        let img = image::RgbImage::from_fn(w, h, |_, _| {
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

    #[test]
    fn a_full_drill_of_large_images_fits_the_artifact_caps() {
        let repo = scratch("budget");
        for (li, label) in ["a", "b", "c"].iter().enumerate() {
            let dir = repo.join(ROOT).join("s").join(label);
            std::fs::create_dir_all(&dir).unwrap();
            for i in 0..4 {
                std::fs::write(
                    dir.join(format!("{i}.png")),
                    noise_png(600, 400, (li * 10 + i + 1) as u32),
                )
                .unwrap();
            }
        }
        let set = load_set(&repo, "s").unwrap();
        let items = plan_drill(&set, None, 12, Format::OddOneOut, &mut Rng::seeded(2)).unwrap();
        let drill = build_drill("s", &items, Format::OddOneOut, &[]).unwrap();
        let svg = render(&drill.data).unwrap();
        assert!(
            svg.len() <= crate::artifacts::MAX_SVG_BYTES,
            "svg is {} bytes",
            svg.len()
        );
        assert!(drill.data.to_string().len() <= 256 * 1024);
        assert_eq!(
            crate::artifacts::sanitize_svg(&svg)
                .unwrap()
                .matches("<image")
                .count(),
            36
        );

        // One image under a tight budget shrinks below the display size.
        let uri = data_uri(&repo.join(ROOT).join("s/a/0.png"), 6000).unwrap();
        assert!(uri.len() <= 6000, "{}", uri.len());
        let b64 = uri.strip_prefix("data:image/jpeg;base64,").unwrap();
        let img = image::load_from_memory(
            &base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap(),
        )
        .unwrap();
        assert!(img.width() < DISPLAY_PX);
        let gif = b"GIF89a"
            .iter()
            .copied()
            .chain(std::iter::repeat_n(0, 4000))
            .collect::<Vec<u8>>();
        let err = encode_fit(&gif, "image/gif", 1000).unwrap_err();
        assert!(err.contains("GIF or WebP"), "{err}");
    }

    /// A target as `build_drill` would sign it.
    fn signed(format: &str, key: Value, labels: Value) -> Value {
        let check = target_check(format, &key, &labels);
        json!({ "format": format, "key": key, "labels": labels, "check": check })
    }

    #[test]
    fn grading_scores_items_and_counts_confusions() {
        let target = signed(
            "classify",
            json!(["crow", "raven", "crow", "rook"]),
            json!([["crow"], ["raven"], ["crow"], ["rook"]]),
        );
        let r = grade(
            &json!({ "answers": ["raven", "raven", "raven", "rook"] }),
            &target,
        )
        .unwrap();
        assert_eq!(r["correct"], json!(false));
        assert_eq!(r["score"], json!(2));
        assert_eq!(
            r["confusions"],
            json!([{ "expected": "crow", "given": "raven", "count": 2 }])
        );
        assert_eq!(r["detail"], json!("2/4 correct; confused: crow → raven ×2"));
        assert_eq!(
            r["items"][1],
            json!({ "item": 2, "expected": "raven", "given": "raven", "correct": true })
        );
        let all = grade(
            &json!({ "answers": ["crow", "raven", "crow", "rook"] }),
            &target,
        )
        .unwrap();
        assert_eq!(all["correct"], json!(true));
        assert_eq!(all["confusions"], json!([]));
        let err = grade(&json!({ "answers": ["crow"] }), &target).unwrap_err();
        assert!(err.contains("expected 4 answers, got 1"), "{err}");
        assert!(grade(&json!({ "answers": [] }), &json!({ "probe": "Vout" })).is_err());

        // A miscopied key is refused, not graded.
        let mut tampered = target.clone();
        tampered["key"][0] = json!("raven");
        let err = grade(
            &json!({ "answers": ["raven", "raven", "crow", "rook"] }),
            &tampered,
        )
        .unwrap_err();
        assert!(err.contains("not copied exactly"), "{err}");

        let pairs = signed(
            "same-or-different",
            json!(["different", "same"]),
            json!([["crow", "raven"], ["crow", "crow"]]),
        );
        let r = grade(&json!({ "answers": ["same", "different"] }), &pairs).unwrap();
        assert_eq!(r["score"], json!(0));
        assert_eq!(
            r["confusions"],
            json!([{ "expected": "crow", "given": "raven", "count": 1 }])
        );

        let odd = signed(
            "odd-one-out",
            json!([2]),
            json!([["crow", "crow", "raven"]]),
        );
        let r = grade(&json!({ "answers": [0] }), &odd).unwrap();
        assert_eq!(
            r["confusions"],
            json!([{ "expected": "raven", "given": "crow", "count": 1 }])
        );
        assert_eq!(r["items"][0]["expected"], json!("C (raven)"));
        assert_eq!(
            grade(&json!({ "answers": [2] }), &odd).unwrap()["correct"],
            json!(true)
        );

        // A target that names its images: each row carries them with the
        // label at each position. They are outside `check`, and a list that
        // doesn't match the key is left out rather than refused.
        let mut named = odd.clone();
        named["images"] = json!([["c1.png", "c2.png", "r1.png"]]);
        let r = grade(&json!({ "answers": [0] }), &named).unwrap();
        assert_eq!(
            r["items"][0]["images"],
            json!([
                { "label": "crow", "image": "c1.png" },
                { "label": "crow", "image": "c2.png" },
                { "label": "raven", "image": "r1.png" }
            ])
        );
        named["images"] = json!([]);
        let r = grade(&json!({ "answers": [0] }), &named).unwrap();
        assert!(r["items"][0].get("images").is_none(), "{r}");
    }

    #[test]
    fn import_copies_real_images_by_label_and_replaces_the_set() {
        let repo = scratch("import-repo");
        let src = scratch("import-src");
        std::fs::create_dir_all(src.join("Gothic")).unwrap();
        std::fs::create_dir_all(src.join("Romanesque")).unwrap();
        std::fs::write(src.join("Gothic/a.png"), png(3, 3, 1)).unwrap();
        std::fs::write(src.join("Gothic/b"), png(3, 3, 2)).unwrap();
        std::fs::write(src.join("Gothic/fake.jpg"), b"text").unwrap();
        std::fs::write(src.join("Romanesque/c.png"), png(3, 3, 3)).unwrap();
        std::fs::write(src.join("loose.png"), png(3, 3, 4)).unwrap();

        let report = import(&repo, &src, "Church styles!").unwrap();
        assert_eq!(report.set.id, "church-styles");
        assert_eq!(report.set.title, "Church styles!");
        assert_eq!(report.skipped, 1);
        assert_eq!(
            report.set.labels,
            vec![
                LabelInfo {
                    label: "Gothic".into(),
                    count: 2
                },
                LabelInfo {
                    label: "Romanesque".into(),
                    count: 1
                }
            ]
        );
        assert!(
            repo.join(ROOT).join("church-styles/Gothic/b.png").is_file(),
            "extension added from content"
        );
        assert!(src.join("Gothic/b").is_file(), "the source is untouched");

        std::fs::remove_dir_all(src.join("Romanesque")).unwrap();
        let err = import(&repo, &src, "Church styles").unwrap_err();
        assert!(err.contains("at least two subfolders"), "{err}");
        assert_eq!(
            list_sets(&repo)[0].size,
            3,
            "a failed import leaves the old set"
        );
        std::fs::create_dir_all(src.join("Baroque")).unwrap();
        std::fs::write(src.join("Baroque/d.png"), png(3, 3, 5)).unwrap();
        let again = import(&repo, &src, "church styles").unwrap();
        assert_eq!(
            again
                .set
                .labels
                .iter()
                .map(|l| l.label.as_str())
                .collect::<Vec<_>>(),
            ["Baroque", "Gothic"]
        );
        assert!(import(&repo, &src, "  !!  ").is_err());
    }

    /// The tutor's path: list, drill, copy the target from the tool text
    /// into the question, the view submits answers, the plugin grades.
    #[tokio::test]
    async fn the_drill_tool_text_carries_a_target_the_plugin_grades() {
        let repo = scratch("tool");
        let plugin = Arc::new(ImageSetPlugin::at(repo.clone()));
        assert!(plugin.view_html().unwrap().contains("type: 'submit'"));
        assert!(plugin.fragment("practice").contains("image_set_drill"));
        let ctx = PluginContext {
            session_id: "s".into(),
            platform: "desktop".into(),
            vision: true,
        };
        let empty = Arc::clone(&plugin)
            .call("image_set_list", &json!({}), ctx.clone())
            .await;
        assert!(
            empty.content.starts_with("No image sets yet"),
            "{}",
            empty.content
        );

        make_set(&repo, "birds", &["crow", "raven", "rook"], 3);
        let listed = Arc::clone(&plugin)
            .call("image_set_list", &json!({}), ctx.clone())
            .await;
        let sets: Value = serde_json::from_str(&listed.content).unwrap();
        assert_eq!(sets[0]["labels"][2], json!({ "label": "rook", "count": 3 }));

        let args = json!({ "setId": "birds", "labels": ["crow", "raven"], "n": 5, "format": "classify", "interleave": true });
        let out = Arc::clone(&plugin)
            .call("image_set_drill", &args, ctx.clone())
            .await;
        assert!(!out.is_error, "{}", out.content);
        let artifact = out.artifact.expect("a drill figure");
        assert_eq!(artifact.data["choices"], json!(["crow", "raven"]));
        assert_eq!(artifact.data["items"].as_array().unwrap().len(), 5);
        let line = out
            .content
            .lines()
            .find_map(|l| l.strip_prefix("target: "))
            .unwrap();
        let target: Value = serde_json::from_str(line).unwrap();
        let key = target["key"].clone();
        let r = plugin.grade(&json!({ "answers": key }), &target).unwrap();
        assert_eq!(r["correct"], json!(true));
        assert_eq!(r["score"], json!(5));

        let missing = Arc::clone(&plugin)
            .call(
                "image_set_drill",
                &json!({ "setId": "fish", "n": 2, "format": "classify", "interleave": true }),
                ctx,
            )
            .await;
        assert!(
            missing.is_error && missing.content.contains("available sets: birds"),
            "{}",
            missing.content
        );
    }

    fn context(vision: bool) -> PluginContext {
        PluginContext {
            session_id: "s".into(),
            platform: "desktop".into(),
            vision,
        }
    }

    async fn show(
        plugin: &Arc<ImageSetPlugin>,
        args: &Value,
        vision: bool,
    ) -> crate::plugins::ToolOutcome {
        Arc::clone(plugin)
            .call(SHOW_TOOL, args, context(vision))
            .await
    }

    #[test]
    fn marked_cells_land_on_the_picture_not_on_the_padding_beside_it() {
        let frame = Rect {
            x: 10.0,
            y: 40.0,
            w: 240.0,
            h: 300.0,
        };
        // Wide: it fills the frame's width and leaves the rest of the height.
        let wide = picture_area(960, 320, frame);
        assert_eq!(
            wide,
            Rect {
                x: 10.0,
                y: 40.0,
                w: 240.0,
                h: 80.0,
            }
        );
        // B2 with C2: the middle half across, the second quarter down.
        let mark = cells_rect(
            &[parse_cell("C2").unwrap(), parse_cell("B2").unwrap()],
            wide,
        );
        assert_eq!(
            mark,
            Rect {
                x: 70.0,
                y: 60.0,
                w: 120.0,
                h: 20.0,
            }
        );
        // Tall: it fills the height and is centred, padding left and right.
        let tall = picture_area(300, 600, frame);
        assert_eq!(
            tall,
            Rect {
                x: 55.0,
                y: 40.0,
                w: 150.0,
                h: 300.0,
            }
        );
        // D4 is the picture's bottom-right corner, not the frame's.
        assert_eq!(
            cells_rect(&[parse_cell("d4").unwrap()], tall),
            Rect {
                x: 167.5,
                y: 265.0,
                w: 37.5,
                h: 75.0,
            }
        );
        // Cells in any order: the box spans them.
        assert_eq!(
            cells_rect(&[(3, 2), (0, 0)], tall),
            Rect {
                x: 55.0,
                y: 40.0,
                w: 150.0,
                h: 225.0,
            }
        );
        for area in [wide, tall] {
            for col in 0..GRID {
                for row in 0..GRID {
                    let cell = cells_rect(&[(col, row)], area);
                    assert!(
                        cell.x >= area.x
                            && cell.y >= area.y
                            && cell.x + cell.w <= area.x + area.w
                            && cell.y + cell.h <= area.y + area.h,
                        "{cell:?} leaves {area:?}"
                    );
                }
            }
        }
        assert_eq!(parse_cell("A1"), Some((0, 0)));
        assert_eq!(parse_cell(" b3 "), Some((1, 2)));
        for bad in ["E1", "A5", "A0", "2B", "B22", "B", ""] {
            assert_eq!(parse_cell(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_pair_sits_side_by_side_in_one_row_and_a_single_picture_is_centred() {
        let pair = show_frames(&[(960, 320), (300, 600)]);
        let [a, b] = pair[..] else {
            panic!("{pair:?}");
        };
        assert!(a.x >= 0.0 && b.x + b.w <= SHOW_W, "{pair:?}");
        assert!(a.x + a.w < b.x, "the frames touch or overlap: {pair:?}");
        assert_eq!(a.x, SHOW_W - (b.x + b.w), "uneven side margins");
        assert_eq!((a.y, a.w, a.h), (b.y, b.w, b.h));
        // The row is as tall as the tall picture comes out (capped), and
        // each picture stays inside its own frame.
        assert_eq!(a.h, FRAME_H);
        for (size, frame) in [((960, 320), a), ((300, 600), b)] {
            let area = picture_area(size.0, size.1, frame);
            assert!(
                area.x >= frame.x && area.x + area.w <= frame.x + frame.w && area.h <= frame.h,
                "{area:?} leaves {frame:?}"
            );
        }
        let single = show_frames(&[(640, 320)]);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].x + single[0].w / 2.0, SHOW_W / 2.0);
        assert_eq!(single[0].h, 160.0, "no taller than its picture");
    }

    /// The glyph at place `i` of a name plate starting at (`x`, `y`), read
    /// back one sample per glyph pixel.
    fn read_glyph(img: &image::RgbImage, x: u32, y: u32, i: u32) -> [u8; 7] {
        std::array::from_fn(|r| {
            (0..5u32).fold(0u8, |bits, c| {
                let px = img.get_pixel(x + 2 * (1 + 6 * i + c), y + 2 * (1 + r as u32));
                bits << 1 | u8::from(px.0[0] > 128)
            })
        })
    }

    #[test]
    fn the_look_grid_names_every_cell_in_its_own_corner() {
        // Wide and tall: columns are the letters and rows the digits in both.
        for (w, h) in [(512, 256), (256, 512)] {
            let mut img = image::RgbImage::from_pixel(w, h, image::Rgb([120; 3]));
            draw_grid(&mut img);
            for col in 0..GRID {
                for row in 0..GRID {
                    let (x, y) = (w * col / GRID + 2, h * row / GRID + 2);
                    assert_eq!(
                        [read_glyph(&img, x, y, 0), read_glyph(&img, x, y, 1)],
                        [GLYPHS[col as usize], GLYPHS[4 + row as usize]],
                        "cell ({col}, {row}) of {w}×{h}"
                    );
                    // The middle of the cell is still the picture.
                    let mid = img.get_pixel(w * col / GRID + w / 8, h * row / GRID + h / 8);
                    assert_eq!(mid.0, [120; 3]);
                }
            }
            // A line between columns and one between rows: dark beside light.
            assert_eq!(img.get_pixel(w / 4, h / 8 + 20).0, [0; 3]);
            assert_eq!(img.get_pixel(w / 4 - 1, h / 8 + 20).0, [255; 3]);
            assert_eq!(img.get_pixel(w / 8 + 20, h / 2).0, [0; 3]);
            assert_eq!(img.get_pixel(w / 8 + 20, h / 2 - 1).0, [255; 3]);
        }
        // Cells too small for a readable name get none (the lines stay).
        assert_eq!(plate_unit(128, 64), Some(2));
        assert_eq!(plate_unit(40, 30), Some(1));
        assert_eq!(plate_unit(20, 30), None);
    }

    #[test]
    fn a_look_picture_is_about_512_px_on_its_long_side_whatever_the_source() {
        let size = |bytes: &[u8]| {
            let img = image::load_from_memory(&look_image(bytes).unwrap()).unwrap();
            (img.width(), img.height())
        };
        assert_eq!(size(&png(1200, 400, 9)), (512, 171));
        assert_eq!(size(&png(300, 600, 9)), (256, 512));
        // A tiny image is enlarged: the cell names have to be readable.
        assert_eq!(size(&png(4, 4, 9)), (512, 512));
        let gif = b"GIF89a"
            .iter()
            .copied()
            .chain(std::iter::repeat_n(0, 40))
            .collect::<Vec<u8>>();
        let err = look_image(&gif).unwrap_err();
        assert!(err.contains("GIF or WebP"), "{err}");
    }

    #[tokio::test]
    async fn a_marked_pair_of_large_images_is_a_figure_the_sanitizer_keeps_within_the_caps() {
        let repo = scratch("show");
        for (label, seed) in [("crow", 1), ("raven", 2)] {
            let dir = repo.join(ROOT).join("birds").join(label);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("big.png"), noise_png(960, 640, seed)).unwrap();
        }
        let plugin = Arc::new(ImageSetPlugin::at(repo.clone()));
        let args = json!({ "setId": "birds", "caption": "Bill & throat", "images": [
            { "label": "crow", "image": "big.png",
              "marks": [{ "cells": ["C2", "b2"], "note": "slim <bill>" }] },
            { "label": "raven", "image": "big.png", "marks": [{ "cells": ["D4"] }] },
        ] });
        let out = show(&plugin, &args, true).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            "Figure ready: `crow` big.png beside `raven` big.png, each under its label, 2 features outlined."
        );
        let artifact = out.artifact.expect("the learner's figure");
        assert!(
            artifact.svg.len() <= crate::artifacts::MAX_SVG_BYTES,
            "svg is {} bytes",
            artifact.svg.len()
        );
        // What the core stores is what the sanitizer lets through.
        let svg = crate::artifacts::sanitize_svg(&artifact.svg).unwrap();
        assert_eq!(svg.matches("<image ").count(), 2);
        assert_eq!(
            svg.matches("data:image/jpeg;base64,").count(),
            2,
            "the sanitizer keeps both pictures"
        );
        for label in ["crow", "raven"] {
            assert!(
                svg.contains(&format!(">{label}</text>")),
                "`{label}` is not on the figure"
            );
        }
        // Each 960×640 picture is 240×160: the first at (12, 36), the second
        // at (264, 36). B2 with C2 on the first, D4 on the second.
        assert!(
            svg.contains(r#"<rect x="72.0" y="76.0" width="120.0" height="40.0" fill="none""#),
            "no outline over B2–C2 of the first picture"
        );
        assert!(
            svg.contains(r#"<rect x="444.0" y="156.0" width="60.0" height="40.0" fill="none""#),
            "no outline over D4 of the second picture"
        );
        assert!(svg.contains("slim &lt;bill&gt;</text>"), "the note");
        assert!(svg.contains("Bill &amp; throat</text>"), "the caption");
        // Static, so the drill view is never opened for it; no image bytes
        // in the data.
        assert!(crate::artifacts::is_static(&artifact.data));
        assert_eq!(artifact.data["title"], json!("Bill & throat"));
        assert!(artifact.data.to_string().len() < 1024);

        // An unmarked pair is a figure too, and needs no vision.
        let plain = json!({ "setId": "birds", "images": [
            { "label": "crow", "image": "big.png" },
            { "label": "raven", "image": "big.png" },
        ] });
        let out = show(&plugin, &plain, false).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.ends_with("no marks."), "{}", out.content);
        let artifact = out.artifact.unwrap();
        assert!(!artifact.svg.contains("<rect"), "nothing is outlined");
        assert_eq!(artifact.data["title"], json!("crow and raven"));
        // A note is short, and marks are few.
        let mut long = args.clone();
        long["images"][0]["marks"][0]["note"] = json!("x".repeat(MAX_NOTE_CHARS + 1));
        let out = show(&plugin, &long, true).await;
        assert!(
            out.is_error
                && out
                    .content
                    .contains("at most 40 characters (this one has 41)"),
            "{}",
            out.content
        );
        let mut bad = args.clone();
        bad["images"][1]["marks"][0]["cells"] = json!(["E9"]);
        let out = show(&plugin, &bad, true).await;
        assert!(
            out.is_error && out.content.contains("\"E9\" is not a grid cell"),
            "{}",
            out.content
        );
    }

    #[tokio::test]
    async fn show_refuses_names_that_reach_outside_the_set_and_unknown_images() {
        let repo = scratch("escape");
        make_set(&repo, "birds", &["crow", "raven"], 2);
        make_set(&repo, "other", &["owl", "hawk"], 1);
        // Real images where a name joined into a path would find them.
        let outside = repo.join("secret.png");
        std::fs::write(&outside, png(8, 8, 1)).unwrap();
        std::fs::write(repo.join(ROOT).join("birds/top.png"), png(8, 8, 2)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, repo.join(ROOT).join("birds/crow/link.png")).unwrap();
        let plugin = Arc::new(ImageSetPlugin::at(repo.clone()));
        let absolute = outside.to_string_lossy().into_owned();
        let cases = [
            ("birds", "crow", "../raven/raven-0.png", "has no image"),
            ("birds", "crow", "../top.png", "has no image"),
            ("birds", "crow", "../../../secret.png", "has no image"),
            ("birds", "crow", absolute.as_str(), "has no image"),
            ("birds", "crow", "link.png", "has no image"),
            ("birds", "..", "top.png", "no label `..`"),
            ("birds", "../other/owl", "owl-0.png", "no label"),
            ("../image-sets/birds", "crow", "crow-0.png", "no image set"),
            ("birds", "crow", "raven-0.png", "has no image `raven-0.png`"),
            (
                "birds",
                "crow",
                "crow-9.png",
                "one of: crow-0.png, crow-1.png",
            ),
            ("birds", "rook", "crow-0.png", "its labels: crow, raven"),
        ];
        for (set, label, image, why) in cases {
            for look in [true, false] {
                let args = json!({ "setId": set, "look": look,
                    "images": [{ "label": label, "image": image }] });
                let out = show(&plugin, &args, true).await;
                assert!(
                    out.is_error && out.artifact.is_none() && out.content.contains(why),
                    "{set}/{label}/{image}: {}",
                    out.content
                );
            }
            // Nor does replay send it, whatever a result's line says.
            let forged = format!(
                "{LOOKED}{}",
                json!({ "setId": set, "images": [{ "label": label, "image": image }] })
            );
            let blocks = look_blocks(Some(&repo), None, &forged);
            assert!(
                !blocks
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Image { .. })),
                "{set}/{label}/{image} was sent"
            );
        }
        // The same image twice is not a pair, and three are one too many.
        let crow = json!({ "label": "crow", "image": "crow-0.png" });
        let twice = json!({ "setId": "birds", "images": [crow, crow] });
        let out = show(&plugin, &twice, true).await;
        assert!(
            out.is_error && out.content.contains("the same one"),
            "{}",
            out.content
        );
        let three = json!({ "setId": "birds", "images": [crow, crow, crow] });
        let out = show(&plugin, &three, true).await;
        assert!(
            out.is_error && out.content.contains("one or two images"),
            "{}",
            out.content
        );
        let ok = json!({ "setId": "birds", "images": [crow] });
        let out = show(&plugin, &ok, true).await;
        assert!(!out.is_error && out.artifact.is_some(), "{}", out.content);
    }

    fn tool_op(call_id: &str, args: Value, result: Option<(&str, bool)>) -> crate::sessions::Op {
        crate::sessions::Op::Tool(crate::sessions::ToolOp {
            op_id: crate::sessions::op_id(),
            at: crate::now_iso(),
            call_id: call_id.into(),
            name: SHOW_TOOL.into(),
            args,
            result: result.map(|(content, is_error)| crate::sessions::ToolResultValue {
                content: content.into(),
                is_error,
            }),
            agent: None,
            plugin: None,
            platforms: None,
        })
    }

    #[tokio::test]
    async fn a_look_reaches_the_model_once_and_is_a_line_once_its_section_is_done() {
        use crate::replay::conversation_with;
        use crate::sessions::{new_message, Op};
        use providers::Role;

        let repo = scratch("look");
        make_set(&repo, "birds", &["crow", "raven"], 2);
        let wide = repo.join(ROOT).join("birds/crow/wide.png");
        std::fs::write(&wide, png(1200, 400, 90)).unwrap();
        let plugin = Arc::new(ImageSetPlugin::at(repo.clone()));
        let args = json!({ "setId": "birds", "look": true, "images": [
            { "label": "crow", "image": "wide.png" },
            { "label": "raven", "image": "raven-1.png" },
        ] });
        let looked = show(&plugin, &args, true).await;
        assert!(!looked.is_error, "{}", looked.content);
        assert!(
            looked.artifact.is_none(),
            "a look shows the learner nothing"
        );
        assert!(
            looked.content.contains("columns A–D") && looked.content.contains("rows 1–4"),
            "the result names the grid: {}",
            looked.content
        );

        // A section's turn: the call, its result, the tutor's words.
        let session = |content: &str, is_error: bool| {
            vec![
                crate::agent::phase_op(crate::state::Phase::Teach, Some("s1".into())),
                Op::Message(new_message(Role::User, "I mixed them up".into())),
                tool_op("k1", args.clone(), None),
                tool_op("k1", Value::Null, Some((content, is_error))),
                Op::Message(new_message(Role::Assistant, "Compare the bills.".into())),
                Op::Message(new_message(Role::User, "ok".into())),
            ]
        };
        let ops = session(&looked.content, false);
        let messages = conversation_with(&ops, Some(&repo), true, true, &[]);
        let at = messages
            .iter()
            .position(|m| matches!(m.content[..], [ContentBlock::ToolResult { .. }]))
            .expect("the look's result");
        // Right after the result, as the model's next input: a line and the
        // picture for each image, in the order asked.
        assert_eq!(messages[at + 1].role, Role::User);
        let follow = &messages[at + 1].content;
        assert_eq!(follow.len(), 4, "{follow:?}");
        let (ContentBlock::Text { text: first }, ContentBlock::Text { text: second }) =
            (&follow[0], &follow[2])
        else {
            panic!("{follow:?}");
        };
        let ContentBlock::Image { media_type, data } = &follow[1] else {
            panic!("{follow:?}");
        };
        assert!(matches!(follow[3], ContentBlock::Image { .. }));
        assert!(first.contains("`crow` wide.png"), "{first}");
        assert!(second.contains("`raven` raven-1.png"), "{second}");
        assert_eq!(media_type, "image/jpeg");
        let all = format!("{messages:?}");
        assert_eq!(all.matches("Image {").count(), 2, "one picture per image");
        // The picture is the small gridded one: 1200×400 fitted to 512, with
        // the light line left of the second column.
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap();
        let picture = image::load_from_memory(&bytes).unwrap().into_rgb8();
        assert_eq!(picture.dimensions(), (512, 171));
        let brightness = |x: u32| {
            let px = picture.get_pixel(x, 100).0;
            px.iter().map(|c| u32::from(*c)).sum::<u32>()
        };
        assert!(
            brightness(127) > brightness(60) + 200,
            "no grid line: {} beside {}",
            brightness(127),
            brightness(60)
        );

        // Its section is done: each picture is a line, not sent again.
        let finished = ["s1".to_owned()];
        let done = format!(
            "{:?}",
            conversation_with(&ops, Some(&repo), true, true, &finished)
        );
        assert_eq!(done.matches("Image {").count(), 0, "{done}");
        for line in [
            "[set image `crow` wide.png] (from a finished section, not sent again)",
            "[set image `raven` raven-1.png] (from a finished section, not sent again)",
        ] {
            assert!(done.contains(line), "{done}");
        }
        // The role's model was changed to one that can't see images.
        let blind = format!(
            "{:?}",
            conversation_with(&ops, Some(&repo), false, true, &[])
        );
        assert_eq!(blind.matches("Image {").count(), 0, "{blind}");
        assert!(
            blind.contains("[set image `crow` wide.png] (not sent to this model)"),
            "{blind}"
        );
        // Asked by a model that can't see: refused with what to do instead,
        // and nothing follows the refusal.
        let refused = show(&plugin, &args, false).await;
        assert!(refused.is_error && refused.artifact.is_none());
        assert!(
            refused.content.contains("can't see images") && refused.content.contains("unmarked"),
            "{}",
            refused.content
        );
        let after = format!(
            "{:?}",
            conversation_with(
                &session(&refused.content, true),
                Some(&repo),
                true,
                true,
                &[]
            )
        );
        assert!(
            !after.contains("Image {") && !after.contains("[set image"),
            "{after}"
        );
        // Marks from a model that can't see are refused the same way, and a
        // look never carries marks.
        let marked = json!({ "setId": "birds", "images": [
            { "label": "raven", "image": "raven-1.png", "marks": [{ "cells": ["A1"] }] }] });
        let out = show(&plugin, &marked, false).await;
        assert!(
            out.is_error && out.content.contains("can't see images"),
            "{}",
            out.content
        );
        let mut both = marked.clone();
        both["look"] = json!(true);
        let out = show(&plugin, &both, true).await;
        assert!(
            out.is_error && out.content.contains("look first"),
            "{}",
            out.content
        );

        // The set lost a file since: that picture is a line, the other stays.
        std::fs::remove_file(&wide).unwrap();
        let gone = format!(
            "{:?}",
            conversation_with(&ops, Some(&repo), true, true, &[])
        );
        assert_eq!(gone.matches("Image {").count(), 1, "{gone}");
        assert!(gone.contains("[set image `crow` wide.png] ("), "{gone}");
    }
}
