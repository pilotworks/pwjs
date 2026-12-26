//! `Date`: <https://tc39.es/ecma262/#sec-date-objects>
//!
//! Times are milliseconds since 1970 in UTC, or NaN. Local time uses the time zone of the
//! operating system.

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, NaiveDateTime, Offset, TimeZone};
use pwjs_gc::Gc;

use crate::builtins::{Builtin, Result, arg};
use crate::cells::JsString;
use crate::convert::Hint;
use crate::error::ErrorKind;
use crate::object::{Object, ObjectKind, is_callable};
use crate::property::Attributes;
use crate::value::Value;
use crate::vm::{Proto, Vm};

const MS_PER_DAY: f64 = 86_400_000.0;
const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_MINUTE: f64 = 60_000.0;
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A time split into the parts that the methods read and write.
#[derive(Clone, Copy)]
struct Fields {
    year: f64,
    month: f64,
    day: f64,
    hours: f64,
    minutes: f64,
    seconds: f64,
    ms: f64,
    weekday: usize,
}

impl Fields {
    /// Splits a time that is not NaN.
    fn new(time: f64) -> Self {
        let days = (time / MS_PER_DAY).floor();
        let in_day = time - days * MS_PER_DAY;
        let (year, month, day) = civil_from_days(days as i64);
        Self {
            year: year as f64,
            month: month as f64,
            day: day as f64,
            hours: (in_day / MS_PER_HOUR).floor(),
            minutes: (in_day / MS_PER_MINUTE).floor() % 60.0,
            seconds: (in_day / 1000.0).floor() % 60.0,
            ms: in_day % 1000.0,
            weekday: (days as i64 + 4).rem_euclid(7) as usize,
        }
    }

    fn date(&self) -> f64 {
        make_day(self.year, self.month, self.day)
    }

    fn time(&self) -> f64 {
        make_time(self.hours, self.minutes, self.seconds, self.ms)
    }
}

/// Converts days since 1970 to a year, a month from 0, and a day from 1.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Counts from March, so that leap days come last, in eras of 400 years.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = (shifted + 2) % 12;
    let year = year_of_era + era * 400 + i64::from(month < 2);
    (year, month, day)
}

/// <https://tc39.es/ecma262/#sec-makeday>
pub(crate) fn make_day(year: f64, month: f64, day: f64) -> f64 {
    if !(year.is_finite() && month.is_finite() && day.is_finite()) {
        return f64::NAN;
    }
    let (year, month, day) = (year.trunc(), month.trunc(), day.trunc());
    let year = year + (month / 12.0).floor();
    if year.abs() > 400_000.0 {
        return f64::NAN;
    }
    let month = month.rem_euclid(12.0) as i64;
    let year = year as i64 - i64::from(month < 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = (month + 10) % 12;
    let day_of_year = (153 * shifted + 2) / 5;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    (era * 146_097 + day_of_era - 719_468) as f64 + day - 1.0
}

/// <https://tc39.es/ecma262/#sec-maketime>
fn make_time(hours: f64, minutes: f64, seconds: f64, ms: f64) -> f64 {
    if !(hours.is_finite() && minutes.is_finite() && seconds.is_finite() && ms.is_finite()) {
        return f64::NAN;
    }
    hours.trunc() * MS_PER_HOUR
        + minutes.trunc() * MS_PER_MINUTE
        + seconds.trunc() * 1000.0
        + ms.trunc()
}

fn make_date(day: f64, time: f64) -> f64 {
    let result = day * MS_PER_DAY + time;
    if result.is_finite() { result } else { f64::NAN }
}

/// <https://tc39.es/ecma262/#sec-timeclip>
fn time_clip(time: f64) -> f64 {
    if time.is_finite() && time.abs() <= 8.64e15 {
        time.trunc() + 0.0
    } else {
        f64::NAN
    }
}

/// <https://tc39.es/ecma262/#sec-makefullyear>
fn make_full_year(year: f64) -> f64 {
    let truncated = year.trunc();
    if (0.0..=99.0).contains(&truncated) {
        1900.0 + truncated
    } else {
        truncated
    }
}

/// Moves a time into the range that the time zone data covers, to a year that starts on
/// the same day of the week.
fn representable(time: f64) -> NaiveDateTime {
    let limit = 8.0e15;
    let seconds = (time.clamp(-limit, limit) / 1000.0).floor() as i64;
    let utc = chrono::DateTime::from_timestamp(seconds, 0);
    utc.unwrap_or_default().naive_utc()
}

/// Returns how much local time is ahead of UTC.
fn offset_at_utc(time: f64) -> f64 {
    let offset = Local.offset_from_utc_datetime(&representable(time));
    f64::from(offset.fix().local_minus_utc()) * 1000.0
}

fn to_local(time: f64) -> f64 {
    time + offset_at_utc(time)
}

/// <https://tc39.es/ecma262/#sec-utc-t>
fn from_local(time: f64) -> f64 {
    if !time.is_finite() {
        return f64::NAN;
    }
    let naive = representable(time);
    let offset = match Local.offset_from_local_datetime(&naive) {
        chrono::LocalResult::Single(offset) | chrono::LocalResult::Ambiguous(offset, _) => {
            f64::from(offset.fix().local_minus_utc()) * 1000.0
        }
        // The clock skipped this time, so use the offset from before.
        chrono::LocalResult::None => offset_at_utc(time - offset_at_utc(time) - 3.0 * MS_PER_HOUR),
    };
    time - offset
}

pub(crate) fn now() -> f64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    since_epoch.map_or(0.0, |duration| duration.as_millis() as f64)
}

// Text

fn year_text(year: f64) -> String {
    let sign = if year < 0.0 { "-" } else { "" };
    format!("{sign}{:04}", year.abs())
}

fn date_text(fields: &Fields) -> String {
    let (weekday, month) = (DAYS[fields.weekday], MONTHS[fields.month as usize]);
    let year = year_text(fields.year);
    format!("{weekday} {month} {:02} {year}", fields.day)
}

/// <https://tc39.es/ecma262/#sec-timezoneestring>
fn time_text(time: f64, fields: &Fields) -> String {
    // Old local times are off by seconds as well, which have no place here.
    let offset = (offset_at_utc(time) / MS_PER_MINUTE).trunc();
    let sign = if offset < 0.0 { '-' } else { '+' };
    let (hours, minutes) = ((offset.abs() / 60.0).floor(), offset.abs() % 60.0);
    let Fields {
        hours: h,
        minutes: m,
        seconds: s,
        ..
    } = fields;
    let zone = iana_name();
    format!("{h:02}:{m:02}:{s:02} GMT{sign}{hours:02}{minutes:02} ({zone})")
}

fn iana_name() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "local time".to_owned())
}

pub(crate) fn iso_text(time: f64) -> String {
    let fields = Fields::new(time);
    let year = if (0.0..=9999.0).contains(&fields.year) {
        format!("{:04}", fields.year)
    } else {
        let sign = if fields.year < 0.0 { '-' } else { '+' };
        format!("{sign}{:06}", fields.year.abs())
    };
    format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        fields.month + 1.0,
        fields.day,
        fields.hours,
        fields.minutes,
        fields.seconds,
        fields.ms
    )
}

fn utc_text(time: f64) -> String {
    let fields = Fields::new(time);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[fields.weekday],
        fields.day,
        MONTHS[fields.month as usize],
        year_text(fields.year),
        fields.hours,
        fields.minutes,
        fields.seconds
    )
}

// Parsing

/// <https://tc39.es/ecma262/#sec-date.parse>
fn parse_date(text: &str) -> f64 {
    let text = text.trim();
    let time = parse_iso(text).or_else(|| {
        // An impossible date in the standard format is not one in another format.
        let is_iso = matches!(
            text.as_bytes(),
            [b'0'..=b'9', _, _, _, b'-', _, _, b'-', _, _]
        ) || {
            // Dates with numbers of another length only go with a space.
            let end = text.find(|c: char| !matches!(c, '0'..='9' | '+' | '-'));
            end.is_some_and(|end| end > 0 && text.as_bytes()[end] == b'T')
        };
        if is_iso { None } else { parse_loosely(text) }
    });
    time.map_or(f64::NAN, time_clip)
}

/// Reads parts of a fixed format.
struct Scanner<'a>(&'a [u8]);

impl Scanner<'_> {
    fn eat(&mut self, byte: u8) -> bool {
        let found = self.0.first() == Some(&byte);
        if found {
            self.0 = &self.0[1..];
        }
        found
    }

    /// Reads exactly `count` digits.
    fn digits(&mut self, count: usize) -> Option<f64> {
        let digits = self.0.get(..count)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.0 = &self.0[count..];
        Some(
            digits
                .iter()
                .fold(0.0, |n, d| n * 10.0 + f64::from(d - b'0')),
        )
    }
}

/// <https://tc39.es/ecma262/#sec-date-time-string-format>
fn parse_iso(text: &str) -> Option<f64> {
    let mut s = Scanner(text.as_bytes());
    let year = if s.eat(b'+') {
        s.digits(6)?
    } else if s.eat(b'-') {
        let year = s.digits(6)?;
        // -000000 is not allowed.
        if year == 0.0 {
            return None;
        }
        -year
    } else {
        s.digits(4)?
    };
    let (mut month, mut day) = (1.0, 1.0);
    if s.eat(b'-') {
        month = s.digits(2)?;
        if s.eat(b'-') {
            day = s.digits(2)?;
        }
    }
    let last_day = make_day(year, month, 1.0) - make_day(year, month - 1.0, 1.0);
    if !(1.0..=12.0).contains(&month) || !(1.0..=last_day).contains(&day) {
        return None;
    }
    let date = make_day(year, month - 1.0, day);
    if s.0.is_empty() {
        // Only dates without a time are in UTC.
        return Some(make_date(date, 0.0));
    }
    if !s.eat(b'T') && !s.eat(b't') && !s.eat(b' ') {
        return None;
    }
    let hours = s.digits(2)?;
    if !s.eat(b':') {
        return None;
    }
    let minutes = s.digits(2)?;
    let (mut seconds, mut ms) = (0.0, 0.0);
    if s.eat(b':') {
        seconds = s.digits(2)?;
        if s.eat(b'.') || s.eat(b',') {
            let count = s.0.iter().take_while(|b| b.is_ascii_digit()).count();
            let digits: String = s.0[..count.min(3)].iter().map(|b| char::from(*b)).collect();
            s.digits(count).filter(|_| count > 0)?;
            ms = format!("{digits:0<3}").parse().ok()?;
        }
    }
    let is_midnight = hours == 24.0 && minutes == 0.0 && seconds == 0.0 && ms == 0.0;
    if (hours >= 24.0 && !is_midnight) || minutes >= 60.0 || seconds >= 60.0 {
        return None;
    }
    let time = make_date(date, make_time(hours, minutes, seconds, ms));
    if s.eat(b'Z') || s.eat(b'z') {
        return s.0.is_empty().then_some(time);
    }
    let sign = match s.0.first() {
        None => return Some(from_local(time)),
        Some(b'+') => 1.0,
        Some(b'-') => -1.0,
        Some(_) => return None,
    };
    s.0 = &s.0[1..];
    let hours = s.digits(2)?;
    s.eat(b':');
    let minutes = s.digits(2)?;
    if !s.0.is_empty() || hours >= 24.0 || minutes >= 60.0 {
        return None;
    }
    Some(time - sign * (hours * MS_PER_HOUR + minutes * MS_PER_MINUTE))
}

/// Accepts the formats of `toString` and `toUTCString`, and what other engines accept most
/// often: names of months, numbers with slashes, times with AM or PM, and time zones.
fn parse_loosely(text: &str) -> Option<f64> {
    let mut numbers: Vec<f64> = Vec::new();
    let mut month = None;
    let mut time: Option<[f64; 4]> = None;
    let mut zone: Option<f64> = None;
    let mut afternoon = None;
    let bytes = text.as_bytes();
    let mut index = 0;
    let number_at = |start: usize| {
        let digits = bytes[start..].iter().take_while(|b| b.is_ascii_digit());
        let count = digits.count();
        let value = text[start..start + count].parse::<f64>().ok();
        (value, start + count)
    };
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'(' {
            // Comments, which can nest.
            let mut depth = 0;
            while index < bytes.len() {
                depth += i32::from(bytes[index] == b'(') - i32::from(bytes[index] == b')');
                index += 1;
                if depth == 0 {
                    break;
                }
            }
        } else if byte.is_ascii_digit() {
            let (value, end) = number_at(index);
            let value = value?;
            index = end;
            if bytes.get(index) == Some(&b':') && time.is_none() {
                let mut parts = [value, 0.0, 0.0, 0.0];
                let mut count = 1;
                while count < 3 && bytes.get(index) == Some(&b':') {
                    let (value, end) = number_at(index + 1);
                    parts[count] = value?;
                    index = end;
                    count += 1;
                }
                if count == 3 && bytes.get(index) == Some(&b'.') {
                    let (_, end) = number_at(index + 1);
                    let digits = &text[index + 1..end.min(index + 4)];
                    parts[3] = format!("{digits:0<3}").parse().ok()?;
                    index = end;
                }
                if parts[0] > 24.0 || parts[1] >= 60.0 || parts[2] >= 60.0 {
                    return None;
                }
                time = Some(parts);
            } else {
                numbers.push(value);
            }
        } else if (byte == b'+' || byte == b'-') && time.is_some() {
            let (value, end) = number_at(index + 1);
            let value = value?;
            let digits = end - index - 1;
            index = end;
            let mut minutes = if digits <= 2 {
                value * 60.0
            } else {
                (value / 100.0).floor() * 60.0 + value % 100.0
            };
            if digits <= 2 && bytes.get(index) == Some(&b':') {
                let (value, end) = number_at(index + 1);
                minutes += value?;
                index = end;
            }
            zone = Some(if byte == b'-' { -minutes } else { minutes });
        } else if byte.is_ascii_alphabetic() {
            let letters = bytes[index..]
                .iter()
                .take_while(|b| b.is_ascii_alphabetic());
            let end = index + letters.count();
            let word = text[index..end].to_ascii_lowercase();
            index = end;
            let is_prefix = |name: &&str| word.starts_with(&name.to_ascii_lowercase());
            match word.as_str() {
                "am" => afternoon = Some(false),
                "pm" => afternoon = Some(true),
                "z" | "gmt" | "ut" | "utc" => zone = zone.or(Some(0.0)),
                "t" if !numbers.is_empty() => {}
                "est" => zone = Some(-300.0),
                "edt" | "cdt" => zone = Some(if word == "edt" { -240.0 } else { -300.0 }),
                "cst" | "mdt" => zone = Some(-360.0),
                "mst" | "pdt" => zone = Some(-420.0),
                "pst" => zone = Some(-480.0),
                _ => match MONTHS.iter().position(is_prefix) {
                    Some(found) => month = Some(found as f64),
                    None if DAYS.iter().any(is_prefix) => {}
                    // Words before the first number are ignored.
                    None if numbers.is_empty() && time.is_none() => {}
                    None => return None,
                },
            }
        } else if byte.is_ascii() {
            index += 1;
        } else {
            return None;
        }
    }
    let (year, month, day) = match (month, &numbers[..]) {
        (Some(month), &[a, b]) if a > 31.0 => (a, month, b),
        (Some(month), &[day, year]) => (year, month, day),
        (Some(month), &[day]) => (2001.0, month, day),
        (None, &[year, month, day]) if year > 31.0 => (year, month - 1.0, day),
        (None, &[month, day, year]) => (year, month - 1.0, day),
        (None, &[month, day]) => (2001.0, month - 1.0, day),
        _ => return None,
    };
    if !(0.0..12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return None;
    }
    let year = match year {
        0.0..50.0 => year + 2000.0,
        50.0..100.0 => year + 1900.0,
        _ => year,
    };
    let [mut hours, minutes, seconds, ms] = time.unwrap_or_default();
    if let Some(afternoon) = afternoon {
        if !(1.0..=12.0).contains(&hours) {
            return None;
        }
        hours = hours % 12.0 + if afternoon { 12.0 } else { 0.0 };
    }
    let date = make_day(year, month, day);
    let time = make_date(date, make_time(hours, minutes, seconds, ms));
    Some(match zone {
        Some(minutes) => time - minutes * MS_PER_MINUTE,
        None => from_local(time),
    })
}

/// Returns the local date and time without `Intl`, unless the time is NaN.
#[cfg(not(feature = "intl"))]
pub(crate) fn american_text(time: f64) -> Option<(String, String)> {
    if time.is_nan() {
        return None;
    }
    let fields = Fields::new(to_local(time));
    let half = if fields.hours < 12.0 { "AM" } else { "PM" };
    let hours = (fields.hours + 11.0) % 12.0 + 1.0;
    let (minutes, seconds) = (fields.minutes, fields.seconds);
    Some((
        format!("{}/{}/{}", fields.month + 1.0, fields.day, fields.year),
        format!("{hours}:{minutes:02}:{seconds:02} {half}"),
    ))
}

// Objects

fn this_date(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let object = object.filter(|object| matches!(object.kind, ObjectKind::Date(_)));
    object.ok_or_else(|| vm.throw(ErrorKind::TypeError, "this method needs a Date"))
}

fn cell(date: &Gc<Object>) -> &Cell<f64> {
    match &date.kind {
        ObjectKind::Date(time) => time,
        _ => unreachable!("the caller checked"),
    }
}

fn this_time(vm: &mut Vm, this: Value) -> Result<f64> {
    let date = this_date(vm, this)?;
    Ok(cell(&date).get())
}

type Getter = fn(&Fields) -> f64;

macro_rules! getters {
    ($($name:ident, $local:literal, $utc:literal;)*) => {
        [$(
            ($local, 0, |vm, this, _| get(vm, this, |f| f.$name, true)),
            ($utc, 0, |vm, this, _| get(vm, this, |f| f.$name, false)),
        )*]
    };
}

const GETTERS: [(&str, u32, Builtin); 14] = getters! {
    year, "getFullYear", "getUTCFullYear";
    month, "getMonth", "getUTCMonth";
    day, "getDate", "getUTCDate";
    hours, "getHours", "getUTCHours";
    minutes, "getMinutes", "getUTCMinutes";
    seconds, "getSeconds", "getUTCSeconds";
    ms, "getMilliseconds", "getUTCMilliseconds";
};

/// The parts that a setter changes, starting with its first argument.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Year,
    Month,
    Day,
    Hours,
    Minutes,
    Seconds,
    Ms,
}

macro_rules! setters {
    ($($part:ident, $length:literal, $local:literal, $utc:literal;)*) => {
        [$(
            ($local, $length, |vm, this, args| set(vm, this, args, Part::$part, true)),
            ($utc, $length, |vm, this, args| set(vm, this, args, Part::$part, false)),
        )*]
    };
}

const SETTERS: [(&str, u32, Builtin); 14] = setters! {
    Year, 3, "setFullYear", "setUTCFullYear";
    Month, 2, "setMonth", "setUTCMonth";
    Day, 1, "setDate", "setUTCDate";
    Hours, 4, "setHours", "setUTCHours";
    Minutes, 3, "setMinutes", "setUTCMinutes";
    Seconds, 2, "setSeconds", "setUTCSeconds";
    Ms, 1, "setMilliseconds", "setUTCMilliseconds";
};

const METHODS: [(&str, u32, Builtin); 18] = [
    ("getDay", 0, |vm, this, _| {
        get(vm, this, |f| f.weekday as f64, true)
    }),
    ("getTime", 0, value_of),
    ("getTimezoneOffset", 0, |vm, this, _| {
        let time = this_time(vm, this)?;
        Ok(Value::from_f64(
            -offset_at_utc(time) / MS_PER_MINUTE + time * 0.0,
        ))
    }),
    ("getUTCDay", 0, |vm, this, _| {
        get(vm, this, |f| f.weekday as f64, false)
    }),
    ("getYear", 0, |vm, this, _| {
        get(vm, this, |f| f.year - 1900.0, true)
    }),
    ("setTime", 1, |vm, this, args| {
        let date = this_date(vm, this)?;
        let time = time_clip(vm.to_number(arg(args, 0))?);
        cell(&date).set(time);
        Ok(Value::from_f64(time))
    }),
    ("setYear", 1, set_year),
    ("toDateString", 0, |vm, this, _| {
        text(vm, this, |time| date_text(&Fields::new(to_local(time))))
    }),
    ("toISOString", 0, to_iso_string),
    ("toJSON", 1, to_json),
    ("toLocaleDateString", 0, |vm, this, args| {
        let time = this_time(vm, this)?;
        crate::intl::date_text(vm, time, args, crate::intl::Kind::Date)
    }),
    ("toLocaleString", 0, |vm, this, args| {
        let time = this_time(vm, this)?;
        crate::intl::date_text(vm, time, args, crate::intl::Kind::All)
    }),
    ("toLocaleTimeString", 0, |vm, this, args| {
        let time = this_time(vm, this)?;
        crate::intl::date_text(vm, time, args, crate::intl::Kind::Time)
    }),
    ("toString", 0, |vm, this, _| text(vm, this, full_text)),
    ("toTemporalInstant", 0, |vm, this, _| {
        let time = this_time(vm, this)?;
        vm.instant_from_ms(time)
    }),
    ("toTimeString", 0, |vm, this, _| {
        text(vm, this, |time| {
            time_text(time, &Fields::new(to_local(time)))
        })
    }),
    ("toUTCString", 0, |vm, this, _| text(vm, this, utc_text)),
    ("valueOf", 0, value_of),
];

impl Vm {
    pub(crate) fn install_date(&mut self) {
        let prototype = self.proto(Proto::Date);
        self.define_methods(prototype, &GETTERS);
        self.define_methods(prototype, &SETTERS);
        self.define_methods(prototype, &METHODS);
        // The same function under its old name.
        let key = self.key_from_str("toUTCString");
        let method = self.own_property(prototype, key).expect("just defined");
        let key = self.key_from_str("toGMTString");
        self.define(prototype, key, method.value, Attributes::HIDDEN);
        let key = self.symbols.to_primitive;
        let name = "[Symbol.toPrimitive]";
        self.define_method(
            prototype,
            key,
            name,
            1,
            to_primitive,
            Attributes::CONFIGURABLE,
        );

        let class = self.define_class("Date", 7, Box::new(constructor), prototype);
        let methods: [(&str, u32, Builtin); 3] = [
            ("UTC", 7, |vm, _, args| {
                let time = time_from_parts(vm, args)?;
                Ok(Value::from_f64(time_clip(time)))
            }),
            ("now", 0, |_, _, _| Ok(Value::from_f64(now()))),
            ("parse", 1, |vm, _, args| {
                let text = vm.to_js_string(arg(args, 0))?;
                Ok(Value::from_f64(parse_date(&text.to_string_lossy())))
            }),
        ];
        self.define_methods(class, &methods);
    }
}

fn full_text(time: f64) -> String {
    let fields = Fields::new(to_local(time));
    format!("{} {}", date_text(&fields), time_text(time, &fields))
}

/// Converts the arguments of the constructor or `Date.UTC`.
fn time_from_parts(vm: &mut Vm, args: &[Value]) -> Result<f64> {
    let mut parts = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (part, value) in parts.iter_mut().zip(args) {
        *part = vm.to_number(*value)?;
    }
    let [year, month, day, hours, minutes, seconds, ms] = parts;
    let day = make_day(make_full_year(year), month, day);
    Ok(make_date(day, make_time(hours, minutes, seconds, ms)))
}

/// <https://tc39.es/ecma262/#sec-date>
fn constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    if !this.is_empty() {
        return Ok(vm.new_string_from(&full_text(now())));
    }
    let new_target = vm.take_new_target(this);
    let time = match args {
        [] => now(),
        [value] => {
            let object = value.downcast::<Object>();
            match object.as_ref().map(|object| &object.kind) {
                Some(ObjectKind::Date(time)) => time.get(),
                _ => {
                    let value = vm.to_primitive(*value, Hint::Default)?;
                    match value.downcast::<JsString>() {
                        Some(text) => parse_date(&text.to_string_lossy()),
                        None => time_clip(vm.to_number(value)?),
                    }
                }
            }
        }
        _ => time_clip(from_local(time_from_parts(vm, args)?)),
    };
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::Date))?;
    let structure = vm.root_structure(Some(prototype));
    let date = Object::new(structure, ObjectKind::Date(Cell::new(time)));
    Ok(Value::from_cell(vm.alloc(date)))
}

fn get(vm: &mut Vm, this: Value, getter: Getter, local: bool) -> Result {
    let time = this_time(vm, this)?;
    if time.is_nan() {
        return Ok(Value::from_f64(time));
    }
    let time = if local { to_local(time) } else { time };
    Ok(Value::from_f64(getter(&Fields::new(time))))
}

/// All setters: <https://tc39.es/ecma262/#sec-date.prototype.setdate>
fn set(vm: &mut Vm, this: Value, args: &[Value], first: Part, local: bool) -> Result {
    let date = this_date(vm, this)?;
    let mut time = cell(&date).get();
    let count = match first {
        Part::Year => 3,
        Part::Month => 2,
        Part::Day | Part::Ms => 1,
        Part::Hours => 4,
        Part::Minutes => 3,
        Part::Seconds => 2,
    };
    // Converts everything even if the date is invalid.
    let mut new = [None; 4];
    for (new, value) in new.iter_mut().zip(args).take(count) {
        *new = Some(vm.to_number(*value)?);
    }
    let first_value = new[0].unwrap_or(f64::NAN);
    if time.is_nan() {
        if first != Part::Year {
            return Ok(Value::from_f64(time));
        }
        time = 0.0;
    } else if local {
        time = to_local(time);
    }
    let mut fields = Fields::new(time);
    let in_day = fields.time();
    let mut parts = [
        &mut fields.year,
        &mut fields.month,
        &mut fields.day,
        &mut fields.hours,
        &mut fields.minutes,
        &mut fields.seconds,
        &mut fields.ms,
    ];
    let start = first as usize;
    *parts[start] = first_value;
    for (part, new) in parts[start..].iter_mut().zip(new).skip(1) {
        if let Some(new) = new {
            **part = new;
        }
    }
    let changes_date = first < Part::Hours;
    let new_time = if changes_date {
        make_date(fields.date(), in_day)
    } else {
        make_date(fields.date(), fields.time())
    };
    let new_time = if local {
        from_local(new_time)
    } else {
        new_time
    };
    let new_time = time_clip(new_time);
    cell(&date).set(new_time);
    Ok(Value::from_f64(new_time))
}

/// <https://tc39.es/ecma262/#sec-date.prototype.setyear>
fn set_year(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let date = this_date(vm, this)?;
    let time = cell(&date).get();
    let year = vm.to_number(arg(args, 0))?;
    let time = if time.is_nan() { 0.0 } else { to_local(time) };
    let fields = Fields::new(time);
    let day = make_day(make_full_year(year), fields.month, fields.day);
    let time = time_clip(from_local(make_date(day, fields.time())));
    cell(&date).set(time);
    Ok(Value::from_f64(time))
}

fn value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    this_time(vm, this).map(Value::from_f64)
}

fn text(vm: &mut Vm, this: Value, format: impl Fn(f64) -> String) -> Result {
    let time = this_time(vm, this)?;
    if time.is_nan() {
        return Ok(vm.new_string_from("Invalid Date"));
    }
    Ok(vm.new_string_from(&format(time)))
}

fn to_iso_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let time = this_time(vm, this)?;
    if time.is_nan() {
        return Err(vm.throw(ErrorKind::RangeError, "the date is invalid"));
    }
    Ok(vm.new_string_from(&iso_text(time)))
}

/// <https://tc39.es/ecma262/#sec-date.prototype.tojson>
fn to_json(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = Value::from_cell(vm.to_object(this)?);
    let value = vm.to_primitive(object, Hint::Number)?;
    if value.as_f64().is_some_and(|n| !n.is_finite()) {
        return Ok(Value::NULL);
    }
    let key = vm.key_from_str("toISOString");
    let method = vm.get_value(object, key)?;
    if !is_callable(method) {
        return Err(vm.throw_not_callable(method));
    }
    vm.call(method, object, &[])
}

/// <https://tc39.es/ecma262/#sec-date.prototype-%symbol.toprimitive%>
fn to_primitive(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let Some(object) = this.downcast::<Object>() else {
        return Err(vm.throw(ErrorKind::TypeError, "this method needs an object"));
    };
    let hint = arg(args, 0)
        .downcast::<JsString>()
        .map(|hint| hint.to_string_lossy());
    let hint = match hint.as_deref() {
        Some("string" | "default") => Hint::String,
        Some("number") => Hint::Number,
        _ => return Err(vm.throw(ErrorKind::TypeError, "invalid hint")),
    };
    vm.ordinary_to_primitive(object, hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_dates() {
        for (days, date) in [
            (0, (1970, 0, 1)),
            (-1, (1969, 11, 31)),
            (59, (1970, 2, 1)),
            (11_016, (2000, 1, 29)),
            (-719_528, (0, 0, 1)),
            (100_000_000, (275_760, 8, 13)),
            (-100_000_000, (-271_821, 3, 20)),
        ] {
            assert_eq!(civil_from_days(days), date);
            let (year, month, day) = date;
            assert_eq!(make_day(year as f64, month as f64, day as f64), days as f64);
        }
        assert_eq!(make_day(2020.0, 14.0, 0.0), make_day(2021.0, 1.0, 28.0));
    }

    #[test]
    fn parsing() {
        for (text, expected) in [
            ("1970-01-01", Some(0.0)),
            ("2020-02-29T12:30:15.5Z", Some(1_582_979_415_500.0)),
            (
                "+002020-02-29T12:30:15.500+01:00",
                Some(1_582_975_815_500.0),
            ),
            ("Thu, 01 Jan 1970 00:00:01 GMT", Some(1000.0)),
            ("Thu Jan 01 1970 07:00:00 GMT+0700 (somewhere)", Some(0.0)),
            ("1/2/1970 1:00 PM UTC", Some(133_200_000.0)),
            ("2019-02-29", None),
            ("-000000-01-01T00:00Z", None),
            ("nonsense", None),
        ] {
            let time = parse_date(text);
            assert_eq!(Some(time).filter(|time| !time.is_nan()), expected, "{text}");
        }
    }
}
