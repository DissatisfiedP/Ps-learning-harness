//! Video understanding against a local server that plays TwelveLabs' part:
//! an upload that becomes ready, an analysis task that finishes, and the
//! ways each can fail.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use providers::video::{analyze, asset, upload, Answer, VideoEndpoint};
use providers::{Client, Credential, ProviderError, ProviderId};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One request the server got.
struct Seen {
    /// `POST /assets`.
    route: String,
    /// The header lines, lowercased.
    head: String,
    body: Vec<u8>,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

type Script = Vec<(&'static str, Vec<(u16, Value)>)>;
/// The answers a route still has to give.
type Answers = Mutex<VecDeque<(u16, Value)>>;

/// Serve `script`: per route (`GET /assets/a1`), the answers to give in
/// order, the last one repeated. Any other route is a 404.
async fn service(script: Script) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let script: Vec<(&str, Answers)> = script
        .into_iter()
        .map(|(route, answers)| (route, Mutex::new(answers.into())))
        .collect();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut request = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            let head_end = loop {
                if let Some(i) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break request.len(),
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            };
            let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0);
            while request.len() < head_end + length {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let first = String::from_utf8_lossy(&request[..head_end]);
            let mut words = first.split_whitespace();
            let route = format!(
                "{} {}",
                words.next().unwrap_or_default(),
                words.next().unwrap_or_default()
            );
            let (status, body) = script
                .iter()
                .find(|(r, _)| *r == route)
                .map(|(_, answers)| {
                    let mut answers = answers.lock().unwrap();
                    if answers.len() > 1 {
                        answers.pop_front().unwrap()
                    } else {
                        answers.front().cloned().unwrap()
                    }
                })
                .unwrap_or((
                    404,
                    json!({ "code": "not_found", "message": "no such thing" }),
                ));
            log.lock().unwrap().push(Seen {
                route,
                head,
                body: request[head_end..].to_vec(),
            });
            let body = body.to_string();
            let answer = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (base, seen)
}

fn endpoint(base: &str) -> VideoEndpoint {
    let key = Credential::ApiKey {
        key: "tl-key".into(),
    };
    let mut at = ProviderId::Twelvelabs
        .video_endpoint(&key, Some(base))
        .unwrap();
    at.poll = Duration::from_millis(5);
    at
}

/// A small file standing in for a video.
fn video_file(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("lh-video-{name}-{}.mp4", std::process::id()));
    std::fs::write(&path, b"\0\0\0\x18ftypmp42 not really a video").unwrap();
    path
}

#[tokio::test]
async fn a_video_is_uploaded_once_ready_and_then_asked_about() {
    let (base, seen) = service(vec![
        (
            "POST /assets",
            vec![(201, json!({ "_id": "a1", "status": "processing" }))],
        ),
        (
            "GET /assets/a1",
            vec![
                (200, json!({ "_id": "a1", "status": "processing" })),
                (
                    200,
                    json!({ "_id": "a1", "status": "ready", "duration": 165.2, "size": 4847086 }),
                ),
            ],
        ),
        (
            "POST /analyze/tasks",
            vec![(202, json!({ "task_id": "t1", "status": "queued" }))],
        ),
        (
            "GET /analyze/tasks/t1",
            vec![
                (200, json!({ "task_id": "t1", "status": "queued" })),
                (200, json!({ "task_id": "t1", "status": "processing" })),
                (
                    200,
                    json!({ "task_id": "t1", "status": "ready", "result": {
                    "generation_id": "g", "data": " At 0:42 the probe touches the output pin. \n",
                    "finish_reason": "length", "usage": { "output_tokens": 12 } } }),
                ),
            ],
        ),
    ])
    .await;
    let at = endpoint(&base);
    let client = Client::new();
    let file = video_file("ok");

    let uploaded = upload(&client, &at, &file, "B_V9fF7tqn0.mp4", "video/mp4")
        .await
        .unwrap();
    assert_eq!(uploaded.id, "a1");
    assert_eq!(uploaded.seconds, Some(165.2));
    let answer = analyze(
        &client,
        &at,
        "a1",
        "Where does the probe go?",
        Some(30.0),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        answer,
        Answer {
            text: "At 0:42 the probe touches the output pin.".into(),
            cut: true,
        }
    );
    std::fs::remove_file(&file).unwrap();

    let seen = seen.lock().unwrap();
    let routes: Vec<&str> = seen.iter().map(|s| s.route.as_str()).collect();
    assert_eq!(
        routes,
        [
            "POST /assets",
            "GET /assets/a1",
            "GET /assets/a1",
            "POST /analyze/tasks",
            "GET /analyze/tasks/t1",
            "GET /analyze/tasks/t1",
            "GET /analyze/tasks/t1",
        ]
    );
    // Every request carries the key the way TwelveLabs takes it.
    assert!(seen.iter().all(|s| s.head.contains("x-api-key: tl-key")));
    // The upload is one multipart form: the file itself, sent as a local
    // file, without the playback extras.
    let form = seen[0].text();
    assert!(
        seen[0].head.contains("multipart/form-data"),
        "{}",
        seen[0].head
    );
    for part in [
        "name=\"method\"\r\n\r\ndirect",
        "name=\"enable_hls\"\r\n\r\nfalse",
        "name=\"enable_thumbnail\"\r\n\r\nfalse",
        "name=\"file\"; filename=\"B_V9fF7tqn0.mp4\"",
        "ftypmp42 not really a video",
    ] {
        assert!(form.contains(part), "the form lacks {part}: {form}");
    }
    // The question names the asset, the model and the part to watch; an
    // end that was not given is not sent.
    let asked = seen[3].json();
    assert_eq!(
        asked,
        json!({
            "model_name": "pegasus1.6",
            "video": { "type": "asset_id", "asset_id": "a1" },
            "prompt": "Where does the probe go?",
            "start_time": 30.0,
        })
    );
}

#[tokio::test]
async fn failures_say_why() {
    let (base, _) = service(vec![
        (
            "POST /assets",
            vec![(201, json!({ "_id": "bad", "status": "processing" }))],
        ),
        (
            "GET /assets/bad",
            vec![(
                200,
                json!({ "_id": "bad", "status": "failed",
                "error": { "message": "The resolution is below 360x360." } }),
            )],
        ),
        (
            "GET /assets/kept",
            vec![(
                200,
                json!({ "_id": "kept", "status": "ready", "duration": 61.0 }),
            )],
        ),
        (
            "POST /analyze/tasks",
            vec![(202, json!({ "task_id": "t2", "status": "queued" }))],
        ),
        (
            "GET /analyze/tasks/t2",
            vec![(
                200,
                json!({ "task_id": "t2", "status": "failed",
                "error": { "message": "Video duration exceeds maximum allowed duration" } }),
            )],
        ),
    ])
    .await;
    let at = endpoint(&base);
    let client = Client::new();
    let file = video_file("bad");

    // A file the service can't process: its reason, not a timeout.
    let err = upload(&client, &at, &file, "small.mp4", "video/mp4")
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "video analysis failed: The resolution is below 360x360."
    );
    std::fs::remove_file(&file).unwrap();
    // An asset uploaded earlier: there, gone from the account, or one that
    // never became usable. The last two mean "upload it again".
    let kept = asset(&client, &at, "kept").await.unwrap().unwrap();
    assert_eq!((kept.id.as_str(), kept.seconds), ("kept", Some(61.0)));
    assert_eq!(asset(&client, &at, "deleted").await.unwrap(), None);
    assert_eq!(asset(&client, &at, "bad").await.unwrap(), None);
    // A task that fails says what the service said.
    let err = analyze(&client, &at, "kept", "What is shown?", None, None)
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "video analysis failed: Video duration exceeds maximum allowed duration"
    );
}

#[tokio::test]
async fn a_refused_key_and_a_spent_plan_are_told_apart() {
    let (base, _) = service(vec![
        ("POST /assets", vec![(401, json!({ "code": "api_key_invalid", "message": "API key is invalid." }))]),
        (
            "POST /analyze/tasks",
            vec![(422, json!({ "code": "usage_limit_exceeded", "message": "Your plan has reached its usage limit." }))],
        ),
    ])
    .await;
    let at = endpoint(&base);
    let client = Client::new();
    let file = video_file("key");
    let err = upload(&client, &at, &file, "v.mp4", "video/mp4")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ProviderError::Unauthorized(m) if m == "API key is invalid."),
        "{err}"
    );
    std::fs::remove_file(&file).unwrap();
    let err = analyze(&client, &at, "a1", "What is shown?", None, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ProviderError::Api { status: 422, message } if message.contains("usage limit")),
        "{err}"
    );
    // Only TwelveLabs watches videos.
    let key = Credential::ApiKey { key: "k".into() };
    assert!(ProviderId::Openai.video_endpoint(&key, None).is_err());
}
