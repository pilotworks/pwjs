//! `Intl.DateTimeFormat`: <https://tc39.es/ecma402/#datetimeformat-objects>
//!
//! ICU4X only offers a few combinations of fields and lengths. This takes the pattern for the
//! closest one, changes the width of each field to what the options say, and formats with
//! that.

use icu::calendar::types::RataDie;
use icu::calendar::{AnyCalendarKind, Date, Iso, cal};
use icu::datetime::DateTimeFormatter;
use icu::datetime::fieldsets::builder::{DateFields, FieldSetBuilder};
use icu::datetime::fieldsets::enums::CompositeFieldSet;
use icu::datetime::options::{Length, SubsecondDigits, TimePrecision, YearStyle};
use icu::datetime::pattern::{DateTimePattern, FixedCalendarDateTimeNames};
use icu::locale::Locale;
use icu::time::zone::models::AtTime;
use icu::time::zone::{TimeZone, TimeZoneInfo, UtcOffset};
use icu::time::{DateTime, Time, ZonedDateTime};
use pwjs_gc::Gc;
use writeable::TryWriteable;

use super::locale::{CALENDARS, Keyword, canonical_locales, resolve_locale};
use super::number::{Digits, Number, NumberFormat};
use super::number::{default_numbering_system, numbering_system_is_known};
use super::{Class, Collector, Members, Piece, Pieces, bool_option, choice, coerce_options};
use super::{Properties, range_array, type_option, unwrapped};
use super::{kept_function, number_option, read_locale_matcher, text_option, this_object};
use crate::builtins::{Result, arg};
use crate::object::{Object, ObjectKind};
use crate::options::*;
use crate::temporal::Temporal;
use crate::value::Value;
use crate::vm::Vm;

/// The digits of months and days in dates that only have numbers, from CLDR: for year, month
/// and day, for month and day, and for year and month. What is not listed has one digit, or
/// what the parent locale has.
const DIGITS: &str = include_str!("dates.txt");

/// What `ToDateTimeOptions` had to ask for, and what it adds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `new Intl.DateTimeFormat`
    Any,
    /// `toLocaleString`
    All,
    /// `toLocaleDateString`
    Date,
    /// `toLocaleTimeString`
    Time,
}

/// The fields to show, with their widths.
#[derive(Clone, Default)]
struct Fields {
    weekday: Option<&'static str>,
    era: Option<&'static str>,
    year: Option<&'static str>,
    month: Option<&'static str>,
    day: Option<&'static str>,
    day_period: Option<&'static str>,
    hour: Option<&'static str>,
    minute: Option<&'static str>,
    second: Option<&'static str>,
    fraction: Option<u8>,
    zone: Option<&'static str>,
}

impl Fields {
    fn has_date(&self) -> bool {
        self.weekday.is_some() || self.year.is_some() || self.month.is_some() || self.day.is_some()
    }

    fn has_time(&self) -> bool {
        self.day_period.is_some()
            || self.hour.is_some()
            || self.minute.is_some()
            || self.second.is_some()
            || self.fraction.is_some()
    }

    fn add_date(&mut self) {
        (self.year, self.month, self.day) = (NUMERIC, NUMERIC, NUMERIC);
    }

    fn add_time(&mut self) {
        (self.hour, self.minute, self.second) = (NUMERIC, NUMERIC, NUMERIC);
    }
}

const NUMERIC: Option<&str> = Some("numeric");

pub(super) struct DateTimeFormat {
    locale: String,
    data: Locale,
    calendar: String,
    numbering_system: String,
    zone: temporal::TimeZone,
    /// For the patterns with hours.
    hour_cycle: &'static str,
    /// What the script asked for.
    fields: Fields,
    /// Whether `fields` came from the options, and not from the defaults.
    is_explicit: bool,
    date_style: Option<&'static str>,
    time_style: Option<&'static str>,
    pattern: Vec<Token>,
}

impl DateTimeFormat {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        Self::with(vm, arg(args, 0), arg(args, 1), Kind::Any, None)
    }

    /// `zone` is that of a `ZonedDateTime`, which options must not change.
    /// <https://tc39.es/ecma402/#sec-createdatetimeformat>
    fn with(
        vm: &mut Vm,
        locales: Value,
        options: Value,
        kind: Kind,
        zone: Option<temporal::TimeZone>,
    ) -> Result<Self> {
        let requested = canonical_locales(vm, locales)?;
        let options = coerce_options(vm, options)?;
        read_locale_matcher(vm, options)?;
        let calendar = type_option(vm, options, "calendar")?;
        let system = type_option(vm, options, "numberingSystem")?;
        let hour12 = bool_option(vm, options, "hour12")?;
        let cycles = ["h11", "h12", "h23", "h24"];
        let mut cycle = choice(vm, options, "hourCycle", &cycles)?;
        if hour12.is_some() {
            cycle = None;
        }
        let has_calendar = |name: &str| CALENDARS.contains(&name);
        let is_cycle = |name: &str| cycles.contains(&name);
        let mut keywords = [
            Keyword::new("ca", calendar, &has_calendar),
            Keyword::new("nu", system, &numbering_system_is_known),
            Keyword::new("hc", cycle.map(str::to_owned), &is_cycle),
        ];
        let mut resolved = resolve_locale(&requested, &mut keywords);
        let [calendar, system, asked_cycle] = keywords.map(|keyword| keyword.value);
        let calendar = calendar.unwrap_or_else(|| default_calendar(&resolved.data));
        let own_cycle = super::hour_cycle(&resolved.data);
        let hour_cycle = match hour12 {
            Some(true) if own_cycle == "h11" || resolved.name.starts_with("ja") => "h11",
            Some(true) => "h12",
            Some(false) => "h23",
            None => {
                let find = |asked: String| cycles.into_iter().find(|cycle| *cycle == asked);
                asked_cycle.and_then(find).unwrap_or(own_cycle)
            }
        };
        if hour12.is_some() {
            for cycle in cycles {
                resolved.name = resolved.name.replace(&format!("-hc-{cycle}"), "");
            }
            resolved.name = resolved.name.trim_end_matches("-u").to_owned();
        }
        // ICU4X does not know `h24`, see `Self::format`.
        let known = if hour_cycle == "h24" {
            "h23"
        } else {
            hour_cycle
        };
        for (name, value) in [("ca", calendar.as_str()), ("hc", known)] {
            super::locale::set_keyword(&mut resolved.data, name, value);
        }

        let zone_name = text_option_or(vm, options, "timeZone", zone.is_some())?;
        let zone = match (zone, zone_name) {
            (Some(zone), _) => zone,
            (None, Some(name)) => parse_zone(vm, &name)?,
            (None, None) => {
                let zone = temporal::Temporal::local_now().time_zone();
                zone.unwrap_or_else(|_| temporal::TimeZone::utc())
            }
        };

        let texts = ["narrow", "short", "long"];
        let numbers = ["2-digit", "numeric"];
        let months = ["2-digit", "numeric", "narrow", "short", "long"];
        let zones = [
            "short",
            "long",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ];
        let mut fields = Fields {
            weekday: choice(vm, options, "weekday", &texts)?,
            era: choice(vm, options, "era", &texts)?,
            year: choice(vm, options, "year", &numbers)?,
            month: choice(vm, options, "month", &months)?,
            day: choice(vm, options, "day", &numbers)?,
            day_period: choice(vm, options, "dayPeriod", &texts)?,
            hour: choice(vm, options, "hour", &numbers)?,
            minute: choice(vm, options, "minute", &numbers)?,
            second: choice(vm, options, "second", &numbers)?,
            fraction: number_option(vm, options, "fractionalSecondDigits", 1.0, 3.0)?
                .map(|digits| digits as u8),
            zone: choice(vm, options, "timeZoneName", &zones)?,
        };
        choice(vm, options, "formatMatcher", &["basic", "best fit"])?;
        let styles = ["full", "long", "medium", "short"];
        let date_style = choice(vm, options, "dateStyle", &styles)?;
        let time_style = choice(vm, options, "timeStyle", &styles)?;
        let is_any_set = fields.has_date() || fields.has_time();
        if date_style.is_some() || time_style.is_some() {
            if is_any_set || fields.era.is_some() || fields.zone.is_some() {
                let message = "`dateStyle` and `timeStyle` do not work with options for fields";
                return type_error(vm, message);
            }
            if (kind == Kind::Date && time_style.is_some())
                || (kind == Kind::Time && date_style.is_some())
            {
                return type_error(vm, "this method only formats a date or a time");
            }
        } else {
            let needs_defaults = match kind {
                Kind::Any | Kind::All => !is_any_set,
                Kind::Date => !fields.has_date(),
                Kind::Time => !fields.has_time(),
            };
            if needs_defaults {
                if kind != Kind::Time {
                    fields.add_date();
                }
                if matches!(kind, Kind::All | Kind::Time) {
                    fields.add_time();
                }
            }
        }
        let mut result = Self {
            numbering_system: system.unwrap_or_else(|| default_numbering_system(&resolved.data)),
            locale: resolved.name,
            data: resolved.data,
            calendar,
            zone,
            hour_cycle,
            fields,
            is_explicit: is_any_set,
            date_style,
            time_style,
            pattern: Vec::new(),
        };
        result.pattern = match (date_style, time_style) {
            (None, None) => result.pattern_for(&result.fields),
            styles => result.pattern_for_styles(styles),
        };
        Ok(result)
    }

    // Patterns

    /// Returns the pattern of ICU4X for some fields.
    fn base_pattern(
        &self,
        date: Option<DateFields>,
        time: Option<TimePrecision>,
        length: Length,
        year_style: Option<YearStyle>,
    ) -> Vec<Token> {
        let mut builder = FieldSetBuilder::new();
        builder.length = Some(length);
        builder.date_fields = date;
        builder.time_precision = time;
        builder.year_style = year_style;
        let fields = builder.build_composite().expect("the combination is valid");
        let formatter =
            DateTimeFormatter::<CompositeFieldSet>::try_new((&self.data).into(), fields);
        let formatter = formatter.expect("there is data for every locale");
        let pattern = formatter.format(&example()).pattern().to_string();
        parse_pattern(&pattern)
    }

    fn pattern_for_styles(
        &self,
        (date, time): (Option<&'static str>, Option<&'static str>),
    ) -> Vec<Token> {
        let (fields, length) = match date {
            Some("full") => (Some(DateFields::YMDE), Length::Long),
            Some("long") => (Some(DateFields::YMD), Length::Long),
            Some("medium") => (Some(DateFields::YMD), Length::Medium),
            Some(_) => (Some(DateFields::YMD), Length::Short),
            None => (None, Length::Medium),
        };
        let precision = time.map(|style| match style {
            "short" => TimePrecision::Minute,
            _ => TimePrecision::Second,
        });
        let mut tokens = self.base_pattern(fields, precision, length, None);
        if let Some(style @ ("full" | "long")) = time {
            tokens.push(Token::Text(" ".to_owned()));
            tokens.push(Token::Field('z', if style == "full" { 4 } else { 1 }));
        }
        tokens
    }

    /// <https://tc39.es/ecma402/#sec-basicformatmatcher>
    fn pattern_for(&self, fields: &Fields) -> Vec<Token> {
        let has = |field: Option<&str>| field.is_some();
        let mut appends_weekday = false;
        let date = match (
            has(fields.year),
            has(fields.month),
            has(fields.day),
            has(fields.weekday),
        ) {
            (true, true, true, true) => Some(DateFields::YMDE),
            (true, true, true, false) => Some(DateFields::YMD),
            (false, true, true, true) => Some(DateFields::MDE),
            (false, true, true, false) => Some(DateFields::MD),
            (true, true, false, weekday) => {
                appends_weekday = weekday;
                Some(DateFields::YM)
            }
            (true, false, _, weekday) => {
                appends_weekday = weekday;
                Some(DateFields::Y)
            }
            (false, true, false, weekday) => {
                appends_weekday = weekday;
                Some(DateFields::M)
            }
            (false, false, true, true) => Some(DateFields::DE),
            (false, false, true, false) => Some(DateFields::D),
            (false, false, false, true) => Some(DateFields::E),
            (false, false, false, false) => None,
        };
        let precision = match (has(fields.hour), has(fields.minute), has(fields.second)) {
            _ if fields.fraction.is_some() && fields.second.is_some() => {
                Some(TimePrecision::Subsecond(match fields.fraction {
                    Some(1) => SubsecondDigits::S1,
                    Some(2) => SubsecondDigits::S2,
                    _ => SubsecondDigits::S3,
                }))
            }
            (_, _, true) => Some(TimePrecision::Second),
            (_, true, false) => Some(TimePrecision::Minute),
            (true, false, false) => Some(TimePrecision::Hour),
            (false, false, false) => None,
        };
        let is_text = matches!(fields.month, Some("narrow" | "short" | "long"));
        let is_date_text = is_text || (fields.month.is_none() && fields.weekday == Some("long"));
        let length = if is_date_text {
            Length::Long
        } else {
            Length::Short
        };
        let year_style = fields.year.map(|_| match fields.era {
            Some(_) => YearStyle::WithEra,
            None => YearStyle::Full,
        });
        let mut tokens = Vec::new();
        let precision = precision.filter(|_| has(fields.hour));
        if date.is_some() || precision.is_some() {
            // Long dates have a word before the time, which only belongs to full months.
            let glue = if fields.month == Some("long") {
                length
            } else {
                Length::Medium
            };
            let date = date.map(|date| {
                let pattern = |length| self.base_pattern(Some(date), None, length, year_style);
                let has_name = |tokens: &Vec<Token>| {
                    let is_name = |token: &Token| matches!(token, Token::Field('M' | 'L', 3..));
                    tokens.iter().any(is_name)
                };
                // Some languages only have numbers in dates of medium length.
                let medium = matches!(fields.month, Some("short" | "narrow"));
                let medium = medium.then(|| pattern(Length::Medium)).filter(has_name);
                medium.unwrap_or_else(|| pattern(length))
            });
            let time = precision.map(|time| self.base_pattern(None, Some(time), length, None));
            tokens = match (date, time) {
                (Some(date), Some(time)) => self.glue(date, time, glue),
                (date, time) => date.or(time).unwrap_or_default(),
            };
        }
        if appends_weekday {
            tokens.insert(0, Token::Text(" ".to_owned()));
            tokens.insert(0, Token::Field('E', 3));
        }
        if fields.year.is_none() && fields.era.is_some() {
            if !tokens.is_empty() {
                tokens.push(Token::Text(" ".to_owned()));
            }
            tokens.push(Token::Field('G', 1));
        }
        if !has(fields.hour) {
            self.add_small_fields(&mut tokens, fields);
        }
        self.set_widths(&mut tokens, fields);
        self.set_day_period(&mut tokens, fields);
        if let Some(style) = fields.zone {
            if !tokens.is_empty() {
                let separator = if fields.has_time() { " " } else { ", " };
                tokens.push(Token::Text(separator.to_owned()));
            }
            tokens.push(match style {
                "short" => Token::Field('z', 1),
                "long" => Token::Field('z', 4),
                "shortOffset" => Token::Field('O', 1),
                "longOffset" => Token::Field('O', 4),
                "shortGeneric" => Token::Field('v', 1),
                _ => Token::Field('v', 4),
            });
        }
        tokens
    }

    /// Puts a date and a time together as the locale does.
    fn glue(&self, date: Vec<Token>, time: Vec<Token>, length: Length) -> Vec<Token> {
        let both = Some(DateFields::YMD);
        let pattern = self.base_pattern(both, Some(TimePrecision::Minute), length, None);
        let is_time =
            |token: &Token| matches!(token, Token::Field('h' | 'H' | 'K' | 'k' | 'm' | 'a', _));
        let is_date = |token: &Token| matches!(token, Token::Field(..)) && !is_time(token);
        let first_time = pattern.iter().position(is_time).unwrap_or(0);
        let last_time = pattern.iter().rposition(is_time).unwrap_or(0);
        let first_date = pattern.iter().position(is_date).unwrap_or(0);
        let last_date = pattern.iter().rposition(is_date).unwrap_or(0);
        // A mark after the date is part of the date, so this only takes the text of the pattern
        // for the date and time that is not there without the time.
        let alone = self.base_pattern(both, None, length, None);
        let ending = |tokens: &[Token]| match tokens.last() {
            Some(Token::Text(text)) => text.clone(),
            _ => String::new(),
        };
        if last_date < first_time {
            let mut between = match pattern.get(last_date + 1) {
                Some(Token::Text(text)) if last_date + 1 < first_time => text.clone(),
                _ => " ".to_owned(),
            };
            if let Some(rest) = between.strip_prefix(&ending(&alone)) {
                between = rest.to_owned();
            }
            return [date, vec![Token::Text(between)], time].concat();
        }
        let between = match pattern.get(last_time + 1) {
            Some(Token::Text(text)) if last_time + 1 < first_date => text.clone(),
            _ => " ".to_owned(),
        };
        [time, vec![Token::Text(between)], date].concat()
    }

    /// Adds minutes and seconds without an hour.
    fn add_small_fields(&self, tokens: &mut Vec<Token>, fields: &Fields) {
        let mut time = Vec::new();
        let is_pair = fields.minute.is_some() && fields.second.is_some();
        let width = if is_pair { 2 } else { 1 };
        if fields.minute.is_some() {
            time.push(Token::Field('m', width));
        }
        if fields.second.is_some() {
            if is_pair {
                time.push(Token::Text(":".to_owned()));
            }
            time.push(Token::Field('s', width));
        }
        if let Some(digits) = fields.fraction {
            if fields.second.is_some() {
                // The separator is in the pattern for the whole time.
                let precision = TimePrecision::Subsecond(SubsecondDigits::S1);
                let whole = self.base_pattern(None, Some(precision), Length::Short, None);
                let index = whole
                    .iter()
                    .position(|token| matches!(token, Token::Field('S', _)));
                let separator = index.and_then(|index| whole.get(index.checked_sub(1)?));
                let separator = match separator {
                    Some(Token::Text(text)) => text.clone(),
                    _ => ".".to_owned(),
                };
                time.push(Token::Text(separator));
            }
            time.push(Token::Field('S', digits));
        }
        if !time.is_empty() && !tokens.is_empty() {
            tokens.push(Token::Text(", ".to_owned()));
        }
        tokens.extend(time);
    }

    /// Changes the widths to what the options say.
    fn set_widths(&self, tokens: &mut [Token], fields: &Fields) {
        let text_width = |style| match style {
            "long" => 4,
            "narrow" => 5,
            _ => 3,
        };
        let numbers = self.number_widths(fields);
        for token in tokens {
            let Token::Field(symbol, width) = token else {
                continue;
            };
            let style = match symbol {
                'E' | 'c' => fields.weekday,
                'G' => fields.era,
                'y' => fields.year,
                'M' | 'L' => fields.month,
                'd' => fields.day,
                'h' | 'H' | 'K' | 'k' => fields.hour,
                'm' => fields.minute,
                's' => fields.second,
                _ => None,
            };
            let Some(style) = style else {
                continue;
            };
            match symbol {
                'E' | 'c' | 'G' => *width = text_width(style),
                'M' | 'L' if matches!(style, "long" | "short" | "narrow") => {
                    // Some languages write months as numbers with a word after them.
                    if *width >= 3 {
                        *width = text_width(style);
                    }
                }
                _ if style == "2-digit" => *width = 2,
                'y' => *width = 1,
                'M' | 'L' if *width < 3 => *width = numbers.0,
                'd' if !matches!(fields.month, Some("long" | "short" | "narrow")) => {
                    *width = numbers.1;
                }
                _ => {}
            }
        }
    }

    /// Returns how many digits numeric months and days have.
    fn number_widths(&self, fields: &Fields) -> (u8, u8) {
        let mut name = self.data.id.to_string();
        let widths = loop {
            let line = DIGITS.lines().find_map(|line| {
                let (widths, names) = line.split_once(' ')?;
                names
                    .split(' ')
                    .any(|other| other == name)
                    .then_some(widths)
            });
            if let Some(widths) = line {
                break widths.as_bytes();
            }
            match name.rfind('-') {
                Some(end) => name.truncate(end),
                None => break b"11111",
            }
        };
        let digit = |index: usize| widths[index] - b'0';
        match (fields.year.is_some(), fields.day.is_some()) {
            _ if fields.month.is_none() => (1, 1),
            (true, true) => (digit(0), digit(1)),
            (false, true) => (digit(2), digit(3)),
            (true, false) => (digit(4), 1),
            (false, false) => (1, 1),
        }
    }

    /// Shows a part of the day such as `in the morning`.
    fn set_day_period(&self, tokens: &mut Vec<Token>, fields: &Fields) {
        let Some(style) = fields.day_period else {
            return;
        };
        let width = match style {
            "long" => 4,
            "narrow" => 5,
            _ => 1,
        };
        // The locale may have no names for more than two parts of the day.
        let own = Token::Field('a', width);
        match tokens
            .iter_mut()
            .find(|token| matches!(token, Token::Field('a', _)))
        {
            Some(token) => *token = own,
            // Hours that count to 24 do not need it.
            None if fields.hour.is_some() => {}
            None => {
                if !tokens.is_empty() {
                    tokens.push(Token::Text(" ".to_owned()));
                }
                tokens.push(own);
            }
        }
    }

    // Values

    /// Returns the pattern and the local time for a value.
    /// <https://tc39.es/ecma402/#sec-handledatetimevalue>
    fn handle(&self, vm: &mut Vm, value: &Input) -> Result<Moment> {
        let moment = |day, time, pattern| Moment {
            day,
            time,
            offset: 0,
            zone: None,
            pattern,
            day_period: self.fields.day_period,
        };
        let value = match value {
            Input::Time(time) => {
                let nanoseconds = (*time as i128) * 1_000_000;
                return self.at(vm, nanoseconds, self.pattern.clone());
            }
            Input::Temporal(value) => value,
        };
        let noon = temporal::PlainTime::try_new(12, 0, 0, 0, 0, 0).expect("that is noon");
        let result = match value {
            Local::Instant(nanoseconds) => {
                let pattern = self.pattern_for_type(vm, Shown::Instant)?;
                return self.at(vm, *nanoseconds, pattern);
            }
            Local::Date(date) => {
                self.check_calendar(vm, date.calendar(), false)?;
                let pattern = self.pattern_for_type(vm, Shown::Date)?;
                moment(iso_day(date), noon, pattern)
            }
            Local::DateTime(value) => {
                self.check_calendar(vm, value.calendar(), false)?;
                let pattern = self.pattern_for_type(vm, Shown::DateTime)?;
                moment(
                    iso_day(&value.to_plain_date()),
                    value.to_plain_time(),
                    pattern,
                )
            }
            Local::YearMonth(value) => {
                self.check_calendar(vm, value.calendar(), true)?;
                let pattern = self.pattern_for_type(vm, Shown::YearMonth)?;
                moment(day_in(&value.to_ixdtf_string(ALWAYS)), noon, pattern)
            }
            Local::MonthDay(value) => {
                self.check_calendar(vm, value.calendar(), true)?;
                let pattern = self.pattern_for_type(vm, Shown::MonthDay)?;
                moment(day_in(&value.to_ixdtf_string(ALWAYS)), noon, pattern)
            }
            Local::Zoned => {
                let message = "use `toLocaleString` to format a `ZonedDateTime`";
                return type_error(vm, message);
            }
            Local::Time(time) => {
                let pattern = self.pattern_for_type(vm, Shown::Time)?;
                moment((1970, 1, 1), *time, pattern)
            }
        };
        Ok(result)
    }

    fn check_calendar(
        &self,
        vm: &mut Vm,
        calendar: &temporal::Calendar,
        is_strict: bool,
    ) -> Result<()> {
        let name = calendar.identifier();
        if name == self.calendar || (!is_strict && name == "iso8601") {
            return Ok(());
        }
        let message = format!("the calendar `{name}` is not that of the format");
        range_error(vm, message)
    }

    /// Returns the pattern with only the fields that a type has.
    fn pattern_for_type(&self, vm: &mut Vm, shown: Shown) -> Result<Vec<Token>> {
        let (has_date, has_time) = (shown.has_date(), shown.has_time());
        let nothing = "the format has no field that this type has";
        if self.date_style.is_some() || self.time_style.is_some() {
            let date = self.date_style.filter(|_| has_date);
            let time = self.time_style.filter(|_| has_time);
            if date.is_none() && time.is_none() {
                return type_error(vm, nothing);
            }
            // Without a zone, unless there is one.
            let mut tokens = self.pattern_for_styles((date, time));
            if shown != Shown::Instant && matches!(tokens.last(), Some(Token::Field('z', _))) {
                tokens.truncate(tokens.len() - 2);
            }
            let keeps = |symbol: char| match shown {
                Shown::YearMonth => !matches!(symbol, 'E' | 'c' | 'd'),
                Shown::MonthDay => !matches!(symbol, 'E' | 'c' | 'y' | 'G' | 'r' | 'U'),
                _ => true,
            };
            if tokens.iter().all(|token| match token {
                Token::Field(symbol, _) => keeps(*symbol),
                Token::Text(_) => true,
            }) {
                return Ok(tokens);
            }
            // Asks for the same fields again, without the others.
            let style = date.expect("only dates have these fields");
            let (month, day) = match style {
                "full" | "long" => (Some("long"), NUMERIC),
                "medium" => (Some("short"), NUMERIC),
                _ => (NUMERIC, NUMERIC),
            };
            let year = if style == "short" {
                Some("2-digit")
            } else {
                NUMERIC
            };
            let fields = Fields {
                year: year.filter(|_| shown == Shown::YearMonth),
                month,
                day: day.filter(|_| shown == Shown::MonthDay),
                ..Fields::default()
            };
            return Ok(self.pattern_for(&fields));
        }
        let own = &self.fields;
        let has_year = has_date && shown != Shown::MonthDay;
        let has_day = has_date && shown != Shown::YearMonth;
        let has_weekday = has_day && shown != Shown::MonthDay;
        let mut fields = Fields::default();
        if self.is_explicit {
            fields = Fields {
                weekday: own.weekday.filter(|_| has_weekday),
                era: None,
                year: own.year.filter(|_| has_year),
                month: own.month.filter(|_| has_date),
                day: own.day.filter(|_| has_day),
                day_period: own.day_period.filter(|_| has_time),
                hour: own.hour.filter(|_| has_time),
                minute: own.minute.filter(|_| has_time),
                second: own.second.filter(|_| has_time),
                fraction: own.fraction.filter(|_| has_time),
                zone: None,
            };
            if !fields.has_date() && !fields.has_time() {
                return type_error(vm, nothing);
            }
        } else {
            if has_date {
                fields.add_date();
                fields.year = fields.year.filter(|_| has_year);
                fields.day = fields.day.filter(|_| has_day);
            }
            if has_time {
                fields.add_time();
            }
        }
        fields.era = own.era.filter(|_| has_year);
        fields.zone = own.zone.filter(|_| shown == Shown::Instant);
        Ok(self.pattern_for(&fields))
    }

    /// Returns the local time at an instant.
    fn at(&self, vm: &mut Vm, nanoseconds: i128, pattern: Vec<Token>) -> Result<Moment> {
        let instant = check(vm, temporal::Instant::try_new(nanoseconds))?;
        let zoned = check(vm, instant.to_zoned_date_time_iso(self.zone))?;
        Ok(Moment {
            day: iso_day(&zoned.to_plain_date()),
            time: zoned.to_plain_time(),
            offset: zoned.offset_nanoseconds() / 1_000_000_000,
            zone: self.zone.identifier().ok(),
            pattern,
            day_period: self.fields.day_period,
        })
    }

    /// <https://tc39.es/ecma402/#sec-formatdatetimepattern>
    fn format(&self, moment: &Moment) -> Pieces {
        let ((year, month, day), local) = (moment.day, moment.time);
        let date = iso_date(year, month, day);
        let subsecond = u32::from(local.millisecond()) * 1_000_000
            + u32::from(local.microsecond()) * 1000
            + u32::from(local.nanosecond());
        let time = Time::try_new(local.hour(), local.minute(), local.second(), subsecond);
        let time = time.expect("the time is valid");
        let zone = match &moment.zone {
            Some(name) if !name.starts_with(['+', '-']) => TimeZone::from_iana_id(name),
            _ => TimeZone::UNKNOWN,
        };
        let offset = UtcOffset::try_from_seconds(moment.offset as i32).ok();
        let zone = zone.with_offset(offset);
        let zone = zone.at_date_time(DateTime { date, time });
        let text = pattern_text(&moment.pattern);
        let pattern = DateTimePattern::try_from_pattern_str(&text).expect("the pattern is valid");
        let mut pieces = self.write(&pattern, date, time, zone);
        if self.hour_cycle == "h24" && local.hour() == 0 {
            let day = Digits::integer(1, (0, 0), "trunc");
            let day = NumberFormat::plain(self.data.clone(), day, false);
            let day = day.format(&Number::from_f64(24.0)).text();
            for piece in &mut pieces.0 {
                if piece.kind == "hour" {
                    piece.text.clone_from(&day);
                }
            }
        }
        for piece in &mut pieces.0 {
            // ICU4X writes a zone without a name like this.
            if piece.kind == "timeZoneName" && piece.text == "GMT+0" {
                piece.text = "GMT".to_owned();
            }
            if piece.kind == "dayPeriod"
                && let Some(style) = moment.day_period
                && self.data.id.language.as_str() == "en"
            {
                piece.text = english_day_period(local.hour(), local.minute(), style).to_owned();
            }
        }
        // Scripts look for a normal space, so other engines do this as well.
        for piece in &mut pieces.0 {
            piece.text = piece.text.replace('\u{202f}', " ");
        }
        split_seconds(pieces)
    }

    fn write(
        &self,
        pattern: &DateTimePattern,
        date: Date<Iso>,
        time: Time,
        zone: TimeZoneInfo<AtTime>,
    ) -> Pieces {
        macro_rules! write {
            ($calendar:ty, $new:expr) => {{
                let names = FixedCalendarDateTimeNames::<$calendar, CompositeFieldSet>::try_new(
                    (&self.data).into(),
                );
                let mut names = names.expect("there is data for every locale");
                let formatter = names.include_for_pattern(pattern);
                let formatter = formatter.expect("the pattern has fields that work together");
                let date = date.to_calendar($new);
                let mut collector = Collector::new(true);
                let formatted = formatter.format(&ZonedDateTime { date, time, zone });
                let result = formatted.try_write_to_parts(&mut collector);
                result.expect("the collector never fails").ok();
                collector.pieces
            }};
        }
        match self.calendar.as_str() {
            "buddhist" => write!(cal::Buddhist, cal::Buddhist),
            "chinese" => write!(cal::ChineseTraditional, cal::ChineseTraditional::new()),
            "coptic" => write!(cal::Coptic, cal::Coptic),
            "dangi" => write!(cal::KoreanTraditional, cal::KoreanTraditional::new()),
            "ethioaa" => {
                let style = cal::EthiopianEraStyle::AmeteAlem;
                write!(cal::Ethiopian, cal::Ethiopian::new_with_era_style(style))
            }
            "ethiopic" => write!(cal::Ethiopian, cal::Ethiopian::new()),
            "hebrew" => write!(cal::Hebrew, cal::Hebrew),
            "indian" => write!(cal::Indian, cal::Indian),
            "islamic-civil" => {
                let calendar = cal::Hijri::new_tabular(
                    cal::hijri::TabularAlgorithmLeapYears::TypeII,
                    cal::hijri::TabularAlgorithmEpoch::Friday,
                );
                write!(cal::Hijri<cal::hijri::TabularAlgorithm>, calendar)
            }
            "islamic-tbla" => {
                let calendar = cal::Hijri::new_tabular(
                    cal::hijri::TabularAlgorithmLeapYears::TypeII,
                    cal::hijri::TabularAlgorithmEpoch::Thursday,
                );
                write!(cal::Hijri<cal::hijri::TabularAlgorithm>, calendar)
            }
            "islamic-umalqura" => {
                write!(
                    cal::Hijri<cal::hijri::UmmAlQura>,
                    cal::Hijri::new_umm_al_qura()
                )
            }
            "japanese" => write!(cal::Japanese, cal::Japanese::new()),
            "persian" => write!(cal::Persian, cal::Persian),
            "roc" => write!(cal::Roc, cal::Roc),
            _ => write!(cal::Gregorian, cal::Gregorian),
        }
    }

    /// <https://tc39.es/ecma402/#sec-partitiondatetimerangepattern>
    fn format_range(&self, start: &Moment, end: &Moment) -> Vec<(Piece, &'static str)> {
        let (a, b) = (self.format(start), self.format(end));
        if a == b {
            return a.0.into_iter().map(|piece| (piece, "shared")).collect();
        }
        let is_time = |kind: &str| {
            let kinds = ["dayPeriod", "hour", "minute", "second", "fractionalSecond"];
            kinds.contains(&kind)
        };
        let find = |pieces: &Pieces, kind: &str| {
            let piece = pieces.0.iter().find(|piece| piece.kind == kind);
            piece.map(|piece| piece.text.clone())
        };
        let is_same = |kind: &str| find(&a, kind) == find(&b, kind);
        let has_text_month = find(&a, "month")
            .is_some_and(|month| !month.chars().next().is_some_and(char::is_numeric));
        let dates = [
            "era",
            "year",
            "relatedYear",
            "yearName",
            "month",
            "day",
            "weekday",
        ];
        let has_same_date = dates.into_iter().all(is_same);
        let has_time = a.0.iter().any(|piece| is_time(piece.kind));
        // Whether both sides can share a piece, which is larger than what differs.
        let years_match = ["era", "year", "relatedYear", "yearName"]
            .into_iter()
            .all(is_same);
        let shares = |kind: &str| match kind {
            "literal" => true,
            _ if has_time => {
                has_same_date && (!is_time(kind) || (kind == "dayPeriod" && is_same(kind)))
            }
            _ if !has_text_month || find(&a, "weekday").is_some() => false,
            "era" | "year" | "relatedYear" | "yearName" => years_match,
            "month" => years_match && is_same("month"),
            _ => false,
        };
        let is_shared = |(a, b): &(&Piece, &Piece)| a == b && shares(a.kind);
        let mut before = a.0.iter().zip(&b.0).take_while(is_shared).count();
        let after = a.0.iter().rev().zip(b.0.iter().rev());
        let mut after = after.take_while(is_shared).count();
        // Text alone is not worth sharing.
        if a.0[..before].iter().all(|piece| piece.kind == "literal") {
            before = 0;
        }
        if a.0[a.0.len() - after..]
            .iter()
            .all(|piece| piece.kind == "literal")
        {
            after = 0;
        }
        after = after.min(a.0.len().min(b.0.len()) - before);
        let mut result = Vec::new();
        let last = a.0.len() - after;
        // The point of an ordinal number, as in `5.–9. März`.
        let has_point = after > 0 && a.0[last].kind == "literal" && a.0[last].text.starts_with('.');
        for (i, piece) in a.0[..last].iter().enumerate() {
            let source = if i < before { "shared" } else { "startRange" };
            result.push((piece.clone(), source));
        }
        if has_point {
            let (kind, text) = ("literal", ".".to_owned());
            result.push((Piece { kind, text }, "startRange"));
        }
        let mut separator = Pieces::default();
        let is_english = self.data.id.language.as_str() == "en";
        separator.push(
            "literal",
            if is_english {
                "\u{2009}–\u{2009}"
            } else {
                "–"
            },
        );
        result.extend(separator.0.into_iter().map(|piece| (piece, "shared")));
        let last = b.0.len() - after;
        for (i, piece) in b.0.iter().enumerate().skip(before) {
            let source = if i < last { "endRange" } else { "shared" };
            result.push((piece.clone(), source));
        }
        result
    }
}

/// ICU4X only has AM and PM.
fn english_day_period(hour: u8, minute: u8, style: &str) -> &'static str {
    match hour {
        12 if minute == 0 && style == "narrow" => "n",
        12 if minute == 0 => "noon",
        6..12 => "in the morning",
        12..18 => "in the afternoon",
        18..21 => "in the evening",
        _ => "at night",
    }
}

/// Makes the fraction of the seconds a piece of its own.
fn split_seconds(pieces: Pieces) -> Pieces {
    let mut result = Pieces::default();
    for piece in pieces.0 {
        let is_separator = |c: char| !c.is_numeric();
        match piece.text.find(is_separator) {
            Some(end) if piece.kind == "second" => {
                let start = piece.text.rfind(is_separator).expect("there is one");
                let start = start + piece.text[start..].chars().next().map_or(1, char::len_utf8);
                result.push("second", &piece.text[..end]);
                let is_arabic = matches!(piece.text.chars().next(), Some('٠'..='٩' | '۰'..='۹'));
                let separator = &piece.text[end..start];
                result.push("literal", if is_arabic { "٫" } else { separator });
                result.push("fractionalSecond", &piece.text[start..]);
            }
            // The pattern has nothing but the fraction.
            _ => result.0.push(piece),
        }
    }
    result
}

fn check<T>(vm: &mut Vm, result: temporal::TemporalResult<T>) -> Result<T> {
    result.map_err(|_| too_far(vm))
}

fn too_far(vm: &mut Vm) -> crate::error::Throw {
    let kind = crate::error::ErrorKind::RangeError;
    vm.throw(kind, "the date is out of range")
}

/// Like [`text_option`]. Fails for an option that is not allowed.
fn text_option_or(
    vm: &mut Vm,
    options: Options,
    name: &str,
    is_forbidden: bool,
) -> Result<Option<String>> {
    let text = text_option(vm, options, name)?;
    if is_forbidden && text.is_some() {
        return type_error(vm, format!("`{name}` cannot be changed here"));
    }
    Ok(text)
}

/// <https://tc39.es/ecma402/#sec-getavailablenamedtimezoneidentifier>
fn parse_zone(vm: &mut Vm, name: &str) -> Result<temporal::TimeZone> {
    let is_offset = name.starts_with(['+', '-']);
    // An offset is `+hh`, `+hhmm` or `+hh:mm`.
    let is_valid = !is_offset || matches!(name.len(), 3 | 5 | 6);
    let zone = temporal::TimeZone::try_from_identifier_str(name);
    match zone {
        Ok(zone) if is_valid && name.is_ascii() => Ok(zone),
        _ => range_error(vm, format!("`{name}` is not a time zone")),
    }
}

/// Returns the calendar that a locale uses by itself.
fn default_calendar(locale: &Locale) -> String {
    let base = Locale::from(locale.id.clone());
    match AnyCalendarKind::try_new((&base).into()) {
        Ok(AnyCalendarKind::Buddhist) => "buddhist",
        Ok(AnyCalendarKind::Persian) => "persian",
        Ok(AnyCalendarKind::HijriUmmAlQura) => "islamic-umalqura",
        _ => "gregory",
    }
    .to_owned()
}

/// Returns a date in the calendar that all others convert from.
fn iso_date(year: i32, month: u8, day: u8) -> Date<Iso> {
    Date::try_new_iso(year, month, day).unwrap_or_else(|_| {
        // This accepts more years.
        let days = crate::dates::make_day(year.into(), f64::from(month) - 1.0, day.into());
        Date::from_rata_die(RataDie::new(days as i64 + DAYS_BEFORE_1970), Iso)
    })
}

/// The day 1970-01-01 when counting from the first day of year 1.
const DAYS_BEFORE_1970: i64 = 719_163;

/// Any time, to get a pattern.
fn example() -> ZonedDateTime<Iso, TimeZoneInfo<AtTime>> {
    let date = iso_date(2024, 3, 5);
    let time = Time::try_new(0, 0, 0, 0).expect("that is midnight");
    let zone = TimeZone::UNKNOWN.with_offset(Some(UtcOffset::zero()));
    let zone = zone.at_date_time(DateTime { date, time });
    ZonedDateTime { date, time, zone }
}

const ALWAYS: temporal::options::DisplayCalendar = temporal::options::DisplayCalendar::Always;

fn iso_day(date: &temporal::PlainDate) -> (i32, u8, u8) {
    let iso = date.with_calendar(temporal::Calendar::ISO);
    (iso.year(), iso.month(), iso.day())
}

/// Reads the ISO date in the text for a year and month, or a month and day. There is no
/// other way to get the part that they do not show.
fn day_in(text: &str) -> (i32, u8, u8) {
    let date = text.split('[').next().unwrap_or(text);
    let mut parts = date.rsplitn(3, '-');
    let mut number = || parts.next().and_then(|part| part.parse().ok());
    let (day, month) = (number().unwrap_or(1), number().unwrap_or(1));
    let year = parts.next().and_then(|year| year.parse().ok());
    (year.unwrap_or(1972), month, day)
}

/// A part of a pattern.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Field(char, u8),
    Text(String),
}

/// <https://unicode.org/reports/tr35/tr35-dates.html#Date_Format_Patterns>
fn parse_pattern(pattern: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let push = |tokens: &mut Vec<Token>, c: char| match tokens.last_mut() {
        Some(Token::Text(text)) => text.push(c),
        _ => tokens.push(Token::Text(c.to_string())),
    };
    let mut chars = pattern.chars().peekable();
    let mut is_quoted = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.next_if_eq(&'\'').is_some() {
                push(&mut tokens, '\'');
            } else {
                is_quoted = !is_quoted;
            }
        } else if !is_quoted && c.is_ascii_alphabetic() {
            let mut count = 1;
            while chars.next_if_eq(&c).is_some() {
                count += 1;
            }
            tokens.push(Token::Field(c, count));
        } else {
            push(&mut tokens, c);
        }
    }
    tokens
}

fn pattern_text(tokens: &[Token]) -> String {
    let mut pattern = String::new();
    let mut is_quoted = false;
    for token in tokens {
        // Two quoted texts in a row would have a quote between them.
        if is_quoted != matches!(token, Token::Text(_)) {
            pattern.push('\'');
            is_quoted = !is_quoted;
        }
        match token {
            Token::Field(symbol, count) => {
                pattern.extend(std::iter::repeat_n(*symbol, usize::from(*count)));
            }
            Token::Text(text) => pattern.push_str(&text.replace('\'', "''")),
        }
    }
    if is_quoted {
        pattern.push('\'');
    }
    pattern
}

/// What a type of `Temporal` shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Instant,
    Date,
    DateTime,
    YearMonth,
    MonthDay,
    Time,
}

impl Shown {
    fn has_date(self) -> bool {
        self != Self::Time
    }

    fn has_time(self) -> bool {
        matches!(self, Self::Instant | Self::DateTime | Self::Time)
    }
}

/// An object of `Temporal`, apart from those that cannot be formatted.
enum Local {
    Instant(i128),
    Date(temporal::PlainDate),
    DateTime(temporal::PlainDateTime),
    YearMonth(temporal::PlainYearMonth),
    MonthDay(temporal::PlainMonthDay),
    Time(temporal::PlainTime),
    /// Only its own method can format it.
    Zoned,
}

/// Something to format.
enum Input {
    /// Milliseconds since 1970.
    Time(f64),
    Temporal(Local),
}

/// A local time, and how to show it.
struct Moment {
    /// The year, month and day in the ISO calendar.
    day: (i32, u8, u8),
    time: temporal::PlainTime,
    /// How many seconds it is ahead of UTC.
    offset: i64,
    zone: Option<String>,
    pattern: Vec<Token>,
    day_period: Option<&'static str>,
}

/// <https://tc39.es/ecma402/#sec-todatetimeformattable>
fn read_input(vm: &mut Vm, value: Value) -> Result<Input> {
    let object = value.downcast::<Object>();
    if let Some(ObjectKind::Temporal(value)) = object.as_ref().map(|object| &object.kind) {
        return Ok(Input::Temporal(match &**value {
            Temporal::Instant(value) => Local::Instant(value.as_i128()),
            Temporal::PlainDate(value) => Local::Date(value.clone()),
            Temporal::PlainDateTime(value) => Local::DateTime(value.clone()),
            Temporal::PlainMonthDay(value) => Local::MonthDay(value.clone()),
            Temporal::PlainTime(value) => Local::Time(*value),
            Temporal::PlainYearMonth(value) => Local::YearMonth(value.clone()),
            Temporal::ZonedDateTime(_) => Local::Zoned,
            Temporal::Duration(_) => return Ok(Input::Time(vm.to_number(value_of(object))?)),
        }));
    }
    Ok(Input::Time(vm.to_number(value)?))
}

fn value_of(object: Option<Gc<Object>>) -> Value {
    object.map_or(Value::UNDEFINED, Value::from_cell)
}

/// Checks a time in milliseconds.
fn clip(vm: &mut Vm, input: Input) -> Result<Input> {
    let Input::Time(time) = input else {
        return Ok(input);
    };
    if !time.is_finite() || time.abs() > 8.64e15 {
        return range_error(vm, "the date is not valid");
    }
    Ok(Input::Time(time.trunc()))
}

/// Formats the first argument, or the current time without one.
fn format_argument(vm: &mut Vm, format: &DateTimeFormat, value: Value) -> Result<Pieces> {
    let input = if value.is_undefined() {
        Input::Time(crate::dates::now())
    } else {
        read_input(vm, value)?
    };
    let input = clip(vm, input)?;
    let moment = format.handle(vm, &input)?;
    Ok(format.format(&moment))
}

/// Implements the methods for ranges.
fn range(vm: &mut Vm, this: Value, args: &[Value]) -> Result<Vec<(Piece, &'static str)>> {
    let object = this_object::<DateTimeFormat>(vm, this)?;
    if arg(args, 0).is_undefined() || arg(args, 1).is_undefined() {
        return type_error(vm, "a range needs a start and an end");
    }
    let start = read_input(vm, arg(args, 0))?;
    let end = read_input(vm, arg(args, 1))?;
    let kind = |input: &Input| match input {
        Input::Time(_) => 0,
        Input::Temporal(value) => {
            1 + match value {
                Local::Instant(_) => 0,
                Local::Date(_) => 1,
                Local::DateTime(_) => 2,
                Local::YearMonth(_) => 3,
                Local::MonthDay(_) => 4,
                Local::Time(_) => 5,
                Local::Zoned => 6,
            }
        }
    };
    if kind(&start) != kind(&end) {
        return type_error(vm, "the start and the end must be of the same type");
    }
    let calendar = |input: &Input| match input {
        Input::Temporal(Local::Date(value)) => Some(value.calendar().identifier()),
        Input::Temporal(Local::DateTime(value)) => Some(value.calendar().identifier()),
        Input::Temporal(Local::YearMonth(value)) => Some(value.calendar().identifier()),
        Input::Temporal(Local::MonthDay(value)) => Some(value.calendar().identifier()),
        _ => None,
    };
    if calendar(&start) != calendar(&end) {
        return range_error(vm, "the calendars differ");
    }
    let (start, end) = (clip(vm, start)?, clip(vm, end)?);
    let format = DateTimeFormat::of(&object);
    let (start, end) = (format.handle(vm, &start)?, format.handle(vm, &end)?);
    Ok(format.format_range(&start, &end))
}

pub(super) const MEMBERS: Members = Members {
    getters: &[("format", |vm, this, _| {
        let object = unwrapped::<DateTimeFormat>(vm, this)?;
        Ok(kept_function(vm, object, 1, |vm, values, _, args| {
            let object = values[0].get().downcast::<Object>();
            let object = object.expect("the function keeps it");
            let pieces = format_argument(vm, DateTimeFormat::of(&object), arg(args, 0))?;
            Ok(vm.new_string_from(&pieces.text()))
        }))
    })],
    methods: &[
        ("formatRange", 2, |vm, this, args| {
            let pieces = range(vm, this, args)?;
            let text: String = pieces.into_iter().map(|(piece, _)| piece.text).collect();
            Ok(vm.new_string_from(&text))
        }),
        ("formatRangeToParts", 2, |vm, this, args| {
            let pieces = range(vm, this, args)?;
            Ok(range_array(vm, &pieces))
        }),
        ("formatToParts", 1, |vm, this, args| {
            let object = this_object::<DateTimeFormat>(vm, this)?;
            let pieces = format_argument(vm, DateTimeFormat::of(&object), arg(args, 0))?;
            Ok(pieces.to_array(vm))
        }),
        ("resolvedOptions", 0, resolved_options),
    ],
};

/// <https://tc39.es/ecma402/#sec-intl.datetimeformat.prototype.resolvedoptions>
fn resolved_options(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = unwrapped::<DateTimeFormat>(vm, this)?;
    let format = DateTimeFormat::of(&object);
    let zone = format.zone.identifier().unwrap_or_default();
    let result = Properties::new(vm);
    result.text(vm, "locale", &format.locale);
    result.text(vm, "calendar", &format.calendar);
    result.text(vm, "numberingSystem", &format.numbering_system);
    result.text(vm, "timeZone", &zone);
    let width_of = |symbols: &str| {
        format.pattern.iter().find_map(|token| match token {
            Token::Field(symbol, width) if symbols.contains(*symbol) => Some(*width),
            _ => None,
        })
    };
    if width_of("hHkK").is_some() {
        result.text(vm, "hourCycle", format.hour_cycle);
        let is_12 = matches!(format.hour_cycle, "h11" | "h12");
        result.push(vm, "hour12", Value::from_bool(is_12));
    }
    if format.date_style.is_none() && format.time_style.is_none() {
        let number =
            |symbols| width_of(symbols).map(|width| if width == 2 { "2-digit" } else { "numeric" });
        let fields = &format.fields;
        let shown = [
            ("weekday", fields.weekday),
            ("era", fields.era),
            ("year", fields.year.and(number("yrU"))),
            (
                "month",
                match fields.month {
                    Some("numeric" | "2-digit") => number("ML"),
                    other => other,
                },
            ),
            ("day", fields.day.and(number("d"))),
            ("dayPeriod", fields.day_period),
            ("hour", fields.hour.and(number("hHkK"))),
            ("minute", fields.minute.and(number("m"))),
            ("second", fields.second.and(number("s"))),
        ];
        for (name, value) in shown {
            if let Some(value) = value {
                result.text(vm, name, value);
            }
        }
        if let Some(digits) = fields.fraction {
            result.push(vm, "fractionalSecondDigits", Value::from_i32(digits.into()));
        }
        if let Some(zone) = fields.zone {
            result.text(vm, "timeZoneName", zone);
        }
    }
    let styles = [
        ("dateStyle", format.date_style),
        ("timeStyle", format.time_style),
    ];
    for (name, style) in styles {
        if let Some(style) = style {
            result.text(vm, name, style);
        }
    }
    Ok(result.finish())
}

/// Implements the `toLocaleString` methods of `Date`.
pub(crate) fn date_text(vm: &mut Vm, time: f64, args: &[Value], kind: Kind) -> Result {
    if time.is_nan() {
        return Ok(vm.new_string_from("Invalid Date"));
    }
    let format = DateTimeFormat::with(vm, arg(args, 0), arg(args, 1), kind, None)?;
    let moment = format.handle(vm, &Input::Time(time))?;
    Ok(vm.new_string_from(&format.format(&moment).text()))
}

/// Implements the `toLocaleString` methods of `Temporal`, apart from durations.
pub(crate) fn temporal_text(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let Some(ObjectKind::Temporal(value)) = object.as_ref().map(|object| &object.kind) else {
        unreachable!("the caller checked");
    };
    let (locales, options) = (arg(args, 0), arg(args, 1));
    let Temporal::ZonedDateTime(zoned) = &**value else {
        let kind = match &**value {
            Temporal::PlainTime(_) => Kind::Time,
            Temporal::Instant(_) | Temporal::PlainDateTime(_) => Kind::Any,
            _ => Kind::Date,
        };
        let format = DateTimeFormat::with(vm, locales, options, kind, None)?;
        let input = read_input(vm, this)?;
        let moment = format.handle(vm, &input)?;
        return Ok(vm.new_string_from(&format.format(&moment).text()));
    };
    let zone = Some(*zoned.time_zone());
    let mut format = DateTimeFormat::with(vm, locales, options, Kind::All, zone)?;
    format.check_calendar(vm, zoned.calendar(), false)?;
    if !format.is_explicit && format.date_style.is_none() && format.time_style.is_none() {
        // The zone belongs to the defaults.
        format.fields.zone = format.fields.zone.or(Some("short"));
        format.pattern = format.pattern_for(&format.fields);
    }
    let instant = zoned.to_instant().as_i128();
    let moment = format.at(vm, instant, format.pattern.clone())?;
    Ok(vm.new_string_from(&format.format(&moment).text()))
}
