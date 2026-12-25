//! `Intl.RelativeTimeFormat`: <https://tc39.es/ecma402/#relativetimeformat-objects>

use icu::experimental::relativetime::options::Numeric;
use icu::experimental::relativetime::{RelativeTimeFormatter, RelativeTimeFormatterOptions};
use icu::locale::Locale;

use super::locale::{Keyword, canonical_locales, resolve_locale};
use super::number::{Digits, Number, NumberFormat};
use super::number::{default_numbering_system, numbering_system_is_known};
use super::type_option;
use super::{Class, Members, Pieces, choice, coerce_options, read_locale_matcher, this_object};
use crate::builtins::{Result, arg};
use crate::options::*;
use crate::value::Value;
use crate::vm::Vm;

const UNITS: [&str; 8] = [
    "second", "minute", "hour", "day", "week", "month", "quarter", "year",
];

pub(super) struct RelativeTimeFormat {
    locale: String,
    data: Locale,
    numbering_system: String,
    style: &'static str,
    numeric: &'static str,
}

impl RelativeTimeFormat {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        let requested = canonical_locales(vm, arg(args, 0))?;
        let options = coerce_options(vm, arg(args, 1))?;
        read_locale_matcher(vm, options)?;
        let system = type_option(vm, options, "numberingSystem")?;
        let mut keywords = [Keyword::new("nu", system, &numbering_system_is_known)];
        let resolved = resolve_locale(&requested, &mut keywords);
        let [system] = keywords;
        let system = system.value;
        let style = choice(vm, options, "style", &["long", "short", "narrow"])?;
        let numeric = choice(vm, options, "numeric", &["always", "auto"])?;
        Ok(Self {
            numbering_system: system.unwrap_or_else(|| default_numbering_system(&resolved.data)),
            locale: resolved.name,
            data: resolved.data,
            style: style.unwrap_or("long"),
            numeric: numeric.unwrap_or("always"),
        })
    }

    fn formatter(&self, unit: &str) -> RelativeTimeFormatter {
        let options = RelativeTimeFormatterOptions::default().with_numeric(match self.numeric {
            "auto" => Numeric::Auto,
            _ => Numeric::Always,
        });
        let prefs = (&self.data).into();
        let formatter = match (self.style, unit) {
            ("long", "second") => RelativeTimeFormatter::try_new_long_second(prefs, options),
            ("long", "minute") => RelativeTimeFormatter::try_new_long_minute(prefs, options),
            ("long", "hour") => RelativeTimeFormatter::try_new_long_hour(prefs, options),
            ("long", "day") => RelativeTimeFormatter::try_new_long_day(prefs, options),
            ("long", "week") => RelativeTimeFormatter::try_new_long_week(prefs, options),
            ("long", "month") => RelativeTimeFormatter::try_new_long_month(prefs, options),
            ("long", "quarter") => RelativeTimeFormatter::try_new_long_quarter(prefs, options),
            ("long", "year") => RelativeTimeFormatter::try_new_long_year(prefs, options),
            ("short", "second") => RelativeTimeFormatter::try_new_short_second(prefs, options),
            ("short", "minute") => RelativeTimeFormatter::try_new_short_minute(prefs, options),
            ("short", "hour") => RelativeTimeFormatter::try_new_short_hour(prefs, options),
            ("short", "day") => RelativeTimeFormatter::try_new_short_day(prefs, options),
            ("short", "week") => RelativeTimeFormatter::try_new_short_week(prefs, options),
            ("short", "month") => RelativeTimeFormatter::try_new_short_month(prefs, options),
            ("short", "quarter") => RelativeTimeFormatter::try_new_short_quarter(prefs, options),
            ("short", "year") => RelativeTimeFormatter::try_new_short_year(prefs, options),
            ("narrow", "second") => RelativeTimeFormatter::try_new_narrow_second(prefs, options),
            ("narrow", "minute") => RelativeTimeFormatter::try_new_narrow_minute(prefs, options),
            ("narrow", "hour") => RelativeTimeFormatter::try_new_narrow_hour(prefs, options),
            ("narrow", "day") => RelativeTimeFormatter::try_new_narrow_day(prefs, options),
            ("narrow", "week") => RelativeTimeFormatter::try_new_narrow_week(prefs, options),
            ("narrow", "month") => RelativeTimeFormatter::try_new_narrow_month(prefs, options),
            ("narrow", "quarter") => RelativeTimeFormatter::try_new_narrow_quarter(prefs, options),
            _ => RelativeTimeFormatter::try_new_narrow_year(prefs, options),
        };
        formatter.expect("there is data for every locale")
    }

    /// Returns the pieces. Those of the number have the unit.
    /// <https://tc39.es/ecma402/#sec-PartitionRelativeTimePattern>
    fn format(&self, number: f64, unit: &str) -> (Pieces, Pieces, Pieces) {
        let Number::Finite(decimal) = Number::from_f64(number) else {
            unreachable!("the caller checked");
        };
        let is_zero = decimal.absolute.is_zero();
        let decimal = match self.numeric {
            // Both zeros are `now`.
            "auto" if is_zero => fixed_decimal::Decimal::from(0),
            _ => decimal,
        };
        let digits = Digits::integer(1, (0, 3), "halfExpand");
        let rounded = digits.round(&decimal);
        let mut absolute = rounded.clone();
        absolute.set_sign(fixed_decimal::Sign::None);
        let shown = NumberFormat::plain(self.data.clone(), digits, true);
        let shown = shown.format(&Number::Finite(absolute));
        let text = self.formatter(unit).format(rounded).to_string();
        let (mut before, mut after) = (Pieces::default(), Pieces::default());
        match text.split_once(&shown.text()) {
            Some((start, end)) => {
                before.push("literal", start);
                after.push("literal", end);
                (before, shown, after)
            }
            // A word such as `yesterday`.
            None => {
                before.push("literal", &text);
                (before, Pieces::default(), after)
            }
        }
    }
}

/// Reads the arguments of the methods.
fn arguments(vm: &mut Vm, args: &[Value]) -> Result<(f64, &'static str)> {
    let number = vm.to_number(arg(args, 0))?;
    let unit = vm.to_js_string(arg(args, 1))?.to_string_lossy();
    // <https://tc39.es/ecma402/#sec-singularrelativetimeunit>
    let singular = unit.strip_suffix('s').unwrap_or(&unit);
    let Some(unit) = UNITS.into_iter().find(|known| *known == singular) else {
        return range_error(vm, format!("`{unit}` is not a unit of time"));
    };
    if !number.is_finite() {
        return range_error(vm, "the number must be finite");
    }
    Ok((number, unit))
}

pub(super) const MEMBERS: Members = Members {
    getters: &[],
    methods: &[
        ("format", 2, |vm, this, args| {
            let object = this_object::<RelativeTimeFormat>(vm, this)?;
            let (number, unit) = arguments(vm, args)?;
            let (a, b, c) = RelativeTimeFormat::of(&object).format(number, unit);
            Ok(vm.new_string_from(&[a.text(), b.text(), c.text()].concat()))
        }),
        ("formatToParts", 2, |vm, this, args| {
            let object = this_object::<RelativeTimeFormat>(vm, this)?;
            let (number, unit) = arguments(vm, args)?;
            let (before, shown, after) = RelativeTimeFormat::of(&object).format(number, unit);
            let count = before.0.len();
            let numbers = count..count + shown.0.len();
            let all = Pieces([before.0, shown.0, after.0].concat());
            Ok(all.to_array_named(vm, |index| {
                numbers.contains(&index).then_some(("unit", unit))
            }))
        }),
        ("resolvedOptions", 0, |vm, this, _| {
            let object = this_object::<RelativeTimeFormat>(vm, this)?;
            let format = RelativeTimeFormat::of(&object);
            let properties = [
                ("locale", vm.new_string_from(&format.locale)),
                ("style", vm.new_string_from(format.style)),
                ("numeric", vm.new_string_from(format.numeric)),
                (
                    "numberingSystem",
                    vm.new_string_from(&format.numbering_system),
                ),
            ];
            Ok(vm.object_of(&properties))
        }),
    ],
};
