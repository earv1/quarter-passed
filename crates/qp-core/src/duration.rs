// SPDX-License-Identifier: GPL-3.0-only

use std::time::Duration;

use crate::QpError;

pub fn parse_duration(s: &str) -> Result<Duration, QpError> {
    let input = s.trim();
    if input.is_empty() {
        return Err(QpError::InvalidInput("empty duration string".to_string()));
    }

    let bytes = input.as_bytes();
    let mut i = 0;
    let mut total_ms: u64 = 0;

    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            return Err(QpError::InvalidInput(format!(
                "invalid duration '{input}': expected digit at byte {i}"
            )));
        }

        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let value: u64 = input[num_start..i]
            .parse()
            .map_err(|_| QpError::InvalidInput(format!("duration number overflow in '{input}'")))?;

        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &input[unit_start..i];
        let multiplier_ms: u64 = match unit {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            "" => {
                return Err(QpError::InvalidInput(format!(
                    "missing duration unit in '{input}'"
                )));
            }
            other => {
                return Err(QpError::InvalidInput(format!(
                    "unknown duration unit '{other}' in '{input}'"
                )));
            }
        };

        let part_ms = value
            .checked_mul(multiplier_ms)
            .ok_or_else(|| QpError::InvalidInput(format!("duration overflow in '{input}'")))?;
        total_ms = total_ms
            .checked_add(part_ms)
            .ok_or_else(|| QpError::InvalidInput(format!("duration overflow in '{input}'")))?;
    }

    Ok(Duration::from_millis(total_ms))
}

pub fn format_hms(secs: i64) -> String {
    let clamped = secs.max(0);
    let h = clamped / 3600;
    let m = (clamped % 3600) / 60;
    let s = clamped % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

pub fn format_human(secs: i64) -> String {
    let clamped = secs.max(0);
    if clamped == 0 {
        return "0s".to_string();
    }

    let h = clamped / 3600;
    let m = (clamped % 3600) / 60;
    let s = clamped % 60;

    let mut parts = Vec::with_capacity(3);
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    if s > 0 {
        parts.push(format!("{s}s"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_and_compound_durations() {
        assert_eq!(parse_duration("0s").unwrap(), Duration::from_secs(0));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("45s").unwrap(), Duration::from_secs(45));
        assert_eq!(parse_duration("15m").unwrap(), Duration::from_secs(15 * 60));
        assert_eq!(
            parse_duration("1h30m").unwrap(),
            Duration::from_secs(90 * 60)
        );
        assert_eq!(
            parse_duration("1d2h3m4s500ms").unwrap(),
            Duration::from_millis(86_400_000 + 7_200_000 + 180_000 + 4_000 + 500)
        );
    }

    #[test]
    fn rejects_invalid_durations() {
        assert!(parse_duration("").is_err());
        assert!(parse_duration("   ").is_err());
        assert!(parse_duration("-5m").is_err());
        assert!(parse_duration("15").is_err());
        assert!(parse_duration("15w").is_err());
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("9999999999999999999d").is_err());
    }

    #[test]
    fn formats_hms_and_human() {
        assert_eq!(format_hms(-5), "00:00:00");
        assert_eq!(format_hms(0), "00:00:00");
        assert_eq!(format_hms(3661), "01:01:01");

        assert_eq!(format_human(-5), "0s");
        assert_eq!(format_human(0), "0s");
        assert_eq!(format_human(45), "45s");
        assert_eq!(format_human(5400), "1h 30m");
        assert_eq!(format_human(3665), "1h 1m 5s");
    }
}
