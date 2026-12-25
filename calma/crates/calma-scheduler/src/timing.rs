//! Cron times in a time zone (`FR-2`, `FR-3`).

use std::str::FromStr;

use calma_core::{ApiError, ErrorCode};
use croner::Cron;
use jiff::tz::{TimeZone, TimeZoneDatabase};
use jiff::Timestamp;

/// A checked cron expression and time zone.
#[derive(Debug, Clone)]
pub struct Timing {
    cron: Cron,
    zone: TimeZone,
}

fn invalid(message: String) -> ApiError {
    ApiError::new(400, ErrorCode::ValidationError, message)
}

/// The stored time format: RFC 3339 UTC with milliseconds.
pub fn format_time(at: Timestamp) -> String {
    format!("{at:.3}")
}

impl Timing {
    /// Accepts exactly five fields and an IANA zone name. `croner` itself also
    /// accepts seconds, years, and nicknames such as `@daily`.
    pub fn parse(cron: &str, timezone: &str) -> Result<Self, ApiError> {
        if cron.split_whitespace().count() != 5 {
            return Err(invalid(
                "cron must have exactly five fields: minute, hour, day of month, month, day of week"
                    .to_string(),
            ));
        }
        let cron =
            Cron::from_str(cron).map_err(|err| invalid(format!("cron is not valid: {err}")))?;
        // The embedded database, so that the result does not depend on the host.
        let zone = TimeZoneDatabase::bundled()
            .get(timezone)
            .map_err(|_| invalid(format!("timezone is not a known IANA name: {timezone:?}")))?;
        Ok(Self { cron, zone })
    }

    /// The first occurrence after `at`.
    pub fn next_after(&self, at: Timestamp) -> Option<Timestamp> {
        self.cron
            .find_next_occurrence(&at.to_zoned_datetime(self.zone.clone()), false)
            .ok()
            .map(|t| t.timestamp())
    }

    /// The last occurrence at or before `at`.
    pub fn last_until(&self, at: Timestamp) -> Option<Timestamp> {
        self.cron
            .find_previous_occurrence(&at.to_zoned_datetime(self.zone.clone()), true)
            .ok()
            .map(|t| t.timestamp())
    }

    /// The next `count` occurrences after `at`. Fails when there is none
    /// (`FR-2`), such as for 30 February.
    pub fn upcoming(&self, at: Timestamp, count: usize) -> Result<Vec<Timestamp>, ApiError> {
        let times: Vec<Timestamp> =
            std::iter::successors(self.next_after(at), |t| self.next_after(*t))
                .take(count)
                .collect();
        if times.is_empty() {
            return Err(invalid(
                "cron describes a time that never occurs".to_string(),
            ));
        }
        Ok(times)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn between(cron: &str, zone: &str, from: &str, to: &str) -> Vec<String> {
        let timing = Timing::parse(cron, zone).unwrap();
        std::iter::successors(timing.next_after(at(from)), |t| timing.next_after(*t))
            .take_while(|t| *t < at(to))
            .map(|t| t.to_string())
            .collect()
    }

    #[test]
    fn ac_02_daylight_saving_changes() {
        let spring = ("2027-03-14T05:00:00Z", "2027-03-15T04:00:00Z");
        let autumn = ("2027-11-07T04:00:00Z", "2027-11-07T08:00:00Z");
        let ny = "America/New_York";
        assert_eq!(
            between("30 2 * * *", ny, spring.0, spring.1),
            ["2027-03-14T07:00:00Z"]
        );
        assert!(between("*/30 2 * * *", ny, spring.0, spring.1).is_empty());
        assert_eq!(
            between("30 1 * * *", ny, autumn.0, autumn.1),
            ["2027-11-07T05:30:00Z"]
        );
        assert_eq!(
            between(
                "0 * * * *",
                ny,
                "2027-11-07T04:30:00Z",
                "2027-11-07T07:30:00Z"
            ),
            [
                "2027-11-07T05:00:00Z",
                "2027-11-07T06:00:00Z",
                "2027-11-07T07:00:00Z"
            ]
        );
        assert_eq!(
            between(
                "0 0 * * *",
                "Europe/London",
                "2027-03-27T12:00:00Z",
                "2027-03-29T12:00:00Z"
            ),
            ["2027-03-28T00:00:00Z", "2027-03-28T23:00:00Z"]
        );
    }

    /// The search backwards finds the times that the search forwards finds, also
    /// across clock changes.
    #[test]
    fn the_last_occurrence_agrees_with_the_next_ones() {
        for zone in ["America/New_York", "Europe/London", "Asia/Jakarta"] {
            for cron in [
                "30 2 * * *",
                "*/30 2 * * *",
                "30 1 * * *",
                "0 * * * *",
                "0 0 * * *",
            ] {
                let timing = Timing::parse(cron, zone).unwrap();
                for (from, to) in [
                    ("2027-03-12T00:00:00Z", "2027-03-30T00:00:00Z"),
                    ("2027-10-29T00:00:00Z", "2027-11-09T00:00:00Z"),
                ] {
                    let mut expected = None;
                    let mut now = at(from);
                    while now < at(to) {
                        let next = timing.next_after(now).unwrap();
                        if expected.is_some() {
                            assert_eq!(timing.last_until(now), expected, "{cron} {zone} {now}");
                        }
                        now = next;
                        expected = Some(next);
                    }
                }
            }
        }
    }

    #[test]
    fn ac_01_wrong_expressions_name_the_field() {
        for cron in ["* * * * * *", "* * * * * * *", "@daily", "", "61 * * * *"] {
            let err = Timing::parse(cron, "UTC").unwrap_err();
            assert_eq!((err.status, err.code), (400, ErrorCode::ValidationError));
            assert!(
                err.message.starts_with("cron "),
                "{cron:?}: {}",
                err.message
            );
        }
        for zone in ["Mars/Base", "", "+07:00"] {
            let err = Timing::parse("0 6 * * *", zone).unwrap_err();
            assert!(err.message.starts_with("timezone "), "{}", err.message);
        }
        let never = Timing::parse("0 0 30 2 *", "UTC").unwrap();
        let err = never.upcoming(at("2027-01-01T00:00:00Z"), 5).unwrap_err();
        assert!(err.message.starts_with("cron "));
    }

    #[test]
    fn times_are_stored_with_milliseconds() {
        assert_eq!(
            format_time(at("2027-01-01T06:00:00Z")),
            "2027-01-01T06:00:00.000Z"
        );
        assert_eq!(
            format_time(at("2027-01-01T06:00:00.1239Z")),
            "2027-01-01T06:00:00.123Z"
        );
    }
}
