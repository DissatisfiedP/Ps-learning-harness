//! Speech to text for dictation (docs/dictation.md).
//!
//! One [`Dictation`] is one recording: audio goes in as it is captured, text
//! comes out. The audio is always the same thing, mono 16-bit little-endian
//! PCM at [`SAMPLE_RATE`], whatever the service; the two shapes of service
//! differ in when the text arrives.
//!
//! - **Live** ([`SpeechWire::Deepgram`], [`SpeechWire::ClaudeVoice`]): a
//!   websocket takes the audio while the learner speaks and sends the
//!   transcript back as it firms up.
//! - **Clip** ([`SpeechWire::Transcriptions`],
//!   [`SpeechWire::ChatgptTranscribe`]): the recording is kept and uploaded as
//!   one WAV file when the learner stops.
//!
//! The Claude and ChatGPT subscription routes are what those vendors' own
//! clients call (Claude Code's `/voice`, Codex's dictation). Neither is a
//! documented API: see docs/dictation.md for where each detail comes from.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::header::HeaderMap;
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Url};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use crate::{claude_oauth, codex_oauth, error_from_body, Credential, ProviderError, ProviderId};

/// Samples per second of the audio every service is sent.
pub const SAMPLE_RATE: u32 = 16_000;
const BYTES_PER_SECOND: usize = SAMPLE_RATE as usize * 2;

/// A clip shorter than this is a slip of the finger, not speech: nothing is
/// uploaded and the dictation is empty.
const SHORTEST_CLIP: usize = BYTES_PER_SECOND / 2;

/// How a service is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechWire {
    /// Deepgram's streaming `listen` websocket.
    Deepgram,
    /// The Claude subscription's voice stream (Deepgram behind Anthropic's
    /// API host, with its own message names).
    ClaudeVoice,
    /// `POST …/audio/transcriptions`, multipart, as OpenAI defined it.
    Transcriptions,
    /// The ChatGPT subscription's `POST …/transcribe`: a file and nothing else.
    ChatgptTranscribe,
}

/// What a provider offers for dictation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechSpec {
    #[serde(skip)]
    pub wire: SpeechWire,
    /// The text arrives while the learner speaks.
    pub live: bool,
    /// The model sent when the learner named none. `None`: the service takes
    /// no model.
    pub default_model: Option<&'static str>,
    /// The longest clip one request may hold; longer recordings are split.
    #[serde(skip)]
    pub max_clip_seconds: Option<u32>,
}

/// A dictation service, addressed and authorized.
#[derive(Debug, Clone)]
pub struct SpeechEndpoint {
    pub provider: ProviderId,
    pub wire: SpeechWire,
    pub url: String,
    pub headers: HeaderMap,
    pub model: Option<String>,
    pub language: Option<String>,
    pub max_clip_seconds: Option<u32>,
}

impl ProviderId {
    /// How this provider transcribes speech, if it does. A default model is
    /// a starting point the learner can change, not a list: these services
    /// rename and retire models like the chat ones do.
    pub fn speech(self) -> Option<SpeechSpec> {
        let clip = |model| SpeechSpec {
            wire: SpeechWire::Transcriptions,
            live: false,
            default_model: Some(model),
            max_clip_seconds: None,
        };
        Some(match self {
            ProviderId::Deepgram => SpeechSpec {
                wire: SpeechWire::Deepgram,
                live: true,
                default_model: Some("nova-3"),
                max_clip_seconds: None,
            },
            ProviderId::ClaudeCode => SpeechSpec {
                wire: SpeechWire::ClaudeVoice,
                live: true,
                default_model: None,
                max_clip_seconds: None,
            },
            ProviderId::OpenaiCodex => SpeechSpec {
                wire: SpeechWire::ChatgptTranscribe,
                live: false,
                default_model: None,
                max_clip_seconds: None,
            },
            ProviderId::Openai => clip("gpt-4o-mini-transcribe"),
            ProviderId::Groq => clip("whisper-large-v3-turbo"),
            ProviderId::Openrouter => clip("openai/whisper-large-v3-turbo"),
            ProviderId::Venice => clip("nvidia/parakeet-tdt-0.6b-v3"),
            // Z.AI refuses audio over 30 seconds.
            ProviderId::Zai => SpeechSpec {
                max_clip_seconds: Some(30),
                ..clip("glm-asr-2512")
            },
            ProviderId::Anthropic
            | ProviderId::Deepseek
            | ProviderId::Workbuddy
            | ProviderId::Twelvelabs
            | ProviderId::Serper
            | ProviderId::Brave
            | ProviderId::Tavily => return None,
        })
    }

    /// Where and how to send a dictation. `model` and `language` are the
    /// learner's choices; an empty one means the service's default.
    pub fn speech_endpoint(
        self,
        credential: &Credential,
        base_url: Option<&str>,
        model: Option<&str>,
        language: Option<&str>,
    ) -> Result<SpeechEndpoint, ProviderError> {
        let name = self.spec().name;
        let spec = self
            .speech()
            .ok_or_else(|| ProviderError::Config(format!("{name} has no speech to text")))?;
        let chosen = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let language = chosen(language);
        if let Some(code) = &language {
            check_language(code)?;
        }
        let model = chosen(model).or_else(|| spec.default_model.map(str::to_owned));
        let (url, headers) = match spec.wire {
            SpeechWire::Deepgram => {
                let mut url = socket_url(&format!("{}/listen", self.base_url(base_url)))?;
                {
                    let mut query = url.query_pairs_mut();
                    if let Some(model) = &model {
                        query.append_pair("model", model);
                    }
                    query
                        .append_pair("encoding", "linear16")
                        .append_pair("sample_rate", &SAMPLE_RATE.to_string())
                        .append_pair("channels", "1")
                        .append_pair("interim_results", "true")
                        .append_pair("smart_format", "true");
                    if let Some(language) = &language {
                        query.append_pair("language", language);
                    }
                }
                (String::from(url), self.auth_headers(credential)?)
            }
            SpeechWire::ClaudeVoice => {
                // On the API host, beside `/v1` and not under it; an
                // override of the chat base URL moves it the same way.
                let base = base_url
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                    .unwrap_or(claude_oauth::VOICE_BASE_URL)
                    .trim_end_matches('/');
                let base = base.strip_suffix("/v1").unwrap_or(base);
                let mut url = socket_url(&format!("{base}/api/ws/speech_to_text/voice_stream"))?;
                url.query_pairs_mut()
                    .append_pair("encoding", "linear16")
                    .append_pair("sample_rate", &SAMPLE_RATE.to_string())
                    .append_pair("channels", "1")
                    .append_pair("endpointing_ms", "300")
                    .append_pair("utterance_end_ms", "1000")
                    .append_pair("language", language.as_deref().unwrap_or("en"))
                    // Without these two the service keeps every word until
                    // `CloseStream` (measured 2026-11-30, docs/dictation.md
                    // §3.3); with them it sends the transcript so far a few
                    // times a second.
                    .append_pair("use_conversation_engine", "true")
                    .append_pair("stt_provider", "deepgram-nova3");
                (String::from(url), claude_oauth::voice_headers(credential)?)
            }
            SpeechWire::ChatgptTranscribe => {
                // Next to the Codex API, not under it.
                let base = self.base_url(base_url);
                let root = base.strip_suffix("/codex").unwrap_or(&base);
                (
                    format!("{root}/transcribe"),
                    codex_oauth::headers(credential)?,
                )
            }
            SpeechWire::Transcriptions => (
                format!("{}/audio/transcriptions", self.base_url(base_url)),
                self.auth_headers(credential)?,
            ),
        };
        Ok(SpeechEndpoint {
            provider: self,
            wire: spec.wire,
            url,
            headers,
            model,
            language,
            max_clip_seconds: spec.max_clip_seconds,
        })
    }
}

/// A language code as the services take it (`en`, `fi`, `pt-BR`, Deepgram's
/// `multi`): letters and hyphens. It is sent as written, so anything else is
/// refused here instead of by the service.
pub fn check_language(code: &str) -> Result<(), ProviderError> {
    let plain = !code.is_empty()
        && code.len() <= 16
        && code.chars().all(|c| c.is_ascii_alphabetic() || c == '-');
    if plain {
        Ok(())
    } else {
        Err(ProviderError::Config(format!(
            "`{code}` is not a language code (for example en, fi or pt-BR)"
        )))
    }
}

/// `http(s)://…` as the `ws(s)://…` URL of the same place.
fn socket_url(http_url: &str) -> Result<Url, ProviderError> {
    let url = if let Some(rest) = http_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        http_url.to_owned()
    };
    Url::parse(&url).map_err(|e| ProviderError::Config(format!("invalid base URL {http_url}: {e}")))
}

/// Receives the whole transcript so far each time a live service changes it.
pub type OnText = Arc<dyn Fn(&str) + Send + Sync>;

/// One recording being transcribed. Dropping it abandons the recording.
pub struct Dictation(Inner);

enum Inner {
    Clip(Clip),
    Live(Live),
}

impl Dictation {
    /// Start a dictation. A live service is connected here, so a refused
    /// sign-in or an unreachable host is known before the learner speaks; a
    /// clip service is first contacted by [`Dictation::finish`].
    pub async fn open(
        client: &Client,
        endpoint: SpeechEndpoint,
        on_text: OnText,
    ) -> Result<Self, ProviderError> {
        Ok(Self(match endpoint.wire {
            SpeechWire::Deepgram | SpeechWire::ClaudeVoice => {
                Inner::Live(Live::connect(&endpoint, on_text).await?)
            }
            SpeechWire::Transcriptions | SpeechWire::ChatgptTranscribe => Inner::Clip(Clip {
                client: client.clone(),
                endpoint,
                pcm: Vec::new(),
            }),
        }))
    }

    /// The next piece of the recording, in order.
    pub async fn audio(&mut self, pcm: &[u8]) -> Result<(), ProviderError> {
        match &mut self.0 {
            Inner::Clip(clip) => {
                clip.pcm.extend_from_slice(pcm);
                Ok(())
            }
            Inner::Live(live) => live.audio(pcm).await,
        }
    }

    /// The recording is over: the finished transcript, empty when nothing
    /// was said.
    pub async fn finish(self) -> Result<String, ProviderError> {
        match self.0 {
            Inner::Clip(clip) => clip.finish().await,
            Inner::Live(live) => live.finish().await,
        }
    }
}

// ---------------------------------------------------------------------------
// Clip services
// ---------------------------------------------------------------------------

struct Clip {
    client: Client,
    endpoint: SpeechEndpoint,
    pcm: Vec<u8>,
}

impl Clip {
    async fn finish(self) -> Result<String, ProviderError> {
        if self.pcm.len() < SHORTEST_CLIP {
            return Ok(String::new());
        }
        let mut text = String::new();
        for part in split_clip(&self.pcm, self.endpoint.max_clip_seconds) {
            let piece = self.upload(part, &text).await?;
            append(&mut text, &piece);
        }
        Ok(text)
    }

    /// Upload one clip; `before` is what the earlier clips of this recording
    /// came to.
    async fn upload(&self, pcm: &[u8], before: &str) -> Result<String, ProviderError> {
        let endpoint = &self.endpoint;
        let file = Part::bytes(wav(pcm))
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| ProviderError::Config(e.to_string()))?;
        let mut form = Form::new();
        if endpoint.wire == SpeechWire::Transcriptions {
            if let Some(model) = &endpoint.model {
                form = form.text("model", model.clone());
            }
            if endpoint.provider == ProviderId::Zai {
                // Its own field set: no `language`, and `prompt` carries the
                // text so far across the 30-second pieces.
                if !before.is_empty() {
                    form = form.text("prompt", tail(before, 2000).to_owned());
                }
            } else {
                form = form.text("response_format", "json");
                if let Some(language) = &endpoint.language {
                    form = form.text("language", language.clone());
                }
            }
        }
        let response = self
            .client
            .post(&endpoint.url)
            .headers(endpoint.headers.clone())
            .multipart(form.part("file", file))
            .send()
            .await
            .map_err(ProviderError::transport)?;
        let status = response.status();
        let body = response.text().await.map_err(ProviderError::transport)?;
        if !status.is_success() {
            return Err(error_from_body(status.as_u16(), &body));
        }
        serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
            .ok_or_else(|| ProviderError::Protocol("the transcription has no `text`".into()))
    }
}

/// The recording as the clips to upload: whole, or cut to `max_seconds` each
/// where the speaker was quietest, so a cut rarely falls inside a word.
fn split_clip(pcm: &[u8], max_seconds: Option<u32>) -> Vec<&[u8]> {
    let Some(max_seconds) = max_seconds else {
        return vec![pcm];
    };
    // A second short of the limit: the service measures the file, not us.
    let longest = (max_seconds.max(2) as usize - 1) * BYTES_PER_SECOND;
    let mut clips = Vec::new();
    let mut rest = pcm;
    while rest.len() > longest {
        let cut = quietest_cut(&rest[..longest]);
        clips.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    // A sliver left after the last cut holds no word a service could read.
    if rest.len() >= SHORTEST_CLIP || clips.is_empty() {
        clips.push(rest);
    }
    clips
}

/// Where to cut `window` (a clip of the longest allowed length): the middle
/// of its quietest tenth of a second among the last five seconds.
fn quietest_cut(window: &[u8]) -> usize {
    const FRAME: usize = BYTES_PER_SECOND / 10;
    let from = window.len().saturating_sub(5 * BYTES_PER_SECOND) / FRAME * FRAME;
    let loudness = |frame: &[u8]| -> u64 {
        frame
            .as_chunks::<2>()
            .0
            .iter()
            .map(|sample| u64::from(i16::from_le_bytes(*sample).unsigned_abs()))
            .sum()
    };
    let quietest = window[from..]
        .as_chunks::<FRAME>()
        .0
        .iter()
        .enumerate()
        .min_by_key(|(_, frame)| loudness(frame.as_slice()))
        .map_or(0, |(i, _)| i);
    let cut = from + quietest * FRAME + FRAME / 2;
    if cut == 0 {
        window.len()
    } else {
        cut
    }
}

/// `pcm` as a WAV file.
fn wav(pcm: &[u8]) -> Vec<u8> {
    let data = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // bytes a second
    out.extend_from_slice(&2u16.to_le_bytes()); // bytes a sample
    out.extend_from_slice(&16u16.to_le_bytes()); // bits a sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// The last `chars` characters of `text`.
fn tail(text: &str, chars: usize) -> &str {
    match text.char_indices().rev().nth(chars.saturating_sub(1)) {
        Some((i, _)) => &text[i..],
        None => text,
    }
}

/// Add `piece` to `text` as the next words.
fn append(text: &mut String, piece: &str) {
    let piece = piece.trim();
    if piece.is_empty() {
        return;
    }
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(piece);
}

// ---------------------------------------------------------------------------
// Live services
// ---------------------------------------------------------------------------

/// Both live services take these two control messages as text frames.
const KEEP_ALIVE: &str = r#"{"type":"KeepAlive"}"#;
const CLOSE_STREAM: &str = r#"{"type":"CloseStream"}"#;

/// A stream with no audio (the microphone prompt is still open) is closed by
/// the service after about ten seconds unless it hears this often.
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(5);
const CONNECT_WITHIN: Duration = Duration::from_secs(15);

/// What a live service has said so far: the words it settled on, and its
/// current guess at the words still being spoken.
#[derive(Default)]
struct Transcript {
    settled: String,
    guess: String,
}

impl Transcript {
    fn text(&self) -> String {
        let mut text = self.settled.clone();
        append(&mut text, &self.guess);
        text
    }
}

struct Live {
    /// Audio for the socket task; closing it ends the recording.
    audio: mpsc::Sender<Vec<u8>>,
    task: Option<JoinHandle<Result<(), ProviderError>>>,
    transcript: Arc<Mutex<Transcript>>,
}

impl Live {
    async fn connect(endpoint: &SpeechEndpoint, on_text: OnText) -> Result<Self, ProviderError> {
        let mut request = endpoint
            .url
            .as_str()
            .into_client_request()
            .map_err(|e| ProviderError::Config(format!("invalid dictation URL: {e}")))?;
        request.headers_mut().extend(endpoint.headers.clone());
        let connecting = tokio_tungstenite::connect_async(request);
        let (socket, _) = tokio::time::timeout(CONNECT_WITHIN, connecting)
            .await
            .map_err(|_| ProviderError::Transport("the dictation service did not answer".into()))?
            .map_err(socket_error)?;
        let transcript = Arc::new(Mutex::new(Transcript::default()));
        let (audio, incoming) = mpsc::channel(64);
        let task = tokio::spawn(run_socket(
            socket,
            incoming,
            endpoint.wire,
            Arc::clone(&transcript),
            on_text,
        ));
        Ok(Self {
            audio,
            task: Some(task),
            transcript,
        })
    }

    async fn audio(&mut self, pcm: &[u8]) -> Result<(), ProviderError> {
        if self.audio.send(pcm.to_vec()).await.is_ok() {
            return Ok(());
        }
        // The socket task is gone: it ended with the reason.
        Err(self.ended().await.err().unwrap_or(ProviderError::StreamCut))
    }

    async fn finish(mut self) -> Result<String, ProviderError> {
        // No more audio: the task tells the service and waits for its last
        // words.
        let (closed, _) = mpsc::channel(1);
        drop(std::mem::replace(&mut self.audio, closed));
        self.ended().await?;
        let transcript = self
            .transcript
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Ok(transcript.text())
    }

    async fn ended(&mut self) -> Result<(), ProviderError> {
        match self.task.take() {
            Some(task) => task
                .await
                .unwrap_or_else(|e| Err(ProviderError::Transport(e.to_string()))),
            None => Ok(()),
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Owns the socket for one dictation: forwards audio, keeps the stream alive
/// while there is none, folds the service's messages into `transcript`, and
/// after the last audio waits for the service's last words. The service
/// closing the socket ends it; so does `quiet` without a message after the
/// close was asked for, and `at_most` in any case, because a service that
/// never closes must not hold the learner's text back.
async fn run_socket(
    mut socket: Socket,
    mut audio: mpsc::Receiver<Vec<u8>>,
    wire: SpeechWire,
    transcript: Arc<Mutex<Transcript>>,
    on_text: OnText,
) -> Result<(), ProviderError> {
    let (quiet, at_most) = match wire {
        // What Claude Code waits (docs/dictation.md).
        SpeechWire::ClaudeVoice => (Duration::from_millis(1500), Duration::from_secs(5)),
        _ => (Duration::from_secs(3), Duration::from_secs(10)),
    };
    let mut keep_alive = tokio::time::interval(KEEP_ALIVE_EVERY);
    // Set once the last audio is sent: when to stop waiting whatever happens.
    let mut give_up: Option<Instant> = None;
    let mut heard = Instant::now();
    loop {
        let wait_until = give_up.map(|at| at.min(heard + quiet));
        tokio::select! {
            chunk = audio.recv(), if give_up.is_none() => match chunk {
                Some(pcm) => socket
                    .send(Message::Binary(pcm.into()))
                    .await
                    .map_err(socket_error)?,
                None => {
                    socket
                        .send(Message::Text(CLOSE_STREAM.into()))
                        .await
                        .map_err(socket_error)?;
                    heard = Instant::now();
                    give_up = Some(heard + at_most);
                }
            },
            _ = keep_alive.tick(), if give_up.is_none() => socket
                .send(Message::Text(KEEP_ALIVE.into()))
                .await
                .map_err(socket_error)?,
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    heard = Instant::now();
                    hear(wire, text.as_str(), &transcript, &on_text)?;
                }
                Some(Ok(Message::Close(frame))) => {
                    // A close nobody asked for, with a reason, is a refusal.
                    if let Some(frame) = frame.filter(|f| {
                        give_up.is_none() && f.code != CloseCode::Normal && f.code != CloseCode::Away
                    }) {
                        return Err(ProviderError::Speech(format!(
                            "the service closed the stream ({}): {}",
                            u16::from(frame.code),
                            frame.reason.as_str()
                        )));
                    }
                    return Ok(());
                }
                Some(Ok(_)) => {}
                // The last words are in; a socket that breaks while closing
                // loses nothing.
                Some(Err(_)) | None if give_up.is_some() => return Ok(()),
                Some(Err(e)) => return Err(socket_error(e)),
                None => return Err(ProviderError::StreamCut),
            },
            () = wait(wait_until), if wait_until.is_some() => return Ok(()),
        }
    }
}

async fn wait(until: Option<Instant>) {
    if let Some(at) = until {
        tokio::time::sleep_until(at).await;
    }
}

/// Fold one message from a live service into the transcript.
fn hear(
    wire: SpeechWire,
    message: &str,
    transcript: &Mutex<Transcript>,
    on_text: &OnText,
) -> Result<(), ProviderError> {
    let Ok(message) = serde_json::from_str::<Value>(message) else {
        return Ok(());
    };
    let field = |name: &str| message.get(name).and_then(Value::as_str).unwrap_or("");
    let text = {
        let mut said = transcript.lock().unwrap_or_else(PoisonError::into_inner);
        let before = said.text();
        match (wire, field("type")) {
            // Deepgram resends the current stretch of speech until it is
            // final, then starts the next one.
            (SpeechWire::Deepgram, "Results") => {
                let words = message
                    .pointer("/channel/alternatives/0/transcript")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if message.get("is_final").and_then(Value::as_bool) == Some(true) {
                    said.guess.clear();
                    append(&mut said.settled, words);
                } else {
                    words.trim().clone_into(&mut said.guess);
                }
            }
            // Claude sends the stretch as text, then says when it ended.
            (SpeechWire::ClaudeVoice, "TranscriptText") => {
                field("data").trim().clone_into(&mut said.guess);
            }
            (SpeechWire::ClaudeVoice, "TranscriptEndpoint") => {
                let words = std::mem::take(&mut said.guess);
                append(&mut said.settled, &words);
            }
            (SpeechWire::Deepgram, "Error") => {
                return Err(ProviderError::Speech(
                    [field("description"), field("message")]
                        .into_iter()
                        .find(|m| !m.is_empty())
                        .unwrap_or("the service reported an error")
                        .to_owned(),
                ))
            }
            (SpeechWire::ClaudeVoice, "TranscriptError") => {
                return Err(ProviderError::Speech(format!(
                    "{} ({})",
                    field("description"),
                    field("error_code")
                )))
            }
            (SpeechWire::ClaudeVoice, "error") => {
                return Err(ProviderError::Speech(field("message").to_owned()))
            }
            _ => {}
        }
        let now = said.text();
        (now != before).then_some(now)
    };
    if let Some(text) = text {
        on_text(&text);
    }
    Ok(())
}

/// A refused handshake carries the service's own status and words.
fn socket_error(e: SocketError) -> ProviderError {
    match e {
        SocketError::Http(response) => {
            let body = response
                .body()
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            error_from_body(response.status().as_u16(), &body)
        }
        other => ProviderError::Transport(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Credential {
        Credential::ApiKey { key: "k".into() }
    }

    #[test]
    fn every_provider_with_speech_resolves_an_endpoint() {
        let cred = key();
        let at = |id: ProviderId| id.speech_endpoint(&cred, None, None, None).unwrap();
        let deepgram = at(ProviderId::Deepgram);
        assert_eq!(
            deepgram.url,
            "wss://api.deepgram.com/v1/listen?model=nova-3&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&smart_format=true"
        );
        assert_eq!(deepgram.headers["authorization"], "Token k");
        assert_eq!(
            at(ProviderId::Groq).url,
            "https://api.groq.com/openai/v1/audio/transcriptions"
        );
        assert_eq!(
            at(ProviderId::Openai).url,
            "https://api.openai.com/v1/audio/transcriptions"
        );
        assert_eq!(
            at(ProviderId::Openrouter).url,
            "https://openrouter.ai/api/v1/audio/transcriptions"
        );
        assert_eq!(
            at(ProviderId::Venice).url,
            "https://api.venice.ai/api/v1/audio/transcriptions"
        );
        let zai = at(ProviderId::Zai);
        assert_eq!(zai.url, "https://api.z.ai/api/paas/v4/audio/transcriptions");
        assert_eq!(zai.max_clip_seconds, Some(30));
        for id in [
            ProviderId::Anthropic,
            ProviderId::Deepseek,
            ProviderId::Workbuddy,
            ProviderId::Twelvelabs,
            ProviderId::Serper,
            ProviderId::Brave,
            ProviderId::Tavily,
        ] {
            assert!(id.speech().is_none());
            assert!(id.speech_endpoint(&cred, None, None, None).is_err());
        }
        // Every provider serves chat models, transcribes speech, watches
        // videos or searches; none is in the list for nothing.
        for id in ProviderId::ALL {
            let used = id.spec().wire.is_some()
                || id.speech().is_some()
                || id.watches_video()
                || id.searches();
            assert!(used, "{id:?}");
        }
    }

    #[test]
    fn the_subscriptions_go_where_their_own_clients_go() {
        let claude = Credential::ClaudeCode(claude_oauth::Session {
            access_token: "tok".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            account: None,
        });
        let ep = ProviderId::ClaudeCode
            .speech_endpoint(&claude, None, None, Some("fi"))
            .unwrap();
        assert_eq!(
            ep.url,
            "wss://api.anthropic.com/api/ws/speech_to_text/voice_stream?encoding=linear16&sample_rate=16000&channels=1&endpointing_ms=300&utterance_end_ms=1000&language=fi&use_conversation_engine=true&stt_provider=deepgram-nova3"
        );
        assert_eq!(ep.headers["authorization"], "Bearer tok");
        assert_eq!(ep.headers["x-app"], "cli");
        assert!(ep.headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("claude-cli/"));
        assert_eq!(ep.headers.len(), 3, "nothing else is sent");
        assert!(ep.model.is_none());

        let chatgpt = Credential::Codex(codex_oauth::Session {
            access_token: "tok".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            account_id: Some("acct_1".into()),
            account: None,
        });
        let ep = ProviderId::OpenaiCodex
            .speech_endpoint(&chatgpt, None, None, None)
            .unwrap();
        assert_eq!(ep.url, "https://chatgpt.com/backend-api/transcribe");
        assert_eq!(ep.headers["chatgpt-account-id"], "acct_1");
        let moved = ProviderId::OpenaiCodex
            .speech_endpoint(&chatgpt, Some("http://127.0.0.1:9/x/codex/"), None, None)
            .unwrap();
        assert_eq!(moved.url, "http://127.0.0.1:9/x/transcribe");
    }

    #[test]
    fn a_model_and_language_are_the_learners_or_the_default() {
        let ep = ProviderId::Deepgram
            .speech_endpoint(
                &key(),
                Some("http://127.0.0.1:9/v1"),
                Some(" nova-2 "),
                Some("multi"),
            )
            .unwrap();
        assert!(
            ep.url
                .starts_with("ws://127.0.0.1:9/v1/listen?model=nova-2&"),
            "{}",
            ep.url
        );
        assert!(ep.url.ends_with("&language=multi"), "{}", ep.url);
        let ep = ProviderId::Groq
            .speech_endpoint(&key(), None, Some(""), Some(" "))
            .unwrap();
        assert_eq!(ep.model.as_deref(), Some("whisper-large-v3-turbo"));
        assert!(ep.language.is_none());
        let bad = ProviderId::Groq.speech_endpoint(&key(), None, None, Some("en&x=1"));
        assert!(bad.unwrap_err().to_string().contains("not a language code"));
    }

    /// `seconds` of a steady tone, with silence over `quiet` (in seconds).
    fn tone(seconds: f64, quiet: std::ops::Range<f64>) -> Vec<u8> {
        let samples = (seconds * f64::from(SAMPLE_RATE)) as usize;
        (0..samples)
            .flat_map(|i| {
                let t = i as f64 / f64::from(SAMPLE_RATE);
                let level: i16 = if quiet.contains(&t) { 0 } else { 8000 };
                level.to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn a_long_recording_is_cut_where_it_is_quiet() {
        let pcm = tone(65.0, 26.0..26.4);
        assert_eq!(split_clip(&pcm, None), vec![pcm.as_slice()]);
        let clips = split_clip(&pcm, Some(30));
        assert_eq!(clips.len(), 3);
        assert_eq!(clips.iter().map(|c| c.len()).sum::<usize>(), pcm.len());
        for clip in &clips {
            assert!(clip.len() <= 29 * BYTES_PER_SECOND, "{}", clip.len());
            assert_eq!(clip.len() % 2, 0, "a cut never splits a sample");
        }
        // The first cut fell in the silence, not at the limit.
        let cut = clips[0].len() as f64 / BYTES_PER_SECOND as f64;
        assert!((26.0..26.4).contains(&cut), "{cut}");
        // A recording that fits is not cut.
        let short = tone(12.0, 0.0..0.0);
        assert_eq!(split_clip(&short, Some(30)).len(), 1);
    }

    #[test]
    fn a_clip_is_a_wav_file_of_its_samples() {
        let pcm = tone(1.0, 0.0..0.0);
        let file = wav(&pcm);
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(&file[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(file[24..28].try_into().unwrap()), 16_000);
        assert_eq!(
            u32::from_le_bytes(file[40..44].try_into().unwrap()) as usize,
            pcm.len()
        );
        assert_eq!(&file[44..], pcm.as_slice());
    }

    #[test]
    fn the_transcript_is_the_settled_words_and_the_current_guess() {
        let heard = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&heard);
        let on_text: OnText = Arc::new(move |t| sink.lock().unwrap().push(t.to_owned()));
        let said = Mutex::new(Transcript::default());
        let deepgram = |words: &str, is_final: bool| {
            serde_json::json!({ "type": "Results", "is_final": is_final,
                "channel": { "alternatives": [{ "transcript": words }] } })
            .to_string()
        };
        for message in [
            deepgram("the load", false),
            deepgram("the load is", false),
            deepgram("The load is in parallel.", true),
            // An empty final (silence) changes nothing and reports nothing.
            deepgram("", true),
            deepgram("so it", false),
            r#"{"type":"Metadata"}"#.to_owned(),
        ] {
            hear(SpeechWire::Deepgram, &message, &said, &on_text).unwrap();
        }
        assert_eq!(
            *heard.lock().unwrap(),
            [
                "the load",
                "the load is",
                "The load is in parallel.",
                "The load is in parallel. so it"
            ]
        );
        let failed = hear(
            SpeechWire::ClaudeVoice,
            r#"{"type":"TranscriptError","description":"no speech","error_code":"E1"}"#,
            &said,
            &on_text,
        );
        assert_eq!(
            failed.unwrap_err().to_string(),
            "transcription failed: no speech (E1)"
        );
    }
}
