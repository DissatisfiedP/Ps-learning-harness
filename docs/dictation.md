# Dictation: speech to text

Status: **built 2026-11-29**. One service (the Claude subscription) has transcribed real speech, in the app on
Linux; the other seven are proven against local servers only (§7). This is the `Stt` port of
`docs/architecture.md` §3: the core talks to one interface and eight services sit behind it.

## 1. What it is

The learner speaks and the field they are writing in gets the words. A "Dictate" button sits under every field the
learner writes prose in (an answer, the reasoning box, the reply to the tutor, a comment, a plan note), and only
while a dictation service is chosen in Settings → Learning → Dictation. Off is the default.

Why it exists: free recall is the strongest question format and the slowest to type, most of all on a phone
(`docs/architecture.md` §4.12). Dictation is the mitigation that section names.

What it is not: a voice conversation. Nothing is spoken back, nothing is sent when the learner stops, and the text
is an ordinary draft in the field until they submit it.

## 2. Path of one dictation

```
ui/dictation.js            the microphone (getUserMedia) → ui/dictation-worklet.js: mono 16-bit PCM, 16 kHz,
                           a fifth of a second a piece → base64 → dictation_audio, one call after another
crates/app                 five commands; the microphone permission; WebKitGTK's enable-media-stream
crates/harness/dictation   the chosen service, one recording at a time, ten minutes at most
crates/providers/speech    the service: a websocket (live) or one upload when the learner stops (clip)
```

- **The audio never touches the page's network.** The app CSP allows `connect-src ipc:` only, so the page cannot
  reach a service; it hands the audio to the core, which holds the keys.
- **One format.** Every service is sent the same 16 kHz mono PCM: as it is over a websocket, behind a 44-byte WAV
  header in an upload. The worklet brings the device's rate down by averaging the input samples each output sample
  spans.
- **Nothing is stored.** The audio lives in memory until the service has it; the text is in the field and nowhere
  else until the learner submits the field.
- **Live or clip.** A live service sends text while the learner speaks: the core emits a `dictation` event with the
  whole transcript so far, and the page writes it at the caret, replacing what the last event wrote. A clip service
  says nothing until the learner stops. Both return the finished text from `dictation_finish`, which replaces the
  live text.
- **The field is read-only while it is dictated into**, so the words always land where the caret was. Escape gives
  the recording up and puts the field back; sending the form mid-recording keeps what is in the field and drops the
  rest.

## 3. Services

| Provider | How | Text arrives | Default model | Free use (as of 2026-11, §8) |
|---|---|---|---|---|
| **Deepgram** (new, speech only) | `wss://api.deepgram.com/v1/listen`, `Authorization: Token <key>` | while speaking | `nova-3` | $200 credit, no card, no expiry |
| **Groq** (new, speech only) | `POST …/openai/v1/audio/transcriptions` | at Stop | `whisper-large-v3-turbo` | 8 h of audio a day, 20 requests a minute |
| **Claude (subscription)** | `wss://api.anthropic.com/api/ws/speech_to_text/voice_stream` | while speaking | none | included; does not count toward usage limits |
| **ChatGPT (Codex)** | `POST https://chatgpt.com/backend-api/transcribe` | at Stop | none | included |
| OpenAI | `POST …/v1/audio/transcriptions` | at Stop | `gpt-4o-mini-transcribe` | none |
| OpenRouter | `POST …/api/v1/audio/transcriptions` | at Stop | `openai/whisper-large-v3-turbo` | none |
| Venice | `POST …/api/v1/audio/transcriptions` | at Stop | `nvidia/parakeet-tdt-0.6b-v3` | none |
| Z.AI | `POST …/paas/v4/audio/transcriptions` | at Stop | `glm-asr-2512` | none |

Anthropic (API key), DeepSeek and WorkBuddy transcribe nothing and are not offered.

- **Deepgram and Groq are in the provider list as speech-only.** Their `ProviderSpec.wire` is `None`, the model
  pickers leave them out, and their row in Settings says "For dictation only". Groq also serves chat models; that is
  not wired.
- **A default model is a default, not a list.** These services rename and retire speech models as they do chat
  ones; the Model field in Settings takes any id and shows the default as its placeholder. The two subscription
  routes take no model.
- **Language** is a code the learner may give (`en`, `fi`, `pt-BR`; Deepgram's `multi`). Empty leaves it to the
  service: Whisper-family models detect it, Deepgram and the Claude stream assume English.
- **A base URL override** (Settings → Models → Providers) moves a provider's dictation with its chat: Deepgram's
  socket follows it (`http` → `ws`), the ChatGPT route is the override with a trailing `/codex` replaced by
  `/transcribe`, and the Claude stream is the override with a trailing `/v1` removed. The tests use this.

### 3.1 Clip uploads (`SpeechWire::Transcriptions`, `ChatgptTranscribe`)

`multipart/form-data` with a `file` part named `audio.wav` (`audio/wav`); the answer is JSON with a `text` field.

- OpenAI, Groq, OpenRouter and Venice also get `model`, `response_format=json` and, when set, `language`.
- **Z.AI** takes `model` and nothing else of those, and refuses audio over 30 seconds. A longer recording is cut
  into pieces of at most 29 seconds, each cut placed in the quietest tenth of a second of the piece's last five so
  it rarely falls inside a word, and each later piece carries the text so far as `prompt` (the field Z.AI documents
  for that).
- **ChatGPT** takes the file alone, with the sign-in's bearer token and `chatgpt-account-id`: what Codex CLI sends
  (`codex-rs/tui/src/voice.rs`, v0.105.0).
- A recording under half a second is a slip of the finger: nothing is uploaded and the dictation is empty.
- The ten-minute limit (below) keeps a clip at 19 MB, under the 25 MB these services accept.

### 3.2 Live streams (`SpeechWire::Deepgram`, `ClaudeVoice`)

Binary frames carry the PCM. Two text frames control the stream on both services: `{"type":"KeepAlive"}` every five
seconds (a stream with no audio, e.g. while the system asks about the microphone, is otherwise closed after about
ten) and `{"type":"CloseStream"}` when the learner stops.

| | Deepgram | Claude voice stream |
|---|---|---|
| Query | `model`, `encoding=linear16`, `sample_rate=16000`, `channels=1`, `interim_results=true`, `smart_format=true`, `language` when set | `encoding=linear16`, `sample_rate=16000`, `channels=1`, `endpointing_ms=300`, `utterance_end_ms=1000`, `language` (default `en`), `use_conversation_engine=true`, `stt_provider=deepgram-nova3` |
| Headers | `Authorization: Token <key>` | `Authorization: Bearer <token>`, `User-Agent: claude-cli/…`, `x-app: cli`, and no others |
| Text so far | `Results` with `is_final: false`: the current stretch, resent as it changes | `TranscriptText { data }`: the **whole** transcript so far, resent a few times a second and revised as it goes (punctuation and earlier words change) |
| Text settled | `Results` with `is_final: true` | `TranscriptEndpoint` settles the last `TranscriptText`; it comes once, after `CloseStream` |
| Failure | a close frame with a code other than 1000/1001, or `Error` | `TranscriptError { description, error_code }`, `error { message }` |
| After `CloseStream` | sends its last results and closes | sends the last `TranscriptText` and `TranscriptEndpoint`, then closes (0.6–0.7 s when measured). Should it not, the dictation ends after 1.5 s without a message, 5 s at most (Claude Code's own waits) |

A refused handshake (a bad key, an expired sign-in) fails `dictation_start`, before the learner has said anything.
Words a live service sent but never settled are kept in the finished text.

### 3.3 The two subscription routes are undocumented

They are the routes the vendors' own clients use, on the same standing as the chat routes in
`docs/claude-subscription.md`: consumer-plan, unsupported for third parties, changeable or blockable at any time.

- **Claude.** The route, headers, query and messages are Claude Code's own client
  (`src/services/voiceStreamSTT.ts` in a published copy of its source, §8); Anthropic's documentation confirms only
  that the service exists for claude.ai accounts, streams audio to its servers, supports 20 languages and does not
  count toward usage limits.
  - **The last two query parameters are what make it live** (measured 2026-11-30 with an 11-second synthetic
    recording sent at speaking speed). Without them the service sent nothing until `CloseStream` and then the whole
    transcript at once, which is what the first build did: the learner saw their words only after Stop. With them
    the first words came 1.6 s in and the transcript grew every 0.2–0.5 s. In Claude Code they sit behind a feature
    flag; here they are always sent.
  - **The host is `api.anthropic.com`.** The same route exists on `claude.ai`, whose Cloudflare zone challenges
    clients that are not browsers; Claude Code moved off it for that reason. Both hosts answered this app's client
    the same way when measured.
  - It has transcribed real speech: the learner's, in the app on Linux (2026-11-30, before the two parameters were
    added), and the synthetic recording above.
- **ChatGPT.** The request shape is Codex CLI's source. The same probe got the backend's own 401. Nothing has been
  transcribed through it.

## 4. Limits

- **Ten minutes** a recording (`dictation::MAX_SECONDS`), Claude Code's own limit. The page stops a second early
  and finishes normally; the core refuses audio past it.
- **One recording at a time.** There is one microphone. Starting a second one in the page stops the first and keeps
  its words; the core's single slot means a recording another one replaced is over.
- **No retry.** A failed upload fails the dictation and says why under the field. The words a live service already
  sent stay in the field.
- **Three seconds without audio** from the microphone ends the recording with "Nothing is coming from the
  microphone." (a webview that grants the microphone but delivers nothing).

## 5. Commands, settings and events

| | |
|---|---|
| `set_dictation({ choice })` | `{ provider, model?, language? }` or `null` for off; `settings.json` `dictation` |
| `dictation_start()` | `{ id, live, maxSeconds }`; connects a live service |
| `dictation_audio({ id, audio })` | base64 PCM; pieces in order, one call after another |
| `dictation_finish({ id })` | the finished text, empty when nothing was said |
| `dictation_cancel({ id })` | abandons it |
| event `dictation { id, text }` | a live service's whole transcript so far; empty session id |
| `list_providers()` | each entry gains `chat` and `speech: { live, defaultModel } \| null` |

Keys and sign-ins are the ones the provider already has (`secrets.rs`); a subscription token is refreshed before
the start as it is before a chat turn.

## 6. Platforms

| Platform | What the microphone needs | State |
|---|---|---|
| All | `on_permission_request` grants the page the microphone (`crates/app/src/lib.rs`). A plugin view cannot ask: it is a cross-origin frame without `allow="microphone"`. | built |
| Linux (WebKitGTK) | `enable-media-stream` set on the webview (`crates/app/src/microphone.rs`), and WebKit's GStreamer audio source on the system (PipeWire or PulseAudio plugins). | recorded and transcribed once, from `cargo run` on the development machine (2026-11-30); the Nix package's GStreamer set is untried |
| macOS | `NSMicrophoneUsageDescription` (`crates/app/Info.plist`). A hardened-runtime build would also need the `com.apple.security.device.audio-input` entitlement; the CI build is ad-hoc signed. | not run |
| iOS | `NSMicrophoneUsageDescription` (`crates/app/Info.ios.plist`) | not run |
| Android | `RECORD_AUDIO` and `MODIFY_AUDIO_SETTINGS`, added to the generated manifest by `scripts/android-permissions.sh` in CI | not run |
| Windows (WebView2) | nothing extra | not run |

The page needs `getUserMedia`, `AudioContext` and `AudioWorklet`; without them no Dictate button is shown.

## 7. Verification, and what is missing

Proven:
- `crates/providers` unit tests: every endpoint's URL and headers, the WAV file, the cut of a long recording, the
  transcript folding. Integration tests (`tests/speech.rs`) against a local websocket and a local HTTP server: both
  live protocols end to end, an upload per clip shape with its exact form fields, Z.AI's three pieces with their
  prompts, refusals at the handshake and on upload.
- `crates/harness/tests/dictation_e2e.rs`: the setting, a clip and a live recording through the harness with the
  live text arriving as events, the refusals, the ten-minute limit.
- `scripts/ui-check/run.sh dictation`: headless Chromium with its stand-in microphone records real audio through
  the worklet (6,400-byte pieces, not silence), live text lands at the caret, the finished text replaces it, a clip
  fills in at Stop, Escape restores the field, a refused start is said under it, Settings saves the choice.
- One real handshake per subscription route and Deepgram with credentials that cannot work (§3.3): TLS and the
  refusal path.

Not proven:
- **Seven of eight services have transcribed nothing real.** Only the Claude subscription has (§3.3). For the
  others no working key or sign-in has been tried: the message shapes are from documentation and, for the ChatGPT
  route, from Codex CLI's behaviour.
- **Live text has not been seen in the app.** The Claude stream's live text was measured from a test client, after
  the learner's own dictation had shown text only at Stop; the app has not been run since.
- **One webview has recorded.** WebKitGTK from a development build; WKWebView, WebView2, Android WebView and the
  Nix package have not.
- **Groq from this network.** The probe got "Access denied. Please check your network settings." from Groq before
  any key was looked at, so not even its refusal path was seen.

## 8. Sources

Read 2026-11-29.

- Claude Code voice dictation (official): https://code.claude.com/docs/en/voice-dictation
- Claude Code's voice stream client, `src/services/voiceStreamSTT.ts`, in a published copy of Claude Code's source
  (third party): https://github.com/alex000kim/claude-code/blob/main/src/services/voiceStreamSTT.ts
- An earlier reverse-engineered description of the same stream, Claude Code 2.1.72 (third party):
  https://gist.github.com/byt3bl33d3r/061dad31daa37b1d81dfa8cc67d45168
- Codex CLI's transcription request: `codex-rs/tui/src/voice.rs` at tag `rust-v0.105.0`, https://github.com/openai/codex
- Codex dictation and API keys (the route refuses them): https://github.com/openai/codex/issues/20668
- OpenRouter speech to text: https://openrouter.ai/docs/guides/overview/multimodal/stt and the live list at
  `https://openrouter.ai/api/v1/models?output_modalities=transcription`
- Venice transcription: https://github.com/veniceai/skills/blob/main/skills/venice-audio-transcription/SKILL.md
- Z.AI audio transcriptions: https://docs.z.ai/api-reference/audio/audio-transcriptions
- Free allowances (a third-party tracker, last checked by it 2026-11-08; not the vendors' pages):
  https://aifree.dev/learn/free-speech-to-text-api
- Deepgram's streaming API (messages, `KeepAlive`, `CloseStream`, the ten-second timeout):
  https://developers.deepgram.com/reference/speech-to-text/listen-streaming and
  https://developers.deepgram.com/docs/audio-keep-alive
- OpenAI's upload shape (`model` and `file` in, `text` out) is as Codex CLI calls it in the file above. Groq's
  documentation page refused the fetch; its route is taken to be the OpenAI shape it advertises.
