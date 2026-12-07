//! End-to-end proof of the question formats of architecture §4.12 as revised
//! on 2026-12-06 (`docs/learning-system.md` §16): `multi` and `draw` for the
//! tutor, `draw` and the card deck for the coach. A scripted model drives
//! real sessions; the assertions are on what the model was offered, what the
//! learner may see, and what reaches the outcome log.

mod common;

use std::sync::Arc;

use common::*;
use harness::graph::{append, provenance, GraphOp};
use harness::providers::{ModelInfo, ProviderId};
use harness::state::Kind;
use harness::Harness;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
const OHM: &str = "ohm";
const KVL: &str = "kvl";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// `ohm` feeds the plan's node and `kvl`; all three are ideas a deck can ask.
fn seed_graph(repo: &std::path::Path) {
    let node = |id: &str, title: &str, home: &str| {
        GraphOp::node(
            id,
            Some(title),
            "A statement.",
            Kind::Mechanism,
            home,
            Some(provenance("import", None, "seed")),
        )
    };
    append(
        repo,
        &[
            GraphOp::topic("basics", "Basics", None),
            GraphOp::topic("circuits", "Circuits", None),
            node(OHM, "Ohm's law", "basics"),
            node(NODE, "The divider rule", "circuits"),
            node(KVL, "Kirchhoff's voltage law", "circuits"),
            GraphOp::edge(OHM, NODE, "requires", None, None, None),
            GraphOp::edge(OHM, KVL, "requires", None, None, None),
        ],
    )
    .unwrap();
}

/// What the catalog says about the Tutor model's vision, written where the
/// harness reads it at start: `None` leaves the model unknown.
fn know_vision(config: &std::path::Path, base: &str, vision: Option<bool>) {
    let Some(vision) = vision else { return };
    let mut model: ModelInfo =
        serde_json::from_value(json!({ "id": "fake-tutor", "name": "Fake tutor" })).unwrap();
    model.capabilities.vision = Some(vision);
    let provider = serde_json::to_value(ProviderId::Deepseek).unwrap();
    let mut providers = serde_json::Map::new();
    providers.insert(
        provider.as_str().unwrap().to_owned(),
        json!({ "baseUrl": base, "fetchedAt": 0, "models": [model] }),
    );
    std::fs::create_dir_all(config).unwrap();
    std::fs::write(
        config.join("models-cache.json"),
        json!({ "providers": providers }).to_string(),
    )
    .unwrap();
}

struct Rig {
    script: Arc<Script>,
    release: Arc<Semaphore>,
    h: Arc<Harness>,
    repo: std::path::PathBuf,
}

/// A harness over a seeded graph, with the two gates of a drawing question
/// set: what is known of the model's vision, and whether the UI reported a
/// scratch pad.
async fn rig(name: &str, vision: Option<bool>, pad: bool) -> Rig {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs(name);
    seed_graph(&repo);
    know_vision(&config, &base, vision);
    let h = harness(&repo, &config, &base).await;
    if pad {
        h.set_scratch_pad(true);
    }
    Rig {
        script,
        release,
        h,
        repo,
    }
}

fn outcomes(repo: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(repo.join("practice/outcomes.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn system(request: &Value) -> &str {
    request["messages"][0]["content"].as_str().unwrap()
}

/// The JSON schema of one tool as the model was sent it.
fn schema<'a>(request: &'a Value, tool: &str) -> Option<&'a Value> {
    request["tools"]
        .as_array()?
        .iter()
        .find(|t| t["function"]["name"] == tool)
        .map(|t| &t["function"]["parameters"]["properties"])
}

fn offers(list: &Value, value: &str) -> bool {
    list.as_array()
        .is_some_and(|a| a.iter().any(|v| v == value))
}

/// Whether a tutor request offers the drawing format: the enum value, its
/// fields and its prompt block. Asserts that they agree.
fn tutor_draws(request: &Value) -> bool {
    let q = schema(request, "question_ask").expect("question_ask");
    let v = schema(request, "verdict_record").expect("verdict_record");
    let parts = [
        offers(&q["format"]["enum"], "draw"),
        q.get("rubric").is_some(),
        q.get("figure").is_some(),
        v.get("criteria").is_some(),
        system(request).contains("`format: \"draw\"`"),
    ];
    assert!(
        parts.iter().all(|p| *p == parts[0]),
        "the drawing format is half offered: {parts:?}"
    );
    parts[0]
}

/// The same for a coach request.
fn coach_draws(request: &Value) -> bool {
    let commit = schema(request, "problem_commit").expect("problem_commit");
    let conclude = schema(request, "problem_conclude").expect("problem_conclude");
    let parts = [
        offers(&commit["type"]["enum"], "draw"),
        conclude.get("criteria").is_some(),
        system(request).contains("`type: \"draw\"`"),
    ];
    assert!(
        parts.iter().all(|p| *p == parts[0]),
        "the drawing type is half offered: {parts:?}"
    );
    parts[0]
}

fn call(id: &'static str, name: &'static str, args: Value) -> Reply {
    Reply::Calls("", vec![(id, name, args)])
}

fn queue(script: &Script, agent: &'static str, replies: Vec<Reply>) {
    for r in replies {
        script.push(agent, r);
    }
}

/// The first tutor request of a new Learn session (measuring).
async fn first_tutor_request(r: &Rig) -> Value {
    r.script
        .push("tutor", Reply::Text("What do you want to learn?"));
    r.script.push("title", Reply::Text("Dividers"));
    let id = r.h.start_teaching("dividers").await.unwrap().id;
    r.h.wait_background(&id).await;
    r.script.requests_of("tutor")[0].clone()
}

/// The first coach request of a new Practice session. The coach only talks,
/// so the turn fails after its nudges; the request is what is read.
async fn first_coach_request(r: &Rig, format: &str, size: Option<u32>) -> Value {
    for _ in 0..3 {
        r.script.push("coach", Reply::Text("Thinking."));
    }
    let _ = r.h.start_practice(&[], format, size).await;
    r.script.requests_of("coach")[0].clone()
}

/// The ideas the app asked cards or problems for, from its `next:` request.
fn next_request(body: &Value) -> Value {
    let mut all = String::new();
    for m in body["messages"].as_array().into_iter().flatten() {
        match &m["content"] {
            Value::String(s) => all.push_str(s),
            Value::Array(parts) => {
                for p in parts {
                    all.push_str(p["text"].as_str().unwrap_or(""));
                }
            }
            _ => {}
        }
        all.push('\n');
    }
    let at = all.rfind("next: ").expect("a next: request");
    let mut stream =
        serde_json::Deserializer::from_str(&all[at + "next: ".len()..]).into_iter::<Value>();
    stream.next().unwrap().unwrap()
}

fn rubric() -> Value {
    json!([
        { "id": "weight", "criterion": "An arrow straight down from the block", "essential": true },
        { "id": "normal", "criterion": "An arrow away from the slope, at a right angle to it", "essential": true },
        { "id": "labels", "criterion": "Each arrow is named", "essential": false }
    ])
}

fn marks(weight: &str, normal: &str, labels: &str) -> Value {
    let entry = |id: &str, mark: &str| {
        json!({ "id": id, "mark": mark,
            "seen": if mark == "missing" { "" } else { "an arrow at the block" } })
    };
    json!([
        entry("weight", weight),
        entry("normal", normal),
        entry("labels", labels)
    ])
}

// ---------------------------------------------------------------------------
// Who is offered what
// ---------------------------------------------------------------------------

/// The drawing question exists for an agent only while this screen has a pad
/// and the model is not known to be blind. Otherwise its enum value, its
/// fields and its prompt text are all gone, so a model can't ask for a
/// drawing nobody can make or that it can't read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_drawing_format_follows_the_model_and_the_screen() {
    let states = [
        ("blind", Some(false), true, false),
        ("no-pad", Some(true), false, false),
        ("unknown", None, true, true),
        ("sees", Some(true), true, true),
    ];
    for (name, vision, pad, offered) in states {
        let r = rig(&format!("formats-gate-tutor-{name}"), vision, pad).await;
        let request = first_tutor_request(&r).await;
        assert_eq!(tutor_draws(&request), offered, "tutor, {name}");

        let r = rig(&format!("formats-gate-coach-{name}"), vision, pad).await;
        let request = first_coach_request(&r, "stream", None).await;
        assert_eq!(coach_draws(&request), offered, "coach, {name}");
    }
    // A set is graded once, at the end, with no exchange: no drawing there
    // even with both gates open.
    let r = rig("formats-gate-coach-set", Some(true), true).await;
    let request = first_coach_request(&r, "set", Some(2)).await;
    assert!(!coach_draws(&request));
}

/// Cards are the coach's and only in a deck; graded questions with options
/// are the tutor's. Neither agent is told about the other's formats.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_agent_is_offered_only_its_own_formats() {
    let r = rig("formats-roles-tutor", Some(true), true).await;
    let tutor = first_tutor_request(&r).await;
    let names = tool_names(&tutor);
    assert!(names.contains(&"question_ask".to_owned()));
    let q = schema(&tutor, "question_ask").unwrap();
    assert!(offers(&q["format"]["enum"], "multi"));
    assert!(system(&tutor).contains("`format: \"multi\"`"));
    for card_tool in ["cards_commit", "cards_grade"] {
        assert!(!names.contains(&card_tool.to_owned()), "{card_tool}");
        assert!(!system(&tutor).contains(card_tool), "{card_tool} in prompt");
    }

    let r = rig("formats-roles-stream", Some(true), true).await;
    let stream = first_coach_request(&r, "stream", None).await;
    let names = tool_names(&stream);
    for tool in ["problem_commit", "problem_conclude"] {
        assert!(names.contains(&tool.to_owned()), "{tool}");
    }
    for tool in [
        "question_ask",
        "verdict_record",
        "cards_commit",
        "cards_grade",
    ] {
        assert!(!names.contains(&tool.to_owned()), "{tool} in a stream");
    }
    assert!(!system(&stream).contains("`format: \"multi\"`"));
    assert!(!system(&stream).contains("cards_commit"));

    let r = rig("formats-roles-cards", Some(true), true).await;
    let deck = first_coach_request(&r, "cards", None).await;
    let names = tool_names(&deck);
    for tool in ["cards_commit", "cards_grade"] {
        assert!(names.contains(&tool.to_owned()), "{tool}");
    }
    for tool in ["problem_commit", "problem_conclude", "question_ask"] {
        assert!(!names.contains(&tool.to_owned()), "{tool} in a deck");
    }
    assert!(system(&deck).contains("cards_commit"));
    assert!(!system(&deck).contains("`format: \"multi\"`"));
    // A deck has no drawing type either: `problem_commit` isn't there to carry it.
    assert!(!system(&deck).contains("`type: \"draw\"`"));
}

// ---------------------------------------------------------------------------
// The tutor's drawing question
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drawing_question_is_committed_drawn_marked_and_recorded() {
    let r = rig("formats-draw-tutor", Some(true), true).await;
    let id = session_awaiting_approval(
        &r.h,
        &r.script,
        &r.release,
        vec![call("w1", "plan_write", plan_args(&[]))],
    )
    .await;
    let question = |rubric: Value| {
        json!({ "role": "check", "level": "use", "nodeId": NODE, "format": "draw",
            "prompt": "A block rests on a slope. Draw the forces on it.",
            "answer": "Weight straight down, the normal force away from the slope.",
            "rubric": rubric, "explanation": "Two forces act." })
    };
    // Commit first: without a rubric the question is refused and the learner
    // sees nothing; the second call carries one.
    queue(
        &r.script,
        "tutor",
        vec![
            call("q0", "question_ask", question(Value::Null)),
            call("q1", "question_ask", question(rubric())),
        ],
    );
    r.h.approve(&id, vec![]).await.unwrap();
    let asked = results(&r.h, &id, "question_ask");
    assert_eq!(asked.len(), 1, "only the refusal has a result: {asked:?}");
    assert!(asked[0].1 && asked[0].0.contains("before any drawing exists"));
    let pending = r.h.session_state(&id).unwrap().pending_call.unwrap();
    assert_eq!(pending.call_id, "q1");
    assert!(tutor_draws(r.script.requests_of("tutor").last().unwrap()));

    // An answer in words is not a drawing; the question stays open.
    let words = json!({ "answer": "weight and normal force", "thinking": "", "confidence": 70 });
    let err = r.h.answer(&id, "q1", words).await.unwrap_err();
    assert!(err.to_string().contains("draw your answer"), "{err}");
    assert!(r.h.session_state(&id).unwrap().pending_call.is_some());

    // The marks must cover the committed criteria exactly, and the verdict
    // is the one they give: two refusals, then the consistent call.
    let verdict = |call_id: &'static str, verdict: &str, criteria: Value| {
        call(
            call_id,
            "verdict_record",
            json!({ "questionId": "q1", "verdict": verdict, "note": "n", "criteria": criteria }),
        )
    };
    let mut extra = marks("met", "partly", "missing");
    extra
        .as_array_mut()
        .unwrap()
        .push(json!({ "id": "friction", "mark": "missing", "seen": "" }));
    queue(
        &r.script,
        "tutor",
        vec![
            call(
                "v0",
                "verdict_record",
                json!({ "questionId": "q1", "verdict": "correct", "note": "n" }),
            ),
            verdict("v1", "partial", extra),
            verdict("v2", "correct", marks("met", "partly", "missing")),
            verdict("v3", "partial", marks("met", "partly", "missing")),
            Reply::Text("The weight is right; the normal force leans."),
        ],
    );
    let sketch = r.h.stage_image(PNG, Some("Scratch pad.png")).unwrap();
    let drawn = json!({ "answer": "", "thinking": "", "confidence": 70,
        "sketches": [{ "in": "answer", "attachment": sketch }] });
    // The pad goes away with the drawing already made (the window shrank,
    // or the session is continued on a phone): the answer is still taken.
    r.h.set_scratch_pad(false);
    r.h.answer(&id, "q1", drawn).await.unwrap();
    r.h.wait_background(&id).await;

    // The model got the picture right after the answer.
    let requests = r.script.requests_of("tutor");
    let grading = &requests[requests.len() - 5];
    let has_image = grading["messages"].as_array().unwrap().iter().any(|m| {
        m["content"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
    });
    assert!(has_image, "no picture in the grading request");
    // Without a pad no new drawing can be asked for, but the verdict this
    // one is owed can still carry its marks.
    let ask = schema(grading, "question_ask").unwrap();
    assert!(!offers(&ask["format"]["enum"], "draw"));
    let verdict_fields = schema(grading, "verdict_record").unwrap();
    assert!(verdict_fields.get("criteria").is_some());

    let verdicts = results(&r.h, &id, "verdict_record");
    assert_eq!(verdicts.len(), 4, "{verdicts:?}");
    assert!(
        verdicts[0].1 && verdicts[0].0.contains("criteria"),
        "{verdicts:?}"
    );
    assert!(
        verdicts[1].1 && verdicts[1].0.contains("friction"),
        "{verdicts:?}"
    );
    assert!(
        verdicts[2].1 && verdicts[2].0.contains("partial"),
        "{verdicts:?}"
    );
    assert!(!verdicts[3].1, "{verdicts:?}");

    // One outcome, graded by vision, with the score the marks give.
    let log = outcomes(&r.repo);
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0]["grader"], "vision");
    assert_eq!(log[0]["verdict"], "partial");
    assert_eq!(log[0]["score"], 50);
    assert_eq!(log[0]["targets"], json!([NODE]));
    assert_eq!(r.h.learner_nodes().unwrap()[NODE].reviews, 1);
    // A partial drawing is not a passing check.
    let st = r.h.session_state(&id).unwrap();
    assert!(!st.checks[NODE].iter().any(|c| c.verdict == "correct"));
}

// ---------------------------------------------------------------------------
// The tutor's multi question
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_multi_answer_is_graded_by_code_and_a_missed_option_does_not_pass() {
    let r = rig("formats-multi", None, false).await;
    let id = session_awaiting_approval(
        &r.h,
        &r.script,
        &r.release,
        vec![call("w1", "plan_write", plan_args(&[]))],
    )
    .await;
    let multi = |prompt: &str| {
        json!({ "role": "check", "level": "explain", "nodeId": NODE, "format": "multi",
            "prompt": prompt,
            "options": ["The current is the same in both", "The larger one drops more",
                "The voltages are always equal"],
            "answers": ["The current is the same in both", "The larger one drops more"],
            "explanation": "One current; the drop follows the resistance." })
    };
    r.script.push(
        "tutor",
        call(
            "q1",
            "question_ask",
            multi("Two resistors in series: which hold?"),
        ),
    );
    r.h.approve(&id, vec![]).await.unwrap();

    // One right option, the other missed: partial, graded with no verdict
    // call, and the section can't close on it.
    queue(
        &r.script,
        "tutor",
        vec![
            call(
                "d1",
                "section_done",
                json!({ "sectionId": "s1", "evidence": "answered", "carryOver": "" }),
            ),
            call(
                "q2",
                "question_ask",
                multi("Two unequal resistors share one current: which hold?"),
            ),
        ],
    );
    let half = json!({ "answers": ["The larger one drops more"], "thinking": "",
        "confidence": 70 });
    r.h.answer(&id, "q1", half).await.unwrap();
    let stored: Value = serde_json::from_str(&results(&r.h, &id, "question_ask")[0].0).unwrap();
    assert_eq!(stored["verdict"], "partial");
    assert_eq!(stored["missed"], json!(["The current is the same in both"]));
    assert_eq!(stored["wronglyChosen"], json!([]));
    let done = results(&r.h, &id, "section_done");
    assert!(done[0].1, "a partial answer closed the section: {done:?}");

    // A wrong option chosen is wrong, whatever else was ticked.
    r.script.push("tutor", Reply::Text("Not always equal."));
    let with_wrong = json!({ "answers": ["The current is the same in both",
        "The larger one drops more", "The voltages are always equal"],
        "thinking": "", "confidence": 90 });
    r.h.answer(&id, "q2", with_wrong).await.unwrap();
    r.h.wait_background(&id).await;

    let log = outcomes(&r.repo);
    let read: Vec<(&str, &str, &str)> = log
        .iter()
        .map(|o| {
            (
                o["verdict"].as_str().unwrap(),
                o["layer"].as_str().unwrap(),
                o["grader"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            ("partial", "discrimination", "committed"),
            ("wrong", "discrimination", "committed")
        ]
    );
    assert!(
        r.script.unexpected.lock().unwrap().is_empty(),
        "a multi answer needs no grading call"
    );
}

// ---------------------------------------------------------------------------
// The coach's drawing problem
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drawing_problem_is_judged_on_a_drawing_by_its_committed_rubric() {
    let r = rig("formats-draw-coach", Some(true), true).await;
    let problem = |rubric: Value| {
        json!({
            "statement": "A crate sits on a ramp in a warehouse. Draw every force on the crate.",
            "targets": [NODE], "hosts": [], "layer": "recall", "level": "use",
            "cueDistance": 1, "isDistractor": false, "type": "draw",
            "solution": [
                { "move": "Find what touches the crate", "usesNode": OHM, "decisionPoint": false },
                { "move": "Draw one arrow per force", "usesNode": NODE, "decisionPoint": true }
            ],
            "finalAnswer": "Weight straight down and the normal force away from the ramp.",
            "acceptableVariants": [], "rubric": rubric, "surface": "a warehouse ramp"
        })
    };
    // `ohm` is held, so a move may use it.
    let at = (chrono::Utc::now() - chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let held = json!({ "opId": "seed", "at": at, "sessionId": "old", "problemId": "seed",
        "targets": [OHM], "hosts": [], "layer": "recall", "format": "stream",
        "verdict": "correct", "confidence": 70, "hintRung": null, "grader": "committed",
        "durationSec": 60 });
    std::fs::create_dir_all(r.repo.join("practice")).unwrap();
    std::fs::write(r.repo.join("practice/outcomes.jsonl"), format!("{held}\n")).unwrap();

    queue(
        &r.script,
        "coach",
        vec![
            // Commit first: no rubric, no problem.
            call("c0", "problem_commit", problem(json!([]))),
            call("c1", "problem_commit", problem(rubric())),
        ],
    );
    queue(
        &r.script,
        "checker",
        vec![
            call(
                "a1",
                "audit_submit",
                json!({ "techniques": [{ "name": "statics", "confidence": 0.5, "cuedBy": "the ramp" }],
                    "firstMove": "look at the crate", "obviousAfter": "not obvious" }),
            ),
            call(
                "n1",
                "necessity_submit",
                json!({ "solvedWithout": false, "route": "needs it" }),
            ),
        ],
    );
    let id =
        r.h.start_practice(&[NODE.to_owned()], "stream", None)
            .await
            .unwrap()
            .id;
    let view = serde_json::to_value(r.h.practice_state(&id).unwrap()).unwrap();
    assert_eq!(view["status"], "open", "{view}");
    assert_eq!(view["problems"][0]["type"], "draw");
    assert!(
        !view.to_string().contains("An arrow straight down"),
        "the rubric reached the learner before the verdict: {view}"
    );

    let conclude = |call_id: &'static str, verdict: &str, criteria: Value| {
        call(
            call_id,
            "problem_conclude",
            json!({ "verdict": verdict, "hintRung": null, "note": "n", "criteria": criteria }),
        )
    };
    // Words alone: the coach may not conclude a drawing problem on them.
    queue(
        &r.script,
        "coach",
        vec![
            conclude("k0", "correct", marks("met", "met", "met")),
            Reply::Text("Send me the drawing."),
        ],
    );
    r.h.practice_submit(&id, "Weight down, normal force out.", Some(70), &[])
        .await
        .unwrap();
    assert!(outcomes(&r.repo).len() == 1, "nothing concluded on words");

    // With the drawing: a verdict the marks don't give is refused, then the
    // one they give concludes it.
    queue(
        &r.script,
        "coach",
        vec![
            conclude("k1", "partial", marks("met", "met", "partly")),
            conclude("k2", "correct", marks("met", "met", "partly")),
            Reply::Text("Both forces are there."),
        ],
    );
    let sketch = r.h.stage_image(PNG, Some("Scratch pad.png")).unwrap();
    // The pad is gone by the time the drawing is judged: the coach can
    // still mark the criteria, and can't commit another drawing problem.
    r.h.set_scratch_pad(false);
    r.h.practice_submit(&id, "Here it is.", Some(70), &[sketch])
        .await
        .unwrap();
    let judging = r.script.requests_of("coach");
    let judging = &judging[judging.len() - 3];
    let commit = schema(judging, "problem_commit").unwrap();
    assert!(!offers(&commit["type"]["enum"], "draw"));
    let conclude_fields = schema(judging, "problem_conclude").unwrap();
    assert!(conclude_fields.get("criteria").is_some());

    let log = outcomes(&r.repo);
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[1]["grader"], "vision");
    assert_eq!(log[1]["verdict"], "correct");
    assert_eq!(log[1]["score"], 83);
    assert_eq!(log[1]["format"], "stream");
    let view = serde_json::to_value(r.h.practice_state(&id).unwrap()).unwrap();
    let result = &view["problems"][0]["result"];
    assert_eq!(result["criteria"][2]["mark"], "partly");
    assert_eq!(result["criteria"][0]["seen"], "an arrow at the block");
    assert!(
        r.script.unexpected.lock().unwrap().is_empty(),
        "{:?}",
        r.script.unexpected.lock().unwrap()
    );
}

// ---------------------------------------------------------------------------
// The card deck
// ---------------------------------------------------------------------------

/// A deck written from the app's request: one card per idea, the back built
/// from the idea's id. `leak` puts the first back into its own front.
fn deck(leak: bool) -> Reply {
    Reply::Dynamic(Arc::new(move |body: &Value| {
        let cards: Vec<Value> = next_request(body)
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, plan)| {
                let target = plan["target"].as_str().unwrap();
                let back = format!("BACK-{target}");
                let front = if leak && i == 0 {
                    format!("Is it {back}?")
                } else {
                    format!("What does card {} ask for?", i + 1)
                };
                json!({ "problemId": plan["problemId"], "front": front, "back": back,
                    "accept": [format!("ALT-{target}")] })
            })
            .collect();
        (
            String::new(),
            vec![(
                "d".to_owned(),
                "cards_commit".to_owned(),
                json!({ "cards": cards }),
            )],
        )
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deck_is_matched_by_code_and_only_the_rest_goes_to_the_coach() {
    let r = rig("formats-cards", None, false).await;
    // A deck with a card that shows its own answer is refused whole.
    queue(&r.script, "coach", vec![deck(true), deck(false)]);
    let id = r.h.start_practice(&[], "cards", None).await.unwrap().id;
    assert!(
        r.script.requests_of("checker").is_empty(),
        "a card names its idea: no checker job"
    );
    let written = r.script.requests_of("coach").len();
    assert_eq!(written, 2, "one refusal, one deck");

    let view = serde_json::to_value(r.h.practice_state(&id).unwrap()).unwrap();
    assert_eq!(
        (&view["format"], &view["status"]),
        (&json!("cards"), &json!("cards-open"))
    );
    let cards = view["problems"].as_array().unwrap().clone();
    assert_eq!(cards.len(), 3, "three ideas in the graph, three cards");
    // Nothing the UI can read holds a back before its card is answered.
    let session = serde_json::to_string(&r.h.load_session(&id).unwrap()).unwrap();
    for shown in [view.to_string(), session] {
        assert!(
            !shown.contains("BACK-") && !shown.contains("ALT-"),
            "{shown}"
        );
    }
    let card_id = |i: usize| cards[i]["problemId"].as_str().unwrap().to_owned();
    let target_of = |i: usize| {
        let plans = next_request(&r.script.requests_of("coach")[0]);
        let plan = plans
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["problemId"] == cards[i]["problemId"])
            .unwrap()
            .clone();
        plan["target"].as_str().unwrap().to_owned()
    };

    // A match (case and a final stop aside) concludes with no model call.
    let first = format!("back-{}.", target_of(0));
    r.h.practice_card_answer(&id, &card_id(0), &first, false)
        .await
        .unwrap();
    let view = serde_json::to_value(r.h.practice_state(&id).unwrap()).unwrap();
    let card = &view["problems"][0];
    assert_eq!(card["status"], "concluded");
    assert_eq!(card["card"]["matched"], true);
    assert_eq!(card["card"]["back"], format!("BACK-{}", target_of(0)));
    assert!(
        view["problems"][1]["card"].get("back").is_none()
            && !view["problems"][1].to_string().contains("BACK-"),
        "an unanswered card gave up its back"
    );
    // The answer is locked: a second one is refused.
    let again =
        r.h.practice_card_answer(&id, &card_id(0), "other", false)
            .await;
    assert!(again.unwrap_err().to_string().contains("already answered"));

    // "I don't know" is concluded by code too.
    r.h.practice_card_answer(&id, &card_id(1), "", true)
        .await
        .unwrap();
    assert_eq!(
        r.script.requests_of("coach").len(),
        written,
        "no model call so far"
    );

    // The last answer doesn't match: it stays open, and one coach turn
    // judges it against the committed back.
    let open = card_id(2);
    let grade_id = open.clone();
    queue(
        &r.script,
        "coach",
        vec![
            Reply::Dynamic(Arc::new(move |_| {
                (
                    String::new(),
                    vec![(
                        "g".to_owned(),
                        "cards_grade".to_owned(),
                        json!({ "grades": [{ "problemId": grade_id, "verdict": "wrong",
                            "missClass": "cue", "note": "another fact" }] }),
                    )],
                )
            })),
            Reply::Text("Look at the third idea again."),
        ],
    );
    r.h.practice_card_answer(&id, &open, "something else entirely", false)
        .await
        .unwrap();
    assert_eq!(
        r.script.requests_of("coach").len(),
        written + 2,
        "one grading turn"
    );
    let asked = r.script.requests_of("coach")[written].clone();
    let request = asked["messages"].to_string();
    assert!(
        request.contains("something else entirely")
            && request.contains(&format!("BACK-{}", target_of(2))),
        "the coach judges the answer against its committed back"
    );
    let view = serde_json::to_value(r.h.practice_state(&id).unwrap()).unwrap();
    assert_eq!(view["status"], "cards-review");
    assert_eq!(view["problems"][2]["card"]["matched"], false);

    // Three outcomes, all cards; none of them makes its idea practised.
    let log = outcomes(&r.repo);
    let read: Vec<(&str, &str, &str, &str)> = log
        .iter()
        .map(|o| {
            (
                o["format"].as_str().unwrap(),
                o["verdict"].as_str().unwrap(),
                o["layer"].as_str().unwrap(),
                o["grader"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            ("cards", "correct", "recall", "committed"),
            ("cards", "dontknow", "recall", "committed"),
            ("cards", "wrong", "recall", "committed")
        ]
    );
    assert!(log
        .iter()
        .all(|o| o.get("confidence").is_none() && o["cueDistance"] == 0));
    let model = harness::learner::load(&r.repo).unwrap();
    let recalled = model.node(&target_of(0)).unwrap();
    assert!(recalled.layers.recall && !recalled.practised);
    assert!(
        recalled.retrievability(chrono::Utc::now()) >= harness::learner::DESIRED_RETENTION,
        "a recalled card is not due at once"
    );
    assert!(
        r.script.unexpected.lock().unwrap().is_empty(),
        "{:?}",
        r.script.unexpected.lock().unwrap()
    );
}
