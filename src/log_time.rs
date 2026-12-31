//! Finds the date and time in log lines, and filters by time.
//!
//! The filter uses the time as it is written in the line. Time zones are only
//! used to put lines from different files in order.

use std::{
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

use regex::{Regex as TextRegex, bytes::Regex};

/// The time must be near the start of the line.
const HEAD_BYTES: usize = 256;
const SECOND: i64 = 1000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// The time of a line, as it is written there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    /// Days after 1970-01-01. `None` if the line has only a time.
    pub day: Option<i64>,
    /// Milliseconds after midnight.
    pub ms: i64,
    /// The time zone, in milliseconds from UTC.
    zone: i64,
}

impl Moment {
    /// For sorting lines of different files.
    pub fn sort_key(&self) -> i64 {
        self.day.unwrap_or(0) * DAY + self.ms - self.zone
    }

    /// "2026-01-31 12:00:00.005", or only the time. The filter can read it.
    pub fn to_text(self) -> String {
        let (hour, minute) = (self.ms / HOUR, self.ms / MINUTE % 60);
        let seconds = self.ms / SECOND % 60;
        let time = format!("{hour:02}:{minute:02}:{seconds:02}");
        let time = match self.ms % SECOND {
            0 => time,
            ms => format!("{time}.{ms:03}"),
        };
        match self.day.map(date) {
            Some((year, month, day)) => format!("{year:04}-{month:02}-{day:02} {time}"),
            None => time,
        }
    }

    pub fn find(line: &[u8]) -> Option<Self> {
        // One pattern with all the formats, so the first time in the line wins.
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r#"(?x-u)
                # 2026-01-31 12:00:00.005 +0200   2026/01/31T12:00:00Z
                \b(\d{4})[-/.](\d{2})[-/.](\d{2})[T\x20,_]+
                    (\d{2}):(\d{2}):(\d{2})(?:[.,](\d{1,9}))?(?:\x20?(Z|[+-]\d{2}:?\d{2})\b)?
                # 31/Jan/2026:12:00:00 +0000   31-Jan-2026 12:00:00.005
                | \b(\d{1,2})[/\x20-]([A-Z][a-z]{2})[/\x20-](\d{4})[:\x20]
                    (\d{2}):(\d{2}):(\d{2})(?:[.,](\d{1,9}))?(?:\x20([+-]\d{4})\b)?
                # Jan 31 12:00:00   Jan 31 12:00:00 2026
                | \b([A-Z][a-z]{2})\x20{1,2}(\d{1,2})\x20
                    (\d{2}):(\d{2}):(\d{2})(?:[.,](\d{1,9}))?(?:\x20(\d{4})\b)?
                # "ts":1769860800123 or 1769860800.123 at the start
                | (?:^\[?|"(?:ts|time|timestamp)"\x20?:\x20?"?)(1\d{9})(\d{3})?(?:\.(\d{1,9}))?\b
                # 12:00:00.005
                | \b(\d{2}):(\d{2}):(\d{2})(?:[.,](\d{1,9}))?\b
                "#,
            )
            .unwrap()
        });
        let head = &line[..line.len().min(HEAD_BYTES)];
        let found = PATTERN.captures(head)?;
        let text = |ix: usize| {
            let bytes = found.get(ix).map_or(&b""[..], |found| found.as_bytes());
            std::str::from_utf8(bytes).unwrap_or("")
        };
        let has = |ix: usize| found.get(ix).is_some();
        let number = |ix: usize| text(ix).parse::<i64>().unwrap_or(0);
        let clock = |first: usize| {
            let (hour, minute, second) = (number(first), number(first + 1), number(first + 2));
            (hour < 24 && minute < 60 && second <= 60).then(|| {
                hour * HOUR + minute * MINUTE + second * SECOND + milliseconds(text(first + 3))
            })
        };
        let (day, ms, zone) = if has(1) {
            let day = days(number(1), number(2), number(3))?;
            (Some(day), clock(4)?, zone(text(8)))
        } else if has(9) {
            let day = days(number(11), month(text(10))?, number(9))?;
            (Some(day), clock(12)?, zone(text(16)))
        } else if has(17) {
            let month = month(text(17))?;
            let year = if has(23) {
                number(23)
            } else {
                probable_year(month)
            };
            (Some(days(year, month, number(18))?), clock(19)?, 0)
        } else if has(24) {
            let fraction = if has(25) { text(25) } else { text(26) };
            let ms = number(24) * SECOND + milliseconds(fraction);
            (Some(ms.div_euclid(DAY)), ms.rem_euclid(DAY), 0)
        } else {
            (None, clock(27)?, 0)
        };
        Some(Self { day, ms, zone })
    }
}

/// "5" is 500 ms, "123456" is 123 ms.
fn milliseconds(fraction: &str) -> i64 {
    let digits = fraction.bytes().chain(std::iter::repeat(b'0')).take(3);
    digits.fold(0, |ms, digit| ms * 10 + (digit - b'0') as i64)
}

/// Read "+0230", "+02:30" or "Z".
fn zone(text: &str) -> i64 {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    let Ok(number) = digits.parse::<i64>() else {
        return 0;
    };
    let zone = number / 100 * HOUR + number % 100 * MINUTE;
    if text.starts_with('-') { -zone } else { zone }
}

fn month(name: &str) -> Option<i64> {
    const NAMES: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let ix = NAMES.find(name)?;
    ix.is_multiple_of(3).then_some(ix as i64 / 3 + 1)
}

/// Days after 1970-01-01.
fn days(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Years start in March, so the extra day of February is the last one.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// The opposite of `days`: year, month and day.
fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let year = year + era * 400;
    if month < 10 {
        (year, month + 3, day)
    } else {
        (year + 1, month - 9, day)
    }
}

/// System logs have no year. A month after this one is from last year.
fn probable_year(month: i64) -> i64 {
    static NOW: LazyLock<i64> = LazyLock::new(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        now.unwrap_or_default().as_secs() as i64 / (24 * 60 * 60)
    });
    let mut year = 1970 + *NOW / 366;
    while days(year + 1, 1, 1).is_some_and(|start| start <= *NOW) {
        year += 1;
    }
    // One day more, because of time zones.
    if days(year, month, 1).is_some_and(|start| start > *NOW + 1) {
        year - 1
    } else {
        year
    }
}

/// Show only the lines between two times. Both limits are included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeFilter {
    pub from: Option<Limit>,
    pub to: Option<Limit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    day: Option<i64>,
    ms: i64,
}

impl TimeFilter {
    /// Read what the user typed, like "10:00" or "2026-01-31 10:00:30".
    /// "To 10:15" includes all of that minute. Returns `None` if a text is not
    /// a time.
    pub fn parse(from: &str, to: &str) -> Option<Self> {
        let read = |text: &str, end: bool| match text.trim() {
            "" => Some(None),
            text => parse_limit(text, end).map(Some),
        };
        Some(Self {
            from: read(from, false)?,
            to: read(to, true)?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.from.is_none() && self.to.is_none()
    }

    pub fn accepts(&self, moment: Moment) -> bool {
        // If one of the two has no date, compare only the hours.
        let order = |limit: Limit| match (moment.day, limit.day) {
            (Some(day), Some(limit_day)) => (day, moment.ms).cmp(&(limit_day, limit.ms)),
            _ => moment.ms.cmp(&limit.ms),
        };
        let after = self.from.is_none_or(|from| order(from).is_ge());
        let before = self.to.is_none_or(|to| order(to).is_le());
        match (self.from, self.to) {
            // From 23:00 to 01:00: the night is between the two.
            (Some(from), Some(to)) if from.day.is_none() && to.day.is_none() && from.ms > to.ms => {
                after || before
            }
            _ => after && before,
        }
    }
}

fn parse_limit(text: &str, end: bool) -> Option<Limit> {
    static PATTERN: LazyLock<TextRegex> = LazyLock::new(|| {
        TextRegex::new(
            r"(?x)^
            (?: (\d{4})[-/](\d{1,2})[-/](\d{1,2}) )?
            (?: (?:^|[T\x20]+) (\d{1,2}):(\d{2}) (?: :(\d{2}) (?: [.,](\d{1,3}) )? )? )?
            $",
        )
        .unwrap()
    });
    let found = PATTERN.captures(text)?;
    let number = |ix: usize| found.get(ix).and_then(|n| n.as_str().parse::<i64>().ok());
    let day = match number(1) {
        Some(year) => Some(days(year, number(2)?, number(3)?)?),
        None => None,
    };
    let (Some(hour), Some(minute)) = (number(4), number(5)) else {
        let ms = if end { DAY - 1 } else { 0 };
        return day.map(|day| Limit { day: Some(day), ms });
    };
    let second = number(6);
    if hour > 23 || minute > 59 || second.unwrap_or(0) > 59 {
        return None;
    }
    let fraction = found.get(7).map(|fraction| milliseconds(fraction.as_str()));
    let mut ms = hour * HOUR + minute * MINUTE;
    ms += second.unwrap_or(0) * SECOND + fraction.unwrap_or(0);
    if end {
        ms += match (second, fraction) {
            (None, _) => MINUTE - 1,
            (_, None) => SECOND - 1,
            _ => 0,
        };
    }
    Some(Limit { day, ms })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: i64 = 12 * HOUR;
    /// 2026-01-31
    const DAY_31: i64 = 20_484;

    #[test]
    fn finds_common_formats() {
        let find = |line: &str| {
            let moment = Moment::find(line.as_bytes()).unwrap_or_else(|| panic!("{line}"));
            (moment.day, moment.ms)
        };
        for line in [
            "2026-01-31 12:00:00.005 INFO start",
            "2026-01-31T12:00:00,005Z start",
            "[2026/01/31 12:00:00.005123] start",
            r#"{"level":"info","time":"2026-01-31T12:00:00.005+02:00"}"#,
            "31-Jan-2026 12:00:00.005 [main] start",
            "Sat Jan 31 12:00:00.005 2026 start",
            r#"{"ts":1769860800005,"msg":"start"}"#,
            "1769860800.005 start",
        ] {
            assert_eq!(find(line), (Some(DAY_31), NOON + 5), "{line}");
        }
        assert_eq!(
            find(r#"127.0.0.1 - - [31/Jan/2026:12:00:00 +0000] "GET /" 200"#),
            (Some(DAY_31), NOON)
        );
        assert_eq!(
            find("12:00:00 INFO start at 2020-01-01 10:00:00"),
            (None, NOON)
        );
        assert!(find("Jan 31 12:00:00 host app[1]: start").0.is_some());
        for line in [
            "",
            "    at com.shop.Pay.run(Pay.java:12)",
            "id 99:99:99",
            "a:b",
        ] {
            assert_eq!(Moment::find(line.as_bytes()), None, "{line}");
        }
    }

    #[test]
    fn days_are_correct() {
        assert_eq!(days(1970, 1, 1), Some(0));
        assert_eq!(days(2000, 2, 29), Some(11_016));
        assert_eq!(days(2026, 1, 31), Some(DAY_31));
        assert_eq!(days(2026, 13, 1), None);
        for day in -1000..50_000 {
            let (year, month, date) = date(day);
            assert_eq!(days(year, month, date), Some(day));
        }
    }

    #[test]
    fn writes_the_time_for_the_filter() {
        for line in ["2026-01-31 12:00:00.005", "2024-02-29 00:00:59", "09:08:07"] {
            let moment = Moment::find(line.as_bytes()).unwrap();
            assert_eq!(moment.to_text(), line);
            let filter = TimeFilter::parse(line, line).unwrap();
            assert!(filter.accepts(moment));
        }
    }

    #[test]
    fn time_zones_change_the_order() {
        let key = |line: &str| Moment::find(line.as_bytes()).unwrap().sort_key();
        assert_eq!(
            key("2026-01-31T12:00:00+02:00 a"),
            key("2026-01-31T10:00:00Z b")
        );
        assert_eq!(
            key("2026-01-31T12:00:00-0330 a"),
            key("2026-01-31T15:30:00Z b")
        );
    }

    #[test]
    fn filters_by_time() {
        let accepts = |from: &str, to: &str, line: &str| {
            let filter = TimeFilter::parse(from, to).unwrap();
            filter.accepts(Moment::find(line.as_bytes()).unwrap())
        };
        assert!(accepts("10:00", "10:15", "2026-01-31 10:00:00 a"));
        assert!(accepts("10:00", "10:15", "2026-01-31 10:15:59.999 a"));
        assert!(!accepts("10:00", "10:15", "2026-01-31 10:16:00 a"));
        assert!(!accepts("10:00", "", "09:59:59 a"));
        // During the night.
        assert!(accepts("23:00", "1:00", "2026-01-31 00:30:00 a"));
        assert!(!accepts("23:00", "1:00", "2026-01-31 12:00:00 a"));
        // With dates.
        assert!(accepts(
            "2026-01-31",
            "2026-01-31",
            "2026-01-31 23:59:59.9 a"
        ));
        assert!(!accepts("2026-01-31 10:00", "", "2026-01-30 12:00:00 a"));
        assert!(accepts(
            "2026-01-30 22:00",
            "2026-01-31 02:00",
            "2026-01-31 01:00:00 a"
        ));
        for bad in ["hello", "25:00", "10", "10:5", "2026-13-01"] {
            assert_eq!(TimeFilter::parse(bad, ""), None, "{bad}");
        }
        assert!(TimeFilter::parse(" ", "").unwrap().is_empty());
    }
}
