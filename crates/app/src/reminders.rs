//! Practice reminders (phones only): schedules what
//! [`harness::reminders::plan`] plans as local notifications.
//!
//! The UI calls `reminders_sync` when the learner changes the setting, when
//! Home is shown and when the app goes to the background. Each call cancels
//! the pending reminders (ids 1..=4), plans again from the learner model as
//! it is now, and schedules the new ones. So a reminder never says more than
//! was true when the app was last in front.
//!
//! Between calls the device keeps `reminders.json` in the config dir (next
//! to `settings.json`, never in the synced repo: each phone reminds for
//! itself): `{ "lastFired": iso | null, "scheduled": [iso, …] }`. A
//! scheduled time that has passed counts as fired, which is what keeps
//! "weekly" a week apart across re-plans.
//!
//! On desktop nothing here runs: `reminder_support` is false, the Settings
//! row stays hidden, `reminders_sync` returns 0, and the notification plugin
//! is not linked (Cargo.toml).

#[cfg(any(mobile, test))]
use std::path::Path;
#[cfg(mobile)]
use std::path::PathBuf;

#[cfg(any(mobile, test))]
use harness::reminders::{DateTime, Utc};

/// Shown in the Settings row when the system refuses notifications.
#[cfg(mobile)]
const DENIED: &str = "Notifications are off. Turn them on in system settings.";

/// `"HH:MM"` as the `<input type="time">` gives it.
#[cfg(any(mobile, test))]
fn parse_time(time: &str) -> Result<(u32, u32), String> {
    let bad = || format!("reminder time `{time}` is not HH:MM");
    let (h, m) = time.trim().split_once(':').ok_or_else(bad)?;
    // A browser may append seconds ("18:00:00"); they are not used.
    let m = m.split(':').next().unwrap_or(m);
    match (h.parse::<u32>(), m.parse::<u32>()) {
        (Ok(h), Ok(m)) if h < 24 && m < 60 => Ok((h, m)),
        _ => Err(bad()),
    }
}

#[cfg(any(mobile, test))]
fn iso(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// What the device remembers between plans.
#[cfg(any(mobile, test))]
#[derive(Debug, Default, PartialEq)]
struct Record {
    last_fired: Option<DateTime<Utc>>,
    scheduled: Vec<DateTime<Utc>>,
}

#[cfg(any(mobile, test))]
impl Record {
    /// The stored record; a missing or unreadable file is an empty one (the
    /// cost is one reminder that comes sooner than the spacing asks).
    fn read(path: &Path) -> Record {
        let value: serde_json::Value = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let time = |v: &serde_json::Value| v.as_str()?.parse::<DateTime<Utc>>().ok();
        Record {
            last_fired: time(&value["lastFired"]),
            scheduled: value["scheduled"]
                .as_array()
                .map(|times| times.iter().filter_map(time).collect())
                .unwrap_or_default(),
        }
    }

    fn write(&self, path: &Path) -> Result<(), String> {
        let value = serde_json::json!({
            "lastFired": self.last_fired.map(iso),
            "scheduled": self.scheduled.iter().copied().map(iso).collect::<Vec<_>>(),
        });
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("reminders.json: {e}"))?;
        }
        std::fs::write(path, value.to_string()).map_err(|e| format!("reminders.json: {e}"))
    }
}

/// Managed state: where the record lives, and a lock so two syncs (Home
/// shown and the app hidden, close together) never interleave their
/// cancel-and-schedule steps.
#[cfg(mobile)]
pub struct Reminders {
    path: PathBuf,
    lock: std::sync::Mutex<()>,
}

#[cfg(mobile)]
impl Reminders {
    pub fn new(config_dir: &Path) -> Reminders {
        Reminders {
            path: config_dir.join("reminders.json"),
            lock: std::sync::Mutex::new(()),
        }
    }
}

/// Whether this device can remind: phones only. `false` hides the Settings
/// row.
#[tauri::command]
pub async fn reminder_support() -> bool {
    cfg!(mobile)
}

/// Desktop: there are no reminders; nothing is scheduled.
#[cfg(desktop)]
#[tauri::command]
pub async fn reminders_sync(
    level: u8,
    time: String,
    utc_offset_minutes: Option<i32>,
) -> Result<u32, String> {
    let _ = (level, time, utc_offset_minutes);
    Ok(0)
}

/// Replace the pending reminders with a fresh plan for `level` (0 = off,
/// 1 weekly, 2 every few days, 3 daily) at `time` (`"HH:MM"` on the
/// learner's clock, UTC + `utc_offset_minutes`). Returns how many are
/// scheduled. With a level above 0 the system is asked for permission to
/// notify first; a refusal is the error.
#[cfg(mobile)]
#[tauri::command]
pub async fn reminders_sync(
    app: tauri::AppHandle,
    h: tauri::State<'_, std::sync::Arc<harness::Harness>>,
    store: tauri::State<'_, std::sync::Arc<Reminders>>,
    level: u8,
    time: String,
    utc_offset_minutes: Option<i32>,
) -> Result<u32, String> {
    let h = std::sync::Arc::clone(&h);
    let store = std::sync::Arc::clone(&store);
    // The plugin calls block until the system answers (the permission prompt
    // waits for the learner), so they stay off the async workers.
    tauri::async_runtime::spawn_blocking(move || {
        sync(
            &app,
            &h,
            &store,
            level,
            &time,
            utc_offset_minutes.unwrap_or(0),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(mobile)]
fn sync(
    app: &tauri::AppHandle,
    h: &harness::Harness,
    store: &Reminders,
    level: u8,
    time: &str,
    utc_offset_minutes: i32,
) -> Result<u32, String> {
    use tauri_plugin_notification::{NotificationExt, PermissionState};

    let err = |e: tauri_plugin_notification::Error| e.to_string();
    let (hour, minute) = parse_time(time)?;
    let _guard = store.lock.lock().map_err(|e| e.to_string())?;
    let notifications = app.notification();
    if level > 0 {
        let mut state = notifications.permission_state().map_err(err)?;
        if state != PermissionState::Granted {
            state = notifications.request_permission().map_err(err)?;
        }
        if state != PermissionState::Granted {
            return Err(DENIED.to_owned());
        }
    }

    let mut record = Record::read(&store.path);
    record.last_fired = harness::reminders::fired(record.last_fired, &record.scheduled, Utc::now());
    record.scheduled.clear();
    let ids = (1..=harness::reminders::MAX_REMINDERS as i32).collect();
    let result = notifications.cancel(ids).map_err(err).and_then(|()| {
        if level == 0 {
            return Ok(());
        }
        let plan = h
            .reminders(level, hour, minute, utc_offset_minutes, record.last_fired)
            .map_err(|e| e.to_string())?;
        for reminder in plan {
            notifications
                .builder()
                .id(reminder.id)
                .title(reminder.title)
                .body(reminder.body)
                .schedule(schedule_at(reminder.at)?)
                .auto_cancel()
                .show()
                .map_err(err)?;
            record.scheduled.push(reminder.at);
        }
        Ok(())
    });
    // Written even when a step failed: what did get scheduled must still
    // count as fired once its time passes.
    record.write(&store.path)?;
    result.map(|()| record.scheduled.len() as u32)
}

/// "Once, at this moment." Built from the plugin's own JSON form, whose date
/// is an ISO-8601 string: constructing the variant directly would need the
/// `time` crate as a dependency for this one value.
#[cfg(mobile)]
fn schedule_at(at: DateTime<Utc>) -> Result<tauri_plugin_notification::Schedule, String> {
    // Doze may hold an alarm for hours; a reminder for 18:00 should not
    // arrive at bedtime.
    serde_json::from_value(serde_json::json!({
        "at": { "date": iso(at), "repeating": false, "allowWhileIdle": true }
    }))
    .map_err(|e| format!("reminder time: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_field_parses_and_refuses_what_is_not_a_time() {
        assert_eq!(parse_time("18:00"), Ok((18, 0)));
        assert_eq!(parse_time("07:05"), Ok((7, 5)));
        assert_eq!(parse_time(" 23:59:30 "), Ok((23, 59)));
        for bad in ["", "18", "24:00", "12:60", "six", "-1:00", "12:"] {
            assert!(parse_time(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_record_round_trips_and_a_bad_file_is_an_empty_record() {
        let dir = std::env::temp_dir().join(format!("lh-reminders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("reminders.json");
        assert_eq!(Record::read(&path), Record::default(), "no file yet");

        let t = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        let record = Record {
            last_fired: Some(t("2026-11-16T18:00:00Z")),
            scheduled: vec![t("2026-11-23T18:00:00Z"), t("2026-11-30T18:00:00Z")],
        };
        record.write(&path).unwrap();
        assert_eq!(Record::read(&path), record);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(r#""lastFired":"2026-11-16T18:00:00Z""#),
            "{text}"
        );

        // What fired is folded in from what was scheduled, as `sync` does.
        let now = t("2026-11-24T09:00:00Z");
        assert_eq!(
            harness::reminders::fired(record.last_fired, &record.scheduled, now),
            Some(t("2026-11-23T18:00:00Z"))
        );

        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Record::read(&path), Record::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
