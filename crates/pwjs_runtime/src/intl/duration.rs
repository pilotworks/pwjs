//! `Intl.DurationFormat`: <https://tc39.es/ecma402/#durationformat-objects>

use fixed_decimal::Decimal;
use icu::locale::Locale;
use temporal::{Duration, Sign};

use super::list::ListFormat;
use super::locale::{Keyword, canonical_locales, resolve_locale};
use super::number::{Digits, Number, NumberFormat, Style};
use super::number::{default_numbering_system, numbering_system_is_known};
use super::type_option;
use super::{
    Class, Members, Pieces, Properties, choice, number_option, read_locale_matcher, this_object,
};
use crate::builtins::{Result, arg};
use crate::options::*;
use crate::value::Value;
use crate::vm::Vm;

/// The names with what the display option of each is called.
const UNITS: [(&str, &str); 10] = [
    ("years", "yearsDisplay"),
    ("months", "monthsDisplay"),
    ("weeks", "weeksDisplay"),
    ("days", "daysDisplay"),
    ("hours", "hoursDisplay"),
    ("minutes", "minutesDisplay"),
    ("seconds", "secondsDisplay"),
    ("milliseconds", "millisecondsDisplay"),
    ("microseconds", "microsecondsDisplay"),
    ("nanoseconds", "nanosecondsDisplay"),
];
const HOURS: usize = 4;
const MINUTES: usize = 5;
const SECONDS: usize = 6;

pub(super) struct DurationFormat {
    locale: String,
    data: Locale,
    numbering_system: String,
    style: &'static str,
    /// The style of each unit, and whether to always show it. `"fractional"` belongs to the
    /// unit before.
    units: [(&'static str, bool); 10],
    fractional_digits: Option<i16>,
}

impl DurationFormat {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        let requested = canonical_locales(vm, arg(args, 0))?;
        let options = options_object(vm, arg(args, 1))?;
        read_locale_matcher(vm, options)?;
        let system = type_option(vm, options, "numberingSystem")?;
        let mut keywords = [Keyword::new("nu", system, &numbering_system_is_known)];
        let resolved = resolve_locale(&requested, &mut keywords);
        let [system] = keywords;
        let system = system.value;
        let styles = ["long", "short", "narrow", "digital"];
        let style = choice(vm, options, "style", &styles)?.unwrap_or("short");
        let mut units = [("", false); 10];
        let mut previous = "";
        for (index, unit) in units.iter_mut().enumerate() {
            *unit = read_unit(vm, options, index, style, previous)?;
            if index >= HOURS {
                previous = unit.0;
            }
        }
        let digits = number_option(vm, options, "fractionalDigits", 0.0, 9.0)?;
        Ok(Self {
            numbering_system: system.unwrap_or_else(|| default_numbering_system(&resolved.data)),
            locale: resolved.name,
            data: resolved.data,
            style,
            units,
            fractional_digits: digits.map(|digits| digits as i16),
        })
    }

    /// <https://tc39.es/ecma402/#sec-partitiondurationformatpattern>
    fn format(&self, duration: &Duration) -> Vec<(super::Piece, Option<&'static str>)> {
        let values: [i128; 10] = [
            duration.years().into(),
            duration.months().into(),
            duration.weeks().into(),
            duration.days().into(),
            duration.hours().into(),
            duration.minutes().into(),
            duration.seconds().into(),
            duration.milliseconds().into(),
            duration.microseconds(),
            duration.nanoseconds(),
        ];
        let is_negative = duration.sign() == Sign::Negative;
        let mut groups: Vec<Vec<(super::Piece, Option<&'static str>)>> = Vec::new();
        let mut joins = false;
        let mut shows_sign = true;
        for (index, (style, is_always)) in self.units.iter().enumerate() {
            let (style, is_always) = (*style, *is_always);
            if style == "fractional" {
                break;
            }
            let mut digits = Digits::integer(1, (0, 0), "trunc");
            let mut value = Decimal::from(values[index]);
            let is_last = (SECONDS..9).contains(&index) && self.units[index + 1].0 == "fractional";
            if is_last {
                // The smaller units become the fraction.
                let mut total = 0;
                for value in &values[index..] {
                    total = total * 1000 + value;
                }
                value = Decimal::from(total);
                value.absolute.multiply_pow10(-3 * (9 - index as i16));
                let range = self
                    .fractional_digits
                    .map_or((0, 9), |count| (count, count));
                digits = Digits::integer(1, range, "trunc");
            }
            let is_zero = value.absolute.is_zero();
            let needs_minutes = index == MINUTES
                && joins
                && (self.units[SECONDS].1 || values[SECONDS..].iter().any(|value| *value != 0));
            if is_zero && !is_always && !needs_minutes {
                continue;
            }
            let is_numeric = matches!(style, "numeric" | "2-digit");
            if style == "2-digit" {
                digits.set_min_integer(2);
            }
            let mut format = NumberFormat::plain(self.data.clone(), digits, !is_numeric);
            let name = UNITS[index].0.trim_end_matches('s');
            if !is_numeric {
                format.style = Style::Unit {
                    unit: name.to_owned(),
                    display: style,
                };
            }
            if !shows_sign {
                format.sign_display = "never";
            } else if is_zero && is_negative {
                value.set_sign(fixed_decimal::Sign::Negative);
            }
            shows_sign = false;
            let pieces = format.format(&Number::Finite(value));
            let pieces = pieces.0.into_iter().map(|piece| (piece, Some(name)));
            if joins {
                let group = groups.last_mut().expect("something came before");
                let mut separator = Pieces::default();
                separator.push("literal", ":");
                group.extend(separator.0.into_iter().map(|piece| (piece, None)));
                group.extend(pieces);
            } else {
                groups.push(pieces.collect());
            }
            joins |= is_numeric;
            if is_last {
                break;
            }
        }
        let texts: Vec<String> = groups
            .iter()
            .map(|group| group.iter().map(|(piece, _)| piece.text.as_str()).collect())
            .collect();
        let style = match self.style {
            "digital" => "short",
            style => style,
        };
        let list = ListFormat::for_units(self.data.clone(), style).format(&texts);
        let mut groups = groups.into_iter();
        let mut result = Vec::new();
        for piece in list.0 {
            match piece.kind {
                "element" => result.extend(groups.next().unwrap_or_default()),
                _ => result.push((piece, None)),
            }
        }
        result
    }
}

/// <https://tc39.es/ecma402/#sec-getdurationunitoptions>
fn read_unit(
    vm: &mut Vm,
    options: Options,
    index: usize,
    base: &str,
    previous: &str,
) -> Result<(&'static str, bool)> {
    let (unit, display) = UNITS[index];
    let styles: &[&str] = match index {
        0..HOURS => &["long", "short", "narrow"],
        HOURS..=SECONDS => &["long", "short", "narrow", "numeric", "2-digit"],
        _ => &["long", "short", "narrow", "numeric"],
    };
    let after_numeric = matches!(previous, "fractional" | "numeric" | "2-digit");
    let mut is_always = true;
    let style = choice(vm, options, unit, styles)?;
    let mut style = style.unwrap_or_else(|| {
        if base == "digital" {
            is_always = (HOURS..=SECONDS).contains(&index);
            if index < HOURS { "short" } else { "numeric" }
        } else if after_numeric {
            is_always = matches!(index, MINUTES | SECONDS);
            "numeric"
        } else {
            is_always = false;
            match base {
                "long" => "long",
                "narrow" => "narrow",
                _ => "short",
            }
        }
    });
    if style == "numeric" && index > SECONDS {
        style = "fractional";
        is_always = false;
    }
    if let Some(value) = choice(vm, options, display, &["auto", "always"])? {
        is_always = value == "always";
    }
    // <https://tc39.es/ecma402/#sec-validatedurationunitstyle>
    let is_valid = match previous {
        _ if style == "fractional" && is_always => false,
        "fractional" => style == "fractional",
        "numeric" | "2-digit" => matches!(style, "fractional" | "numeric" | "2-digit"),
        _ => true,
    };
    if !is_valid {
        return range_error(
            vm,
            format!("the style of `{unit}` does not fit the other units"),
        );
    }
    if matches!(index, MINUTES | SECONDS) && matches!(previous, "numeric" | "2-digit") {
        style = "2-digit";
    }
    Ok((style, is_always))
}

/// Reads a duration, which has to be an object or a string.
fn duration(vm: &mut Vm, args: &[Value]) -> Result<Duration> {
    crate::temporal::to_duration(vm, arg(args, 0))
}

pub(super) const MEMBERS: Members = Members {
    getters: &[],
    methods: &[
        ("format", 1, |vm, this, args| {
            let object = this_object::<DurationFormat>(vm, this)?;
            let duration = duration(vm, args)?;
            let pieces = DurationFormat::of(&object).format(&duration);
            let text: String = pieces.into_iter().map(|(piece, _)| piece.text).collect();
            Ok(vm.new_string_from(&text))
        }),
        ("formatToParts", 1, |vm, this, args| {
            let object = this_object::<DurationFormat>(vm, this)?;
            let duration = duration(vm, args)?;
            let pieces = DurationFormat::of(&object).format(&duration);
            let (pieces, units): (Vec<_>, Vec<_>) = pieces.into_iter().unzip();
            Ok(Pieces(pieces).to_array_named(vm, |index| Some(("unit", units[index]?))))
        }),
        ("resolvedOptions", 0, |vm, this, _| {
            let object = this_object::<DurationFormat>(vm, this)?;
            let format = DurationFormat::of(&object);
            let result = Properties::new(vm);
            result.text(vm, "locale", &format.locale);
            result.text(vm, "numberingSystem", &format.numbering_system);
            result.text(vm, "style", format.style);
            for ((unit, display), (style, is_always)) in UNITS.iter().zip(&format.units) {
                let style = if *style == "fractional" {
                    "numeric"
                } else {
                    style
                };
                result.text(vm, unit, style);
                result.text(vm, display, if *is_always { "always" } else { "auto" });
            }
            if let Some(digits) = format.fractional_digits {
                result.push(vm, "fractionalDigits", Value::from_i32(digits.into()));
            }
            Ok(result.finish())
        }),
    ],
};

/// `Temporal.Duration.prototype.toLocaleString`
pub(crate) fn duration_text(vm: &mut Vm, duration: &Duration, args: &[Value]) -> Result {
    let format = DurationFormat::new(vm, args)?;
    let pieces = format.format(duration);
    let text: String = pieces.into_iter().map(|(piece, _)| piece.text).collect();
    Ok(vm.new_string_from(&text))
}
