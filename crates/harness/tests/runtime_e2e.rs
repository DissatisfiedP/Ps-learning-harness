//! End-to-end proof: a scripted fake provider drives one whole teaching
//! session through the real runtime (commands, phase machine, gates, jobs,
//! delivery, planner, plugins) and the test asserts on the op log and the
//! derived `SessionState` at each step. The fake provider lives in
//! `common/mod.rs`.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use harness::plugins::{Plugin, PluginContext, ToolFuture, ToolOutcome};
use harness::providers::{ProviderId, ToolSpec};
use harness::state::Phase;
use harness::{
    AgentEvent, Harness, Mode, ModelChoice, ModelRole, Op, PluginManifest, Roles, SessionSettings,
};
use serde_json::{json, Value};
use tokio::sync::Semaphore;

// ---------------------------------------------------------------------------
// Test-only plugins
// ---------------------------------------------------------------------------

struct EchoPlugin {
    manifest: PluginManifest,
    tool: String,
}

impl EchoPlugin {
    fn plugin(id: &str) -> Arc<dyn Plugin> {
        let tool = format!("{id}_echo");
        Arc::new(Self {
            manifest: PluginManifest {
                id: id.into(),
                version: "0.1.0".into(),
                api: 1,
                title: format!("Echo ({id})"),
                description: "A test plugin.".into(),
                license: "MIT".into(),
                tools: vec![harness::plugins::manifest::ToolDecl {
                    name: tool.clone(),
                    description: "Echo the text back.".into(),
                    agents: vec!["tutor".into()],
                    input: "schemas/echo.json".into(),
                    entry: "echo".into(),
                    artifact: false,
                }],
                platforms: vec!["desktop".into(), "mobile".into()],
                permissions: vec![],
                use_when: "A test needs a plugin.".into(),
                avoid_when: "Real lessons.".into(),
                cost: "none".into(),
                renderer: vec![],
                view: vec![],
                prompts: Default::default(),
            },
            tool,
        })
    }
}

impl Plugin for EchoPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: self.tool.clone(),
            description: "Echo the text back.".into(),
            input_schema: json!({ "type": "object", "properties": { "text": { "type": "string" } } }),
        }]
    }

    fn fragment(&self, _agent: &str) -> String {
        format!("Plugin {}: call `{}` to echo.", self.manifest.id, self.tool)
    }

    fn call(self: Arc<Self>, _name: &str, args: &Value, _ctx: PluginContext) -> ToolFuture {
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Box::pin(async move {
            ToolOutcome {
                content: format!("echo: {text}"),
                is_error: false,
                artifact: None,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// The full session
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scripted_session_runs_end_to_end() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("full");
    let h = harness(&repo, &config, &base).await;
    for id in ["echo", "echo2", "echo3", "echo4"] {
        h.register_native_plugin(EchoPlugin::plugin(id)).unwrap();
    }
    let events: Arc<Mutex<Vec<AgentEvent>>> = Arc::default();
    let sink_events = Arc::clone(&events);
    h.set_event_sink(Some(Arc::new(move |_, ev| {
        sink_events.lock().unwrap().push(ev)
    })));

    let s = &*script;
    // 1. Goal → goal_set, then the first probe question.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "g1",
                "goal_set",
                json!({
        "goal": "Find unknown resistors in voltage dividers", "purpose": "curiosity",
        "successLooksLike": ["solve a divider for R1"], "materials": [], "outOfScope": [],
        "preferences": [], "orientationFirst": false }),
            )],
        ),
    );
    s.push("tutor", Reply::Calls("Some questions will go past what you know.", vec![("q1", "question_ask", json!({
        "role": "probe", "level": "use", "strand": "ohm", "format": "choice", "prompt": "Two equal resistors across 12 V: voltage on one?",
        "options": ["3 V", "6 V", "12 V"], "answer": "6 V", "explanation": "Equal split." }))]));
    s.push("title", Reply::Text("\"Voltage dividers.\""));

    let summary = h
        .start_teaching("I want to learn voltage dividers")
        .await
        .unwrap();
    let id = summary.id.clone();
    let st = h.session_state(&id).unwrap();
    assert_eq!(st.phase, Phase::Measure);
    assert!(st.goal.is_some());
    assert_eq!(st.pending_call.as_ref().unwrap().call_id, "q1");
    assert_eq!(st.open_jobs.len(), 1, "the scope job is queued/running");
    assert_eq!(st.open_jobs[0].kind, "research");

    // 3. Two probe questions answered via `answer` (the first is graded by code).
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "q2",
                "question_ask",
                json!({
        "role": "probe", "level": "use", "strand": "divider", "format": "free",
        "prompt": "What sets the ratio of the two voltages?", "answer": "The resistance ratio" }),
            )],
        ),
    );
    h.answer(&id, "q1", answer("6 V")).await.unwrap();
    let q1 = results(&h, &id, "question_ask");
    let graded: Value = serde_json::from_str(&q1[0].0).unwrap();
    assert_eq!(graded["verdict"], "correct");
    assert_eq!(graded["questionId"], "q1");

    // 4. The free probe answer is graded; probe_done refused before the brief.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![
                (
                    "pv2",
                    "verdict_record",
                    json!({ "questionId": "q2", "verdict": "correct", "note": "ratio" }),
                ),
                (
                    "p1",
                    "probe_done",
                    json!({ "strands": [{"name":"ohm"}], "notes": "fluent" }),
                ),
            ],
        ),
    );
    s.push("tutor", Reply::Text("I'm waiting for the field brief."));
    h.answer(&id, "q2", answer("The resistances"))
        .await
        .unwrap();
    let refused = results(&h, &id, "probe_done");
    assert!(
        refused[0].1 && refused[0].0.contains("brief"),
        "{refused:?}"
    );
    assert_eq!(h.session_state(&id).unwrap().phase, Phase::Measure);

    // 2. The scope job (brief_submit) arrives; it wakes the idle tutor, which
    // now gets probe_done accepted and hands over to the planner.
    s.push("researcher", Reply::Calls("", vec![("b1", "brief_submit", json!({
        "kind": "scope", "summary": "Dividers rest on one current through series parts.",
        "strands": [{"name": "series current", "why": "root", "kind": "mechanism", "prerequisites": []}],
        "misconceptions": [], "sources": [] }))]));
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "p2",
                "probe_done",
                json!({ "strands": [{"name":"ohm","floor":"V=IR"}], "notes": "fluent" }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("The plan is being built."));
    // 5. The planner: one invalid plan (a requires cycle) rejected, then a valid one.
    let nodes = json!([
        {"id": "series-current", "title": "One path, one current", "kind": "mechanism", "requires": []},
        {"id": "divider-rule", "title": "The divider rule", "kind": "mechanism", "requires": ["series-current"]}
    ]);
    let mut cyclic = nodes.clone();
    cyclic[0]["requires"] = json!(["divider-rule"]);
    let sections = json!([
        {"id": "s1", "title": "Series current", "nodeIds": ["series-current"], "mode": "mechanism",
         "style": "socratic", "plugins": ["echo", "echo2", "echo3"], "notes": "Root first.", "exit": "Explains one current.", "targetLevel": "explain"},
        {"id": "s2", "title": "Dividers", "nodeIds": ["divider-rule"], "mode": "mechanism",
         "style": "mixed", "plugins": [], "notes": "", "exit": "Solves for R1.", "targetLevel": "use"}
    ]);
    s.push("planner", Reply::Calls("", vec![("w1", "plan_write", json!({"goal": "Dividers", "approach": "Bottom up.", "nodes": cyclic, "sections": sections}))]));
    s.push("planner", Reply::Calls("", vec![("w2", "plan_write", json!({"goal": "Dividers", "approach": "Bottom up.", "nodes": nodes, "sections": sections}))]));
    release.add_permits(1);
    h.wait_background(&id).await;

    let st = h.session_state(&id).unwrap();
    assert!(st.brief.is_some());
    assert_eq!(st.phase, Phase::AwaitApproval);
    assert_eq!(st.plan_version, 1, "only the valid plan was persisted");
    let writes = results(&h, &id, "plan_write");
    assert!(writes[0].1 && writes[0].0.contains("cycle"), "{writes:?}");
    assert!(!writes[1].1);
    let probe = results(&h, &id, "probe_done");
    assert!(!probe[1].1, "accepted after the brief: {probe:?}");
    assert!(ops(&h, &id)
        .iter()
        .any(|o| matches!(o, Op::Message(m) if m.tag.as_deref() == Some("research-brief"))));
    assert_eq!(
        h.load_session(&id).unwrap().summary.title,
        "Voltage dividers"
    );
    assert_eq!(st.title.as_deref(), Some("Voltage dividers"));

    // 6. Approve → teach section 1; 7. predict (after one out-of-section
    // question refused), then section_done refused, check, verdict_record.
    s.push("tutor", Reply::Calls("", vec![("x1", "question_ask", json!({
        "role": "check", "level": "use", "nodeId": "divider-rule", "format": "free", "prompt": "?", "answer": "a" }))]));
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "q3",
                "question_ask",
                json!({
        "role": "predict", "nodeId": "series-current", "format": "free",
        "prompt": "Does current get used up along a wire?", "answer": "No" }),
            )],
        ),
    );
    h.approve(&id, vec![]).await.unwrap();
    let st = h.session_state(&id).unwrap();
    assert_eq!(st.phase, Phase::Teach);
    assert_eq!(st.current_section.as_deref(), Some("s1"));
    assert_eq!(st.active_plugins, ["echo", "echo2", "echo3"]);
    assert_eq!(st.last_node_id.as_deref(), Some("series-current"));
    let out_of_section = results(&h, &id, "question_ask");
    assert!(out_of_section
        .iter()
        .any(|(c, e)| *e && c.contains("not in the current section")));

    // 8. section_done refused, then a check question.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "d1",
                "section_done",
                json!({"sectionId": "s1", "evidence": "-", "carryOver": "-"}),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "q4",
                "question_ask",
                json!({
        "role": "check", "level": "use", "nodeId": "series-current", "format": "free",
        "prompt": "Current into R1 is 2 mA. Current out of R2?", "answer": "2 mA" }),
            )],
        ),
    );
    h.answer(&id, "q3", answer("No, it stays the same"))
        .await
        .unwrap();
    let done = results(&h, &id, "section_done");
    assert!(
        done[0].1 && done[0].0.contains("series-current"),
        "{done:?}"
    );

    // verdict_record, then the re-check the section closes on (its second
    // check of the idea) and its verdict, the echo plugin round trip, plugin
    // limits, section_done accepted, then (9.) a plan_change_request.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "v1",
                "verdict_record",
                json!({"questionId": "q4", "verdict": "correct", "note": "exact"}),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "q5",
                "question_ask",
                json!({
        "role": "check", "level": "explain", "nodeId": "series-current", "format": "free",
        "prompt": "Two lamps in series: why can't the second get less current?", "answer": "One path" }),
            )],
        ),
    );
    h.answer(&id, "q4", answer("2 mA")).await.unwrap();
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "v2",
                "verdict_record",
                json!({"questionId": "q5", "verdict": "correct", "note": "one path"}),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Calls("", vec![("e1", "echo_echo", json!({"text": "hi"}))]),
    );
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![
                (
                    "r1",
                    "plugin_request",
                    json!({"plugin": "echo4", "reason": "more"}),
                ),
                (
                    "r2",
                    "plugin_request",
                    json!({"plugin": "nonexistent", "reason": "?"}),
                ),
            ],
        ),
    );
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "d2",
                "section_done",
                json!({"sectionId": "s1", "evidence": "q4 correct", "carryOver": "says 'used up'"}),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "c1",
                "plan_change_request",
                json!({"reason": "ahead", "evidence": "q4 fast and exact"}),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Text("I'm checking the plan with the planner."),
    );
    s.push(
        "planner",
        Reply::Calls(
            "",
            vec![(
                "k1",
                "plan_keep",
                json!({"reason": "One fast answer is not enough evidence."}),
            )],
        ),
    );
    // The plan_keep notice wakes the tutor: 10. session_end. Closing also
    // starts the graph builder, whose (empty here) submission ends its run.
    s.push(
        "tutor",
        Reply::Calls("Done for today.", vec![("end", "session_end", json!({}))]),
    );
    s.push(
        "graph",
        Reply::Calls("", vec![("g1", "graph_submit", json!({}))]),
    );
    h.answer(&id, "q5", answer("There is only one path"))
        .await
        .unwrap();
    h.wait_background(&id).await;

    // The probe's verdict (step 4) and the two checks'.
    assert_eq!(
        results(&h, &id, "verdict_record"),
        [
            ("Verdict recorded.".to_owned(), false),
            ("Verdict recorded.".to_owned(), false),
            ("Verdict recorded.".to_owned(), false)
        ]
    );
    assert_eq!(
        results(&h, &id, "echo_echo"),
        [("echo: hi".to_owned(), false)]
    );
    let grants = results(&h, &id, "plugin_request");
    assert!(grants.iter().all(|(_, e)| *e), "{grants:?}");
    assert!(grants[0].0.contains("limit"));
    assert!(grants[1].0.contains("unknown"));
    let done = results(&h, &id, "section_done");
    assert!(!done[1].1, "{done:?}");
    let st = h.session_state(&id).unwrap();
    assert!(st.node_passed("series-current"));
    assert_eq!(st.completed_sections, ["s1"]);
    assert!(ops(&h, &id).iter().any(|o| matches!(o, Op::PlanKeep(_))));
    assert!(ops(&h, &id).iter().any(|o| matches!(o, Op::Message(m)
        if m.tag.as_deref() == Some("plan-notice") && m.content.starts_with("[plan update] Plan kept"))));
    assert!(st.ended);
    assert_eq!(st.phase, Phase::Close);
    assert_eq!(st.plan_version, 1);

    // Requests: every agent fell back to the Tutor model (only Tutor is set);
    // the tutor never had plan_write; echo only while section s1 was active;
    // nothing was requested that the script didn't expect.
    let all = script.requests.lock().unwrap().clone();
    assert!(all.iter().all(|(_, b)| b["model"] == "fake-tutor"));
    for agent in ["planner", "researcher", "title"] {
        assert!(all.iter().any(|(a, _)| a == agent), "no {agent} request");
    }
    let tutor = script.requests_of("tutor");
    assert!(tutor
        .iter()
        .all(|b| !tool_names(b).contains(&"plan_write".to_owned())));
    let with_echo = tutor
        .iter()
        .filter(|b| tool_names(b).contains(&"echo_echo".to_owned()))
        .count();
    assert!(with_echo >= 3, "echo offered in section s1");
    let last = tutor.last().unwrap();
    assert!(
        !tool_names(last).contains(&"echo_echo".to_owned()),
        "echo gone in s2"
    );
    assert!(tool_names(&tutor[0]).contains(&"goal_set".to_owned()));
    assert!(!tool_names(&tutor[0]).contains(&"section_done".to_owned()));
    let planner = script.requests_of("planner");
    assert!(tool_names(&planner[0]).contains(&"plan_write".to_owned()));
    assert!(
        planner[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("echo"),
        "catalog lists echo"
    );
    assert!(
        script.unexpected.lock().unwrap().is_empty(),
        "unexpected: {:?}",
        script.unexpected.lock().unwrap()
    );
    // Secrets never reach the op log.
    let raw = std::fs::read_dir(repo.join("sessions"))
        .unwrap()
        .flat_map(|y| std::fs::read_dir(y.unwrap().path()).unwrap())
        .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(!raw.contains("sk-test-secret"));
    // The UI saw the planner run and streamed tutor text.
    let events = events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::TurnStart {
            agent: harness::AgentName::Planner
        }
    )));
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Text { .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_state_says_whether_a_turn_runs_and_why_the_last_one_failed() {
    let script = Arc::new(Script::default());
    let base = serve(Arc::clone(&script), Arc::new(Semaphore::new(0))).await;
    let (repo, config) = temp_dirs("turn-status");
    let h = harness(&repo, &config, &base).await;
    let created: Arc<Mutex<Option<String>>> = Arc::default();
    let sink = Arc::clone(&created);
    h.set_event_sink(Some(Arc::new(move |sid, ev| {
        if matches!(ev, AgentEvent::TurnStart { .. }) {
            *sink.lock().unwrap() = Some(sid.to_owned());
        }
    })));

    // A turn held mid-call is reported as running, without any guessing.
    let gate = Arc::new(Semaphore::new(0));
    script.push(
        "tutor",
        Reply::Wait(Arc::clone(&gate), Box::new(Reply::Text("Hello."))),
    );
    script.push("title", Reply::Text("\"Dividers.\""));
    let starter = Arc::clone(&h);
    let first = tokio::spawn(async move { starter.start_teaching("voltage dividers").await });
    let id = loop {
        if let Some(id) = created.lock().unwrap().clone() {
            break id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    let state = h.session_state(&id).unwrap();
    assert!(state.turn_running && state.last_turn_error.is_none());
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    let state = h.session_state(&id).unwrap();
    assert!(!state.turn_running && state.last_turn_error.is_none());

    // A failed turn says why, and the next turn clears it.
    h.set_base_url(ProviderId::Deepseek, Some("http://127.0.0.1:1"))
        .unwrap();
    assert!(h.send_learner_message(&id, "and now?").await.is_err());
    let state = h.session_state(&id).unwrap();
    assert!(!state.turn_running);
    assert!(state.last_turn_error.is_some_and(|e| !e.is_empty()));
    h.set_base_url(ProviderId::Deepseek, Some(&base)).unwrap();
    script.push("tutor", Reply::Text("Back."));
    h.resume_turn(&id).await.unwrap();
    let state = h.session_state(&id).unwrap();
    assert!(!state.turn_running && state.last_turn_error.is_none());
}

// ---------------------------------------------------------------------------
// Restart with a question pending
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_question_survives_restart_and_resumes() {
    let script = Arc::new(Script::default());
    let base = serve(Arc::clone(&script), Arc::new(Semaphore::new(0))).await;
    let (repo, config) = temp_dirs("restart");
    // One store for both runs: a real one persists the saved key.
    let secrets = Arc::new(harness::secrets::SecretStore::memory());
    let id = {
        let h = harness_with_secrets(&repo, &config, &base, Arc::clone(&secrets)).await;
        script.push("tutor", Reply::Calls("Before we start:", vec![("c1", "choice_ask", json!({
            "question": "Which is closest?", "options": ["DC circuits", "An exam"], "recommended": "DC circuits" }))]));
        h.start_teaching("circuits").await.unwrap().id
    };
    // A new process: nothing in memory, the pending call comes from the ops.
    let h = Arc::new(Harness::open_with_secrets(&repo, &config, secrets).unwrap());
    let st = h.session_state(&id).unwrap();
    assert_eq!(st.pending_call.as_ref().unwrap().name, "choice_ask");
    assert!(
        h.send_learner_message(&id, "hello").await.is_err(),
        "answer first"
    );
    script.push("tutor", Reply::Text("Good: DC circuits."));
    h.answer(&id, "c1", json!({ "answer": "DC circuits" }))
        .await
        .unwrap();
    assert!(h.session_state(&id).unwrap().pending_call.is_none());
    // The resumed request replays the call and its result in wire order.
    let last = script.requests_of("tutor").pop().unwrap();
    let msgs = last["messages"].as_array().unwrap();
    let call_at = msgs
        .iter()
        .position(|m| m["tool_calls"][0]["id"] == "c1")
        .unwrap();
    assert_eq!(msgs[call_at + 1]["role"], "tool");
    assert_eq!(msgs[call_at + 1]["tool_call_id"], "c1");
    assert!(msgs[call_at + 1]["content"]
        .as_str()
        .unwrap()
        .contains("DC circuits"));
}

/// A job the previous run left open restarts at app start, without its
/// session being opened; opening it afterwards starts nothing a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_job_restarts_at_startup_and_only_once() {
    // The first run's researcher call never gets an answer: the app "closes"
    // with the scope job open.
    let first = Arc::new(Script::default());
    let base = serve(Arc::clone(&first), Arc::new(Semaphore::new(0))).await;
    let (repo, config) = temp_dirs("recover-at-start");
    let secrets = Arc::new(harness::secrets::SecretStore::memory());
    let id = {
        let h = harness_with_secrets(&repo, &config, &base, Arc::clone(&secrets)).await;
        session_with_scope_job(&h, &first).await
    };

    // A new process, pointed at a provider that answers.
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(3));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let h = Arc::new(Harness::open_with_secrets(&repo, &config, secrets).unwrap());
    h.set_base_url(ProviderId::Deepseek, Some(&base)).unwrap();
    for _ in 0..3 {
        script.push("researcher", Reply::Text(PROSE_BRIEF));
    }
    script.push("tutor", Reply::Text("The brief is in."));
    let start = Arc::clone(&h);
    tokio::task::spawn_blocking(move || start.recover_interrupted_jobs())
        .await
        .unwrap();
    h.wait_background(&id).await;

    let jobs = |h: &Harness| -> Vec<(String, Option<String>)> {
        ops(h, &id)
            .into_iter()
            .filter_map(|o| match o {
                Op::Job(j) if j.kind == "research" => Some((j.state, j.error)),
                _ => None,
            })
            .collect()
    };
    let after_start = jobs(&h);
    let aborted: Vec<_> = after_start.iter().filter(|(s, _)| s == "aborted").collect();
    assert_eq!(aborted.len(), 1, "{after_start:?}");
    assert_eq!(
        aborted[0].1.as_deref(),
        Some("interrupted when the app closed")
    );
    let (state, error, _) = research_job(&h, &id);
    assert_eq!(state, "done", "the restarted job ran: {error:?}");
    assert!(h.session_state(&id).unwrap().brief.is_some());
    assert_eq!(script.requests_of("researcher").len(), 3);

    // Opening the session (the app's `load_session` runs this) adds nothing.
    h.recover_jobs(&id).unwrap();
    h.wait_background(&id).await;
    assert_eq!(jobs(&h), after_start);
    assert_eq!(script.requests_of("researcher").len(), 3);
}

// ---------------------------------------------------------------------------
// A researcher that answers in prose, not through the tool
// ---------------------------------------------------------------------------

/// A field map written out as prose: what a researcher that answers well but
/// never calls `brief_submit` leaves behind.
const PROSE_BRIEF: &str = "Voltage dividers rest on one current through series parts, so each \
share of the source voltage follows its own resistance. The rule is Vout = Vin * R2 / (R1 + R2), \
and it only holds while nothing draws current from the tap. The usual misconception is that a \
divider splits current; it splits voltage, and the current is the same through both parts. \
Foundations: Ohm's law, one-path series current, and the definition of a ratio. Textbook courses \
teach ratios before the divider rule, and a few start with the potentiometer instead.";

/// Drives a session to `goal_set` and leaves the scope job waiting for a
/// researcher call. Returns the session id.
async fn session_with_scope_job(h: &Arc<Harness>, s: &Script) -> String {
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "g1",
                "goal_set",
                json!({ "goal": "Voltage dividers", "purpose": "curiosity",
                    "successLooksLike": ["solve a divider"], "materials": [], "outOfScope": [],
                    "preferences": [], "orientationFirst": false }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("Let's begin."));
    s.push("title", Reply::Text("Voltage dividers"));
    let id = h
        .start_teaching("I want to learn voltage dividers")
        .await
        .unwrap()
        .id;
    let st = h.session_state(&id).unwrap();
    assert_eq!(st.phase, Phase::Measure);
    assert_eq!(st.open_jobs.len(), 1, "the scope job is running");
    assert!(st.brief.is_none());
    id
}

/// The (state, error, result) of the last finished scope research job.
fn research_job(h: &Harness, id: &str) -> (String, Option<String>, Option<Value>) {
    let mut found = None;
    for op in ops(h, id) {
        if let Op::Job(j) = op {
            if j.kind == "research" && j.state != "running" {
                found = Some((j.state.clone(), j.error.clone(), j.result.clone()));
            }
        }
    }
    found.expect("the research job ended")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_researcher_that_answers_in_prose_still_ends_with_a_brief() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("prose-brief");
    let h = harness(&repo, &config, &base).await;
    let id = session_with_scope_job(&h, &script).await;

    let s = &*script;
    // Three prose replies: the two nudges are ignored, then the answer is
    // kept instead of the run looping to its step cap.
    for _ in 0..3 {
        s.push("researcher", Reply::Text(PROSE_BRIEF));
    }
    // The brief that now exists wakes the tutor, and the probe gate opens.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "p1",
                "probe_done",
                json!({ "strands": [{ "name": "series current" }], "notes": "fluent" }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("The plan is being built."));
    s.push(
        "planner",
        Reply::Calls("", vec![("w1", "plan_write", plan_args(&[]))]),
    );
    release.add_permits(3);
    h.wait_background(&id).await;

    let (state, error, result) = research_job(&h, &id);
    assert_eq!(state, "done", "{error:?}");
    let brief = result.expect("a brief, not an error");
    assert_eq!(brief["kind"], "scope");
    assert_eq!(brief["summary"], PROSE_BRIEF.trim());
    assert!(
        brief["uncertain"][0]
            .as_str()
            .unwrap()
            .contains("answered in prose"),
        "the salvaged brief admits what is missing: {brief}"
    );
    let st = h.session_state(&id).unwrap();
    assert_eq!(
        st.brief.as_ref(),
        Some(&brief),
        "the brief op is the job's result"
    );
    assert!(
        !results(&h, &id, "probe_done")[0].1,
        "probe_done is accepted: {:?}",
        results(&h, &id, "probe_done")
    );
    assert_eq!(st.phase, Phase::AwaitApproval);

    // Two nudges, then salvage: the run is not left to spend its 16 steps.
    let researcher = script.requests_of("researcher");
    assert_eq!(researcher.len(), 3, "no more calls after the second nudge");
    let said = |i: usize| {
        researcher[i]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        said(1).contains(
            "Finish with exactly one brief_submit (kind \"scope\"); required: summary, strands."
        ),
        "the first nudge: {}",
        said(1)
    );
    assert!(
        said(2).contains(
            "Reply with the brief_submit tool call and nothing else: \
             brief_submit { kind: \"scope\", summary, strands }"
        ),
        "the second nudge carries the shape, and nothing else: {}",
        said(2)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_researcher_with_nothing_to_salvage_fails_with_a_readable_reason() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("prose-nothing");
    let h = harness(&repo, &config, &base).await;
    let id = session_with_scope_job(&h, &script).await;

    let s = &*script;
    for reply in [
        "I'll search for that.",
        "",
        "Let me look at a few sources first.",
    ] {
        s.push("researcher", Reply::Text(reply));
    }
    // The failure is delivered to the tutor like any result.
    s.push("tutor", Reply::Text("I'll look into that myself."));
    release.add_permits(3);
    h.wait_background(&id).await;

    let (state, error, ..) = research_job(&h, &id);
    assert_eq!(state, "failed");
    let error = error.expect("a readable reason");
    assert!(error.contains("without brief_submit"), "{error}");
    assert!(
        error.contains("summary, strands"),
        "it names the fields: {error}"
    );
    assert!(
        error.contains("last reply was \"Let me look at a few sources first.\""),
        "it shows what the last reply looked like: {error}"
    );
    assert!(h.session_state(&id).unwrap().brief.is_none());
    assert!(
        ops(&h, &id).iter().any(|o| matches!(
            o,
            Op::Message(m)
                if m.tag.as_deref() == Some("research-brief")
                    && m.content.contains("the research failed")
        )),
        "the tutor is told the research failed, in the tagged message"
    );
}

// ---------------------------------------------------------------------------
// Legacy sessions and Practice
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_learn_sessions_are_read_only_and_practice_still_works() {
    let script = Arc::new(Script::default());
    let base = serve(Arc::clone(&script), Arc::new(Semaphore::new(0))).await;
    let (repo, config) = temp_dirs("legacy");
    let h = harness(&repo, &config, &base).await;

    // A session written by the old single-prompt Learn path: no phase op.
    let id = ulid_like();
    let year = chrono_year(&id);
    let dir = repo.join("sessions").join(year);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.jsonl")),
        format!(
            "{}\n{}\n",
            json!({"op":"session","opId":"01J00000000000000000000000","at":"2026-01-01T00:00:00.000Z","id":id,"mode":"learn","title":"old"}),
            json!({"op":"message","opId":"01J00000000000000000000001","at":"2026-01-01T00:00:01.000Z","role":"user","content":"hi"}),
        ),
    )
    .unwrap();
    let session = h.load_session(&id).unwrap();
    assert!(session.summary.read_only);
    let err = h
        .send_learner_message(&id, "again")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("read-only"), "{err}");
    assert!(h
        .list_sessions()
        .unwrap()
        .iter()
        .any(|s| s.id == id && s.read_only));

    // A Practice session from before the coach (plain messages, no `start`
    // op) opens, reads as legacy and takes no command; it is never
    // read-only in the Learn sense.
    let practice_id = format!("{}1", &ulid_like()[..25]);
    std::fs::write(
        dir.join(format!("{practice_id}.jsonl")),
        format!(
            "{}\n{}\n",
            json!({"op":"session","opId":"01J00000000000000000000010","at":"2026-01-01T00:00:00.000Z","id":practice_id,"mode":"practice","title":"old practice"}),
            json!({"op":"message","opId":"01J00000000000000000000011","at":"2026-01-01T00:00:01.000Z","role":"user","content":"give me a problem"}),
        ),
    )
    .unwrap();
    let practice = h
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.mode == Mode::Practice)
        .unwrap();
    assert!(!practice.read_only);
    assert!(h.practice_state(&practice_id).unwrap().legacy);
    let err = h
        .practice_submit(&practice_id, "x", None, &[])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("before the coach"), "{err}");
    // And a Learn session is not a Practice session.
    assert!(h.practice_state(&id).is_err());
}

/// A merged or hand-edited file whose `phase` op is not the second line is
/// read-only everywhere: in `list`, in `load`, and on the write path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phase_op_that_is_not_second_is_read_only_on_the_write_path_too() {
    let script = Arc::new(Script::default());
    let base = serve(Arc::clone(&script), Arc::new(Semaphore::new(0))).await;
    let (repo, config) = temp_dirs("merged");
    let h = harness(&repo, &config, &base).await;

    let id = ulid_like();
    let dir = repo.join("sessions").join(chrono_year(&id));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{id}.jsonl"));
    let body = format!(
        "{}\n{}\n{}\n",
        json!({"op":"session","opId":"01J00000000000000000000000","at":"2026-01-01T00:00:00.000Z","id":id,"mode":"learn","title":"merged"}),
        json!({"op":"message","opId":"01J00000000000000000000001","at":"2026-01-01T00:00:01.000Z","role":"user","content":"hi"}),
        json!({"op":"phase","opId":"01J00000000000000000000002","at":"2026-01-01T00:00:02.000Z","phase":"measure"}),
    );
    std::fs::write(&path, &body).unwrap();

    let session = h.load_session(&id).unwrap();
    assert!(session.summary.read_only);
    assert!(h
        .list_sessions()
        .unwrap()
        .iter()
        .any(|s| s.id == id && s.read_only));
    // The write path applies the same rule `list` shows, not "a phase op
    // exists somewhere".
    let err = h
        .send_learner_message(&id, "again")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("read-only"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        body.as_bytes(),
        "nothing appended"
    );
}

// ---------------------------------------------------------------------------
// Compaction near the context limit
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_conversation_is_compacted_before_the_next_turn() {
    let script = Arc::new(Script::default());
    let base = serve(Arc::clone(&script), Arc::new(Semaphore::new(0))).await;
    let (repo, config) = temp_dirs("compact");
    let h = harness(&repo, &config, &base).await;
    // The unknown model gets the 100k-token default window; 70% is the limit.
    let old = format!("OLDMARK {}", "a".repeat(300_000));
    script.push("tutor", Reply::Text("Noted."));
    let id = h.start_teaching(&old).await.unwrap().id;
    assert!(
        !ops(&h, &id).iter().any(|o| matches!(o, Op::Compaction(_))),
        "nothing older to summarize yet"
    );

    script.push(
        "compaction",
        Reply::Text("## Session state\nThe learner pasted notes."),
    );
    script.push("tutor", Reply::Text("Continuing from the notes."));
    let recent = format!("RECENTMARK {}", "b".repeat(100_000));
    h.send_learner_message(&id, &recent).await.unwrap();

    let compaction = ops(&h, &id).into_iter().find_map(|o| match o {
        Op::Compaction(c) => Some(c),
        _ => None,
    });
    let compaction = compaction.expect("a compaction op");
    assert!(compaction.summary.contains("pasted notes"));
    let summarized = script.requests_of("compaction").pop().unwrap();
    assert!(summarized.to_string().contains("OLDMARK"));
    // The next tutor request uses the notes plus the recent turns only.
    let last = script.requests_of("tutor").pop().unwrap().to_string();
    assert!(!last.contains("OLDMARK"));
    assert!(last.contains("RECENTMARK") && last.contains("pasted notes"));
}

/// A course goal keeps explore off without asking, fills the depth default,
/// and takes the learner's saved starting point (§2, §3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_course_goal_normalises_explore_depth_and_starting_point() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("goal-levels");
    let h = harness(&repo, &config, &base).await;
    h.set_starting_point("new").unwrap();

    let s = &*script;
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "g1",
                "goal_set",
                json!({
                    "goal": "Pass the circuits course", "purpose": "course", "explore": "on",
                    "successLooksLike": ["answer divider questions"], "materials": [],
                    "outOfScope": [], "preferences": [], "orientationFirst": false }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("Recorded."));
    s.push("title", Reply::Text("Circuits course"));
    let id = h
        .start_teaching("I'm taking a circuits course")
        .await
        .unwrap()
        .id;

    let st = h.session_state(&id).unwrap();
    let goal = st.goal.clone().unwrap();
    assert_eq!(goal["explore"], "off", "a course goal never explores");
    assert_eq!(goal["depth"], "solid", "the depth default is filled in");
    assert_eq!(goal["startingPoint"], "new", "the saved default is used");
    assert_eq!(st.starting_point(), "new");
    let result = results(&h, &id, "goal_set");
    assert!(
        result[0].0.contains("explore stays off"),
        "the result says explore was forced off: {result:?}"
    );

    // A value outside the enums is refused, not stored.
    let bad = h.set_starting_point("sometimes").unwrap_err().to_string();
    assert!(bad.contains("measure, quick or new"), "{bad}");
    assert_eq!(h.settings().starting_point, "new");
}

/// The learner's writing instructions (Settings → Learning) are in the
/// tutor's next request, with a `{{` of theirs kept from reading as a
/// placeholder, and are gone from it once cleared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saved_writing_instructions_reach_the_tutor_until_cleared() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("writing-style");
    let h = harness(&repo, &config, &base).await;
    h.save_writing_style("  Write in French. Never print {{x}}.  ")
        .unwrap();

    let s = &*script;
    s.push("tutor", Reply::Text("Bonjour."));
    s.push("title", Reply::Text("Circuits"));
    h.start_teaching("I want to learn circuits").await.unwrap();
    let with = script.requests_of("tutor").pop().unwrap().to_string();
    assert!(
        with.contains("Write in French. Never print { {x}}."),
        "the saved instructions are in the tutor's prompt"
    );

    h.save_writing_style("").unwrap();
    s.push("tutor", Reply::Text("Hello."));
    s.push("title", Reply::Text("Optics"));
    h.start_teaching("I want to learn optics").await.unwrap();
    let without = script.requests_of("tutor").pop().unwrap().to_string();
    assert!(!without.contains("Write in French"));
    assert!(!without.contains("The learner's writing instructions"));

    // Too long to ride in every prompt: refused, and nothing is stored.
    let bad = h.save_writing_style(&"x".repeat(2001)).unwrap_err();
    assert!(bad.to_string().contains("at most 2000"), "{bad}");
    assert_eq!(h.settings().writing_style, "");
}

/// A session's own settings (Home's gear, More → Session settings) win over
/// Settings in that session only, survive a restart, and give way again once
/// removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sessions_own_settings_apply_to_that_session_alone() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("session-settings");
    let secrets = Arc::new(harness::secrets::SecretStore::memory());
    let h = harness_with_secrets(&repo, &config, &base, Arc::clone(&secrets)).await;
    h.save_writing_style("Write in French.").unwrap();

    let model = |model: &str, effort: Option<&str>| ModelChoice {
        provider: ProviderId::Deepseek,
        model: model.into(),
        effort: effort.map(Into::into),
    };
    let own = SessionSettings {
        roles: Roles {
            tutor: Some(model(" own-tutor ", Some("high"))),
            ..Default::default()
        },
        starting_point: Some("new".into()),
        writing_style: Some("Write in Arabic.".into()),
    };
    let last = || script.requests_of("tutor").pop().unwrap();
    let s = &*script;

    // Refused settings start nothing.
    let bad = SessionSettings {
        starting_point: Some("sometimes".into()),
        ..Default::default()
    };
    assert!(h.start_teaching_with("Circuits", &[], bad).await.is_err());
    assert!(h.list_sessions().unwrap().is_empty());

    s.push("tutor", Reply::Text("Hello."));
    let mine = h
        .start_teaching_with("Circuits", &[], own.clone())
        .await
        .unwrap()
        .id;
    let body = last();
    assert_eq!(body["model"], "own-tutor");
    assert_eq!(body["reasoning_effort"], "high");
    let text = body.to_string();
    assert!(text.contains("Write in Arabic.") && !text.contains("Write in French."));

    // Another session follows Settings.
    s.push("tutor", Reply::Text("Bonjour."));
    h.start_teaching("Optics").await.unwrap();
    let body = last();
    assert_eq!(body["model"], "fake-tutor");
    assert!(body.get("reasoning_effort").is_none(), "{body}");
    assert!(body.to_string().contains("Write in French."));

    // After a restart they still hold. The goal takes the session's starting
    // point, and an unset role falls back to the session's own Tutor model.
    drop(h);
    let h = Arc::new(Harness::open_with_secrets(&repo, &config, secrets).unwrap());
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "g1",
                "goal_set",
                json!({ "goal": "Circuits", "purpose": "curiosity", "successLooksLike": ["x"],
                    "materials": [], "outOfScope": [], "preferences": [], "orientationFirst": false }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("Recorded."));
    s.push("title", Reply::Text("Circuits"));
    h.send_learner_message(&mine, "Go on").await.unwrap();
    assert_eq!(last()["model"], "own-tutor");
    assert_eq!(h.session_state(&mine).unwrap().starting_point(), "new");
    // The scope research waits for `release`; the title doesn't.
    for _ in 0..100 {
        if !script.requests_of("title").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(script.requests_of("title")[0]["model"], "own-tutor");

    // Changed while the session is open, then removed: the next turn uses it.
    let mut changed = h.session_settings(&mine);
    changed
        .roles
        .set(ModelRole::Tutor, Some(model("other-tutor", None)));
    h.set_session_settings(&mine, changed).await.unwrap();
    s.push("tutor", Reply::Text("Sure."));
    h.send_learner_message(&mine, "More").await.unwrap();
    assert_eq!(last()["model"], "other-tutor");
    h.set_session_settings(&mine, SessionSettings::default())
        .await
        .unwrap();
    s.push("tutor", Reply::Text("Oui."));
    h.send_learner_message(&mine, "And more").await.unwrap();
    assert_eq!(last()["model"], "fake-tutor");

    // A deleted session leaves nothing behind, and an unknown one gets none.
    h.set_session_settings(&mine, own.clone()).await.unwrap();
    h.delete_session(&mine).unwrap();
    assert_eq!(h.session_settings(&mine), SessionSettings::default());
    assert!(h.set_session_settings(&mine, own).await.is_err());
}

/// A valid ULID string for a hand-written legacy file.
fn ulid_like() -> String {
    // 2026-01-01T00:00:00Z in ms, Crockford base32, plus fixed randomness.
    let ms: u64 = 1_767_225_600_000;
    let alphabet = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut time = String::new();
    let mut v = ms;
    for _ in 0..10 {
        time.insert(0, alphabet[(v % 32) as usize] as char);
        v /= 32;
    }
    format!("{time}0000000000000000")
}

fn chrono_year(_id: &str) -> String {
    "2026".into()
}

/// The exam plan counts its days from `exam.date`, so a phrase is refused
/// (with today's date, so the tutor can work the date out) and a date kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exam_goal_needs_a_real_date() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("goal-exam-date");
    let h = harness(&repo, &config, &base).await;

    let goal = |date: &str| {
        json!({
            "goal": "Pass the MA111 mid-term", "purpose": "exam",
            "exam": { "name": "MA111 mid-term", "date": date },
            "successLooksLike": ["16 MCQ in an hour"], "materials": [],
            "outOfScope": [], "preferences": [], "orientationFirst": false })
    };
    let s = &*script;
    s.push(
        "tutor",
        Reply::Calls("", vec![("g1", "goal_set", goal("in a few days"))]),
    );
    s.push(
        "tutor",
        Reply::Calls("", vec![("g2", "goal_set", goal("2099-01-10"))]),
    );
    s.push("tutor", Reply::Text("Recorded."));
    s.push("title", Reply::Text("MA111 mid-term"));
    let id = h
        .start_teaching("My mid-term is in a few days")
        .await
        .unwrap()
        .id;

    let result = results(&h, &id, "goal_set");
    let today = chrono::Utc::now().date_naive().to_string();
    assert!(
        result[0].1 && result[0].0.contains("YYYY-MM-DD") && result[0].0.contains(&today),
        "{result:?}"
    );
    assert!(!result[1].1, "{result:?}");
    let goal = h.session_state(&id).unwrap().goal.unwrap();
    assert_eq!(goal["exam"]["date"], "2099-01-10");
}
