//! Final copy: what a model writes into a tool call can't be revised once it
//! has begun, and the learner (or the grader) reads it as written. A model
//! that works a case out while writing leaves the working behind: "About
//! 2.4 V... compute: … 1.8 V" as an answer key, "… let me state it exactly"
//! in an explanation. A prompt rule against it was not enough (seen in real
//! sessions, `docs/learning-system.md` §13.6), so the tool boundary checks.
//!
//! [`false_start`] looks for the few phrasings that only occur when a writer
//! corrects themselves mid-text. It is deliberately narrow: "Wait for the
//! capacitor to charge" and "1, 2, 3, ..." are ordinary prose, and a refusal
//! costs a model call. Code (fenced blocks and inline spans) is skipped. The
//! callers let an identical retry through, so a quotation that really holds
//! such words is delayed once, never blocked.

/// Marks a refusal made for a false start, so a caller can recognise its own
/// earlier refusal in the log.
pub const REFUSAL: &str = "not final copy";

/// Phrases that are a self-correction wherever they stand.
const ANYWHERE: &[&str] = &[
    "let me restate",
    "let me rephrase",
    "let me redo",
    "let me recompute",
    "let me recalculate",
    "let me re-",
    "let me start over",
    "let me try again",
    "let me correct",
    "let me fix",
    "let me state it",
    "let me state this",
    "restated cleanly",
    "on second thought",
    "no, wait",
    "no wait",
    "oh wait",
    "i made a mistake",
    "i made an error",
];

/// Words that are a self-correction only when they open a clause.
const AT_CLAUSE_START: &[&str] = &[
    "hmm",
    "oops",
    "scratch that",
    "strike that",
    "actually, no",
    "actually no",
    "correction:",
];

/// What follows an ellipsis when the writer broke off and started again.
const AFTER_ELLIPSIS: &[&str] = &[
    "compute",
    "computing",
    "recompute",
    "actually",
    "wait",
    "let me",
    "i mean",
    "rather,",
    "sorry",
    "hmm",
    "using ",
    "no,",
];

/// The self-correction in `text`, quoted with a little of what surrounds it,
/// or `None` when the text reads as final copy.
pub fn false_start(text: &str) -> Option<String> {
    let prose = without_code(text);
    // ASCII-only lowering keeps byte offsets equal to `prose`'s.
    let lower = prose.to_ascii_lowercase();
    let hit = interjection_wait(&lower)
        .or_else(|| phrase(&lower, ANYWHERE, false))
        .or_else(|| phrase(&lower, AT_CLAUSE_START, true))
        .or_else(|| after_ellipsis(&lower))?;
    Some(snippet(&prose, hit))
}

/// `text` with fenced code blocks and inline code spans blanked out (same
/// length, so offsets still point into the original).
fn without_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut fenced = false;
    // Fences first: whole lines between ``` markers.
    let mut lines = Vec::new();
    while !rest.is_empty() {
        let end = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let (line, tail) = rest.split_at(end);
        let is_fence = line.trim_start().starts_with("```");
        if is_fence || fenced {
            lines.push(blank(line));
        } else {
            lines.push(line.to_owned());
        }
        if is_fence {
            fenced = !fenced;
        }
        rest = tail;
    }
    // Then inline spans on what is left.
    for line in lines {
        let mut inside = false;
        for c in line.chars() {
            if c == '`' {
                inside = !inside;
                out.push(' ');
            } else if inside && c != '\n' {
                out.extend(std::iter::repeat_n(' ', c.len_utf8()));
            } else {
                out.push(c);
            }
        }
    }
    out
}

/// Spaces of the same byte length (line breaks kept).
fn blank(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let n = if c == '\n' { 0 } else { c.len_utf8() };
            std::iter::repeat_n(' ', n).chain((c == '\n').then_some('\n'))
        })
        .collect()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '’'
}

/// Whether byte offset `at` opens a clause: the start of the text, or the
/// first word after sentence punctuation, a dash, a bracket or a quote.
fn clause_start(lower: &str, at: usize) -> bool {
    match lower[..at].trim_end().chars().next_back() {
        None => true,
        Some(c) => matches!(
            c,
            '.' | '!' | '?' | '…' | ':' | ';' | '(' | '—' | '–' | '"' | '“' | '‘'
        ),
    }
}

/// Whether the match ending at `end` stops at a word boundary.
fn ends_word(lower: &str, end: usize) -> bool {
    lower[end..].chars().next().is_none_or(|c| !is_word(c))
}

fn starts_word(lower: &str, at: usize) -> bool {
    lower[..at].chars().next_back().is_none_or(|c| !is_word(c))
}

/// "Wait," as an interjection: it opens a clause and is followed by
/// punctuation, not by what is being waited for.
fn interjection_wait(lower: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(i) = lower[from..].find("wait") {
        let at = from + i;
        let end = at + "wait".len();
        from = end;
        if !starts_word(lower, at) || !clause_start(lower, at) {
            continue;
        }
        let after = lower[end..].trim_start_matches(' ');
        let stops = match after.chars().next() {
            None => true,
            Some(c) => matches!(c, ',' | ':' | '.' | '…' | '!' | '—' | '–'),
        };
        if stops {
            return Some((at, end));
        }
    }
    None
}

fn phrase(lower: &str, phrases: &[&str], at_clause_start: bool) -> Option<(usize, usize)> {
    for p in phrases {
        let mut from = 0;
        while let Some(i) = lower[from..].find(p) {
            let at = from + i;
            let end = at + p.len();
            from = end;
            let bounded = starts_word(lower, at)
                && (p.ends_with(|c: char| !is_word(c)) || ends_word(lower, end));
            if bounded && (!at_clause_start || clause_start(lower, at)) {
                return Some((at, end));
            }
        }
    }
    None
}

fn after_ellipsis(lower: &str) -> Option<(usize, usize)> {
    for dots in ["...", "…"] {
        let mut from = 0;
        while let Some(i) = lower[from..].find(dots) {
            let at = from + i;
            let mut end = at + dots.len();
            // A longer run of dots is one ellipsis.
            end += lower[end..].len() - lower[end..].trim_start_matches('.').len();
            from = end;
            let after = lower[end..].trim_start();
            let skipped = lower[end..].len() - after.len();
            if let Some(p) = AFTER_ELLIPSIS.iter().find(|p| {
                after.starts_with(**p)
                    && (p.ends_with(|c: char| !is_word(c)) || ends_word(after, p.len()))
            }) {
                return Some((at, end + skipped + p.len()));
            }
        }
    }
    None
}

/// The match with up to 30 characters either side, on one line.
fn snippet(prose: &str, (at, end): (usize, usize)) -> String {
    let before: String = prose[..at]
        .chars()
        .rev()
        .take(30)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let after: String = prose[end..].chars().take(30).collect();
    let cut = format!("{before}{}{after}", &prose[at..end]);
    let one_line = cut.split_whitespace().collect::<Vec<_>>().join(" ");
    let lead = if prose[..at].chars().count() > 30 {
        "…"
    } else {
        ""
    };
    let tail = if prose[end..].chars().count() > 30 {
        "…"
    } else {
        ""
    };
    format!("{lead}{one_line}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three slips seen in real sessions, and the bad example the
    /// question rules already carry.
    #[test]
    fn the_slips_seen_in_real_sessions_are_caught() {
        let key = "R2 = 3 kΩ. Output fraction 2/10 = R2/(R1+R2), so R1 = 4 R2 = 12 kΩ; R2 = 3 kΩ. (Equivalently: R1 drops 8 V, 4 times the 2 V across R2... wait, R1 = 12 kΩ and R2 = 3 kΩ gives total 15 kΩ.)";
        let found = false_start(key).unwrap();
        assert!(found.contains("wait"), "{found}");

        let key = "About 2.4 V... compute: lower side is 1 kΩ in parallel with 1 kΩ = 0.5 kΩ; output = 1.8 V";
        assert!(false_start(key).unwrap().contains("compute"));

        let key =
            "R2' = R1 × 1.5/10.5 = 6k/7 ≈ 0.857 kΩ... Using the divider rule: Vout/Vin = 0.125";
        assert!(false_start(key).is_some());

        let message = "For that, the load must be equal to $R_2$ itself: $R_2 \\parallel R_L = R_2/2$ would be needed for... let me state it exactly. Take $R_1 = 1\\,\\text{k}\\Omega$.";
        let found = false_start(message).unwrap();
        assert!(found.contains("let me state it exactly"), "{found}");
        assert!(found.starts_with('…') && found.ends_with('…'), "{found}");

        let prompt = "A 12 V source in series with 4 Ω feeds node a. From a to b there is 6 Ω in parallel with 3 Ω... wait, restated cleanly: find the voltage at a.";
        assert!(false_start(prompt).is_some());
    }

    #[test]
    fn other_self_corrections_are_caught() {
        for text in [
            "The answer is 4 V. Wait, that uses the wrong resistor.",
            "Take x = 3. Actually, no: take x = 2 so the numbers stay whole.",
            "So the slope is 6. Hmm, the sign is off.",
            "It is 12 kΩ — scratch that, 3 kΩ.",
            "On second thought the load is 2 kΩ.",
            "The output is 3 V. Let me recompute: 9 × 1/3 = 3 V.",
            "V = 5 V … no, 4 V.",
            "Oops: the upper resistor is 2 kΩ.",
        ] {
            assert!(false_start(text).is_some(), "missed: {text}");
        }
    }

    #[test]
    fn ordinary_prose_passes() {
        for text in [
            "Wait for the capacitor to charge, then read the voltage across it.",
            "A patient must wait, on average, 12 minutes. How long do 5 patients wait in total?",
            "The sequence 1, 2, 3, ... continues without end. What is its 10th term?",
            "Let me show the general rule: $V_{out} = V_{in} R_2/(R_1+R_2)$.",
            "A common answer is 4.5 V. That is wrong, because the resistors are not equal.",
            "Use the tools for finding a maximum. No, a table of values is not enough here.",
            "Why can't the second lamp get less current than the first?",
            "The waiter brings 3 plates per trip. How many trips for 14 plates?",
            "Actually solving it needs the chain rule.",
            "Compute the current first... then the voltage follows.",
            "",
        ] {
            assert_eq!(false_start(text), None, "flagged: {text}");
        }
    }

    #[test]
    fn code_is_not_read_as_prose() {
        let fenced = "Run this:\n```python\n# wait, then retry\ntime.sleep(1)  # hmm\n```\nWhat does it print?";
        assert_eq!(false_start(fenced), None);
        let inline = "The learner typed `wait, what` at the prompt. What happens next?";
        assert_eq!(false_start(inline), None);
        // Prose around the code is still read.
        let mixed = "```\nx = 1\n```\nIt prints 1. Wait, it prints 2.";
        assert!(false_start(mixed).is_some());
    }
}
