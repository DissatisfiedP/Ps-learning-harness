//! The agent runtime (architecture §4.10, §4.15).
//!
//! One tutor turn: compose the system prompt for the current phase, build the
//! messages from the ops, stream one model call with the phase's tools,
//! persist every tool call before executing it, execute it, persist the
//! result, and loop (at most 12 model calls per turn). Interactive tools
//! (`question_ask`, `choice_ask`) end the turn with the call pending; the
//! learner's [`Harness::answer`] persists the result and resumes.
//!
//! Every gate is here, in code: a refused call is answered with an `is_error`
//! tool result that says why, so the model can recover. Turn state is always
//! re-derived from the op log, so a turn can resume after a restart.
//!
//! Concurrency: one `tokio::sync::Mutex` per session serializes tutor turns,
//! learner answers and job deliveries, so a job result is never interleaved
//! into a running turn. No std lock is held across an `.await`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use providers::{
    ChatRequest, Completion, ContentBlock, Message, ProviderId, Role, StopReason, StreamEvent,
    ToolCall, ToolSpec,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::events::{AgentEvent, AgentName};
use crate::extraction::Trigger;
use crate::files;
use crate::plugins::PluginContext;
use crate::prompts::{render, Composer, TemplateValues};
use crate::replay::{self, replay_state};
use crate::sessions::{
    self, op_id, ApproveOp, DebriefOp, HuntReturnOp, HuntSendOp, HuntSkipOp, HuntToggleOp,
    KnownRefutedOp, Op, PhaseOp, PlanAnswerOp, PlanEditOp, PlanRequestOp, PluginGrantOp,
    PluginOfferOp, RemovedPlugin, ToolOp, ToolResultValue,
};
use crate::state::{
    InstallOffer, Level, Phase, PlanQuestion, Section, SessionState, MEASURE_SCOPE,
};
use crate::tools::{self, opt_str, req_str, MAX_PLUGINS_PER_SECTION};
use crate::workspace;
use crate::{
    lock, now_iso, Ending, Error, Harness, Mode, ModelRole, SessionSettings, SessionSummary,
};

/// Most model calls in one agent turn.
pub(crate) const MAX_LOOP: usize = 12;
/// Context window assumed when the catalog doesn't say.
const DEFAULT_CONTEXT: usize = 100_000;

const READ_ONLY: &str =
    "this session was made before the agent runtime and is read-only; start a new session";

/// Result of executing one tool call.
pub(crate) enum Exec {
    Done {
        content: String,
        is_error: bool,
    },
    /// Interactive: the turn ends with the call pending.
    Pause,
}

pub(crate) fn done(content: impl Into<String>) -> Exec {
    Exec::Done {
        content: content.into(),
        is_error: false,
    }
}

pub(crate) fn refuse(name: &str, why: impl std::fmt::Display) -> Exec {
    Exec::Done {
        content: format!("{name} refused: {why}"),
        is_error: true,
    }
}

/// What one streamed model call produced.
pub(crate) struct Reply {
    pub completion: Completion,
    pub text: String,
    pub thinking: String,
    pub model: String,
    pub interrupted: bool,
}

pub(crate) fn tool_op(call: &ToolCall, agent: Option<&str>) -> Op {
    Op::Tool(ToolOp {
        op_id: op_id(),
        at: now_iso(),
        call_id: call.id.clone(),
        name: call.name.clone(),
        args: call.arguments.clone(),
        result: None,
        agent: agent.map(str::to_owned),
        plugin: None,
        platforms: None,
    })
}

pub(crate) fn result_op(call: &ToolCall, content: &str, is_error: bool, agent: Option<&str>) -> Op {
    Op::Tool(ToolOp {
        op_id: op_id(),
        at: now_iso(),
        call_id: call.id.clone(),
        name: call.name.clone(),
        args: Value::Null,
        result: Some(ToolResultValue {
            content: content.to_owned(),
            is_error,
        }),
        agent: agent.map(str::to_owned),
        plugin: None,
        platforms: None,
    })
}

pub(crate) fn phase_op(phase: Phase, section_id: Option<String>) -> Op {
    Op::Phase(PhaseOp {
        op_id: op_id(),
        at: now_iso(),
        phase,
        section_id,
    })
}

impl Harness {
    // ---- plumbing --------------------------------------------------------

    pub(crate) fn emit(&self, session_id: &str, event: AgentEvent) {
        let sink = lock(&self.sink).clone();
        if let Some(sink) = sink {
            sink(session_id, event);
        }
    }

    /// Append an op and tell the UI.
    pub(crate) fn append(&self, session_id: &str, op: Op) -> Result<(), Error> {
        self.store.append_op(session_id, &op)?;
        if let Ok(v) = serde_json::to_value(&op) {
            self.emit(session_id, AgentEvent::Op { op: v });
        }
        Ok(())
    }

    pub(crate) fn turn_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            lock(&self.turn_locks)
                .entry(session_id.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Ops of a writable Learn session: one the agent runtime wrote and, on
    /// mobile, not locked for a desktop-only plugin (`mobile.rs`).
    pub(crate) fn learn_ops(&self, session_id: &str) -> Result<Arc<Vec<Op>>, Error> {
        let ops = self.runtime_learn_ops(session_id)?;
        self.check_mobile_lock(&ops)?;
        Ok(ops)
    }

    /// Ops of a Learn session the agent runtime wrote (the legacy rule only).
    pub(crate) fn runtime_learn_ops(&self, session_id: &str) -> Result<Arc<Vec<Op>>, Error> {
        let parsed = self.store.parsed_ops(session_id)?;
        let mode = parsed.ops.iter().find_map(|o| match o {
            Op::Session(h) => Some(h.mode),
            _ => None,
        });
        if mode != Some(Mode::Learn) {
            return Err(Error::Invalid("this is not a Learn session".into()));
        }
        // The same rule `list` and the UI use: only a session whose second op
        // is the initial `phase` op may be written to (sessions.rs).
        if !parsed.runtime {
            return Err(Error::Invalid(READ_ONLY.into()));
        }
        Ok(parsed.ops)
    }

    /// Derived state of a session (never stored). The origin of a branching
    /// plan is named by its own id (replay can't know it).
    pub fn session_state(&self, session_id: &str) -> Result<SessionState, Error> {
        let mut state = replay_state(&self.store.ops(session_id)?);
        if let Some(b) = state.branch.as_mut().filter(|b| b.origin.is_empty()) {
            b.origin = session_id.to_owned();
        }
        if let Some(turn) = lock(&self.turns).get(session_id) {
            state.turn_running = turn.running;
            state.last_turn_error.clone_from(&turn.error);
        }
        state.install_offers = self.install_offers(&state);
        Ok(state)
    }

    /// Register a native in-tree plugin beside the shipped built-ins
    /// (`plugins::native::builtin`); tests use it for their own natives. The
    /// same consent rule applies: one that declares permissions stays
    /// disabled until the learner enables it.
    pub fn register_native_plugin(
        &self,
        plugin: Arc<dyn crate::plugins::Plugin>,
    ) -> Result<(), Error> {
        let id = plugin.manifest().id.clone();
        let needs_consent = !plugin.manifest().permissions.is_empty()
            && !lock(&self.config).settings.enabled_plugins.contains(&id);
        let mut registry = lock(&self.plugins);
        registry.register(
            plugin,
            crate::plugins::PluginSource::Builtin,
            format!("builtin-{id}"),
        );
        if needs_consent {
            registry.disable(&id);
        }
        Ok(())
    }

    /// Remove every saved credential secret (API keys, access and refresh
    /// tokens, configured or from the environment) from text that will be
    /// persisted or shown (error messages can echo request details). The rule
    /// is [`redact_secrets`]'s.
    pub(crate) fn redact(&self, text: &str) -> String {
        let env: Vec<providers::Credential> = ProviderId::ALL
            .iter()
            .filter_map(|p| p.credential_from_env())
            .collect();
        let secrets: Vec<String> = {
            let config = lock(&self.config);
            config
                .credentials
                .values()
                .chain(&env)
                .flat_map(credential_secrets)
                .map(str::to_owned)
                .collect()
        };
        redact_secrets(text, &secrets)
    }

    // ---- model calls -------------------------------------------------------

    /// Stream one model call for `role`. `stream_to` forwards text/thinking to
    /// the UI under that agent; `cancel` stops the call (partial text kept).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_role(
        &self,
        role: ModelRole,
        session_id: &str,
        cache_key: &str,
        system: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        stream_to: Option<AgentName>,
        cancel: Option<oneshot::Receiver<()>>,
    ) -> Result<Reply, Error> {
        let choice = self.resolve_role(session_id, role)?;
        let req = ChatRequest {
            model: &choice.model,
            system,
            messages,
            max_tokens: self.max_tokens(choice.provider, &choice.model),
            effort: choice.effort.as_deref(),
            tools,
            cache_key: Some(cache_key),
        };
        let mut text = String::new();
        let mut thinking = String::new();
        let started = std::time::Instant::now();
        let mut first_token: Option<std::time::Duration> = None;
        let mut on_delta = |ev: StreamEvent<'_>| {
            if first_token.is_none() {
                first_token = Some(started.elapsed());
            }
            match ev {
                StreamEvent::Text(d) => {
                    text.push_str(d);
                    if let Some(agent) = stream_to {
                        self.emit(
                            session_id,
                            AgentEvent::Text {
                                agent,
                                delta: d.to_owned(),
                            },
                        );
                    }
                }
                StreamEvent::Thinking(d) => {
                    thinking.push_str(d);
                    if let Some(agent) = stream_to {
                        self.emit(
                            session_id,
                            AgentEvent::Thinking {
                                agent,
                                delta: d.to_owned(),
                            },
                        );
                    }
                }
            }
        };
        let call = self.stream_with_refresh(choice.provider, cache_key, &req, &mut on_delta);
        let outcome = match cancel {
            Some(mut stop) => tokio::select! {
                r = call => Some(r),
                _ = &mut stop => None,
            },
            None => Some(call.await),
        };
        tracing::debug!(
            role = role.label(),
            first_token_ms = first_token.map(|d| d.as_millis() as u64),
            total_ms = started.elapsed().as_millis() as u64,
            "model call"
        );
        let model = format!("{}/{}", choice.provider.spec().name, choice.model);
        match outcome {
            Some(Ok(completion)) => {
                self.add_usage(role, &completion.usage);
                Ok(Reply {
                    completion,
                    text,
                    thinking,
                    model,
                    interrupted: false,
                })
            }
            Some(Err(e)) => Err(Error::Invalid(self.redact(&e.to_string()))),
            None => Ok(Reply {
                completion: Completion {
                    stop: StopReason::End,
                    usage: providers::Usage::default(),
                    tool_calls: Vec::new(),
                    native: Vec::new(),
                },
                text,
                thinking,
                model,
                interrupted: true,
            }),
        }
    }

    /// Context window of the model behind `role` in this session, from the
    /// cached catalog.
    pub(crate) fn context_window(&self, session_id: &str, role: ModelRole) -> usize {
        let Ok(choice) = self.resolve_role(session_id, role) else {
            return DEFAULT_CONTEXT;
        };
        self.model_info(choice.provider, &choice.model)
            .and_then(|m| m.context_window)
            .map_or(DEFAULT_CONTEXT, |c| c as usize)
    }

    // ---- composition -------------------------------------------------------

    /// Adds the learner's writing instructions (Settings → Learning, or the
    /// session's own) to a prompt whose text they read: the `writing_style`
    /// flag and its value, only when they wrote any. Read on every compose,
    /// so a change reaches each session, old ones too, on its next turn.
    pub(crate) fn apply_writing_style(
        &self,
        session_id: &str,
        flags: &mut HashSet<String>,
        values: &mut TemplateValues,
    ) {
        if let Some(style) = Composer::writing_style_value(&self.writing_style(session_id)) {
            flags.insert("writing_style".to_owned());
            values.set("writing_style", style);
        }
    }

    /// The tutor's system prompt and tool list for `phase` (normally the
    /// session's phase).
    pub(crate) fn compose_tutor(
        &self,
        session_id: &str,
        ops: &[Op],
        state: &SessionState,
        phase: Phase,
    ) -> Result<(String, Vec<ToolSpec>), Error> {
        let composer = Composer::new(&self.repo);
        let mut flags = HashSet::new();
        flags.insert("mermaid".to_owned());
        // Learning-system flags (docs/learning-system.md, "Feature flags"): each is on
        // when the data its blocks need can exist.
        flags.insert("levels".to_owned());
        flags.insert("starting_point".to_owned());
        flags.insert("plan_controls".to_owned());
        flags.insert("hunts".to_owned());
        // A hunt is live only when the planner marked it available *and* the
        // learner switched it on; replay turns a skip into off (§5).
        let hunt_active = state.hunt_active();
        if hunt_active {
            flags.insert("hunt_active".to_owned());
        }
        // A known section is greyed until a miss refutes it (§4), and only the
        // current section can be taught.
        if state
            .current_section()
            .is_some_and(|s| s.assumed_known && !state.known_refuted.contains(&s.id))
        {
            flags.insert("known_section".to_owned());
        }
        // Follow-up predictions are opt-in (§14): only a plan the learner
        // set to `deep` gets them; the default depth keeps one attempt.
        if state.predict_again() {
            flags.insert("predict_again".to_owned());
        }
        if !Composer::brief_venues(state.brief.as_ref()).is_empty() {
            flags.insert("field_guide".to_owned());
        }
        if state.calibration.is_some() {
            flags.insert("calibration".to_owned());
        }
        // A branched session teaches one track of a split plan (§4.26).
        if state.branch.is_some() {
            flags.insert("branch".to_owned());
        }
        // The Anthropic wire can return reply text written before a tool call
        // as unreadable reasoning; there the tutor gets a verbatim channel.
        let message_send = self
            .resolve_role(session_id, ModelRole::Tutor)
            .is_ok_and(|c| c.provider.spec().wire == Some(providers::Wire::AnthropicMessages));
        if message_send {
            flags.insert("message_send".to_owned());
        }
        // With a TwelveLabs key set, the researcher can have a video watched
        // for what it shows (`video.rs`), and the tutor is told so in every
        // phase. The tutor itself may only while it measures: the part of a
        // session, with planning, where the topic is still being worked out.
        let video_key = self.video_on();
        if video_key {
            flags.insert("video".to_owned());
        }
        let video = phase == Phase::Measure && video_key;
        let workspace = lock(&self.workspaces).get(session_id).is_some();
        if workspace {
            flags.insert("workspace".to_owned());
        }
        // A drawing question needs a pad on this screen and a model that
        // can see (`Harness::draw_available`). The prompt block and the
        // schema fields come from this one value, so they cannot disagree.
        let draw =
            matches!(phase, Phase::Measure | Phase::Teach) && self.draw_available(session_id);
        if draw {
            flags.insert("draw".to_owned());
        }
        // A picture from the web needs only the model that can see, to
        // choose it; the learner needs no pad to look at one.
        let images =
            matches!(phase, Phase::Measure | Phase::Teach) && self.images_available(session_id);
        if images {
            flags.insert("images".to_owned());
        }
        // What this device lacks (docs/sync-build.md, "Sessions on mobile"):
        // desktop-only plugins the session used, and a folder attached on
        // another device. Their lines go under the pinned state.
        let (notes, unavailable) = self.device_notes(ops, state, workspace);
        let mut notes = notes;
        // Plugins wanted here that this device can't run yet: the learner is
        // asked to install or allow them (`install_offers`), or already said no.
        for offer in self.install_offers(state) {
            notes.push(if offer.action == "enable" {
                format!(
                    "`{}` is built in but off on this device until the learner allows it; they have been asked. Work without it until you are told it is active.",
                    offer.plugin
                )
            } else {
                format!(
                    "`{}` isn't installed on this device; the learner has been asked to install it. Work without it until you are told it is active.",
                    offer.plugin
                )
            });
        }
        if let Some(scope) = state.plugin_scope() {
            for offer in &state.offers {
                if offer.declined && offer.section_id == scope {
                    notes.push(format!(
                        "The learner turned `{}` down. Don't ask for it again here.",
                        offer.plugin
                    ));
                }
            }
        }
        let mut session_state =
            Composer::session_state_with(state, Some(&self.default_starting_point(session_id)));
        if !notes.is_empty() {
            session_state.push_str("\n## This device\n");
            for note in notes {
                session_state.push_str("- ");
                session_state.push_str(&note);
                session_state.push('\n');
            }
        }
        let mut base = TemplateValues::new();
        base.set("session_state", session_state);
        base.set(
            "workspace_name",
            state
                .workspace
                .clone()
                .unwrap_or_else(|| "workspace".into()),
        );
        self.apply_writing_style(session_id, &mut flags, &mut base);
        let active: Vec<String> = state
            .active_plugins
            .iter()
            .filter(|p| !unavailable.contains(p))
            .cloned()
            .collect();
        let (fragments, plugin_tools) = {
            let registry = self.plugin_registry();
            (
                registry.fragments(&active, "tutor"),
                registry.tool_specs(&active, "tutor"),
            )
        };
        let mut values = TemplateValues::new();
        values.set("active_plugins", "");
        // The hunt fragment (§5): `teach.md` renders it inside
        // `{{#hunt_active}}`, so its own placeholder is resolved here and the
        // value is empty whenever the flag drops the block.
        values.set("hunt.state", state.hunt_state());
        values.set(
            "hunt",
            if hunt_active {
                let mut hunt_values = TemplateValues::new();
                hunt_values.set("hunt.state", state.hunt_state());
                render(
                    &composer.load("tutor/hunt.md")?,
                    &hunt_values,
                    &HashSet::new(),
                )?
            } else {
                String::new()
            },
        );
        set_section_level_values(&mut values, None);
        let (file, label) = match phase {
            Phase::Measure => {
                // The tutor can only ask for a plugin it knows is installed;
                // the brief names plugins late, and only for some strands.
                let catalog = self.plugin_registry().available();
                values.set(
                    "plugin_catalog",
                    composer.plugin_catalog(&state.platform, &catalog),
                );
                values.set("active_plugins", fragments);
                ("tutor/phases/measure.md", "measure")
            }
            Phase::Teach | Phase::Close => {
                let section = state.current_section().or_else(|| {
                    // In Close, the last section frames the prompt.
                    let plan = state.plan.as_ref()?;
                    let last = state.completed_sections.last()?;
                    plan.sections.iter().find(|s| &s.id == last)
                });
                let carry = carry_over(ops);
                set_section_level_values(&mut values, section);
                match section {
                    Some(s) => {
                        values.set("section.title", s.title.clone());
                        values.set("section.id", s.id.clone());
                        values.set("section.nodes", section_nodes(state, &s.node_ids));
                        values.set("section.recheck", recheck_status(state, s));
                        values.set("section.style", s.style.clone());
                        values.set("section.exit", s.exit.clone());
                        values.set("section.notes", non_empty(&s.notes, "(none)"));
                        values.set(
                            "mode",
                            composer.load(&format!("tutor/modes/{}.md", s.mode.as_str()))?,
                        );
                    }
                    None => {
                        for k in [
                            "section.title",
                            "section.id",
                            "section.nodes",
                            "section.style",
                            "section.exit",
                            "section.notes",
                        ] {
                            values.set(k, "(none)");
                        }
                        values.set("mode", "");
                    }
                }
                values.set("section.carryOver", non_empty(&carry, "(none)"));
                values.set("active_plugins", fragments);
                (
                    "tutor/phases/teach.md",
                    if phase == Phase::Close {
                        "close"
                    } else {
                        "teach"
                    },
                )
            }
            Phase::Plan | Phase::AwaitApproval => {
                return Err(Error::Invalid(
                    "the tutor has no turn while the plan is being made".into(),
                ))
            }
        };
        let mut system = composer.compose_tutor(file, label, &base, &values, &flags)?;
        system.push_str(&self.library_prompt(ops, "tutor")?);
        let options = tools::TutorOptions {
            workspace,
            draw,
            images,
            drawing_owed: drawing_owed(ops),
        };
        let mut tools = tools::tutor_tools(phase, options);
        if message_send {
            tools.push(tools::message_send());
        }
        if video {
            tools.push(tools::video_watch(true));
        }
        if matches!(phase, Phase::Measure | Phase::Teach) {
            tools.extend(plugin_tools);
        }
        Ok((system, tools))
    }

    /// The `## Learner state` block for the tutor and planner: the graph's
    /// topic tree, the nodes matching the goal and the brief's strands, and
    /// the learner model's held, due and misconceived nodes (`graph::read`).
    /// Empty (rendered "no graph yet") when the graph is empty; an unreadable
    /// graph or outcomes log is logged and read as empty, never a failed turn.
    pub(crate) fn learner_state(&self, state: &SessionState) -> String {
        let map = match crate::knowledge::load(&self.repo) {
            Ok(map) => map,
            Err(e) => {
                tracing::warn!("learner state: the graph couldn't be read: {e}");
                return String::new();
            }
        };
        let model = crate::learner::load_with(&self.repo, &map).unwrap_or_else(|e| {
            tracing::warn!("learner state: the outcomes couldn't be read: {e}");
            crate::learner::LearnerModel::default()
        });
        let memory = crate::graph::read::Memory {
            model: &model,
            now: chrono::Utc::now(),
        };
        crate::graph::read::learner_state(&map, memory, state.goal.as_ref(), state.brief.as_ref())
    }

    pub(crate) fn compose_planner(
        &self,
        session_id: &str,
        state: &SessionState,
    ) -> Result<String, Error> {
        let composer = Composer::new(&self.repo);
        let mut flags = HashSet::new();
        flags.insert("levels".to_owned());
        flags.insert("starting_point".to_owned());
        flags.insert("plan_controls".to_owned());
        flags.insert("hunts".to_owned());
        // The planner is told a hunt can be offered; it is never told one is
        // live for teaching, but the keys exist so no prompt fails to render.
        let hunt_active = state.hunt_active();
        if hunt_active {
            flags.insert("hunt_active".to_owned());
        }
        if !Composer::brief_venues(state.brief.as_ref()).is_empty() {
            flags.insert("field_guide".to_owned());
        }
        if state.calibration.is_some() {
            flags.insert("calibration".to_owned());
        }
        // In a session of a split plan the planner changes only its track
        // (architecture §4.26).
        if state.branch.is_some() {
            flags.insert("branch".to_owned());
        }
        // With a TwelveLabs key set, the planner may have a video watched
        // (`jobs.rs::planner_run` gives it the tool on the same condition).
        if self.video_on() {
            flags.insert("video".to_owned());
        }
        let mut values = TemplateValues::new();
        values.set(
            "session_state",
            Composer::session_state_with(state, Some(&self.default_starting_point(session_id))),
        );
        self.apply_writing_style(session_id, &mut flags, &mut values);
        values.set("hunt.state", state.hunt_state());
        values.set(
            "hunt",
            if hunt_active {
                let mut hunt_values = TemplateValues::new();
                hunt_values.set("hunt.state", state.hunt_state());
                render(
                    &composer.load("tutor/hunt.md")?,
                    &hunt_values,
                    &HashSet::new(),
                )?
            } else {
                String::new()
            },
        );
        // The planner has no current section; the keys exist so a prompt may
        // mention them without failing to render.
        set_section_level_values(&mut values, None);
        let catalog = self.plugin_registry().available();
        values.set(
            "plugin_catalog",
            composer.plugin_catalog(&state.platform, &catalog),
        );
        let goal = state.goal.as_ref();
        let exam = goal
            .and_then(|g| g.get("purpose"))
            .and_then(Value::as_str)
            .filter(|p| *p == "exam");
        if exam.is_some() {
            let exam_rec = goal.and_then(|g| g.get("exam"));
            values.set(
                "exam",
                exam_rec
                    .and_then(|e| e.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("the learner's exam"),
            );
            let days = exam_rec
                .and_then(|e| e.get("date"))
                .and_then(Value::as_str)
                .and_then(days_until);
            values.set(
                "days_left",
                days.map_or_else(|| "unknown".to_owned(), |d| d.to_string()),
            );
            // One sitting a day, as the exam mix counts them (exam.rs `mix`).
            values.set(
                "sittings_left",
                days.map_or_else(
                    || "unknown".to_owned(),
                    |d| format!("{} (one a day)", d.max(0)),
                ),
            );
        }
        composer.compose_planner(&values, exam, &flags)
    }

    // ---- the tutor turn ----------------------------------------------------

    /// One tutor turn, with events. The caller holds the session's turn lock.
    pub(crate) async fn tutor_turn(self: &Arc<Self>, session_id: &str) -> Result<(), Error> {
        self.emit(
            session_id,
            AgentEvent::TurnStart {
                agent: AgentName::Tutor,
            },
        );
        let started = std::time::Instant::now();
        *lock(&self.turns).entry(session_id.to_owned()).or_default() = crate::TurnStatus {
            running: true,
            error: None,
        };
        let result = self.tutor_loop(session_id).await;
        let error = result.as_ref().err().map(|e| self.redact(&e.to_string()));
        *lock(&self.turns).entry(session_id.to_owned()).or_default() = crate::TurnStatus {
            running: false,
            error: error.clone(),
        };
        // Sessions run over days and practice happens between sittings, so
        // the graph keeps up during the session, not only at its end.
        self.spawn_graph_after(session_id, Trigger::Turn);
        tracing::debug!(
            session = session_id,
            ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "tutor turn"
        );
        self.emit(
            session_id,
            AgentEvent::TurnEnd {
                agent: AgentName::Tutor,
                error,
            },
        );
        result
    }

    async fn tutor_loop(self: &Arc<Self>, session_id: &str) -> Result<(), Error> {
        self.deliver_queued(session_id)?;
        self.image_turn_start(session_id);
        self.grant_ready_plugins(session_id)?;
        let start_phase = replay_state(&self.store.ops(session_id)?).phase;
        if !is_tutor_phase(start_phase) {
            return Ok(());
        }
        let mut handed_off = false;
        let mut compacted = false;
        let mut narration_refusals = 0;
        for _ in 0..MAX_LOOP {
            let ops = self.store.ops(session_id)?;
            let mut state = replay_state(&ops);
            if state.pending_call.is_some() || state.ended {
                break;
            }
            // After probe_done the phase is Plan; the tutor gets one last call
            // (with its previous phase's prompt) to tell the learner.
            let handoff = !is_tutor_phase(state.phase);
            if handoff && handed_off {
                break;
            }
            let prompt_phase = if handoff { start_phase } else { state.phase };
            state.learner_state = self.learner_state(&state);
            let (system, tools) = self.compose_tutor(session_id, &ops, &state, prompt_phase)?;
            let mut messages = replay::conversation_with(
                &ops,
                Some(&self.repo),
                self.role_vision(session_id, ModelRole::Tutor) != Some(false),
                true,
                &state.completed_sections,
                Some(&self.image_candidates),
            );
            ensure_user_last(&mut messages);

            // Compact once the conversation itself (not the system prompt,
            // which compaction can't shrink) passes a fifth of the window:
            // a lesson needs its recent turns, not a long verbatim history.
            let window = self.context_window(session_id, ModelRole::Tutor);
            if !compacted && replay::estimate_tokens("", &messages) > window / 5 {
                compacted = true;
                if self.compact(session_id, &ops, window).await? {
                    continue;
                }
            }
            // Appends below must not copy the shared log for a snapshot this
            // loop no longer reads (sessions.rs, `Store::ops`).
            drop(ops);

            let (stop_tx, stop_rx) = oneshot::channel();
            lock(&self.running).insert(session_id.to_owned(), stop_tx);
            let reply = self
                .call_role(
                    ModelRole::Tutor,
                    session_id,
                    session_id,
                    &system,
                    &messages,
                    &tools,
                    Some(AgentName::Tutor),
                    Some(stop_rx),
                )
                .await;
            lock(&self.running).remove(session_id);
            let reply = reply?;
            // A plugin call records the plugin and where it runs, so a device
            // without it can apply the mobile rule (mobile.rs).
            let stamps: Vec<_> = {
                let ops = self.store.ops(session_id)?;
                (reply.completion.tool_calls.iter())
                    .map(|c| self.plugin_stamp(&ops, &c.name))
                    .collect()
            };
            self.persist_reply(session_id, &reply)?;
            if reply.interrupted {
                break;
            }
            let calls = reply.completion.tool_calls.clone();
            if calls.is_empty() || reply.completion.stop == StopReason::Refusal {
                break;
            }
            if handoff {
                handed_off = true;
                for c in &calls {
                    self.append(session_id, tool_op(c, None))?;
                    let msg = "not run: the plan phase has started; tell the learner in one line and end your turn";
                    self.append(session_id, result_op(c, msg, true, None))?;
                }
                continue;
            }
            let mobile = self.is_mobile();
            let mut paused = false;
            let mut prose_hidden = hides_prose(&reply, &tools);
            for (call, stamp) in calls.iter().zip(stamps) {
                let mut op = tool_op(call, None);
                // On mobile: the desktop-only plugin this call goes to.
                let desktop_only = stamp
                    .as_ref()
                    .filter(|(_, p)| {
                        mobile && p.as_deref().is_some_and(crate::mobile::desktop_only)
                    })
                    .map(|(plugin, _)| plugin.clone());
                if let (Op::Tool(t), Some((plugin, platforms))) = (&mut op, stamp) {
                    t.plugin = Some(plugin);
                    t.platforms = platforms;
                }
                self.append(session_id, op)?;
                if paused {
                    let msg = "not run: wait for the learner's answer to your question first (one question per turn); call it again then if you still need it";
                    self.append(session_id, result_op(call, msg, true, None))?;
                    continue;
                }
                // Refused here, and the turn goes on: the recorded call locks
                // the session on this device once the turn ends (unless the
                // learner already chose "Continue here anyway" for it).
                if let Some(plugin) = desktop_only {
                    let msg = format!(
                        "{} refused: `{plugin}` only runs on desktop; teach without it",
                        call.name
                    );
                    self.append(session_id, result_op(call, &msg, true, None))?;
                    continue;
                }
                if prose_hidden
                    && narration_refusals < MAX_NARRATION_REFUSALS
                    && matches!(call.name.as_str(), "question_ask" | "choice_ask")
                {
                    narration_refusals += 1;
                    self.append(session_id, result_op(call, NARRATION_REFUSAL, true, None))?;
                    continue;
                }
                let started = std::time::Instant::now();
                let exec = self.execute_tutor_tool(session_id, call, &tools).await?;
                tracing::debug!(tool = %call.name, ms = started.elapsed().as_millis() as u64, "tool");
                match exec {
                    Exec::Pause => paused = true,
                    Exec::Done { content, is_error } => {
                        if call.name == replay::MESSAGE_SEND && !is_error {
                            prose_hidden = false;
                        }
                        self.append(session_id, result_op(call, &content, is_error, None))?;
                    }
                }
            }
            if paused {
                break;
            }
            if !is_tutor_phase(replay_state(&self.store.ops(session_id)?).phase) && handed_off {
                break;
            }
        }
        Ok(())
    }

    /// Persist a model reply as an assistant message (text, thinking, native
    /// blocks). Skipped when the reply is completely empty.
    fn persist_reply(&self, session_id: &str, reply: &Reply) -> Result<(), Error> {
        let has_calls = !reply.completion.tool_calls.is_empty();
        if reply.text.is_empty()
            && reply.thinking.is_empty()
            && reply.completion.native.is_empty()
            && !has_calls
            && !reply.interrupted
        {
            return Ok(());
        }
        let mut m = sessions::new_message(Role::Assistant, reply.text.clone());
        m.thinking.clone_from(&reply.thinking);
        m.native = capped_native(&reply.completion.native, session_id);
        m.model = Some(reply.model.clone());
        m.ending = if reply.interrupted {
            Some(Ending::Interrupted)
        } else {
            match reply.completion.stop {
                StopReason::MaxTokens => Some(Ending::MaxTokens),
                StopReason::Refusal => Some(Ending::Refusal),
                StopReason::End | StopReason::ToolUse => None,
            }
        };
        self.append(session_id, Op::Message(m))
    }

    /// Compaction turn (architecture §4.15): the tutor's role writes notes
    /// that replace the older turns. Returns whether a compaction was written.
    pub(crate) async fn compact(
        self: &Arc<Self>,
        session_id: &str,
        ops: &[Op],
        window: usize,
    ) -> Result<bool, Error> {
        // Keep a quarter of the trigger verbatim after the cut.
        let Some(cut) = replay::compaction_cut(ops, window / 20) else {
            return Ok(false);
        };
        let (previous, tail) = replay::after_cut(ops);
        let first = ops.len() - tail.len();
        if cut < first {
            return Ok(false);
        }
        let mut values = TemplateValues::new();
        values.set("turns_to_summarize", replay::transcript(&ops[first..=cut]));
        values.set("previous_summary", previous.unwrap_or("(none)"));
        let system = Composer::new(&self.repo).compose_compaction(&values, &HashSet::new())?;
        let messages = [Message::text(Role::User, "Write the notes now.")];
        let reply = self
            .call_role(
                ModelRole::Tutor,
                session_id,
                session_id,
                &system,
                &messages,
                &[],
                None,
                None,
            )
            .await?;
        if reply.text.trim().is_empty() {
            return Ok(false);
        }
        let covered = &ops[cut];
        self.append(
            session_id,
            Op::Compaction(sessions::CompactionOp {
                op_id: op_id(),
                at: now_iso(),
                summary: reply.text,
                cut_at: covered.at().to_owned(),
                cut_op_id: covered.op_id().to_owned(),
            }),
        )?;
        Ok(true)
    }

    // ---- tool execution (tutor) -------------------------------------------

    async fn execute_tutor_tool(
        self: &Arc<Self>,
        session_id: &str,
        call: &ToolCall,
        offered: &[ToolSpec],
    ) -> Result<Exec, Error> {
        let name = call.name.as_str();
        let args = &call.arguments;
        if !offered.iter().any(|t| t.name == name) {
            // A folder attached on another device isn't one here: say that,
            // not "wrong phase" (docs/sync-build.md, "Sessions on mobile").
            if name == "workspace_write" && lock(&self.workspaces).get(session_id).is_none() {
                return Ok(refuse(name, "no workspace is attached to this session"));
            }
            let state = self.session_state(session_id)?;
            return Ok(refuse(
                name,
                format!(
                    "`{name}` isn't available in the {} phase",
                    state.phase.label()
                ),
            ));
        }
        if let Value::String(raw) = args {
            return Ok(refuse(
                name,
                format!(
                    "the arguments were not valid JSON ({}); send one JSON object, with backslashes in paths doubled (`C:\\\\Users\\\\…`) or written as forward slashes",
                    clip(raw, 200)
                ),
            ));
        }
        if !args.is_object() {
            return Ok(refuse(name, "the arguments must be a JSON object"));
        }
        let ops = self.store.ops(session_id)?;
        let state = replay_state(&ops);
        match name {
            "question_ask" => match self
                .question_view_ok(&ops, &state, args)
                .and_then(|()| self.probe_node_ok(&state, args))
            {
                Ok(()) => match gate_question(&ops, &state, args, offers_draw(offered)) {
                    Exec::Pause => self.question_final(&ops, call, args).await,
                    refused => Ok(refused),
                },
                Err(e) => Ok(refuse("question_ask", e)),
            },
            "choice_ask" => Ok(gate_choice(args)),
            "goal_set" => self.goal_set(session_id, &state, args),
            "verdict_record" => self.verdict_record(session_id, &ops, args),
            "probe_done" => self.probe_done(session_id, &ops, &state, args),
            "research_request" => self.research_request(session_id, args),
            crate::images::SEARCH_TOOL => Ok(self.image_search(session_id, args).await),
            crate::images::SHOW_TOOL => {
                let shower = crate::images::Shower {
                    coach: false,
                    draw: offers_draw(offered),
                };
                Ok(self.image_show(session_id, args, shower))
            }
            "video_watch" => self.video_request(session_id, args),
            "plan_change_request" => self.plan_change_request(session_id, args),
            "plugin_request" => self.plugin_request(session_id, &state, args),
            "plugin_search" => Ok(match req_str(args, "query") {
                Ok(query) => done(self.plugin_search(query)),
                Err(e) => refuse(name, e),
            }),
            "section_done" => self.section_done(session_id, &state, args),
            "hunt_send" => self.hunt_send(session_id, &state, call, args),
            "debrief_record" => self.debrief_record(session_id, &ops, args),
            "frontier_park" => self.frontier_park(session_id, &state, args),
            "preference_add" => self.preference_add(session_id, &state, args),
            replay::MESSAGE_SEND => {
                let message = opt_str(args, "message").map(str::trim).unwrap_or("");
                if message.is_empty() {
                    return Ok(refuse(name, "`message` is empty"));
                }
                if let Some(why) = final_copy_refusal(&ops, call) {
                    return Ok(refuse(name, why));
                }
                let mut m = sessions::new_message(Role::Assistant, message.to_owned());
                m.tag = Some(replay::SENT_TAG.into());
                self.append(session_id, Op::Message(m))?;
                Ok(done("Shown to the learner."))
            }
            "session_end" => {
                if state.phase != Phase::Close {
                    self.append(session_id, phase_op(Phase::Close, None))?;
                }
                // The rest of the teaching goes into the graph. It never
                // delivers anything into the conversation and never wakes
                // the tutor.
                self.spawn_graph_after(session_id, Trigger::Close);
                // A branch hands off: the merge it feeds is created once its
                // last input ends (architecture §4.26).
                let handoff = self.end_branch(session_id, &state);
                // The transcript is complete: push it in the background (the
                // graph job's own ops go out with the next trigger).
                self.sync_in_background();
                Ok(done(format!("Session ended.{handoff}")))
            }
            "file_find" | "file_read" => Ok(self.file_tool(session_id, &state, name, args).await),
            "library_list" | "library_search" | "library_read" => {
                Ok(self.library_tool(name, args).await)
            }
            "graph_search" | "graph_read" => {
                Ok(match crate::graph::read::run(&self.repo, name, args) {
                    Ok(text) => done(text),
                    Err(why) => refuse(name, why),
                })
            }
            "workspace_write" => self.workspace_write(session_id, &state, args),
            _ => Ok(self.plugin_call(session_id, &state, name, args).await),
        }
    }

    /// A standing instruction from the learner: appended to the goal's
    /// `preferences` as a new goal record (replay keeps the latest), so the
    /// pinned session state carries it into every later turn and plan.
    fn preference_add(
        &self,
        session_id: &str,
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "preference_add";
        let instruction = match req_str(args, "instruction") {
            Ok(i) if !i.trim().is_empty() => i.trim().to_owned(),
            _ => return Ok(refuse(name, "`instruction` is required")),
        };
        let Some(mut goal) = state.goal.clone() else {
            return Ok(refuse(
                name,
                "there is no goal yet: put it in goal_set's `preferences`",
            ));
        };
        let Some(obj) = goal.as_object_mut() else {
            return Ok(refuse(name, "the goal record is not an object"));
        };
        let mut list: Vec<String> = obj
            .get("preferences")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let replaced = opt_str(args, "replaces")
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .is_some_and(|r| {
                let before = list.len();
                list.retain(|p| p != r);
                list.len() != before
            });
        if list.iter().any(|p| p == &instruction) {
            return Ok(done("Already recorded."));
        }
        list.push(instruction);
        obj.insert("preferences".into(), json!(list));
        self.append(session_id, Op::Goal(sessions::record(goal)))?;
        Ok(done(if replaced {
            "Recorded; the old preference was replaced. Follow it from now on."
        } else {
            "Recorded. Follow it from now on."
        }))
    }

    fn goal_set(
        self: &Arc<Self>,
        session_id: &str,
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "goal_set";
        let goal = match req_str(args, "goal") {
            Ok(g) => g.to_owned(),
            Err(e) => return Ok(refuse(name, e)),
        };
        let purpose = match opt_str(args, "purpose") {
            Some(p @ ("curiosity" | "project" | "work" | "exam" | "course")) => p,
            _ => {
                return Ok(refuse(
                    name,
                    "`purpose` must be curiosity, project, work, exam or course",
                ))
            }
        };
        if let Some(depth) = opt_str(args, "depth") {
            if !matches!(depth, "pass" | "solid" | "deep") {
                return Ok(refuse(name, "`depth` must be pass, solid or deep"));
            }
        }
        if let Some(explore) = opt_str(args, "explore") {
            if !matches!(explore, "off" | "suggest" | "on") {
                return Ok(refuse(name, "`explore` must be off, suggest or on"));
            }
        }
        if let Some(point) = opt_str(args, "startingPoint") {
            if !matches!(point, "measure" | "quick" | "new") {
                return Ok(refuse(
                    name,
                    "`startingPoint` must be measure, quick or new",
                ));
            }
        }
        // The exam plan counts its days from this date (planner/exam.md,
        // exam.rs): "in a few days" would read as no date at all.
        if purpose == "exam" {
            let date = args
                .pointer("/exam/date")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|d| !d.is_empty());
            let now = chrono::Utc::now();
            if date.is_some_and(|d| crate::exam::days_left(d, now).is_none()) {
                return Ok(refuse(
                    name,
                    format!(
                        "`exam.date` must be a date, YYYY-MM-DD (today is {}): work it out from what the learner said, ask them when it is unclear, or leave it out if they don't know",
                        now.date_naive()
                    ),
                ));
            }
        }

        // Normalise the record so replay and the gates read one shape: the
        // depth default, explore off (always for course and exam goals), and
        // the learner's saved starting point when the model didn't name one.
        let settled = matches!(purpose, "course" | "exam");
        let explore = if settled {
            "off"
        } else {
            opt_str(args, "explore").unwrap_or("off")
        };
        let explore_forced = settled && opt_str(args, "explore").is_some_and(|e| e != "off");
        let depth = opt_str(args, "depth").unwrap_or("solid");
        let saved = self.default_starting_point(session_id);
        let point = opt_str(args, "startingPoint").unwrap_or(match saved.as_str() {
            p @ ("measure" | "quick" | "new") => p,
            _ => "measure",
        });
        let mut record = args.clone();
        if let Some(obj) = record.as_object_mut() {
            obj.insert("depth".into(), json!(depth));
            obj.insert("explore".into(), json!(explore));
            obj.insert("startingPoint".into(), json!(point));
        }
        let note = if explore_forced {
            "\nNote: explore stays off for course and exam goals."
        } else {
            ""
        };

        let first = state.goal.is_none();
        self.append(session_id, Op::Goal(sessions::record(record.clone())))?;
        if first {
            let job_args = json!({
                "kind": "scope",
                "question": goal,
                "context": record.to_string(),
            });
            self.spawn_job(session_id, "research", job_args, &format!("scope: {goal}"))?;
            if state.title.is_none() {
                self.spawn_title(session_id, record);
            }
            Ok(done(format!(
                "Goal recorded. The scope research is running in the background; its brief will arrive as a message. Start probing now.{note}"
            )))
        } else {
            Ok(done(format!("Goal updated.{note}")))
        }
    }

    fn verdict_record(&self, session_id: &str, ops: &[Op], args: &Value) -> Result<Exec, Error> {
        let name = "verdict_record";
        let qid = match req_str(args, "questionId") {
            Ok(q) => q,
            Err(e) => return Ok(refuse(name, e)),
        };
        let verdict = match opt_str(args, "verdict") {
            Some(v @ ("correct" | "partial" | "wrong")) => v,
            _ => return Ok(refuse(name, "`verdict` must be correct, partial or wrong")),
        };
        let misconception = match args.get("misconception") {
            None | Some(Value::Null) => None,
            Some(Value::String(m)) if verdict == "correct" && !m.trim().is_empty() => {
                return Ok(refuse(
                    name,
                    "a correct answer carries no `misconception`; leave it out",
                ))
            }
            Some(Value::String(m))
                if m.chars().count() > crate::learner::MAX_MISCONCEPTION_CHARS =>
            {
                return Ok(refuse(
                    name,
                    format!(
                        "`misconception` is a short note: at most {} characters",
                        crate::learner::MAX_MISCONCEPTION_CHARS
                    ),
                ))
            }
            Some(Value::String(m)) => Some(m.trim()).filter(|m| !m.is_empty()),
            Some(_) => return Ok(refuse(name, "`misconception` must be a string")),
        };
        let question = ops.iter().find_map(|o| match o {
            Op::Tool(t) if t.call_id == qid && t.result.is_none() && t.name == "question_ask" => {
                Some(t.args.clone())
            }
            _ => None,
        });
        let Some(question) = question else {
            return Ok(refuse(name, format!("no question with questionId `{qid}`")));
        };
        let answered = ops.iter().any(|o| {
            matches!(o, Op::Tool(t) if t.call_id == qid && t.result.as_ref().is_some_and(|r| !r.is_error))
        });
        if !answered {
            return Ok(refuse(name, "that question hasn't been answered yet"));
        }
        let format = question.get("format").and_then(Value::as_str);
        if matches!(format, Some("choice" | "multi")) {
            return Ok(refuse(
                name,
                "choice and multi questions are graded by the app",
            ));
        }
        let Some(parsed) = crate::learner::Verdict::parse(verdict) else {
            return Ok(refuse(name, "`verdict` must be correct, partial or wrong"));
        };
        let mut grade = crate::learner::Grade::committed(parsed);
        grade.misconception = misconception;
        if format == Some("draw") {
            if answered_dont_know(ops, qid) {
                return Ok(refuse(
                    name,
                    "the learner chose \"I don't know\": there is no drawing to grade, and that answer is already recorded",
                ));
            }
            match self.drawing_score(session_id, &question, args, parsed) {
                Ok(score) => {
                    grade.grader = crate::learner::Grader::Vision;
                    grade.score = Some(score);
                }
                Err(why) => return Ok(refuse(name, why)),
            }
        } else if args.get("criteria").is_some_and(|c| !c.is_null()) {
            return Ok(refuse(
                name,
                "only a drawing question is graded by criteria: leave `criteria` out",
            ));
        }
        // A known section's check was missed: code records it here (§4). The
        // section un-greys and falls back to the normal per-node gate; the
        // tutor teaches it on the spot, so there is no planner job and no
        // phase change. (A miss graded by code is recorded in `answer`.)
        if verdict != "correct" {
            self.refute_known_section(session_id, ops, qid, &question)?;
        }
        // Evidence for the learner model (§4.8). An "I don't know" was
        // recorded when it was sent. A regrade appends a second outcome for
        // the same question; the log's reader keeps the latest, as the gates
        // do (`replay::record_verdict`).
        if !answered_dont_know(ops, qid) {
            self.record_outcome(session_id, ops, qid, grade)?;
        }
        Ok(done("Verdict recorded."))
    }

    /// The gates on a drawing question's verdict
    /// (`docs/learning-system.md` §16) and the score its marks give. The
    /// rubric is the one committed in the `question_ask` call, never one the
    /// verdict call brings; the marks must cover exactly its criteria, and
    /// the verdict must be the one they give ([`crate::drawing::grade`]).
    fn drawing_score(
        &self,
        session_id: &str,
        question: &Value,
        args: &Value,
        verdict: crate::learner::Verdict,
    ) -> Result<u8, String> {
        if self.role_vision(session_id, ModelRole::Tutor) == Some(false) {
            return Err(
                "this model can't see the drawing, so it can't grade it. Tell the learner that the Tutor model has to be one that reads images, and record no verdict until it is"
                    .into(),
            );
        }
        let rubric = crate::drawing::rubric_from(question)?;
        let (_, score) = crate::drawing::grade(args, &rubric, verdict)?;
        Ok(score)
    }

    /// Append the learner-model outcome a graded question gives
    /// (`learner::question_outcome`): nothing for a question that measures no
    /// graph node. An unreadable graph loses only this outcome, logged.
    fn record_outcome(
        &self,
        session_id: &str,
        ops: &[Op],
        question_id: &str,
        grade: crate::learner::Grade<'_>,
    ) -> Result<(), Error> {
        let map = match crate::knowledge::load(&self.repo) {
            Ok(map) => map,
            Err(e) => {
                tracing::warn!(
                    "outcome for {question_id} not recorded: the graph couldn't be read: {e}"
                );
                return Ok(());
            }
        };
        let outcome = crate::learner::question_outcome(session_id, ops, question_id, grade, &map);
        if let Some(outcome) = outcome {
            crate::learner::append_outcome(&self.repo, &outcome)?;
        }
        Ok(())
    }

    /// Append `knownRefuted` when the missed question `question_id` lands on
    /// the current, assumed-known, not-yet-refuted section (§4). The caller
    /// has established the miss: the tutor's verdict, or the app's own
    /// grading of a choice answer or an "I don't know". Only a `check`
    /// question counts: a prediction is not the section's exit evidence.
    fn refute_known_section(
        &self,
        session_id: &str,
        ops: &[Op],
        question_id: &str,
        question: &Value,
    ) -> Result<(), Error> {
        if question.get("role").and_then(Value::as_str) != Some("check") {
            return Ok(());
        }
        let state = replay_state(ops);
        let Some(section) = state.current_section() else {
            return Ok(());
        };
        if !section.assumed_known || state.known_refuted.contains(&section.id) {
            return Ok(());
        }
        let node = question.get("nodeId").and_then(Value::as_str).unwrap_or("");
        if !section.node_ids.iter().any(|n| n == node) {
            return Ok(());
        }
        self.append(
            session_id,
            Op::KnownRefuted(KnownRefutedOp {
                op_id: op_id(),
                at: now_iso(),
                section_id: section.id.clone(),
                question_id: question_id.to_owned(),
            }),
        )
    }

    fn probe_done(
        self: &Arc<Self>,
        session_id: &str,
        ops: &[Op],
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "probe_done";
        if state.pending_call.is_some() {
            return Ok(refuse(name, "a question is still open"));
        }
        if state.brief.is_none() {
            return Ok(refuse(
                name,
                "the scope brief hasn't arrived. Keep probing other strands, or say in one line that you're waiting and end your turn; the brief's arrival will wake you",
            ));
        }
        let Some(strands) = args.get("strands").and_then(Value::as_array) else {
            return Ok(refuse(name, "`strands` must be an array"));
        };
        // Starting point decides how many questions the probe could have
        // asked (§3); the strand records must match it.
        let starting_point = state.starting_point();
        let asked = probe_questions(ops);
        if starting_point == "quick" && asked > QUICK_PROBE_QUESTIONS {
            return Ok(refuse(name, "quick check: at most five probe questions"));
        }
        if starting_point == "new" && asked > 0 {
            return Ok(refuse(
                name,
                "the learner starts new: no probe questions were asked, so there is nothing to bracket",
            ));
        }
        for (i, strand) in strands.iter().enumerate() {
            let label = strand
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("strand {}", i + 1));
            let confidence = strand.get("confidence").and_then(Value::as_str);
            let reason = strand.get("reason").and_then(Value::as_str);
            if let Some(reason) = reason {
                if !matches!(reason, "new" | "skipped") {
                    return Ok(refuse(
                        name,
                        format!("strand `{label}`: `reason` must be new or skipped"),
                    ));
                }
                if confidence != Some("unprobed") {
                    return Ok(refuse(
                        name,
                        format!(
                            "strand `{label}`: `reason` only goes with `confidence: \"unprobed\"`"
                        ),
                    ));
                }
            }
            if starting_point == "new" && (confidence != Some("unprobed") || reason != Some("new"))
            {
                return Ok(refuse(
                    name,
                    format!(
                        "the learner starts new: every strand needs `confidence: \"unprobed\"` and `reason: \"new\"`; strand `{label}` doesn't"
                    ),
                ));
            }
        }
        self.append(session_id, Op::Probe(sessions::record(args.clone())))?;
        self.append(session_id, phase_op(Phase::Plan, None))?;
        self.append(
            session_id,
            Op::PlanRequest(PlanRequestOp {
                op_id: op_id(),
                at: now_iso(),
                from: "probe".into(),
                reason: Some("initial".into()),
                evidence: None,
                learner_words: None,
            }),
        )?;
        self.spawn_job(
            session_id,
            "plan",
            json!({ "request": INITIAL_PLAN_REQUEST }),
            "Building the plan",
        )?;
        Ok(done("Accepted. The planner is building the plan from this conversation. Tell the learner in one line, then end your turn."))
    }

    pub(crate) fn research_request(
        self: &Arc<Self>,
        session_id: &str,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "research_request";
        let kind = match opt_str(args, "kind") {
            Some(k @ ("verify" | "scope" | "source")) => k,
            _ => return Ok(refuse(name, "`kind` must be verify, scope or source")),
        };
        let question = match req_str(args, "question") {
            Ok(q) => q,
            Err(e) => return Ok(refuse(name, e)),
        };
        if kind == "source" && opt_str(args, "path").is_none() {
            return Ok(refuse(name, "kind source needs `path`"));
        }
        let job = self.spawn_job(
            session_id,
            "research",
            args.clone(),
            &format!("{kind}: {question}"),
        )?;
        Ok(done(format!(
            "Research started (job {job}). The brief will arrive as a message; keep going meanwhile."
        )))
    }

    /// The tutor's `video_watch`: checked here, run as a background job
    /// whose notes arrive as a message (`jobs.rs`, kind `video`).
    fn video_request(self: &Arc<Self>, session_id: &str, args: &Value) -> Result<Exec, Error> {
        let name = "video_watch";
        if !self.video_on() {
            return Ok(refuse(
                name,
                "video analysis is off: no TwelveLabs key is set in Settings → Video",
            ));
        }
        let question = match crate::video::check(args, &self.web) {
            Ok(question) => question,
            Err(e) => return Ok(refuse(name, e)),
        };
        let job = self.spawn_job(session_id, "video", args.clone(), &clip(&question, 160))?;
        Ok(done(format!(
            "The video is being fetched and watched (job {job}); that takes minutes. The notes will arrive as a `[video notes]` message; keep going meanwhile."
        )))
    }

    fn plan_change_request(
        self: &Arc<Self>,
        session_id: &str,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "plan_change_request";
        let reason = match opt_str(args, "reason") {
            Some(r @ ("learner" | "missing-foundation" | "ahead" | "detour" | "probe-wrong")) => r,
            _ => {
                return Ok(refuse(
                    name,
                    "`reason` must be learner, missing-foundation, ahead, detour or probe-wrong",
                ))
            }
        };
        let evidence = match req_str(args, "evidence") {
            Ok(e) => e,
            Err(e) => return Ok(refuse(name, e)),
        };
        let words = opt_str(args, "learnerWords");
        self.append(
            session_id,
            Op::PlanRequest(PlanRequestOp {
                op_id: op_id(),
                at: now_iso(),
                from: "tutor".into(),
                reason: Some(reason.to_owned()),
                evidence: Some(evidence.to_owned()),
                learner_words: words.map(str::to_owned),
            }),
        )?;
        let mut request = format!(
            "Change request from the tutor (plan_change_request).\nreason: {reason}\nevidence: {evidence}\n"
        );
        if let Some(w) = words {
            request.push_str(&format!("learner's words: \"{w}\"\n"));
        }
        request.push_str("Check the evidence against the conversation, then answer with plan_keep or a revised plan_write.");
        self.spawn_job(
            session_id,
            "plan",
            json!({ "request": request }),
            &format!("Plan change: {reason}"),
        )?;
        Ok(done("Sent to the planner. Its answer will arrive as a message. Tell the learner in one line that the plan is being checked, then end your turn."))
    }

    fn plugin_request(
        &self,
        session_id: &str,
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "plugin_request";
        let plugin = match req_str(args, "plugin") {
            Ok(p) => p,
            Err(e) => return Ok(refuse(name, e)),
        };
        let Some(scope) = state.plugin_scope().map(str::to_owned) else {
            return Ok(refuse(name, "no section is being taught"));
        };
        let here = if scope == MEASURE_SCOPE {
            "while measuring"
        } else {
            "in this section"
        };
        let wanted = wanted_plugins(state, &scope);
        // Active ones, and the ones the learner is still deciding about.
        let taken = state.active_plugins.len()
            + wanted
                .iter()
                .filter(|w| {
                    !state.active_plugins.iter().any(|p| p == w.plugin)
                        && !state.declined(&scope, w.plugin)
                })
                .count();
        let limit = || {
            refuse(
                name,
                format!("there are already {MAX_PLUGINS_PER_SECTION} plugins {here} (the limit)"),
            )
        };
        if !self.plugin_registry().grantable(plugin) {
            // In a registry and not installed here, or built in and waiting
            // for consent: the learner decides.
            let Some(action) = self.offer_action(plugin) else {
                return Ok(refuse(
                    name,
                    format!(
                        "`{plugin}` is unknown or not available on {}",
                        state.platform
                    ),
                ));
            };
            let (lacks, verb) = if action == "enable" {
                ("needs the learner's permission on this device", "allow")
            } else {
                ("isn't installed here", "install")
            };
            if state.declined(&scope, plugin) {
                return Ok(refuse(
                    name,
                    format!("the learner chose not to {verb} `{plugin}`; go on without it"),
                ));
            }
            if wanted.iter().any(|w| w.plugin == plugin) {
                return Ok(done(format!(
                    "`{plugin}` {lacks} and the learner has already been asked to {verb} it. Go on without it until you are told it is active."
                )));
            }
            if taken >= MAX_PLUGINS_PER_SECTION {
                return Ok(limit());
            }
            self.append(
                session_id,
                Op::PluginOffer(PluginOfferOp {
                    op_id: op_id(),
                    at: now_iso(),
                    section_id: scope,
                    plugin: plugin.to_owned(),
                    state: "offered".into(),
                    reason: opt_str(args, "reason")
                        .map(str::trim)
                        .filter(|r| !r.is_empty())
                        .map(str::to_owned),
                }),
            )?;
            return Ok(done(format!(
                "`{plugin}` {lacks}. The learner is being asked to {verb} it now. Tell them in one line what it is for, then end your turn: their decision arrives as a message."
            )));
        }
        if state.active_plugins.iter().any(|p| p == plugin) {
            return Ok(done(format!("`{plugin}` is already active {here}.")));
        }
        if taken >= MAX_PLUGINS_PER_SECTION {
            return Ok(limit());
        }
        self.append(
            session_id,
            Op::PluginGrant(PluginGrantOp {
                op_id: op_id(),
                at: now_iso(),
                section_id: scope,
                plugin: plugin.to_owned(),
                by: "request".into(),
            }),
        )?;
        Ok(done(format!(
            "Granted: `{plugin}` is active from your next step."
        )))
    }

    /// What this device should ask the learner for where the session is now
    /// (`SessionState::install_offers`): plugins wanted there and not
    /// declined that it can't run yet but could (`Harness::offer_action`): a
    /// registry plugin to install, or a built-in to allow.
    pub(crate) fn install_offers(&self, state: &SessionState) -> Vec<InstallOffer> {
        let Some(scope) = state.plugin_scope().filter(|_| !state.ended) else {
            return Vec::new();
        };
        let missing: Vec<Wanted> = {
            let registry = lock(&self.plugins);
            wanted_plugins(state, scope)
                .into_iter()
                .filter(|w| !state.declined(scope, w.plugin) && !registry.grantable(w.plugin))
                .collect()
        };
        missing
            .into_iter()
            .filter_map(|w| {
                Some(InstallOffer {
                    action: self.offer_action(w.plugin)?.to_owned(),
                    section_id: scope.to_owned(),
                    plugin: w.plugin.to_owned(),
                    by: w.by.to_owned(),
                    reason: w.reason.map(str::to_owned),
                })
            })
            .collect()
    }

    /// Grants the plugins wanted where the session is now that this device
    /// can run but that aren't active yet: a plan plugin installed after the
    /// approval (or approved on a device that lacked it), or one the learner
    /// installed from the tutor's offer. Returns the ones granted.
    pub(crate) fn grant_ready_plugins(&self, session_id: &str) -> Result<Vec<String>, Error> {
        let state = replay_state(&self.store.ops(session_id)?);
        let Some(scope) = state.plugin_scope().filter(|_| !state.ended) else {
            return Ok(Vec::new());
        };
        let mut active = state.active_plugins.len();
        let mut granted = Vec::new();
        for w in wanted_plugins(&state, scope) {
            if state.active_plugins.iter().any(|p| p == w.plugin)
                || active >= MAX_PLUGINS_PER_SECTION
                || !self.plugin_registry().grantable(w.plugin)
            {
                continue;
            }
            self.append(
                session_id,
                Op::PluginGrant(PluginGrantOp {
                    op_id: op_id(),
                    at: now_iso(),
                    section_id: scope.to_owned(),
                    plugin: w.plugin.to_owned(),
                    by: if w.by == "plan" { "plan" } else { "request" }.into(),
                }),
            )?;
            active += 1;
            granted.push(w.plugin.to_owned());
        }
        Ok(granted)
    }

    /// The learner's decision on an install offer: they installed the
    /// plugin, or turned the offer down. Waits for a running turn, records
    /// the decision and, when the tutor can take a turn, tells it. With a
    /// question open the tutor isn't interrupted: its next prompt has the
    /// plugin's tools, or the note that the learner said no.
    pub async fn resolve_install_offer(
        self: &Arc<Self>,
        session_id: &str,
        plugin: &str,
        installed: bool,
    ) -> Result<(), Error> {
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let state = replay_state(&self.learn_ops(session_id)?);
        let Some(scope) = state.plugin_scope().filter(|_| !state.ended) else {
            return Err(Error::Invalid(
                "no plugin is being offered in this session right now".into(),
            ));
        };
        if !wanted_plugins(&state, scope)
            .iter()
            .any(|w| w.plugin == plugin)
        {
            return Err(Error::Invalid(format!(
                "`{plugin}` isn't being offered here"
            )));
        }
        let builtin = lock(&self.plugins).is_builtin(plugin);
        let notice = if installed {
            if !self.plugin_registry().grantable(plugin) {
                return Err(Error::Invalid(format!(
                    "`{plugin}` isn't {} on this device",
                    if builtin { "turned on" } else { "installed" }
                )));
            }
            if state.active_plugins.iter().any(|p| p == plugin) {
                return Ok(());
            }
            if !self
                .grant_ready_plugins(session_id)?
                .iter()
                .any(|p| p == plugin)
            {
                return Err(Error::Invalid(format!(
                    "`{plugin}` is ready, but {MAX_PLUGINS_PER_SECTION} plugins are already in use here"
                )));
            }
            format!(
                "[plan update] The learner {} `{plugin}`. It is active from your next step.",
                if builtin { "allowed" } else { "installed" }
            )
        } else {
            if state.declined(scope, plugin) {
                return Ok(());
            }
            self.append(
                session_id,
                Op::PluginOffer(PluginOfferOp {
                    op_id: op_id(),
                    at: now_iso(),
                    section_id: scope.to_owned(),
                    plugin: plugin.to_owned(),
                    state: "declined".into(),
                    reason: None,
                }),
            )?;
            format!(
                "[plan update] The learner chose not to {} `{plugin}`. Go on without it.",
                if builtin { "allow" } else { "install" }
            )
        };
        if state.pending_call.is_some() {
            return Ok(());
        }
        let mut m = sessions::new_message(Role::User, notice);
        m.tag = Some("plan-notice".into());
        self.append(session_id, Op::Message(m))?;
        self.tutor_turn(session_id).await
    }

    fn section_done(
        &self,
        session_id: &str,
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "section_done";
        let Some(section) = state.current_section().cloned() else {
            return Ok(refuse(name, "no section is being taught"));
        };
        if opt_str(args, "sectionId") != Some(section.id.as_str()) {
            return Ok(refuse(
                name,
                format!("the current section is `{}`", section.id),
            ));
        }
        if req_str(args, "evidence").is_err() {
            return Ok(refuse(name, "missing `evidence`"));
        }
        // A known section closes on one passing check at its target level,
        // until a miss refutes it (§4) — then every node needs one again.
        if let Err(why) = close_problems(state, &section) {
            return Ok(refuse(name, why));
        }
        // In a branched session only its own track is taught here (§4.26).
        let next = state
            .own_sections()
            .into_iter()
            .find(|s| s.id != section.id && !state.completed_sections.contains(&s.id));
        match next {
            Some(n) => {
                self.append(session_id, phase_op(Phase::Teach, Some(n.id.clone())))?;
                Ok(done(format!(
                    "Section closed. Next section: {} (`{}`); its mode, notes and plugins are now in your instructions.",
                    n.title, n.id
                )))
            }
            None => {
                self.append(session_id, phase_op(Phase::Close, None))?;
                match state.feeds() {
                    Some(merge) => Ok(done(format!(
                        "That was the last section of this branch's track. Write the hand-off close (what this branch established, what the merge will re-check), then call session_end; \"{}\" continues in its own session once every branch feeding it has ended.",
                        merge.title
                    ))),
                    None => Ok(done(
                        "That was the last section. Write the close, then call session_end.",
                    )),
                }
            }
        }
    }

    // ---- hunts (§5) ---------------------------------------------------------

    /// The tutor's `hunt_send` (§5): the learner goes and finds things out
    /// before this section is taught. Refused unless the planner marked the
    /// section's hunt available, the learner switched it on (replay carries
    /// their toggle), it wasn't skipped, and nothing has been sent yet.
    fn hunt_send(
        &self,
        session_id: &str,
        state: &SessionState,
        call: &ToolCall,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "hunt_send";
        let Some(section) = state.current_section() else {
            return Ok(refuse(name, "no section is being taught"));
        };
        if opt_str(args, "sectionId") != Some(section.id.as_str()) {
            return Ok(refuse(
                name,
                format!("the current section is `{}`", section.id),
            ));
        }
        let Some(hunt) = &section.hunt else {
            return Ok(refuse(
                name,
                format!(
                    "section `{}` has no hunt: the planner didn't mark one available",
                    section.id
                ),
            ));
        };
        if !hunt.available {
            return Ok(refuse(
                name,
                format!("section `{}` has no hunt available", section.id),
            ));
        }
        if state
            .hunt
            .as_ref()
            .is_some_and(|h| h.state == "skipped" && h.section_id == section.id)
        {
            return Ok(refuse(
                name,
                "the learner skipped this section's hunt: teach the section normally",
            ));
        }
        if !hunt.enabled {
            return Ok(refuse(
                name,
                "only the learner can enable a hunt: this section's hunt isn't switched on",
            ));
        }
        if state
            .hunt
            .as_ref()
            .is_some_and(|h| h.section_id == section.id)
        {
            let hunt_id = state
                .hunt
                .as_ref()
                .map(|h| h.hunt_id.as_str())
                .unwrap_or("");
            return Ok(refuse(
                name,
                format!(
                    "this section's hunt is already sent (`{hunt_id}`); the debrief is the next step, not a second hunt"
                ),
            ));
        }
        let question = match req_str(args, "question") {
            Ok(q) => q.trim().to_owned(),
            Err(e) => return Ok(refuse(name, e)),
        };
        let Some(look_at) = args.get("lookAt").and_then(Value::as_array) else {
            return Ok(refuse(name, "`lookAt` must list where to look"));
        };
        if look_at.is_empty() {
            return Ok(refuse(name, "`lookAt` must list at least one place"));
        }
        for (i, entry) in look_at.iter().enumerate() {
            let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
            if !HUNT_KINDS.contains(&kind) {
                return Ok(refuse(
                    name,
                    format!(
                        "lookAt[{i}].kind `{kind}` must be one of {}",
                        HUNT_KINDS.join(", ")
                    ),
                ));
            }
            if opt_str(entry, "why").is_none() {
                return Ok(refuse(
                    name,
                    format!("lookAt[{i}] needs a `why`: one line on what to look for there"),
                ));
            }
        }
        let bring_back: Vec<String> = args
            .get("bringBack")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if bring_back.is_empty() {
            return Ok(refuse(name, "`bringBack` must say what to come back with"));
        }
        self.append(
            session_id,
            Op::HuntSend(HuntSendOp {
                op_id: op_id(),
                at: now_iso(),
                hunt_id: call.id.clone(),
                section_id: section.id.clone(),
                question,
                look_at: Value::Array(look_at.clone()),
                bring_back,
            }),
        )?;
        Ok(done(
            "Hunt sent: the learner has the card. End your turn; they come back whenever they like, and you debrief what they found before teaching.",
        ))
    }

    /// The debrief (§5): every claim sorted. Refused until the learner has
    /// returned from that hunt, and refused a second time for the same hunt.
    fn debrief_record(&self, session_id: &str, ops: &[Op], args: &Value) -> Result<Exec, Error> {
        let name = "debrief_record";
        let hunt_id = match req_str(args, "huntId") {
            Ok(h) => h.to_owned(),
            Err(e) => return Ok(refuse(name, e)),
        };
        let sent = ops
            .iter()
            .any(|o| matches!(o, Op::HuntSend(h) if h.hunt_id == hunt_id));
        if !sent {
            return Ok(refuse(name, format!("no hunt with huntId `{hunt_id}`")));
        }
        let returned = ops
            .iter()
            .any(|o| matches!(o, Op::HuntReturn(r) if r.hunt_id == hunt_id));
        if !returned {
            let skipped = ops
                .iter()
                .any(|o| matches!(o, Op::HuntSkip(k) if k.hunt_id == hunt_id));
            if skipped {
                return Ok(refuse(
                    name,
                    "the learner skipped this hunt; there is nothing to debrief, teach the section normally",
                ));
            }
            return Ok(refuse(
                name,
                format!(
                    "hunt `{hunt_id}` hasn't come back yet: debrief what the learner brought back, once they return"
                ),
            ));
        }
        if ops
            .iter()
            .any(|o| matches!(o, Op::Debrief(d) if d.hunt_id == hunt_id))
        {
            return Ok(refuse(name, "that hunt is already debriefed"));
        }
        let Some(claims) = args.get("claims").and_then(Value::as_array) else {
            return Ok(refuse(
                name,
                "`claims` must list what the learner brought back",
            ));
        };
        if claims.is_empty() {
            return Ok(refuse(name, "`claims` must list at least one claim"));
        }
        for (i, claim) in claims.iter().enumerate() {
            if opt_str(claim, "claim").is_none() {
                return Ok(refuse(name, format!("claims[{i}] needs `claim`")));
            }
            let verdict = claim.get("verdict").and_then(Value::as_str).unwrap_or("");
            if !DEBRIEF_VERDICTS.contains(&verdict) {
                return Ok(refuse(
                    name,
                    format!(
                        "claims[{i}].verdict `{verdict}` must be one of {}",
                        DEBRIEF_VERDICTS.join(", ")
                    ),
                ));
            }
        }
        let count = claims.len();
        self.append(
            session_id,
            Op::Debrief(DebriefOp {
                op_id: op_id(),
                at: now_iso(),
                hunt_id,
                claims: Value::Array(claims.clone()),
            }),
        )?;
        Ok(done(format!(
            "Debrief recorded ({count} claims). Teaching this section can start; the hunt's findings are reference points, never evidence."
        )))
    }

    /// `frontier_park` (§5): an off-route topic goes to `frontier.jsonl`, not
    /// to the session's plan, so the learner can start a session from it.
    fn frontier_park(
        &self,
        session_id: &str,
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "frontier_park";
        let topic = match req_str(args, "topic") {
            Ok(t) => t.trim().to_owned(),
            Err(e) => return Ok(refuse(name, e)),
        };
        let why = opt_str(args, "why").unwrap_or("").trim().to_owned();
        let hunt_id = state
            .hunt
            .as_ref()
            .map(|h| h.hunt_id.as_str())
            .filter(|id| !id.is_empty());
        match crate::frontier::append(&self.repo, session_id, hunt_id, &topic, &why) {
            Ok(_) => Ok(done(format!(
                "Parked on the frontier: {topic}. The learner can start a session from it later."
            ))),
            Err(e) => Ok(refuse(
                name,
                format!("could not save the frontier item: {e}"),
            )),
        }
    }

    /// The last gates of a `question_ask` that is otherwise in order. Its
    /// text must be final copy ([`final_copy_refusal`]). And when it carries
    /// a `check` script, the script must reproduce the committed `answer`
    /// before the learner sees the question, as the coach's problems are
    /// checked (architecture §4.11 step 7): a wrong key grades a right
    /// answer wrong. A device that can't run the script asks anyway.
    async fn question_final(
        &self,
        ops: &[Op],
        call: &ToolCall,
        args: &Value,
    ) -> Result<Exec, Error> {
        use crate::practice::answer::{check_answer, Check};
        let name = "question_ask";
        if let Some(why) = final_copy_refusal(ops, call) {
            return Ok(refuse(name, why));
        }
        let mut problems = Vec::new();
        let script = crate::practice::commit::check_script(args, &mut problems);
        if let Some(problem) = problems.first() {
            return Ok(refuse(name, problem));
        }
        let Some(script) = script else {
            return Ok(Exec::Pause);
        };
        let answer = opt_str(args, "answer").unwrap_or("").to_owned();
        let committed = answer.clone();
        let result = tokio::task::spawn_blocking(move || check_answer(&script, &committed))
            .await
            .map_err(|e| Error::Invalid(format!("internal error ({e})")))?;
        Ok(match result {
            Check::Passed | Check::Skipped(_) => Exec::Pause,
            Check::Mismatch { script } => refuse(
                name,
                format!(
                    "your check script printed `{script}` but your committed `answer` is `{}`. One of them is wrong. Fix the case, the answer or the script and ask again; the learner has seen nothing.",
                    clip(&answer, 200)
                ),
            ),
            Check::ScriptFailed(why) => refuse(
                name,
                format!(
                    "your check script failed ({why}). Fix it, or leave `check` out; the learner has seen nothing."
                ),
            ),
        })
    }

    /// A probe's `nodeId` names a node the learner's graph holds (its graded
    /// answer is evidence on that node, §4.8). Teach questions name plan
    /// nodes and are checked by [`gate_question`].
    fn probe_node_ok(&self, state: &SessionState, args: &Value) -> Result<(), String> {
        if state.phase != Phase::Measure {
            return Ok(());
        }
        let Some(id) = args.get("nodeId") else {
            return Ok(());
        };
        let Some(id) = id.as_str().map(str::trim).filter(|i| !i.is_empty()) else {
            return Err("`nodeId` must be a graph node id".into());
        };
        let map = crate::knowledge::load(&self.repo)
            .map_err(|e| format!("the knowledge graph couldn't be read: {e}"))?;
        match map.node(id) {
            Some(n) if !map.is_tombstoned(&n.id) => Ok(()),
            _ => Err(format!(
                "the graph has no node `{id}`; find its id with graph_search, or leave `nodeId` out"
            )),
        }
    }

    /// Answer-mode gate: the referenced artifact must exist, belong to an
    /// installed, enabled plugin that is active in the current section and
    /// whose view declares `answer = true`, and carry a `target` that stays
    /// in the call op.
    fn question_view_ok(
        &self,
        ops: &[Op],
        state: &SessionState,
        args: &Value,
    ) -> Result<(), String> {
        let Some(view) = args.get("view") else {
            return Ok(());
        };
        let Some(view) = view.as_object() else {
            return Err("`view` must be an object".into());
        };
        let Some(artifact_id) = view.get("artifactId").and_then(Value::as_str) else {
            return Err("view.artifactId is required".into());
        };
        if view
            .get("task")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err("view.task is required".into());
        }
        if !view.get("target").is_some_and(Value::is_object) {
            return Err("view.target must be an object".into());
        }
        let artifact = ops.iter().find_map(|o| match o {
            Op::Artifact(a) if a.artifact_id == artifact_id => Some(a),
            _ => None,
        });
        let Some(artifact) = artifact else {
            return Err(format!("no artifact `{artifact_id}` in this session"));
        };
        // An image the core showed has no plugin and no view.
        if artifact.plugin_id == crate::artifacts::CORE {
            return Err(format!(
                "`{artifact_id}` is an image, not an interactive figure, and can't take an answer; ask about it without the view"
            ));
        }
        let registry = self.plugin_registry();
        let Some(plugin) = registry.by_id(&artifact.plugin_id) else {
            return Err(format!(
                "the plugin that made `{artifact_id}` isn't installed"
            ));
        };
        if !registry.is_enabled(&artifact.plugin_id) {
            return Err(format!(
                "the plugin that made `{artifact_id}` is disabled; ask without the view"
            ));
        }
        // A desktop-only plugin installed on a phone still doesn't run there,
        // so its figure stays the fallback and can't take an answer.
        if !registry.is_on_platform(&artifact.plugin_id) {
            return Err(format!(
                "the plugin that made `{artifact_id}` doesn't run on this device; ask without the view"
            ));
        }
        if !state.active_plugins.contains(&artifact.plugin_id) {
            return Err(format!(
                "the plugin that made `{artifact_id}` isn't active in this section; ask without the view"
            ));
        }
        if !plugin.manifest().view.first().is_some_and(|v| v.answer) {
            return Err("that artifact's view can't be an answer surface".into());
        }
        // One view serves all of a plugin's figures; a static one never
        // opens it, so it could show a question nobody can answer.
        if crate::artifacts::is_static(&artifact.data) {
            return Err(format!(
                "`{artifact_id}` is a static figure and can't take an answer; ask about it without the view"
            ));
        }
        Ok(())
    }

    /// Grade a view submission through the plugin's `grade_artifact` (for a
    /// Luau package, its `grade(answer, target)`), with the artifact's
    /// committed tool input. Runs off the async runtime: a native grader may
    /// run the learner's program. The plugin never records a verdict; the
    /// tutor still calls `verdict_record` with the `questionId`.
    async fn grade_view_answer(
        &self,
        session_id: &str,
        question_id: &str,
        view: &Value,
        payload: &Value,
    ) -> Result<Value, Error> {
        let artifact_id = view
            .get("artifactId")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Invalid("the question has no artifact".into()))?;
        let ops = self.store.ops(session_id)?;
        let artifact = ops
            .iter()
            .find_map(|o| match o {
                Op::Artifact(a) if a.artifact_id == artifact_id => Some(a.clone()),
                _ => None,
            })
            .ok_or_else(|| Error::Invalid("that artifact no longer exists".into()))?;
        let plugin = match self.enabled_plugin(&artifact.plugin_id) {
            Ok(plugin) => plugin,
            Err(Error::NotFound(_)) => {
                return Err(Error::Invalid(
                    "the plugin that made this view isn't installed".into(),
                ))
            }
            Err(_) => {
                return Err(Error::Invalid(
                    "the plugin that made this view is disabled; enable it in Settings → Plugins to submit this answer".into(),
                ))
            }
        };
        let answer = payload.get("answer").cloned().unwrap_or(Value::Null);
        let target = view.get("target").cloned().unwrap_or(Value::Null);
        let grade = {
            let (answer, target, id) = (answer.clone(), target, artifact_id.to_owned());
            tokio::task::spawn_blocking(move || {
                plugin.grade_artifact(&answer, &target, &id, &artifact.input)
            })
            .await
            .map_err(|e| Error::Invalid(format!("the plugin couldn't grade the answer: {e}")))?
            .map_err(|e| Error::Invalid(format!("the plugin couldn't grade the answer: {e}")))?
        };
        Ok(json!({
            "questionId": question_id,
            "artifactId": artifact_id,
            "answer": answer,
            "view": grade,
        }))
    }

    /// Read roots for this session: home, the attached workspace, and every
    /// path a learner attachment granted.
    fn file_roots(&self, session_id: &str, state: &SessionState) -> Vec<std::path::PathBuf> {
        let mut roots = Vec::new();
        if let Some(home) = files::home_dir() {
            roots.push(home);
        }
        if let Some(ws) = lock(&self.workspaces).get(session_id) {
            roots.push(ws);
        }
        for path in &state.file_grants {
            roots.push(std::path::PathBuf::from(path));
        }
        roots
    }

    pub(crate) async fn file_tool(
        &self,
        session_id: &str,
        state: &SessionState,
        name: &str,
        args: &Value,
    ) -> Exec {
        let roots = self.file_roots(session_id, state);
        if roots.is_empty() {
            return refuse(name, "no home directory on this device");
        }
        let args = args.clone();
        let tool = name.to_owned();
        let workspace = lock(&self.workspaces).get(session_id);
        let result = tokio::task::spawn_blocking(move || match tool.as_str() {
            "file_find" => match req_str(&args, "pattern") {
                Ok(p) => {
                    files::file_find_roots(&roots, workspace.as_deref(), p).map(|text| (text, None))
                }
                Err(e) => Err(e),
            },
            _ => match req_str(&args, "path") {
                Ok(p) => {
                    let lines = opt_str(&args, "lines");
                    // A relative path names a workspace file first (the
                    // paths workspace_write takes), then one under home.
                    let relative = !p.trim().starts_with('~') && !Path::new(p.trim()).is_absolute();
                    let in_workspace = workspace.as_deref().filter(|ws| {
                        relative && workspace::resolve(ws, p).is_ok_and(|f| f.is_file())
                    });
                    let (out, full) = match in_workspace {
                        Some(ws) => (files::file_read(ws, p, lines)?, files::resolve(ws, p)),
                        None => (
                            files::file_read_roots(&roots, p, lines)?,
                            files::resolve_roots(&roots, p),
                        ),
                    };
                    // Remember the hash of the workspace file the agent
                    // actually saw, keyed by its workspace-relative path, so
                    // workspace_write can tell learner edits from its own.
                    let seen = workspace.as_deref().zip(full.ok()).and_then(|(ws, full)| {
                        Some((
                            workspace::relative(ws, &full)?,
                            workspace::file_hash(&full)?,
                        ))
                    });
                    Ok((out, seen))
                }
                Err(e) => Err(e),
            },
        })
        .await;
        match result {
            Ok(Ok((text, seen))) => {
                if let Some((path, hash)) = seen {
                    lock(&self.workspace_hashes).insert((session_id.to_owned(), path), hash);
                }
                done(text)
            }
            Ok(Err(e)) => refuse(name, e),
            Err(e) => refuse(name, format!("internal error ({e})")),
        }
    }

    fn workspace_write(
        &self,
        session_id: &str,
        state: &SessionState,
        args: &Value,
    ) -> Result<Exec, Error> {
        let name = "workspace_write";
        let Some(root) = lock(&self.workspaces).get(session_id) else {
            return Ok(refuse(name, "no workspace is attached to this session"));
        };
        let path = match req_str(args, "path") {
            Ok(p) => p,
            Err(e) => return Ok(refuse(name, e)),
        };
        let content = match req_str(args, "content") {
            Ok(c) => c,
            Err(e) => return Ok(refuse(name, e)),
        };
        // Same key as file_read records: the workspace-relative path.
        let rel = match workspace::resolve(&root, path) {
            Ok(full) => workspace::relative(&root, &full).unwrap_or_else(|| path.to_owned()),
            Err(e) => return Ok(refuse(name, e)),
        };
        let key = (session_id.to_owned(), rel.clone());
        let expected = lock(&self.workspace_hashes)
            .get(&key)
            .cloned()
            .or_else(|| state.workspace_writes.get(&rel).cloned());
        let result = workspace::write(&root, path, content, expected.as_deref());
        match result {
            Err(e) => Ok(refuse(name, e)),
            Ok((_, hash, size)) => {
                lock(&self.workspace_hashes).insert(key, hash.clone());
                self.append(
                    session_id,
                    Op::WorkspaceWrite(sessions::WorkspaceWriteOp {
                        op_id: op_id(),
                        at: now_iso(),
                        path: rel,
                        sha256: hash,
                        size,
                    }),
                )?;
                Ok(done(format!(
                    "Wrote {path} ({size} bytes) in the workspace. The learner may edit it in their own editor; re-read before relying on it."
                )))
            }
        }
    }

    pub(crate) async fn plugin_call(
        &self,
        session_id: &str,
        state: &SessionState,
        name: &str,
        args: &Value,
    ) -> Exec {
        let (owner, manifest, package_hash) = {
            let registry = self.plugin_registry();
            let Some(plugin) = registry.owner(&state.active_plugins, name) else {
                return refuse(name, "unknown tool");
            };
            let manifest = plugin.manifest().clone();
            let hash = registry.package_hash(&manifest.id).unwrap_or_default();
            (plugin, manifest, hash)
        };
        let fut = owner.call(
            name,
            args,
            PluginContext {
                session_id: session_id.to_owned(),
                platform: state.platform.clone(),
                // The tutor and the coach both run on the tutor role.
                vision: self.role_vision(session_id, ModelRole::Tutor) != Some(false),
            },
        );
        let out = fut.await;
        if out.is_error {
            return Exec::Done {
                content: out.content,
                is_error: true,
            };
        }
        let Some(artifact) = out.artifact else {
            return Exec::Done {
                content: out.content,
                is_error: false,
            };
        };
        let id = ulid::Ulid::new().to_string();
        let svg = match crate::artifacts::sanitize_svg(&artifact.svg) {
            Ok(svg) => svg,
            Err(e) => return refuse(name, e),
        };
        let op = sessions::ArtifactOp {
            op_id: op_id(),
            at: now_iso(),
            artifact_id: id.clone(),
            plugin_id: manifest.id,
            plugin_version: manifest.version,
            package_hash,
            tool: name.to_owned(),
            input: args.clone(),
            data: artifact.data,
            fallback_svg: svg,
            platforms: Some(manifest.platforms),
        };
        if let Err(e) = self.append(session_id, Op::Artifact(op)) {
            return refuse(name, format!("couldn't store the artifact ({e})"));
        }
        let mut content = out.content;
        if !content.is_empty() {
            content.push_str("\n\n");
        }
        content.push_str(&crate::artifacts::placement_line(&id));
        Exec::Done {
            content,
            is_error: false,
        }
    }

    // ---- learner commands --------------------------------------------------

    /// Create a Learn session from the learner's opening message and run the
    /// first tutor turn.
    pub async fn start_teaching(self: &Arc<Self>, text: &str) -> Result<SessionSummary, Error> {
        self.start_teaching_with(text, &[], SessionSettings::default())
            .await
    }

    /// As [`start_teaching`], with the attachments and the session's own
    /// settings chosen on Home.
    pub async fn start_teaching_with(
        self: &Arc<Self>,
        text: &str,
        attachments: &[crate::sessions::Attachment],
        settings: SessionSettings,
    ) -> Result<SessionSummary, Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("message is empty".into()));
        }
        let settings = self.checked_session_settings(settings).await?;
        let tutor = lock(&self.config).resolve_with(Some(&settings.roles), ModelRole::Tutor)?;
        self.check_vision(self.choice_vision(&tutor), attachments)?;
        let summary = self.store.create(Mode::Learn, text)?;
        let kept = lock(&self.session_settings).set(&summary.id, settings);
        if let Err(e) = kept {
            // Never start on other models than the ones chosen.
            let _ = self.store.delete(&summary.id);
            return Err(e);
        }
        self.emit(
            &summary.id,
            AgentEvent::Session {
                session: Box::new(summary.clone()),
            },
        );
        self.send_learner_message_with(&summary.id, text, attachments)
            .await?;
        self.store.summary(&summary.id)
    }

    /// The learner wrote a message (not an answer to a card).
    pub async fn send_learner_message(
        self: &Arc<Self>,
        session_id: &str,
        text: &str,
    ) -> Result<(), Error> {
        self.send_learner_message_with(session_id, text, &[]).await
    }

    pub async fn send_learner_message_with(
        self: &Arc<Self>,
        session_id: &str,
        text: &str,
        attachments: &[crate::sessions::Attachment],
    ) -> Result<(), Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("message is empty".into()));
        }
        self.check_vision(self.role_vision(session_id, ModelRole::Tutor), attachments)?;
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        self.deliver_learner_message(session_id, text, attachments)
            .await
    }

    /// The learner's comment, sent from the desk at any moment: it overrides
    /// what the tutor was doing. A reply in flight is stopped (its partial
    /// text is kept as interrupted), an open question or choice is set aside
    /// (closed with a `setAside` result the tutor reads), and the comment
    /// goes in as an ordinary learner message that the tutor answers now.
    /// While a plan waits for approval it goes to the planner as a change
    /// request instead; while the planner drafts, it is refused.
    pub async fn comment(self: &Arc<Self>, session_id: &str, text: &str) -> Result<(), Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("the comment is empty".into()));
        }
        self.cancel(session_id);
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let state = replay_state(&self.learn_ops(session_id)?);
        if state.ended {
            return Err(Error::Invalid("this session has ended".into()));
        }
        match state.phase {
            Phase::AwaitApproval => return self.request_plan_change(session_id, text).await,
            Phase::Plan => {
                return Err(Error::Invalid(
                    "the planner is drafting the plan; comment on the plan card when it arrives"
                        .into(),
                ))
            }
            _ => {}
        }
        if let Some(pending) = &state.pending_call {
            let mut result = json!({
                "setAside": true,
                "note": "The learner set this aside to comment; their comment is the next message. Answer the comment first and do what it asks. Ask this again later only if it still matters.",
            });
            if pending.name == "question_ask" {
                result["questionId"] = json!(pending.call_id);
            }
            let call = ToolCall {
                id: pending.call_id.clone(),
                name: pending.name.clone(),
                arguments: Value::Null,
            };
            self.append(
                session_id,
                result_op(&call, &result.to_string(), false, None),
            )?;
        }
        self.deliver_learner_message(session_id, text, &[]).await
    }

    /// Under the session's turn lock: persist the learner's message and run
    /// the tutor on it.
    async fn deliver_learner_message(
        self: &Arc<Self>,
        session_id: &str,
        text: &str,
        attachments: &[crate::sessions::Attachment],
    ) -> Result<(), Error> {
        let ops = self.learn_ops(session_id)?;
        let state = replay_state(&ops);
        if state.pending_call.is_some() {
            return Err(Error::Invalid("answer the open question first".into()));
        }
        match state.phase {
            Phase::Plan => {
                return Err(Error::Invalid(
                    "the planner is building the plan; wait for the plan card".into(),
                ))
            }
            Phase::AwaitApproval => {
                return Err(Error::Invalid(
                    "approve the plan or request a change on the plan card".into(),
                ))
            }
            _ => {}
        }
        self.commit_attachments(attachments)?;
        let held = lock(&self.view_states).remove(session_id);
        for (artifact_id, summary) in held.into_iter().flatten() {
            self.append(
                session_id,
                Op::ViewState(sessions::ViewStateOp {
                    op_id: sessions::op_id(),
                    at: crate::now_iso(),
                    artifact_id,
                    summary,
                }),
            )?;
        }
        let mut message = sessions::new_message(Role::User, text.to_owned());
        message.attachments = attachments.to_vec();
        self.append(session_id, Op::Message(message))?;
        if !attachments.is_empty() {
            let grants = crate::attachments::grants_for(attachments);
            crate::attachments::grant_roots(self, session_id, &grants)?;
        }
        self.tutor_turn(session_id).await
    }

    /// Image attachments are refused up front when the Tutor model is known
    /// to lack vision (`vision` is `Some(false)`); the composer asks first. A
    /// linked library that no longer exists is refused the same way, before
    /// anything is written.
    pub(crate) fn check_vision(
        &self,
        vision: Option<bool>,
        attachments: &[crate::sessions::Attachment],
    ) -> Result<(), Error> {
        crate::library::check_attachments(&self.repo, attachments)?;
        if vision == Some(false) && attachments.iter().any(|a| a.kind == "image") {
            return Err(Error::Invalid(
                "this model can't see images; send without them or choose another Tutor model"
                    .into(),
            ));
        }
        Ok(())
    }

    /// The learner answered the pending `question_ask` / `choice_ask`.
    /// Persists the result (grading choice questions by code) and resumes.
    pub async fn answer(
        self: &Arc<Self>,
        session_id: &str,
        call_id: &str,
        payload: Value,
    ) -> Result<(), Error> {
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let state = replay_state(&self.learn_ops(session_id)?);
        let pending = state
            .pending_call
            .ok_or_else(|| Error::Invalid("no question is waiting for an answer".into()))?;
        if pending.call_id != call_id {
            return Err(Error::Invalid("that question is no longer open".into()));
        }
        let content = match pending.args.get("view") {
            Some(view) => {
                self.grade_view_answer(session_id, call_id, view, &payload)
                    .await?
            }
            None => {
                let content = answer_result(&pending.name, call_id, &pending.args, &payload)?;
                // A drawing from the scratch pad rides with the answer: the
                // tutor must be able to see it, and it only leaves staging
                // once the answer is accepted.
                if pending.name == "question_ask" {
                    let images: Vec<_> = crate::attachments::sketches(&payload)?
                        .into_iter()
                        .map(|s| s.image)
                        .collect();
                    self.check_vision(self.role_vision(session_id, ModelRole::Tutor), &images)?;
                    self.commit_attachments(&images)?;
                }
                content
            }
        };
        let call = ToolCall {
            id: pending.call_id.clone(),
            name: pending.name.clone(),
            arguments: Value::Null,
        };
        self.append(
            session_id,
            result_op(&call, &content.to_string(), false, None),
        )?;
        // Graded here, by code: a choice answer, or "I don't know" (which is
        // never graded by the tutor's verdict). Evidence for §4.8; and a miss
        // on a known section's check refutes it (§4), exactly as a miss the
        // tutor grades does.
        if pending.name == "question_ask" {
            let verdict = if content.get("dontKnow").and_then(Value::as_bool) == Some(true) {
                Some(crate::learner::Verdict::Dontknow)
            } else {
                content
                    .get("verdict")
                    .and_then(Value::as_str)
                    .and_then(crate::learner::Verdict::parse)
            };
            if let Some(verdict) = verdict {
                let ops = self.learn_ops(session_id)?;
                if verdict != crate::learner::Verdict::Correct {
                    self.refute_known_section(session_id, &ops, call_id, &pending.args)?;
                }
                let grade = crate::learner::Grade::committed(verdict);
                self.record_outcome(session_id, &ops, call_id, grade)?;
            }
        }
        self.tutor_turn(session_id).await
    }

    /// Approve the plan (minus the plugins the learner removed), move to
    /// Teach at the first open section and start the tutor. A plan that
    /// splits into tracks first forks its other root tracks into new sessions
    /// (architecture §4.26); this session keeps the first one.
    pub async fn approve(
        self: &Arc<Self>,
        session_id: &str,
        removed: Vec<RemovedPlugin>,
    ) -> Result<(), Error> {
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let ops = self.learn_ops(session_id)?;
        let state = replay_state(&ops);
        if state.phase != Phase::AwaitApproval {
            return Err(Error::Invalid(
                "there is no plan waiting for approval".into(),
            ));
        }
        let Some(plan) = state.plan.clone() else {
            return Err(Error::Invalid(
                "there is no plan waiting for approval".into(),
            ));
        };
        for r in &removed {
            let known = plan
                .sections
                .iter()
                .any(|s| s.id == r.section_id && s.plugins.contains(&r.plugin));
            if !known {
                return Err(Error::Invalid(format!(
                    "section `{}` has no plugin `{}`",
                    r.section_id, r.plugin
                )));
            }
        }
        let first_approval = state.approved_version.is_none();
        // The forks copy this session as it stands, before its approval.
        let branched = if state.branch.is_none() && !plan.tracks.is_empty() {
            Some(self.fork_tracks(session_id, &ops, &state, &removed)?)
        } else {
            None
        };
        self.append(
            session_id,
            Op::Approve(ApproveOp {
                op_id: op_id(),
                at: now_iso(),
                plan_version: state.plan_version,
                removed_plugins: removed.clone(),
            }),
        )?;
        let state = match branched {
            Some((branch, notice)) => {
                self.append(session_id, Op::Branch(branch))?;
                let mut m = sessions::new_message(Role::User, notice);
                m.tag = Some(crate::branches::NOTICE_TAG.into());
                self.append(session_id, Op::Message(m))?;
                self.announce(session_id);
                replay_state(&self.store.ops(session_id)?)
            }
            None => state,
        };
        self.grant_plan_plugins(session_id, &state, &plan, &removed)?;
        let next = state.next_open_section();
        let title = next
            .as_ref()
            .and_then(|id| plan.sections.iter().find(|s| &s.id == id))
            .map_or_else(|| "(none)".to_owned(), |s| s.title.clone());
        match next {
            Some(id) => self.append(session_id, phase_op(Phase::Teach, Some(id)))?,
            None => self.append(session_id, phase_op(Phase::Close, None))?,
        }
        let mut m = sessions::new_message(
            Role::User,
            format!(
                "[plan update] Plan approved (version {}). Teaching {} with: {title}.",
                state.plan_version,
                if first_approval {
                    "starts"
                } else {
                    "continues"
                }
            ),
        );
        m.tag = Some("plan-notice".into());
        self.append(session_id, Op::Message(m))?;
        self.tutor_turn(session_id).await
    }

    /// Persist `pluginGrant` (by plan) for each plan plugin of an open section
    /// that isn't granted yet and wasn't removed by the learner.
    pub(crate) fn grant_plan_plugins(
        &self,
        session_id: &str,
        state: &SessionState,
        plan: &crate::state::Plan,
        removed: &[RemovedPlugin],
    ) -> Result<(), Error> {
        let mut dropped: Vec<String> = Vec::new();
        // In a branched session only its own track's sections are taught here.
        let own: Vec<&str> = state
            .own_sections()
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        for s in &plan.sections {
            if state.completed_sections.contains(&s.id)
                || (state.branch.is_some() && !own.contains(&s.id.as_str()))
            {
                continue;
            }
            for p in &s.plugins {
                let is_removed = removed
                    .iter()
                    .any(|r| r.section_id == s.id && &r.plugin == p);
                let granted = state
                    .grants
                    .iter()
                    .any(|g| g.section_id == s.id && &g.plugin == p);
                if is_removed || granted {
                    continue;
                }
                if !self.plugin_registry().grantable(p) {
                    dropped.push(format!("{} ({})", s.title, p));
                    continue;
                }
                self.append(
                    session_id,
                    Op::PluginGrant(PluginGrantOp {
                        op_id: op_id(),
                        at: now_iso(),
                        section_id: s.id.clone(),
                        plugin: p.clone(),
                        by: "plan".into(),
                    }),
                )?;
            }
        }
        if !dropped.is_empty() {
            let mut m = sessions::new_message(
                Role::User,
                format!(
                    "[plan update] Left out until installed: {}. The section starts without it; the learner is asked for it when the section starts.",
                    dropped.join(", ")
                ),
            );
            m.tag = Some("plan-notice".into());
            self.append(session_id, Op::Message(m))?;
        }
        Ok(())
    }

    /// The learner asks for a plan change (plan card, or the map during
    /// teach). Runs the planner in the background with their words.
    pub async fn request_plan_change(
        self: &Arc<Self>,
        session_id: &str,
        text: &str,
    ) -> Result<(), Error> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("describe the change you want".into()));
        }
        let state = replay_state(&self.learn_ops(session_id)?);
        if state.phase == Phase::Measure {
            return Err(Error::Invalid("there is no plan yet".into()));
        }
        if state.open_jobs.iter().any(|j| j.kind == "plan") {
            return Err(Error::Invalid(
                "the planner is already working; wait for its answer".into(),
            ));
        }
        self.append(
            session_id,
            Op::PlanRequest(PlanRequestOp {
                op_id: op_id(),
                at: now_iso(),
                from: "learner".into(),
                reason: Some("learner".into()),
                evidence: None,
                learner_words: Some(text.to_owned()),
            }),
        )?;
        let request = if state.plan.is_none() {
            format!("{INITIAL_PLAN_REQUEST}\nThe learner adds: \"{text}\"")
        } else {
            format!(
                "Change request from the learner: \"{text}\"\nRevise the plan with plan_write, or answer with plan_keep if the change isn't warranted."
            )
        };
        self.spawn_job(
            session_id,
            "plan",
            json!({ "request": request }),
            "Plan change requested",
        )?;
        Ok(())
    }

    /// The learner sent the plan card's batched edits (§4): one `planEdit` op
    /// and one planner job whose request spells out every edited field, the
    /// learner's comment and the rules for applying them. No op is rewritten;
    /// the planner revises the plan through the ordinary revision path.
    pub async fn edit_plan(
        self: &Arc<Self>,
        session_id: &str,
        edits: Value,
        comment: Option<&str>,
    ) -> Result<(), Error> {
        let Some(fields) = edits.as_object() else {
            return Err(Error::Invalid(
                "the plan edits must be one JSON object".into(),
            ));
        };
        if fields.is_empty() {
            return Err(Error::Invalid("the plan edits are empty".into()));
        }
        let comment = comment.map(str::trim).filter(|c| !c.is_empty());
        let state = replay_state(&self.learn_ops(session_id)?);
        if state.plan.is_none() {
            return Err(Error::Invalid("there is no plan to edit yet".into()));
        }
        if state.open_jobs.iter().any(|j| j.kind == "plan") {
            return Err(Error::Invalid(
                "the planner is already working; wait for its answer".into(),
            ));
        }
        self.append(
            session_id,
            Op::PlanEdit(PlanEditOp {
                op_id: op_id(),
                at: now_iso(),
                edits: edits.clone(),
                comment: comment.map(str::to_owned),
            }),
        )?;
        let request = plan_edit_request(&edits, comment);
        self.spawn_job(
            session_id,
            "plan",
            json!({ "request": request }),
            "Plan changes requested",
        )?;
        Ok(())
    }

    /// The learner answered the planner's `plan_ask` (§4): one `planAnswer`
    /// op, then a fresh planner run carrying the question, its options, the
    /// answer and the edit request it was asked about. The planner always
    /// reads the whole session, so no resume state is stored.
    pub async fn answer_plan_question(
        self: &Arc<Self>,
        session_id: &str,
        answer: &str,
    ) -> Result<(), Error> {
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(Error::Invalid("write an answer".into()));
        }
        let ops = self.learn_ops(session_id)?;
        let state = replay_state(&ops);
        let Some(question) = state.pending_plan_question.clone() else {
            return Err(Error::Invalid(
                "the planner isn't waiting for an answer".into(),
            ));
        };
        // As in `edit_plan`: a second planner run would race the open one.
        if state.open_jobs.iter().any(|j| j.kind == "plan") {
            return Err(Error::Invalid(
                "the planner is already working; wait for its answer".into(),
            ));
        }
        let request = plan_answer_request(&question, answer, latest_plan_edit(&ops).as_ref());
        drop(ops);
        self.append(
            session_id,
            Op::PlanAnswer(PlanAnswerOp {
                op_id: op_id(),
                at: now_iso(),
                call_id: question.call_id.clone(),
                answer: answer.to_owned(),
            }),
        )?;
        self.spawn_job(
            session_id,
            "plan",
            json!({ "request": request }),
            "Plan question answered",
        )?;
        Ok(())
    }

    /// The learner came back from a hunt (§5): one `huntReturn` op carrying
    /// whatever they brought (notes, links and files, none required), the
    /// return itself as a learner-side message, then a tutor turn so the
    /// debrief happens now. The turn lock is the same one job delivery takes,
    /// so a return never lands inside a running turn; a pending question
    /// defers the wake, and the message is read by the next turn.
    pub async fn hunt_return(
        self: &Arc<Self>,
        session_id: &str,
        hunt_id: &str,
        payload: Value,
    ) -> Result<(), Error> {
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let ops = self.learn_ops(session_id)?;
        let Some(send) = ops.iter().find_map(|o| match o {
            Op::HuntSend(h) if h.hunt_id == hunt_id => Some(h.clone()),
            _ => None,
        }) else {
            return Err(Error::NotFound(format!("hunt `{hunt_id}`")));
        };
        if ops.iter().any(|o| match o {
            Op::HuntReturn(r) => r.hunt_id == hunt_id,
            Op::HuntSkip(k) => k.hunt_id == hunt_id,
            _ => false,
        }) {
            return Err(Error::Invalid(format!(
                "hunt `{hunt_id}` is already finished"
            )));
        }
        let notes = payload
            .get("notes")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let links = string_list(payload.get("links"));
        let files = string_list(payload.get("files"));
        self.append(
            session_id,
            Op::HuntReturn(HuntReturnOp {
                op_id: op_id(),
                at: now_iso(),
                hunt_id: hunt_id.to_owned(),
                notes: notes.clone(),
                links: links.clone(),
                files: files.clone(),
            }),
        )?;
        let mut m =
            sessions::new_message(Role::User, hunt_return_text(&send, &notes, &links, &files));
        m.tag = Some("hunt-return".into());
        self.append(session_id, Op::Message(m))?;
        let state = replay_state(&self.store.ops(session_id)?);
        if state.phase == Phase::Teach && state.pending_call.is_none() && !state.ended {
            self.tutor_turn(session_id).await?;
        }
        Ok(())
    }

    /// The learner skipped a hunt (§5): one `huntSkip` op, then the same wake
    /// as a return, so teaching starts normally right away. A skip also
    /// switches the section's hunt off in replay, whatever the toggle said.
    pub async fn hunt_skip(self: &Arc<Self>, session_id: &str, hunt_id: &str) -> Result<(), Error> {
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let ops = self.learn_ops(session_id)?;
        let Some(send) = ops.iter().find_map(|o| match o {
            Op::HuntSend(h) if h.hunt_id == hunt_id => Some(h.clone()),
            _ => None,
        }) else {
            return Err(Error::NotFound(format!("hunt `{hunt_id}`")));
        };
        if ops.iter().any(|o| match o {
            Op::HuntSkip(k) => k.hunt_id == hunt_id,
            Op::HuntReturn(r) => r.hunt_id == hunt_id,
            _ => false,
        }) {
            return Err(Error::Invalid(format!(
                "hunt `{hunt_id}` is already finished"
            )));
        }
        self.append(
            session_id,
            Op::HuntSkip(HuntSkipOp {
                op_id: op_id(),
                at: now_iso(),
                hunt_id: hunt_id.to_owned(),
            }),
        )?;
        let mut m = sessions::new_message(
            Role::User,
            format!(
                "[hunt skip] The learner skipped the hunt `{hunt_id}` (section `{}`), question: {}. Teach the section normally; there is nothing to debrief.",
                send.section_id, send.question
            ),
        );
        m.tag = Some("hunt-skip".into());
        self.append(session_id, Op::Message(m))?;
        let state = replay_state(&self.store.ops(session_id)?);
        if state.phase == Phase::Teach && state.pending_call.is_none() && !state.ended {
            self.tutor_turn(session_id).await?;
        }
        Ok(())
    }

    /// The learner switched a section's hunt on or off (§5): one `huntToggle`
    /// op and no turn. Replay applies it onto the plan's section, so gates and
    /// prompts read one value from the next compose on.
    pub fn set_hunt(&self, session_id: &str, section_id: &str, enabled: bool) -> Result<(), Error> {
        let state = replay_state(&self.learn_ops(session_id)?);
        let Some(plan) = &state.plan else {
            return Err(Error::Invalid("there is no plan yet".into()));
        };
        let Some(section) = plan.sections.iter().find(|s| s.id == section_id) else {
            return Err(Error::NotFound(format!("section `{section_id}`")));
        };
        if !section.hunt.as_ref().is_some_and(|h| h.available) {
            return Err(Error::Invalid(format!(
                "section `{section_id}` has no hunt the planner marked available"
            )));
        }
        // A skip is the learner's last word on that hunt (§5): the toggle
        // can't bring a skipped hunt back.
        if enabled
            && state
                .hunt
                .as_ref()
                .is_some_and(|h| h.section_id == section_id && h.state == "skipped")
        {
            return Err(Error::Invalid(
                "that hunt was skipped; it can't be switched back on".into(),
            ));
        }
        self.append(
            session_id,
            Op::HuntToggle(HuntToggleOp {
                op_id: op_id(),
                at: now_iso(),
                section_id: section_id.to_owned(),
                enabled,
            }),
        )
    }

    /// The frontier list (§5): every topic parked by a hunt or debrief, in
    /// the order it was parked. A corrupt line is skipped, never an error.
    pub fn frontier(&self) -> Result<Vec<crate::FrontierItem>, Error> {
        Ok(crate::frontier::items(&self.repo))
    }

    /// Start a Learn session from a frontier item (§5): the item's topic and
    /// why are the learner's opening words, and teaching starts as usual.
    pub async fn start_from_frontier(
        self: &Arc<Self>,
        item_id: &str,
    ) -> Result<SessionSummary, Error> {
        let item = crate::frontier::items(&self.repo)
            .into_iter()
            .find(|i| i.id == item_id)
            .ok_or_else(|| Error::NotFound(format!("frontier item `{item_id}`")))?;
        let mut text = item.topic.trim().to_owned();
        if !item.why.trim().is_empty() {
            text.push_str(&format!("\n\nWhy it's on my list: {}", item.why.trim()));
        }
        self.start_teaching(&text).await
    }

    /// Run the tutor again after a failed turn (nothing pending).
    pub async fn resume_turn(self: &Arc<Self>, session_id: &str) -> Result<(), Error> {
        let guard = self.turn_lock(session_id);
        let _turn = guard.lock().await;
        let state = replay_state(&self.learn_ops(session_id)?);
        if state.pending_call.is_some() {
            return Err(Error::Invalid("answer the open question first".into()));
        }
        self.tutor_turn(session_id).await
    }
}

pub(crate) const INITIAL_PLAN_REQUEST: &str =
    "Initial plan: measuring is done (probe_done). Build the plan for this learner from the whole conversation and call plan_write.";

/// What the planner must do with a plan-card diff (§4, "How the planner
/// handles edits"). The same rules are in `planner/base.md` with the
/// `plan_controls` flag; the request repeats them so the job is
/// self-contained.
const PLAN_EDIT_RULES: &str = "\
How to apply these edits (docs/learning-system.md §4):
- \"Don't need this\" (`keep: false`): remove the section. If a later section depends on it, either fold the minimum it needs into that section's notes, or keep it and explain in `approach`, in one sentence, why it is needed. If the learner sends the same removal again, remove it and fold what you must.
- \"Parts I already know…\" (`knownNote`): split the section in two — a known section (`assumedKnown: true`, `knownNote` = the learner's words) holding the nodes they say they know, plus the rest taught normally. If the comment covers the whole section, mark the whole section known. Don't argue with the claim: the tutor verifies it with one check.
- How far (`targetLevel`): set the section's `targetLevel` and rewrite its `exit` at that level. If it conflicts with the goal, warn in one sentence in `approach` but apply their choice.
- Depth, style and sitting length: re-derive the defaults only for sections the learner has not set explicitly; never override an explicit section setting.
- Explore: apply it; if it is now `off`, remove every hunt.
- Unclear or conflicting: ask one question on the card with plan_ask, then end your turn instead of calling plan_write.
- Re-approval rules are unchanged: removing a section or changing the goal needs the learner's approval; other changes apply with a notice.";

/// The planner request for a plan-card diff: every edited field by name, the
/// learner's comment, the raw JSON (so nothing is lost) and the rules.
fn plan_edit_request(edits: &Value, comment: Option<&str>) -> String {
    format!(
        "Plan edits from the learner (plan card). One structured diff; apply it with plan_write, or ask one question with plan_ask and end your turn.\n\n{}\n{}Edits as JSON:\n{}\n\n{}",
        describe_plan_edits(edits),
        comment_line(comment),
        serde_json::to_string(edits).unwrap_or_default(),
        PLAN_EDIT_RULES,
    )
}

/// The planner request for an answer to `plan_ask`: the question, its
/// options, the answer, and the edit request it was asked about (the planner
/// reads the whole session too, but the edit is an op, not a message).
fn plan_answer_request(
    question: &PlanQuestion,
    answer: &str,
    edit: Option<&(Value, Option<String>)>,
) -> String {
    let options = if question.options.is_empty() {
        "(none)".to_owned()
    } else {
        question.options.join(" / ")
    };
    let mut out = format!(
        "The learner answered your plan question.\n\nQuestion: {}\nOptions: {options}\nLearner's answer: {answer}\n\n",
        question.question
    );
    match edit {
        Some((edits, comment)) => {
            out.push_str("This answer settles the edit request below; apply it with plan_write now, or ask one more question with plan_ask if it left something genuinely ambiguous.\n\n");
            out.push_str(&plan_edit_request(edits, comment.as_deref()));
        }
        None => out.push_str(
            "There are no plan edits on record; revise the plan from the learner's answer and the whole session, and call plan_write.\n\n",
        ),
    }
    out
}

/// The newest `planEdit` op: the edits the pending question was asked about.
fn latest_plan_edit(ops: &[Op]) -> Option<(Value, Option<String>)> {
    ops.iter().rev().find_map(|o| match o {
        Op::PlanEdit(e) => Some((e.edits.clone(), e.comment.clone())),
        _ => None,
    })
}

/// The learner's edits as planner-readable lines: plan-level fields first,
/// then each edited section. Unknown keys are still spelled out, so a control
/// added later reaches the planner instead of being dropped.
fn describe_plan_edits(edits: &Value) -> String {
    let empty = serde_json::Map::new();
    let fields = edits.as_object().unwrap_or(&empty);
    let mut out = String::from("Plan-level:\n");
    let mut any_plan = false;
    for (key, value) in fields {
        if key == "sections" || value.is_null() {
            continue;
        }
        out.push_str(&format!("- {key}: {}\n", plan_value(key, value)));
        any_plan = true;
    }
    if !any_plan {
        out.push_str("- (unchanged)\n");
    }
    let Some(sections) = fields.get("sections").and_then(Value::as_array) else {
        return out;
    };
    out.push_str("\nSections:\n");
    if sections.is_empty() {
        out.push_str("- (none)\n");
        return out;
    }
    for section in sections {
        match section
            .get("id")
            .or_else(|| section.get("sectionId"))
            .and_then(Value::as_str)
        {
            Some(id) => out.push_str(&format!("- `{id}`:\n")),
            None => out.push_str("- (a section without an id; match it by title):\n"),
        }
        let mut any = false;
        if let Some(fields) = section.as_object() {
            for (key, value) in fields {
                if key == "id" || key == "sectionId" || value.is_null() {
                    continue;
                }
                out.push_str(&format!("  - {key}: {}\n", plan_value(key, value)));
                any = true;
            }
        }
        if !any {
            out.push_str("  - (unchanged)\n");
        }
    }
    out
}

/// One edit value as text. The two control-shaped fields get the learner's
/// meaning spelled out; everything else is its JSON value.
fn plan_value(key: &str, value: &Value) -> String {
    match value {
        Value::Bool(keep) if key == "keep" => if *keep {
            "true (keep this section)"
        } else {
            "false (remove this section)"
        }
        .to_owned(),
        Value::String(s) => format!("\"{}\"", s.trim()),
        Value::Array(items) if items.is_empty() => "(none)".to_owned(),
        Value::Array(items) => items
            .iter()
            .map(|i| plan_value("", i))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn comment_line(comment: Option<&str>) -> String {
    match comment {
        Some(c) => format!("Learner's comment: \"{c}\"\n"),
        None => "Learner's comment: (none)\n".to_owned(),
    }
}

fn is_tutor_phase(p: Phase) -> bool {
    matches!(p, Phase::Measure | Phase::Teach | Phase::Close)
}

/// A plugin wanted where the session is now.
struct Wanted<'a> {
    plugin: &'a str,
    /// plan (the current section lists it) | tutor (it asked for it)
    by: &'static str,
    reason: Option<&'a str>,
}

/// The plugins wanted in `scope` (`SessionState::plugin_scope`): the current
/// section's plan plugins the learner kept, then the ones the tutor asked
/// for there that weren't installed. Declined ones are included.
fn wanted_plugins<'a>(state: &'a SessionState, scope: &str) -> Vec<Wanted<'a>> {
    let mut out: Vec<Wanted<'a>> = Vec::new();
    if let Some(section) = state.current_section().filter(|s| s.id == scope) {
        for plugin in &section.plugins {
            let removed = state
                .removed_plugins
                .iter()
                .any(|r| r.section_id == scope && &r.plugin == plugin);
            if !removed {
                out.push(Wanted {
                    plugin,
                    by: "plan",
                    reason: None,
                });
            }
        }
    }
    for offer in state.offers.iter().filter(|o| o.section_id == scope) {
        if !out.iter().any(|w| w.plugin == offer.plugin) {
            out.push(Wanted {
                plugin: &offer.plugin,
                by: "tutor",
                reason: offer.reason.as_deref(),
            });
        }
    }
    out
}

/// Some wires treat a trailing assistant message as a prefill; a turn always
/// answers a user-side message.
pub(crate) fn ensure_user_last(messages: &mut Vec<Message>) {
    if messages.last().is_none_or(|m| m.role == Role::Assistant) {
        messages.push(Message::text(Role::User, "(continue)"));
    }
}

/// Most probe questions a `quick` starting point allows (§3).
const QUICK_PROBE_QUESTIONS: usize = 5;

/// Most questions one tutor turn has refused for hidden narration before the
/// question goes out anyway: a model that never delivers must not stall the
/// lesson.
const MAX_NARRATION_REFUSALS: usize = 2;

/// Tells the model why its question wasn't asked and how to deliver the
/// prose that should precede it.
const NARRATION_REFUSAL: &str = "not asked: what you wrote for the learner in this reply was not shown to them. Send the complete feedback and explanation with `message_send`, then make this call again.";

/// Whether `reply` wrote for the learner and none of it can be shown: no
/// text, a narration block (`ContentBlock::is_narration`), and a tutor that
/// has `message_send` to deliver it with. Then the learner would get a
/// question about teaching they never saw, so the question waits.
fn hides_prose(reply: &Reply, tools: &[ToolSpec]) -> bool {
    reply.text.trim().is_empty()
        && reply
            .completion
            .native
            .iter()
            .any(ContentBlock::is_narration)
        && tools.iter().any(|t| t.name == replay::MESSAGE_SEND)
}

/// The places a hunt can send the learner (§5).
const HUNT_KINDS: [&str; 7] = [
    "forum",
    "datasheet",
    "docs",
    "lecture",
    "video",
    "paper",
    "person",
];

/// How the debrief sorts a claim (§5): a wrong claim is still recorded, and a
/// practitioner tip is a tip, not a law.
const DEBRIEF_VERDICTS: [&str; 5] = ["correct", "partial", "wrong", "tip", "offroute"];

/// Distinct probe `question_ask` calls the log accepted (the current call is
/// already appended when a gate runs). A refused call spends no budget.
fn probe_questions(ops: &[Op]) -> usize {
    let refused: HashSet<&str> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Tool(t) if t.result.as_ref().is_some_and(|r| r.is_error) => {
                Some(t.call_id.as_str())
            }
            _ => None,
        })
        .collect();
    let mut accepted: HashSet<&str> = HashSet::new();
    for op in ops {
        if let Op::Tool(t) = op {
            if t.name == "question_ask"
                && t.args.get("role").and_then(Value::as_str) == Some("probe")
                && !refused.contains(t.call_id.as_str())
            {
                accepted.insert(t.call_id.as_str());
            }
        }
    }
    accepted.len()
}

/// The formats `question_ask` takes. `draw` is one only while it is offered
/// (`tools::TutorOptions::draw`).
fn question_formats(draw: bool) -> &'static [&'static str] {
    if draw {
        &["free", "choice", "multi", "draw"]
    } else {
        &["free", "choice", "multi"]
    }
}

/// Whether the tool list the model was given offers the drawing format. The
/// gate reads the schema the model read, so the two cannot disagree.
fn offers_draw(offered: &[ToolSpec]) -> bool {
    offered
        .iter()
        .filter(|t| t.name == "question_ask")
        .filter_map(|t| t.input_schema.pointer("/properties/format/enum"))
        .filter_map(Value::as_array)
        .any(|formats| formats.iter().any(|f| f == "draw"))
}

/// `a, b or c`.
fn one_of(words: &[&str]) -> String {
    match words.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => words.concat(),
    }
}

/// The string items of an array argument; `None` when it is absent, not an
/// array, or holds anything but strings.
fn string_items<'a>(args: &'a Value, key: &str) -> Option<Vec<&'a str>> {
    let items = args.get(key)?.as_array()?;
    items.iter().map(Value::as_str).collect()
}

/// An argument that is present and not null.
fn has_arg(args: &Value, key: &str) -> bool {
    args.get(key).is_some_and(|v| !v.is_null())
}

/// Why a `choice` question is not in order, or `None`.
fn choice_problem(args: &Value) -> Option<String> {
    let options: Vec<&str> = args
        .get("options")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if options.len() < 2 {
        return Some("a choice question needs at least two `options`".into());
    }
    let answer = opt_str(args, "answer").unwrap_or("");
    if !options.iter().any(|o| same_answer(o, answer)) {
        return Some("`answer` must be exactly one of `options`".into());
    }
    None
}

/// Why a `multi` question is not in order (§4.12), or `None`: three to six
/// distinct options, a committed set of right ones that names options, and
/// at least one wrong option. The app grades the answer against that set.
fn multi_problem(args: &Value) -> Option<String> {
    for key in ["view", "check"] {
        if has_arg(args, key) {
            return Some(format!(
                "a multi question takes no `{key}`: the app grades it against `answers`"
            ));
        }
    }
    let options = string_items(args, "options").unwrap_or_default();
    if !(3..=6).contains(&options.len()) {
        return Some("a multi question needs three to six `options`, each a string".into());
    }
    for (i, option) in options.iter().enumerate() {
        if options[..i].iter().any(|o| same_answer(o, option)) {
            return Some(format!(
                "two `options` read the same (`{}`): each option is its own statement",
                clip(option, 80)
            ));
        }
    }
    let answers = string_items(args, "answers").unwrap_or_default();
    if answers.is_empty() {
        return Some(
            "a multi question commits `answers`: the exact text of every right option, at least one"
                .into(),
        );
    }
    for (i, answer) in answers.iter().enumerate() {
        if !options.iter().any(|o| same_answer(o, answer)) {
            return Some(format!(
                "`answers`: `{}` is not one of `options`; give the exact text of each right option",
                clip(answer, 80)
            ));
        }
        if answers[..i].iter().any(|a| same_answer(a, answer)) {
            return Some(format!("`answers` lists `{}` twice", clip(answer, 80)));
        }
    }
    if answers.len() == options.len() {
        return Some(
            "every option is in `answers`: a multi question needs at least one wrong option".into(),
        );
    }
    None
}

/// Why a `draw` question is not in order (`docs/learning-system.md` §16), or
/// `None`. The rubric is committed in this call, before any drawing exists:
/// no rubric, no question.
fn draw_problem(ops: &[Op], role: &str, args: &Value) -> Option<String> {
    if !matches!(role, "probe" | "check") {
        return Some(
            "a prediction is not graded, so it can't be a drawing question: ask it as `free` (the learner can still send a sketch with a free answer)"
                .into(),
        );
    }
    for key in ["view", "check", "options", "answers"] {
        if has_arg(args, key) {
            return Some(format!(
                "a draw question takes no `{key}`: it is answered on the scratch pad and judged by its `rubric`"
            ));
        }
    }
    if let Err(why) = crate::drawing::rubric_from(args) {
        return Some(why);
    }
    if has_arg(args, "figure") {
        let id = opt_str(args, "figure").unwrap_or("").trim();
        let drawable = ops.iter().any(|o| {
            matches!(o, Op::Artifact(a) if a.artifact_id == id && a.fallback_svg.to_ascii_lowercase().contains("<svg"))
        });
        if !drawable {
            return Some(format!(
                "`figure` `{}` is not a figure of this session that can lie under a drawing (an artifact with an SVG picture); leave `figure` out for a drawing from scratch",
                clip(id, 80)
            ));
        }
    }
    None
}

/// `draw`: the drawing format is offered to the model this turn
/// ([`offers_draw`]).
fn gate_question(ops: &[Op], state: &SessionState, args: &Value, draw: bool) -> Exec {
    let name = "question_ask";
    let role = opt_str(args, "role").unwrap_or("");
    let allowed: &[&str] = match state.phase {
        Phase::Measure => &["probe"],
        Phase::Teach => &["predict", "check"],
        _ => &[],
    };
    if !allowed.contains(&role) {
        return refuse(
            name,
            format!(
                "role `{role}` isn't available in the {} phase (allowed: {})",
                state.phase.label(),
                allowed.join(", ")
            ),
        );
    }
    // A `multi` question commits `answers` (checked with its options);
    // every other format commits `answer`.
    let format = opt_str(args, "format").unwrap_or("");
    let unkeyed = format != "multi" && req_str(args, "answer").is_err();
    if req_str(args, "prompt").is_err() || unkeyed {
        return refuse(name, "`prompt` and a committed `answer` are required");
    }
    let problem = match format {
        "free" => None,
        "choice" => choice_problem(args),
        "multi" => multi_problem(args),
        "draw" if draw => draw_problem(ops, role, args),
        // A format that is not offered is refused like an unknown one.
        _ => {
            let formats = one_of(question_formats(draw));
            Some(format!("`format` must be {formats}"))
        }
    };
    if let Some(problem) = problem {
        return refuse(name, problem);
    }
    // A level is what the question demands, not how hard it is (§2). Every
    // probe and check carries one.
    if matches!(role, "probe" | "check") {
        let level = args
            .get("level")
            .and_then(Value::as_str)
            .and_then(Level::parse);
        if level.is_none() {
            return refuse(
                name,
                format!("a {role} question needs `level`: explain, use, analyze or design"),
            );
        }
    }
    if role == "probe" {
        match state.starting_point() {
            "new" => {
                return refuse(
                    name,
                    "the learner starts new: no probe questions; their first checks are the measurement",
                )
            }
            "quick" if probe_questions(ops) > QUICK_PROBE_QUESTIONS => {
                return refuse(name, "quick check: at most five probe questions")
            }
            _ => {}
        }
    }
    // A hunted section is taught only after the debrief (§5): exploring first
    // is the point, and the debrief is what corrects what the learner found.
    if state.phase == Phase::Teach && state.hunt_blocks_teaching() {
        return refuse(
            name,
            "this section's hunt isn't debriefed yet: call `hunt_send` first if you haven't, and `debrief_record` once the learner is back; teaching questions wait for the debrief",
        );
    }
    if state.phase == Phase::Teach {
        let node = opt_str(args, "nodeId").unwrap_or("");
        let in_section = state
            .current_section()
            .is_some_and(|s| s.node_ids.iter().any(|n| n == node));
        if !in_section {
            let nodes = state
                .current_section()
                .map(|s| s.node_ids.join(", "))
                .unwrap_or_default();
            return refuse(
                name,
                format!("nodeId `{node}` is not in the current section (its nodes: {nodes})"),
            );
        }
    }
    // Evidence first (§2, §7): the last answer is graded before the next
    // question goes out, or it never reaches the gates, calibration or the
    // learner model.
    if let Some(qid) = ungraded_answer(ops) {
        return refuse(
            name,
            format!(
                "question `{qid}` was answered but has no verdict: call `verdict_record` for it first (the same turn is fine), then ask again"
            ),
        );
    }
    // A repair or a re-check needs a fresh question: the same one again
    // tests the memory of the last attempt. A perceptual drill and a view
    // task repeat one prompt over different examples.
    let perceptual = state
        .current_section()
        .is_some_and(|s| s.mode.as_str() == "perceptual");
    if !perceptual && args.get("view").is_none() {
        let prompt = opt_str(args, "prompt").unwrap_or("");
        if let Some(earlier) = answered_same_prompt(ops, prompt) {
            return refuse(
                name,
                format!(
                    "this exact question was already asked and answered (`{earlier}`): write a fresh one that uses the idea in a new case"
                ),
            );
        }
    }
    Exec::Pause
}

/// The text of a call that the learner reads as written, or that an answer
/// is graded against: what must be final copy (`finalcopy`).
fn final_copy_fields(tool: &str, args: &Value) -> Vec<(&'static str, String)> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    let mut out: Vec<(&'static str, String)> = Vec::new();
    if tool == replay::MESSAGE_SEND {
        out.extend(text(args.get("message")).map(|t| ("message", t)));
        return out;
    }
    for field in ["prompt", "answer", "explanation"] {
        out.extend(text(args.get(field)).map(|t| (field, t)));
    }
    for field in ["options", "answers"] {
        if let Some(items) = args.get(field).and_then(Value::as_array) {
            out.extend(
                items
                    .iter()
                    .filter_map(|o| text(Some(o)))
                    .map(|t| (field, t)),
            );
        }
    }
    // The learner reads a drawing's criteria once it is graded.
    if let Some(rubric) = args.get("rubric").and_then(Value::as_array) {
        out.extend(
            rubric
                .iter()
                .filter_map(|c| text(c.get("criterion")))
                .map(|t| ("rubric", t)),
        );
    }
    out.extend(text(args.pointer("/view/task")).map(|t| ("view.task", t)));
    out
}

/// Why `call` isn't final copy, or `None`. A call that repeats, unchanged,
/// the text this check refused last time goes through: the words are then
/// the author's choice (a quotation, say), and a refusal never loops.
fn final_copy_refusal(ops: &[Op], call: &ToolCall) -> Option<String> {
    let fields = final_copy_fields(&call.name, &call.arguments);
    let (field, found) = fields
        .iter()
        .find_map(|(field, text)| crate::finalcopy::false_start(text).map(|s| (*field, s)))?;
    let previous = ops.iter().rev().find_map(|o| match o {
        Op::Tool(t) if t.name == call.name && t.result.is_none() && t.call_id != call.id => Some(t),
        _ => None,
    });
    let resent = previous.is_some_and(|p| {
        final_copy_fields(&p.name, &p.args) == fields
            && ops.iter().any(|o| {
                matches!(o, Op::Tool(t) if t.call_id == p.call_id
                    && t.result.as_ref().is_some_and(|r| r.is_error
                        && r.content.contains(crate::finalcopy::REFUSAL)))
            })
    });
    if resent {
        return None;
    }
    Some(format!(
        "{}: `{field}` holds a false start (\"{found}\"). What you write in a call can't be revised, and it is read exactly as written. Work it out before the call, then make the call again with every field clean; nothing was shown. If those words belong in the text as they stand (a quotation), send the same call again unchanged and it goes through.",
        crate::finalcopy::REFUSAL
    ))
}

fn gate_choice(args: &Value) -> Exec {
    if req_str(args, "question").is_err() {
        return refuse("choice_ask", "missing `question`");
    }
    let n = args
        .get("options")
        .and_then(Value::as_array)
        .map_or(0, |a| a.iter().filter(|v| v.is_string()).count());
    if n == 0 {
        return refuse("choice_ask", "`options` must list at least one option");
    }
    Exec::Pause
}

fn same_answer(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// A JSON array of strings, trimmed and without empties (a hunt return's
/// `links` and `files`; the UI sends only non-empty ones anyway).
fn string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The learner-side message that brings a hunt's return into the conversation
/// (§5). Everything is optional: a tip remembered without its source is still
/// what they learned, so an empty return is a return too.
fn hunt_return_text(send: &HuntSendOp, notes: &str, links: &[String], files: &[String]) -> String {
    let mut text = format!(
        "[hunt return] The learner is back from the hunt `{}` (section `{}`).\nHunt question: {}",
        send.hunt_id, send.section_id, send.question
    );
    if !notes.is_empty() {
        text.push_str(&format!("\nNotes: {notes}"));
    }
    if !links.is_empty() {
        text.push_str(&format!("\nLinks: {}", links.join(", ")));
    }
    if !files.is_empty() {
        text.push_str(&format!(
            "\nFiles (names only; unreadable ones reach you by name): {}",
            files.join(", ")
        ));
    }
    if notes.is_empty() && links.is_empty() && files.is_empty() {
        text.push_str(
            "\nThey brought nothing written back: debrief what they found in their own words.",
        );
    }
    text.push_str("\nDebrief it with `debrief_record` before teaching this section.");
    text
}

/// Whether the learner answered question `qid` with "I don't know" (its
/// outcome was recorded when the answer was sent).
fn answered_dont_know(ops: &[Op], qid: &str) -> bool {
    ops.iter().any(|o| match o {
        Op::Tool(t) if t.call_id == qid => t.result.as_ref().is_some_and(|r| {
            !r.is_error
                && serde_json::from_str::<Value>(&r.content)
                    .ok()
                    .and_then(|v| v.get("dontKnow").and_then(Value::as_bool))
                    == Some(true)
        }),
        _ => false,
    })
}

/// Whether an earlier `verdict_record` on question `qid` already succeeded.
fn already_graded(ops: &[Op], qid: &str) -> bool {
    let calls: HashSet<&str> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Tool(t)
                if t.name == "verdict_record"
                    && t.result.is_none()
                    && opt_str(&t.args, "questionId") == Some(qid) =>
            {
                Some(t.call_id.as_str())
            }
            _ => None,
        })
        .collect();
    ops.iter().any(|o| {
        matches!(o, Op::Tool(t) if calls.contains(t.call_id.as_str())
            && t.result.as_ref().is_some_and(|r| !r.is_error))
    })
}

/// The learner's answer to question `qid`, parsed: `None` while it is open,
/// refused, or set aside for a comment.
fn question_answer(ops: &[Op], qid: &str) -> Option<Value> {
    ops.iter().rev().find_map(|o| match o {
        Op::Tool(t) if t.call_id == qid => {
            let result = t.result.as_ref().filter(|r| !r.is_error)?;
            let answer: Value = serde_json::from_str(&result.content).ok()?;
            (answer.get("setAside").and_then(Value::as_bool) != Some(true)).then_some(answer)
        }
        _ => None,
    })
}

/// The `question_ask` calls in the log, oldest first.
fn question_calls(ops: &[Op]) -> impl DoubleEndedIterator<Item = &ToolOp> {
    ops.iter().filter_map(|o| match o {
        Op::Tool(t) if t.name == "question_ask" && t.result.is_none() => Some(t),
        _ => None,
    })
}

/// The latest answered probe or check that still waits for the tutor's
/// verdict. Choice answers and "I don't know" are graded by code; a
/// prediction needs no verdict.
fn ungraded_answer(ops: &[Op]) -> Option<&str> {
    let (question, answer) = question_calls(ops)
        .rev()
        .find_map(|t| question_answer(ops, &t.call_id).map(|a| (t, a)))?;
    let graded_by_code = answer.get("verdict").is_some()
        || answer.get("dontKnow").and_then(Value::as_bool) == Some(true);
    let needs_verdict = matches!(opt_str(&question.args, "role"), Some("probe" | "check"));
    (needs_verdict && !graded_by_code && !already_graded(ops, &question.call_id))
        .then_some(question.call_id.as_str())
}

/// The answer that waits for a verdict is a drawing. Its verdict needs
/// `criteria` whether or not this screen can still take a drawing.
fn drawing_owed(ops: &[Op]) -> bool {
    ungraded_answer(ops).is_some_and(|id| {
        question_calls(ops).any(|t| t.call_id == id && opt_str(&t.args, "format") == Some("draw"))
    })
}

/// An earlier question with the same prompt that the learner answered.
fn answered_same_prompt<'a>(ops: &'a [Op], prompt: &str) -> Option<&'a str> {
    question_calls(ops)
        .find(|t| {
            opt_str(&t.args, "prompt").is_some_and(|p| same_answer(p, prompt))
                && question_answer(ops, &t.call_id).is_some()
        })
        .map(|t| t.call_id.as_str())
}

/// What a drawing question's answer without a picture is told.
const DRAW_NEEDS_PICTURE: &str =
    "draw your answer on the scratch pad and send it with this question, or choose \"I don't know\"";

/// The learner's picks on a `multi` question, as the option texts in option
/// order: `payload.answers`, at least one, each of them an option.
fn multi_picks(args: &Value, payload: &Value) -> Result<Vec<String>, Error> {
    let options = string_items(args, "options").unwrap_or_default();
    let picks = string_items(payload, "answers").unwrap_or_default();
    if picks.is_empty() {
        return Err(Error::Invalid(
            "select every option that applies, or choose \"I don't know\"".into(),
        ));
    }
    for pick in &picks {
        if !options.iter().any(|o| same_answer(o, pick)) {
            return Err(Error::Invalid(format!(
                "`{}` is not one of the options",
                clip(pick, 80)
            )));
        }
    }
    Ok(options
        .iter()
        .filter(|o| picks.iter().any(|p| same_answer(p, o)))
        .map(|o| (*o).to_owned())
        .collect())
}

/// Grade a `multi` answer against the committed set (§4.12): every right
/// option and no wrong one is `correct`; only right options with at least
/// one missed is `partial`; any wrong option chosen is `wrong`. Returns the
/// verdict, the right options not chosen and the wrong options chosen.
fn multi_verdict(args: &Value, chosen: &[String]) -> (&'static str, Vec<String>, Vec<String>) {
    let options = string_items(args, "options").unwrap_or_default();
    let committed = string_items(args, "answers").unwrap_or_default();
    let right = |o: &str| committed.iter().any(|a| same_answer(a, o));
    let picked = |o: &str| chosen.iter().any(|c| same_answer(c, o));
    let mut missed = Vec::new();
    let mut wrongly = Vec::new();
    for option in options {
        match (right(option), picked(option)) {
            (true, false) => missed.push(option.to_owned()),
            (false, true) => wrongly.push(option.to_owned()),
            _ => {}
        }
    }
    let verdict = if !wrongly.is_empty() {
        "wrong"
    } else if missed.is_empty() {
        "correct"
    } else {
        "partial"
    };
    (verdict, missed, wrongly)
}

/// Build the tool result for a learner's answer. `choice` and `multi`
/// questions are graded here, by code; a `draw` question needs a picture
/// with the answer; "I don't know" carries no confidence and is never wrong.
pub(crate) fn answer_result(
    name: &str,
    call_id: &str,
    args: &Value,
    payload: &Value,
) -> Result<Value, Error> {
    let answer = payload
        .get("answer")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name == "choice_ask" {
        if answer.is_empty() {
            return Err(Error::Invalid("choose an option or write your own".into()));
        }
        return Ok(json!({ "answer": answer }));
    }
    let dont_know = payload
        .get("dontKnow")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sketches = crate::attachments::sketches(payload)?;
    let format = args.get("format").and_then(Value::as_str).unwrap_or("");
    let drawn = sketches.iter().any(|s| s.on == "answer");
    // A `multi` answer is the options picked; a `draw` answer is a picture
    // (typed text may ride with it); any other needs text or a drawing.
    let chosen = if format == "multi" && !dont_know {
        Some(multi_picks(args, payload)?)
    } else {
        None
    };
    if !dont_know && format == "draw" && !drawn {
        return Err(Error::Invalid(DRAW_NEEDS_PICTURE.into()));
    }
    if !dont_know && chosen.is_none() && answer.is_empty() && !drawn {
        return Err(Error::Invalid(
            "write an answer, or choose \"I don't know\"".into(),
        ));
    }
    let thinking = payload
        .get("thinking")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let mut out = json!({
        "questionId": call_id,
        "answer": if dont_know { "" } else { answer },
        "thinking": thinking,
        "dontKnow": dont_know,
    });
    if let Some(t) = payload
        .get("thinkingWhileReading")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
    {
        out["thinkingWhileReading"] = json!(t.trim());
    }
    if !sketches.is_empty() {
        out["sketches"] = crate::attachments::sketches_json(&sketches);
    }
    if !dont_know {
        if let Some(c) = payload.get("confidence").and_then(Value::as_f64) {
            out["confidence"] = json!(c.clamp(0.0, 100.0).round() as u8);
        }
    }
    if let Some(chosen) = &chosen {
        let (verdict, missed, wrongly) = multi_verdict(args, chosen);
        out["answer"] = json!(chosen.join("; "));
        out["answers"] = json!(chosen);
        out["verdict"] = json!(verdict);
        out["missed"] = json!(missed);
        out["wronglyChosen"] = json!(wrongly);
    }
    if format == "choice" && !dont_know {
        let committed = args.get("answer").and_then(Value::as_str).unwrap_or("");
        let verdict = if same_answer(answer, committed) {
            "correct"
        } else {
            "wrong"
        };
        out["verdict"] = json!(verdict);
    }
    Ok(out)
}

/// `carryOver` of the latest accepted `section_done`.
fn carry_over(ops: &[Op]) -> String {
    let mut accepted: HashSet<&str> = HashSet::new();
    for op in ops.iter().rev() {
        if let Op::Tool(t) = op {
            if t.name != "section_done" {
                continue;
            }
            match &t.result {
                Some(r) if !r.is_error => {
                    accepted.insert(t.call_id.as_str());
                }
                None if accepted.contains(t.call_id.as_str()) => {
                    return opt_str(&t.args, "carryOver").unwrap_or("").to_owned();
                }
                _ => {}
            }
        }
    }
    String::new()
}

/// Why a section may not close yet, or `Ok` when its gates are met: a known
/// section needs one passing check at its target level until a miss refutes
/// it (§4); every other section needs every node passed *and* one passing
/// check at the target level (§2). That check must also be a re-check of an
/// idea checked earlier in the session
/// ([`SessionState::section_rechecked_at`]): the first check of an idea
/// follows its explanation at once and shows little. A known section taught
/// nothing here, and a merge's revision section re-checks ideas taught days
/// ago, so both are exempt. Older sections have no level, so the level rules
/// can't apply to them.
fn close_problems(state: &SessionState, section: &Section) -> Result<(), String> {
    let known = section.assumed_known && !state.known_refuted.contains(&section.id);
    if !known {
        let missing: Vec<&str> = section
            .node_ids
            .iter()
            .filter(|n| !state.node_passed(n))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "these nodes have no passing check question yet: {}",
                missing.join(", ")
            ));
        }
    }
    match section.target_level {
        Some(target) => {
            if !state.section_passed_at(section, target) {
                return Err(format!(
                    "no passing check in this section is at `{}` or above, its target level",
                    target.as_str()
                ));
            }
            if !known && !section.revision && !state.section_rechecked_at(section, target) {
                let level = target.as_str();
                return Err(if section.node_ids.len() > 1 {
                    format!(
                        "no passing check at `{level}` or above is a delayed re-check yet: each was its idea's first check, or came straight after it. The section closes on a delayed re-check: a fresh question at `{level}` or above on an idea of this section that was checked earlier, with at least one other question answered in between"
                    )
                } else {
                    format!(
                        "the only passing check at `{level}` or above was the idea's first check, asked right after it was taught. The section closes on a re-check: one more fresh question at `{level}` or above on it, in a new case"
                    )
                });
            }
        }
        None if known && !section.node_ids.iter().any(|n| state.node_passed(n)) => {
            // A known section still needs one passing check, even when the
            // plan predates levels.
            return Err(
                "a known section needs one passing check at its target level before it closes"
                    .to_owned(),
            );
        }
        None => {}
    }
    Ok(())
}

/// The section keys the `levels`, `plan_controls` and `known_section` blocks
/// read. Always set: a flag that is off drops its block, so nothing is
/// evaluated, and an absent section gets empty defaults.
fn set_section_level_values(values: &mut TemplateValues, section: Option<&Section>) {
    values.set(
        "section.targetLevel",
        section
            .and_then(|s| s.target_level)
            .map_or("(none)", Level::as_str),
    );
    values.set(
        "section.knownNote",
        section.map(|s| s.known_note.clone()).unwrap_or_default(),
    );
    values.set(
        "section.learnerNote",
        section.map(|s| s.learner_note.clone()).unwrap_or_default(),
    );
    // Overwritten for the section being taught ([`recheck_status`]).
    values.set("section.recheck", "(none)");
}

/// Where the section stands on the delayed re-check its exit needs
/// ([`close_problems`]), in words the tutor can act on. Shown with the
/// section header so the tutor asks the re-check itself instead of learning
/// about it from a refused `section_done`.
fn recheck_status(state: &SessionState, section: &Section) -> String {
    let Some(target) = section.target_level else {
        return "(none)".to_owned();
    };
    let level = target.as_str();
    if section.assumed_known && !state.known_refuted.contains(&section.id) {
        return "not needed: one passing check at the target level closes a known section"
            .to_owned();
    }
    if section.revision {
        return "not needed: every check in a revision section is already a delayed one".to_owned();
    }
    if state.section_rechecked_at(section, target) {
        return "done".to_owned();
    }
    if section.node_ids.len() > 1 {
        format!(
            "still owed. Before `section_done`, ask a fresh question at `{level}` or above on an idea of this section that was checked earlier, with at least one other question answered in between"
        )
    } else {
        format!(
            "still owed. Before `section_done`, ask one more fresh question at `{level}` or above on the idea, in a new case, after its first check"
        )
    }
}

fn section_nodes(state: &SessionState, ids: &[String]) -> String {
    let nodes = state.plan.as_ref().map(|p| &p.nodes);
    ids.iter()
        .map(|id| {
            let node = nodes.and_then(|ns| ns.iter().find(|n| &n.id == id));
            let mark = if state.node_passed(id) { " ✓" } else { "" };
            match node {
                Some(n) => format!("`{}` {} ({}){mark}", n.id, n.title, n.kind.as_str()),
                None => format!("`{id}`{mark}"),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn non_empty(s: &str, fallback: &str) -> String {
    if s.trim().is_empty() {
        fallback.to_owned()
    } else {
        s.to_owned()
    }
}

fn days_until(date: &str) -> Option<i64> {
    let d = chrono::NaiveDate::parse_from_str(date.get(..10)?, "%Y-%m-%d").ok()?;
    Some((d - chrono::Utc::now().date_naive()).num_days())
}

/// The secret strings of one credential: the key, or the access and refresh
/// tokens. Not the type tag, account, domain or expiry, which are ordinary
/// text and are shown in Settings anyway.
fn credential_secrets(c: &providers::Credential) -> Vec<&str> {
    match c {
        providers::Credential::ApiKey { key } => vec![key.as_str()],
        providers::Credential::Workbuddy(s) => vec![&s.access_token, &s.refresh_token],
        providers::Credential::ClaudeCode(s) => vec![&s.access_token, &s.refresh_token],
        providers::Credential::Codex(s) => vec![&s.access_token, &s.refresh_token],
    }
}

/// Largest total size (serialized JSON) of one assistant message's native
/// blocks that is persisted: 1 MiB, several times a full 64k-token reasoning
/// block with its signature, so a real reply is never touched; it stops a
/// runaway or malformed block from bloating the synced op log.
const MAX_NATIVE_BYTES: usize = 1024 * 1024;

/// The native blocks to persist: all of them, or none when together they pass
/// [`MAX_NATIVE_BYTES`]. All or none, because a wire that replays reasoning
/// accepts it only complete and unmodified (consecutive signed thinking
/// blocks). The readable `thinking` text is stored separately and kept, and
/// replay then sends the message without native blocks, as it does when a
/// session continues on another wire.
pub(crate) fn capped_native(native: &[ContentBlock], session_id: &str) -> Vec<ContentBlock> {
    let size: usize = native
        .iter()
        .map(|b| serde_json::to_vec(b).map_or(0, |v| v.len()))
        .sum();
    if size <= MAX_NATIVE_BYTES {
        return native.to_vec();
    }
    tracing::warn!(
        session = session_id,
        bytes = size,
        blocks = native.len(),
        "native reasoning blocks over the persistence cap were dropped"
    );
    Vec::new()
}

/// From this length on a secret is replaced wherever it occurs.
const REDACT_ANYWHERE: usize = 8;

/// Replace each non-empty secret in `text` with `[redacted]`, whatever its
/// length. A secret of [`REDACT_ANYWHERE`] or more characters is replaced
/// wherever it occurs (inside a URL, a header, a longer token). A shorter one
/// would match inside ordinary words (a key `abc` in "abcde"), so it is
/// replaced only where it stands alone: no letter, digit, `-` or `_` directly
/// before or after it. A very short secret that is also a word ("a") is still
/// redacted where that word stands alone — the price of never echoing it.
/// Matches are found on the original text, so one secret's replacement can't
/// be matched by another.
fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let token = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let mut hits: Vec<(usize, usize)> = Vec::new();
    for s in secrets.iter().filter(|s| !s.is_empty()) {
        let anywhere = s.chars().count() >= REDACT_ANYWHERE;
        for (at, _) in text.match_indices(s.as_str()) {
            let end = at + s.len();
            let alone = !text[..at].chars().next_back().is_some_and(token)
                && !text[end..].chars().next().is_some_and(token);
            if anywhere || alone {
                hits.push((at, end));
            }
        }
    }
    if hits.is_empty() {
        return text.to_owned();
    }
    hits.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, end) in hits {
        if end <= done {
            continue;
        }
        if at >= done {
            out.push_str(&text[done..at]);
            out.push_str("[redacted]");
        }
        // An overlapping hit extends the redacted span.
        done = end;
    }
    out.push_str(&text[done..]);
    out
}

pub(crate) fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_blocks_over_the_cap_are_dropped_whole() {
        let block = |bytes: usize| ContentBlock::Native {
            wire: providers::Wire::AnthropicMessages,
            raw: json!({ "type": "thinking", "thinking": "t".repeat(bytes), "signature": "s" }),
            at: 0,
        };
        let small = vec![block(1000), block(2000)];
        assert_eq!(capped_native(&small, "s1"), small);
        // Each block alone fits; together they pass the cap: none is kept.
        let big = vec![block(MAX_NATIVE_BYTES / 2), block(MAX_NATIVE_BYTES / 2)];
        assert!(capped_native(&big, "s1").is_empty());
        assert!(capped_native(&[], "s1").is_empty());
    }

    #[test]
    fn every_secret_is_redacted_and_short_ones_only_where_they_stand_alone() {
        let secrets: Vec<String> = ["sk-live-0123456789abcdef", "tok12", "ab", "x", ""]
            .map(str::to_owned)
            .to_vec();
        let r = |t: &str| redact_secrets(t, &secrets);
        // Long: everywhere, also inside a URL or a longer token.
        assert_eq!(
            r("GET /v1?key=sk-live-0123456789abcdef&x=1 (Bearer sk-live-0123456789abcdefZZ)"),
            "GET /v1?key=[redacted]&[redacted]=1 (Bearer [redacted]ZZ)"
        );
        // Short (under 8): a standalone occurrence goes, even 1–2 characters...
        assert_eq!(
            r("401: invalid key 'tok12'; header=ab"),
            "401: invalid key '[redacted]'; header=[redacted]"
        );
        assert_eq!(r("key=x."), "key=[redacted].");
        // ...but never a piece of an ordinary word or identifier.
        let plain = "about tabs: tok123 and xylophone, max_ab ab-c";
        assert_eq!(r(plain), plain);
        // Overlapping secrets collapse into one span; non-ASCII text is safe.
        let overlap = vec!["abcdefgh12".to_owned(), "gh12345678".to_owned()];
        assert_eq!(
            redact_secrets("é abcdefgh12345678 é", &overlap),
            "é [redacted] é"
        );
        assert_eq!(redact_secrets("nothing here", &[]), "nothing here");
    }

    #[test]
    fn choice_answers_are_graded_by_code_and_dont_know_is_never_wrong() {
        let args = json!({"format":"choice","options":["3 V","6 V"],"answer":"6 V"});
        let r = answer_result(
            "question_ask",
            "q1",
            &args,
            &json!({"answer":" 6  v","thinking":"ratio","confidence":80}),
        )
        .unwrap();
        assert_eq!(r["verdict"], "correct");
        assert_eq!(r["questionId"], "q1");
        let r = answer_result(
            "question_ask",
            "q1",
            &args,
            &json!({"answer":"3 V","thinking":""}),
        )
        .unwrap();
        assert_eq!(r["verdict"], "wrong");
        let r = answer_result(
            "question_ask",
            "q1",
            &args,
            &json!({"dontKnow":true,"confidence":90}),
        )
        .unwrap();
        assert!(r.get("verdict").is_none() && r.get("confidence").is_none());
        assert!(answer_result("question_ask", "q1", &args, &json!({"answer":""})).is_err());
        let free = json!({"format":"free","answer":"x"});
        assert!(
            answer_result("question_ask", "q", &free, &json!({"answer":"y"}))
                .unwrap()
                .get("verdict")
                .is_none()
        );
    }

    #[test]
    fn a_sketch_travels_with_the_answer_and_can_be_the_answer() {
        let free = json!({"format":"free","answer":"x"});
        let sketch = |on: &str| {
            json!({ "in": on, "attachment": {
                "kind": "image", "path": "attachments/2026/01ABC.png", "mediaType": "image/png",
            }})
        };
        // An answer drawn instead of typed is accepted.
        let r = answer_result(
            "question_ask",
            "q",
            &free,
            &json!({"answer":"","sketches":[sketch("answer")]}),
        )
        .unwrap();
        assert_eq!(
            r["sketches"],
            json!([{ "in": "answer", "path": "attachments/2026/01ABC.png" }])
        );
        // A drawing with the reasoning does not stand in for the answer.
        assert!(answer_result(
            "question_ask",
            "q",
            &free,
            &json!({"answer":"","sketches":[sketch("reasoning")]})
        )
        .is_err());
        // Only repo-shaped image paths, one per place, only the two places.
        let escape = json!({ "in": "answer", "attachment": { "kind": "image", "path": "../../secret.png" } });
        for bad in [
            json!([escape]),
            json!([sketch("answer"), sketch("answer")]),
            json!([sketch("margin")]),
        ] {
            assert!(answer_result(
                "question_ask",
                "q",
                &free,
                &json!({"answer":"y","sketches":bad})
            )
            .is_err());
        }
    }

    #[test]
    fn question_gates_follow_the_phase() {
        let measure = SessionState::default();
        let ops: Vec<Op> = Vec::new();
        let probe = json!({"role":"probe","level":"use","format":"free","prompt":"p","answer":"a"});
        assert!(matches!(
            gate_question(&ops, &measure, &probe, false),
            Exec::Pause
        ));
        let check = json!({"role":"check","level":"use","nodeId":"n","format":"free","prompt":"p","answer":"a"});
        assert!(matches!(
            gate_question(&ops, &measure, &check, false),
            Exec::Done { is_error: true, .. }
        ));
        let bad_choice = json!({"role":"probe","level":"use","format":"choice","options":["a","b"],"prompt":"p","answer":"c"});
        assert!(matches!(
            gate_question(&ops, &measure, &bad_choice, false),
            Exec::Done { is_error: true, .. }
        ));
        // A probe without a level is refused, and the error names the levels.
        let unlevelled = json!({"role":"probe","format":"free","prompt":"p","answer":"a"});
        match gate_question(&ops, &measure, &unlevelled, false) {
            Exec::Done { content, is_error } => {
                assert!(is_error);
                assert!(content.contains("`level`"), "{content}");
                assert!(content.contains("analyze"), "{content}");
            }
            Exec::Pause => panic!("a probe without a level must be refused"),
        }
        // A predict question may go without one.
        let teach = teach_state();
        let predict =
            json!({"role":"predict","nodeId":"n1","format":"free","prompt":"p","answer":"a"});
        assert!(matches!(
            gate_question(&ops, &teach, &predict, false),
            Exec::Pause
        ));
        // A check question may not.
        let check = json!({"role":"check","nodeId":"n1","format":"free","prompt":"p","answer":"a"});
        match gate_question(&ops, &teach, &check, false) {
            Exec::Done { content, is_error } => {
                assert!(is_error);
                assert!(content.contains("`level`"), "{content}");
            }
            Exec::Pause => panic!("a check without a level must be refused"),
        }
    }

    fn test_section(target_level: Option<Level>, assumed_known: bool) -> Section {
        Section {
            id: "s1".into(),
            title: "S".into(),
            node_ids: vec!["n1".into(), "n2".into()],
            mode: crate::state::Kind::Mechanism,
            style: "socratic".into(),
            plugins: vec![],
            notes: String::new(),
            exit: String::new(),
            desktop_only: false,
            needs_install: vec![],
            target_level,
            assumed_known,
            known_note: String::new(),
            learner_note: String::new(),
            hunt: None,
            revision: false,
        }
    }

    /// A teach-phase state on one section with two nodes.
    fn teach_state() -> SessionState {
        let section = test_section(Some(Level::Use), false);
        SessionState {
            phase: Phase::Teach,
            plan: Some(crate::state::Plan {
                version: 1,
                goal: "g".into(),
                approach: "a".into(),
                depth: "solid".into(),
                explore: "off".into(),
                minutes_per_sitting: None,
                style: String::new(),
                nodes: vec![],
                sections: vec![section],
                tracks: vec![],
            }),
            current_section: Some("s1".into()),
            ..Default::default()
        }
    }

    /// A passing check at `level` on `node`, answered after every check
    /// already in `state`.
    fn passed(state: &mut SessionState, node: &str, level: Option<Level>) {
        let place = state.answered_order.len() as u32 + 1;
        let question_id = format!("q{place}-{node}");
        state.answered_order.insert(question_id.clone(), place);
        state
            .checks
            .entry(node.to_owned())
            .or_default()
            .push(crate::state::CheckVerdict {
                node_id: node.to_owned(),
                question_id,
                verdict: "correct".into(),
                level,
            });
    }

    #[test]
    fn section_done_needs_a_passing_check_at_the_target_level() {
        let mut state = teach_state();
        let section = state.current_section().unwrap().clone();
        // Every node passed, but only at `explain`: the target level is `use`.
        passed(&mut state, "n1", Some(Level::Explain));
        passed(&mut state, "n2", Some(Level::Explain));
        let why = close_problems(&state, &section).unwrap_err();
        assert!(why.contains("`use`"), "the refusal names the level: {why}");
        // A later check of n1 at the target level closes it: n2's check lies
        // between it and n1's first.
        passed(&mut state, "n1", Some(Level::Use));
        assert!(close_problems(&state, &section).is_ok());

        // A wrong answer above the level doesn't count.
        let mut wrong = teach_state();
        wrong.checks.insert(
            "n1".into(),
            vec![crate::state::CheckVerdict {
                node_id: "n1".into(),
                question_id: "q1".into(),
                verdict: "wrong".into(),
                level: Some(Level::Design),
            }],
        );
        assert!(
            close_problems(&wrong, &wrong.current_section().unwrap().clone())
                .unwrap_err()
                .contains("no passing check")
        );
    }

    #[test]
    fn the_target_level_check_must_be_a_delayed_recheck() {
        // Each idea checked once at the target level, straight after it was
        // taught: nothing shows the learner still holds it a step later.
        let mut state = teach_state();
        let section = state.current_section().unwrap().clone();
        passed(&mut state, "n1", Some(Level::Use));
        passed(&mut state, "n2", Some(Level::Use));
        let why = close_problems(&state, &section).unwrap_err();
        assert!(why.contains("delayed re-check"), "{why}");
        assert!(why.contains("`use`"), "the refusal names the level: {why}");

        // Asking n2 again at once puts nothing between its two checks.
        let mut at_once = state.clone();
        passed(&mut at_once, "n2", Some(Level::Use));
        assert!(close_problems(&at_once, &section).is_err());
        // n1 again does: n2's check was answered in between.
        passed(&mut state, "n1", Some(Level::Use));
        assert!(close_problems(&state, &section).is_ok());

        // A re-check below the target level is not the exit.
        let mut low = teach_state();
        passed(&mut low, "n1", Some(Level::Use));
        passed(&mut low, "n2", Some(Level::Use));
        passed(&mut low, "n1", Some(Level::Explain));
        assert!(close_problems(&low, &section).is_err());

        // A section of one idea has nothing to put in between: its second
        // check at the level is enough, its first is not.
        let mut one = teach_state();
        one.plan.as_mut().unwrap().sections[0].node_ids = vec!["n1".into()];
        let section = one.current_section().unwrap().clone();
        passed(&mut one, "n1", Some(Level::Use));
        let why = close_problems(&one, &section).unwrap_err();
        assert!(why.contains("one more fresh question"), "{why}");
        passed(&mut one, "n1", Some(Level::Use));
        assert!(close_problems(&one, &section).is_ok());

        // A merge's revision section re-checks ideas taught in other
        // sessions: the first check here is already the delayed one.
        let mut merge = teach_state();
        merge.plan.as_mut().unwrap().sections[0].revision = true;
        let section = merge.current_section().unwrap().clone();
        passed(&mut merge, "n1", Some(Level::Use));
        passed(&mut merge, "n2", Some(Level::Use));
        assert!(close_problems(&merge, &section).is_ok());
    }

    #[test]
    fn known_sections_close_on_one_check_until_refuted() {
        let mut state = teach_state();
        state.plan.as_mut().unwrap().sections[0].assumed_known = true;
        let section = state.current_section().unwrap().clone();
        // Nothing passed: a known section still refuses without one check.
        assert!(close_problems(&state, &section).is_err());
        passed(&mut state, "n2", Some(Level::Use));
        // One node passed at the target level closes it, though n1 has none.
        assert!(close_problems(&state, &section).is_ok());
        // After a miss, the normal per-node rule is back.
        state.known_refuted = vec!["s1".into()];
        let why = close_problems(&state, &section).unwrap_err();
        assert!(why.contains("no passing check"), "{why}");

        // Older sections have no level: the level rule doesn't apply, and an
        // older plan can't have a known section, so both nodes are needed.
        let mut old = teach_state();
        old.plan.as_mut().unwrap().sections[0].target_level = None;
        passed(&mut old, "n1", None);
        passed(&mut old, "n2", None);
        let section = old.current_section().unwrap().clone();
        assert!(close_problems(&old, &section).is_ok());
    }

    /// The ops a probe question leaves in the log: the call with its args.
    fn probe_calls(n: usize) -> Vec<Op> {
        (0..n)
            .map(|i| {
                Op::Tool(ToolOp {
                    op_id: op_id(),
                    at: now_iso(),
                    call_id: format!("p{i}"),
                    name: "question_ask".into(),
                    args: json!({"role":"probe","level":"use","format":"free","prompt":"p","answer":"a"}),
                    result: None,
                    agent: None,
                    plugin: None,
                    platforms: None,
                })
            })
            .collect()
    }

    #[test]
    fn starting_point_new_refuses_probe_questions_and_quick_limits_them() {
        let probe = json!({"role":"probe","level":"use","format":"free","prompt":"p","answer":"a"});

        let new = SessionState {
            goal: Some(json!({ "purpose": "curiosity", "startingPoint": "new" })),
            ..Default::default()
        };
        match gate_question(&[], &new, &probe, false) {
            Exec::Done { content, is_error } => {
                assert!(is_error);
                assert!(content.contains("starts new"), "{content}");
            }
            Exec::Pause => panic!("new must refuse probe questions"),
        }

        let quick = SessionState {
            goal: Some(json!({ "purpose": "curiosity", "startingPoint": "quick" })),
            ..Default::default()
        };
        // Five probe calls in the log, this one being the fifth.
        assert!(matches!(
            gate_question(&probe_calls(5), &quick, &probe, false),
            Exec::Pause
        ));
        // The sixth is refused.
        match gate_question(&probe_calls(6), &quick, &probe, false) {
            Exec::Done { content, is_error } => {
                assert!(is_error);
                assert!(content.contains("at most five"), "{content}");
            }
            Exec::Pause => panic!("the sixth quick probe must be refused"),
        }

        // The default starting point is unchanged: no limit.
        assert!(matches!(
            gate_question(&probe_calls(9), &SessionState::default(), &probe, false),
            Exec::Pause
        ));

        // A refused probe (an error result) spends no budget.
        let mut six = probe_calls(6);
        six.push(Op::Tool(ToolOp {
            op_id: op_id(),
            at: now_iso(),
            call_id: "p0".into(),
            name: "question_ask".into(),
            args: Value::Null,
            result: Some(ToolResultValue {
                content: "refused".into(),
                is_error: true,
            }),
            agent: None,
            plugin: None,
            platforms: None,
        }));
        assert!(matches!(
            gate_question(&six, &quick, &probe, false),
            Exec::Pause
        ));
    }

    #[test]
    fn the_next_question_waits_for_the_last_verdict_and_must_be_fresh() {
        let op = |call_id: &str, name: &str, args: Value, result: Option<&str>| {
            Op::Tool(ToolOp {
                op_id: op_id(),
                at: now_iso(),
                call_id: call_id.into(),
                name: name.into(),
                args,
                result: result.map(|content| ToolResultValue {
                    content: content.into(),
                    is_error: false,
                }),
                agent: None,
                plugin: None,
                platforms: None,
            })
        };
        let question = |role: &str, prompt: &str| json!({"role":role,"level":"use","nodeId":"n1","format":"free","prompt":prompt,"answer":"3 kΩ"});
        let answered = |role: &str, answer: &str| {
            vec![
                op("q1", "question_ask", question(role, "Find R1."), None),
                op("q1", "question_ask", Value::Null, Some(answer)),
            ]
        };
        let gate = |ops: &[Op], args: &Value| gate_question(ops, &teach_state(), args, false);
        let refusal = |ops: &[Op], args: &Value| match gate(ops, args) {
            Exec::Done { content, is_error } => {
                assert!(is_error);
                content
            }
            Exec::Pause => String::new(),
        };
        let fresh = question("check", "Find R2.");

        // An answered check with no verdict holds the next question back.
        let mut ops = answered("check", r#"{"answer":"4 kΩ","confidence":70}"#);
        let why = refusal(&ops, &fresh);
        assert!(
            why.contains("`q1` was answered but has no verdict"),
            "{why}"
        );

        // Graded: a fresh question goes out, the same one again does not.
        ops.push(op(
            "v1",
            "verdict_record",
            json!({"questionId":"q1","verdict":"wrong"}),
            None,
        ));
        ops.push(op(
            "v1",
            "verdict_record",
            Value::Null,
            Some("Verdict recorded."),
        ));
        assert_eq!(refusal(&ops, &fresh), "");
        let why = refusal(&ops, &question("check", "find  r1."));
        assert!(why.contains("already asked and answered (`q1`)"), "{why}");

        // Neither gate applies to an answer the app graded, a prediction, or
        // a question the learner set aside (which may be asked again).
        for (role, answer) in [
            ("check", r#"{"answer":"","dontKnow":true}"#),
            (
                "check",
                r#"{"answer":"3 kΩ","confidence":70,"verdict":"correct"}"#,
            ),
            ("predict", r#"{"answer":"4 kΩ","confidence":70}"#),
        ] {
            assert_eq!(
                refusal(&answered(role, answer), &fresh),
                "",
                "{role} {answer}"
            );
        }
        let aside = answered("check", r#"{"setAside":true,"note":"…"}"#);
        assert_eq!(refusal(&aside, &question("check", "Find R1.")), "");
    }

    #[test]
    fn a_false_start_is_refused_once_and_an_unchanged_resend_goes_through() {
        let op = |call_id: &str, name: &str, args: Value, result: Option<(&str, bool)>| {
            Op::Tool(ToolOp {
                op_id: op_id(),
                at: now_iso(),
                call_id: call_id.into(),
                name: name.into(),
                args,
                result: result.map(|(content, is_error)| ToolResultValue {
                    content: content.into(),
                    is_error,
                }),
                agent: None,
                plugin: None,
                platforms: None,
            })
        };
        let call = |id: &str, name: &str, args: &Value| ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.clone(),
        };
        let question = |answer: &str| {
            json!({"role":"check","level":"use","nodeId":"n1","format":"free",
                "prompt":"A 1 kΩ sensor is put across the lower 1 kΩ of a 2 kΩ / 1 kΩ divider on 9 V. What is the output?",
                "answer": answer, "explanation":"The lower side becomes 0.5 kΩ."})
        };

        // A clean call passes.
        let clean = question("1.8 V");
        let ops = vec![op("q1", "question_ask", clean.clone(), None)];
        assert_eq!(
            final_copy_refusal(&ops, &call("q1", "question_ask", &clean)),
            None
        );

        // A false start in the key is refused, naming the field and the words.
        let messy = question("About 2.4 V... compute: 1.8 V");
        let mut ops = vec![op("q1", "question_ask", messy.clone(), None)];
        let why = final_copy_refusal(&ops, &call("q1", "question_ask", &messy)).unwrap();
        assert!(why.starts_with(crate::finalcopy::REFUSAL), "{why}");
        assert!(why.contains("`answer`") && why.contains("compute"), "{why}");
        assert!(why.contains("Work it out before the call"), "{why}");
        ops.push(op("q1", "question_ask", Value::Null, Some((&why, true))));

        // Another false start right after is refused again …
        let other = question("2 V. Hmm, no: 1.8 V");
        ops.push(op("q2", "question_ask", other.clone(), None));
        assert!(final_copy_refusal(&ops, &call("q2", "question_ask", &other)).is_some());
        ops.pop();
        // … but the same text again is the author's choice and goes through.
        ops.push(op("q2", "question_ask", messy.clone(), None));
        assert_eq!(
            final_copy_refusal(&ops, &call("q2", "question_ask", &messy)),
            None
        );
        // Only straight after its own refusal: once answered for another
        // reason in between, the same words are checked afresh.
        ops.push(op(
            "q2",
            "question_ask",
            Value::Null,
            Some(("question_ask refused: needs `level`", true)),
        ));
        ops.push(op("q3", "question_ask", messy.clone(), None));
        assert!(final_copy_refusal(&ops, &call("q3", "question_ask", &messy)).is_some());

        // A message to the learner is held to the same rule, an option and a
        // view task too.
        let message =
            json!({"message":"The load must equal R2... let me state it exactly. Take R1 = 1 kΩ."});
        let ops = vec![op("m1", "message_send", message.clone(), None)];
        let why = final_copy_refusal(&ops, &call("m1", "message_send", &message)).unwrap();
        assert!(why.contains("`message`"), "{why}");
        let mut choice = question("3 V");
        choice["options"] = json!(["3 V", "4.5 V. Wait, 4 V"]);
        let ops = vec![op("q9", "question_ask", choice.clone(), None)];
        let why = final_copy_refusal(&ops, &call("q9", "question_ask", &choice)).unwrap();
        assert!(why.contains("`options`"), "{why}");
    }

    #[test]
    fn the_section_header_says_when_the_recheck_is_still_owed() {
        let mut state = teach_state();
        let section = state.current_section().unwrap().clone();
        let owed = recheck_status(&state, &section);
        assert!(
            owed.starts_with("still owed") && owed.contains("`use`"),
            "{owed}"
        );
        passed(&mut state, "n1", Some(Level::Use));
        passed(&mut state, "n2", Some(Level::Use));
        assert!(recheck_status(&state, &section).starts_with("still owed"));
        passed(&mut state, "n1", Some(Level::Use));
        assert_eq!(recheck_status(&state, &section), "done");

        // Sections the gate exempts say so instead of asking for one.
        let mut known = teach_state();
        known.plan.as_mut().unwrap().sections[0].assumed_known = true;
        let section = known.current_section().unwrap().clone();
        assert!(recheck_status(&known, &section).starts_with("not needed"));
        known.known_refuted = vec!["s1".into()];
        assert!(recheck_status(&known, &section).starts_with("still owed"));
        let mut merge = teach_state();
        merge.plan.as_mut().unwrap().sections[0].revision = true;
        let section = merge.current_section().unwrap().clone();
        assert!(recheck_status(&merge, &section).starts_with("not needed"));
        let mut old = teach_state();
        old.plan.as_mut().unwrap().sections[0].target_level = None;
        let section = old.current_section().unwrap().clone();
        assert_eq!(recheck_status(&old, &section), "(none)");
    }

    #[test]
    fn a_reply_hides_prose_only_when_it_is_all_narration_and_can_be_delivered() {
        use base64::Engine as _;
        let block = |tag: &[u8]| {
            let mut bytes = vec![0x12, 0x00, b'B', b'\t'];
            bytes.extend_from_slice(tag);
            bytes.extend_from_slice(&[0x1a; 40]);
            ContentBlock::Native {
                wire: providers::Wire::AnthropicMessages,
                raw: json!({ "type": "thinking", "thinking": "",
                    "signature": base64::engine::general_purpose::STANDARD.encode(bytes) }),
                at: 0,
            }
        };
        let reply = |text: &str, native: Vec<ContentBlock>| Reply {
            completion: Completion {
                stop: StopReason::ToolUse,
                usage: providers::Usage::default(),
                tool_calls: Vec::new(),
                native,
            },
            text: text.into(),
            thinking: String::new(),
            model: "m".into(),
            interrupted: false,
        };
        let with_send = [tools::message_send()];
        let narrated = || vec![block(b"thinking"), block(b"narration")];

        assert!(hides_prose(&reply("", narrated()), &with_send));
        // Ordinary reasoning, visible text, or no way to deliver: not held.
        assert!(!hides_prose(
            &reply("", vec![block(b"thinking")]),
            &with_send
        ));
        assert!(!hides_prose(&reply("Shown.", narrated()), &with_send));
        assert!(!hides_prose(&reply("", narrated()), &[]));
    }

    /// The text of a refusal; empty when the gate let the call through.
    fn refusal_of(exec: Exec) -> String {
        match exec {
            Exec::Done { content, is_error } => {
                assert!(is_error, "{content}");
                content
            }
            Exec::Pause => String::new(),
        }
    }

    fn multi(options: Value, answers: Value) -> Value {
        json!({ "role": "check", "level": "use", "nodeId": "n1", "format": "multi",
            "prompt": "Which of these hold for a loaded divider?",
            "options": options, "answers": answers })
    }

    /// A multi question is graded by code against the committed set. The set
    /// has to name options and leave one wrong: otherwise ticking everything
    /// always passes, or no answer can.
    #[test]
    fn a_multi_question_needs_distinct_options_a_committed_set_and_a_wrong_option() {
        let teach = teach_state();
        let said = |options: Value, answers: Value| {
            let args = multi(options, answers);
            refusal_of(gate_question(&[], &teach, &args, false))
        };
        let abc = || json!(["A holds", "B holds", "C holds"]);
        assert_eq!(said(abc(), json!(["A holds", "c  HOLDS"])), "");
        let why = said(json!(["A", "B"]), json!(["A"]));
        assert!(why.contains("three to six `options`"), "{why}");
        let why = said(json!(["A", "B", "a "]), json!(["A"]));
        assert!(why.contains("read the same"), "{why}");
        let why = said(abc(), json!([]));
        assert!(why.contains("commits `answers`"), "{why}");
        let why = said(abc(), json!(["D holds"]));
        assert!(why.contains("is not one of `options`"), "{why}");
        let why = said(abc(), json!(["A holds", "a holds"]));
        assert!(why.contains("twice"), "{why}");
        let why = said(abc(), json!(["A holds", "B holds", "C holds"]));
        assert!(why.contains("at least one wrong option"), "{why}");

        // The app grades it: a script or a view has nothing to check.
        let mut scripted = multi(abc(), json!(["A holds"]));
        scripted["check"] = json!({ "language": "python", "code": "print(1)" });
        let why = refusal_of(gate_question(&[], &teach, &scripted, false));
        assert!(why.contains("takes no `check`"), "{why}");
    }

    /// Every right option and no wrong one is correct; a right one missed is
    /// partial; a wrong one chosen is wrong, whatever else was ticked.
    #[test]
    fn a_multi_answer_is_graded_option_by_option_by_code() {
        let options = json!(["A holds", "B holds", "C holds", "D holds"]);
        let args = multi(options, json!(["A holds", "C holds"]));
        let pick = |picks: Value| {
            let payload = json!({ "answers": picks, "thinking": "t", "confidence": 70 });
            answer_result("question_ask", "q1", &args, &payload)
        };
        let r = pick(json!(["c holds", "A holds"])).unwrap();
        assert_eq!(r["verdict"], "correct");
        assert_eq!(r["answers"], json!(["A holds", "C holds"]));
        assert_eq!(r["answer"], "A holds; C holds");
        assert_eq!(r["missed"], json!([]));
        assert_eq!(r["wronglyChosen"], json!([]));
        assert_eq!(r["confidence"], 70);

        let r = pick(json!(["A holds"])).unwrap();
        assert_eq!(r["verdict"], "partial", "a right option missed");
        assert_eq!(r["missed"], json!(["C holds"]));

        let r = pick(json!(["A holds", "C holds", "B holds"])).unwrap();
        assert_eq!(r["verdict"], "wrong", "a wrong option chosen");
        assert_eq!(r["wronglyChosen"], json!(["B holds"]));
        assert_eq!(r["missed"], json!([]));

        // Nothing ticked, or something that is not an option: not an answer.
        let none = pick(json!([])).unwrap_err().to_string();
        assert!(none.contains("select every option"), "{none}");
        let stray = pick(json!(["E holds"])).unwrap_err().to_string();
        assert!(stray.contains("not one of the options"), "{stray}");

        // "I don't know" is recorded as such: no verdict, no confidence.
        let payload = json!({ "dontKnow": true, "confidence": 90 });
        let r = answer_result("question_ask", "q1", &args, &payload).unwrap();
        assert!(r.get("verdict").is_none() && r.get("confidence").is_none());
        assert!(r.get("answers").is_none());
    }

    /// A complete drawing question, with `extra` laid over it.
    fn draw(extra: Value) -> Value {
        let mut args = json!({ "role": "check", "level": "use", "nodeId": "n1", "format": "draw",
            "prompt": "Draw the forces on the block.",
            "answer": "Weight down, normal force square to the slope.",
            "rubric": [
                { "id": "w", "criterion": "The weight points straight down", "essential": true },
                { "id": "n", "criterion": "The normal force is square to the slope", "essential": false }
            ] });
        if let (Some(args), Value::Object(extra)) = (args.as_object_mut(), extra) {
            args.extend(extra);
        }
        args
    }

    /// An artifact `a1` of the session whose picture is `svg`.
    fn figure(svg: &str) -> Op {
        Op::Artifact(crate::sessions::ArtifactOp {
            op_id: "o1".into(),
            at: "2026-12-06T10:00:00Z".into(),
            artifact_id: "a1".into(),
            plugin_id: "circuit".into(),
            plugin_version: "1".into(),
            package_hash: String::new(),
            tool: "circuit_draw".into(),
            input: Value::Null,
            data: Value::Null,
            fallback_svg: svg.into(),
            platforms: None,
        })
    }

    /// Commit-first: a drawing question without its rubric is refused before
    /// the learner sees it. Where the format is not offered (no pad on this
    /// screen, or a model that cannot see) it is an unknown format.
    #[test]
    fn a_draw_question_needs_its_rubric_and_exists_only_where_it_is_offered() {
        let teach = teach_state();
        let gate = |ops: &[Op], args: &Value, offered: bool| {
            refusal_of(gate_question(ops, &teach, args, offered))
        };
        assert_eq!(gate(&[], &draw(json!({})), true), "");
        let why = gate(&[], &draw(json!({})), false);
        assert!(why.contains("must be free, choice or multi"), "{why}");
        assert!(!why.contains("draw"), "{why}");

        let why = gate(&[], &draw(json!({ "rubric": null })), true);
        assert!(why.contains("before any drawing exists"), "{why}");
        let why = gate(&[], &draw(json!({ "answer": " " })), true);
        assert!(why.contains("committed `answer`"), "{why}");
        let why = gate(&[], &draw(json!({ "role": "predict" })), true);
        assert!(why.contains("ask it as `free`"), "{why}");
        for key in ["options", "answers"] {
            let mut extra = json!({});
            extra[key] = json!(["a", "b"]);
            let why = gate(&[], &draw(extra), true);
            assert!(why.contains("a draw question takes no"), "{why}");
        }

        // A figure to draw on must be a picture made in this session.
        let on_figure = draw(json!({ "figure": "a1" }));
        let why = gate(&[], &on_figure, true);
        assert!(why.contains("leave `figure` out"), "{why}");
        let pictured = [figure("<SVG viewBox='0 0 1 1'/>")];
        assert_eq!(gate(&pictured, &on_figure, true), "");
        let blank = [figure("")];
        let why = gate(&blank, &on_figure, true);
        assert!(why.contains("leave `figure` out"), "{why}");
    }

    /// A drawing question is answered by a picture: typed text alone, or a
    /// sketch beside the reasoning, is not an answer to it. "I don't know"
    /// needs none.
    #[test]
    fn a_draw_answer_needs_a_picture_and_dont_know_needs_none() {
        let args = draw(json!({}));
        let sketch = |on: &str| {
            json!({ "in": on, "attachment": {
                "kind": "image", "path": "attachments/2026/01ABC.png", "mediaType": "image/png",
            }})
        };
        let typed = json!({ "answer": "weight down", "confidence": 70 });
        let err = answer_result("question_ask", "q1", &args, &typed).unwrap_err();
        assert!(err.to_string().contains("draw your answer"), "{err}");
        let side = json!({ "answer": "", "sketches": [sketch("reasoning")] });
        assert!(answer_result("question_ask", "q1", &args, &side).is_err());

        let drawn = json!({ "answer": "", "confidence": 50, "sketches": [sketch("answer")] });
        let r = answer_result("question_ask", "q1", &args, &drawn).unwrap();
        assert_eq!(r["sketches"][0]["in"], "answer");
        assert!(r.get("verdict").is_none(), "the tutor grades it");

        let gave_up = json!({ "dontKnow": true });
        let r = answer_result("question_ask", "q1", &args, &gave_up).unwrap();
        assert_eq!(r["dontKnow"], true);
    }
}
