//! Built-in native plugins through the agent loop (docs/plugins.md §12):
//! consent decides what the planner and tutor are offered, a granted native
//! tool dispatches, an answer-mode native grades the learner's work, and the
//! mobile rule refuses a desktop-only native tool. The model is scripted;
//! toolchains are real where they exist on this machine (python3 with SymPy
//! for `cas`, python3 for `repl`) and those parts are skipped, loudly, where
//! they don't.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::*;
use harness::plugins::native::{cas, repl};
use harness::{Harness, Op};
use serde_json::{json, Value};
use tokio::sync::Semaphore;

fn info(h: &Harness, id: &str) -> harness::plugins::PluginInfo {
    h.plugins().into_iter().find(|p| p.id == id).unwrap()
}

/// The same repo and config directory opened again, as after a restart.
fn reopen(repo: &Path, config: &Path) -> Harness {
    Harness::open_with_secrets(
        repo,
        config,
        Arc::new(harness::secrets::SecretStore::memory()),
    )
    .unwrap()
}

fn settings(config: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap()
}

fn listed(list: &Value, id: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|v| v == id))
}
/// Whether a catalog (the planner's plugin list) has a line for plugin `id`.
/// The planner prompt also names plugins in its examples, so match the line.
fn lists(catalog: &str, id: &str) -> bool {
    catalog.contains(&format!("(`{id}`):"))
}

/// The planner's first request, which carries the plugin catalog.
fn catalog(s: &Script) -> String {
    s.requests_of("planner")[0]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn system(body: &Value) -> String {
    body["messages"][0]["content"].as_str().unwrap().to_owned()
}

fn artifacts(h: &Harness, id: &str) -> Vec<Value> {
    ops(h, id)
        .iter()
        .filter_map(|o| match o {
            Op::Artifact(a) => serde_json::to_value(a).ok(),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtins_that_declare_permissions_start_off_but_live_search_and_enabling_is_the_recorded_consent(
) {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("native-consent");
    let h = harness(&repo, &config, &base).await;

    let natives: Vec<_> = h.plugins().into_iter().filter(|p| p.builtin).collect();
    let ids: Vec<&str> = natives.iter().map(|p| p.id.as_str()).collect();
    for id in [
        "cas",
        "code-parse",
        "code-runner",
        "image-set",
        "live-search",
        "repl",
        "sandbox",
    ] {
        assert!(ids.contains(&id), "{id} is a built-in: {ids:?}");
    }
    for p in &natives {
        // Off until consent exactly when a permission is declared, except
        // live search, which is on from the start.
        let starts_on = p.permissions.is_empty() || p.id == "live-search";
        assert_eq!(p.enabled, starts_on, "{}: {p:?}", p.id);
        assert_eq!(p.source, "built-in", "{}", p.id);
        // Running programs needs the local toolchains a phone doesn't have.
        if p.permissions.iter().any(|x| x == "exec") {
            assert_eq!(p.platforms, ["desktop"], "{} claims mobile", p.id);
        }
        assert!(p.on_platform, "{} should run on desktop", p.id);
    }
    assert_eq!(info(&h, "code-parse").platforms, ["desktop", "mobile"]);
    assert!(settings(&config).get("enabledPlugins").is_none());

    // A built-in can be turned off, not removed.
    let err = h.remove_plugin("cas").unwrap_err().to_string();
    assert!(
        err.contains("built-in") || err.contains("built in"),
        "{err}"
    );

    // Enabling one with permissions records the consent in settings.json and
    // it survives a restart; disabling withdraws it.
    h.set_plugin_enabled("cas", true).unwrap();
    assert!(listed(&settings(&config)["enabledPlugins"], "cas"));
    assert!(info(&h, "cas").enabled);
    let h = reopen(&repo, &config);
    assert!(info(&h, "cas").enabled, "consent lost across a restart");
    assert!(
        !info(&h, "repl").enabled,
        "consent leaked to another plugin"
    );
    h.set_plugin_enabled("cas", false).unwrap();
    let after = settings(&config);
    assert!(after
        .get("enabledPlugins")
        .is_none_or(|l| !listed(l, "cas")));
    assert!(listed(&after["disabledPlugins"], "cas"));
    let h = reopen(&repo, &config);
    assert!(!info(&h, "cas").enabled);

    // Live search is on with nothing recorded as consent. Turned off, it
    // stays off across a restart: the learner's choice outranks the default.
    assert!(!info(&h, "live-search").permissions.is_empty());
    h.set_plugin_enabled("live-search", false).unwrap();
    assert!(listed(&settings(&config)["disabledPlugins"], "live-search"));
    let h = reopen(&repo, &config);
    assert!(!info(&h, "live-search").enabled, "the default came back");
    h.set_plugin_enabled("live-search", true).unwrap();
    assert!(info(&reopen(&repo, &config), "live-search").enabled);

    // One without permissions needs no consent: it is on from the start,
    // stays off when switched off, and records nothing as consent.
    h.set_plugin_enabled("code-parse", false).unwrap();
    assert!(!info(&reopen(&repo, &config), "code-parse").enabled);
    h.set_plugin_enabled("code-parse", true).unwrap();
    assert!(settings(&config)
        .get("enabledPlugins")
        .is_none_or(|l| !listed(l, "code-parse")));
    assert!(info(&reopen(&repo, &config), "code-parse").enabled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_native_is_offered_and_dispatched_once_consented_and_replays() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("native-grant");
    let h = harness(&repo, &config, &base).await;
    let s = &*script;

    // The planner's catalog lists the built-ins that are on from the start
    // (the permission-free one and live search) and not the ones still
    // waiting for consent.
    let id = session_awaiting_approval(
        &h,
        s,
        &release,
        vec![Reply::Calls(
            "",
            vec![("w1", "plan_write", plan_args(&["code-parse"]))],
        )],
    )
    .await;
    let catalogue = catalog(s);
    for on in ["code-parse", "live-search"] {
        assert!(lists(&catalogue, on), "{on} missing: {catalogue}");
    }
    for gated in ["cas", "repl", "code-runner", "image-set", "sandbox"] {
        assert!(!lists(&catalogue, gated), "{gated} offered before consent");
    }

    // Granted by the plan: the tutor gets its tools and its prompt fragment,
    // and a call runs the real parser.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![
                (
                    "e1",
                    "code_parse_errors",
                    json!({ "language": "python", "source": "def f(x)\n    return x\n" }),
                ),
                (
                    "o1",
                    "code_parse_outline",
                    json!({ "language": "python", "source": "class A:\n    def m(self):\n        pass\n" }),
                ),
            ],
        ),
    );
    s.push("tutor", Reply::Text("Look at line 1."));
    h.approve(&id, vec![]).await.unwrap();
    assert_eq!(h.session_state(&id).unwrap().active_plugins, ["code-parse"]);
    let request = s.requests_of("tutor").pop().unwrap();
    let offered = tool_names(&request);
    for tool in [
        "code_parse_errors",
        "code_parse_outline",
        "code_parse_locate",
    ] {
        assert!(offered.contains(&tool.to_owned()), "{tool} in {offered:?}");
    }
    for tool in ["cas_check", "repl_eval", "repl_task"] {
        assert!(!offered.contains(&tool.to_owned()), "{tool} in {offered:?}");
    }
    assert!(
        system(&request).contains("Code structure"),
        "the plugin's tutor fragment is in the system prompt"
    );
    let parsed = results(&h, &id, "code_parse_errors");
    assert!(
        !parsed[0].1 && parsed[0].0.contains("1 syntax error") && parsed[0].0.contains("line 1"),
        "{parsed:?}"
    );
    let outline = results(&h, &id, "code_parse_outline");
    assert!(
        !outline[0].1 && outline[0].0.contains("A") && outline[0].0.contains("m"),
        "{outline:?}"
    );
    let call = &tool_ops(&h, &id, "code_parse_errors")[0];
    assert_eq!(call["plugin"], "code-parse");
    assert_eq!(call["platforms"], json!(["desktop", "mobile"]));

    // `cas` isn't consented: the tutor's request asks the learner instead of
    // taking it.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "r0",
                "plugin_request",
                json!({ "plugin": "cas", "reason": "check it" }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("By hand, then."));
    h.send_learner_message(&id, "Can you check the algebra?")
        .await
        .unwrap();
    let asked = results(&h, &id, "plugin_request");
    assert!(
        !asked[0].1 && asked[0].0.contains("`cas`") && asked[0].0.contains("asked to allow"),
        "{asked:?}"
    );
    assert_eq!(h.session_state(&id).unwrap().active_plugins, ["code-parse"]);

    // The learner consents in Settings: it is active from the tutor's next
    // turn, and a call dispatches to the real engine.
    h.set_plugin_enabled("cas", true).unwrap();
    s.push("tutor", Reply::Text("I can check it now."));
    h.send_learner_message(&id, "Please check it.")
        .await
        .unwrap();
    assert_eq!(
        h.session_state(&id).unwrap().active_plugins,
        ["code-parse", "cas"]
    );
    let after = s.requests_of("tutor").pop().unwrap();
    assert!(tool_names(&after).contains(&"cas_check".to_owned()));
    assert!(system(&after).contains("CAS check"));

    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "c1",
                "cas_check",
                json!({ "code": "print(expand((x + 1)**2))" }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("Confirmed."));
    h.send_learner_message(&id, "Expand it.").await.unwrap();
    let checked = results(&h, &id, "cas_check");
    let engine = cas::check("print(1)");
    if engine.as_ref().is_ok_and(|o| o.ok) {
        assert!(
            !checked[0].1 && checked[0].0.contains("x**2 + 2*x + 1"),
            "{checked:?}"
        );
    } else {
        eprintln!("skipped the live SymPy call: {engine:?}");
        assert!(
            checked[0].1,
            "an unavailable engine is reported as an error: {checked:?}"
        );
    }
    let call = &tool_ops(&h, &id, "cas_check")[0];
    assert_eq!(call["plugin"], "cas");
    assert_eq!(call["platforms"], json!(["desktop"]));
    assert!(script.unexpected.lock().unwrap().is_empty());

    // Restart: the grants replay from the log and consent is still on file.
    drop(h);
    let h = reopen(&repo, &config);
    assert!(info(&h, "cas").enabled);
    assert_eq!(
        h.session_state(&id).unwrap().active_plugins,
        ["code-parse", "cas"]
    );
}

/// A built-in that waits for consent is found by `plugin_search`, may be
/// planned, and is offered to the learner where it is wanted: allowing it
/// makes it active there. One the learner turned off is never offered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_built_in_waiting_for_consent_is_offered_where_it_is_wanted() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("native-offer");
    let h = harness(&repo, &config, &base).await;
    let s = &*script;
    let offers = |id: &str| -> Vec<(String, String, String, String)> {
        h.session_state(id)
            .unwrap()
            .install_offers
            .into_iter()
            .map(|o| (o.section_id, o.plugin, o.by, o.action))
            .collect()
    };
    let offer = |plugin: &str, by: &str| {
        (
            "s1".to_owned(),
            plugin.to_owned(),
            by.to_owned(),
            "enable".to_owned(),
        )
    };

    // The planner finds `cas` by searching and may plan with it.
    let id = session_awaiting_approval(
        &h,
        s,
        &release,
        vec![
            Reply::Calls("", vec![("ps", "plugin_search", json!({ "query": "cas" }))]),
            Reply::Calls("", vec![("w1", "plan_write", plan_args(&["cas"]))]),
        ],
    )
    .await;
    let hits: Value = serde_json::from_str(&results(&h, &id, "plugin_search")[0].0).unwrap();
    let hit = hits
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "cas")
        .expect("cas is found");
    assert_eq!(hit["builtIn"], true, "{hit}");
    assert_eq!(hit["permissions"], json!(["exec"]), "{hit}");

    // Its section starts without it, and the device asks the learner.
    s.push("tutor", Reply::Text("By hand for now."));
    h.approve(&id, vec![]).await.unwrap();
    assert!(h.session_state(&id).unwrap().active_plugins.is_empty());
    assert_eq!(offers(&id), [offer("cas", "plan")]);

    // Allowing it grants it for the section and wakes the tutor with it.
    h.set_plugin_enabled("cas", true).unwrap();
    s.push("tutor", Reply::Text("Now with the algebra tool."));
    h.resolve_install_offer(&id, "cas", true).await.unwrap();
    assert_eq!(h.session_state(&id).unwrap().active_plugins, ["cas"]);
    assert!(offers(&id).is_empty());
    let after = s.requests_of("tutor").pop().unwrap();
    assert!(tool_names(&after).contains(&"cas_check".to_owned()));
    assert!(after.to_string().contains("allowed `cas`"), "{after}");

    // The tutor asks for two more: one the learner turned off themselves
    // stays off; one still waiting for consent is offered.
    h.set_plugin_enabled("repl", false).unwrap();
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![
                (
                    "r1",
                    "plugin_request",
                    json!({ "plugin": "repl", "reason": "to try it" }),
                ),
                (
                    "r2",
                    "plugin_request",
                    json!({ "plugin": "code-runner", "reason": "to run it" }),
                ),
            ],
        ),
    );
    s.push("tutor", Reply::Text("One moment."));
    h.send_learner_message(&id, "Can we run code?")
        .await
        .unwrap();
    let asked = results(&h, &id, "plugin_request");
    assert!(
        asked[0].1 && asked[0].0.contains("not available"),
        "{asked:?}"
    );
    assert!(
        !asked[1].1 && asked[1].0.contains("asked to allow"),
        "{asked:?}"
    );
    assert_eq!(offers(&id), [offer("code-runner", "tutor")]);
    assert!(
        script.unexpected.lock().unwrap().is_empty(),
        "{:?}",
        script.unexpected.lock().unwrap()
    );
}

fn repl_question(artifact: &str, prompt: &str) -> Value {
    json!({ "role": "check", "level": "use", "nodeId": NODE, "format": "free", "prompt": prompt,
        "answer": "result = sum(range(11))",
        "view": { "artifactId": artifact, "task": "Make `result` the sum of 1 to 10.", "target": {} } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repl_task_is_graded_by_the_native_on_the_cards_final_state() {
    if repl::Lang::Python.toolchain().is_err() {
        eprintln!("skipped: no python3 on PATH");
        return;
    }
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("native-repl");
    let h = harness(&repo, &config, &base).await;
    let s = &*script;

    // Not consented yet: the card and its view are unreachable.
    let err = h
        .plugin_view_call(
            "repl",
            "input",
            json!({ "artifactId": "X", "lang": "python", "input": "1" }),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("disabled"), "{err}");
    h.set_plugin_enabled("repl", true).unwrap();

    let id = session_awaiting_approval(
        &h,
        s,
        &release,
        vec![Reply::Calls(
            "",
            vec![("w1", "plan_write", plan_args(&["repl"]))],
        )],
    )
    .await;
    assert!(lists(&catalog(s), "repl"));

    // The tutor evaluates for itself (state persists across its calls) and
    // makes the learner's task card.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![
                ("v1", "repl_eval", json!({ "lang": "python", "input": "n = 6" })),
                ("v2", "repl_eval", json!({ "lang": "python", "input": "n * 7" })),
                (
                    "t1",
                    "repl_task",
                    json!({ "lang": "python", "prompt": "Make `result` the sum of 1 to 10.", "check": "result == 55" }),
                ),
            ],
        ),
    );
    s.push("tutor", Reply::Text("Your turn."));
    h.approve(&id, vec![]).await.unwrap();
    assert_eq!(h.session_state(&id).unwrap().active_plugins, ["repl"]);
    let evals = results(&h, &id, "repl_eval");
    assert!(!evals[1].1 && evals[1].0.contains("42"), "{evals:?}");
    let made = artifacts(&h, &id);
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0]["pluginId"], "repl");
    assert_eq!(made[0]["tool"], "repl_task");
    assert_eq!(made[0]["input"]["check"], "result == 55");
    let card = made[0]["artifactId"].as_str().unwrap().to_owned();
    // The committed check never reaches the learner's card or the artifact data.
    let shown = format!("{} {}", made[0]["data"], made[0]["fallbackSvg"]);
    assert!(!shown.contains("55"), "{shown}");

    // Ask with the card as the answer surface; the learner works in the card.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![("q1", "question_ask", repl_question(&card, "Do it."))],
        ),
    );
    h.send_learner_message(&id, "ready").await.unwrap();
    assert_eq!(
        h.session_state(&id).unwrap().pending_call.unwrap().call_id,
        "q1"
    );
    let entered = h
        .plugin_view_call(
            "repl",
            "input",
            json!({ "artifactId": card, "lang": "python", "input": "result = sum(range(10))" }),
        )
        .unwrap();
    assert_eq!(entered["ok"], true, "{entered}");
    // The next question waits for the tutor's verdict on this one.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![
                (
                    "r1",
                    "verdict_record",
                    json!({ "questionId": "q1", "verdict": "wrong", "note": "summed 0 to 9" }),
                ),
                ("q2", "question_ask", repl_question(&card, "Again.")),
            ],
        ),
    );
    h.answer(&id, "q1", json!({ "answer": { "submitted": true } }))
        .await
        .unwrap();
    let wrong: Value =
        serde_json::from_str(&tool_message(&s.requests_of("tutor").pop().unwrap(), "q1").unwrap())
            .unwrap();
    assert_eq!(wrong["view"]["correct"], false, "{wrong}");
    assert_eq!(wrong["questionId"], "q1");

    h.plugin_view_call(
        "repl",
        "input",
        json!({ "artifactId": card, "lang": "python", "input": "result = sum(range(11))" }),
    )
    .unwrap();
    s.push("tutor", Reply::Text("That holds."));
    h.answer(&id, "q2", json!({ "answer": { "submitted": true } }))
        .await
        .unwrap();
    let right: Value =
        serde_json::from_str(&tool_message(&s.requests_of("tutor").pop().unwrap(), "q2").unwrap())
            .unwrap();
    assert_eq!(right["view"]["correct"], true, "{right}");
    assert_eq!(
        right["view"]["transcript"].as_array().unwrap().len(),
        2,
        "{right}"
    );
    // Grading is evidence for the tutor: the one verdict is the tutor's own.
    assert_eq!(results(&h, &id, "verdict_record").len(), 1);

    // Withdrawing consent stops the card: no more inputs, no more grading.
    h.set_plugin_enabled("repl", false).unwrap();
    let err = h
        .plugin_view_call(
            "repl",
            "input",
            json!({ "artifactId": card, "lang": "python", "input": "1" }),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("disabled"), "{err}");
    assert!(script.unexpected.lock().unwrap().is_empty());
}

/// Another device on `repo`: config dir `<root>/<name>`, platform mobile.
async fn phone(repo: &Path, name: &str, base: &str) -> Arc<Harness> {
    let config = repo.parent().unwrap().join(name);
    let h = harness(repo, &config, base).await;
    h.set_platform("mobile").unwrap();
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mobile_rule_keeps_desktop_only_natives_off_the_phone() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("native-mobile");
    let s = &*script;

    // Desktop: consent, plan, a real call to a desktop-only native.
    let desk = harness(&repo, &config, &base).await;
    desk.set_plugin_enabled("cas", true).unwrap();
    let id = session_awaiting_approval(
        &desk,
        s,
        &release,
        vec![Reply::Calls(
            "",
            vec![("w1", "plan_write", plan_args(&["cas"]))],
        )],
    )
    .await;
    s.push("tutor", Reply::Text("Section one."));
    desk.approve(&id, vec![]).await.unwrap();
    assert_eq!(desk.session_state(&id).unwrap().active_plugins, ["cas"]);
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![("c1", "cas_check", json!({ "code": "print(1 + 1)" }))],
        ),
    );
    s.push("tutor", Reply::Text("Two."));
    desk.send_learner_message(&id, "what is 1 + 1?")
        .await
        .unwrap();
    assert_eq!(
        tool_ops(&desk, &id, "cas_check")[0]["platforms"],
        json!(["desktop"])
    );

    // The phone: the session is locked and names the plugin; unlocking it
    // never gives the phone the tool.
    let p = phone(&repo, "phone", &base).await;
    let cas_on_phone = info(&p, "cas");
    assert!(!cas_on_phone.on_platform);
    assert!(info(&p, "code-parse").on_platform);
    let session = p.load_session(&id).unwrap();
    assert!(session.summary.read_only);
    assert_eq!(
        session.summary.read_only_reason.as_deref(),
        Some("desktop-plugin")
    );
    assert_eq!(
        session.summary.desktop_only_plugins,
        std::slice::from_ref(&cas_on_phone.title)
    );
    p.mobile_unlock(&id).unwrap();
    s.push(
        "tutor",
        Reply::Calls("", vec![("c2", "cas_check", json!({ "code": "print(2)" }))]),
    );
    s.push("tutor", Reply::Text("By hand."));
    p.send_learner_message(&id, "and 2?").await.unwrap();
    let request = s.requests_of("tutor").into_iter().rev().nth(1).unwrap();
    assert!(!tool_names(&request).contains(&"cas_check".to_owned()));
    let refused = results(&p, &id, "cas_check");
    let last = refused.last().unwrap();
    assert!(
        last.1 && last.0.contains("`cas` only runs on desktop"),
        "{refused:?}"
    );

    // A session planned on the phone is offered only what runs there.
    let planned = session_awaiting_approval(
        &p,
        s,
        &release,
        vec![Reply::Calls(
            "",
            vec![("w1", "plan_write", plan_args(&["code-parse"]))],
        )],
    )
    .await;
    let planner = s.requests_of("planner").pop().unwrap()["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(lists(&planner, "code-parse"), "{planner}");
    for gone in ["cas", "repl", "code-runner"] {
        assert!(!lists(&planner, gone), "{gone} offered on a phone");
    }
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "e1",
                "code_parse_errors",
                json!({ "language": "rust", "source": "fn main( {}" }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("The parenthesis."));
    p.approve(&planned, vec![]).await.unwrap();
    let parsed = results(&p, &planned, "code_parse_errors");
    assert!(
        !parsed[0].1 && !parsed[0].0.contains("parses cleanly"),
        "{parsed:?}"
    );
    assert!(!p.load_session(&planned).unwrap().summary.read_only);
    assert!(script.unexpected.lock().unwrap().is_empty());
}

/// A set image: one flat colour.
fn flat_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// The pictures in a chat request: each data URL with the index of the
/// message it is in.
fn pictures(body: &Value) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, message) in body["messages"].as_array().unwrap().iter().enumerate() {
        for part in message["content"].as_array().into_iter().flatten() {
            if part["type"] == "image_url" {
                let url = part["image_url"]["url"].as_str().unwrap_or_default();
                out.push((i, url.to_owned()));
            }
        }
    }
    out
}

/// Perceptual feedback end to end (docs/plugins.md §12, `image-set`): a
/// drill whose figure gives nothing away, a graded item that names the
/// image the learner missed, the tutor's look at it (the gridded picture
/// follows the tool result, once per request), and the figure the learner
/// gets with the feature outlined on the picture.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missed_drill_image_is_looked_at_and_shown_with_the_feature_marked() {
    use base64::Engine as _;
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("native-image-marks");
    let h = harness(&repo, &config, &base).await;
    let s = &*script;
    // File names spell the label, as a learner's folders usually do.
    for (label, rgb) in [
        ("corvus-crow", [40, 40, 40]),
        ("corvus-raven", [70, 70, 110]),
    ] {
        let dir = repo.join("image-sets/birds").join(label);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..2 {
            std::fs::write(
                dir.join(format!("{label}-{i}.png")),
                flat_png(640, 480, rgb),
            )
            .unwrap();
        }
    }
    h.set_plugin_enabled("image-set", true).unwrap();
    let id = session_awaiting_approval(
        &h,
        s,
        &release,
        vec![Reply::Calls(
            "",
            vec![("w1", "plan_write", plan_args(&["image-set"]))],
        )],
    )
    .await;

    // The drill, then the question on its figure, with the key copied from
    // the drill's result.
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "d1",
                "image_set_drill",
                json!({ "setId": "birds", "n": 2, "format": "classify", "interleave": true }),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Dynamic(Arc::new(|body: &Value| {
            let drill = tool_message(body, "d1").unwrap();
            let line = |prefix: &str| {
                drill
                    .lines()
                    .find_map(|l| l.strip_prefix(prefix))
                    .unwrap()
                    .to_owned()
            };
            let target: Value = serde_json::from_str(&line("target: ")).unwrap();
            let figure = line("artifact: ")
                .split_whitespace()
                .next()
                .unwrap()
                .to_owned();
            (
                String::new(),
                vec![(
                    "q1".to_owned(),
                    "question_ask".to_owned(),
                    json!({ "role": "check", "level": "use", "nodeId": NODE, "format": "free",
                        "prompt": "Which bird is each?", "answer": "the drill's key",
                        "view": { "artifactId": figure, "task": "Pick the label for each image.",
                            "target": target } }),
                )],
            )
        })),
    );
    h.approve(&id, vec![]).await.unwrap();
    assert_eq!(
        h.session_state(&id).unwrap().pending_call.unwrap().call_id,
        "q1",
        "unexpected: {:?}",
        s.unexpected.lock().unwrap()
    );

    // Before the learner answers, the figure says nothing about the
    // answers: no label on an image, no file name.
    let made = artifacts(&h, &id);
    assert_eq!(made.len(), 1);
    let before = format!("{} {}", made[0]["data"]["items"], made[0]["fallbackSvg"]);
    assert!(
        !before.contains("corvus-") && !before.contains(".png"),
        "the drill figure gives its answers away"
    );
    assert_eq!(
        made[0]["data"]["choices"],
        json!(["corvus-crow", "corvus-raven"])
    );

    // The learner takes the first image for the other bird. The tutor reads
    // which image that was from the graded item and looks at it, then shows
    // it with the cells it chose.
    let asked = tool_ops(&h, &id, "question_ask");
    let target = &asked[0]["args"]["view"]["target"];
    let truth = target["key"][0].as_str().unwrap();
    let missed = target["images"][0][0].as_str().unwrap();
    let other = if truth == "corvus-crow" {
        "corvus-raven"
    } else {
        "corvus-crow"
    };
    s.push(
        "tutor",
        Reply::Dynamic(Arc::new(|body: &Value| {
            let graded: Value = serde_json::from_str(&tool_message(body, "q1").unwrap()).unwrap();
            let items = graded["view"]["items"].as_array().unwrap();
            let item = items.iter().find(|i| i["correct"] == false).unwrap();
            (
                String::new(),
                vec![(
                    "k1".to_owned(),
                    "image_set_show".to_owned(),
                    json!({ "setId": "birds", "images": item["images"], "look": true }),
                )],
            )
        })),
    );
    s.push(
        "tutor",
        Reply::Dynamic(Arc::new(|body: &Value| {
            let looked = tool_message(body, "k1").unwrap();
            let line = looked
                .lines()
                .find_map(|l| l.strip_prefix("looked at: "))
                .unwrap();
            let mut again: Value = serde_json::from_str(line).unwrap();
            again["images"][0]["marks"] = json!([{ "cells": ["B2", "C2"], "note": "heavy bill" }]);
            (
                String::new(),
                vec![("m1".to_owned(), "image_set_show".to_owned(), again)],
            )
        })),
    );
    s.push("tutor", Reply::Text("Look at the outlined bill."));
    h.answer(
        &id,
        "q1",
        json!({ "answer": { "answers": [other, target["key"][1]] } }),
    )
    .await
    .unwrap();
    assert!(
        script.unexpected.lock().unwrap().is_empty(),
        "{:?}",
        script.unexpected.lock().unwrap()
    );
    let shows = results(&h, &id, "image_set_show");
    assert_eq!(shows.len(), 2, "{shows:?}");
    assert!(
        !shows[0].1 && shows[0].0.contains("columns A–D"),
        "{}",
        shows[0].0
    );
    let ready = format!("Figure ready: `{truth}` {missed}, under its label, 1 feature outlined.");
    assert!(
        !shows[1].1 && shows[1].0.starts_with(&ready),
        "{}",
        shows[1].0
    );

    // No picture goes to the model until it asks. From the look on, each
    // request carries that one picture, right after the look's result.
    let requests = s.requests_of("tutor");
    let (asked_to_look, earlier): (Vec<&Value>, Vec<&Value>) = requests
        .iter()
        .partition(|r| tool_message(r, "k1").is_some());
    assert!(earlier.iter().all(|r| pictures(r).is_empty()));
    assert_eq!(asked_to_look.len(), 2, "the show and the closing reply");
    for request in &asked_to_look {
        let seen = pictures(request);
        assert_eq!(seen.len(), 1, "one image was looked at");
        let messages = request["messages"].as_array().unwrap();
        let at = seen[0].0;
        assert_eq!(messages[at]["role"], "user");
        assert_eq!(messages[at - 1]["tool_call_id"], "k1", "{messages:?}");
        let said = messages[at]["content"][0]["text"].as_str().unwrap();
        assert!(said.contains(missed) && said.contains("grid"), "{said}");
    }
    // It is the small gridded copy, not the file.
    let url = &pictures(asked_to_look[0])[0].1;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(
            url.strip_prefix("data:image/jpeg;base64,")
                .expect("a JPEG data URL"),
        )
        .unwrap();
    let picture = image::load_from_memory(&bytes).unwrap();
    assert_eq!((picture.width(), picture.height()), (512, 384));

    // The learner's figure: the image under the set's label, the cells
    // outlined on the picture, the note by the outline. 640×480 shown alone
    // is 320×240 at (98, 36), so B2 with C2 is its middle half across and
    // its second quarter down.
    let made = artifacts(&h, &id);
    assert_eq!(made.len(), 2);
    let figure = &made[1];
    assert_eq!(figure["tool"], "image_set_show");
    assert_eq!(figure["data"]["static"], true);
    let svg = figure["fallbackSvg"].as_str().unwrap();
    assert_eq!(svg.matches("<image ").count(), 1);
    assert!(
        svg.contains(&format!(">{truth}</text>")),
        "the set's label is not on the figure"
    );
    assert!(
        svg.contains(r#"<rect x="178.0" y="96.0" width="160.0" height="60.0" fill="none""#),
        "no outline over B2–C2"
    );
    assert!(svg.contains(">heavy bill</text>"), "the note");

    // That figure is only a picture: the drill view can't draw it, so it
    // can't be the answer surface of a question.
    let shown = figure["artifactId"].as_str().unwrap();
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "q2",
                "question_ask",
                json!({ "role": "check", "level": "use", "nodeId": NODE, "format": "free",
                    "prompt": "And this one?", "answer": "raven",
                    "view": { "artifactId": shown, "task": "Pick the label.", "target": {} } }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("In words, then."));
    h.send_learner_message(&id, "ok").await.unwrap();
    let refused = results(&h, &id, "question_ask")
        .into_iter()
        .find(|r| r.1)
        .expect("the question on the static figure is refused");
    assert!(refused.0.contains("static figure"), "{}", refused.0);
    assert!(h.session_state(&id).unwrap().pending_call.is_none());
    assert!(script.unexpected.lock().unwrap().is_empty());
}
