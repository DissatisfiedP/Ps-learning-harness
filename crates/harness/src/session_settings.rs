//! What one session does differently from Settings: its models, its starting
//! point and its writing instructions. Anything left out follows Settings,
//! also when Settings changes later.
//!
//! Device-local (`<config>/session-settings.json`, by session id) like the
//! settings it overrides: a model choice means nothing on a device that
//! isn't connected to its provider.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{read_json, write_json, ModelChoice, ModelRole, Roles};
use crate::{lock, Error, Harness};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionSettings {
    pub roles: Roles,
    /// `measure`, `quick` or `new`; read until the session has a goal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starting_point: Option<String>,
    /// Replaces the learner's writing instructions; empty means none here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writing_style: Option<String>,
}

/// The sessions that differ from Settings, by id.
pub(crate) struct Store {
    path: PathBuf,
    sessions: BTreeMap<String, SessionSettings>,
}

impl Store {
    /// An unreadable file is dropped with a warning: its sessions follow
    /// Settings, which is better than an app that doesn't open.
    pub fn load(config_dir: &Path) -> Self {
        let path = config_dir.join("session-settings.json");
        let sessions = read_json(&path).unwrap_or_else(|e| {
            tracing::warn!("session settings: {e}");
            BTreeMap::new()
        });
        Self { path, sessions }
    }

    pub fn get(&self, session_id: &str) -> Option<&SessionSettings> {
        self.sessions.get(session_id)
    }

    /// Settings that change nothing are removed.
    pub fn set(&mut self, session_id: &str, settings: SessionSettings) -> Result<(), Error> {
        if settings == SessionSettings::default() {
            if self.sessions.remove(session_id).is_none() {
                return Ok(());
            }
        } else {
            self.sessions.insert(session_id.to_owned(), settings);
        }
        write_json(&self.path, &self.sessions, false)
    }
}

impl Harness {
    pub fn session_settings(&self, session_id: &str) -> SessionSettings {
        lock(&self.session_settings)
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Replace a session's own settings. They apply from its next model call.
    pub async fn set_session_settings(
        &self,
        session_id: &str,
        settings: SessionSettings,
    ) -> Result<(), Error> {
        let settings = self.checked_session_settings(settings).await?;
        if !self.store.exists(session_id) {
            return Err(Error::NotFound(format!("session `{session_id}`")));
        }
        lock(&self.session_settings).set(session_id, settings)
    }

    /// The same rules as each setting has in Settings.
    pub(crate) async fn checked_session_settings(
        &self,
        mut settings: SessionSettings,
    ) -> Result<SessionSettings, Error> {
        for role in ModelRole::ALL {
            if let Some(choice) = settings.roles.get(role).cloned() {
                let choice = self.checked_choice(choice).await?;
                settings.roles.set(role, Some(choice));
            }
        }
        if let Some(point) = &settings.starting_point {
            crate::check_starting_point(point)?;
        }
        if let Some(text) = &mut settings.writing_style {
            *text = crate::checked_writing_style(text)?.to_owned();
        }
        Ok(settings)
    }

    /// The model `role` runs on in this session.
    pub(crate) fn resolve_role(
        &self,
        session_id: &str,
        role: ModelRole,
    ) -> Result<ModelChoice, Error> {
        let own = lock(&self.session_settings);
        lock(&self.config).resolve_with(own.get(session_id).map(|s| &s.roles), role)
    }

    /// Whether the model `role` runs on in this session can see images;
    /// `None` means the catalog doesn't say.
    pub(crate) fn role_vision(&self, session_id: &str, role: ModelRole) -> Option<bool> {
        self.choice_vision(&self.resolve_role(session_id, role).ok()?)
    }

    pub(crate) fn choice_vision(&self, choice: &ModelChoice) -> Option<bool> {
        self.model_info(choice.provider, &choice.model)
            .and_then(|m| m.capabilities.vision)
    }

    /// The starting point a goal takes when none is named (§3).
    pub(crate) fn default_starting_point(&self, session_id: &str) -> String {
        lock(&self.session_settings)
            .get(session_id)
            .and_then(|s| s.starting_point.clone())
            .unwrap_or_else(|| lock(&self.config).settings.starting_point.clone())
    }

    /// The learner's writing instructions for this session; empty for none.
    pub(crate) fn writing_style(&self, session_id: &str) -> String {
        lock(&self.session_settings)
            .get(session_id)
            .and_then(|s| s.writing_style.clone())
            .unwrap_or_else(|| lock(&self.config).settings.writing_style.clone())
    }
}
