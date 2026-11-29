//! Dictation (docs/dictation.md): the learner speaks and the field they are
//! writing in gets the words.
//!
//! The UI records the microphone and sends the audio here in pieces (mono
//! 16-bit PCM at 16 kHz, base64); the service the learner chose in Settings
//! turns it into text (`providers::speech`). A live service's text reaches
//! the UI while they speak, as [`AgentEvent::Dictation`]; every service's
//! finished text is what [`Harness::dictation_finish`] returns.
//!
//! One dictation at a time: there is one microphone and one field in focus.
//! Starting another abandons the one before it. Nothing is stored: neither
//! the audio nor the text is written anywhere until the learner sends the
//! field it landed in.

use std::sync::Arc;

use base64::Engine;
use providers::speech::{check_language, Dictation, OnText, SAMPLE_RATE};
use providers::ProviderId;
use serde::{Deserialize, Serialize};

use crate::{lock, AgentEvent, Error, Harness};

/// The longest recording, in seconds: what Claude Code allows one dictation,
/// and a clip of it (19 MB) stays under the 25 MB the upload services take.
pub const MAX_SECONDS: usize = 600;
const MAX_BYTES: usize = MAX_SECONDS * 2 * SAMPLE_RATE as usize;

/// The learner's dictation service (Settings → Learning → Dictation). Absent
/// from the settings means dictation is off and no field shows a microphone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DictationChoice {
    pub provider: ProviderId,
    /// The service's model; `None` means its default
    /// (`ProviderId::speech`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The language spoken, as a code (`en`, `fi`); `None` leaves it to the
    /// service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// The dictation in progress.
pub(crate) struct Recording {
    id: String,
    dictation: Dictation,
    bytes: usize,
}

/// What the UI needs to run the recording it just started.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DictationStart {
    pub id: String,
    /// The text arrives while the learner speaks (`dictation` events).
    pub live: bool,
    pub max_seconds: usize,
}

impl Harness {
    /// Choose the dictation service, or turn dictation off with `None`.
    pub fn set_dictation(&self, choice: Option<DictationChoice>) -> Result<(), Error> {
        let filled =
            |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let choice = match choice {
            None => None,
            Some(choice) => {
                if choice.provider.speech().is_none() {
                    return Err(Error::Invalid(format!(
                        "{} has no speech to text",
                        choice.provider.spec().name
                    )));
                }
                let language = filled(choice.language);
                if let Some(code) = &language {
                    check_language(code)?;
                }
                Some(DictationChoice {
                    provider: choice.provider,
                    model: filled(choice.model),
                    language,
                })
            }
        };
        let mut config = lock(&self.config);
        config.settings.dictation = choice;
        config.save_settings()
    }

    /// Start a dictation with the chosen service. A live service is
    /// connected before this returns, so a missing sign-in or a refused key
    /// is reported before the learner has said anything.
    pub async fn dictation_start(&self) -> Result<DictationStart, Error> {
        let choice = lock(&self.config)
            .settings
            .dictation
            .clone()
            .ok_or_else(|| Error::Invalid("choose a dictation service in Settings".into()))?;
        let spec = choice.provider.speech().ok_or_else(|| {
            Error::Invalid(format!(
                "{} has no speech to text",
                choice.provider.spec().name
            ))
        })?;
        let credential = self.current_credential(choice.provider).await?;
        let endpoint = choice.provider.speech_endpoint(
            &credential,
            self.base_url(choice.provider).as_deref(),
            choice.model.as_deref(),
            choice.language.as_deref(),
        )?;
        let id = crate::sessions::op_id();
        // The sink, not the harness: a recording the UI never finishes must
        // not keep the harness alive.
        let sink = Arc::clone(&self.sink);
        let event_id = id.clone();
        let on_text: OnText = Arc::new(move |text: &str| {
            let sink = lock(&sink).clone();
            if let Some(sink) = sink {
                sink(
                    "",
                    AgentEvent::Dictation {
                        id: event_id.clone(),
                        text: text.to_owned(),
                    },
                );
            }
        });
        let dictation = Dictation::open(&self.client, endpoint, on_text).await?;
        *self.dictation.lock().await = Some(Recording {
            id: id.clone(),
            dictation,
            bytes: 0,
        });
        Ok(DictationStart {
            id,
            live: spec.live,
            max_seconds: MAX_SECONDS,
        })
    }

    /// The next piece of the recording: base64 of mono 16-bit little-endian
    /// PCM at 16 kHz. Pieces must arrive in order, one call after another.
    pub async fn dictation_audio(&self, id: &str, pcm_base64: &str) -> Result<(), Error> {
        let pcm = base64::engine::general_purpose::STANDARD
            .decode(pcm_base64)
            .map_err(|_| Error::Invalid("the audio is not base64".into()))?;
        if pcm.len() % 2 != 0 {
            return Err(Error::Invalid("the audio is not 16-bit samples".into()));
        }
        let mut slot = self.dictation.lock().await;
        let Some(recording) = slot.as_mut().filter(|r| r.id == id) else {
            return Err(Error::Invalid("that dictation is over".into()));
        };
        if recording.bytes + pcm.len() > MAX_BYTES {
            return Err(Error::Invalid(format!(
                "a dictation stops at {} minutes",
                MAX_SECONDS / 60
            )));
        }
        recording.bytes += pcm.len();
        if let Err(e) = recording.dictation.audio(&pcm).await {
            // The service is gone; so is the recording.
            *slot = None;
            return Err(e.into());
        }
        Ok(())
    }

    /// The learner stopped: the finished text, empty when nothing was said.
    pub async fn dictation_finish(&self, id: &str) -> Result<String, Error> {
        let recording = {
            let mut slot = self.dictation.lock().await;
            if slot.as_ref().is_none_or(|r| r.id != id) {
                return Err(Error::Invalid("that dictation is over".into()));
            }
            slot.take()
        };
        match recording {
            Some(recording) => Ok(recording.dictation.finish().await?),
            None => Ok(String::new()),
        }
    }

    /// Abandon a dictation: nothing more is sent and nothing comes back.
    pub async fn dictation_cancel(&self, id: &str) {
        let mut slot = self.dictation.lock().await;
        if slot.as_ref().is_some_and(|r| r.id == id) {
            *slot = None;
        }
    }
}
