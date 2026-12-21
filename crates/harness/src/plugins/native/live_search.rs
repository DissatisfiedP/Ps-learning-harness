//! `live-search`: web search, page fetch and captioned image search inside
//! the lesson (docs/plugins.md §12.1, architecture §4.20 "Is web search
//! standard or a plugin?").
//!
//! - `live_search_web` runs the researcher's search chain
//!   (`research_search::search_at`: Brave with `BRAVE_API_KEY`, else
//!   Tavily with `TAVILY_API_KEY`, else Wikipedia) and returns the numbered
//!   source list.
//! - `live_search_fetch` is the researcher's `web::page_fetch`, behind the
//!   same URL guard (no loopback, private or metadata addresses, on every
//!   redirect hop).
//! - `live_search_images` searches images (Brave images, else Wikimedia
//!   Commons), downloads each through the guard (`crate::images::Finder`,
//!   shared with the core's `image_search`), and returns one `svg` artifact
//!   whose `<image>`s are `data:` URIs: the only image source the artifact
//!   sanitizer and the view CSP (`img-src data:`) allow, so nothing is
//!   loaded from the network when the figure is shown or replayed. The
//!   model gets the captions, source pages and credits as text; captions come
//!   from the source, never from the pixels.

use std::fmt::Write as _;
use std::sync::Arc;

use providers::ToolSpec;
use research_search::{Endpoints, Recency, SearchRequest};
use serde_json::{json, Value};

use super::{done, fail, NativeEnv, NativePackage};
use crate::images::{Fetched, Finder, Fit};
use crate::lock;
use crate::plugins::{ArtifactPayload, Plugin, PluginContext, PluginManifest, ToolFuture};
use crate::sessions::op_id;
use crate::web::GuardedClient;

/// Web results per search.
const WEB_RESULTS: usize = 8;
/// Images per figure: default and most.
const DEFAULT_IMAGES: usize = 4;
const MAX_IMAGES: usize = 6;
/// A caption the agent writes wraps onto at most [`CAPTION_MAX_LINES`] lines
/// of this many characters: a box is 300 units wide and text is 13 units, so
/// even a wide sans-serif face stays inside the image's own width.
const CAPTION_LINE_CHARS: usize = 34;
const CAPTION_MAX_LINES: usize = 4;
/// Longest caption taken, in characters.
const CAPTION_MAX_CHARS: usize = 300;
/// Sessions whose last search stays in memory so a second, captioned call
/// can reuse its images.
const HELD_SEARCHES: usize = 8;

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("`{key}` is required"))
}

async fn web(net: &Finder, args: &Value) -> Result<String, String> {
    let query = str_arg(args, "query")?;
    let recency = match args.get("recency").and_then(Value::as_str) {
        None => None,
        Some(r) => Some(
            serde_json::from_value::<Recency>(json!(r))
                .map_err(|_| format!("`recency` must be day, week, month or year, not `{r}`"))?,
        ),
    };
    let req = SearchRequest {
        query: query.to_owned(),
        recency,
        limit: Some(WEB_RESULTS),
    };
    let resp = research_search::search_at(&net.client, &req, &net.endpoints, &net.keys)
        .await
        .map_err(|e| format!("search failed: {e}"))?;
    Ok(research_search::format_for_llm(&resp))
}

async fn fetch(net: &Finder, args: &Value) -> Result<String, String> {
    crate::web::page_fetch(&net.web, str_arg(args, "url")?).await
}

fn image_count(args: &Value) -> usize {
    args.get("count")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_IMAGES, |c| c as usize)
        .clamp(1, MAX_IMAGES)
}

/// The agent's captions, one per image in the order the figure shows them;
/// none (or all empty) means no text under the images.
fn captions_arg(args: &Value) -> Result<Vec<String>, String> {
    let Some(list) = args.get("captions") else {
        return Ok(Vec::new());
    };
    let list = list
        .as_array()
        .ok_or("`captions` is a list of strings, one per image")?;
    if list.len() > MAX_IMAGES {
        return Err(format!("at most {MAX_IMAGES} captions"));
    }
    let captions = list
        .iter()
        .map(|c| {
            c.as_str()
                .map(|s| {
                    clip(
                        &s.split_whitespace().collect::<Vec<_>>().join(" "),
                        CAPTION_MAX_CHARS,
                    )
                })
                .ok_or("`captions` is a list of strings, one per image")
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if captions.iter().all(String::is_empty) {
        Vec::new()
    } else {
        captions
    })
}

/// One search kept for the session: the images a captioned second call
/// draws again without searching.
#[derive(Clone)]
struct Searched {
    query: String,
    count: usize,
    /// Marks the figures of one search: the captioned one replaces the plain
    /// one on screen (`ui/artifacts.js`).
    token: String,
    shown: Vec<Fetched>,
    failed: Vec<String>,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// `text` broken at spaces into at most [`CAPTION_MAX_LINES`] lines of
/// [`CAPTION_LINE_CHARS`] characters. What does not fit ends the last line
/// in "…".
fn wrap_caption(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut cut = false;
    for word in text.split_whitespace() {
        let word = if word.chars().count() > CAPTION_LINE_CHARS {
            clip(word, CAPTION_LINE_CHARS - 1)
        } else {
            word.to_owned()
        };
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > CAPTION_LINE_CHARS
        {
            lines.push(std::mem::take(&mut line));
            if lines.len() == CAPTION_MAX_LINES {
                cut = true;
                break;
            }
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if cut {
        if let Some(last) = lines.last_mut() {
            *last = clip(last, CAPTION_LINE_CHARS - 1);
            if !last.ends_with('…') {
                last.push('…');
            }
        }
    }
    lines
}

/// The figure: images two per row in fixed boxes. The source's own captions
/// are not drawn (they are metadata, often a catalogue field name and a
/// truncated title); only what the agent wrote is, wrapped to the image's
/// width, under that image.
pub fn figure(shown: &[Fetched], captions: &[String]) -> String {
    const BOX_W: usize = 300;
    const BOX_H: usize = 220;
    const LINE_H: usize = 17;
    let wrapped: Vec<Vec<String>> = (0..shown.len())
        .map(|i| captions.get(i).map_or_else(Vec::new, |c| wrap_caption(c)))
        .collect();
    let cols = shown.len().min(2);
    let rows = shown.len().div_ceil(2);
    let mut tops = Vec::with_capacity(rows);
    let mut bottom = 10;
    for r in 0..rows {
        tops.push(bottom);
        let lines = wrapped
            .iter()
            .skip(r * 2)
            .take(2)
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        bottom += BOX_H + 10 + if lines > 0 { 6 + LINE_H * lines } else { 0 };
    }
    let width = 10 + cols * (BOX_W + 10);
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {bottom}" width="{width}" height="{bottom}" font-family="sans-serif" font-size="13">"#
    );
    for (i, s) in shown.iter().enumerate() {
        let x = 10 + (i % 2) * (BOX_W + 10);
        let y = tops[i / 2];
        let _ = write!(
            svg,
            r#"<image x="{x}" y="{y}" width="{BOX_W}" height="{BOX_H}" preserveAspectRatio="xMidYMid meet" href="{}"/>"#,
            esc(&s.data_uri)
        );
        for (n, line) in wrapped[i].iter().enumerate() {
            let _ = write!(
                svg,
                r#"<text x="{x}" y="{}" fill="currentColor">{}</text>"#,
                y + BOX_H + 17 + n * LINE_H,
                esc(line)
            );
        }
    }
    svg.push_str("</svg>");
    svg
}

/// What the model reads: one entry per image, in the order the figure shows
/// them (the figure itself carries no numbers), and the captions it drew.
pub fn listing(query: &str, shown: &[Fetched], failed: &[String], captions: &[String]) -> String {
    let mut out = format!(
        "{} image(s) for \"{query}\", in the order the figure shows them (left to right, top to bottom):\n",
        shown.len()
    );
    for (i, s) in shown.iter().enumerate() {
        let _ = write!(
            out,
            "[{}] {}\n    source: {}\n",
            i + 1,
            s.source.caption,
            s.source.page_url
        );
        if let Some(credit) = &s.source.credit {
            let _ = writeln!(out, "    credit: {credit}");
        }
    }
    if !failed.is_empty() {
        let _ = writeln!(out, "Skipped (download failed): {}", failed.join("; "));
    }
    if captions.is_empty() {
        out.push_str("The figure has no text under the images. To add your own captions, call again with the same query and count and `captions`: the images are not searched again and the captioned figure replaces this one.\n");
    } else {
        for (i, c) in captions.iter().enumerate().take(shown.len()) {
            if !c.is_empty() {
                let _ = writeln!(out, "Caption drawn under [{}]: {c}", i + 1);
            }
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// Stored artifact data: the sources, not the pixels (they are in the
/// fallback figure already).
pub fn artifact_data(query: &str, shown: &[Fetched], captions: &[String], token: &str) -> Value {
    json!({
        "query": query,
        "search": token,
        "captioned": !captions.is_empty(),
        "images": shown.iter().enumerate().map(|(i, s)| json!({
            "n": i + 1,
            "caption": s.source.caption,
            "agentCaption": captions.get(i).filter(|c| !c.is_empty()),
            "pageUrl": s.source.page_url,
            "imageUrl": s.source.image_url,
            "credit": s.source.credit,
        })).collect::<Vec<_>>(),
    })
}

/// The `live-search` built-in.
pub struct LiveSearch {
    pkg: NativePackage,
    search: Finder,
    /// Per session, the last image search ([`HELD_SEARCHES`] sessions).
    last: std::sync::Mutex<std::collections::HashMap<String, Searched>>,
}

impl LiveSearch {
    pub fn new(env: &NativeEnv) -> Self {
        Self::with(Finder {
            client: env.client.clone(),
            // The same construction already succeeded for `Harness::web`.
            web: GuardedClient::new().expect("the guarded HTTP client builds"),
            endpoints: Endpoints::default(),
            keys: env.keys.clone(),
        })
    }

    pub fn with(search: Finder) -> Self {
        let pkg = NativePackage::parse(
            include_str!("live-search/plugin.toml"),
            &[
                (
                    "schemas/live_search_web.json",
                    include_str!("live-search/schemas/live_search_web.json"),
                ),
                (
                    "schemas/live_search_fetch.json",
                    include_str!("live-search/schemas/live_search_fetch.json"),
                ),
                (
                    "schemas/live_search_images.json",
                    include_str!("live-search/schemas/live_search_images.json"),
                ),
                (
                    "prompts/tutor.md",
                    include_str!("live-search/prompts/tutor.md"),
                ),
            ],
        )
        .expect("the live-search package is valid");
        Self {
            pkg,
            search,
            last: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl Plugin for LiveSearch {
    fn manifest(&self) -> &PluginManifest {
        &self.pkg.manifest
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.pkg.tools.clone()
    }

    fn fragment(&self, agent: &str) -> String {
        self.pkg.fragment(agent)
    }

    fn call(self: Arc<Self>, name: &str, args: &Value, ctx: PluginContext) -> ToolFuture {
        let entry = self.pkg.entry(name).map(str::to_owned);
        let name = name.to_owned();
        let args = args.clone();
        Box::pin(async move {
            let text = match entry.as_deref() {
                Some("web") => web(&self.search, &args).await,
                Some("fetch") => fetch(&self.search, &args).await,
                Some("images") => {
                    return match self.grid(&args, &ctx.session_id).await {
                        Ok((text, artifact)) => {
                            let mut out = done(text);
                            out.artifact = Some(artifact);
                            out
                        }
                        Err(e) => fail(e),
                    }
                }
                _ => Err(format!("live-search has no tool `{name}`")),
            };
            match text {
                Ok(text) => done(text),
                Err(e) => fail(e),
            }
        })
    }
}

impl LiveSearch {
    /// One grid figure. A call with `captions` for the query and count this
    /// session just searched draws those same images again with the
    /// captions (no new search, so the order the agent saw holds); the
    /// figure's `search` token is the same, so the UI shows only the
    /// captioned one. Otherwise it searches: up to `count` images, the
    /// figure's embed budget split across them (`Fit::grid`).
    async fn grid(&self, args: &Value, session: &str) -> Result<(String, ArtifactPayload), String> {
        let query = str_arg(args, "query")?;
        let count = image_count(args);
        let captions = captions_arg(args)?;
        let held = if captions.is_empty() {
            None
        } else {
            lock(&self.last)
                .get(session)
                .filter(|s| s.query == query && s.count == count)
                .cloned()
        };
        let searched = match held {
            Some(s) => s,
            None => {
                let (shown, failed) = self.search.find(query, count, Fit::grid(count)).await?;
                Searched {
                    query: query.to_owned(),
                    count,
                    token: op_id(),
                    shown,
                    failed,
                }
            }
        };
        {
            let mut last = lock(&self.last);
            if last.len() >= HELD_SEARCHES && !last.contains_key(session) {
                last.clear();
            }
            last.insert(session.to_owned(), searched.clone());
        }
        let Searched {
            token,
            shown,
            failed,
            ..
        } = searched;
        let text = listing(query, &shown, &failed, &captions);
        let artifact = ArtifactPayload {
            kind: "svg".into(),
            svg: figure(&shown, &captions),
            data: artifact_data(query, &shown, &captions, &token),
        };
        Ok((text, artifact))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::testing::{commons_page, png, serve};
    fn search_at(base: &str) -> Finder {
        Finder {
            client: providers::Client::new(),
            web: GuardedClient::exempting("127.0.0.1".parse().unwrap()).unwrap(),
            endpoints: Endpoints::local(base),
            keys: Default::default(),
        }
    }
    fn routes() -> Vec<(&'static str, u16, &'static str, Vec<u8>)> {
        let wiki = json!({ "query": { "search": [
            { "title": "Gothic architecture", "snippet": "pointed <span>arches</span> &amp; ribbed vaults" },
        ]}});
        let commons = json!({ "query": { "pages": [
            commons_page(3, "Big.png", "image/png", "/img/big.png", "A large <b>rose</b> window"),
            commons_page(1, "Chartres.jpg", "image/jpeg", "/img/small.png", "Chartres west front"),
            commons_page(2, "Broken.png", "image/png", "/img/broken.png", "Not really an image"),
            commons_page(4, "Plan.svg", "image/svg+xml", "/img/plan.svg", "A floor plan"),
        ]}});
        vec![
            ("/wiki/api.php", 200, "application/json", wiki.to_string().into_bytes()),
            ("/commons/api.php", 200, "application/json", commons.to_string().into_bytes()),
            (
                "/page",
                200,
                "text/html",
                b"<html><head><title>Rib vaults</title></head><body><h2>Structure</h2><p>Ribs carry the load.</p></body></html>".to_vec(),
            ),
            ("/img/small.png", 200, "image/png", png(40, 30, false)),
            ("/img/big.png", 200, "image/png", png(900, 700, true)),
            ("/img/broken.png", 200, "image/png", b"<html>moved</html>".to_vec()),
        ]
    }

    #[tokio::test]
    async fn web_search_lists_sources_and_fetch_reads_pages_through_the_guard() {
        let base = serve(routes());
        let s = search_at(&base);
        let text = web(&s, &json!({ "query": "gothic vaults", "recency": "year" }))
            .await
            .unwrap();
        assert!(
            text.starts_with(
                "[1] Gothic architecture\n    https://en.wikipedia.org/wiki/Gothic_architecture"
            ),
            "{text}"
        );
        assert!(text.contains("pointed arches & ribbed vaults"), "{text}");
        let err = web(&s, &json!({ "query": "x", "recency": "decade" }))
            .await
            .unwrap_err();
        assert!(err.contains("`recency` must be"), "{err}");
        assert!(web(&s, &json!({ "query": "  " })).await.is_err());

        let page = fetch(&s, &json!({ "url": format!("{base}/page") }))
            .await
            .unwrap();
        assert!(page.starts_with("# Rib vaults"), "{page}");
        assert!(
            page.contains("## Structure") && page.contains("Ribs carry the load."),
            "{page}"
        );
        let err = fetch(&s, &json!({ "url": format!("{base}/missing") }))
            .await
            .unwrap_err();
        assert!(err.contains("404"), "{err}");
        for blocked in [
            "http://10.0.0.1/admin",
            "http://169.254.169.254/latest/meta-data",
            "file:///etc/passwd",
        ] {
            let err = fetch(&s, &json!({ "url": blocked })).await.unwrap_err();
            assert!(
                err.contains("refused") || err.contains("http"),
                "{blocked}: {err}"
            );
        }
        // The production guard refuses the loopback server itself.
        let guarded = Finder {
            web: GuardedClient::new().unwrap(),
            ..s
        };
        let err = fetch(&guarded, &json!({ "url": format!("{base}/page") }))
            .await
            .unwrap_err();
        assert!(err.contains("refused"), "{err}");
    }

    /// The key saved in Settings sends web search to Brave; Wikipedia, which
    /// this server does not serve, would have failed.
    #[tokio::test]
    async fn a_key_saved_in_settings_sends_web_search_to_brave() {
        let hits = json!({ "web": { "results": [
            { "title": "Linen suits", "url": "https://brave.example/suits", "description": "how to wear one" },
        ]}});
        let base = serve(vec![(
            "/brave/web",
            200,
            "application/json",
            hits.to_string().into_bytes(),
        )]);
        let s = search_at(&base);
        s.keys.set_brave(Some("saved-key".into()));
        let out = web(&s, &json!({ "query": "linen suit" })).await.unwrap();
        assert!(out.contains("https://brave.example/suits"), "{out}");
    }

    /// A Tavily key saved in Settings sends web search to Tavily when Brave
    /// has no key.
    #[tokio::test]
    async fn a_tavily_key_saved_in_settings_sends_web_search_to_tavily() {
        let hits = json!({ "results": [
            { "title": "Loafers", "url": "https://tavily.example/loafers", "content": "with a suit" },
        ]});
        let base = serve(vec![(
            "/tavily/search",
            200,
            "application/json",
            hits.to_string().into_bytes(),
        )]);
        let s = search_at(&base);
        s.keys.set_tavily(Some("saved-key".into()));
        let out = web(&s, &json!({ "query": "loafers" })).await.unwrap();
        assert!(out.contains("https://tavily.example/loafers"), "{out}");
    }

    #[test]
    fn captions_wrap_inside_the_image_width() {
        let long = "Heavy weight trousers belonged to Captain Thomas Campbell, the elder of Skye, who wore them to every muster and kept them until the day he died in the winter of that year";
        let lines = wrap_caption(long);
        assert_eq!(lines.len(), CAPTION_MAX_LINES);
        assert!(lines.last().unwrap().ends_with('…'), "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|l| l.chars().count() <= CAPTION_LINE_CHARS),
            "{lines:?}"
        );
        let unbroken = wrap_caption(&"x".repeat(200));
        assert!(
            unbroken
                .iter()
                .all(|l| l.chars().count() <= CAPTION_LINE_CHARS),
            "{unbroken:?}"
        );
        assert_eq!(wrap_caption("Short title"), vec!["Short title"]);
        assert!(wrap_caption("   ").is_empty());
        assert_eq!(
            wrap_caption("a b c d e f g h i j k l m n o p q r s t u v w x y z").len(),
            2
        );
    }

    #[tokio::test]
    async fn a_captioned_call_redraws_the_same_images_with_the_agents_words() {
        let base = serve(routes());
        let plugin = Arc::new(LiveSearch::with(search_at(&base)));
        let ctx = PluginContext {
            session_id: "s".into(),
            platform: "desktop".into(),
            vision: true,
        };
        let plain = Arc::clone(&plugin)
            .call(
                "live_search_images",
                &json!({ "query": "gothic", "count": 2 }),
                ctx.clone(),
            )
            .await;
        let plain = plain.artifact.expect("a figure");
        assert!(
            !plain.svg.contains("<text"),
            "the source's captions are not drawn"
        );
        assert_eq!(plain.data["captioned"], json!(false));

        let captioned = Arc::clone(&plugin)
            .call(
                "live_search_images",
                &json!({ "query": "gothic", "count": 2, "captions": ["West front of the cathedral at Chartres, seen from the square", ""] }),
                ctx.clone(),
            )
            .await;
        assert!(!captioned.is_error, "{}", captioned.content);
        let artifact = captioned.artifact.expect("a figure");
        assert_eq!(
            artifact.svg.matches("<text").count(),
            2,
            "{}",
            artifact.svg.len()
        );
        assert!(artifact.svg.contains("West front of the cathedral"));
        assert_eq!(artifact.data["captioned"], json!(true));
        assert_eq!(artifact.data["search"], plain.data["search"]);
        assert_eq!(
            artifact.data["images"][0]["pageUrl"],
            plain.data["images"][0]["pageUrl"]
        );
        assert!(
            captioned.content.contains("Caption drawn under [1]"),
            "{}",
            captioned.content
        );

        let other = Arc::clone(&plugin)
            .call(
                "live_search_images",
                &json!({ "query": "gothic", "count": 2, "captions": "no" }),
                ctx,
            )
            .await;
        assert!(other.is_error, "captions must be a list");
    }

    #[tokio::test]
    async fn image_search_embeds_downloaded_images_as_a_sanitizable_figure() {
        let base = serve(routes());
        let plugin = Arc::new(LiveSearch::with(search_at(&base)));
        let ctx = PluginContext {
            session_id: "s".into(),
            platform: "desktop".into(),
            vision: true,
        };
        let out = Arc::clone(&plugin)
            .call(
                "live_search_images",
                &json!({ "query": "gothic", "count": 2 }),
                ctx.clone(),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        // Search order (Commons `index`), the broken hit skipped and named,
        // the SVG file never offered.
        let text = &out.content;
        assert!(text.starts_with("2 image(s) for \"gothic\""), "{text}");
        assert!(text.contains("[1] Chartres west front\n    source: https://commons.example/wiki/File:Chartres.jpg"), "{text}");
        assert!(text.contains("credit: A. Painter, CC BY-SA 4.0"), "{text}");
        assert!(text.contains("[2] A large rose window"), "{text}");
        assert!(text.contains("Skipped (download failed): https://commons.example/wiki/File:Broken.png (not a PNG"), "{text}");
        assert!(!text.contains("floor plan"), "{text}");

        let artifact = out.artifact.expect("a figure");
        let clean = crate::artifacts::sanitize_svg(&artifact.svg).unwrap();
        assert_eq!(
            clean.matches("href=\"data:image/").count(),
            2,
            "{}",
            &clean[..200.min(clean.len())]
        );
        assert!(!clean.contains(&base), "no network URL reaches the figure");
        assert!(artifact.svg.len() <= crate::artifacts::MAX_SVG_BYTES);
        assert_eq!(
            artifact.data["images"][1]["pageUrl"],
            json!("https://commons.example/wiki/File:Big.png")
        );

        let none = Arc::clone(&plugin)
            .call("live_search_images", &json!({ "query": "x" }), ctx.clone())
            .await;
        assert!(
            !none.is_error,
            "count defaults to 4 and takes what downloads"
        );
        let bad = plugin.call("live_search_nope", &json!({}), ctx).await;
        assert!(bad.is_error);
    }
}
