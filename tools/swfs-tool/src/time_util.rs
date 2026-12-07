// SPDX-License-Identifier: LGPL-3.0-or-later
//! Clock helpers: UTC `YYYYMMDDTHHMMSSZ` stamps for SigV4 (done by hand so
//! no date crate is needed) plus a millisecond clock for the gate lag.

use std::time::{SystemTime, UNIX_EPOCH};

/// Split unix seconds into (year, month, day, hour, minute, second) in UTC.
/// Howard Hinnant's civil-from-days algorithm; valid for all positive times.
pub fn civil_from_unix(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let tod = (secs % 86_400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        m as u32,
        d as u32,
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60,
    )
}

/// Unix seconds of an RFC 3339 timestamp in UTC as S3 gateways print it (`2026-10-27T01:51:46Z`, `...46.000Z`, `...46+00:00`);
/// `None` for anything else (another offset, a malformed or out-of-range field), never a guess.
pub fn unix_from_rfc3339(text: &str) -> Option<u64> {
    let t = text.trim();
    let b = t.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> {
        let digits = t.get(a..z)?;
        if digits.bytes().all(|c| c.is_ascii_digit()) { digits.parse().ok() } else { None }
    };
    let (y, mo, d, h, mi, s) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let mut rest = &t[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    if !matches!(rest, "" | "Z" | "+00:00") || !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // days from the civil date (the inverse of civil_from_unix)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3_600 + mi * 60 + s).ok()
}

/// `(amz, day)` stamps for SigV4 from unix seconds, e.g.
/// `("20261027T120000Z", "20261027")`.
pub fn stamps_from_unix(secs: u64) -> (String, String) {
    let (y, mo, d, h, mi, s) = civil_from_unix(secs);
    let amz = format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z");
    let day = format!("{y:04}{mo:02}{d:02}");
    (amz, day)
}

/// Current `(amz, day)` stamps from the system clock.
pub fn now_stamps() -> (String, String) {
    stamps_from_unix(now_secs() as u64)
}

/// Current time like `time.time()`: seconds since the unix epoch.
pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// UTC RFC3339 fallback for the `== box <time>` line when `date` is missing.
pub fn utc_rfc3339(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_unix(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00")
}

/// Minimal clock abstraction so the roll loop are testable: real
/// code uses the system clock, tests pin time and record sleeps.
pub trait Clock {
    /// Sleep; tests advance fake time instead of waiting.
    fn sleep(&mut self, secs: f64);
}

/// Real clock: system time plus `thread::sleep`.
pub struct SystemClock;

impl Clock for SystemClock {
    fn sleep(&mut self, secs: f64) {
        if secs > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
        }
    }
}

/// Test clock: `sleep` advances `now`; every sleep is recorded.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct FakeClock {
    pub now: f64,
    pub sleeps: Vec<f64>,
}

#[cfg(test)]
impl Clock for FakeClock {
    fn sleep(&mut self, secs: f64) {
        self.sleeps.push(secs);
        self.now += secs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_for_known_epoch() {
        // 2026-10-27T12:00:00Z
        let (amz, day) = stamps_from_unix(1_793_102_400);
        assert_eq!(amz, "20261027T120000Z");
        assert_eq!(day, "20261027");
    }

    #[test]
    fn stamps_epoch_zero() {
        let (amz, day) = stamps_from_unix(0);
        assert_eq!(amz, "19700101T000000Z");
        assert_eq!(day, "19700101");
    }

    #[test]
    fn rfc3339_format() {
        assert_eq!(utc_rfc3339(1_793_102_400), "2026-10-27T12:00:00+00:00");
    }

    #[test]
    fn rfc3339_parses_what_s3_gateways_print() {
        assert_eq!(unix_from_rfc3339("2026-10-27T12:00:00Z"), Some(1_793_102_400));
        assert_eq!(unix_from_rfc3339("2026-10-27T12:00:00.000Z"), Some(1_793_102_400));
        assert_eq!(unix_from_rfc3339("2026-10-27T12:00:00+00:00"), Some(1_793_102_400));
        assert_eq!(unix_from_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_from_rfc3339("2000-02-29T23:59:59Z"), Some(951_868_799));
    }

    #[test]
    fn rfc3339_refuses_what_it_cannot_read() {
        for bad in ["", "2026-10-27", "2026-10-27T12:00:00+02:00", "2026-13-27T12:00:00Z", "2026-10-27T25:00:00Z", "2026-10-27 12:00:00Z", "26-10-27T12:00:00Z", "2026-10-27T12:00:00Zjunk"] {
            assert_eq!(unix_from_rfc3339(bad), None, "{bad}");
        }
    }

    #[test]
    fn rfc3339_is_the_inverse_of_the_formatter() {
        for secs in [0u64, 86_399, 951_782_400, 1_709_164_800, 1_793_102_400, 4_102_444_799] {
            assert_eq!(unix_from_rfc3339(&utc_rfc3339(secs)), Some(secs));
        }
    }
}
