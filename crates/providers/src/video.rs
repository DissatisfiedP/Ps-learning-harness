//! Video understanding (docs/video.md): a model that watches a video and
//! answers a question about it, picture and sound together. One service,
//! TwelveLabs, through its documented API (v1.3, read 2026-12-06):
//!
//! 1. [`upload`]: `POST /assets`, the file as one multipart request (their
//!    limit for that is [`MAX_UPLOAD_BYTES`]), then `GET /assets/{id}` until
//!    the asset is `ready`.
//! 2. [`analyze`]: `POST /analyze/tasks` with the asset and a prompt, then
//!    `GET /analyze/tasks/{id}` until the task is `ready`. The asynchronous
//!    route is used for every video: it takes two hours where the
//!    synchronous one takes one, and no request stays open while the model
//!    works.
//!
//! An asset stays in the account that uploaded it, so a second question
//! about the same video is step 2 alone ([`asset`] says whether it is still
//! there). Nothing here downloads a video or decides whether one may be
//! sent: the caller does both.

use std::path::Path;
use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::multipart::{Form, Part};
use reqwest::{Body, Client, RequestBuilder};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::{error_from_body, Credential, ProviderError, ProviderId};

/// The largest file one upload request may carry.
pub const MAX_UPLOAD_BYTES: u64 = 200 * 1024 * 1024;
/// The longest video an analysis takes.
pub const MAX_SECONDS: u64 = 2 * 3600;
/// The model asked. Named in what the caller reports, so an answer says
/// who gave it.
pub const MODEL: &str = "pegasus1.6";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// 200 MB over a slow uplink.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(45 * 60);
/// TwelveLabs: "typically within a few seconds to a few minutes".
const READY_WAIT: Duration = Duration::from_secs(20 * 60);
const ANSWER_WAIT: Duration = Duration::from_secs(40 * 60);

/// The service, addressed and authorized.
#[derive(Debug, Clone)]
pub struct VideoEndpoint {
    pub base: String,
    pub headers: HeaderMap,
    /// How long to wait between two looks at an upload or an analysis that
    /// is not finished.
    pub poll: Duration,
}

impl ProviderId {
    /// This provider watches videos.
    pub fn watches_video(self) -> bool {
        self == ProviderId::Twelvelabs
    }

    /// Where and how to send a video.
    pub fn video_endpoint(
        self,
        credential: &Credential,
        base_url: Option<&str>,
    ) -> Result<VideoEndpoint, ProviderError> {
        if !self.watches_video() {
            return Err(ProviderError::Config(format!(
                "{} doesn't watch videos",
                self.spec().name
            )));
        }
        Ok(VideoEndpoint {
            base: self.base_url(base_url),
            headers: self.auth_headers(credential)?,
            poll: Duration::from_secs(3),
        })
    }
}

/// An uploaded video that is ready to be asked about.
#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub id: String,
    /// Its length as the service measured it.
    pub seconds: Option<f64>,
}

/// What the model answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    /// The answer stops at the service's length limit, not at its end.
    pub cut: bool,
}

async fn send(request: RequestBuilder, at: &VideoEndpoint) -> Result<Value, ProviderError> {
    let response = request
        .headers(at.headers.clone())
        .send()
        .await
        .map_err(ProviderError::transport)?;
    let status = response.status();
    let body = response.text().await.map_err(ProviderError::transport)?;
    if !status.is_success() {
        return Err(error_from_body(status.as_u16(), &body));
    }
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&body).map_err(|_| {
        ProviderError::Protocol("TwelveLabs answered with something else than JSON".into())
    })
}

/// Why an upload or a task failed: its `error`, a string or an object with
/// a `message`.
fn reason(v: &Value, what: &str) -> String {
    let error = v.get("error");
    error
        .and_then(Value::as_str)
        .or_else(|| error?.get("message")?.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{what} failed and TwelveLabs gave no reason"))
}

/// Ask about `path` until its `status` is final. `ready` is the answer;
/// `failed` and `canceled` are errors.
async fn settle(
    client: &Client,
    at: &VideoEndpoint,
    path: &str,
    what: &str,
    limit: Duration,
) -> Result<Value, ProviderError> {
    let deadline = Instant::now() + limit;
    loop {
        let url = format!("{}/{path}", at.base);
        let v = send(client.get(url).timeout(REQUEST_TIMEOUT), at).await?;
        match v.get("status").and_then(Value::as_str) {
            Some("ready") => return Ok(v),
            Some("failed" | "canceled") => return Err(ProviderError::Video(reason(&v, what))),
            Some(_) => {}
            None => {
                return Err(ProviderError::Protocol(format!(
                    "TwelveLabs gave no status for {what}"
                )))
            }
        }
        if Instant::now() >= deadline {
            return Err(ProviderError::Video(format!(
                "{what} was not finished after {} minutes",
                limit.as_secs() / 60
            )));
        }
        tokio::time::sleep(at.poll).await;
    }
}

fn ready_asset(v: &Value) -> Result<Asset, ProviderError> {
    let id = v.get("_id").and_then(Value::as_str);
    Ok(Asset {
        id: id
            .ok_or_else(|| ProviderError::Protocol("TwelveLabs named no asset".into()))?
            .to_owned(),
        seconds: v.get("duration").and_then(Value::as_f64),
    })
}

/// Upload `file` and wait until it can be asked about. `mime` is the file's
/// type (`video/mp4`); `filename` is the name the account will show.
pub async fn upload(
    client: &Client,
    at: &VideoEndpoint,
    file: &Path,
    filename: &str,
    mime: &str,
) -> Result<Asset, ProviderError> {
    let unreadable =
        |e: std::io::Error| ProviderError::Video(format!("the video file can't be read ({e})"));
    let handle = tokio::fs::File::open(file).await.map_err(unreadable)?;
    let bytes = handle.metadata().await.map_err(unreadable)?.len();
    if bytes > MAX_UPLOAD_BYTES {
        return Err(ProviderError::Video(format!(
            "the video is {} MB; TwelveLabs takes at most {} MB in one upload",
            bytes / (1024 * 1024),
            MAX_UPLOAD_BYTES / (1024 * 1024)
        )));
    }
    let part = Part::stream_with_length(Body::from(handle), bytes)
        .file_name(filename.to_owned())
        .mime_str(mime)
        .map_err(|e| ProviderError::Config(format!("`{mime}` is not a media type ({e})")))?;
    // The playlist and the thumbnail are for playing the asset back, which
    // nothing here does.
    let form = Form::new()
        .text("method", "direct")
        .text("enable_hls", "false")
        .text("enable_thumbnail", "false")
        .part("file", part);
    let url = format!("{}/assets", at.base);
    let created = send(client.post(url).multipart(form).timeout(UPLOAD_TIMEOUT), at).await?;
    let id = ready_asset(&created)?.id;
    let v = settle(
        client,
        at,
        &format!("assets/{id}"),
        "the upload",
        READY_WAIT,
    )
    .await?;
    ready_asset(&v)
}

/// An asset uploaded earlier, once it is ready; `None` when the account no
/// longer has it or it could not be processed.
pub async fn asset(
    client: &Client,
    at: &VideoEndpoint,
    id: &str,
) -> Result<Option<Asset>, ProviderError> {
    match settle(
        client,
        at,
        &format!("assets/{id}"),
        "the upload",
        READY_WAIT,
    )
    .await
    {
        Ok(v) => ready_asset(&v).map(Some),
        Err(ProviderError::Api { status: 404, .. } | ProviderError::Video(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Delete an asset from the account.
pub async fn delete(client: &Client, at: &VideoEndpoint, id: &str) -> Result<(), ProviderError> {
    let url = format!("{}/assets/{id}", at.base);
    send(client.delete(url).timeout(REQUEST_TIMEOUT), at)
        .await
        .map(|_| ())
}

/// Have the model watch the asset and answer `prompt`, over the whole video
/// or from `start` to `end` (seconds; either may be left open).
pub async fn analyze(
    client: &Client,
    at: &VideoEndpoint,
    asset_id: &str,
    prompt: &str,
    start: Option<f64>,
    end: Option<f64>,
) -> Result<Answer, ProviderError> {
    let mut request = json!({
        "model_name": MODEL,
        "video": { "type": "asset_id", "asset_id": asset_id },
        "prompt": prompt,
    });
    for (key, value) in [("start_time", start), ("end_time", end)] {
        if let Some(seconds) = value {
            request[key] = json!(seconds);
        }
    }
    let url = format!("{}/analyze/tasks", at.base);
    let created = send(client.post(url).json(&request).timeout(REQUEST_TIMEOUT), at).await?;
    let task = created
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ProviderError::Protocol("TwelveLabs named no analysis task".into()))?;
    let path = format!("analyze/tasks/{task}");
    let v = settle(client, at, &path, "the analysis", ANSWER_WAIT).await?;
    let text = v
        .pointer("/result/data")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| ProviderError::Video("TwelveLabs finished without an answer".into()))?;
    Ok(Answer {
        text: text.to_owned(),
        cut: v.pointer("/result/finish_reason").and_then(Value::as_str) == Some("length"),
    })
}
