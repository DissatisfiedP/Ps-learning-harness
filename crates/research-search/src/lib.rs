//! Web and image search for the researcher agent and the `live-search`
//! plugin.
//!
//! Web chain, first non-empty result wins: Brave Search API (when
//! `BRAVE_API_KEY` is set) → Tavily (`TAVILY_API_KEY`) → Wikipedia search
//! API (keyless, ignores `recency`). Image chain: Brave image search (same
//! key) → Google Images through serper.dev (`SERPER_API_KEY`; Pinterest and
//! every other site Google indexes, `site:` operators work) → Openverse
//! (keyless; openly licensed photos from Flickr and others) → Wikimedia
//! Commons file search (keyless; captions from the file's own description).
//! [`Endpoints`] names the base URLs so tests can point at a local server.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};

const TIMEOUT: Duration = Duration::from_secs(30);
/// Wikimedia asks API clients to identify themselves.
const USER_AGENT: &str = "LearningHarness/0.1 (research-search)";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub recency: Option<Recency>,
    /// 1–20, default 10.
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recency {
    Day,
    Week,
    Month,
    Year,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub provider: &'static str,
    pub sources: Vec<SearchSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSource {
    pub title: String,
    pub url: String,
    pub snippet: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{provider}: {message}")]
    Provider {
        provider: &'static str,
        message: String,
    },
    #[error("no results ({0})")]
    Exhausted(String),
}

impl SearchRequest {
    fn limit(&self) -> usize {
        self.limit.unwrap_or(10).clamp(1, 20)
    }
}

/// Base URLs of the search APIs. `Default` is the real services.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// Brave web search (`…/res/v1/web/search`).
    pub brave_web: String,
    /// Brave image search (`…/res/v1/images/search`).
    pub brave_images: String,
    /// Tavily web search (`https://api.tavily.com/search`).
    pub tavily: String,
    /// Wikipedia's `api.php`.
    pub wikipedia: String,
    /// Wikimedia Commons' `api.php`.
    pub commons: String,
    /// serper.dev Google image search (`https://google.serper.dev/images`).
    pub serper_images: String,
    /// Openverse image search (`…/v1/images/`).
    pub openverse: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            brave_web: "https://api.search.brave.com/res/v1/web/search".into(),
            brave_images: "https://api.search.brave.com/res/v1/images/search".into(),
            tavily: "https://api.tavily.com/search".into(),
            wikipedia: "https://en.wikipedia.org/w/api.php".into(),
            commons: "https://commons.wikimedia.org/w/api.php".into(),
            serper_images: "https://google.serper.dev/images".into(),
            openverse: "https://api.openverse.org/v1/images/".into(),
        }
    }
}

impl Endpoints {
    /// Every service on one local server, for tests.
    pub fn local(base: &str) -> Self {
        Self {
            brave_web: format!("{base}/brave/web"),
            brave_images: format!("{base}/brave/images"),
            tavily: format!("{base}/tavily/search"),
            wikipedia: format!("{base}/wiki/api.php"),
            commons: format!("{base}/commons/api.php"),
            serper_images: format!("{base}/serper/images"),
            openverse: format!("{base}/openverse/images/"),
        }
    }
}

/// One image hit. `caption` comes from the source's own title or
/// description, never from looking at the pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSource {
    /// A display-sized image URL (a thumbnail where the service offers one).
    /// Commons sizes its thumbnail to the width asked for; Brave's has one
    /// fixed size.
    pub image_url: String,
    /// The full-size image, set only where the thumbnail has a fixed small
    /// size (Brave) and the service names the original. It may be any size
    /// and on any host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_url: Option<String>,
    /// The page the image comes from.
    pub page_url: String,
    pub caption: String,
    /// Licence and author line when the service reports one.
    pub credit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageResponse {
    pub provider: &'static str,
    pub images: Vec<ImageSource>,
}

fn env_key(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

/// Search keys the host holds. Clones share them, so a key saved in Settings
/// reaches every holder (the image tools, the live-search plugin and the
/// researcher) at once. A saved key wins over the environment variable of the
/// same service.
#[derive(Debug, Clone, Default)]
pub struct Keys {
    brave: Arc<RwLock<Option<String>>>,
    tavily: Arc<RwLock<Option<String>>>,
    serper: Arc<RwLock<Option<String>>>,
}

impl Keys {
    /// The key saved in Settings for Brave Search; `None` to forget it.
    pub fn set_brave(&self, key: Option<String>) {
        *self.brave.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    /// The key saved in Settings for Tavily; `None` to forget it.
    pub fn set_tavily(&self, key: Option<String>) {
        *self.tavily.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    /// The key saved in Settings for serper.dev; `None` to forget it.
    pub fn set_serper(&self, key: Option<String>) {
        *self.serper.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    fn brave(&self) -> Option<String> {
        let saved = self.brave.read().unwrap_or_else(|e| e.into_inner()).clone();
        saved.or_else(|| env_key("BRAVE_API_KEY"))
    }

    fn tavily(&self) -> Option<String> {
        let saved = self
            .tavily
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        saved.or_else(|| env_key("TAVILY_API_KEY"))
    }

    fn serper(&self) -> Option<String> {
        let saved = self
            .serper
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        saved.or_else(|| env_key("SERPER_API_KEY"))
    }
}

pub async fn search(
    client: &Client,
    req: &SearchRequest,
    keys: &Keys,
) -> Result<SearchResponse, SearchError> {
    search_at(client, req, &Endpoints::default(), keys).await
}

/// [`search`] against explicit endpoints.
pub async fn search_at(
    client: &Client,
    req: &SearchRequest,
    at: &Endpoints,
    keys: &Keys,
) -> Result<SearchResponse, SearchError> {
    let mut failures = Vec::new();
    if let Some(key) = keys.brave() {
        match brave(client, req, &key, &at.brave_web).await {
            Ok(r) if !r.sources.is_empty() => return Ok(r),
            Ok(_) => failures.push("brave: no results".to_owned()),
            Err(e) => failures.push(e.to_string()),
        }
    }
    if let Some(key) = keys.tavily() {
        match tavily(client, req, &key, &at.tavily).await {
            Ok(r) if !r.sources.is_empty() => return Ok(r),
            Ok(_) => failures.push("tavily: no results".to_owned()),
            Err(e) => failures.push(e.to_string()),
        }
    }
    match wikipedia(client, req, &at.wikipedia).await {
        Ok(r) if !r.sources.is_empty() => return Ok(r),
        Ok(_) => failures.push("wikipedia: no results".to_owned()),
        Err(e) => failures.push(e.to_string()),
    }
    Err(SearchError::Exhausted(failures.join("; ")))
}

/// Image search: Brave images and Google images through serper.dev (each
/// with the key saved in Settings, else its environment variable), then
/// Openverse, then Wikimedia Commons. The first non-empty answer wins; a
/// service that fails or finds nothing is named in the error when none
/// does. `limit` is clamped to 1–20. `width` is the thumbnail width asked of
/// Commons, in pixels (a file narrower than that comes at its own width).
pub async fn search_images(
    client: &Client,
    query: &str,
    limit: usize,
    width: u32,
    at: &Endpoints,
    keys: &Keys,
) -> Result<ImageResponse, SearchError> {
    let limit = limit.clamp(1, 20);
    let mut failures = Vec::new();
    let mut note = |name: &str, r: Result<ImageResponse, SearchError>| match r {
        Ok(r) if !r.images.is_empty() => Some(r),
        Ok(_) => {
            failures.push(format!("{name}: no results"));
            None
        }
        Err(e) => {
            failures.push(e.to_string());
            None
        }
    };
    if let Some(key) = keys.brave() {
        if let Some(r) = note(
            "brave images",
            brave_images(client, query, limit, &key, &at.brave_images).await,
        ) {
            return Ok(r);
        }
    }
    if let Some(key) = keys.serper() {
        if let Some(r) = note(
            "google images",
            serper_images(client, query, limit, &key, &at.serper_images).await,
        ) {
            return Ok(r);
        }
    }
    if let Some(r) = note(
        "openverse",
        openverse(client, query, limit, &at.openverse).await,
    ) {
        return Ok(r);
    }
    if let Some(r) = note(
        "commons",
        commons(client, query, limit, width, &at.commons).await,
    ) {
        return Ok(r);
    }
    Err(SearchError::Exhausted(failures.join("; ")))
}

/// Numbered source list for a model's context.
pub fn format_for_llm(resp: &SearchResponse) -> String {
    let mut out = String::new();
    for (i, s) in resp.sources.iter().enumerate() {
        let title = if s.title.trim().is_empty() {
            &s.url
        } else {
            s.title.trim()
        };
        out.push_str(&format!("[{}] {title}\n    {}\n", i + 1, s.url));
        if let Some(snippet) = s
            .snippet
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push_str(&format!("    {}\n", truncate(snippet, 240)));
        }
    }
    out.truncate(out.trim_end().len());
    out
}

async fn brave(
    client: &Client,
    req: &SearchRequest,
    key: &str,
    endpoint: &str,
) -> Result<SearchResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "brave",
        message,
    };
    let mut query: Vec<(&str, String)> =
        vec![("q", req.query.clone()), ("count", req.limit().to_string())];
    if let Some(r) = req.recency {
        let f = match r {
            Recency::Day => "pd",
            Recency::Week => "pw",
            Recency::Month => "pm",
            Recency::Year => "py",
        };
        query.push(("freshness", f.to_owned()));
    }
    let resp = client
        .get(endpoint)
        .query(&query)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", key)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| fail(e.without_url().to_string()))?;
    if !resp.status().is_success() {
        return Err(fail(format!("HTTP {}", resp.status())));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| fail(e.to_string()))?;
    let sources = v
        .pointer("/web/results")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let url = r.get("url")?.as_str()?;
            Some(SearchSource {
                title: decode_entities(&strip_tags(
                    r.get("title").and_then(|t| t.as_str()).unwrap_or_default(),
                )),
                url: url.to_owned(),
                snippet: r
                    .get("description")
                    .and_then(|t| t.as_str())
                    .map(|s| decode_entities(&strip_tags(s))),
            })
        })
        .take(req.limit())
        .collect();
    Ok(SearchResponse {
        provider: "brave",
        sources,
    })
}

async fn tavily(
    client: &Client,
    req: &SearchRequest,
    key: &str,
    endpoint: &str,
) -> Result<SearchResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "tavily",
        message,
    };
    let mut body = serde_json::json!({ "query": req.query, "max_results": req.limit() });
    if let Some(r) = req.recency {
        body["time_range"] = match r {
            Recency::Day => "day",
            Recency::Week => "week",
            Recency::Month => "month",
            Recency::Year => "year",
        }
        .into();
    }
    let resp = client
        .post(endpoint)
        .bearer_auth(key)
        .json(&body)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| fail(e.without_url().to_string()))?;
    if !resp.status().is_success() {
        return Err(fail(format!("HTTP {}", resp.status())));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| fail(e.to_string()))?;
    Ok(SearchResponse {
        provider: "tavily",
        sources: parse_tavily(&v).into_iter().take(req.limit()).collect(),
    })
}

/// Tavily `results[]`: `title`, `url`, `content` (the relevant extract).
pub fn parse_tavily(v: &serde_json::Value) -> Vec<SearchSource> {
    v.pointer("/results")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let url = r.get("url")?.as_str()?;
            Some(SearchSource {
                title: r
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                url: url.to_owned(),
                snippet: r
                    .get("content")
                    .and_then(|t| t.as_str())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            })
        })
        .collect()
}

async fn wikipedia(
    client: &Client,
    req: &SearchRequest,
    endpoint: &str,
) -> Result<SearchResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "wikipedia",
        message,
    };
    let limit = req.limit().to_string();
    let v: serde_json::Value = client
        .get(endpoint)
        .query(&[
            ("action", "query"),
            ("list", "search"),
            ("format", "json"),
            ("utf8", "1"),
            ("srsearch", req.query.as_str()),
            ("srlimit", limit.as_str()),
        ])
        .header("User-Agent", USER_AGENT)
        .timeout(TIMEOUT)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| fail(e.without_url().to_string()))?
        .json()
        .await
        .map_err(|e| fail(e.to_string()))?;
    Ok(SearchResponse {
        provider: "wikipedia",
        sources: parse_wikipedia(&v),
    })
}

/// `query.search[]` entries: `title` plus an HTML `snippet` with match spans.
pub fn parse_wikipedia(v: &serde_json::Value) -> Vec<SearchSource> {
    v.pointer("/query/search")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .filter_map(|hit| {
            let title = hit.get("title")?.as_str()?;
            let mut url = Url::parse("https://en.wikipedia.org/wiki/").ok()?;
            url.path_segments_mut()
                .ok()?
                .pop_if_empty()
                .push(&title.replace(' ', "_"));
            Some(SearchSource {
                title: title.to_owned(),
                url: url.into(),
                snippet: hit
                    .get("snippet")
                    .and_then(|s| s.as_str())
                    .map(|s| decode_entities(&strip_tags(s)))
                    .filter(|s| !s.is_empty()),
            })
        })
        .collect()
}

async fn brave_images(
    client: &Client,
    query: &str,
    limit: usize,
    key: &str,
    endpoint: &str,
) -> Result<ImageResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "brave images",
        message,
    };
    let resp = client
        .get(endpoint)
        .query(&[("q", query), ("count", &limit.to_string())])
        .header("Accept", "application/json")
        .header("X-Subscription-Token", key)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| fail(e.without_url().to_string()))?;
    if !resp.status().is_success() {
        return Err(fail(format!("HTTP {}", resp.status())));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| fail(e.to_string()))?;
    Ok(ImageResponse {
        provider: "brave",
        images: parse_brave_images(&v).into_iter().take(limit).collect(),
    })
}

/// Brave `results[]`: `title`, `url` (the page), `thumbnail.src`, `source`,
/// `properties.url` (the original).
pub fn parse_brave_images(v: &serde_json::Value) -> Vec<ImageSource> {
    v.pointer("/results")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let original = r.pointer("/properties/url").and_then(|u| u.as_str());
            let thumbnail = r.pointer("/thumbnail/src").and_then(|u| u.as_str());
            let image_url = thumbnail.or(original)?;
            let page_url = r.get("url")?.as_str()?;
            Some(ImageSource {
                image_url: image_url.to_owned(),
                full_url: original.filter(|o| *o != image_url).map(str::to_owned),
                page_url: page_url.to_owned(),
                caption: decode_entities(&strip_tags(
                    r.get("title").and_then(|t| t.as_str()).unwrap_or_default(),
                )),
                credit: r
                    .get("source")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

async fn commons(
    client: &Client,
    query: &str,
    limit: usize,
    width: u32,
    endpoint: &str,
) -> Result<ImageResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "commons",
        message,
    };
    let limit = limit.to_string();
    let width = width.to_string();
    let v: serde_json::Value = client
        .get(endpoint)
        .query(&[
            ("action", "query"),
            ("format", "json"),
            ("formatversion", "2"),
            ("generator", "search"),
            ("gsrnamespace", "6"),
            ("gsrsearch", query),
            ("gsrlimit", limit.as_str()),
            ("prop", "imageinfo"),
            ("iiprop", "url|mime|extmetadata"),
            ("iiurlwidth", width.as_str()),
        ])
        .header("User-Agent", USER_AGENT)
        .timeout(TIMEOUT)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| fail(e.without_url().to_string()))?
        .json()
        .await
        .map_err(|e| fail(e.to_string()))?;
    Ok(ImageResponse {
        provider: "commons",
        images: parse_commons(&v),
    })
}

/// Commons `query.pages[]` (formatversion 2), in search order (`index`).
/// Raster files only; the caption is the file's description, else its name.
pub fn parse_commons(v: &serde_json::Value) -> Vec<ImageSource> {
    let mut pages: Vec<&serde_json::Value> = v
        .pointer("/query/pages")
        .and_then(|p| p.as_array())
        .into_iter()
        .flatten()
        .collect();
    pages.sort_by_key(|p| p.get("index").and_then(|i| i.as_i64()).unwrap_or(i64::MAX));
    pages
        .into_iter()
        .filter_map(|p| {
            let info = p.pointer("/imageinfo/0")?;
            let mime = info.get("mime").and_then(|m| m.as_str()).unwrap_or("");
            if !matches!(
                mime,
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ) {
                return None;
            }
            let image_url = info.get("thumburl").or_else(|| info.get("url"))?.as_str()?;
            let page_url = info.get("descriptionurl")?.as_str()?;
            let meta = |k: &str| {
                info.pointer(&format!("/extmetadata/{k}/value"))
                    .and_then(|v| v.as_str())
                    .map(|s| decode_entities(&strip_tags(s)))
                    .filter(|s| !s.is_empty())
            };
            let title = p.get("title").and_then(|t| t.as_str()).unwrap_or_default();
            let name = title.strip_prefix("File:").unwrap_or(title);
            let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
            let caption = meta("ImageDescription").unwrap_or_else(|| name.to_owned());
            let credit = match (meta("Artist"), meta("LicenseShortName")) {
                (Some(a), Some(l)) => Some(format!("{a}, {l}")),
                (a, l) => a.or(l),
            };
            Some(ImageSource {
                image_url: image_url.to_owned(),
                full_url: None,
                page_url: page_url.to_owned(),
                caption: truncate(&caption, 300),
                credit,
            })
        })
        .collect()
}

async fn serper_images(
    client: &Client,
    query: &str,
    limit: usize,
    key: &str,
    endpoint: &str,
) -> Result<ImageResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "google images",
        message,
    };
    let resp = client
        .post(endpoint)
        .header("X-API-KEY", key)
        .json(&serde_json::json!({ "q": query, "num": limit }))
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| fail(e.without_url().to_string()))?;
    if !resp.status().is_success() {
        return Err(fail(format!("HTTP {}", resp.status())));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| fail(e.to_string()))?;
    Ok(ImageResponse {
        provider: "google",
        images: parse_serper_images(&v).into_iter().take(limit).collect(),
    })
}

/// serper.dev `images[]`: `title`, `imageUrl` (the original), `thumbnailUrl`
/// (Google's small copy, always fetchable), `link` (the page), `source` (the
/// site's name, Pinterest, Vogue, …).
pub fn parse_serper_images(v: &serde_json::Value) -> Vec<ImageSource> {
    v.pointer("/images")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let text = |k: &str| r.get(k).and_then(|u| u.as_str()).filter(|s| !s.is_empty());
            let original = text("imageUrl");
            let thumbnail = text("thumbnailUrl");
            let image_url = thumbnail.or(original)?;
            Some(ImageSource {
                image_url: image_url.to_owned(),
                full_url: original.filter(|o| *o != image_url).map(str::to_owned),
                page_url: text("link")?.to_owned(),
                caption: truncate(
                    &decode_entities(&strip_tags(text("title").unwrap_or_default())),
                    300,
                ),
                credit: text("source").map(str::to_owned),
            })
        })
        .collect()
}

async fn openverse(
    client: &Client,
    query: &str,
    limit: usize,
    endpoint: &str,
) -> Result<ImageResponse, SearchError> {
    let fail = |message: String| SearchError::Provider {
        provider: "openverse",
        message,
    };
    let v: serde_json::Value = client
        .get(endpoint)
        .query(&[
            ("q", query),
            ("page_size", limit.to_string().as_str()),
            ("mature", "false"),
        ])
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .timeout(TIMEOUT)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| fail(e.without_url().to_string()))?
        .json()
        .await
        .map_err(|e| fail(e.to_string()))?;
    Ok(ImageResponse {
        provider: "openverse",
        images: parse_openverse(&v).into_iter().take(limit).collect(),
    })
}

/// Openverse `results[]`: `title`, `thumbnail` (resized by Openverse),
/// `url` (the original), `foreign_landing_url` (the page), `creator`,
/// `license` and `license_version`.
pub fn parse_openverse(v: &serde_json::Value) -> Vec<ImageSource> {
    v.pointer("/results")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let text = |k: &str| r.get(k).and_then(|u| u.as_str()).filter(|s| !s.is_empty());
            let original = text("url");
            let thumbnail = text("thumbnail");
            let image_url = thumbnail.or(original)?;
            let licence = text("license").map(|l| {
                let name = match l {
                    "cc0" => "CC0".to_owned(),
                    "pdm" => "Public domain".to_owned(),
                    other => format!("CC {}", other.to_uppercase()),
                };
                match text("license_version") {
                    Some(ver) if l != "cc0" && l != "pdm" => format!("{name} {ver}"),
                    _ => name,
                }
            });
            let credit = match (text("creator"), licence) {
                (Some(a), Some(l)) => Some(format!("{a}, {l}")),
                (a, l) => a.map(str::to_owned).or(l),
            };
            Some(ImageSource {
                image_url: image_url.to_owned(),
                full_url: original.filter(|o| *o != image_url).map(str::to_owned),
                page_url: text("foreign_landing_url").or(original)?.to_owned(),
                caption: truncate(
                    &decode_entities(&strip_tags(text("title").unwrap_or_default())),
                    300,
                ),
                credit,
            })
        })
        .collect()
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                e => e
                    .strip_prefix("#x")
                    .or_else(|| e.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| e.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            }?;
            Some((c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wikipedia_hits_become_encoded_urls_with_plain_snippets() {
        let v = serde_json::json!({ "query": { "search": [
            { "title": "Ownership (Rust)", "snippet": "the <span class=\"searchmatch\">borrow</span> checker &amp; lifetimes" },
            { "title": "Bayes' theorem", "snippet": "" },
        ]}});
        let r = parse_wikipedia(&v);
        assert_eq!(r[0].url, "https://en.wikipedia.org/wiki/Ownership_(Rust)");
        assert_eq!(
            r[0].snippet.as_deref(),
            Some("the borrow checker & lifetimes")
        );
        assert_eq!(r[1].url, "https://en.wikipedia.org/wiki/Bayes'_theorem");
        assert_eq!(r[1].snippet, None);
        assert!(parse_wikipedia(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn entity_decoding_handles_numeric_and_leaves_stray_ampersands() {
        assert_eq!(
            decode_entities("a &#39;b&#x27; &lt;c&gt; & d &bogus;"),
            "a 'b' <c> & d &bogus;"
        );
    }

    #[test]
    fn llm_format_numbers_sources_and_truncates_snippets() {
        let resp = SearchResponse {
            provider: "wikipedia",
            sources: vec![
                SearchSource {
                    title: " ".into(),
                    url: "https://a.example".into(),
                    snippet: Some("x".repeat(300)),
                },
                SearchSource {
                    title: "B".into(),
                    url: "https://b.example".into(),
                    snippet: None,
                },
            ],
        };
        let text = format_for_llm(&resp);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "[1] https://a.example");
        assert_eq!(lines[2].trim().chars().count(), 241);
        assert_eq!(lines[3], "[2] B");
        assert!(!text.ends_with('\n'));
    }

    #[test]
    fn commons_hits_keep_search_order_rasters_and_source_captions() {
        let page = |index: i64, title: &str, mime: &str, desc: Option<&str>| {
            let mut meta = serde_json::json!({ "Artist": { "value": "<a href=\"u\">Jo</a>" } });
            if let Some(d) = desc {
                meta["ImageDescription"] = serde_json::json!({ "value": d });
            }
            serde_json::json!({ "index": index, "title": title, "imageinfo": [{
                "mime": mime, "url": "https://up/orig", "thumburl": format!("https://up/{index}"),
                "descriptionurl": format!("https://commons/{index}"), "extmetadata": meta,
            }]})
        };
        let v = serde_json::json!({ "query": { "pages": [
            page(2, "File:Rook in snow.jpg", "image/jpeg", None),
            page(3, "File:Diagram.svg", "image/svg+xml", Some("a diagram")),
            page(1, "File:Crow.png", "image/png", Some("<i>Corvus</i> &amp; friends")),
        ]}});
        let r = parse_commons(&v);
        assert_eq!(r.len(), 2, "the SVG is dropped");
        assert_eq!(r[0].caption, "Corvus & friends");
        assert_eq!(r[0].image_url, "https://up/1");
        assert_eq!(r[0].page_url, "https://commons/1");
        assert_eq!(r[0].credit.as_deref(), Some("Jo"));
        assert_eq!(
            r[1].caption, "Rook in snow",
            "the file name stands in for a missing description"
        );
        assert!(parse_commons(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn brave_image_hits_need_a_page_and_an_image_url() {
        let v = serde_json::json!({ "results": [
            { "title": "Gothic &amp; <b>nave</b>", "url": "https://p/1", "thumbnail": { "src": "https://t/1" }, "properties": { "url": "https://o/1" }, "source": "p.example" },
            { "title": "no page", "thumbnail": { "src": "https://t/2" } },
            { "title": "original only", "url": "https://p/3", "properties": { "url": "https://o/3" }, "source": "" },
        ]});
        let r = parse_brave_images(&v);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].caption, "Gothic & nave");
        assert_eq!(r[0].credit.as_deref(), Some("p.example"));
        // The thumbnail is what is shown small; the original is kept beside it.
        assert_eq!(r[0].image_url, "https://t/1");
        assert_eq!(r[0].full_url.as_deref(), Some("https://o/1"));
        assert_eq!(r[1].image_url, "https://o/3");
        assert_eq!(r[1].full_url, None);
        assert_eq!(r[1].credit, None);
    }

    #[test]
    fn google_image_hits_keep_the_page_the_thumbnail_and_the_original() {
        let v = serde_json::json!({ "images": [
            { "title": "Linen suit &amp; loafers", "imageUrl": "https://i.pinimg.com/o/1.jpg", "thumbnailUrl": "https://gstatic/t1", "link": "https://www.pinterest.com/pin/1/", "source": "Pinterest" },
            { "title": "no page", "imageUrl": "https://o/2.jpg", "thumbnailUrl": "https://gstatic/t2" },
            { "title": "original only", "imageUrl": "https://o/3.jpg", "link": "https://p/3", "source": "" },
        ]});
        let r = parse_serper_images(&v);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].caption, "Linen suit & loafers");
        assert_eq!(r[0].credit.as_deref(), Some("Pinterest"));
        assert_eq!(r[0].image_url, "https://gstatic/t1");
        assert_eq!(
            r[0].full_url.as_deref(),
            Some("https://i.pinimg.com/o/1.jpg")
        );
        assert_eq!(r[1].image_url, "https://o/3.jpg");
        assert_eq!(r[1].credit, None);
    }

    #[test]
    fn openverse_hits_carry_creator_and_licence() {
        let v = serde_json::json!({ "results": [
            { "title": "Street style", "url": "https://o/1.jpg", "thumbnail": "https://api/t/1", "foreign_landing_url": "https://flickr/1", "creator": "A. Photographer", "license": "by-sa", "license_version": "2.0" },
            { "title": "Public", "url": "https://o/2.jpg", "foreign_landing_url": "https://flickr/2", "license": "cc0", "license_version": "1.0" },
            { "title": "no page or image" },
        ]});
        let r = parse_openverse(&v);
        assert_eq!(r.len(), 2);
        assert_eq!(
            r[0].credit.as_deref(),
            Some("A. Photographer, CC BY-SA 2.0")
        );
        assert_eq!(r[0].image_url, "https://api/t/1");
        assert_eq!(r[0].full_url.as_deref(), Some("https://o/1.jpg"));
        assert_eq!(r[1].credit.as_deref(), Some("CC0"));
    }
}

#[cfg(test)]
mod tavily_tests {
    use super::*;

    #[test]
    fn tavily_hits_need_a_url_and_drop_empty_extracts() {
        let v = serde_json::json!({ "results": [
            { "title": " How to wear loafers ", "url": "https://a.example/1", "content": " Wear them bare-ankled. ", "score": 0.7 },
            { "title": "no url", "content": "x" },
            { "title": "", "url": "https://a.example/3", "content": "" },
        ]});
        let r = parse_tavily(&v);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].title, "How to wear loafers");
        assert_eq!(r[0].snippet.as_deref(), Some("Wear them bare-ankled."));
        assert_eq!(r[1].snippet, None);
        assert!(parse_tavily(&serde_json::json!({})).is_empty());
    }
}
