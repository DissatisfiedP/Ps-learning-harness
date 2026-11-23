//! Practice reminders: when the phone should say "Time to practise", and with
//! which words.
//!
//! Pure: what Home's review block will list and when ([`Entry`]), the
//! learner's choice (a level and a time of day) and the clock go in; the next
//! few notifications come out ([`plan`]). Scheduling them with the system,
//! and remembering which of them fired ([`fired`]), is the app shell's job
//! (`crates/app/src/reminders.rs`).
//!
//! The level sets how far apart reminders are, never how many ideas there
//! must be: 1 is weekly (7 days), 2 every few days (3), 3 daily (1); 0 is
//! off. A reminder is planned only for a moment at which Home's block would
//! list something, and its body is the sentence the block would show then.
//!
//! The app re-plans whenever it is opened or goes to the background, so a
//! plan only has to cover the time until the learner next opens the app. It
//! holds at most [`MAX_REMINDERS`]: after that many ignored reminders the
//! app stays quiet until it is opened again, on purpose.

use chrono::{Duration, NaiveDate};

// The shell keeps and compares these times and has no other need of chrono.
pub use chrono::{DateTime, Utc};

use crate::learner::{local_date, local_midnight};

/// The most reminders one plan holds. Their ids are `1..=MAX_REMINDERS`, so
/// scheduling a new plan replaces the one before it.
pub const MAX_REMINDERS: usize = 4;

/// Every reminder's title.
pub const TITLE: &str = "Time to practise";

/// How many titles a body names before "and k more" (as Home's block).
const NAMED: usize = 3;

/// One idea Home's review block lists, now or later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    /// From when the block calls the idea due; before that it is "not
    /// practised yet".
    pub due_at: DateTime<Utc>,
    /// From when the block lists the idea at all.
    pub joins_at: DateTime<Utc>,
}

/// One notification to schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    pub id: i32,
    pub at: DateTime<Utc>,
    pub title: String,
    pub body: String,
}

/// Days between reminders at `level`; `None` when reminders are off. A level
/// above 3 is daily.
fn interval_days(level: u8) -> Option<u64> {
    match level {
        0 => None,
        1 => Some(7),
        2 => Some(3),
        _ => Some(1),
    }
}

/// The sentence Home's review block shows for `due` due ideas and
/// `unpractised` ideas not practised yet, `names` being their titles with the
/// due ones first. `ui/app.js` (`reviewSentence`) builds the same text; the
/// two must stay word for word alike.
pub fn sentence(due: usize, unpractised: usize, names: &[&str]) -> String {
    let ideas = |n: usize, what: &str| {
        if n == 1 {
            format!("1 idea is {what}")
        } else {
            format!("{n} ideas are {what}")
        }
    };
    let lead = match (due, unpractised) {
        (_, 0) => ideas(due, "due"),
        (0, _) => ideas(unpractised, "not practised yet"),
        (_, 1) => format!("{} and 1 is not practised yet", ideas(due, "due")),
        _ => format!(
            "{} and {unpractised} are not practised yet",
            ideas(due, "due")
        ),
    };
    let shown = &names[..names.len().min(NAMED)];
    let more = (due + unpractised).saturating_sub(shown.len());
    let tail = if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    format!("{lead}: {}{tail}.", shown.join(", "))
}

/// The body of a reminder at `at`: the block's sentence for the entries it
/// lists by then. Due ideas are named first, as on Home; within each group
/// the one that joined the list first leads.
fn body(entries: &[Entry], at: DateTime<Utc>) -> String {
    let mut listed: Vec<&Entry> = entries.iter().filter(|e| e.joins_at <= at).collect();
    listed.sort_by(|a, b| {
        (a.due_at > at)
            .cmp(&(b.due_at > at))
            .then(a.joins_at.cmp(&b.joins_at))
            .then_with(|| a.title.cmp(&b.title))
    });
    let due = listed.iter().filter(|e| e.due_at <= at).count();
    let names: Vec<&str> = listed.iter().map(|e| e.title.as_str()).collect();
    sentence(due, listed.len() - due, &names)
}

/// The reminders to schedule at `now`, soonest first.
///
/// A slot is `hour:minute` on the learner's clock (UTC shifted by
/// `utc_offset_minutes`) on one calendar date. The first reminder takes the
/// earliest slot strictly after `now` by which an entry has joined the list
/// and, when a reminder has fired before (`last_fired`), whose date is at
/// least the level's interval after that reminder's date. The rest follow
/// one interval apart. Nothing comes back when `level` is 0 or there are no
/// entries.
pub fn plan(
    entries: &[Entry],
    level: u8,
    hour: u32,
    minute: u32,
    utc_offset_minutes: i32,
    last_fired: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Vec<Reminder> {
    let (Some(interval), Some(first_join)) = (
        interval_days(level),
        entries.iter().map(|e| e.joins_at).min(),
    ) else {
        return Vec::new();
    };
    let time_of_day = Duration::minutes(i64::from(hour.min(23) * 60 + minute.min(59)));
    let slot = |date: NaiveDate| local_midnight(date, utc_offset_minutes) + time_of_day;
    let date_of = |t: DateTime<Utc>| local_date(t, utc_offset_minutes);
    // The first date whose slot satisfies each bound; the latest of them wins.
    let after_now = first_date(date_of(now), |d| slot(d) > now);
    let after_join = first_date(date_of(first_join), |d| slot(d) >= first_join);
    let spaced = last_fired.and_then(|t| date_of(t).checked_add_days(chrono::Days::new(interval)));
    let Some(first) = [after_now, after_join, spaced].into_iter().flatten().max() else {
        return Vec::new();
    };
    (0..MAX_REMINDERS)
        .filter_map(|k| {
            let date = first.checked_add_days(chrono::Days::new(interval * k as u64))?;
            let at = slot(date);
            Some(Reminder {
                id: k as i32 + 1,
                at,
                title: TITLE.to_owned(),
                body: body(entries, at),
            })
        })
        .collect()
}

/// `date` if it passes `ok`, else the day after (a slot comes once a day, so
/// the bound is met by one of the two).
fn first_date(date: NaiveDate, ok: impl Fn(NaiveDate) -> bool) -> Option<NaiveDate> {
    if ok(date) {
        Some(date)
    } else {
        date.succ_opt()
    }
}

/// When a reminder last fired, as far as the clock can tell: the latest of
/// `last_fired` and every `scheduled` time at or before `now`. The shell
/// stores it before it re-plans, so the spacing survives the re-plan.
pub fn fired(
    last_fired: Option<DateTime<Utc>>,
    scheduled: &[DateTime<Utc>],
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    scheduled
        .iter()
        .copied()
        .filter(|t| *t <= now)
        .chain(last_fired)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    /// An idea already listed and already due.
    fn due(title: &str) -> Entry {
        Entry {
            title: title.into(),
            due_at: t("2026-11-01T00:00:00Z"),
            joins_at: t("2026-11-01T00:00:00Z"),
        }
    }

    fn times(plan: &[Reminder]) -> Vec<String> {
        plan.iter()
            .map(|r| r.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .collect()
    }

    #[test]
    fn off_or_nothing_to_practise_plans_nothing() {
        let now = t("2026-11-23T12:00:00Z");
        assert!(plan(&[due("A")], 0, 18, 0, 0, None, now).is_empty());
        for level in 1..=3 {
            assert!(plan(&[], level, 18, 0, 0, None, now).is_empty());
        }
    }

    #[test]
    fn the_first_slot_is_today_before_the_time_and_tomorrow_after_it() {
        let entries = [due("A")];
        let before = plan(&entries, 3, 18, 0, 0, None, t("2026-11-23T17:59:00Z"));
        assert_eq!(
            times(&before),
            [
                "2026-11-23T18:00:00Z",
                "2026-11-24T18:00:00Z",
                "2026-11-25T18:00:00Z",
                "2026-11-26T18:00:00Z"
            ]
        );
        assert_eq!(
            before.iter().map(|r| r.id).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert!(before.iter().all(|r| r.title == "Time to practise"));
        // Exactly at the time is not "strictly after now".
        let at = plan(&entries, 3, 18, 0, 0, None, t("2026-11-23T18:00:00Z"));
        assert_eq!(times(&at)[0], "2026-11-24T18:00:00Z");
        let after = plan(&entries, 3, 18, 30, 0, None, t("2026-11-23T19:00:00Z"));
        assert_eq!(times(&after)[0], "2026-11-24T18:30:00Z");
    }

    #[test]
    fn levels_space_the_slots_and_a_level_above_three_is_daily() {
        let now = t("2026-11-23T12:00:00Z");
        let dates = |level| {
            times(&plan(&[due("A")], level, 18, 0, 0, None, now))
                .into_iter()
                .map(|s| s[..10].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            dates(1),
            ["2026-11-23", "2026-11-30", "2026-12-07", "2026-12-14"]
        );
        assert_eq!(
            dates(2),
            ["2026-11-23", "2026-11-26", "2026-11-29", "2026-12-02"]
        );
        assert_eq!(dates(3)[1], "2026-11-24");
        assert_eq!(dates(9), dates(3));
    }

    #[test]
    fn an_idea_that_joins_tomorrow_morning_pushes_the_first_slot_to_tomorrow() {
        // Taught today, never practised: it joins the list at midnight.
        let entry = Entry {
            title: "A".into(),
            due_at: t("2026-11-25T20:00:00Z"),
            joins_at: t("2026-11-24T00:00:00Z"),
        };
        let now = t("2026-11-23T12:00:00Z");
        let got = plan(std::slice::from_ref(&entry), 3, 18, 0, 0, None, now);
        assert_eq!(times(&got)[0], "2026-11-24T18:00:00Z");
        assert_eq!(got[0].body, "1 idea is not practised yet: A.");
        // By the third slot it has decayed, and the words say so.
        assert_eq!(got[2].body, "1 idea is due: A.");

        // An idea that joins after today's slot time leaves today's slot out
        // even though the slot is still ahead.
        let late = Entry {
            joins_at: t("2026-11-23T19:00:00Z"),
            ..entry
        };
        let got = plan(&[late], 3, 18, 0, 0, None, now);
        assert_eq!(times(&got)[0], "2026-11-24T18:00:00Z");
    }

    #[test]
    fn weekly_spacing_survives_a_reschedule() {
        // Fired on Monday the 16th at 18:00; the app is opened on Tuesday.
        let monday = t("2026-11-16T18:00:00Z");
        let tuesday = t("2026-11-17T09:00:00Z");
        let got = plan(&[due("A")], 1, 18, 0, 0, Some(monday), tuesday);
        assert_eq!(
            times(&got)[..2],
            ["2026-11-23T18:00:00Z", "2026-11-30T18:00:00Z"]
        );
        // Without the record the reminder would come back the same evening.
        let got = plan(&[due("A")], 1, 18, 0, 0, None, tuesday);
        assert_eq!(times(&got)[0], "2026-11-17T18:00:00Z");
        // A reminder long past no longer holds anything back.
        let got = plan(
            &[due("A")],
            2,
            18,
            0,
            0,
            Some(t("2026-11-01T18:00:00Z")),
            tuesday,
        );
        assert_eq!(times(&got)[0], "2026-11-17T18:00:00Z");
        // Every few days: fired on the 16th, so the 19th.
        let got = plan(&[due("A")], 2, 18, 0, 0, Some(monday), tuesday);
        assert_eq!(times(&got)[0], "2026-11-19T18:00:00Z");
    }

    #[test]
    fn slots_are_on_the_learners_clock_east_and_west_of_utc() {
        // UTC+10: 18:00 local is 08:00Z. At 07:00Z on the 23rd it is 17:00
        // local, so today's slot is still ahead; at 09:00Z it has passed.
        let east = |now| times(&plan(&[due("A")], 3, 18, 0, 600, None, t(now)))[0].clone();
        assert_eq!(east("2026-11-23T07:00:00Z"), "2026-11-23T08:00:00Z");
        assert_eq!(east("2026-11-23T09:00:00Z"), "2026-11-24T08:00:00Z");
        // 20:00Z on the 22nd is already 06:00 on the 23rd there.
        assert_eq!(east("2026-11-22T20:00:00Z"), "2026-11-23T08:00:00Z");

        // UTC−8: 18:00 local is 02:00Z the next UTC day. At 01:00Z on the
        // 24th it is still 17:00 on the 23rd locally.
        let west = |now| times(&plan(&[due("A")], 3, 18, 0, -480, None, t(now)))[0].clone();
        assert_eq!(west("2026-11-24T01:00:00Z"), "2026-11-24T02:00:00Z");
        assert_eq!(west("2026-11-24T03:00:00Z"), "2026-11-25T02:00:00Z");

        // Spacing counts local dates: fired at 02:00Z on the 17th, which is
        // Monday the 16th locally, so a week later is local Monday the 23rd.
        let got = plan(
            &[due("A")],
            1,
            18,
            0,
            -480,
            Some(t("2026-11-17T02:00:00Z")),
            t("2026-11-17T20:00:00Z"),
        );
        assert_eq!(times(&got)[0], "2026-11-24T02:00:00Z");
    }

    #[test]
    fn the_body_is_homes_sentence_for_what_is_listed_at_the_slot() {
        let now = t("2026-11-23T12:00:00Z");
        let fresh = |title: &str, joins: &str| Entry {
            title: title.into(),
            due_at: t("2026-12-20T00:00:00Z"),
            joins_at: t(joins),
        };
        // One due, one only unpractised, one that joins after the first slot.
        let entries = [
            fresh("Kirchhoff", "2026-11-22T00:00:00Z"),
            due("Ohm"),
            fresh("Later", "2026-11-24T00:00:00Z"),
        ];
        let got = plan(&entries, 3, 18, 0, 0, None, now);
        assert_eq!(
            got[0].body,
            "1 idea is due and 1 is not practised yet: Ohm, Kirchhoff."
        );
        assert_eq!(
            got[1].body,
            "1 idea is due and 2 are not practised yet: Ohm, Kirchhoff, Later."
        );

        let many: Vec<Entry> = ["A", "B", "C", "D", "E"].map(due).to_vec();
        let got = plan(&many, 3, 18, 0, 0, None, now);
        assert_eq!(got[0].body, "5 ideas are due: A, B, C, and 2 more.");
    }

    #[test]
    fn the_sentence_matches_homes_wording_in_every_form() {
        assert_eq!(sentence(1, 0, &["A"]), "1 idea is due: A.");
        assert_eq!(sentence(2, 0, &["A", "B"]), "2 ideas are due: A, B.");
        assert_eq!(sentence(0, 1, &["A"]), "1 idea is not practised yet: A.");
        assert_eq!(
            sentence(0, 3, &["A", "B", "C"]),
            "3 ideas are not practised yet: A, B, C."
        );
        assert_eq!(
            sentence(2, 3, &["A", "B", "C", "D", "E"]),
            "2 ideas are due and 3 are not practised yet: A, B, C, and 2 more."
        );
        assert_eq!(
            sentence(2, 1, &["A", "B", "C"]),
            "2 ideas are due and 1 is not practised yet: A, B, C."
        );
    }

    #[test]
    fn fired_is_the_latest_time_that_has_passed() {
        let now = t("2026-11-23T12:00:00Z");
        let scheduled = [
            t("2026-11-21T18:00:00Z"),
            t("2026-11-22T18:00:00Z"),
            t("2026-11-23T18:00:00Z"),
        ];
        assert_eq!(fired(None, &scheduled, now), Some(scheduled[1]));
        assert_eq!(
            fired(Some(t("2026-11-10T18:00:00Z")), &scheduled, now),
            Some(scheduled[1])
        );
        // Nothing scheduled has passed: what was known stays.
        let old = Some(t("2026-11-10T18:00:00Z"));
        assert_eq!(fired(old, &scheduled[2..], now), old);
        assert_eq!(fired(None, &scheduled[2..], now), None);
        assert_eq!(fired(None, &[], now), None);
        // A time exactly at now has fired.
        assert_eq!(fired(None, &scheduled, scheduled[2]), Some(scheduled[2]));
    }
}
