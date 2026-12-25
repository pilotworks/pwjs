//! Reads options, and converts what scripts pass to the types of `Temporal`.
//!
//! Scripts can see in which order this reads properties: always by name.

use std::str::FromStr;

use pwjs_gc::Gc;
use temporal::fields::{CalendarFields, YearMonthCalendarFields};
use temporal::options::{
    DifferenceSettings, Disambiguation, DisplayCalendar, OffsetDisambiguation, Overflow,
    RelativeTo, RoundingIncrement, RoundingMode, RoundingOptions, ToStringRoundingOptions, Unit,
};
use temporal::parsers::Precision;
use temporal::parsers::intermediates::ParsedZonedDateTime;
use temporal::partial::{
    PartialDate, PartialDateTime, PartialDuration, PartialTime, PartialYearMonth,
    PartialZonedDateTime,
};
use temporal::{
    Calendar, Duration, Instant, MonthCode, PlainDate, PlainDateTime, PlainMonthDay, PlainTime,
    PlainYearMonth, TemporalResult, TimeZone, TinyAsciiStr, UtcOffset, ZonedDateTime,
};

use super::Temporal;
use crate::builtins::Result;
use crate::cells::JsString;
use crate::convert::Hint;
use crate::error::ErrorKind;
use crate::interpreter::describe;
use crate::object::{Object, ObjectKind};
use crate::value::Value;
use crate::vm::Vm;

/// Turns an error of the library into an exception.
pub(super) fn check<T>(vm: &mut Vm, result: TemporalResult<T>) -> Result<T> {
    result.map_err(|error| {
        let kind = match error.kind() {
            temporal::error::ErrorKind::Type => ErrorKind::TypeError,
            _ => ErrorKind::RangeError,
        };
        let message = error.into_message();
        let message = if message.is_empty() {
            "the value is out of range"
        } else {
            message
        };
        vm.throw(kind, message)
    })
}

pub(super) fn range_error<T>(vm: &mut Vm, message: impl Into<String>) -> Result<T> {
    Err(vm.throw(ErrorKind::RangeError, message))
}

pub(super) fn type_error<T>(vm: &mut Vm, message: impl Into<String>) -> Result<T> {
    Err(vm.throw(ErrorKind::TypeError, message))
}

pub(super) fn as_temporal(object: &Object) -> Option<&Temporal> {
    match &object.kind {
        ObjectKind::Temporal(value) => Some(value),
        _ => None,
    }
}

// Numbers

/// <https://tc39.es/proposal-temporal/#sec-tointegerwithtruncation>
pub(super) fn to_integer_with_truncation(vm: &mut Vm, value: Value) -> Result<f64> {
    let number = vm.to_number(value)?;
    if !number.is_finite() {
        return range_error(vm, "the number must be finite");
    }
    Ok(number.trunc() + 0.0)
}

/// <https://tc39.es/proposal-temporal/#sec-tointegerifintegral>
pub(super) fn to_integer_if_integral(vm: &mut Vm, value: Value) -> Result<f64> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number.trunc() != number {
        return range_error(vm, "the number must be an integer");
    }
    Ok(number + 0.0)
}

// Options

pub(super) type Options = Option<Gc<Object>>;

/// <https://tc39.es/ecma262/#sec-getoptionsobject>
pub(super) fn options_object(vm: &mut Vm, value: Value) -> Result<Options> {
    if value.is_undefined() {
        return Ok(None);
    }
    match value.downcast::<Object>() {
        Some(object) => Ok(Some(object)),
        None => type_error(vm, "the options must be an object"),
    }
}

pub(super) fn get_option(vm: &mut Vm, options: Options, name: &str) -> Result {
    let Some(options) = options else {
        return Ok(Value::UNDEFINED);
    };
    let key = vm.key_from_str(name);
    vm.get(options, key)
}

/// Reads an option with a fixed set of values.
/// <https://tc39.es/ecma262/#sec-getoption>
fn parse_option<T>(
    vm: &mut Vm,
    options: Options,
    name: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Option<T>> {
    let value = get_option(vm, options, name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = vm.to_js_string(value)?.to_string_lossy();
    match parse(&text) {
        Some(value) => Ok(Some(value)),
        None => range_error(vm, format!("`{text}` is not valid for `{name}`")),
    }
}

/// Like [`parse_option`], for types of the library.
pub(super) fn option<T: FromStr>(vm: &mut Vm, options: Options, name: &str) -> Result<Option<T>> {
    parse_option(vm, options, name, |text| text.parse().ok())
}

pub(super) fn overflow(vm: &mut Vm, options: Value) -> Result<Overflow> {
    let options = options_object(vm, options)?;
    Ok(option(vm, options, "overflow")?.unwrap_or(Overflow::Constrain))
}

pub(super) fn disambiguation(vm: &mut Vm, options: Options) -> Result<Disambiguation> {
    let value = option(vm, options, "disambiguation")?;
    Ok(value.unwrap_or(Disambiguation::Compatible))
}

fn unit(vm: &mut Vm, options: Options, name: &str) -> Result<Option<Unit>> {
    option(vm, options, name)
}

/// Reads a unit that cannot be `"auto"`.
pub(super) fn exact_unit(vm: &mut Vm, options: Options, name: &str) -> Result<Option<Unit>> {
    let unit = |text: &str| text.parse().ok().filter(|unit| *unit != Unit::Auto);
    parse_option(vm, options, name, unit)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-getroundingincrementoption>
fn rounding_increment(vm: &mut Vm, options: Options) -> Result<Option<RoundingIncrement>> {
    let value = get_option(vm, options, "roundingIncrement")?;
    if value.is_undefined() {
        return Ok(None);
    }
    let increment = to_integer_with_truncation(vm, value)?;
    if !(1.0..=1e9).contains(&increment) {
        return range_error(vm, "`roundingIncrement` is out of range");
    }
    check(vm, RoundingIncrement::try_new(increment as u32)).map(Some)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-getdifferencesettings>
pub(super) fn difference_settings(vm: &mut Vm, options: Value) -> Result<DifferenceSettings> {
    let options = options_object(vm, options)?;
    let mut settings = DifferenceSettings::default();
    settings.largest_unit = unit(vm, options, "largestUnit")?;
    settings.increment = rounding_increment(vm, options)?;
    settings.rounding_mode = option(vm, options, "roundingMode")?;
    settings.smallest_unit = exact_unit(vm, options, "smallestUnit")?;
    Ok(settings)
}

/// Takes an object, or a string that stands for the option `name`.
pub(super) fn options_or_text(vm: &mut Vm, value: Value, name: &str) -> Result<Options> {
    if value.is_undefined() {
        return type_error(vm, "the options are missing");
    }
    if value.downcast::<JsString>().is_none() {
        return options_object(vm, value);
    }
    let object = vm.new_object(None);
    let key = vm.key_from_str(name);
    vm.define(object, key, value, crate::property::Attributes::DEFAULT);
    Ok(Some(object))
}

/// Reads the argument of the `round` methods, apart from that of durations.
pub(super) fn rounding_options(vm: &mut Vm, value: Value) -> Result<RoundingOptions> {
    let options = options_or_text(vm, value, "smallestUnit")?;
    let mut result = RoundingOptions::default();
    result.largest_unit = None;
    result.increment = rounding_increment(vm, options)?;
    result.rounding_mode = option(vm, options, "roundingMode")?;
    result.smallest_unit = exact_unit(vm, options, "smallestUnit")?;
    if result.smallest_unit.is_none() {
        return range_error(vm, "`smallestUnit` is missing");
    }
    Ok(result)
}

/// Reads the argument of `Duration.prototype.round`.
pub(super) fn duration_rounding(
    vm: &mut Vm,
    value: Value,
) -> Result<(RoundingOptions, Option<RelativeTo>)> {
    let options = options_or_text(vm, value, "smallestUnit")?;
    let mut result = RoundingOptions::default();
    result.largest_unit = unit(vm, options, "largestUnit")?;
    let relative_to = relative_to(vm, options)?;
    result.increment = rounding_increment(vm, options)?;
    result.rounding_mode = option(vm, options, "roundingMode")?;
    result.smallest_unit = exact_unit(vm, options, "smallestUnit")?;
    if result.smallest_unit.is_none() && result.largest_unit.is_none() {
        return range_error(vm, "`smallestUnit` and `largestUnit` are missing");
    }
    Ok((result, relative_to))
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-gettemporalfractionalseconddigitsoption>
pub(super) fn precision(vm: &mut Vm, options: Options) -> Result<Precision> {
    let value = get_option(vm, options, "fractionalSecondDigits")?;
    if value.is_undefined() {
        return Ok(Precision::Auto);
    }
    if !value.is_number() {
        let text = vm.to_js_string(value)?.to_string_lossy();
        if text == "auto" {
            return Ok(Precision::Auto);
        }
        return range_error(vm, "`fractionalSecondDigits` must be a number or `auto`");
    }
    let digits = vm.to_number(value)?.floor();
    if !(0.0..=9.0).contains(&digits) {
        return range_error(vm, "`fractionalSecondDigits` must be from 0 to 9");
    }
    Ok(Precision::Digit(digits as u8))
}

/// Reads the options on the time for `toString`, apart from the number of digits.
pub(super) fn time_text_options(
    vm: &mut Vm,
    options: Options,
    precision: Precision,
) -> Result<ToStringRoundingOptions> {
    let rounding_mode: Option<RoundingMode> = option(vm, options, "roundingMode")?;
    let smallest_unit = exact_unit(vm, options, "smallestUnit")?;
    Ok(ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    })
}

pub(super) fn display_calendar(vm: &mut Vm, options: Options) -> Result<DisplayCalendar> {
    let value = option(vm, options, "calendarName")?;
    Ok(value.unwrap_or(DisplayCalendar::Auto))
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-gettemporalrelativetooption>
pub(super) fn relative_to(vm: &mut Vm, options: Options) -> Result<Option<RelativeTo>> {
    let value = get_option(vm, options, "relativeTo")?;
    if value.is_undefined() {
        return Ok(None);
    }
    if let Some(text) = value.downcast::<JsString>() {
        let result = RelativeTo::try_from_str(&text.to_string_lossy());
        return check(vm, result).map(Some);
    }
    let Some(object) = value.downcast::<Object>() else {
        return type_error(vm, "`relativeTo` must be an object or a string");
    };
    match as_temporal(&object) {
        Some(Temporal::ZonedDateTime(value)) => {
            return Ok(Some(RelativeTo::ZonedDateTime(value.clone())));
        }
        Some(Temporal::PlainDate(value)) => return Ok(Some(RelativeTo::PlainDate(value.clone()))),
        Some(Temporal::PlainDateTime(value)) => {
            return Ok(Some(RelativeTo::PlainDate(value.to_plain_date())));
        }
        _ => {}
    }
    let calendar = calendar_of(vm, object)?;
    let fields = Fields::read(
        vm,
        object,
        &calendar,
        &[DATE, TIME, &["offset", "timeZone"]],
    )?;
    if fields.time_zone.is_none() {
        let date = fields.date(vm, calendar, Overflow::Constrain)?;
        return Ok(Some(RelativeTo::PlainDate(date)));
    }
    let offset = OffsetDisambiguation::Reject;
    let (overflow, disambiguation) = (Overflow::Constrain, Disambiguation::Compatible);
    let value = fields.zoned(vm, calendar, overflow, disambiguation, offset)?;
    Ok(Some(RelativeTo::ZonedDateTime(value)))
}

// Property bags

pub(super) const DATE: &[&str] = &["day", "month", "monthCode", "year"];
pub(super) const YEAR_MONTH: &[&str] = &["month", "monthCode", "year"];
pub(super) const TIME: &[&str] = &[
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "nanosecond",
    "second",
];

/// What an object says about a date or time.
#[derive(Default)]
pub(super) struct Fields {
    pub calendar: CalendarFields,
    pub time: PartialTime,
    pub offset: Option<UtcOffset>,
    pub time_zone: Option<TimeZone>,
    is_empty: bool,
    /// The year as a number, which may not fit in the other field.
    year: f64,
    /// Whether part of the time was negative, which the types cannot say.
    has_negative: bool,
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-calendarextrafields>
fn has_eras(calendar: &Calendar) -> bool {
    !matches!(calendar.identifier(), "iso8601" | "chinese" | "dangi")
}

impl Fields {
    /// Reads the given fields.
    /// <https://tc39.es/proposal-temporal/#sec-temporal-preparecalendarfields>
    pub fn read(
        vm: &mut Vm,
        object: Gc<Object>,
        calendar: &Calendar,
        names: &[&[&'static str]],
    ) -> Result<Self> {
        let mut names = names.concat();
        if names.contains(&"year") && has_eras(calendar) {
            names.extend(["era", "eraYear"]);
        }
        names.sort_unstable();
        let mut fields = Self {
            is_empty: true,
            ..Self::default()
        };
        for name in names {
            let key = vm.key_from_str(name);
            let value = vm.get(object, key)?;
            if !value.is_undefined() {
                fields.set(vm, name, value)?;
                fields.is_empty = false;
            }
        }
        Ok(fields)
    }

    fn set(&mut self, vm: &mut Vm, name: &str, value: Value) -> Result<()> {
        // Numbers that do not fit stay out of range, as the limits are not valid either.
        let calendar = &mut self.calendar;
        match name {
            "day" | "month" => {
                let number = to_integer_with_truncation(vm, value)?;
                if number < 1.0 {
                    return range_error(vm, format!("`{name}` must be positive"));
                }
                if name == "day" {
                    calendar.day = Some(number as u8);
                } else {
                    calendar.month = Some(number as u8);
                }
            }
            "year" => {
                self.year = to_integer_with_truncation(vm, value)?;
                calendar.year = Some(self.year as i32);
            }
            "eraYear" => calendar.era_year = Some(to_integer_with_truncation(vm, value)? as i32),
            "era" => {
                let text = vm.to_js_string(value)?.to_string_lossy();
                let Ok(era) = TinyAsciiStr::try_from_str(&text) else {
                    return range_error(vm, "the era is not known");
                };
                calendar.era = Some(era);
            }
            "monthCode" => {
                let text = required_string(vm, value, name)?;
                let code = MonthCode::try_from_utf8(text.as_bytes());
                calendar.month_code = Some(check(vm, code)?);
            }
            "offset" => {
                let text = required_string(vm, value, name)?;
                self.offset = Some(check(vm, UtcOffset::from_utf8(text.as_bytes()))?);
            }
            "timeZone" => self.time_zone = Some(to_time_zone(vm, value)?),
            _ => {
                let number = to_integer_with_truncation(vm, value)?;
                self.has_negative |= number < 0.0;
                let time = &mut self.time;
                match name {
                    "hour" => time.hour = Some(number as u8),
                    "minute" => time.minute = Some(number as u8),
                    "second" => time.second = Some(number as u8),
                    "millisecond" => time.millisecond = Some(number as u16),
                    "microsecond" => time.microsecond = Some(number as u16),
                    "nanosecond" => time.nanosecond = Some(number as u16),
                    _ => unreachable!("there is no other field"),
                }
            }
        }
        Ok(())
    }

    /// Reads the changes for a `with` method.
    pub fn read_changes(
        vm: &mut Vm,
        value: Value,
        calendar: &Calendar,
        names: &[&[&'static str]],
    ) -> Result<Self> {
        let Some(object) = value.downcast::<Object>() else {
            return type_error(vm, "the changes must be an object");
        };
        // <https://tc39.es/proposal-temporal/#sec-temporal-ispartialtemporalobject>
        if as_temporal(&object).is_some_and(Temporal::is_date_or_time) {
            return type_error(vm, "the changes must be a plain object");
        }
        for name in ["calendar", "timeZone"] {
            let key = vm.key_from_str(name);
            if !vm.get(object, key)?.is_undefined() {
                return type_error(vm, format!("`with` cannot change `{name}`"));
            }
        }
        let fields = Self::read(vm, object, calendar, names)?;
        if fields.is_empty {
            return type_error(vm, "the object has none of the fields");
        }
        Ok(fields)
    }

    /// Fails for a negative time if that must not be clamped.
    pub fn check(&self, vm: &mut Vm, overflow: Overflow) -> Result<()> {
        if self.has_negative && overflow == Overflow::Reject {
            return range_error(vm, "the time is negative");
        }
        Ok(())
    }

    /// Fails if something is missing for a date. That comes before what is out of range.
    /// <https://tc39.es/proposal-temporal/#sec-temporal-calendarresolvefields>
    fn require_date(&self, vm: &mut Vm) -> Result<()> {
        let fields = &self.calendar;
        let has_era = fields.era.is_some() && fields.era_year.is_some();
        let missing = if fields.year.is_none() && !has_era {
            "year"
        } else if fields.day.is_none() {
            "day"
        } else if fields.month.is_none() && fields.month_code.is_none() {
            "month"
        } else {
            return Ok(());
        };
        type_error(vm, format!("`{missing}` is missing"))
    }

    pub fn year_month(&self) -> YearMonthCalendarFields {
        let fields = &self.calendar;
        YearMonthCalendarFields::new()
            .with_era(fields.era)
            .with_era_year(fields.era_year)
            .with_optional_year(fields.year)
            .with_optional_month(fields.month)
            .with_optional_month_code(fields.month_code)
    }

    fn date(self, vm: &mut Vm, calendar: Calendar, overflow: Overflow) -> Result<PlainDate> {
        self.require_date(vm)?;
        let mut partial = PartialDate::new();
        partial.calendar_fields = self.calendar;
        partial.calendar = calendar;
        check(vm, PlainDate::from_partial(partial, Some(overflow)))
    }

    fn zoned(
        self,
        vm: &mut Vm,
        calendar: Calendar,
        overflow: Overflow,
        disambiguation: Disambiguation,
        offset: OffsetDisambiguation,
    ) -> Result<ZonedDateTime> {
        self.require_date(vm)?;
        self.check(vm, overflow)?;
        let mut partial = PartialZonedDateTime::new();
        partial.fields.calendar_fields = self.calendar;
        partial.fields.time = self.time;
        partial.fields.offset = self.offset;
        partial.timezone = self.time_zone;
        partial.calendar = calendar;
        let (overflow, disambiguation) = (Some(overflow), Some(disambiguation));
        let result = ZonedDateTime::from_partial(partial, overflow, disambiguation, Some(offset));
        check(vm, result)
    }
}

/// Gets the units of a string with a date or time.
///
/// Fails if an annotation is not a valid name of a time zone, which the library accepts
/// where it ignores the time zone.
fn units<'a>(vm: &mut Vm, text: &'a JsString) -> Result<&'a [u16]> {
    let units = text.units();
    let is = |unit: &u16, byte: u8| *unit == u16::from(byte);
    for annotation in units.split(|unit| is(unit, b'[')).skip(1) {
        let name = annotation.split(|unit| is(unit, b']')).next();
        let name = name.unwrap_or_default();
        let name = name.strip_prefix(&[u16::from(b'!')]).unwrap_or(name);
        let is_offset = name
            .first()
            .is_some_and(|unit| is(unit, b'+') || is(unit, b'-'));
        if is_offset || name.iter().any(|unit| is(unit, b'=')) {
            continue;
        }
        let starts_well = |part: &[u16]| {
            let first = part.first().and_then(|unit| u8::try_from(*unit).ok());
            first.is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'.' | b'_'))
        };
        if !name.split(|unit| is(unit, b'/')).all(starts_well) {
            return range_error(vm, "the annotation is not a time zone");
        }
    }
    Ok(units)
}

/// Whether a string without a `T` can only be a time, although the library takes it for a
/// date: `2020-0101`, which has an offset, and what would be day or month 0.
fn is_surely_time(units: &[u16]) -> bool {
    let end = units.iter().position(|unit| *unit == u16::from(b'['));
    let units = &units[..end.unwrap_or(units.len())];
    let shape = units.iter().map(|unit| match u8::try_from(*unit) {
        Ok(c) if c.is_ascii_digit() => '0',
        Ok(b'-') => '-',
        _ => '?',
    });
    match shape.collect::<String>().as_str() {
        "0000-0000" => true,
        "0000" | "000000" | "00-00" | "0000-00" => units.ends_with(&[u16::from(b'0'); 2]),
        _ => false,
    }
}

/// Converts an object to a primitive, which has to be a string.
fn required_string(vm: &mut Vm, value: Value, name: &str) -> Result<String> {
    let value = vm.to_primitive(value, Hint::String)?;
    match value.downcast::<JsString>() {
        Some(text) => Ok(text.to_string_lossy()),
        None => type_error(vm, format!("`{name}` must be a string")),
    }
}

// Calendars and time zones

/// <https://tc39.es/proposal-temporal/#sec-temporal-gettemporalcalendarslotvaluewithisodefault>
fn calendar_of(vm: &mut Vm, object: Gc<Object>) -> Result<Calendar> {
    if let Some(calendar) = as_temporal(&object).and_then(Temporal::calendar) {
        return Ok(calendar.clone());
    }
    let key = vm.key_from_str("calendar");
    let value = vm.get(object, key)?;
    if value.is_undefined() {
        return Ok(Calendar::ISO);
    }
    to_calendar(vm, value)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalcalendaridentifier>
pub(super) fn to_calendar(vm: &mut Vm, value: Value) -> Result<Calendar> {
    if let Some(object) = value.downcast::<Object>()
        && let Some(calendar) = as_temporal(&object).and_then(Temporal::calendar)
    {
        return Ok(calendar.clone());
    }
    let Some(text) = value.downcast::<JsString>() else {
        let message = format!("{} is not a calendar", describe(value));
        return type_error(vm, message);
    };
    check(vm, text.to_string_lossy().parse())
}

/// Reads the argument of a constructor, which must be a name.
pub(super) fn calendar_argument(vm: &mut Vm, value: Value) -> Result<Calendar> {
    if value.is_undefined() {
        return Ok(Calendar::ISO);
    }
    let Some(text) = value.downcast::<JsString>() else {
        let message = format!("{} is not a calendar", describe(value));
        return type_error(vm, message);
    };
    check(vm, Calendar::try_from_utf16(text.units()))
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporaltimezoneidentifier>
pub(super) fn to_time_zone(vm: &mut Vm, value: Value) -> Result<TimeZone> {
    if let Some(object) = value.downcast::<Object>()
        && let Some(Temporal::ZonedDateTime(value)) = as_temporal(&object)
    {
        return Ok(*value.time_zone());
    }
    let Some(text) = value.downcast::<JsString>() else {
        let message = format!("{} is not a time zone", describe(value));
        return type_error(vm, message);
    };
    check(vm, TimeZone::try_from_utf16(text.units()))
}

// The types themselves

/// What an argument is, if not an object of `Temporal`.
enum Source {
    Object(Gc<Object>),
    Text(Gc<JsString>),
}

fn source(vm: &mut Vm, value: Value, class: &str) -> Result<Source> {
    if let Some(object) = value.downcast::<Object>() {
        return Ok(Source::Object(object));
    }
    if let Some(text) = value.downcast::<JsString>() {
        return Ok(Source::Text(text));
    }
    let message = format!("cannot convert {} to a `{class}`", describe(value));
    type_error(vm, message)
}

/// Checks that each unit appears once at most, which the library does not.
fn are_units_in_order(units: &[u16]) -> bool {
    let text = String::from_utf16_lossy(units).to_ascii_uppercase();
    let (date, time) = text.split_once('T').unwrap_or((&text, ""));
    [(date, "PYMWD"), (time, "HMS")]
        .iter()
        .all(|(text, order)| {
            let mut order = order.chars();
            let mut letters = text.chars().filter(char::is_ascii_alphabetic);
            letters.all(|letter| order.any(|next| next == letter))
        })
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalduration>
pub(super) fn to_duration(vm: &mut Vm, value: Value) -> Result<Duration> {
    let object = match source(vm, value, "Duration")? {
        Source::Object(object) => object,
        Source::Text(text) => {
            if !are_units_in_order(text.units()) {
                return range_error(vm, "the units of the duration are not in order");
            }
            return check(vm, Duration::from_utf16(text.units()));
        }
    };
    if let Some(Temporal::Duration(duration)) = as_temporal(&object) {
        return Ok(*duration);
    }
    let partial = duration_fields(vm, object)?;
    check(vm, Duration::from_partial_duration(partial))
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalpartialdurationrecord>
pub(super) fn duration_fields(vm: &mut Vm, object: Gc<Object>) -> Result<PartialDuration> {
    let mut partial = PartialDuration::empty();
    for name in [
        "days",
        "hours",
        "microseconds",
        "milliseconds",
        "minutes",
        "months",
        "nanoseconds",
        "seconds",
        "weeks",
        "years",
    ] {
        let key = vm.key_from_str(name);
        let value = vm.get(object, key)?;
        if value.is_undefined() {
            continue;
        }
        // Too large numbers become the limits, which are too large as well.
        let number = to_integer_if_integral(vm, value)?;
        match name {
            "days" => partial.days = Some(number as i64),
            "hours" => partial.hours = Some(number as i64),
            "microseconds" => partial.microseconds = Some(number as i128),
            "milliseconds" => partial.milliseconds = Some(number as i64),
            "minutes" => partial.minutes = Some(number as i64),
            "months" => partial.months = Some(number as i64),
            "nanoseconds" => partial.nanoseconds = Some(number as i128),
            "seconds" => partial.seconds = Some(number as i64),
            "weeks" => partial.weeks = Some(number as i64),
            _ => partial.years = Some(number as i64),
        }
    }
    if partial.is_empty() {
        return type_error(vm, "the object has none of the fields of a duration");
    }
    Ok(partial)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalinstant>
pub(super) fn to_instant(vm: &mut Vm, value: Value) -> Result<Instant> {
    if let Some(object) = value.downcast::<Object>() {
        match as_temporal(&object) {
            Some(Temporal::Instant(instant)) => return Ok(*instant),
            Some(Temporal::ZonedDateTime(value)) => return Ok(value.to_instant()),
            _ => {}
        }
    }
    let value = vm.to_primitive(value, Hint::String)?;
    let Some(text) = value.downcast::<JsString>() else {
        let message = format!("cannot convert {} to an `Instant`", describe(value));
        return type_error(vm, message);
    };
    {
        let units = units(vm, &text)?;
        check(vm, Instant::from_utf16(units))
    }
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporaldate>
pub(super) fn to_date(vm: &mut Vm, value: Value, options: Value) -> Result<PlainDate> {
    let date = match source(vm, value, "PlainDate")? {
        Source::Object(object) => match as_temporal(&object) {
            Some(Temporal::PlainDate(date)) => date.clone(),
            Some(Temporal::PlainDateTime(value)) => value.to_plain_date(),
            Some(Temporal::ZonedDateTime(value)) => value.to_plain_date(),
            _ => {
                let calendar = calendar_of(vm, object)?;
                let fields = Fields::read(vm, object, &calendar, &[DATE])?;
                let overflow = overflow(vm, options)?;
                return fields.date(vm, calendar, overflow);
            }
        },
        Source::Text(text) => {
            let units = units(vm, &text)?;
            check(vm, PlainDate::from_utf16(units))
        }?,
    };
    overflow(vm, options)?;
    Ok(date)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporaltime>
pub(super) fn to_time(vm: &mut Vm, value: Value, options: Value) -> Result<PlainTime> {
    let time = match source(vm, value, "PlainTime")? {
        Source::Object(object) => match as_temporal(&object) {
            Some(Temporal::PlainTime(time)) => *time,
            Some(Temporal::PlainDateTime(value)) => value.to_plain_time(),
            Some(Temporal::ZonedDateTime(value)) => value.to_plain_time(),
            _ => {
                let fields = Fields::read(vm, object, &Calendar::ISO, &[TIME])?;
                if fields.is_empty {
                    return type_error(vm, "the object has none of the fields of a time");
                }
                let overflow = overflow(vm, options)?;
                fields.check(vm, overflow)?;
                return check(vm, PlainTime::from_partial(fields.time, Some(overflow)));
            }
        },
        Source::Text(text) => {
            let mut units = units(vm, &text)?.to_vec();
            if is_surely_time(&units) {
                units.insert(0, u16::from(b'T'));
            }
            check(vm, PlainTime::from_utf16(&units))
        }?,
    };
    overflow(vm, options)?;
    Ok(time)
}

/// Like [`to_time`], for an argument that can be left out.
pub(super) fn to_optional_time(vm: &mut Vm, value: Value) -> Result<Option<PlainTime>> {
    if value.is_undefined() {
        return Ok(None);
    }
    to_time(vm, value, Value::UNDEFINED).map(Some)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporaldatetime>
pub(super) fn to_date_time(vm: &mut Vm, value: Value, options: Value) -> Result<PlainDateTime> {
    let result = match source(vm, value, "PlainDateTime")? {
        Source::Object(object) => match as_temporal(&object) {
            Some(Temporal::PlainDateTime(value)) => value.clone(),
            Some(Temporal::ZonedDateTime(value)) => value.to_plain_date_time(),
            Some(Temporal::PlainDate(date)) => {
                let result = date.to_plain_date_time(None);
                overflow(vm, options)?;
                return check(vm, result);
            }
            _ => {
                let calendar = calendar_of(vm, object)?;
                let fields = Fields::read(vm, object, &calendar, &[DATE, TIME])?;
                let overflow = overflow(vm, options)?;
                fields.require_date(vm)?;
                fields.check(vm, overflow)?;
                let mut partial = PartialDateTime::default();
                partial.fields.calendar_fields = fields.calendar;
                partial.fields.time = fields.time;
                partial.calendar = calendar;
                return check(vm, PlainDateTime::from_partial(partial, Some(overflow)));
            }
        },
        Source::Text(text) => {
            let units = units(vm, &text)?;
            check(vm, PlainDateTime::from_utf16(units))
        }?,
    };
    overflow(vm, options)?;
    Ok(result)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalyearmonth>
pub(super) fn to_year_month(vm: &mut Vm, value: Value, options: Value) -> Result<PlainYearMonth> {
    let result = match source(vm, value, "PlainYearMonth")? {
        Source::Object(object) => match as_temporal(&object) {
            Some(Temporal::PlainYearMonth(value)) => value.clone(),
            _ => {
                let calendar = calendar_of(vm, object)?;
                let fields = Fields::read(vm, object, &calendar, &[YEAR_MONTH])?;
                let overflow = overflow(vm, options)?;
                let partial = PartialYearMonth {
                    calendar_fields: fields.year_month(),
                    calendar,
                };
                return check(vm, PlainYearMonth::from_partial(partial, Some(overflow)));
            }
        },
        Source::Text(text) => {
            let units = units(vm, &text)?;
            check(vm, PlainYearMonth::from_utf16(units))
        }?,
    };
    overflow(vm, options)?;
    Ok(result)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalmonthday>
pub(super) fn to_month_day(vm: &mut Vm, value: Value, options: Value) -> Result<PlainMonthDay> {
    let result = match source(vm, value, "PlainMonthDay")? {
        Source::Object(object) => match as_temporal(&object) {
            Some(Temporal::PlainMonthDay(value)) => value.clone(),
            _ => {
                let calendar = calendar_of(vm, object)?;
                let mut fields = Fields::read(vm, object, &calendar, &[DATE])?;
                let overflow = overflow(vm, options)?;
                if calendar.is_iso() && fields.year.abs() > 100_000.0 {
                    // The year only tells whether there is a leap day, and has no limits.
                    fields.calendar.year = Some(2000 + (fields.year % 400.0) as i32);
                }
                let mut partial = PartialDate::new();
                partial.calendar_fields = fields.calendar;
                partial.calendar = calendar;
                return check(vm, PlainMonthDay::from_partial(partial, Some(overflow)));
            }
        },
        Source::Text(text) => {
            let units = units(vm, &text)?;
            check(vm, PlainMonthDay::from_utf16(units))
        }?,
    };
    overflow(vm, options)?;
    Ok(result)
}

/// <https://tc39.es/proposal-temporal/#sec-temporal-totemporalzoneddatetime>
pub(super) fn to_zoned(vm: &mut Vm, value: Value, options: Value) -> Result<ZonedDateTime> {
    let read = |vm: &mut Vm| {
        let options = options_object(vm, options)?;
        let disambiguation = disambiguation(vm, options)?;
        let offset = option(vm, options, "offset")?.unwrap_or(OffsetDisambiguation::Reject);
        let overflow = option(vm, options, "overflow")?.unwrap_or(Overflow::Constrain);
        Ok((disambiguation, offset, overflow))
    };
    match source(vm, value, "ZonedDateTime")? {
        Source::Object(object) => {
            if let Some(Temporal::ZonedDateTime(value)) = as_temporal(&object) {
                let value = value.clone();
                read(vm)?;
                return Ok(value);
            }
            let calendar = calendar_of(vm, object)?;
            let names = [DATE, TIME, &["offset", "timeZone"]];
            let fields = Fields::read(vm, object, &calendar, &names)?;
            if fields.time_zone.is_none() {
                return type_error(vm, "`timeZone` is missing");
            }
            let (disambiguation, offset, overflow) = read(vm)?;
            fields.zoned(vm, calendar, overflow, disambiguation, offset)
        }
        Source::Text(text) => {
            let parsed = check(vm, ParsedZonedDateTime::from_utf16(text.units()))?;
            let (disambiguation, offset, _) = read(vm)?;
            let result = ZonedDateTime::from_parsed(parsed, disambiguation, offset);
            check(vm, result)
        }
    }
}
