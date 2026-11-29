//! Dictation end to end through the harness (docs/dictation.md): the choice
//! in Settings, a clip service, a live service whose text arrives as events,
//! and what is refused. The services are local servers.

use std::sync::{Arc, Mutex};

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use harness::providers::ProviderId;
use harness::secrets::SecretStore;
use harness::{AgentEvent, DictationChoice, Harness};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

fn open(name: &str) -> Harness {
    let root = std::env::temp_dir().join(format!("lh-dictation-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    Harness::open_with_secrets(
        &root.join("repo"),
        &root.join("config"),
        Arc::new(SecretStore::memory()),
    )
    .unwrap()
}

fn choice(provider: ProviderId) -> Option<DictationChoice> {
    Some(DictationChoice {
        provider,
        model: None,
        language: None,
    })
}

/// `seconds` of a steady tone, as the UI sends it.
fn audio(seconds: f64) -> String {
    let samples = (seconds * 16_000.0) as usize;
    let pcm: Vec<u8> = std::iter::repeat_n(8000i16.to_le_bytes(), samples)
        .flatten()
        .collect();
    base64::engine::general_purpose::STANDARD.encode(pcm)
}

/// Answer one upload with `body` and return how many bytes the request had.
async fn clip_service(body: &'static str) -> (String, tokio::task::JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            request.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&request);
            if let Some(split) = text.find("\r\n\r\n") {
                let length = text[..split]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                // Lossy text can be longer than the bytes; compare bytes.
                let head = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                if request.len() >= head + 4 + length {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(response.as_bytes()).await.unwrap();
        sock.shutdown().await.unwrap();
        request.len()
    });
    (base, handle)
}

#[tokio::test]
async fn a_clip_service_returns_the_text_when_the_learner_stops() {
    let h = open("clip");
    let (base, service) = clip_service(r#"{"text":"The load is in parallel."}"#).await;
    h.save_api_key(ProviderId::Groq, "k").unwrap();
    h.set_base_url(ProviderId::Groq, Some(&base)).unwrap();
    h.set_dictation(Some(DictationChoice {
        provider: ProviderId::Groq,
        model: Some("  ".into()),
        language: Some(" fi ".into()),
    }))
    .unwrap();
    // The choice is saved trimmed, an empty model as none.
    let saved = h.settings().dictation.unwrap();
    assert_eq!(saved.model, None);
    assert_eq!(saved.language.as_deref(), Some("fi"));

    let started = h.dictation_start().await.unwrap();
    assert!(!started.live);
    assert_eq!(started.max_seconds, 600);
    for _ in 0..5 {
        h.dictation_audio(&started.id, &audio(0.2)).await.unwrap();
    }
    assert_eq!(
        h.dictation_finish(&started.id).await.unwrap(),
        "The load is in parallel."
    );
    // One second of audio went up, behind a WAV header and the form.
    assert!(service.await.unwrap() > 32_000);
    // Finished is finished.
    let again = h.dictation_finish(&started.id).await.unwrap_err();
    assert_eq!(again.to_string(), "that dictation is over");
    let late = h
        .dictation_audio(&started.id, &audio(0.1))
        .await
        .unwrap_err();
    assert_eq!(late.to_string(), "that dictation is over");
}

#[tokio::test]
async fn a_live_services_text_arrives_as_events_while_recording() {
    let h = open("live");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let mut greeted = false;
        while let Some(Ok(message)) = socket.next().await {
            match message {
                Message::Binary(_) if !greeted => {
                    greeted = true;
                    let interim = r#"{"type":"Results","is_final":false,"channel":{"alternatives":[{"transcript":"the load"}]}}"#;
                    socket.send(Message::Text(interim.into())).await.unwrap();
                }
                Message::Text(text) if text.as_str().contains("CloseStream") => {
                    let last = r#"{"type":"Results","is_final":true,"channel":{"alternatives":[{"transcript":"The load sags."}]}}"#;
                    socket.send(Message::Text(last.into())).await.unwrap();
                    let _ = socket.close(None).await;
                }
                _ => {}
            }
        }
    });
    let events = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
    let sink = Arc::clone(&events);
    h.set_event_sink(Some(Arc::new(move |session, event| {
        if let AgentEvent::Dictation { id, text } = event {
            sink.lock().unwrap().push((session.to_owned(), id, text));
        }
    })));
    h.save_api_key(ProviderId::Deepgram, "k").unwrap();
    h.set_base_url(ProviderId::Deepgram, Some(&base)).unwrap();
    h.set_dictation(choice(ProviderId::Deepgram)).unwrap();

    let started = h.dictation_start().await.unwrap();
    assert!(started.live);
    h.dictation_audio(&started.id, &audio(0.1)).await.unwrap();
    for _ in 0..200 {
        if !events.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(
        *events.lock().unwrap(),
        [(String::new(), started.id.clone(), "the load".to_owned())],
        "the interim text reached the UI before the learner stopped"
    );
    assert_eq!(
        h.dictation_finish(&started.id).await.unwrap(),
        "The load sags."
    );
}

#[tokio::test]
async fn what_cannot_be_dictated_is_refused_in_words() {
    let h = open("refusals");
    let no_choice = h.dictation_start().await.unwrap_err();
    assert_eq!(
        no_choice.to_string(),
        "choose a dictation service in Settings"
    );

    // A provider without speech can't be chosen; a bad language neither.
    let no_speech = h.set_dictation(choice(ProviderId::Deepseek)).unwrap_err();
    assert_eq!(no_speech.to_string(), "DeepSeek has no speech to text");
    let bad = h
        .set_dictation(Some(DictationChoice {
            provider: ProviderId::Groq,
            model: None,
            language: Some("en us".into()),
        }))
        .unwrap_err();
    assert!(bad.to_string().contains("not a language code"), "{bad}");
    assert!(
        h.settings().dictation.is_none(),
        "a refused choice saves nothing"
    );

    // Chosen but not connected.
    h.set_dictation(choice(ProviderId::Groq)).unwrap();
    let unconnected = h.dictation_start().await.unwrap_err();
    assert_eq!(unconnected.to_string(), "Groq is not connected");

    // The speech-only providers are listed as such, and the rest say what
    // they offer.
    let providers = serde_json::to_value(h.providers()).unwrap();
    let of = |id: &str| {
        providers
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(of("groq")["chat"], false);
    assert_eq!(of("groq")["speech"]["live"], false);
    assert_eq!(
        of("groq")["speech"]["defaultModel"],
        "whisper-large-v3-turbo"
    );
    assert_eq!(of("deepgram")["chat"], false);
    assert_eq!(of("deepgram")["speech"]["live"], true);
    assert_eq!(of("claude-code")["chat"], true);
    assert_eq!(of("claude-code")["speech"]["live"], true);
    assert!(of("claude-code")["speech"]["defaultModel"].is_null());
    assert_eq!(of("deepseek")["chat"], true);
    assert!(of("deepseek")["speech"].is_null());

    // A recording is one at a time and ends at ten minutes.
    h.save_api_key(ProviderId::Groq, "k").unwrap();
    let first = h.dictation_start().await.unwrap();
    let second = h.dictation_start().await.unwrap();
    let abandoned = h.dictation_audio(&first.id, &audio(0.1)).await.unwrap_err();
    assert_eq!(abandoned.to_string(), "that dictation is over");
    let minute = audio(60.0);
    for _ in 0..10 {
        h.dictation_audio(&second.id, &minute).await.unwrap();
    }
    let over = h
        .dictation_audio(&second.id, &audio(0.1))
        .await
        .unwrap_err();
    assert_eq!(over.to_string(), "a dictation stops at 10 minutes");
    let odd = h.dictation_audio(&second.id, "AAAA").await.unwrap_err();
    assert_eq!(odd.to_string(), "the audio is not 16-bit samples");
    // Cancelled: nothing is uploaded (no server listens for it).
    h.dictation_cancel(&second.id).await;
    let gone = h.dictation_finish(&second.id).await.unwrap_err();
    assert_eq!(gone.to_string(), "that dictation is over");

    // Off again.
    h.set_dictation(None).unwrap();
    assert!(h.settings().dictation.is_none());
}
