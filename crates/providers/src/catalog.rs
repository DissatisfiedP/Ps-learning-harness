//! The providers the app can talk to and how each one is addressed.

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};

use crate::{claude_oauth, codex_oauth, workbuddy, Endpoint, ProviderError, Wire};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    Anthropic,
    ClaudeCode,
    Openai,
    OpenaiCodex,
    Openrouter,
    Deepseek,
    Zai,
    Venice,
    Workbuddy,
    /// Speech-to-text only (`crate::speech`).
    Deepgram,
    /// Speech-to-text only here: its hosted Whisper models.
    Groq,
    /// Video understanding only (`crate::video`).
    Twelvelabs,
    /// Google image search only (`research-search`, through serper.dev).
    Serper,
    /// Web and image search only (`research-search`).
    Brave,
    /// Web search only (`research-search`).
    Tavily,
}

/// How the learner connects a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialKind {
    ApiKey,
    /// ChatGPT Plus/Pro sign-in (Codex CLI OAuth, loopback redirect).
    ChatgptSubscription,
    /// Browser sign-in, or an API key from the account's key page.
    WorkbuddyAccount,
    /// Claude Pro/Max subscription sign-in (Claude Code OAuth).
    ClaudeSubscription,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Credential {
    ApiKey { key: String },
    Workbuddy(workbuddy::Session),
    ClaudeCode(claude_oauth::Session),
    Codex(codex_oauth::Session),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSpec {
    pub id: ProviderId,
    pub name: &'static str,
    /// The chat wire; `None` for a provider that serves no chat models
    /// (speech only, video only).
    #[serde(skip)]
    pub wire: Option<Wire>,
    pub default_base_url: &'static str,
    pub env_var: &'static str,
    pub credential: CredentialKind,
    pub key_url: Option<&'static str>,
}

/// Every provider serves its models from a listing endpoint; nothing is
/// hardcoded here. `crate::models` fetches the list (see `docs/models.md`).
const SPECS: [ProviderSpec; 15] = [
    ProviderSpec {
        id: ProviderId::Anthropic,
        name: "Anthropic",
        wire: Some(Wire::AnthropicMessages),
        default_base_url: "https://api.anthropic.com/v1",
        env_var: "ANTHROPIC_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://console.anthropic.com/settings/keys"),
    },
    ProviderSpec {
        id: ProviderId::ClaudeCode,
        name: "Claude (subscription)",
        wire: Some(Wire::AnthropicMessages),
        default_base_url: claude_oauth::BASE_URL,
        env_var: "ANTHROPIC_OAUTH_TOKEN",
        credential: CredentialKind::ClaudeSubscription,
        key_url: None,
    },
    ProviderSpec {
        id: ProviderId::Openai,
        name: "OpenAI",
        wire: Some(Wire::OpenaiResponses),
        default_base_url: "https://api.openai.com/v1",
        env_var: "OPENAI_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://platform.openai.com/api-keys"),
    },
    ProviderSpec {
        id: ProviderId::OpenaiCodex,
        name: "ChatGPT (Codex)",
        wire: Some(Wire::OpenaiResponses),
        default_base_url: codex_oauth::BASE_URL,
        env_var: "OPENAI_CODEX_OAUTH_TOKEN",
        credential: CredentialKind::ChatgptSubscription,
        key_url: None,
    },
    ProviderSpec {
        id: ProviderId::Openrouter,
        name: "OpenRouter",
        wire: Some(Wire::OpenaiChat),
        default_base_url: "https://openrouter.ai/api/v1",
        env_var: "OPENROUTER_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://openrouter.ai/settings/keys"),
    },
    ProviderSpec {
        id: ProviderId::Deepseek,
        name: "DeepSeek",
        wire: Some(Wire::OpenaiChat),
        default_base_url: "https://api.deepseek.com",
        env_var: "DEEPSEEK_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://platform.deepseek.com/api_keys"),
    },
    ProviderSpec {
        id: ProviderId::Zai,
        name: "Z.AI",
        wire: Some(Wire::OpenaiChat),
        default_base_url: "https://api.z.ai/api/paas/v4",
        env_var: "ZAI_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://z.ai/manage-apikey/apikey-list"),
    },
    ProviderSpec {
        id: ProviderId::Venice,
        name: "Venice",
        wire: Some(Wire::OpenaiChat),
        default_base_url: "https://api.venice.ai/api/v1",
        env_var: "VENICE_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://venice.ai/settings/api"),
    },
    ProviderSpec {
        id: ProviderId::Workbuddy,
        name: "WorkBuddy",
        wire: Some(Wire::OpenaiChat),
        default_base_url: workbuddy::HOST,
        env_var: "WORKBUDDY_API_KEY",
        credential: CredentialKind::WorkbuddyAccount,
        key_url: Some(workbuddy::KEYS_URL),
    },
    ProviderSpec {
        id: ProviderId::Deepgram,
        name: "Deepgram",
        wire: None,
        default_base_url: "https://api.deepgram.com/v1",
        env_var: "DEEPGRAM_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://console.deepgram.com/"),
    },
    ProviderSpec {
        id: ProviderId::Groq,
        name: "Groq",
        wire: None,
        default_base_url: "https://api.groq.com/openai/v1",
        env_var: "GROQ_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://console.groq.com/keys"),
    },
    ProviderSpec {
        id: ProviderId::Twelvelabs,
        name: "TwelveLabs",
        wire: None,
        default_base_url: "https://api.twelvelabs.io/v1.3",
        env_var: "TWELVELABS_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://playground.twelvelabs.io/dashboard/api-key"),
    },
    ProviderSpec {
        id: ProviderId::Serper,
        name: "Serper (Google images)",
        wire: None,
        default_base_url: "https://google.serper.dev",
        env_var: "SERPER_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://serper.dev/api-key"),
    },
    ProviderSpec {
        id: ProviderId::Brave,
        name: "Brave Search",
        wire: None,
        default_base_url: "https://api.search.brave.com",
        env_var: "BRAVE_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://brave.com/search/api/"),
    },
    ProviderSpec {
        id: ProviderId::Tavily,
        name: "Tavily Search",
        wire: None,
        default_base_url: "https://api.tavily.com",
        env_var: "TAVILY_API_KEY",
        credential: CredentialKind::ApiKey,
        key_url: Some("https://app.tavily.com/home"),
    },
];

impl ProviderId {
    pub const ALL: [ProviderId; 15] = [
        ProviderId::Anthropic,
        ProviderId::ClaudeCode,
        ProviderId::Openai,
        ProviderId::OpenaiCodex,
        ProviderId::Openrouter,
        ProviderId::Deepseek,
        ProviderId::Zai,
        ProviderId::Venice,
        ProviderId::Workbuddy,
        ProviderId::Deepgram,
        ProviderId::Groq,
        ProviderId::Twelvelabs,
        ProviderId::Serper,
        ProviderId::Brave,
        ProviderId::Tavily,
    ];

    pub fn spec(self) -> &'static ProviderSpec {
        &SPECS[self as usize]
    }

    /// This provider searches the web or images for the researcher, the
    /// live-search plugin and the image tools; its key is set in Settings →
    /// Learning, under Search.
    pub fn searches(self) -> bool {
        matches!(
            self,
            ProviderId::Serper | ProviderId::Brave | ProviderId::Tavily
        )
    }

    pub fn credential_from_env(self) -> Option<Credential> {
        let key = std::env::var(self.spec().env_var).ok()?;
        let key = key.trim().to_owned();
        if key.is_empty() {
            return None;
        }
        // ANTHROPIC_OAUTH_TOKEN / OPENAI_CODEX_OAUTH_TOKEN are subscription
        // bearers, not API keys. They have no refresh token, so give them a
        // long, non-refreshing expiry.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        if self == ProviderId::ClaudeCode {
            return Some(Credential::ClaudeCode(claude_oauth::Session {
                access_token: key,
                refresh_token: String::new(),
                expires_at: now + 30 * 24 * 3600,
                account: None,
            }));
        }
        if self == ProviderId::OpenaiCodex {
            return Some(Credential::Codex(codex_oauth::Session {
                access_token: key,
                refresh_token: String::new(),
                expires_at: now + 30 * 24 * 3600,
                account_id: None,
                account: None,
            }));
        }
        Some(Credential::ApiKey { key })
    }

    /// The base URL in use: the learner's override, else the provider's.
    pub fn base_url(self, override_url: Option<&str>) -> String {
        override_url
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or(self.spec().default_base_url)
            .trim_end_matches('/')
            .to_owned()
    }

    /// The models.dev provider key that describes this provider's models
    /// (public metadata for context window, vision, efforts). `None` when no
    /// public catalog covers it.
    pub fn catalog_key(self) -> Option<&'static str> {
        match self {
            ProviderId::Anthropic | ProviderId::ClaudeCode => Some("anthropic"),
            ProviderId::Openai | ProviderId::OpenaiCodex => Some("openai"),
            ProviderId::Openrouter => Some("openrouter"),
            ProviderId::Deepseek => Some("deepseek"),
            ProviderId::Zai => Some("zai"),
            ProviderId::Venice => Some("venice"),
            ProviderId::Workbuddy
            | ProviderId::Deepgram
            | ProviderId::Groq
            | ProviderId::Twelvelabs
            | ProviderId::Serper
            | ProviderId::Brave
            | ProviderId::Tavily => None,
        }
    }

    /// Auth headers for a keyed provider, without wire specifics (no
    /// `Accept`, no path). WorkBuddy and the Claude and ChatGPT subscriptions
    /// have their own header sets in their modules.
    pub fn auth_headers(self, credential: &Credential) -> Result<HeaderMap, ProviderError> {
        if self == ProviderId::OpenaiCodex {
            return codex_oauth::headers(credential);
        }
        let spec = self.spec();
        let Credential::ApiKey { key } = credential else {
            return Err(ProviderError::Config(format!(
                "{} needs an API key",
                spec.name
            )));
        };
        let mut headers = HeaderMap::new();
        match self {
            ProviderId::Anthropic => {
                insert(&mut headers, "x-api-key", key)?;
                insert(&mut headers, "anthropic-version", "2023-06-01")?;
            }
            ProviderId::Openrouter => {
                insert(
                    &mut headers,
                    AUTHORIZATION.as_str(),
                    &format!("Bearer {key}"),
                )?;
                insert(&mut headers, "X-Title", "P's Learning Harness")?;
            }
            // Deepgram's own scheme: `Token`, not `Bearer`.
            ProviderId::Deepgram => insert(
                &mut headers,
                AUTHORIZATION.as_str(),
                &format!("Token {key}"),
            )?,
            ProviderId::Twelvelabs | ProviderId::Serper => insert(&mut headers, "x-api-key", key)?,
            ProviderId::Brave => insert(&mut headers, "x-subscription-token", key)?,
            _ => insert(
                &mut headers,
                AUTHORIZATION.as_str(),
                &format!("Bearer {key}"),
            )?,
        }
        Ok(headers)
    }

    pub fn endpoint(
        self,
        credential: &Credential,
        base_url: Option<&str>,
        conversation_id: &str,
    ) -> Result<Endpoint, ProviderError> {
        let spec = self.spec();
        let Some(wire) = spec.wire else {
            return Err(ProviderError::Config(format!(
                "{} has no chat models",
                spec.name
            )));
        };
        let base = self.base_url(base_url);
        if self == ProviderId::Workbuddy {
            return workbuddy::endpoint(credential, &base, conversation_id);
        }
        if self == ProviderId::ClaudeCode {
            return claude_oauth::endpoint(credential, &base, conversation_id);
        }
        let mut headers = self.auth_headers(credential)?;
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let path = match wire {
            Wire::OpenaiChat => "/chat/completions",
            Wire::OpenaiResponses => "/responses",
            Wire::AnthropicMessages => "/messages",
        };
        // Venice prepends its own system prompt unless told not to; the
        // harness supplies the whole prompt.
        let extra_body = (self == ProviderId::Venice)
            .then(|| serde_json::json!({ "venice_parameters": { "include_venice_system_prompt": false } }));
        Ok(Endpoint {
            wire,
            url: format!("{base}{path}"),
            headers,
            claude_code: false,
            extra_body,
        })
    }
}

pub(crate) fn insert(
    headers: &mut HeaderMap,
    name: &str,
    value: &str,
) -> Result<(), ProviderError> {
    let name = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| ProviderError::Config(format!("invalid header name {name}")))?;
    let value = HeaderValue::from_str(value)
        .map_err(|_| ProviderError::Config("credential contains invalid characters".into()))?;
    headers.insert(name, value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_table_is_indexed_by_id() {
        for id in ProviderId::ALL {
            assert_eq!(id.spec().id, id);
        }
    }

    #[test]
    fn base_url_override_replaces_host_and_keeps_wire_path() {
        let cred = Credential::ApiKey { key: "k".into() };
        let ep = ProviderId::Openai
            .endpoint(&cred, Some("http://127.0.0.1:8080/v1/"), "c")
            .unwrap();
        assert_eq!(ep.url, "http://127.0.0.1:8080/v1/responses");
        let ep = ProviderId::Deepseek.endpoint(&cred, None, "c").unwrap();
        assert_eq!(ep.url, "https://api.deepseek.com/chat/completions");
        assert_eq!(ep.headers["authorization"], "Bearer k");
    }

    #[test]
    fn venice_is_bearer_chat_completions_without_its_system_prompt() {
        let cred = Credential::ApiKey { key: "k".into() };
        let ep = ProviderId::Venice.endpoint(&cred, None, "c").unwrap();
        assert_eq!(ep.url, "https://api.venice.ai/api/v1/chat/completions");
        assert_eq!(ep.headers["authorization"], "Bearer k");
        assert_eq!(
            ep.extra_body.unwrap()["venice_parameters"]["include_venice_system_prompt"],
            false
        );
    }

    #[test]
    fn codex_env_token_becomes_a_session() {
        std::env::set_var("OPENAI_CODEX_OAUTH_TOKEN", " tok ");
        let cred = ProviderId::OpenaiCodex.credential_from_env();
        std::env::remove_var("OPENAI_CODEX_OAUTH_TOKEN");
        let Some(Credential::Codex(s)) = cred else {
            panic!("{cred:?}")
        };
        assert_eq!(s.access_token, "tok");
        assert!(!s.can_refresh());
    }
}
