//! Record identifiers and RFC 3339 UTC timestamps.
//!
//! `createdAt` / `timing.startedAt` / `timing.finishedAt` use second-precision
//! RFC 3339 UTC (`2026-11-25T01:02:03Z`). Record directory names follow
//! `specs/001-fixed-task-grading/quickstart.md`:
//! `<YYYYMMDDTHHMMSSZ>-<taskId>-<6 hex>`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::error::{ErrorCode, Result, Stage, StageError};

static RECORD_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Formats an instant as second-precision RFC 3339 UTC.
///
/// `UNIX_EPOCH` formats as `1970-01-01T00:00:00Z`; sub-second precision is
/// truncated. Instants before the Unix epoch must be rejected by the caller.
pub fn format_utc(time: SystemTime) -> String {
    let seconds = unix_seconds(time);
    let (year, month, day, hour, minute, second) = broken_down(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Parses a second-precision RFC 3339 UTC timestamp.
///
/// Rejected forms include offsets (`+00:00`), fractional seconds
/// (`...56.123Z`), missing `Z`, and invalid calendar dates such as
/// `2024-02-30T00:00:00Z`.
pub fn parse_rfc3339_utc(value: &str) -> Option<SystemTime> {
    let bytes = value.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16 | 19) || byte.is_ascii_digit())
    {
        return None;
    }

    let year = value[0..4].parse::<i64>().ok()?;
    let month = value[5..7].parse::<u32>().ok()?;
    let day = value[8..10].parse::<u32>().ok()?;
    let hour = value[11..13].parse::<u32>().ok()?;
    let minute = value[14..16].parse::<u32>().ok()?;
    let second = value[17..19].parse::<u32>().ok()?;

    if !valid_time(hour, minute, second) || !valid_date(year, month, day) {
        return None;
    }

    let seconds = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3_600
        + i64::from(minute) * 60
        + i64::from(second);
    if seconds >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

/// Returns `true` when `value` is a second-precision RFC 3339 UTC timestamp.
pub fn is_rfc3339_utc(value: &str) -> bool {
    parse_rfc3339_utc(value).is_some()
}

/// Compact UTC timestamp used inside record identifiers: `YYYYMMDDTHHMMSSZ`.
pub fn format_record_timestamp(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second) = broken_down(unix_seconds(time));
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Components parsed out of a record identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordIdParts {
    /// Compact UTC timestamp, e.g. `20261125T010203Z`.
    pub timestamp: String,
    /// Task identifier, e.g. `shipping-threshold`.
    pub task_id: String,
    /// Six lowercase hexadecimal characters.
    pub suffix: String,
}

/// Builds `<timestamp>-<taskId>-<6 hex>` from a fixed instant and suffix.
///
/// The suffix is the three supplied bytes rendered as lowercase hex, which
/// keeps tests deterministic. `task_id` must be non-empty and usable as a
/// directory-name fragment (no path separators).
pub fn format_record_id(time: SystemTime, task_id: &str, suffix: [u8; 3]) -> Result<String> {
    if !valid_record_task_id(task_id) {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("task id {task_id:?} is not usable in a record directory name"),
        ));
    }
    let hex = suffix
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("{}-{task_id}-{hex}", format_record_timestamp(time)))
}

/// Builds a record identifier for the current instant with fresh entropy.
pub fn new_record_id(task_id: &str) -> Result<String> {
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest as _;
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = RECORD_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(counter.to_le_bytes());
    hasher.update(task_id.as_bytes());
    let hash = hasher.finalize();
    format_record_id(SystemTime::now(), task_id, [hash[0], hash[1], hash[2]])
}

/// Parses `<YYYYMMDDTHHMMSSZ>-<taskId>-<6 lowercase hex>`.
///
/// Returns `None` for malformed timestamps, missing separators, empty task
/// identifiers and suffixes that are not exactly six lowercase hex digits.
pub fn parse_record_id(value: &str) -> Option<RecordIdParts> {
    let bytes = value.as_bytes();
    if bytes.len() < 16 + 1 + 1 + 1 + 6 || bytes[16] != b'-' {
        return None;
    }
    let timestamp = &value[..16];
    if bytes[8] != b'T' || bytes[15] != b'Z' {
        return None;
    }
    if !bytes[..16].iter().enumerate().all(|(index, byte)| {
        if index == 8 || index == 15 {
            true
        } else {
            byte.is_ascii_digit()
        }
    }) {
        return None;
    }
    let year = timestamp[0..4].parse::<i64>().ok()?;
    let month = timestamp[4..6].parse::<u32>().ok()?;
    let day = timestamp[6..8].parse::<u32>().ok()?;
    let hour = timestamp[9..11].parse::<u32>().ok()?;
    let minute = timestamp[11..13].parse::<u32>().ok()?;
    let second = timestamp[13..15].parse::<u32>().ok()?;
    if !valid_date(year, month, day) || !valid_time(hour, minute, second) {
        return None;
    }

    let rest = &value[17..];
    let (task_id, suffix) = rest.rsplit_once('-')?;
    if !valid_record_task_id(task_id)
        || suffix.len() != 6
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }

    Some(RecordIdParts {
        timestamp: timestamp.to_string(),
        task_id: task_id.to_string(),
        suffix: suffix.to_string(),
    })
}

fn valid_record_task_id(task_id: &str) -> bool {
    !task_id.is_empty()
        && task_id != "."
        && task_id != ".."
        && !task_id.contains('/')
        && !task_id.contains('\\')
}

fn unix_seconds(time: SystemTime) -> i64 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(error) => -(error.duration().as_secs() as i64),
    }
}

fn broken_down(seconds: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = (remainder / 3_600) as u32;
    let minute = ((remainder % 3_600) / 60) as u32;
    let second = (remainder % 60) as u32;
    (year, month, day, hour, minute, second)
}

fn valid_time(hour: u32, minute: u32, second: u32) -> bool {
    hour < 24 && minute < 60 && second < 60
}

fn valid_date(year: i64, month: u32, day: u32) -> bool {
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    day <= days_in_month(year, month)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Proleptic Gregorian date for days since 1970-01-01 (Howard Hinnant).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}
