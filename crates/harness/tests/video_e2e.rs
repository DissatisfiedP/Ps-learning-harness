//! Having a video watched, through the real runtime with a scripted model:
//! who is offered the tool and when (the tutor while it measures, the
//! planner and the researcher; never the teaching tutor), what a call must
//! carry, how the tutor's notes arrive, and the limit per run. No video is
//! fetched: the links name a host that can't exist (`.invalid`), so every
//! watch fails at the download, which is as far as these rules go. The
//! download and the service are tested in `video.rs` and `providers`.
mod common;

use std::sync::Arc;

use common::*;
use harness::providers::ProviderId;
use harness::Op;
use serde_json::json;
use tokio::sync::Semaphore;

const QUESTION: &str = "Where is the probe when the output settles?";

fn watch(id: &'static str, need: Option<&str>) -> (&'static str, &'static str, serde_json::Value) {
    let mut args = json!({ "url": "https://video.invalid/lecture.mp4", "question": QUESTION });
    if let Some(need) = need {
        args["visualNeed"] = json!(need);
    }
    (id, "video_watch", args)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tutor_has_a_video_watched_in_the_background_only_with_a_key_and_a_reason() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("video-tutor");
    let h = harness(&repo, &config, &base).await;
    let s = &*script;

    // No key: the tutor is neither given the tool nor told about it.
    s.push("tutor", Reply::Text("Hello."));
    s.push("title", Reply::Text("Circuits"));
    h.start_teaching("I want to learn circuits").await.unwrap();
    let before = script.requests_of("tutor").pop().unwrap();
    assert!(!tool_names(&before).contains(&"video_watch".to_owned()));
    assert!(!before.to_string().contains("Having a video watched"));

    // With one: a call that doesn't say what it needs from the picture is
    // refused at once; one that does is acknowledged and runs as a job.
    h.save_api_key(ProviderId::Twelvelabs, "tl-test-key")
        .unwrap();
    s.push("tutor", Reply::Calls("", vec![watch("v0", None)]));
    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![watch(
                "v1",
                Some("The probe's position is shown, never said."),
            )],
        ),
    );
    s.push(
        "tutor",
        Reply::Text("While that is watched: what is a divider?"),
    );
    s.push("title", Reply::Text("Op-amps"));
    // The job's end wakes the tutor with the notes.
    s.push(
        "tutor",
        Reply::Text("The video could not be watched, so here is the idea in words."),
    );
    let id = h
        .start_teaching("I want to learn op-amps")
        .await
        .unwrap()
        .id;
    h.wait_background(&id).await;

    let offered = &script.requests_of("tutor")[1];
    assert!(tool_names(offered).contains(&"video_watch".to_owned()));
    assert!(offered
        .to_string()
        .contains("### Having a video watched"));
    let answers = results(&h, &id, "video_watch");
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert!(
        answers[0].1 && answers[0].0.contains("`visualNeed`"),
        "{answers:?}"
    );
    assert!(
        !answers[1].1 && answers[1].0.contains("[video notes]"),
        "{answers:?}"
    );

    // One job, for the call that was accepted; its end is in the
    // conversation as a tagged message the tutor was woken with.
    let all = ops(&h, &id);
    let jobs: Vec<_> = all
        .iter()
        .filter_map(|op| match op {
            Op::Job(j) if j.kind == "video" => Some((j.state.as_str(), j.question.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        jobs.first(),
        Some(&("queued", Some(QUESTION.to_owned()))),
        "{jobs:?}"
    );
    assert_eq!(jobs.last().map(|j| j.0), Some("failed"), "{jobs:?}");
    let notes: Vec<_> = all
        .iter()
        .filter_map(|op| match op {
            Op::Message(m) if m.tag.as_deref() == Some("video-notes") => Some(m.content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with(&format!(
            "[video notes] {QUESTION} — the video could not be watched: "
        )),
        "{}",
        notes[0]
    );
    let woken = script.requests_of("tutor").pop().unwrap().to_string();
    assert!(
        woken.contains("[video notes]"),
        "the tutor's next turn has the notes"
    );
    assert!(script.unexpected.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_researcher_may_send_two_videos_a_run() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("video-researcher");
    let h = harness(&repo, &config, &base).await;
    h.save_api_key(ProviderId::Twelvelabs, "tl-test-key")
        .unwrap();
    let s = &*script;

    s.push(
        "tutor",
        Reply::Calls(
            "",
            vec![(
                "g1",
                "goal_set",
                json!({ "goal": "Op-amp feedback", "purpose": "curiosity",
                    "successLooksLike": ["explain the virtual short"], "materials": [],
                    "outOfScope": [], "preferences": [], "orientationFirst": false }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("Let's begin."));
    s.push("title", Reply::Text("Op-amp feedback"));
    let need = Some("The scope trace is shown, never described.");
    s.push(
        "researcher",
        Reply::Calls(
            "",
            vec![watch("v1", need), watch("v2", need), watch("v3", need)],
        ),
    );
    s.push(
        "researcher",
        Reply::Calls(
            "",
            vec![(
                "b1",
                "brief_submit",
                json!({ "kind": "scope", "summary": "Feedback rests on loop gain.",
                    "strands": [{ "name": "loop gain", "why": "root", "kind": "mechanism", "prerequisites": [] }] }),
            )],
        ),
    );
    s.push("tutor", Reply::Text("The brief is in."));
    let id = h
        .start_teaching("I want to learn op-amp feedback")
        .await
        .unwrap()
        .id;
    release.add_permits(2);
    h.wait_background(&id).await;

    let asked = script.requests_of("researcher");
    assert!(tool_names(&asked[0]).contains(&"video_watch".to_owned()));
    assert!(asked[0].to_string().contains("## Having a video watched"));
    // Two were tried (and failed at the download); the third was not.
    let result = |call: &str| tool_message(&asked[1], call).unwrap();
    for call in ["v1", "v2"] {
        assert!(
            result(call).starts_with("video_watch failed: "),
            "{}",
            result(call)
        );
        assert!(!result(call).contains("already sent"), "{}", result(call));
    }
    assert!(
        result("v3").contains("2 videos were already sent in this run"),
        "{}",
        result("v3")
    );
}

/// The tool belongs to working out what is to be learned. The planner has
/// it, waits for the notes and is held to two videos a run; once the plan
/// is approved and teaching starts, the tutor has it no longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_planner_may_have_a_video_watched_and_the_teaching_tutor_may_not() {
    let script = Arc::new(Script::default());
    let release = Arc::new(Semaphore::new(0));
    let base = serve(Arc::clone(&script), Arc::clone(&release)).await;
    let (repo, config) = temp_dirs("video-planner");
    let h = harness(&repo, &config, &base).await;
    h.save_api_key(ProviderId::Twelvelabs, "tl-test-key")
        .unwrap();
    let need = Some("The scope trace is shown, never described.");
    let planner = vec![
        Reply::Calls(
            "",
            vec![watch("vp1", need), watch("vp2", need), watch("vp3", need)],
        ),
        Reply::Calls("", vec![("w1", "plan_write", plan_args(&[]))]),
    ];
    let id = session_awaiting_approval(&h, &script, &release, planner).await;

    let has_tool =
        |request: &serde_json::Value| tool_names(request).contains(&"video_watch".to_owned());
    let measuring = &script.requests_of("tutor")[0];
    assert!(has_tool(measuring));
    let planning = script.requests_of("planner");
    assert!(has_tool(&planning[0]));
    assert!(planning[0].to_string().contains("**A video's picture.**"));
    // The planner's run waited for each watch (they fail at the download)
    // and planned on; the third was not tried.
    let result = |call: &str| tool_message(&planning[1], call).unwrap();
    for call in ["vp1", "vp2"] {
        assert!(
            result(call).starts_with("video_watch refused: "),
            "{}",
            result(call)
        );
        assert!(!result(call).contains("already sent"), "{}", result(call));
    }
    assert!(
        result("vp3").contains("2 videos were already sent in this run"),
        "{}",
        result("vp3")
    );

    script.push("tutor", Reply::Text("Dividers first."));
    h.approve(&id, vec![]).await.unwrap();
    h.wait_background(&id).await;
    let teaching = script.requests_of("tutor").pop().unwrap();
    assert!(teaching.to_string().contains("# Current phase: teach"));
    assert!(!has_tool(&teaching));
    assert!(!teaching.to_string().contains("Having a video watched"));
    // It is still told what the researcher can do with a video.
    assert!(teaching
        .to_string()
        .contains("It can also have a video model watch the picture"));
    assert!(script.unexpected.lock().unwrap().is_empty());
}
