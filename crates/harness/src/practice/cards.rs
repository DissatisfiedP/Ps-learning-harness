//! The card deck (architecture §4.12–4.13, `docs/learning-system.md` §16): a
//! third practice format, for keeping what an idea states retrievable.
//!
//! - The scheduler picks the ideas (`scheduler::plan_cards`), the coach
//!   writes one card for each and commits the whole deck in one
//!   `cards_commit` call. Code checks every card; there is no answer script
//!   and no checker job, because a card names its idea.
//! - The learner answers one card at a time
//!   ([`Harness::practice_card_answer`]). No model runs. The answer is
//!   locked as an attempt first; only then may the UI be given the back.
//!   Code compares the answer with the back and the accepted variants
//!   ([`card_match`]): a match concludes the card as `correct`. Code never
//!   concludes a card as wrong.
//! - When the last card is answered, the answers code could not match go to
//!   the coach in one app message, and it judges them in one `cards_grade`
//!   call against the backs it committed.
//!
//! Each concluded card appends one outcome (`format: cards`, layer `recall`,
//! cue distance 0) through `finish_problem`, like any problem.

use std::sync::Arc;

use providers::Role;
use serde_json::{json, Value};

use crate::agent::{done, refuse, Exec};
use crate::learner::Layer;
use crate::sessions::{self, Op};
use crate::tools::opt_str;
use crate::{Error, Harness};

use super::coach::conclusion_from;
use super::state::{PracticeState, ProblemRecord, Status};
use super::{tag, Checks, Conclusion, PracticeEvent, Problem, ProblemType};

/// Longest front of a card.
pub const MAX_FRONT_CHARS: usize = 300;
/// Longest back of a card, and longest accepted variant.
pub const MAX_BACK_CHARS: usize = 200;
/// Most accepted variants on one card.
pub const MAX_ACCEPT: usize = 6;
/// Longest typed answer to a card.
pub const MAX_ANSWER_CHARS: usize = 500;
/// A back shorter than this may occur inside its front (`a`, `2`, `is`).
const MIN_LEAK_CHARS: usize = 4;

/// A typed answer as it is compared: lower case, whitespace runs collapsed,
/// a pair of quotes around the whole thing removed, and sentence
/// punctuation at the end (`. , ; : ?`) dropped.
///
/// Nothing else is trimmed. A sign, a percent sign, a leading decimal point,
/// a factorial mark or a prime changes what an answer says, and code may
/// only confirm an answer, so `-5` never matches `5`.
fn normalise(s: &str) -> String {
    let lowered = s.to_lowercase();
    let mut text = lowered.split_whitespace().collect::<Vec<_>>().join(" ");
    let ends = |c: char| matches!(c, '.' | ',' | ';' | ':' | '?' | ' ');
    loop {
        let trimmed = text.trim_matches(' ').trim_end_matches(ends);
        let quoted = ['"', '\'', '`'].into_iter().find_map(|q| {
            let inner = trimmed.strip_prefix(q)?.strip_suffix(q)?;
            (!inner.contains(q)).then_some(inner)
        });
        match quoted {
            Some(inner) => text = inner.to_owned(),
            None => return trimmed.to_owned(),
        }
    }
}

/// Whether a typed answer is the committed back or one of the accepted
/// variants, by [`normalise`]. An empty answer matches nothing.
pub(crate) fn card_match(answer: &str, back: &str, accept: &[String]) -> bool {
    let answer = normalise(answer);
    if answer.is_empty() {
        return false;
    }
    normalise(back) == answer || accept.iter().any(|a| normalise(a) == answer)
}

/// One card of an accepted `cards_commit` call.
#[derive(Debug, Clone, PartialEq)]
struct Card {
    problem_id: String,
    front: String,
    back: String,
    accept: Vec<String>,
}

fn text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The accepted variants of a card: absent, or up to [`MAX_ACCEPT`] strings
/// of 1 to [`MAX_BACK_CHARS`] characters.
fn accept_from(item: &Value, problems: &mut Vec<String>) -> Vec<String> {
    let items = match item.get("accept") {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push("`accept` is an array of strings".into());
            return Vec::new();
        }
    };
    if items.len() > MAX_ACCEPT {
        problems.push(format!("`accept` lists at most {MAX_ACCEPT} variants"));
    }
    let mut out = Vec::new();
    for item in items {
        let variant = item.as_str().map(str::trim).unwrap_or("");
        let length = variant.chars().count();
        if length == 0 || length > MAX_BACK_CHARS {
            problems.push(format!(
                "each `accept` entry is a string of 1 to {MAX_BACK_CHARS} characters"
            ));
            break;
        }
        out.push(variant.to_owned());
    }
    out
}

/// One card's fields, or everything wrong with them.
fn card_from(id: &str, item: &Value) -> Result<Card, Vec<String>> {
    let mut problems: Vec<String> = Vec::new();
    let front = text(item, "front").unwrap_or("");
    let back = text(item, "back").unwrap_or("");
    let sides = [
        ("front", front, MAX_FRONT_CHARS),
        ("back", back, MAX_BACK_CHARS),
    ];
    for (side, value, most) in sides {
        let length = value.chars().count();
        if length == 0 || length > most {
            problems.push(format!("`{side}` is 1 to {most} characters"));
        }
        // The learner reads both sides exactly as written.
        if let Some(found) = crate::finalcopy::false_start(value) {
            problems.push(format!(
                "`{side}` holds a false start (\"{found}\"): the learner reads it as written, so state it once"
            ));
        }
    }
    let accept = accept_from(item, &mut problems);
    let key = normalise(back);
    if key.chars().count() >= MIN_LEAK_CHARS && normalise(front).contains(&key) {
        problems.push(
            "the `front` contains the `back`: the card would show its own answer; reword the front"
                .into(),
        );
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Card {
        problem_id: id.to_owned(),
        front: front.to_owned(),
        back: back.to_owned(),
        accept,
    })
}

/// Validate a `cards_commit` call as a whole against the cards still to
/// write (`writing`: the `problemId`s of the app's request, in order). `Ok`
/// is the deck in that order; `Err` lists every problem found, and the
/// caller commits nothing.
fn deck_from(args: &Value, writing: &[&str]) -> Result<Vec<Card>, Vec<String>> {
    let Some(items) = args.get("cards").and_then(Value::as_array) else {
        let shape = "`cards` is required: an array of `{ problemId, front, back, accept? }`, one card for each idea of the request";
        return Err(vec![shape.into()]);
    };
    let mut problems: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let mut deck: Vec<Card> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let n = i + 1;
        let Some(id) = text(item, "problemId") else {
            problems.push(format!(
                "card {n} needs the `problemId` of its idea in the request"
            ));
            continue;
        };
        if !writing.contains(&id) {
            problems.push(format!(
                "card {n}: `{id}` is not a `problemId` of the request"
            ));
            continue;
        }
        if seen.contains(&id) {
            problems.push(format!("`{id}` has two cards: write one card per idea"));
            continue;
        }
        seen.push(id);
        match card_from(id, item) {
            Ok(card) => deck.push(card),
            Err(why) => problems.extend(why.iter().map(|w| format!("card `{id}`: {w}"))),
        }
    }
    for id in writing {
        if !seen.contains(id) {
            problems.push(format!(
                "no card for `{id}`: every idea of the request gets one"
            ));
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    deck.sort_by_key(|c| writing.iter().position(|id| *id == c.problem_id));
    Ok(deck)
}

/// The cards as the coach reads them: id, front, the back it committed, the
/// accepted variants and the learner's answer.
fn listing(cards: &[&ProblemRecord]) -> String {
    let mut out = String::new();
    for r in cards {
        let Some(p) = r.problem() else { continue };
        out.push_str(&format!(
            "- problemId `{}`\n  Front: {}\n  Your committed back: {}\n",
            r.id,
            p.statement.replace('\n', " "),
            p.final_answer
        ));
        if !p.acceptable_variants.is_empty() {
            out.push_str(&format!(
                "  Also accepted: {}\n",
                p.acceptable_variants.join("; ")
            ));
        }
        match r.attempts.first() {
            Some(a) => out.push_str(&format!("  Learner's answer: {}\n", a.text)),
            None => out.push_str("  Learner's answer: (not answered yet)\n"),
        }
    }
    out
}

/// The deck in the coach's pinned state: every card still open with its key
/// and the learner's answer, so compaction cannot lose what an answer is
/// judged against. Empty once every card is concluded.
pub(super) fn pinned_text(s: &PracticeState) -> String {
    let open: Vec<&ProblemRecord> = s
        .problems
        .iter()
        .filter(|r| r.status() == Status::Open)
        .collect();
    if open.is_empty() {
        return String::new();
    }
    let head = "\n## Cards still open (private: the learner sees a back only once their answer to that card is locked)\n";
    let mut out = head.to_owned();
    out.push_str(&listing(&open));
    out
}

/// The app's request for the grading turn: the answers code could not
/// match, with the keys. Tagged [`tag::CARDS`], so its text never reaches
/// the UI.
fn grading_request(s: &PracticeState) -> Op {
    let open = s.cards_unjudged();
    let matched = s.problems.len() - open.len();
    let text = format!(
        "[cards answered] The learner has answered the whole deck. {matched} card(s) are concluded already (an answer that matched your back, or \"I don't know\"). The {} answer(s) below did not match by text. Judge each strictly against your committed back and call cards_grade once for all of them: the same fact in other words is `correct`, a different or incomplete fact is `wrong` or `partial` (with its `missClass`). Then say in one or two sentences what to look at again.\n\n{}",
        open.len(),
        listing(&open)
    );
    let mut m = sessions::new_message(Role::User, text);
    m.tag = Some(tag::CARDS.into());
    Op::Message(m)
}

/// Whether the log holds the grading request already.
fn grading_requested(ops: &[Op]) -> bool {
    ops.iter()
        .any(|o| matches!(o, Op::Message(m) if m.tag.as_deref() == Some(tag::CARDS)))
}

fn invalid(why: &str) -> Error {
    Error::Invalid(why.into())
}

impl Harness {
    /// `cards_commit`: the whole deck, checked as a whole. On success every
    /// card is committed and posed, and the turn ends (the second value).
    pub(super) fn cards_commit(
        &self,
        session_id: &str,
        args: &Value,
    ) -> Result<(Exec, bool), Error> {
        let name = "cards_commit";
        let s = PracticeState::replay(&self.store.ops(session_id)?);
        let writing = s.writing();
        if !s.is_cards() || writing.is_empty() {
            let why = "no deck is waiting to be written";
            return Ok((refuse(name, why), false));
        }
        let ids: Vec<&str> = writing.iter().map(|r| r.id.as_str()).collect();
        let deck = match deck_from(args, &ids) {
            Ok(deck) => deck,
            Err(problems) => {
                let why = format!(
                    "the deck has issues, so no card was committed. Fix all of them and call cards_commit again with the whole deck:\n- {}",
                    problems.join("\n- ")
                );
                return Ok((refuse(name, why), false));
            }
        };
        let map = crate::knowledge::load(&self.repo)?;
        let count = deck.len();
        for card in deck {
            let Some(r) = s.problem(&card.problem_id) else {
                continue;
            };
            let problem = Problem {
                statement: card.front,
                targets: vec![map.canonical(&r.plan.target)],
                hosts: Vec::new(),
                layer: Layer::Recall,
                level: r.plan.level,
                cue_distance: 0,
                is_distractor: false,
                kind: ProblemType::Card,
                solution: Vec::new(),
                final_answer: card.back,
                acceptable_variants: card.accept,
                rubric: Vec::new(),
                check: None,
                surface: "card".into(),
                marks: None,
                figure: None,
            };
            let checks = Checks {
                answer_check: "none".into(),
                ..Default::default()
            };
            self.practice_event(
                session_id,
                PracticeEvent::Commit {
                    problem_id: r.id.clone(),
                    problem,
                    checks,
                },
            )?;
            self.practice_event(
                session_id,
                PracticeEvent::Pose {
                    problem_id: r.id.clone(),
                },
            )?;
        }
        let text = format!(
            "{count} cards posed. The learner answers them one at a time, and the app marks an answer that matches a back. The answers it cannot match come to you once the deck is answered. Your turn is over."
        );
        Ok((done(text), true))
    }

    /// `cards_grade`: the coach's verdicts on the answers code could not
    /// match, checked as a whole and then applied. A card it leaves out
    /// stays open.
    pub(super) fn cards_grade(&self, session_id: &str, args: &Value) -> Result<Exec, Error> {
        let name = "cards_grade";
        let s = PracticeState::replay(&self.store.ops(session_id)?);
        if !s.is_cards() {
            return Ok(refuse(name, "this session is not a card deck"));
        }
        if !s.writing().is_empty() || !s.cards_unanswered().is_empty() {
            return Ok(refuse(
                name,
                "the learner is still answering: grade once every card has an answer",
            ));
        }
        let grades = args.get("grades").and_then(Value::as_array);
        let Some(grades) = grades.filter(|g| !g.is_empty()) else {
            return Ok(refuse(
                name,
                "`grades` lists one `{ problemId, verdict, missClass?, misconception?, note? }` for each card you judge",
            ));
        };
        let mut problems: Vec<String> = Vec::new();
        let mut ready: Vec<(&ProblemRecord, Conclusion)> = Vec::new();
        for (i, grade) in grades.iter().enumerate() {
            let n = i + 1;
            let Some(id) = opt_str(grade, "problemId") else {
                problems.push(format!("grade {n} needs a `problemId`"));
                continue;
            };
            let Some(r) = s.problem(id) else {
                problems.push(format!("grade {n}: no card `{id}` in this deck"));
                continue;
            };
            if r.status() != Status::Open {
                problems.push(format!("card `{id}` is already concluded"));
                continue;
            }
            if ready.iter().any(|(q, _)| q.id == r.id) {
                problems.push(format!("card `{id}` is graded twice"));
                continue;
            }
            let verdict = opt_str(grade, "verdict").unwrap_or("");
            if !matches!(verdict, "correct" | "partial" | "wrong") {
                problems.push(format!(
                    "card `{id}`: `verdict` is correct, partial or wrong (the app records a give-up itself)"
                ));
                continue;
            }
            // A card has no hints: the rung is never the coach's to report.
            let mut call = grade.clone();
            call["hintRung"] = Value::Null;
            match conclusion_from(&call, r, "coach") {
                Ok(conclusion) => ready.push((r, conclusion)),
                Err(why) => problems.push(format!("card `{id}`: {why}")),
            }
        }
        if !problems.is_empty() {
            return Ok(refuse(
                name,
                format!(
                    "nothing was graded. Fix all of these and call cards_grade again:\n- {}",
                    problems.join("\n- ")
                ),
            ));
        }
        let graded = ready.len();
        let left = s.cards_unjudged().len().saturating_sub(graded);
        for (r, conclusion) in ready {
            self.finish_problem(session_id, &s, r, conclusion)?;
        }
        let still = if left == 0 {
            String::new()
        } else {
            format!(" {left} card(s) are still open: grade them with cards_grade as well.")
        };
        Ok(done(format!(
            "Graded {graded} card(s).{still} Say in one or two sentences what to look at again, then end your turn."
        )))
    }

    /// The learner's answer to one card of a deck. No model runs: the answer
    /// is locked as an attempt, a match with the back or an accepted variant
    /// concludes the card as `correct`, "I don't know" concludes it as
    /// `dontknow`, and any other answer stays open for the coach. Only the
    /// answer to the last card starts a turn, and only when some answer is
    /// still open.
    pub async fn practice_card_answer(
        self: &Arc<Self>,
        session_id: &str,
        problem_id: &str,
        text: &str,
        dont_know: bool,
    ) -> Result<(), Error> {
        let _turn = self.try_turn(session_id)?;
        let (_, s) = self.practice_session(session_id)?;
        if !s.is_cards() {
            return Err(invalid("this session is not a card deck"));
        }
        if s.ended {
            return Err(invalid("this practice session has ended"));
        }
        let card = s.problem(problem_id).filter(|r| r.is_card());
        let Some(r) = card.filter(|r| r.status() != Status::Writing) else {
            return Err(Error::Invalid(format!(
                "no card `{problem_id}` in this deck"
            )));
        };
        if r.status() != Status::Open || !r.attempts.is_empty() {
            return Err(invalid("this card is already answered"));
        }
        let text = if dont_know { "" } else { text.trim() };
        if !dont_know && text.is_empty() {
            return Err(invalid("type an answer, or choose \"I don't know\""));
        }
        if text.chars().count() > MAX_ANSWER_CHARS {
            return Err(Error::Invalid(format!(
                "a card takes a short answer: at most {MAX_ANSWER_CHARS} characters"
            )));
        }
        let matched = r
            .problem()
            .is_some_and(|p| card_match(text, &p.final_answer, &p.acceptable_variants));
        // The answer is locked before anything else happens: from here the
        // UI may be given the back.
        self.practice_event(
            session_id,
            PracticeEvent::Attempt {
                problem_id: r.id.clone(),
                text: text.to_owned(),
                confidence: None,
                drawn: false,
            },
        )?;
        let verdict = if dont_know {
            Some(json!({ "verdict": "dontknow", "hintRung": null, "missClass": "cue" }))
        } else if matched {
            Some(json!({ "verdict": "correct", "hintRung": null }))
        } else {
            None
        };
        if let Some(verdict) = verdict {
            let s = PracticeState::replay(&self.store.ops(session_id)?);
            if let Some(r) = s.problem(problem_id) {
                let conclusion = conclusion_from(&verdict, r, "app").map_err(Error::Invalid)?;
                self.finish_problem(session_id, &s, r, conclusion)?;
            }
        }
        let s = PracticeState::replay(&self.store.ops(session_id)?);
        if !s.cards_checking() {
            return Ok(());
        }
        self.practice_append(session_id, grading_request(&s), false)?;
        self.coach_turn(session_id).await
    }

    /// Before the coach's grading turn runs again (`practice_resume`): the
    /// request it answers, when a crash between the last answer and the
    /// request left the log without one.
    pub(super) fn ensure_grading_request(
        &self,
        session_id: &str,
        ops: &[Op],
        s: &PracticeState,
    ) -> Result<(), Error> {
        if s.cards_checking() && !grading_requested(ops) {
            self.practice_append(session_id, grading_request(s), false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Code may only confirm an answer. What it ignores must never turn a
    /// different answer into the key.
    #[test]
    fn a_match_ignores_case_spacing_and_end_punctuation_and_nothing_that_changes_the_answer() {
        let none = accept(&[]);
        assert!(card_match("Ohm's  law.", "ohm's law", &none));
        assert!(card_match("  V = I R ", "v = i r", &none));
        assert!(card_match("\"the anode\"", "The anode", &none));
        assert!(card_match("`dV/dt`;", "dV/dt", &none));
        let both = accept(&["U = RI", "V=IR"]);
        assert!(card_match("U = RI", "V = IR", &both));
        assert!(card_match("v=ir", "V = IR", &accept(&["V=IR"])));

        for (answer, back) in [("-5", "5"), ("5%", "5"), (".5", "5"), ("3!", "3")] {
            assert!(!card_match(answer, back, &none), "{answer} vs {back}");
        }
        assert!(!card_match("f'", "f", &none), "a prime is not a quote");
        assert!(!card_match("the cathode", "the anode", &none));
        assert!(!card_match("anode", "the anode", &none), "no substring");
        assert!(!card_match("  ", "", &none), "an empty answer");
        assert!(!card_match("?", "", &none));
    }

    fn card(id: &str, front: &str, back: &str) -> Value {
        json!({ "problemId": id, "front": front, "back": back })
    }

    fn refused(args: Value, writing: &[&str]) -> String {
        deck_from(&args, writing).unwrap_err().join("\n")
    }

    #[test]
    fn a_deck_is_one_card_for_each_planned_idea_in_plan_order() {
        let a = card("a", "What does Ohm's law state?", "V = IR");
        let b = json!({ "problemId": "b", "front": "Unit of resistance?", "back": "ohm",
            "accept": ["Ω", " ohms "] });
        let deck = deck_from(&json!({ "cards": [b, a] }), &["a", "b"]).unwrap();
        let ids: Vec<&str> = deck.iter().map(|c| c.problem_id.as_str()).collect();
        assert_eq!(ids, ["a", "b"], "plan order, not call order");
        assert_eq!(deck[1].accept, ["Ω", "ohms"]);

        let a = card("a", "What does Ohm's law state?", "V = IR");
        let why = refused(json!({ "cards": [a.clone()] }), &["a", "b"]);
        assert!(why.contains("no card for `b`"), "{why}");
        let why = refused(json!({ "cards": [a.clone(), a.clone()] }), &["a"]);
        assert!(why.contains("`a` has two cards"), "{why}");
        let stray = card("z", "Front?", "back");
        let why = refused(json!({ "cards": [a, stray] }), &["a"]);
        assert!(why.contains("`z` is not a `problemId`"), "{why}");
        let why = refused(json!({ "deck": [] }), &["a"]);
        assert!(why.contains("`cards` is required"), "{why}");
    }

    /// A card that shows its own answer, or one too long to be a card, never
    /// reaches the learner, and every fault is reported in one refusal.
    #[test]
    fn a_card_that_leaks_its_back_or_breaks_the_limits_is_refused_with_every_reason() {
        let leak = card("a", "Ohm's law says V = IR. What is it called?", "v = ir");
        let why = refused(json!({ "cards": [leak] }), &["a"]);
        assert!(why.contains("the `front` contains the `back`"), "{why}");
        // A very short back may sit inside its front by chance.
        let short = card("a", "How many volts is a AA cell, to one decimal?", "1.5");
        assert!(deck_from(&json!({ "cards": [short] }), &["a"]).is_ok());

        let long = "x".repeat(MAX_BACK_CHARS + 1);
        let bad = json!({ "problemId": "a", "front": "", "back": long,
            "accept": ["1", "2", "3", "4", "5", "6", "7"] });
        let other = card("b", "No, wait: what is the unit of charge?", "coulomb");
        let why = refused(json!({ "cards": [bad, other] }), &["a", "b"]);
        assert!(why.contains("`front` is 1 to 300 characters"), "{why}");
        assert!(why.contains("`back` is 1 to 200 characters"), "{why}");
        assert!(why.contains("at most 6 variants"), "{why}");
        assert!(why.contains("`b`: `front` holds a false start"), "{why}");
    }
}
