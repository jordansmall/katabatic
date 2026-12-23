//! Awake windows: whether an instant is inside a window of spans in the host's time zone, and
//! when that next changes.

use crate::description::{Span, TimeOfDay, Weekday};

const DAY: i64 = 86400;

/// How far ahead `next_change` looks: a week of days plus a night crossing midnight and a
/// daylight-saving shift.
const HORIZON: i64 = 9 * DAY;

/// A time zone as a UTC offset that changes over time: explicit transitions, then a POSIX rule
/// for every instant after the last one.
pub struct Zone {
    /// The offset in seconds before the first transition.
    initial: i64,
    /// Ascending Unix times, each with the offset in seconds from then on.
    transitions: Vec<(i64, i64)>,
    /// None keeps the last offset for good.
    rule: Option<Rule>,
}

impl Zone {
    pub fn utc() -> Zone {
        Zone {
            initial: 0,
            transitions: Vec::new(),
            rule: None,
        }
    }

    /// A zone from a POSIX `TZ` rule such as `EST5EDT,M3.2.0,M11.1.0`, with the extensions of
    /// RFC 8536 for transition times outside 00:00 to 24:00 and for `<+03>`-style names.
    pub fn from_posix(rule: &str) -> Result<Zone, String> {
        let rule = Rule::parse(rule)?;
        Ok(Zone {
            initial: rule.std,
            transitions: Vec::new(),
            rule: Some(rule),
        })
    }

    /// A zone from the bytes of a TZif file (RFC 8536) of version 2 or later. The 64-bit data
    /// block is used and the version 1 block skipped; the footer rule, if any, governs every
    /// instant after the last transition.
    pub fn from_tzif(bytes: &[u8]) -> Result<Zone, String> {
        let mut reader = Reader { bytes, at: 0 };
        let first = reader.header()?;
        if first.version < 2 {
            return Err("TZif file is version 1, version 2 or later is required".to_string());
        }
        reader.take(first.data_len(4), "the version 1 data block")?;
        let second = reader.header()?;
        let times = reader.take(second.times * 8, "the transition times")?;
        let indices = reader.take(second.times, "the transition types")?;
        let records = reader.take(second.types * 6, "the local time types")?;
        reader.take(second.chars, "the abbreviations")?;
        reader.take(second.leaps * 12, "the leap second records")?;
        reader.take(second.standard, "the standard/wall indicators")?;
        reader.take(second.ut, "the UT/local indicators")?;
        let offsets: Vec<i64> = records
            .as_chunks::<6>()
            .0
            .iter()
            .map(|r| i64::from(i32::from_be_bytes([r[0], r[1], r[2], r[3]])))
            .collect();
        let Some(&initial) = offsets.first() else {
            return Err("TZif file has no local time types".to_string());
        };
        let mut transitions: Vec<(i64, i64)> = Vec::with_capacity(second.times);
        for (time, &index) in times.as_chunks::<8>().0.iter().zip(indices) {
            let time = i64::from_be_bytes(*time);
            let Some(&offset) = offsets.get(usize::from(index)) else {
                return Err(format!(
                    "TZif transition names type {index} but there are {}",
                    offsets.len()
                ));
            };
            if transitions.last().is_some_and(|&(last, _)| last >= time) {
                return Err("TZif transition times are not ascending".to_string());
            }
            transitions.push((time, offset));
        }
        let rule = match reader.rest() {
            [b'\n', text @ .., b'\n'] if !text.contains(&b'\n') => {
                let text = std::str::from_utf8(text)
                    .map_err(|_| "TZif footer is not valid text".to_string())?;
                (!text.is_empty()).then(|| Rule::parse(text)).transpose()?
            }
            _ => return Err("TZif file has no footer between newlines".to_string()),
        };
        Ok(Zone {
            initial,
            transitions,
            rule,
        })
    }

    /// A zone from the TZif file at `path`.
    pub fn load(path: &std::path::Path) -> Result<Zone, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Zone::from_tzif(&bytes).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// `load`, with the refusal message the program starts with and `check` reports, so Apply
    /// vets a build with the very words its program would stop on.
    pub fn load_named(path: &std::path::Path) -> Result<Zone, String> {
        Zone::load(path).map_err(|e| format!("cannot read the time zone file {e}"))
    }

    /// The UTC offset in seconds at the Unix time `at`.
    fn offset(&self, at: i64) -> i64 {
        let after = self.transitions.partition_point(|&(time, _)| time <= at);
        match (&self.rule, after) {
            (Some(rule), after) if after == self.transitions.len() => rule.offset(at),
            (_, 0) => self.initial,
            (_, after) => self.transitions[after - 1].1,
        }
    }

    /// The first Unix time after `at` at which the offset changes.
    fn next_transition(&self, at: i64) -> Option<i64> {
        let after = self.transitions.partition_point(|&(time, _)| time <= at);
        match self.transitions.get(after) {
            Some(&(time, _)) => Some(time),
            None => self.rule.as_ref()?.next_transition(at),
        }
    }
}

/// The counts in a TZif header.
struct TzifHeader {
    version: u8,
    ut: usize,
    standard: usize,
    leaps: usize,
    times: usize,
    types: usize,
    chars: usize,
}

impl TzifHeader {
    /// The bytes of the data block that follows, with `time_size` bytes per transition time.
    fn data_len(&self, time_size: usize) -> usize {
        self.times * (time_size + 1)
            + self.types * 6
            + self.chars
            + self.leaps * (time_size + 4)
            + self.standard
            + self.ut
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize, what: &str) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len());
        let Some(end) = end else {
            return Err(format!("TZif file is truncated in {what}"));
        };
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.at..];
        self.at = self.bytes.len();
        rest
    }

    fn header(&mut self) -> Result<TzifHeader, String> {
        let head = self.take(44, "a header")?;
        if &head[..4] != b"TZif" {
            return Err("not a TZif file".to_string());
        }
        let count = |n: usize| {
            let at = 20 + 4 * n;
            let count = u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
            count as usize
        };
        Ok(TzifHeader {
            version: match head[4] {
                0 => 1,
                digit @ b'2'..=b'9' => digit - b'0',
                other => return Err(format!("TZif version byte {other} is unknown")),
            },
            ut: count(0),
            standard: count(1),
            leaps: count(2),
            times: count(3),
            types: count(4),
            chars: count(5),
        })
    }
}

/// A POSIX `TZ` rule: standard time, and optionally the daylight-saving time that replaces it
/// between two dates each year.
struct Rule {
    /// Seconds east of UTC.
    std: i64,
    dst: Option<Dst>,
}

struct Dst {
    /// Seconds east of UTC.
    offset: i64,
    /// When daylight-saving time starts, in local standard time.
    start: Transition,
    /// When it ends, in local daylight-saving time.
    end: Transition,
}

struct Transition {
    date: RuleDate,
    /// Seconds after local midnight; may be negative or beyond 24 hours.
    time: i64,
}

enum RuleDate {
    /// `Jn`: day 1 to 365, February 29 never counted.
    Julian(i64),
    /// `n`: day 0 to 365, February 29 counted.
    ZeroBased(i64),
    /// `Mm.w.d`: weekday `day` (0 is Sunday) of week `week` of `month`, week 5 meaning the last.
    Month { month: i64, week: i64, day: i64 },
}

impl RuleDate {
    /// The date in `year` as days since 1970-01-01.
    fn day_in(&self, year: i64) -> i64 {
        let january_1 = days_from_civil(year, 1, 1);
        match *self {
            RuleDate::Julian(n) => january_1 + n - 1 + i64::from(is_leap(year) && n >= 60),
            RuleDate::ZeroBased(n) => january_1 + n,
            RuleDate::Month { month, week, day } => {
                let first = days_from_civil(year, month, 1);
                // 1970-01-01 was a Thursday, day 4 counting from Sunday.
                let first_weekday = (first + 4).rem_euclid(7);
                let date = first + (day - first_weekday).rem_euclid(7) + (week - 1) * 7;
                let next_month = match month {
                    12 => days_from_civil(year + 1, 1, 1),
                    _ => days_from_civil(year, month + 1, 1),
                };
                if date >= next_month { date - 7 } else { date }
            }
        }
    }
}

impl Rule {
    /// The Unix times of the two changes in `year` with the offset from each on, in order.
    fn changes_in(&self, year: i64) -> Option<[(i64, i64); 2]> {
        let dst = self.dst.as_ref()?;
        let start = dst.start.date.day_in(year) * DAY + dst.start.time - self.std;
        let end = dst.end.date.day_in(year) * DAY + dst.end.time - dst.offset;
        let mut changes = [(start, dst.offset), (end, self.std)];
        changes.sort();
        Some(changes)
    }

    /// The changes in the years `from` to `to` around the year `at` is in, in order.
    fn changes_around(&self, at: i64, from: i64, to: i64) -> Vec<(i64, i64)> {
        let year = year_of((at + self.std).div_euclid(DAY));
        (year + from..=year + to)
            .filter_map(|year| self.changes_in(year))
            .flatten()
            .collect()
    }

    fn offset(&self, at: i64) -> i64 {
        // The year of `at` in standard time may differ from the one the governing change
        // belongs to, so look a year each way.
        self.changes_around(at, -1, 1)
            .into_iter()
            .rev()
            .find(|&(time, _)| time <= at)
            .map_or(self.std, |(_, offset)| offset)
    }

    fn next_transition(&self, at: i64) -> Option<i64> {
        self.changes_around(at, -1, 2)
            .into_iter()
            .map(|(time, _)| time)
            .find(|&time| time > at)
    }

    fn parse(text: &str) -> Result<Rule, String> {
        let mut parser = Parser {
            text: text.as_bytes(),
            at: 0,
        };
        let rule = parser
            .rule()
            .map_err(|e| format!("TZ rule {text:?}: {e}"))?;
        match parser.peek() {
            None => Ok(rule),
            Some(_) => Err(format!(
                "TZ rule {text:?}: unexpected text at byte {}",
                parser.at
            )),
        }
    }
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(format!("expected {:?} at byte {}", byte as char, self.at))
        }
    }

    fn number(&mut self) -> Result<i64, String> {
        let start = self.at;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        std::str::from_utf8(&self.text[start..self.at])
            .ok()
            .filter(|digits| !digits.is_empty() && digits.len() <= 4)
            .and_then(|digits| digits.parse().ok())
            .ok_or_else(|| format!("expected a number at byte {start}"))
    }

    fn name(&mut self) -> Result<(), String> {
        let start = self.at;
        if self.eat(b'<') {
            while self.peek().is_some_and(|b| b != b'>') {
                self.at += 1;
            }
            self.expect(b'>')?;
            if self.at - start > 2 {
                return Ok(());
            }
        } else {
            while self.peek().is_some_and(|b| b.is_ascii_alphabetic()) {
                self.at += 1;
            }
            if self.at - start >= 3 {
                return Ok(());
            }
        }
        Err(format!("expected a zone name at byte {start}"))
    }

    /// `[+-]h[h][:mm[:ss]]` in seconds, as written.
    fn clock(&mut self) -> Result<i64, String> {
        let negative = self.eat(b'-');
        if !negative {
            self.eat(b'+');
        }
        let mut total = self.number()? * 3600;
        for unit in [60, 1] {
            if self.eat(b':') {
                total += self.number()? * unit;
            } else {
                break;
            }
        }
        Ok(if negative { -total } else { total })
    }

    fn transition(&mut self) -> Result<Transition, String> {
        let at = self.at;
        let date = if self.eat(b'M') {
            let month = self.number()?;
            self.expect(b'.')?;
            let week = self.number()?;
            self.expect(b'.')?;
            let day = self.number()?;
            if !(1..=12).contains(&month) || !(1..=5).contains(&week) || !(0..=6).contains(&day) {
                return Err(format!("date out of range at byte {at}"));
            }
            RuleDate::Month { month, week, day }
        } else if self.eat(b'J') {
            let n = self.number()?;
            if !(1..=365).contains(&n) {
                return Err(format!("day out of range at byte {at}"));
            }
            RuleDate::Julian(n)
        } else {
            let n = self.number()?;
            if n > 365 {
                return Err(format!("day out of range at byte {at}"));
            }
            RuleDate::ZeroBased(n)
        };
        let time = if self.eat(b'/') {
            self.clock()?
        } else {
            2 * 3600
        };
        Ok(Transition { date, time })
    }

    fn rule(&mut self) -> Result<Rule, String> {
        self.name()?;
        let std = -self.clock()?;
        if self.peek().is_none() {
            return Ok(Rule { std, dst: None });
        }
        self.name()?;
        let offset = match self.peek() {
            None | Some(b',') => std + 3600,
            Some(_) => -self.clock()?,
        };
        // What the C library uses when the rule gives no dates.
        let (start, end) = if self.eat(b',') {
            let start = self.transition()?;
            self.expect(b',')?;
            (start, self.transition()?)
        } else {
            (
                Transition {
                    date: RuleDate::Month {
                        month: 3,
                        week: 2,
                        day: 0,
                    },
                    time: 2 * 3600,
                },
                Transition {
                    date: RuleDate::Month {
                        month: 11,
                        week: 1,
                        day: 0,
                    },
                    time: 2 * 3600,
                },
            )
        };
        Ok(Rule {
            std,
            dst: Some(Dst { offset, start, end }),
        })
    }
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

/// The year of a day counted from 1970-01-01.
fn year_of(days: i64) -> i64 {
    let shifted = days + 719468;
    let era = shifted.div_euclid(146097);
    let day_of_era = shifted - era * 146097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    year_of_era + era * 400 + i64::from(month_from_march >= 10)
}

fn weekday_index(day: Weekday) -> i64 {
    match day {
        Weekday::Mon => 0,
        Weekday::Tue => 1,
        Weekday::Wed => 2,
        Weekday::Thu => 3,
        Weekday::Fri => 4,
        Weekday::Sat => 5,
        Weekday::Sun => 6,
    }
}

fn seconds(time: TimeOfDay) -> i64 {
    i64::from(time.hour) * 3600 + i64::from(time.minute) * 60
}

/// The local time the span begins on `day` (days since 1970-01-01) and how long it lasts, if it
/// may begin that day.
fn occurrence(span: &Span, day: i64) -> Option<(i64, i64)> {
    // 1970-01-01 was a Thursday.
    let weekday = (day + 3).rem_euclid(7);
    if let Some(days) = &span.days
        && !days.iter().any(|d| weekday_index(*d) == weekday)
    {
        return None;
    }
    let start = seconds(span.start);
    let length = (seconds(span.end) - start).rem_euclid(DAY);
    Some((day * DAY + start, if length == 0 { DAY } else { length }))
}

fn awake_local(spans: &[Span], local: i64) -> bool {
    let today = local.div_euclid(DAY);
    spans.is_empty()
        || spans.iter().any(|span| {
            [today - 1, today]
                .into_iter()
                .filter_map(|day| occurrence(span, day))
                .any(|(start, length)| (start..start + length).contains(&local))
        })
}

/// The earliest start or end of a span occurrence strictly after the local time `local`.
fn next_boundary(spans: &[Span], local: i64) -> Option<i64> {
    let today = local.div_euclid(DAY);
    spans
        .iter()
        .flat_map(|span| (today - 1..=today + 8).filter_map(|day| occurrence(span, day)))
        .flat_map(|(start, length)| [start, start + length])
        .filter(|&boundary| boundary > local)
        .min()
}

/// Whether the Unix time `at` is inside the window; a window with no spans is always awake.
pub fn awake(spans: &[Span], zone: &Zone, at: i64) -> bool {
    awake_local(spans, at + zone.offset(at))
}

/// The first Unix time after `at` at which `awake` differs from its value at `at`; None when it
/// does not change within the next days, as with an empty window or one covering the whole week.
pub fn next_change(spans: &[Span], zone: &Zone, at: i64) -> Option<i64> {
    if spans.is_empty() {
        return None;
    }
    let before = awake(spans, zone, at);
    let limit = at + HORIZON;
    let mut now = at;
    while now < limit {
        // Local time is linear in the Unix time until the offset next changes, so the next
        // candidate is the earlier of the next span boundary and the next offset change.
        let offset = zone.offset(now);
        let boundary = next_boundary(spans, now + offset).map(|local| local - offset);
        now = match (boundary, zone.next_transition(now)) {
            (Some(b), Some(t)) => b.min(t),
            (Some(b), None) => b,
            (None, Some(t)) => t,
            (None, None) => return None,
        };
        if now < limit && awake(spans, zone, now) != before {
            return Some(now);
        }
    }
    None
}
