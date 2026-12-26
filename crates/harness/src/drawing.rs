//! Drawing questions (architecture §4.12, `docs/learning-system.md` §16):
//! the rules shared by the tutor's `question_ask { format: "draw" }` and the
//! coach's `problem_commit { type: "draw" }`.
//!
//! The answer is a picture from the learner's scratch pad. The agent commits
//! a rubric with the question, before any drawing exists; at grading it
//! marks every committed criterion from the picture, and code derives the
//! verdict from the marks. Code guarantees two things only: the criteria
//! were fixed first, and the verdict follows from the marks. Whether a mark
//! is right is the model's reading of the picture, which nothing here checks.
//!
//! Pure functions over the tool arguments (untrusted model output); the
//! callers are `agent.rs` (tutor) and `practice::{commit, coach}` (coach).

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::learner::Verdict;
use crate::practice::Criterion;

/// Fewest and most criteria in a drawing's rubric.
pub const RUBRIC_SIZE: RangeInclusive<usize> = 2..=6;
/// Longest `seen` note on one mark.
pub const MAX_SEEN_CHARS: usize = 300;

/// How far a drawing meets one criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Met,
    Partly,
    Missing,
}

impl Mark {
    fn as_str(self) -> &'static str {
        match self {
            Mark::Met => "met",
            Mark::Partly => "partly",
            Mark::Missing => "missing",
        }
    }
}

/// The agent's mark on one committed criterion, with what in the drawing
/// earns it. The learner reads `seen`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionMark {
    pub id: String,
    pub mark: Mark,
    #[serde(default)]
    pub seen: String,
}

fn text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The rubric committed with a drawing question: `args.rubric`, 2–6 items
/// `{ id, criterion, essential }`, ids unique, at least one essential.
pub fn rubric_from(args: &Value) -> Result<Vec<Criterion>, String> {
    let shape = "a drawing question commits its `rubric` in the call, before any drawing exists: 2 to 6 criteria `{ id, criterion, essential }`, at least one with `essential: true`";
    let Some(items) = args.get("rubric").and_then(Value::as_array) else {
        return Err(shape.into());
    };
    if !RUBRIC_SIZE.contains(&items.len()) {
        return Err(format!("`rubric` has {} criteria; {shape}", items.len()));
    }
    let mut out: Vec<Criterion> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let n = i + 1;
        let (Some(id), Some(criterion), Some(essential)) = (
            text(item, "id"),
            text(item, "criterion"),
            item.get("essential").and_then(Value::as_bool),
        ) else {
            return Err(format!(
                "rubric criterion {n} needs a non-empty `id`, a non-empty `criterion` and `essential` (true or false)"
            ));
        };
        if out.iter().any(|c| c.id == id) {
            return Err(format!("rubric id `{id}` is used twice"));
        }
        out.push(Criterion {
            id: id.to_owned(),
            criterion: criterion.to_owned(),
            essential,
        });
    }
    if !out.iter().any(|c| c.essential) {
        return Err(
            "`rubric` needs at least one criterion with `essential: true`: what a right drawing cannot lack"
                .into(),
        );
    }
    Ok(out)
}

/// Whether a grading call brings `criteria`. An empty list brings none:
/// some models send one for every field a schema lists.
pub fn brings_criteria(args: &Value) -> bool {
    args.get("criteria")
        .is_some_and(|c| !c.is_null() && c.as_array().is_none_or(|a| !a.is_empty()))
}

/// The marks of a grading call: `args.criteria`, exactly one entry
/// `{ id, mark, seen }` per committed criterion. Returned in rubric order.
pub fn marks_from(args: &Value, rubric: &[Criterion]) -> Result<Vec<CriterionMark>, String> {
    let ids = || {
        rubric
            .iter()
            .map(|c| format!("`{}`", c.id))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let Some(items) = args.get("criteria").and_then(Value::as_array) else {
        return Err(format!(
            "a drawing is graded by its committed criteria: give `criteria`, one `{{ id, mark, seen }}` for each of {}",
            ids()
        ));
    };
    let mut marks: Vec<CriterionMark> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let n = i + 1;
        let Some(id) = text(item, "id") else {
            return Err(format!(
                "criteria entry {n} needs the `id` of a committed criterion"
            ));
        };
        if !rubric.iter().any(|c| c.id == id) {
            return Err(format!(
                "`{id}` is not a committed criterion; the rubric fixed before the drawing has {}",
                ids()
            ));
        }
        if marks.iter().any(|m| m.id == id) {
            return Err(format!("criterion `{id}` is marked twice"));
        }
        let mark = match item.get("mark").and_then(Value::as_str) {
            Some("met") => Mark::Met,
            Some("partly") => Mark::Partly,
            Some("missing") => Mark::Missing,
            _ => {
                return Err(format!(
                    "criterion `{id}`: `mark` is met, partly or missing"
                ))
            }
        };
        let seen = text(item, "seen").unwrap_or("");
        if seen.is_empty() && mark != Mark::Missing {
            return Err(format!(
                "criterion `{id}` is marked `{}`: say in `seen` what in the drawing earns it (the learner reads it)",
                mark.as_str()
            ));
        }
        if seen.chars().count() > MAX_SEEN_CHARS {
            return Err(format!(
                "criterion `{id}`: `seen` is at most {MAX_SEEN_CHARS} characters"
            ));
        }
        marks.push(CriterionMark {
            id: id.to_owned(),
            mark,
            seen: seen.to_owned(),
        });
    }
    let unmarked: Vec<String> = rubric
        .iter()
        .filter(|c| !marks.iter().any(|m| m.id == c.id))
        .map(|c| format!("`{}`", c.id))
        .collect();
    if !unmarked.is_empty() {
        return Err(format!(
            "every committed criterion needs a mark; missing from `criteria`: {}",
            unmarked.join(", ")
        ));
    }
    Ok(rubric
        .iter()
        .filter_map(|c| marks.iter().find(|m| m.id == c.id).cloned())
        .collect())
}

fn mark_of(marks: &[CriterionMark], id: &str) -> Mark {
    marks
        .iter()
        .find(|m| m.id == id)
        .map_or(Mark::Missing, |m| m.mark)
}

/// The verdict the marks give: every essential criterion `met` is
/// `Correct`; no essential criterion `met` or `partly` is `Wrong`; anything
/// else is `Partial`. A criterion without a mark counts as `missing`.
pub fn verdict_of(rubric: &[Criterion], marks: &[CriterionMark]) -> Verdict {
    let essential = || {
        rubric
            .iter()
            .filter(|c| c.essential)
            .map(|c| mark_of(marks, &c.id))
    };
    if essential().all(|m| m == Mark::Met) {
        Verdict::Correct
    } else if essential().all(|m| m == Mark::Missing) {
        Verdict::Wrong
    } else {
        Verdict::Partial
    }
}

/// The share of criteria met, 0–100: a `partly` counts half.
pub fn score_of(marks: &[CriterionMark]) -> u8 {
    if marks.is_empty() {
        return 0;
    }
    let points: f64 = marks
        .iter()
        .map(|m| match m.mark {
            Mark::Met => 1.0,
            Mark::Partly => 0.5,
            Mark::Missing => 0.0,
        })
        .sum();
    (100.0 * points / marks.len() as f64).round() as u8
}

fn verdict_word(v: Verdict) -> &'static str {
    match v {
        Verdict::Correct => "correct",
        Verdict::Partial => "partial",
        Verdict::Wrong => "wrong",
        Verdict::Dontknow => "dontknow",
        Verdict::Dismissed => "dismissed",
    }
}

/// What in the marks decides the derived verdict, for a refusal.
fn deciding(rubric: &[Criterion], marks: &[CriterionMark]) -> String {
    match verdict_of(rubric, marks) {
        Verdict::Correct => "every essential criterion is marked `met`".into(),
        Verdict::Wrong => "no essential criterion is marked `met` or `partly`".into(),
        _ => {
            let short = rubric
                .iter()
                .filter(|c| c.essential)
                .map(|c| (c, mark_of(marks, &c.id)))
                .find(|(_, m)| *m != Mark::Met);
            match short {
                Some((c, m)) => format!(
                    "essential criterion `{}` is marked `{}`, so not every essential criterion is met, while at least one is met or partly met",
                    c.id,
                    m.as_str()
                ),
                None => "the essential marks are mixed".into(),
            }
        }
    }
}

/// Grade a drawing: the marks of `args.criteria` against the committed
/// `rubric`, which must give exactly `verdict`. `Ok` is the marks (in rubric
/// order) and the score; `Err` is the refusal the agent reads.
pub fn grade(
    args: &Value,
    rubric: &[Criterion],
    verdict: Verdict,
) -> Result<(Vec<CriterionMark>, u8), String> {
    let marks = marks_from(args, rubric)?;
    let derived = verdict_of(rubric, &marks);
    if derived != verdict {
        return Err(format!(
            "your marks give `{}`, not `{}`: {}. The app derives a drawing's verdict from the marks (every essential criterion met: correct; none met or partly met: wrong; otherwise partial). Send the verdict the marks give, or correct a mark if you misjudged it",
            verdict_word(derived),
            verdict_word(verdict),
            deciding(rubric, &marks)
        ));
    }
    let score = score_of(&marks);
    Ok((marks, score))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rubric() -> Vec<Criterion> {
        let args = json!({ "rubric": [
            { "id": "weight", "criterion": "The weight arrow points down", "essential": true },
            { "id": "normal", "criterion": "The normal force is square to the slope", "essential": true },
            { "id": "labels", "criterion": "Each arrow is labelled", "essential": false }
        ]});
        rubric_from(&args).unwrap()
    }

    fn item(id: &str, essential: bool) -> Value {
        json!({ "id": id, "criterion": "c", "essential": essential })
    }

    /// `criteria` arguments marking each `(id, mark)`.
    fn marks(list: &[(&str, &str)]) -> Value {
        let items: Vec<Value> = list
            .iter()
            .map(|(id, mark)| {
                let seen = if *mark == "missing" { "" } else { "drawn" };
                json!({ "id": id, "mark": mark, "seen": seen })
            })
            .collect();
        json!({ "criteria": items })
    }

    /// [`marks`] for the three criteria of [`rubric`].
    fn marks3(weight: &str, normal: &str, labels: &str) -> Value {
        let mut list = vec![("weight", weight), ("normal", normal)];
        list.push(("labels", labels));
        marks(&list)
    }

    fn refused(rubric: Value) -> String {
        rubric_from(&json!({ "rubric": rubric })).unwrap_err()
    }

    #[test]
    fn a_rubric_is_two_to_six_unique_criteria_with_an_essential_one() {
        assert_eq!(rubric().len(), 3);
        let none = rubric_from(&json!({})).unwrap_err();
        assert!(none.contains("before any drawing exists"), "{none}");
        assert!(rubric_from(&json!({ "rubric": "two arrows" })).is_err());
        let one = refused(json!([item("a", true)]));
        assert!(one.contains("has 1 criteria"), "{one}");
        let seven: Vec<Value> = (0..7).map(|i| item(&format!("c{i}"), true)).collect();
        let many = refused(json!(seven));
        assert!(many.contains("has 7 criteria"), "{many}");
        let twice = refused(json!([item("a", true), item("a", false)]));
        assert!(twice.contains("used twice"), "{twice}");
        let opt = refused(json!([item("a", false), item("b", false)]));
        assert!(opt.contains("essential: true"), "{opt}");
        let id = refused(json!([item(" ", true), item("b", true)]));
        assert!(id.contains("criterion 1"), "{id}");
        let blank = json!({ "id": "a", "criterion": "", "essential": true });
        let txt = refused(json!([blank, item("b", true)]));
        assert!(txt.contains("criterion 1"), "{txt}");
        let bare = json!({ "id": "a", "criterion": "c" });
        let flag = refused(json!([bare, item("b", true)]));
        assert!(flag.contains("`essential`"), "{flag}");
    }

    #[test]
    fn marks_cover_exactly_the_committed_criteria() {
        let r = rubric();
        let mut list = vec![("labels", "missing"), ("weight", "met")];
        list.push(("normal", "partly"));
        let got = marks_from(&marks(&list), &r).unwrap();
        let order: Vec<&str> = got.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(order, ["weight", "normal", "labels"], "rubric order");
        assert_eq!(got[1].mark, Mark::Partly);

        let why = |args: Value| marks_from(&args, &r).unwrap_err();
        let none = why(json!({}));
        assert!(none.contains("give `criteria`"), "{none}");
        let short = why(marks(&[("weight", "met"), ("normal", "met")]));
        assert!(short.contains("`criteria`: `labels`"), "{short}");
        list.push(("scale", "met"));
        let extra = why(marks(&list));
        assert!(extra.contains("`scale` is not a committed"), "{extra}");
        list[3] = ("weight", "partly");
        let twice = why(marks(&list));
        assert!(twice.contains("marked twice"), "{twice}");
        let word = why(marks3("good", "met", "met"));
        assert!(word.contains("met, partly or missing"), "{word}");
    }

    /// The learner reads `seen`: a mark that credits the drawing must say
    /// what it credits, or a misread picture cannot be caught.
    #[test]
    fn a_met_or_partly_mark_needs_what_was_seen() {
        let r = rubric();
        let args = |seen: &str| {
            json!({ "criteria": [
                { "id": "weight", "mark": "met", "seen": seen },
                { "id": "normal", "mark": "missing" },
                { "id": "labels", "mark": "missing", "seen": "no labels anywhere" }
            ]})
        };
        let blank = marks_from(&args(" "), &r).unwrap_err();
        assert!(blank.contains("say in `seen`"), "{blank}");
        let long = marks_from(&args(&"x".repeat(301)), &r).unwrap_err();
        assert!(long.contains("at most 300"), "{long}");
        let ok = marks_from(&args("a down arrow from the block"), &r).unwrap();
        assert_eq!(ok[1].seen, "");
        assert_eq!(ok[2].seen, "no labels anywhere");
    }

    #[test]
    fn the_verdict_follows_the_essential_marks_and_the_score_all_of_them() {
        let r = rubric();
        let run = |weight: &str, normal: &str, labels: &str| {
            let m = marks_from(&marks3(weight, normal, labels), &r).unwrap();
            (verdict_of(&r, &m), score_of(&m))
        };
        // A quality criterion never decides the verdict.
        assert_eq!(run("met", "met", "missing"), (Verdict::Correct, 67));
        assert_eq!(run("met", "met", "met"), (Verdict::Correct, 100));
        assert_eq!(run("met", "partly", "met"), (Verdict::Partial, 83));
        assert_eq!(run("met", "missing", "met"), (Verdict::Partial, 67));
        assert_eq!(run("missing", "partly", "met"), (Verdict::Partial, 50));
        assert_eq!(run("missing", "missing", "met"), (Verdict::Wrong, 33));
        assert_eq!(run("missing", "missing", "missing"), (Verdict::Wrong, 0));
    }

    /// The agent cannot round a drawing up or down: its verdict must be the
    /// one its own marks give.
    #[test]
    fn a_verdict_that_disagrees_with_the_marks_is_refused_naming_the_derived_one() {
        let r = rubric();
        let args = marks3("met", "partly", "met");
        let why = grade(&args, &r, Verdict::Correct).unwrap_err();
        assert!(why.contains("give `partial`, not `correct`"), "{why}");
        assert!(why.contains("`normal` is marked `partly`"), "{why}");
        let (m, score) = grade(&args, &r, Verdict::Partial).unwrap();
        assert_eq!((m.len(), score), (3, 83));

        let args = marks3("missing", "missing", "met");
        let why = grade(&args, &r, Verdict::Partial).unwrap_err();
        assert!(why.contains("give `wrong`"), "{why}");
        assert!(why.contains("no essential criterion"), "{why}");
    }

    #[test]
    fn a_stored_mark_reads_back_and_one_without_seen_loads() {
        let m = CriterionMark {
            id: "weight".into(),
            mark: Mark::Partly,
            seen: "arrow leans left".into(),
        };
        let v = serde_json::to_value(&m).unwrap();
        let want = json!({ "id": "weight", "mark": "partly", "seen": "arrow leans left" });
        assert_eq!(v, want);
        let bare = json!({ "id": "weight", "mark": "missing" });
        let bare: CriterionMark = serde_json::from_value(bare).unwrap();
        assert_eq!(bare.seen, "");
    }
}
