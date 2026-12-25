//! `Temporal`: <https://tc39.es/proposal-temporal/>
//!
//! The arithmetic is in the `temporal` crate, which follows the steps of the spec and
//! contains the time zone data. This module reads arguments, in the order that scripts can
//! observe, and wraps the results.

mod convert;

use std::cell::Cell;
use std::cmp::Ordering;

use num_bigint::BigInt;
use temporal::fields::{CalendarFields, DateTimeFields, ZonedDateTimeFields};
use temporal::options::{
    DisplayOffset, DisplayTimeZone, OffsetDisambiguation, Overflow, ToStringRoundingOptions,
};
use temporal::provider::TransitionDirection;
use temporal::{
    Calendar, Duration, Instant, PlainDate, PlainDateTime, PlainMonthDay, PlainTime,
    PlainYearMonth, Sign, TimeZone, TinyAsciiStr, ZonedDateTime,
};

pub(crate) use self::convert::to_duration;
use self::convert::*;
use crate::builtins::{Builtin, Result, arg};
use crate::cells::JsString;
use crate::error::ErrorKind;
use crate::object::{NativeFunction, Object, ObjectKind};
use crate::options::*;
use crate::property::Attributes;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// What an object of `Temporal` stands for. It never changes.
pub(crate) enum Temporal {
    Duration(Duration),
    Instant(Instant),
    PlainDate(PlainDate),
    PlainDateTime(PlainDateTime),
    PlainMonthDay(PlainMonthDay),
    PlainTime(PlainTime),
    PlainYearMonth(PlainYearMonth),
    ZonedDateTime(ZonedDateTime),
}

impl Temporal {
    fn calendar(&self) -> Option<&Calendar> {
        match self {
            Self::PlainDate(value) => Some(value.calendar()),
            Self::PlainDateTime(value) => Some(value.calendar()),
            Self::PlainMonthDay(value) => Some(value.calendar()),
            Self::PlainYearMonth(value) => Some(value.calendar()),
            Self::ZonedDateTime(value) => Some(value.calendar()),
            Self::Duration(_) | Self::Instant(_) | Self::PlainTime(_) => None,
        }
    }

    fn is_date_or_time(&self) -> bool {
        !matches!(self, Self::Duration(_) | Self::Instant(_))
    }
}

/// One of the classes.
trait Class: Clone {
    const NAME: &'static str;
    const PROTO: Proto;
    fn get(value: &Temporal) -> Option<&Self>;
    fn wrap(self) -> Temporal;
}

macro_rules! classes {
    ($($class:ident $proto:ident,)*) => {
        $(impl Class for $class {
            const NAME: &'static str = stringify!($class);
            const PROTO: Proto = Proto::$proto;

            fn get(value: &Temporal) -> Option<&Self> {
                match value {
                    Temporal::$class(value) => Some(value),
                    _ => None,
                }
            }

            fn wrap(self) -> Temporal {
                Temporal::$class(self)
            }
        })*
    };
}

classes! {
    Duration TemporalDuration,
    Instant TemporalInstant,
    PlainDate TemporalPlainDate,
    PlainDateTime TemporalPlainDateTime,
    PlainMonthDay TemporalPlainMonthDay,
    PlainTime TemporalPlainTime,
    PlainYearMonth TemporalPlainYearMonth,
    ZonedDateTime TemporalZonedDateTime,
}

/// Returns the value of `this`.
fn this_value<T: Class>(vm: &mut Vm, this: Value) -> Result<T> {
    let object = this.downcast::<Object>();
    let value = object.as_ref().and_then(|object| as_temporal(object));
    match value.and_then(T::get) {
        Some(value) => Ok(value.clone()),
        None => type_error(vm, format!("this method needs a `Temporal.{}`", T::NAME)),
    }
}

fn create<T: Class>(vm: &mut Vm, value: T) -> Result {
    let structure = vm.root_structure(Some(vm.proto(T::PROTO)));
    let kind = ObjectKind::Temporal(Box::new(value.wrap()));
    Ok(Value::from_cell(vm.alloc(Object::new(structure, kind))))
}

/// Wraps what the library returned.
fn finish<T: Class>(vm: &mut Vm, result: temporal::TemporalResult<T>) -> Result {
    let value = check(vm, result)?;
    create(vm, value)
}

fn text(vm: &mut Vm, result: temporal::TemporalResult<String>) -> Result {
    let text = check(vm, result)?;
    Ok(vm.new_string_from(&text))
}

fn ordering(value: Ordering) -> Value {
    Value::from_i32(value as i32)
}

fn new_bigint(vm: &mut Vm, value: i128) -> Result {
    vm.new_bigint(BigInt::from(value))
}

fn to_nanoseconds(vm: &mut Vm, value: Value) -> Result<i128> {
    let value = vm.to_bigint(value)?;
    match i128::try_from(&value.0) {
        Ok(value) => Ok(value),
        Err(_) => range_error(vm, "the time is out of range"),
    }
}

fn no_value_of(vm: &mut Vm, _: Value, _: &[Value]) -> Result {
    type_error(vm, "use `compare` to compare objects of `Temporal`")
}

// Results of getters

/// Something that a getter returns.
trait ToValue {
    fn to_value(self, vm: &mut Vm) -> Result;
}

macro_rules! numbers {
    ($($number:ty)*) => {
        $(impl ToValue for $number {
            fn to_value(self, _: &mut Vm) -> Result {
                Ok(Value::from_f64(self as f64))
            }
        })*
    };
}

numbers! { u8 u16 i32 i64 i128 f64 }

impl ToValue for bool {
    fn to_value(self, _: &mut Vm) -> Result {
        Ok(Value::from_bool(self))
    }
}

impl ToValue for &str {
    fn to_value(self, vm: &mut Vm) -> Result {
        Ok(vm.new_string_from(self))
    }
}

impl ToValue for String {
    fn to_value(self, vm: &mut Vm) -> Result {
        Ok(vm.new_string_from(&self))
    }
}

impl<const N: usize> ToValue for TinyAsciiStr<N> {
    fn to_value(self, vm: &mut Vm) -> Result {
        Ok(vm.new_string_from(&self))
    }
}

impl<T: ToValue> ToValue for Option<T> {
    fn to_value(self, vm: &mut Vm) -> Result {
        self.map_or(Ok(Value::UNDEFINED), |value| value.to_value(vm))
    }
}

macro_rules! getters {
    ($class:ty { $($name:literal: |$value:ident| $get:expr,)* }) => {
        [$((
            $name,
            (|vm: &mut Vm, this: Value, _: &[Value]| {
                let $value = this_value::<$class>(vm, this)?;
                $get.to_value(vm)
            }) as Builtin,
        ),)*]
    };
}

/// The getters of all classes with a year and a month.
macro_rules! year_month_getters {
    ($class:ty) => {
        getters!($class {
            "calendarId": |v| v.calendar().identifier(),
            "daysInMonth": |v| v.days_in_month(),
            "daysInYear": |v| v.days_in_year(),
            "era": |v| v.era(),
            "eraYear": |v| v.era_year(),
            "inLeapYear": |v| v.in_leap_year(),
            "month": |v| v.month(),
            "monthCode": |v| v.month_code().as_str(),
            "monthsInYear": |v| v.months_in_year(),
            "year": |v| v.year(),
        })
    };
}

macro_rules! day_getters {
    ($class:ty) => {
        getters!($class {
            "day": |v| v.day(),
            "dayOfWeek": |v| v.day_of_week(),
            "dayOfYear": |v| v.day_of_year(),
            "daysInWeek": |v| v.days_in_week(),
            "weekOfYear": |v| v.week_of_year(),
            "yearOfWeek": |v| v.year_of_week(),
        })
    };
}

macro_rules! time_getters {
    ($class:ty) => {
        getters!($class {
            "hour": |v| v.hour(),
            "microsecond": |v| v.microsecond(),
            "millisecond": |v| v.millisecond(),
            "minute": |v| v.minute(),
            "nanosecond": |v| v.nanosecond(),
            "second": |v| v.second(),
        })
    };
}

// Constructors

/// Converts the numbers for a constructor. Those that are missing become `default`, if there
/// is one.
fn integers<const N: usize>(
    vm: &mut Vm,
    args: &[Value],
    first: usize,
    default: Option<f64>,
) -> Result<[f64; N]> {
    let mut numbers = [0.0; N];
    for (i, number) in numbers.iter_mut().enumerate() {
        let value = arg(args, first + i);
        *number = match default {
            Some(default) if value.is_undefined() => default,
            _ => to_integer_with_truncation(vm, value)?,
        };
    }
    Ok(numbers)
}

/// Converts a number to a smaller type, which it has to fit in.
fn narrow<T: TryFrom<i64>>(vm: &mut Vm, number: f64) -> Result<T> {
    match T::try_from(number as i64) {
        Ok(number) => Ok(number),
        Err(_) => range_error(vm, "the number is out of range"),
    }
}

/// Converts the numbers of a time.
fn time_parts(vm: &mut Vm, parts: [f64; 6]) -> Result<(u8, u8, u8, u16, u16, u16)> {
    Ok((
        narrow(vm, parts[0])?,
        narrow(vm, parts[1])?,
        narrow(vm, parts[2])?,
        narrow(vm, parts[3])?,
        narrow(vm, parts[4])?,
        narrow(vm, parts[5])?,
    ))
}

fn new_duration(vm: &mut Vm, args: &[Value]) -> Result<Duration> {
    let mut parts = [0.0; 10];
    for (part, value) in parts.iter_mut().zip(args) {
        if !value.is_undefined() {
            *part = to_integer_if_integral(vm, *value)?;
        }
    }
    let result = Duration::new(
        parts[0] as i64,
        parts[1] as i64,
        parts[2] as i64,
        parts[3] as i64,
        parts[4] as i64,
        parts[5] as i64,
        parts[6] as i64,
        parts[7] as i64,
        parts[8] as i128,
        parts[9] as i128,
    );
    check(vm, result)
}

fn new_instant(vm: &mut Vm, args: &[Value]) -> Result<Instant> {
    let nanoseconds = to_nanoseconds(vm, arg(args, 0))?;
    check(vm, Instant::try_new(nanoseconds))
}

fn new_plain_date(vm: &mut Vm, args: &[Value]) -> Result<PlainDate> {
    let [year, month, day] = integers(vm, args, 0, None)?;
    let calendar = calendar_argument(vm, arg(args, 3))?;
    let (year, month, day) = (narrow(vm, year)?, narrow(vm, month)?, narrow(vm, day)?);
    check(vm, PlainDate::try_new(year, month, day, calendar))
}

fn new_plain_date_time(vm: &mut Vm, args: &[Value]) -> Result<PlainDateTime> {
    let [year, month, day] = integers(vm, args, 0, None)?;
    let time = integers(vm, args, 3, Some(0.0))?;
    let calendar = calendar_argument(vm, arg(args, 9))?;
    let (year, month, day) = (narrow(vm, year)?, narrow(vm, month)?, narrow(vm, day)?);
    let (hour, minute, second, ms, us, ns) = time_parts(vm, time)?;
    let result =
        PlainDateTime::try_new(year, month, day, hour, minute, second, ms, us, ns, calendar);
    check(vm, result)
}

fn new_plain_month_day(vm: &mut Vm, args: &[Value]) -> Result<PlainMonthDay> {
    let [month, day] = integers(vm, args, 0, None)?;
    let calendar = calendar_argument(vm, arg(args, 2))?;
    let [year] = integers(vm, args, 3, Some(1972.0))?;
    let (year, month, day) = (narrow(vm, year)?, narrow(vm, month)?, narrow(vm, day)?);
    let overflow = Overflow::Reject;
    let result = PlainMonthDay::new_with_overflow(month, day, calendar, overflow, Some(year));
    check(vm, result)
}

fn new_plain_time(vm: &mut Vm, args: &[Value]) -> Result<PlainTime> {
    let time = integers(vm, args, 0, Some(0.0))?;
    let (hour, minute, second, ms, us, ns) = time_parts(vm, time)?;
    check(vm, PlainTime::try_new(hour, minute, second, ms, us, ns))
}

fn new_plain_year_month(vm: &mut Vm, args: &[Value]) -> Result<PlainYearMonth> {
    let [year, month] = integers(vm, args, 0, None)?;
    let calendar = calendar_argument(vm, arg(args, 2))?;
    let [day] = integers(vm, args, 3, Some(1.0))?;
    let (year, month, day) = (narrow(vm, year)?, narrow(vm, month)?, narrow(vm, day)?);
    check(
        vm,
        PlainYearMonth::try_new(year, month, Some(day), calendar),
    )
}

fn new_zoned_date_time(vm: &mut Vm, args: &[Value]) -> Result<ZonedDateTime> {
    let nanoseconds = to_nanoseconds(vm, arg(args, 0))?;
    let Some(name) = arg(args, 1).downcast::<JsString>() else {
        return type_error(vm, "the time zone must be a string");
    };
    // The order of the checks is observable only through which error it is.
    let instant = check(vm, Instant::try_new(nanoseconds))?;
    let zone = check(
        vm,
        TimeZone::try_from_identifier_str(&name.to_string_lossy()),
    )?;
    let calendar = calendar_argument(vm, arg(args, 2))?;
    check(
        vm,
        ZonedDateTime::try_new_from_instant(instant, zone, calendar),
    )
}

impl Vm {
    pub(crate) fn install_temporal(&mut self) {
        let namespace = self.new_object(Some(self.realm.object_prototype));
        self.define_tag(namespace, "Temporal");
        let key = self.key_from_str("Temporal");
        let value = Value::from_cell(namespace);
        self.define(self.realm.global_object, key, value, Attributes::HIDDEN);

        self.temporal_class(namespace, 0, new_duration, &DURATION);
        self.temporal_class(namespace, 1, new_instant, &INSTANT);
        self.install_now(namespace);
        self.temporal_class(namespace, 3, new_plain_date, &PLAIN_DATE);
        self.temporal_class(namespace, 3, new_plain_date_time, &PLAIN_DATE_TIME);
        self.temporal_class(namespace, 2, new_plain_month_day, &PLAIN_MONTH_DAY);
        self.temporal_class(namespace, 0, new_plain_time, &PLAIN_TIME);
        self.temporal_class(namespace, 2, new_plain_year_month, &PLAIN_YEAR_MONTH);
        self.temporal_class(namespace, 2, new_zoned_date_time, &ZONED_DATE_TIME);
    }

    fn temporal_class<T: Class + 'static>(
        &mut self,
        namespace: pwjs_gc::Gc<Object>,
        length: u32,
        new: fn(&mut Vm, &[Value]) -> Result<T>,
        members: &Members,
    ) {
        let prototype = self.proto(T::PROTO);
        for getters in members.getters {
            self.define_getters(prototype, getters);
        }
        self.define_methods(prototype, members.methods);
        self.define_methods(prototype, &[("valueOf", 0, no_value_of)]);
        self.define_tag(prototype, &format!("Temporal.{}", T::NAME));
        let construct = move |vm: &mut Vm, this: Value, args: &[Value]| {
            let new_target = vm.take_new_target(this);
            if !this.is_empty() {
                return type_error(vm, format!("`Temporal.{}` needs `new`", T::NAME));
            }
            let value = new(vm, args)?;
            let prototype = vm.prototype_for(new_target, vm.proto(T::PROTO))?;
            let structure = vm.root_structure(Some(prototype));
            let kind = ObjectKind::Temporal(Box::new(value.wrap()));
            Ok(Value::from_cell(vm.alloc(Object::new(structure, kind))))
        };
        let class = self.new_native(NativeFunction {
            name: T::NAME.to_owned(),
            length,
            is_constructor: true,
            intrinsic: Cell::default(),
            call: Box::new(construct),
        });
        self.link_class(class, prototype);
        self.define_methods(class, members.statics);
        let key = self.key_from_str(T::NAME);
        self.define(namespace, key, Value::from_cell(class), Attributes::HIDDEN);
    }

    /// <https://tc39.es/proposal-temporal/#sec-temporal-now-object>
    fn install_now(&mut self, namespace: pwjs_gc::Gc<Object>) {
        let now = self.new_object(Some(self.realm.object_prototype));
        self.define_tag(now, "Temporal.Now");
        let methods: [(&str, u32, Builtin); 6] = [
            ("instant", 0, |vm, _, _| {
                finish(vm, temporal::Temporal::local_now().instant())
            }),
            ("plainDateISO", 0, |vm, _, args| {
                let now = zoned_now(vm, arg(args, 0))?;
                create(vm, now.to_plain_date())
            }),
            ("plainDateTimeISO", 0, |vm, _, args| {
                let now = zoned_now(vm, arg(args, 0))?;
                create(vm, now.to_plain_date_time())
            }),
            ("plainTimeISO", 0, |vm, _, args| {
                let now = zoned_now(vm, arg(args, 0))?;
                create(vm, now.to_plain_time())
            }),
            ("timeZoneId", 0, |vm, _, _| {
                text(vm, system_zone().identifier())
            }),
            ("zonedDateTimeISO", 0, |vm, _, args| {
                let now = zoned_now(vm, arg(args, 0))?;
                create(vm, now)
            }),
        ];
        self.define_methods(now, &methods);
        let key = self.key_from_str("Now");
        self.define(namespace, key, Value::from_cell(now), Attributes::HIDDEN);
    }

    /// `Date.prototype.toTemporalInstant`
    pub(crate) fn instant_from_ms(&mut self, ms: f64) -> Result {
        if ms.is_nan() {
            return Err(self.throw(ErrorKind::RangeError, "the date is not valid"));
        }
        finish(self, Instant::from_epoch_milliseconds(ms as i64))
    }
}

fn zoned_now(vm: &mut Vm, zone: Value) -> Result<ZonedDateTime> {
    let zone = if zone.is_undefined() {
        system_zone()
    } else {
        to_time_zone(vm, zone)?
    };
    let now = temporal::Temporal::local_now();
    check(vm, now.zoned_date_time_iso(Some(zone)))
}

/// <https://tc39.es/ecma262/#sec-systemtimezoneidentifier>
pub(crate) fn system_zone() -> TimeZone {
    let zone = temporal::Temporal::local_now().time_zone();
    zone.map_or_else(|_| TimeZone::utc(), with_primary_utc)
}

/// Calls all names of UTC the same, as the spec asks for. Linux often has `Etc/UTC`.
fn with_primary_utc(zone: TimeZone) -> TimeZone {
    let name = zone.identifier().unwrap_or_default();
    match name.strip_prefix("Etc/").unwrap_or(&name) {
        "UTC" | "UCT" | "Universal" | "Zulu" | "GMT" | "GMT0" | "GMT+0" | "GMT-0" | "Greenwich" => {
            TimeZone::utc()
        }
        _ => zone,
    }
}

/// What a class has besides its constructor.
struct Members {
    getters: &'static [&'static [(&'static str, Builtin)]],
    methods: &'static [(&'static str, u32, Builtin)],
    statics: &'static [(&'static str, u32, Builtin)],
}

// Things that all or most classes share

/// Converts a second operand like the static method `from`.
trait FromValue: Class {
    fn from_value(vm: &mut Vm, value: Value, options: Value) -> Result<Self>;
}

macro_rules! from_value {
    ($($class:ty => $convert:ident,)*) => {
        $(impl FromValue for $class {
            fn from_value(vm: &mut Vm, value: Value, options: Value) -> Result<Self> {
                $convert(vm, value, options)
            }
        })*
    };
}

from_value! {
    PlainDate => to_date,
    PlainDateTime => to_date_time,
    PlainMonthDay => to_month_day,
    PlainTime => to_time,
    PlainYearMonth => to_year_month,
    ZonedDateTime => to_zoned,
}

impl FromValue for Duration {
    fn from_value(vm: &mut Vm, value: Value, _: Value) -> Result<Self> {
        to_duration(vm, value)
    }
}

impl FromValue for Instant {
    fn from_value(vm: &mut Vm, value: Value, _: Value) -> Result<Self> {
        to_instant(vm, value)
    }
}

fn from<T: FromValue>(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let value = T::from_value(vm, arg(args, 0), arg(args, 1))?;
    create(vm, value)
}

/// Implements `compare`.
fn compare<T: FromValue>(
    vm: &mut Vm,
    args: &[Value],
    compare: impl Fn(&T, &T) -> Ordering,
) -> Result {
    let a = T::from_value(vm, arg(args, 0), Value::UNDEFINED)?;
    let b = T::from_value(vm, arg(args, 1), Value::UNDEFINED)?;
    Ok(ordering(compare(&a, &b)))
}

/// Implements `equals`.
fn equals<T: FromValue + PartialEq>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let value = this_value::<T>(vm, this)?;
    let other = T::from_value(vm, arg(args, 0), Value::UNDEFINED)?;
    Ok(Value::from_bool(value == other))
}

/// Implements `since` or `until`.
macro_rules! difference {
    ($class:ty, $method:ident) => {
        |vm, this, args| {
            let value = this_value::<$class>(vm, this)?;
            let other = <$class>::from_value(vm, arg(args, 0), Value::UNDEFINED)?;
            same_calendar(vm, &value.clone().wrap(), &other.clone().wrap())?;
            let settings = difference_settings(vm, arg(args, 1))?;
            finish(vm, value.$method(&other, settings))
        }
    };
}

fn same_calendar(vm: &mut Vm, a: &Temporal, b: &Temporal) -> Result<()> {
    if a.calendar() != b.calendar() {
        return range_error(vm, "the calendars differ");
    }
    Ok(())
}

/// Implements `add` or `subtract` for a class with a calendar.
macro_rules! arithmetic {
    ($class:ty, $method:ident) => {
        |vm, this, args| {
            let value = this_value::<$class>(vm, this)?;
            let duration = to_duration(vm, arg(args, 0))?;
            let overflow = overflow(vm, arg(args, 1))?;
            finish(vm, value.$method(&duration, overflow.into()))
        }
    };
}

/// Implements `add` or `subtract` for a class without a calendar.
macro_rules! plain_arithmetic {
    ($class:ty, $method:ident) => {
        |vm, this, args| {
            let value = this_value::<$class>(vm, this)?;
            let duration = to_duration(vm, arg(args, 0))?;
            finish(vm, value.$method(&duration))
        }
    };
}

macro_rules! round {
    ($class:ty) => {
        |vm, this, args| {
            let value = this_value::<$class>(vm, this)?;
            let options = rounding_options(vm, arg(args, 0))?;
            finish(vm, value.round(options))
        }
    };
}

/// Wraps an infallible conversion without arguments.
macro_rules! conversion {
    ($class:ty, $method:ident) => {
        |vm, this, _| {
            let value = this_value::<$class>(vm, this)?;
            create(vm, value.$method())
        }
    };
}

/// Implements `toJSON`.
macro_rules! plain_text {
    ($class:ty) => {
        |vm, this, _| {
            this_value::<$class>(vm, this)?;
            <$class>::to_text(vm, this, Value::UNDEFINED)
        }
    };
}

/// Implements `toLocaleString`.
macro_rules! locale_text {
    ($class:ty) => {
        |vm, this, args| {
            this_value::<$class>(vm, this)?;
            crate::intl::temporal_text(vm, this, args)
        }
    };
}

macro_rules! to_string {
    ($class:ty) => {
        |vm, this, args| <$class>::to_text(vm, this, arg(args, 0))
    };
}

trait ToText {
    /// Implements `toString`.
    fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result;
}

// Duration

const DURATION: Members = Members {
    getters: &[&getters!(Duration {
        "blank": |v| v.is_zero(),
        "days": |v| v.days(),
        "hours": |v| v.hours(),
        "microseconds": |v| v.microseconds(),
        "milliseconds": |v| v.milliseconds(),
        "minutes": |v| v.minutes(),
        "months": |v| v.months(),
        "nanoseconds": |v| v.nanoseconds(),
        "seconds": |v| v.seconds(),
        "sign": |v| match v.sign() {
            Sign::Positive => 1,
            Sign::Zero => 0,
            Sign::Negative => -1,
        },
        "weeks": |v| v.weeks(),
        "years": |v| v.years(),
    })],
    methods: &[
        ("abs", 0, conversion!(Duration, abs)),
        ("add", 1, plain_arithmetic!(Duration, add)),
        ("negated", 0, conversion!(Duration, negated)),
        ("round", 1, |vm, this, args| {
            let duration = this_value::<Duration>(vm, this)?;
            let (options, relative_to) = duration_rounding(vm, arg(args, 0))?;
            finish(vm, duration.round(options, relative_to))
        }),
        ("subtract", 1, plain_arithmetic!(Duration, subtract)),
        ("toJSON", 0, plain_text!(Duration)),
        ("toLocaleString", 0, |vm, this, args| {
            let duration = this_value::<Duration>(vm, this)?;
            crate::intl::duration_text(vm, &duration, args)
        }),
        ("toString", 0, to_string!(Duration)),
        ("total", 1, |vm, this, args| {
            let duration = this_value::<Duration>(vm, this)?;
            let options = options_or_text(vm, arg(args, 0), "unit")?;
            let relative_to = relative_to(vm, options)?;
            let Some(unit) = exact_unit(vm, options, "unit")? else {
                return range_error(vm, "`unit` is missing");
            };
            let total = check(vm, duration.total(unit, relative_to))?;
            Ok(Value::from_f64(total.as_inner()))
        }),
        ("with", 1, |vm, this, args| {
            let duration = this_value::<Duration>(vm, this)?;
            let Some(object) = arg(args, 0).downcast::<Object>() else {
                return type_error(vm, "the changes must be an object");
            };
            let mut partial = duration_fields(vm, object)?;
            macro_rules! fill {
                ($($field:ident)*) => {
                    $(partial.$field = partial.$field.or(Some(duration.$field()));)*
                };
            }
            fill!(years months weeks days hours minutes seconds);
            fill!(milliseconds microseconds nanoseconds);
            finish(vm, Duration::from_partial_duration(partial))
        }),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| {
            let a = to_duration(vm, arg(args, 0))?;
            let b = to_duration(vm, arg(args, 1))?;
            let options = options_object(vm, arg(args, 2))?;
            let relative_to = relative_to(vm, options)?;
            check(vm, a.compare(&b, relative_to)).map(ordering)
        }),
        ("from", 1, from::<Duration>),
    ],
};

impl ToText for Duration {
    fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result {
        let duration = this_value::<Self>(vm, this)?;
        let options = options_object(vm, options)?;
        let precision = precision(vm, options)?;
        let options = time_text_options(vm, options, precision)?;
        text(vm, duration.as_temporal_string(options))
    }
}

// Instant

const INSTANT: Members = Members {
    getters: &[&[
        ("epochMilliseconds", |vm, this, _| {
            let instant = this_value::<Instant>(vm, this)?;
            instant.epoch_milliseconds().to_value(vm)
        }),
        ("epochNanoseconds", |vm, this, _| {
            let instant = this_value::<Instant>(vm, this)?;
            new_bigint(vm, instant.as_i128())
        }),
    ]],
    methods: &[
        ("add", 1, plain_arithmetic!(Instant, add)),
        ("equals", 1, equals::<Instant>),
        ("round", 1, round!(Instant)),
        ("since", 1, difference!(Instant, since)),
        ("subtract", 1, plain_arithmetic!(Instant, subtract)),
        ("toJSON", 0, plain_text!(Instant)),
        ("toLocaleString", 0, locale_text!(Instant)),
        ("toString", 0, to_string!(Instant)),
        ("toZonedDateTimeISO", 1, |vm, this, args| {
            let instant = this_value::<Instant>(vm, this)?;
            let zone = to_time_zone(vm, arg(args, 0))?;
            finish(vm, instant.to_zoned_date_time_iso(zone))
        }),
        ("until", 1, difference!(Instant, until)),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| compare(vm, args, Instant::cmp)),
        ("from", 1, from::<Instant>),
        ("fromEpochMilliseconds", 1, |vm, _, args| {
            let ms = vm.to_number(arg(args, 0))?;
            if ms.trunc() != ms || !ms.is_finite() {
                return range_error(vm, "the number must be an integer");
            }
            finish(vm, Instant::from_epoch_milliseconds(ms as i64))
        }),
        ("fromEpochNanoseconds", 1, |vm, _, args| {
            let nanoseconds = to_nanoseconds(vm, arg(args, 0))?;
            finish(vm, Instant::try_new(nanoseconds))
        }),
    ],
};

impl ToText for Instant {
    fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result {
        let instant = this_value::<Self>(vm, this)?;
        let options = options_object(vm, options)?;
        let precision = precision(vm, options)?;
        let rounding = time_text_options(vm, options, precision)?;
        let zone = get_option(vm, options, "timeZone")?;
        let zone = if zone.is_undefined() {
            None
        } else {
            Some(to_time_zone(vm, zone)?)
        };
        text(vm, instant.to_ixdtf_string(zone, rounding))
    }
}

// PlainDate

const PLAIN_DATE: Members = Members {
    getters: &[&year_month_getters!(PlainDate), &day_getters!(PlainDate)],
    methods: &[
        ("add", 1, arithmetic!(PlainDate, add)),
        ("equals", 1, equals::<PlainDate>),
        ("since", 1, difference!(PlainDate, since)),
        ("subtract", 1, arithmetic!(PlainDate, subtract)),
        ("toJSON", 0, plain_text!(PlainDate)),
        ("toLocaleString", 0, locale_text!(PlainDate)),
        ("toPlainDateTime", 0, |vm, this, args| {
            let date = this_value::<PlainDate>(vm, this)?;
            let time = to_optional_time(vm, arg(args, 0))?;
            finish(vm, date.to_plain_date_time(time))
        }),
        ("toPlainMonthDay", 0, |vm, this, _| {
            let date = this_value::<PlainDate>(vm, this)?;
            finish(vm, date.to_plain_month_day())
        }),
        ("toPlainYearMonth", 0, |vm, this, _| {
            let date = this_value::<PlainDate>(vm, this)?;
            finish(vm, date.to_plain_year_month())
        }),
        ("toString", 0, to_string!(PlainDate)),
        ("toZonedDateTime", 1, |vm, this, args| {
            let date = this_value::<PlainDate>(vm, this)?;
            let item = arg(args, 0);
            let object = item.downcast::<Object>();
            let object = object
                .filter(|object| !matches!(as_temporal(object), Some(Temporal::ZonedDateTime(_))));
            let (mut zone, mut time) = (item, None);
            if let Some(object) = object {
                let key = vm.key_from_str("timeZone");
                let value = vm.get(object, key)?;
                if !value.is_undefined() {
                    zone = value;
                    let parsed = to_time_zone(vm, zone)?;
                    let key = vm.key_from_str("plainTime");
                    let value = vm.get(object, key)?;
                    time = to_optional_time(vm, value)?;
                    return finish(vm, date.to_zoned_date_time(parsed, time));
                }
            }
            let zone = to_time_zone(vm, zone)?;
            finish(vm, date.to_zoned_date_time(zone, time))
        }),
        ("until", 1, difference!(PlainDate, until)),
        ("with", 1, |vm, this, args| {
            let date = this_value::<PlainDate>(vm, this)?;
            let fields = Fields::read_changes(vm, arg(args, 0), date.calendar(), &[DATE])?;
            let overflow = overflow(vm, arg(args, 1))?;
            finish(vm, date.with(fields.calendar, Some(overflow)))
        }),
        ("withCalendar", 1, |vm, this, args| {
            let date = this_value::<PlainDate>(vm, this)?;
            let calendar = to_calendar(vm, arg(args, 0))?;
            create(vm, date.with_calendar(calendar))
        }),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| {
            compare(vm, args, PlainDate::compare_iso)
        }),
        ("from", 1, from::<PlainDate>),
    ],
};

/// Implements `toString` for the classes where only the calendar is optional.
macro_rules! date_text {
    ($($class:ty)*) => {
        $(impl ToText for $class {
            fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result {
                let value = this_value::<Self>(vm, this)?;
                let options = options_object(vm, options)?;
                let calendar = display_calendar(vm, options)?;
                text(vm, Ok(value.to_ixdtf_string(calendar)))
            }
        })*
    };
}

date_text! { PlainDate PlainMonthDay PlainYearMonth }

// PlainDateTime

const PLAIN_DATE_TIME: Members = Members {
    getters: &[
        &year_month_getters!(PlainDateTime),
        &day_getters!(PlainDateTime),
        &time_getters!(PlainDateTime),
    ],
    methods: &[
        ("add", 1, arithmetic!(PlainDateTime, add)),
        ("equals", 1, equals::<PlainDateTime>),
        ("round", 1, round!(PlainDateTime)),
        ("since", 1, difference!(PlainDateTime, since)),
        ("subtract", 1, arithmetic!(PlainDateTime, subtract)),
        ("toJSON", 0, plain_text!(PlainDateTime)),
        ("toLocaleString", 0, locale_text!(PlainDateTime)),
        ("toPlainDate", 0, conversion!(PlainDateTime, to_plain_date)),
        ("toPlainTime", 0, conversion!(PlainDateTime, to_plain_time)),
        ("toString", 0, to_string!(PlainDateTime)),
        ("toZonedDateTime", 1, |vm, this, args| {
            let value = this_value::<PlainDateTime>(vm, this)?;
            let zone = to_time_zone(vm, arg(args, 0))?;
            let options = options_object(vm, arg(args, 1))?;
            let disambiguation = disambiguation(vm, options)?;
            finish(vm, value.to_zoned_date_time(zone, disambiguation))
        }),
        ("until", 1, difference!(PlainDateTime, until)),
        ("with", 1, |vm, this, args| {
            let value = this_value::<PlainDateTime>(vm, this)?;
            let names = [DATE, TIME];
            let fields = Fields::read_changes(vm, arg(args, 0), value.calendar(), &names)?;
            let overflow = overflow(vm, arg(args, 1))?;
            fields.check(vm, overflow)?;
            let changes = DateTimeFields::new()
                .with_partial_date(fields.calendar)
                .with_partial_time(fields.time);
            finish(vm, value.with(changes, Some(overflow)))
        }),
        ("withCalendar", 1, |vm, this, args| {
            let value = this_value::<PlainDateTime>(vm, this)?;
            let calendar = to_calendar(vm, arg(args, 0))?;
            create(vm, value.with_calendar(calendar))
        }),
        ("withPlainTime", 0, |vm, this, args| {
            let value = this_value::<PlainDateTime>(vm, this)?;
            let time = to_optional_time(vm, arg(args, 0))?;
            finish(vm, value.with_time(time))
        }),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| {
            compare(vm, args, PlainDateTime::compare_iso)
        }),
        ("from", 1, from::<PlainDateTime>),
    ],
};

impl ToText for PlainDateTime {
    fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result {
        let value = this_value::<Self>(vm, this)?;
        let options = options_object(vm, options)?;
        let calendar = display_calendar(vm, options)?;
        let precision = precision(vm, options)?;
        let rounding = time_text_options(vm, options, precision)?;
        text(vm, value.to_ixdtf_string(rounding, calendar))
    }
}

// PlainMonthDay

const PLAIN_MONTH_DAY: Members = Members {
    getters: &[&getters!(PlainMonthDay {
        "calendarId": |v| v.calendar().identifier(),
        "day": |v| v.day(),
        "monthCode": |v| v.month_code().as_str(),
    })],
    methods: &[
        ("equals", 1, equals::<PlainMonthDay>),
        ("toJSON", 0, plain_text!(PlainMonthDay)),
        ("toLocaleString", 0, locale_text!(PlainMonthDay)),
        ("toPlainDate", 1, |vm, this, args| {
            let value = this_value::<PlainMonthDay>(vm, this)?;
            let fields = other_fields(vm, arg(args, 0), value.calendar(), "year")?;
            finish(vm, value.to_plain_date(Some(fields)))
        }),
        ("toString", 0, to_string!(PlainMonthDay)),
        ("with", 1, |vm, this, args| {
            let value = this_value::<PlainMonthDay>(vm, this)?;
            let fields = Fields::read_changes(vm, arg(args, 0), value.calendar(), &[DATE])?;
            let overflow = overflow(vm, arg(args, 1))?;
            finish(vm, value.with(fields.calendar, Some(overflow)))
        }),
    ],
    statics: &[("from", 1, from::<PlainMonthDay>)],
};

/// Reads what is missing to make a date.
fn other_fields(
    vm: &mut Vm,
    value: Value,
    calendar: &Calendar,
    name: &'static str,
) -> Result<CalendarFields> {
    let Some(object) = value.downcast::<Object>() else {
        return type_error(vm, "the argument must be an object");
    };
    Ok(Fields::read(vm, object, calendar, &[&[name]])?.calendar)
}

// PlainTime

const PLAIN_TIME: Members = Members {
    getters: &[&time_getters!(PlainTime)],
    methods: &[
        ("add", 1, plain_arithmetic!(PlainTime, add)),
        ("equals", 1, equals::<PlainTime>),
        ("round", 1, round!(PlainTime)),
        ("since", 1, difference!(PlainTime, since)),
        ("subtract", 1, plain_arithmetic!(PlainTime, subtract)),
        ("toJSON", 0, plain_text!(PlainTime)),
        ("toLocaleString", 0, locale_text!(PlainTime)),
        ("toString", 0, to_string!(PlainTime)),
        ("until", 1, difference!(PlainTime, until)),
        ("with", 1, |vm, this, args| {
            let time = this_value::<PlainTime>(vm, this)?;
            let fields = Fields::read_changes(vm, arg(args, 0), &Calendar::ISO, &[TIME])?;
            let overflow = overflow(vm, arg(args, 1))?;
            fields.check(vm, overflow)?;
            finish(vm, time.with(fields.time, Some(overflow)))
        }),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| {
            compare(vm, args, PlainTime::cmp)
        }),
        ("from", 1, from::<PlainTime>),
    ],
};

impl ToText for PlainTime {
    fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result {
        let time = this_value::<Self>(vm, this)?;
        let options = options_object(vm, options)?;
        let precision = precision(vm, options)?;
        let rounding: ToStringRoundingOptions = time_text_options(vm, options, precision)?;
        text(vm, time.to_ixdtf_string(rounding))
    }
}

// PlainYearMonth

const PLAIN_YEAR_MONTH: Members = Members {
    getters: &[&year_month_getters!(PlainYearMonth)],
    methods: &[
        ("add", 1, arithmetic!(PlainYearMonth, add)),
        ("equals", 1, equals::<PlainYearMonth>),
        ("since", 1, difference!(PlainYearMonth, since)),
        ("subtract", 1, arithmetic!(PlainYearMonth, subtract)),
        ("toJSON", 0, plain_text!(PlainYearMonth)),
        ("toLocaleString", 0, locale_text!(PlainYearMonth)),
        ("toPlainDate", 1, |vm, this, args| {
            let value = this_value::<PlainYearMonth>(vm, this)?;
            let fields = other_fields(vm, arg(args, 0), value.calendar(), "day")?;
            finish(vm, value.to_plain_date(Some(fields)))
        }),
        ("toString", 0, to_string!(PlainYearMonth)),
        ("until", 1, difference!(PlainYearMonth, until)),
        ("with", 1, |vm, this, args| {
            let value = this_value::<PlainYearMonth>(vm, this)?;
            let names = [YEAR_MONTH];
            let fields = Fields::read_changes(vm, arg(args, 0), value.calendar(), &names)?;
            let overflow = overflow(vm, arg(args, 1))?;
            finish(vm, value.with(fields.year_month(), Some(overflow)))
        }),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| {
            compare(vm, args, PlainYearMonth::compare_iso)
        }),
        ("from", 1, from::<PlainYearMonth>),
    ],
};

// ZonedDateTime

const ZONED_DATE_TIME: Members = Members {
    getters: &[
        &year_month_getters!(ZonedDateTime),
        &day_getters!(ZonedDateTime),
        &time_getters!(ZonedDateTime),
        &getters!(ZonedDateTime {
            "epochMilliseconds": |v| v.epoch_milliseconds(),
            "offset": |v| v.offset(),
            "offsetNanoseconds": |v| v.offset_nanoseconds(),
        }),
        &[
            ("epochNanoseconds", |vm, this, _| {
                let value = this_value::<ZonedDateTime>(vm, this)?;
                new_bigint(vm, value.to_instant().as_i128())
            }),
            ("hoursInDay", |vm, this, _| {
                let value = this_value::<ZonedDateTime>(vm, this)?;
                check(vm, value.hours_in_day())?.to_value(vm)
            }),
            ("timeZoneId", |vm, this, _| {
                let value = this_value::<ZonedDateTime>(vm, this)?;
                text(vm, value.time_zone().identifier())
            }),
        ],
    ],
    methods: &[
        ("add", 1, arithmetic!(ZonedDateTime, add)),
        ("equals", 1, |vm, this, args| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            let other = to_zoned(vm, arg(args, 0), Value::UNDEFINED)?;
            check(vm, value.equals(&other)).map(Value::from_bool)
        }),
        ("getTimeZoneTransition", 1, |vm, this, args| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            let options = options_or_text(vm, arg(args, 0), "direction")?;
            let direction = option::<TransitionDirection>(vm, options, "direction")?;
            let Some(direction) = direction else {
                return range_error(vm, "`direction` is missing");
            };
            match check(vm, value.get_time_zone_transition(direction))? {
                Some(transition) => create(vm, transition),
                None => Ok(Value::NULL),
            }
        }),
        ("round", 1, round!(ZonedDateTime)),
        ("since", 1, difference!(ZonedDateTime, since)),
        ("startOfDay", 0, |vm, this, _| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            finish(vm, value.start_of_day())
        }),
        ("subtract", 1, arithmetic!(ZonedDateTime, subtract)),
        ("toInstant", 0, conversion!(ZonedDateTime, to_instant)),
        ("toJSON", 0, plain_text!(ZonedDateTime)),
        ("toLocaleString", 0, locale_text!(ZonedDateTime)),
        ("toPlainDate", 0, conversion!(ZonedDateTime, to_plain_date)),
        (
            "toPlainDateTime",
            0,
            conversion!(ZonedDateTime, to_plain_date_time),
        ),
        ("toPlainTime", 0, conversion!(ZonedDateTime, to_plain_time)),
        ("toString", 0, to_string!(ZonedDateTime)),
        ("until", 1, difference!(ZonedDateTime, until)),
        ("with", 1, |vm, this, args| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            let names = [DATE, TIME, &["offset"]];
            let fields = Fields::read_changes(vm, arg(args, 0), value.calendar(), &names)?;
            let options = options_object(vm, arg(args, 1))?;
            let disambiguation = disambiguation(vm, options)?;
            let offset = option(vm, options, "offset")?.unwrap_or(OffsetDisambiguation::Prefer);
            let overflow = option(vm, options, "overflow")?.unwrap_or(Overflow::Constrain);
            fields.check(vm, overflow)?;
            let mut changes = ZonedDateTimeFields::new();
            changes.calendar_fields = fields.calendar;
            changes.time = fields.time;
            changes.offset = fields.offset;
            let (disambiguation, offset) = (Some(disambiguation), Some(offset));
            finish(
                vm,
                value.with(changes, disambiguation, offset, Some(overflow)),
            )
        }),
        ("withCalendar", 1, |vm, this, args| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            let calendar = to_calendar(vm, arg(args, 0))?;
            create(vm, value.with_calendar(calendar))
        }),
        ("withPlainTime", 0, |vm, this, args| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            let time = to_optional_time(vm, arg(args, 0))?;
            finish(vm, value.with_plain_time(time))
        }),
        ("withTimeZone", 1, |vm, this, args| {
            let value = this_value::<ZonedDateTime>(vm, this)?;
            let zone = to_time_zone(vm, arg(args, 0))?;
            finish(vm, value.with_timezone(zone))
        }),
    ],
    statics: &[
        ("compare", 2, |vm, _, args| {
            compare(vm, args, ZonedDateTime::compare_instant)
        }),
        ("from", 1, from::<ZonedDateTime>),
    ],
};

impl ToText for ZonedDateTime {
    fn to_text(vm: &mut Vm, this: Value, options: Value) -> Result {
        let value = this_value::<Self>(vm, this)?;
        let options = options_object(vm, options)?;
        let calendar = display_calendar(vm, options)?;
        let precision = precision(vm, options)?;
        let offset = option(vm, options, "offset")?.unwrap_or(DisplayOffset::Auto);
        let rounding = time_text_options(vm, options, precision)?;
        let zone = option(vm, options, "timeZoneName")?.unwrap_or(DisplayTimeZone::Auto);
        text(vm, value.to_ixdtf_string(offset, zone, calendar, rounding))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_utc() {
        let name = |name| {
            let zone = TimeZone::try_from_identifier_str(name).unwrap();
            with_primary_utc(zone).identifier().unwrap()
        };
        for alias in ["UTC", "Etc/UTC", "Etc/GMT", "GMT", "Etc/UCT"] {
            assert_eq!(name(alias), "UTC", "{alias}");
        }
        assert_eq!(name("Europe/London"), "Europe/London");
        assert_eq!(name("+00:00"), "+00:00");
    }
}
