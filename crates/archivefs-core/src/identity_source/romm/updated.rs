//! Update times as RomM reports them, for asking only for what changed.
//!
//! A record carries `updated_at` as RomM wrote it. The newest one already in the
//! cache is the point a later refresh can ask from, so a refresh reads what
//! changed instead of the whole list. Only the part of ISO 8601 that RomM writes
//! is understood; anything else is ignored rather than guessed at.

use crate::identity_source::model::ExternalIdentityRecord;

/// How far before the newest known update a refresh asks from. A clock that is a
/// little off, or a write that landed just after another was read, then costs a
/// few records read twice instead of one missed.
pub const OVERLAP_SECONDS: i64 = 3600;

/// `YYYY-MM-DDTHH:MM:SS[.fraction][Z|+HH:MM|-HH:MM]` as Unix seconds. A time with
/// no zone is taken as UTC, which is what RomM writes.
pub fn parse_unix_seconds(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', ' '])?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let split_at = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(split_at);
    let clock = clock.split('.').next()?;
    let mut parts = clock.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = parts.next().unwrap_or("0").parse().ok()?;
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let offset = match zone {
        "" | "Z" | "z" => 0,
        signed => {
            let sign = if signed.starts_with('-') { -1 } else { 1 };
            let mut zone = signed[1..].split(':');
            let hours: i64 = zone.next()?.parse().ok()?;
            let minutes: i64 = zone.next().unwrap_or("0").parse().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`, the form RomM's `updated_after` takes.
pub fn format_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let in_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        in_day / 3600,
        in_day % 3600 / 60,
        in_day % 60
    )
}

/// The newest update time any record carries, if any carries one.
pub fn newest_update(records: &[ExternalIdentityRecord]) -> Option<i64> {
    records
        .iter()
        .filter_map(|record| record.provider_updated_at.as_deref())
        .filter_map(parse_unix_seconds)
        .max()
}

// Days from 1970-01-01 for a civil date (proleptic Gregorian), and back.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_as_romm_writes_them_become_unix_seconds_and_back() {
        assert_eq!(parse_unix_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_unix_seconds("2026-07-01T00:00:00Z"),
            Some(1_782_864_000)
        );
        assert_eq!(
            parse_unix_seconds("2026-07-01T00:00:00.123456+00:00"),
            Some(1_782_864_000)
        );
        // A zone ahead of UTC is that much earlier in UTC.
        assert_eq!(
            parse_unix_seconds("2026-07-01T02:00:00+02:00"),
            Some(1_782_864_000)
        );
        assert_eq!(
            parse_unix_seconds("2026-06-30T22:30:00-01:30"),
            Some(1_782_864_000)
        );
        // No zone is UTC.
        assert_eq!(
            parse_unix_seconds("2026-07-01T00:00:00"),
            Some(1_782_864_000)
        );
        assert_eq!(format_utc(1_782_864_000), "2026-07-01T00:00:00Z");
        assert_eq!(
            format_utc(1_782_864_000 - OVERLAP_SECONDS),
            "2026-06-30T23:00:00Z"
        );
        // A leap day and the far side of the epoch round-trip.
        let leap = parse_unix_seconds("2028-02-29T12:34:56Z").expect("leap day");
        assert_eq!(format_utc(leap), "2028-02-29T12:34:56Z");
        assert_eq!(format_utc(-86_400), "1969-12-31T00:00:00Z");
    }

    #[test]
    fn text_that_is_not_a_time_is_ignored_not_guessed() {
        for text in [
            "",
            "yesterday",
            "2026-13-01T00:00:00Z",
            "2026-07-01",
            "2026-07-01T25:00:00Z",
        ] {
            assert_eq!(parse_unix_seconds(text), None, "{text:?}");
        }
    }
}
