//! Dictation against local servers: a websocket that plays a live service's
//! part, and an HTTP server that answers clip uploads.

use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use providers::speech::{Dictation, OnText, SAMPLE_RATE};
use providers::{claude_oauth, codex_oauth, Client, Credential, ProviderError, ProviderId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

fn key() -> Credential {
    Credential::ApiKey { key: "k".into() }
}

/// `seconds` of a steady tone.
fn tone(seconds: f64) -> Vec<u8> {
    let samples = (seconds * f64::from(SAMPLE_RATE)) as usize;
    std::iter::repeat_n(8000i16.to_le_bytes(), samples)
        .flatten()
        .collect()
}

/// The transcripts a dictation reported while it ran.
fn listener() -> (OnText, Arc<Mutex<Vec<String>>>) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    (
        Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())),
        heard,
    )
}

// ---------------------------------------------------------------------------
// A live service
// ---------------------------------------------------------------------------

/// What the websocket server saw of one dictation.
#[derive(Default)]
struct Heard {
    path: String,
    headers: Vec<(String, String)>,
    audio_bytes: usize,
    texts: Vec<String>,
}

impl Heard {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Serve one dictation: `on_audio` is sent after the first audio frame,
/// `on_close` after `CloseStream`; then the socket is closed, or with
/// `hang_up: false` left open the way a service that never closes would.
// The handshake callback's error type is tungstenite's, not ours to shrink.
#[allow(clippy::result_large_err)]
async fn live_service(
    on_audio: Vec<&'static str>,
    on_close: Vec<&'static str>,
    hang_up: bool,
) -> (String, tokio::task::JoinHandle<Heard>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut heard = Heard::default();
        let seen = Arc::new(Mutex::new((String::new(), Vec::new())));
        let record = Arc::clone(&seen);
        let mut socket = tokio_tungstenite::accept_hdr_async(
            stream,
            move |request: &Request, response: Response| {
                let mut seen = record.lock().unwrap();
                seen.0 = request.uri().to_string();
                seen.1 = request
                    .headers()
                    .iter()
                    .map(|(n, v)| (n.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
                    .collect();
                Ok(response)
            },
        )
        .await
        .unwrap();
        (heard.path, heard.headers) = seen.lock().unwrap().clone();
        let mut on_audio = Some(on_audio);
        while let Some(Ok(message)) = socket.next().await {
            match message {
                Message::Binary(bytes) => {
                    heard.audio_bytes += bytes.len();
                    for text in on_audio.take().into_iter().flatten() {
                        socket.send(Message::Text(text.into())).await.unwrap();
                    }
                }
                Message::Text(text) => {
                    let closing = text.as_str().contains("CloseStream");
                    heard.texts.push(text.as_str().to_owned());
                    if closing {
                        for text in &on_close {
                            socket.send(Message::Text((*text).into())).await.unwrap();
                        }
                        if hang_up {
                            let _ = socket.close(None).await;
                        }
                    }
                }
                _ => {}
            }
        }
        heard
    });
    (base, handle)
}

#[tokio::test]
async fn deepgram_sends_text_while_the_learner_speaks() {
    let (base, service) = live_service(
        vec![
            r#"{"type":"Results","is_final":false,"channel":{"alternatives":[{"transcript":"the load is"}]}}"#,
        ],
        vec![
            r#"{"type":"Results","is_final":true,"channel":{"alternatives":[{"transcript":"The load is in parallel."}]}}"#,
            r#"{"type":"Metadata","duration":1.0}"#,
        ],
        true,
    )
    .await;
    let endpoint = ProviderId::Deepgram
        .speech_endpoint(&key(), Some(&format!("{base}/v1")), None, None)
        .unwrap();
    let (on_text, texts) = listener();
    let mut dictation = Dictation::open(&Client::new(), endpoint, on_text)
        .await
        .unwrap();
    let chunk = tone(0.1);
    dictation.audio(&chunk).await.unwrap();
    dictation.audio(&chunk).await.unwrap();
    // The interim arrives while the recording is still running.
    for _ in 0..200 {
        if !texts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(*texts.lock().unwrap(), ["the load is"]);

    assert_eq!(
        dictation.finish().await.unwrap(),
        "The load is in parallel."
    );
    assert_eq!(
        *texts.lock().unwrap(),
        ["the load is", "The load is in parallel."]
    );
    let heard = service.await.unwrap();
    assert_eq!(
        heard.path,
        "/v1/listen?model=nova-3&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&smart_format=true"
    );
    assert_eq!(heard.header("authorization"), Some("Token k"));
    assert_eq!(heard.audio_bytes, 2 * chunk.len());
    assert_eq!(heard.texts.last().unwrap(), r#"{"type":"CloseStream"}"#);
}

/// What the Claude voice stream does (measured against the real one): the
/// whole transcript so far, again and again and revised as it goes, then the
/// last version and an endpoint after `CloseStream`, and it closes.
#[tokio::test]
async fn the_claude_voice_stream_resends_the_whole_transcript_as_it_grows() {
    let (base, service) = live_service(
        vec![
            r#"{"type": "TranscriptText", "data": "The load"}"#,
            r#"{"type": "TranscriptText", "data": "The load is in parallel"}"#,
            r#"{"type": "TranscriptText", "data": "The load is in parallel, so"}"#,
        ],
        vec![
            r#"{"type": "TranscriptText", "data": "The load is in parallel. So it sags."}"#,
            r#"{"type": "TranscriptEndpoint"}"#,
        ],
        true,
    )
    .await;
    let session = Credential::ClaudeCode(claude_oauth::Session {
        access_token: "tok".into(),
        refresh_token: String::new(),
        expires_at: i64::MAX,
        account: None,
    });
    // An override of the chat base URL (`…/v1`) moves the stream beside it.
    let endpoint = ProviderId::ClaudeCode
        .speech_endpoint(&session, Some(&format!("{base}/v1")), None, None)
        .unwrap();
    let (on_text, texts) = listener();
    let mut dictation = Dictation::open(&Client::new(), endpoint, on_text)
        .await
        .unwrap();
    dictation.audio(&tone(0.1)).await.unwrap();
    for _ in 0..200 {
        if texts.lock().unwrap().len() == 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(
        *texts.lock().unwrap(),
        [
            "The load",
            "The load is in parallel",
            "The load is in parallel, so"
        ],
        "each message replaces the last while the recording runs"
    );
    assert_eq!(
        dictation.finish().await.unwrap(),
        "The load is in parallel. So it sags.",
        "the last version wins, earlier ones are not kept beside it"
    );
    let heard = service.await.unwrap();
    assert_eq!(
        heard.path,
        "/api/ws/speech_to_text/voice_stream?encoding=linear16&sample_rate=16000&channels=1&endpointing_ms=300&utterance_end_ms=1000&language=en&use_conversation_engine=true&stt_provider=deepgram-nova3"
    );
}

/// A stream that sends nothing more and never closes after `CloseStream`
/// must not hold the text back: the dictation ends once it has been quiet,
/// keeping words that were never marked as ended.
#[tokio::test]
async fn the_claude_voice_stream_ends_when_it_goes_quiet() {
    let (base, service) = live_service(
        vec![
            r#"{"type":"TranscriptText","data":"first part"}"#,
            r#"{"type":"TranscriptEndpoint"}"#,
        ],
        vec![r#"{"type":"TranscriptText","data":"and more"}"#],
        false,
    )
    .await;
    let session = Credential::ClaudeCode(claude_oauth::Session {
        access_token: "tok".into(),
        refresh_token: String::new(),
        expires_at: i64::MAX,
        account: None,
    });
    let endpoint = ProviderId::ClaudeCode
        .speech_endpoint(&session, Some(&base), None, None)
        .unwrap();
    let (on_text, texts) = listener();
    let mut dictation = Dictation::open(&Client::new(), endpoint, on_text)
        .await
        .unwrap();
    dictation.audio(&tone(0.1)).await.unwrap();
    let started = std::time::Instant::now();
    assert_eq!(dictation.finish().await.unwrap(), "first part and more");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "it waits for quiet, not for the cap"
    );
    assert_eq!(
        *texts.lock().unwrap(),
        ["first part", "first part and more"]
    );
    let heard = service.await.unwrap();
    assert_eq!(
        heard.path,
        "/api/ws/speech_to_text/voice_stream?encoding=linear16&sample_rate=16000&channels=1&endpointing_ms=300&utterance_end_ms=1000&language=en&use_conversation_engine=true&stt_provider=deepgram-nova3"
    );
    assert_eq!(heard.header("authorization"), Some("Bearer tok"));
    assert_eq!(heard.header("x-app"), Some("cli"));
    assert!(heard.texts.iter().any(|t| t.contains("CloseStream")));
}

#[tokio::test]
async fn a_service_that_reports_an_error_fails_the_dictation() {
    let (base, _service) = live_service(
        vec![r#"{"type":"TranscriptError","description":"quota exhausted","error_code":"limit"}"#],
        vec![],
        true,
    )
    .await;
    let session = Credential::ClaudeCode(claude_oauth::Session {
        access_token: "tok".into(),
        refresh_token: String::new(),
        expires_at: i64::MAX,
        account: None,
    });
    let endpoint = ProviderId::ClaudeCode
        .speech_endpoint(&session, Some(&base), None, None)
        .unwrap();
    let (on_text, _) = listener();
    let mut dictation = Dictation::open(&Client::new(), endpoint, on_text)
        .await
        .unwrap();
    dictation.audio(&tone(0.1)).await.unwrap();
    let failed = dictation.finish().await.unwrap_err();
    assert_eq!(
        failed.to_string(),
        "transcription failed: quota exhausted (limit)"
    );
}

// ---------------------------------------------------------------------------
// Clip uploads
// ---------------------------------------------------------------------------

/// Answer each request in turn with the next `(status, body)` and return the
/// raw requests.
async fn clip_service(
    answers: Vec<(&'static str, &'static str)>,
) -> (String, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in answers {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 65536];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                let Some(split) = find(&request, b"\r\n\r\n") else {
                    continue;
                };
                let length = String::from_utf8_lossy(&request[..split])
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if request.len() >= split + 4 + length {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(response.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
            requests.push(request);
        }
        requests
    });
    (base, handle)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The text value of a multipart field.
fn field(request: &[u8], name: &str) -> Option<String> {
    let marker = format!("name=\"{name}\"\r\n\r\n");
    let start = find(request, marker.as_bytes())? + marker.len();
    let end = start + find(&request[start..], b"\r\n")?;
    Some(String::from_utf8_lossy(&request[start..end]).into_owned())
}

fn head(request: &[u8]) -> String {
    let end = find(request, b"\r\n\r\n").unwrap();
    String::from_utf8_lossy(&request[..end]).to_ascii_lowercase()
}

async fn dictate(
    provider: ProviderId,
    credential: &Credential,
    base: &str,
    language: Option<&str>,
    pcm: &[u8],
) -> Result<String, ProviderError> {
    let endpoint = provider
        .speech_endpoint(credential, Some(base), None, language)
        .unwrap();
    let (on_text, texts) = listener();
    let mut dictation = Dictation::open(&Client::new(), endpoint, on_text).await?;
    // In pieces, as the microphone delivers it.
    for chunk in pcm.chunks(6400) {
        dictation.audio(chunk).await?;
    }
    let text = dictation.finish().await;
    assert!(
        texts.lock().unwrap().is_empty(),
        "a clip has no interim text"
    );
    text
}

#[tokio::test]
async fn a_clip_is_uploaded_as_one_wav_file_when_the_learner_stops() {
    let (base, service) = clip_service(vec![("200 OK", r#"{"text":" Hello there. "}"#)]).await;
    let pcm = tone(2.0);
    let text = dictate(ProviderId::Groq, &key(), &base, Some("fi"), &pcm)
        .await
        .unwrap();
    assert_eq!(text, "Hello there.");
    let requests = service.await.unwrap();
    let request = &requests[0];
    let head = head(request);
    assert!(
        head.starts_with("post /audio/transcriptions http/1.1"),
        "{head}"
    );
    assert!(head.contains("authorization: bearer k"), "{head}");
    assert!(
        head.contains("content-type: multipart/form-data; boundary="),
        "{head}"
    );
    assert_eq!(
        field(request, "model").as_deref(),
        Some("whisper-large-v3-turbo")
    );
    assert_eq!(field(request, "response_format").as_deref(), Some("json"));
    assert_eq!(field(request, "language").as_deref(), Some("fi"));
    // The file part is the whole recording behind a WAV header.
    let file = find(request, b"filename=\"audio.wav\"").unwrap();
    let riff = file + find(&request[file..], b"RIFF").unwrap();
    assert_eq!(&request[riff + 8..riff + 12], b"WAVE");
    assert_eq!(&request[riff + 44..riff + 44 + pcm.len()], pcm.as_slice());
}

#[tokio::test]
async fn the_chatgpt_route_takes_a_file_and_nothing_else() {
    let (base, service) = clip_service(vec![("200 OK", r#"{"text":"Hello"}"#)]).await;
    let session = Credential::Codex(codex_oauth::Session {
        access_token: "tok".into(),
        refresh_token: String::new(),
        expires_at: i64::MAX,
        account_id: Some("acct_1".into()),
        account: None,
    });
    let text = dictate(
        ProviderId::OpenaiCodex,
        &session,
        &format!("{base}/backend-api/codex"),
        Some("en"),
        &tone(1.0),
    )
    .await
    .unwrap();
    assert_eq!(text, "Hello");
    let requests = service.await.unwrap();
    let head = head(&requests[0]);
    assert!(
        head.starts_with("post /backend-api/transcribe http/1.1"),
        "{head}"
    );
    assert!(head.contains("authorization: bearer tok"), "{head}");
    assert!(head.contains("chatgpt-account-id: acct_1"), "{head}");
    assert!(field(&requests[0], "model").is_none());
    assert!(field(&requests[0], "language").is_none());
    assert!(find(&requests[0], b"filename=\"audio.wav\"").is_some());
}

/// Z.AI takes 30 seconds a request: a longer recording goes up in pieces,
/// each told what the ones before it said.
#[tokio::test]
async fn a_recording_longer_than_the_services_limit_goes_up_in_pieces() {
    let (base, service) = clip_service(vec![
        ("200 OK", r#"{"text":"one"}"#),
        ("200 OK", r#"{"text":"two"}"#),
        ("200 OK", r#"{"text":"three"}"#),
    ])
    .await;
    let pcm = tone(65.0);
    let text = dictate(ProviderId::Zai, &key(), &base, Some("en"), &pcm)
        .await
        .unwrap();
    assert_eq!(text, "one two three");
    let requests = service.await.unwrap();
    assert_eq!(requests.len(), 3);
    let limit = 44 + 30 * 2 * SAMPLE_RATE as usize;
    for request in &requests {
        assert_eq!(field(request, "model").as_deref(), Some("glm-asr-2512"));
        assert!(
            field(request, "response_format").is_none(),
            "not a Z.AI field"
        );
        assert!(field(request, "language").is_none(), "not a Z.AI field");
        let riff = find(request, b"RIFF").unwrap();
        let size = u32::from_le_bytes(request[riff + 4..riff + 8].try_into().unwrap()) as usize + 8;
        assert!(size <= limit, "{size} bytes is over 30 seconds");
    }
    assert!(field(&requests[0], "prompt").is_none());
    assert_eq!(field(&requests[1], "prompt").as_deref(), Some("one"));
    assert_eq!(field(&requests[2], "prompt").as_deref(), Some("one two"));
}

#[tokio::test]
async fn a_tap_too_short_to_hold_speech_uploads_nothing() {
    // Nothing listens here: a request would fail the dictation.
    let text = dictate(
        ProviderId::Openai,
        &key(),
        "http://127.0.0.1:9",
        None,
        &tone(0.2),
    )
    .await
    .unwrap();
    assert_eq!(text, "");
}

#[tokio::test]
async fn a_refusal_carries_the_services_own_words() {
    let (base, _service) = clip_service(vec![(
        "429 Too Many Requests",
        r#"{"error":{"message":"Rate limit reached for audio seconds per hour"}}"#,
    )])
    .await;
    let failed = dictate(ProviderId::Groq, &key(), &base, None, &tone(1.0))
        .await
        .unwrap_err();
    assert!(
        matches!(&failed, ProviderError::RateLimited(m) if m.contains("audio seconds per hour")),
        "{failed}"
    );

    // A live service refuses at the handshake, before anything is recorded.
    let (base, _service) = clip_service(vec![(
        "401 Unauthorized",
        r#"{"err_code":"INVALID_AUTH","err_msg":"Invalid credentials."}"#,
    )])
    .await;
    let endpoint = ProviderId::Deepgram
        .speech_endpoint(&key(), Some(&base), None, None)
        .unwrap();
    let (on_text, _) = listener();
    let Err(refused) = Dictation::open(&Client::new(), endpoint, on_text).await else {
        panic!("a refused handshake opened a dictation");
    };
    assert!(
        matches!(&refused, ProviderError::Unauthorized(m) if m == "Invalid credentials."),
        "{refused}"
    );
}
