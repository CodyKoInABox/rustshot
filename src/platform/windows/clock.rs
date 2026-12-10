//! Local wall-clock timestamps from the Windows time APIs.
//!
//! Replaces a general date-time dependency: Rustshot only needs to stamp file
//! names and log lines, so this reads the local time once and formats it by hand.

#![allow(unsafe_code)]

use std::fmt::Write as _;

use windows::Win32::System::{
    SystemInformation::GetLocalTime,
    Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION},
};

/// GetTimeZoneInformation result while daylight saving time is in effect.
const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

/// A broken-down local date and time with its offset from UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
    /// Minutes east of UTC, for example -180 for UTC-03:00.
    pub utc_offset_minutes: i32,
}

impl LocalTime {
    /// Reads the current local time and UTC offset.
    pub fn now() -> Self {
        // SAFETY: GetLocalTime takes no arguments and cannot fail.
        let time = unsafe { GetLocalTime() };
        let mut zone = TIME_ZONE_INFORMATION::default();
        // SAFETY: `zone` is a valid, writable TIME_ZONE_INFORMATION.
        let state = unsafe { GetTimeZoneInformation(&mut zone) };
        // Bias is minutes *west* of UTC; daylight time applies an extra bias.
        let bias = zone.Bias
            + if state == TIME_ZONE_ID_DAYLIGHT {
                zone.DaylightBias
            } else {
                zone.StandardBias
            };
        Self {
            year: time.wYear,
            month: time.wMonth as u8,
            day: time.wDay as u8,
            hour: time.wHour as u8,
            minute: time.wMinute as u8,
            second: time.wSecond as u8,
            millisecond: time.wMilliseconds,
            utc_offset_minutes: -bias,
        }
    }

    /// ISO 8601 / RFC 3339 with millisecond precision, such as
    /// `2026-12-10T17:58:03.123-03:00`.
    pub fn rfc3339_millis(&self) -> String {
        let sign = if self.utc_offset_minutes < 0 {
            '-'
        } else {
            '+'
        };
        let offset = self.utc_offset_minutes.unsigned_abs();
        let mut text = String::with_capacity(29);
        let _ = write!(
            text,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{sign}{:02}:{:02}",
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            self.millisecond,
            offset / 60,
            offset % 60,
        );
        text
    }

    /// File-name stem timestamp with millisecond precision, such as
    /// `2026-12-10_17-58-03_123`.
    pub fn file_name_millis(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}_{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millisecond
        )
    }

    /// Compact second-precision timestamp, such as `20261210-175803`.
    pub fn compact_seconds(&self) -> String {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

#[cfg(test)]
mod tests {
    use super::LocalTime;

    fn sample(utc_offset_minutes: i32) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
            millisecond: 6,
            utc_offset_minutes,
        }
    }

    #[test]
    fn rfc3339_matches_the_previous_chrono_output_for_a_west_offset() {
        assert_eq!(
            sample(-180).rfc3339_millis(),
            "2026-01-02T03:04:05.006-03:00"
        );
    }

    #[test]
    fn rfc3339_uses_numeric_zero_and_half_hour_offsets() {
        assert_eq!(sample(0).rfc3339_millis(), "2026-01-02T03:04:05.006+00:00");
        assert_eq!(
            sample(330).rfc3339_millis(),
            "2026-01-02T03:04:05.006+05:30"
        );
        assert_eq!(
            sample(-570).rfc3339_millis(),
            "2026-01-02T03:04:05.006-09:30"
        );
    }

    #[test]
    fn file_name_timestamp_matches_the_previous_chrono_format() {
        assert_eq!(sample(0).file_name_millis(), "2026-01-02_03-04-05_006");
    }

    #[test]
    fn compact_timestamp_matches_the_previous_chrono_format() {
        assert_eq!(sample(0).compact_seconds(), "20260102-030405");
    }

    #[test]
    fn current_time_is_plausible() {
        let now = LocalTime::now();
        assert!(now.year >= 2024);
        assert!((1..=12).contains(&now.month));
        assert!((1..=31).contains(&now.day));
        assert!(now.hour < 24 && now.minute < 60 && now.second < 61);
        assert!(now.millisecond < 1000);
        assert!((-14 * 60..=14 * 60).contains(&now.utc_offset_minutes));
    }
}
