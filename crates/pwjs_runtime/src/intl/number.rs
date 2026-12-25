//! `Intl.NumberFormat`: <https://tc39.es/ecma402/#numberformat-objects>

use fixed_decimal::{Decimal, RoundingIncrement, SignedRoundingMode, UnsignedRoundingMode};
use icu::decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu::decimal::{CompactDecimalFormatter, DecimalFormatter};
use icu::experimental::dimension::currency::CurrencyType;
use icu::experimental::dimension::currency::formatter::CurrencyFormatter;
use icu::experimental::dimension::currency::options::{CurrencyFormatterOptions, CurrencyUsage};
use icu::experimental::dimension::percent::formatter::PercentFormatter;
use icu::locale::Locale;
use icu::plurals::{PluralCategory, PluralRules};

use super::locale::{
    Keyword, NUMBERING_SYSTEMS, canonical_locales, currency_digits, resolve_locale,
};
use super::{
    Class, Members, Pieces, choice, coerce_options, collect, kept_function, number_option,
};
use super::{Properties, check_number, read_locale_matcher, this_object, type_option, unwrapped};
use crate::builtins::{Result, arg};
use crate::cells::{JsBigInt, JsString};
use crate::convert::Hint;
use crate::object::{Object, ObjectKind};
use crate::options::*;
use crate::value::Value;
use crate::vm::Vm;

/// The simple units that ECMA-402 allows.
pub(super) const UNITS: &str = "acre bit byte celsius centimeter day degree fahrenheit \
    fluid-ounce foot gallon gigabit gigabyte gram hectare hour inch kilobit kilobyte kilogram \
    kilometer liter megabit megabyte meter microsecond mile mile-scandinavian milliliter \
    millimeter millisecond minute month nanosecond ounce percent petabyte pound second stone \
    terabit terabyte week yard year";

/// The currencies that are in use.
pub(super) const CURRENCIES: &str = "AED AFN ALL AMD ANG AOA ARS AUD AWG AZN BAM BBD BDT BGN BHD BIF BMD BND BOB BRL BSD \
    BTN BWP BYN BZD CAD CDF CHF CLP CNY COP CRC CUC CUP CVE CZK DJF DKK DOP DZD EGP ERN \
    ETB EUR FJD FKP GBP GEL GHS GIP GMD GNF GTQ GYD HKD HNL HRK HTG HUF IDR ILS INR IQD \
    IRR ISK JMD JOD JPY KES KGS KHR KMF KPW KRW KWD KYD KZT LAK LBP LKR LRD LSL LYD MAD \
    MDL MGA MKD MMK MNT MOP MRU MUR MVR MWK MXN MYR MZN NAD NGN NIO NOK NPR NZD OMR PAB \
    PEN PGK PHP PKR PLN PYG QAR RON RSD RUB RWF SAR SBD SCR SDG SEK SGD SHP SLE SLL SOS \
    SRD SSP STN SVC SYP SZL THB TJS TMT TND TOP TRY TTD TWD TZS UAH UGX USD UYU UZS VES \
    VND VUV WST XAF XCD XCG XDR XOF XPF XSU YER ZAR ZMW ZWG ZWL";

/// Names and patterns of units from CLDR. See `docs/decisions.md`.
const UNIT_PATTERNS: &str = include_str!("units.txt");

/// A number, a BigInt, or the digits of a string.
/// <https://tc39.es/ecma402/#intl-mathematical-value>
#[derive(Clone, Debug)]
pub(super) enum Number {
    Finite(Decimal),
    Infinite { is_negative: bool },
    NaN,
}

impl Number {
    pub fn from_f64(number: f64) -> Self {
        if number.is_nan() {
            return Self::NaN;
        }
        if number.is_infinite() {
            let is_negative = number < 0.0;
            return Self::Infinite { is_negative };
        }
        // The shortest digits that stand for the number, as JS prints it.
        let text = format!("{number:e}");
        Self::Finite(Decimal::try_from_str(&text).expect("it is a number"))
    }

    fn is_negative(&self) -> bool {
        match self {
            Self::Finite(decimal) => decimal.sign() == fixed_decimal::Sign::Negative,
            Self::Infinite { is_negative } => *is_negative,
            Self::NaN => false,
        }
    }
}

/// <https://tc39.es/ecma402/#sec-tointlmathematicalvalue>
pub(super) fn to_number(vm: &mut Vm, value: Value) -> Result<Number> {
    let value = vm.to_primitive(value, Hint::Number)?;
    if let Some(bigint) = value.downcast::<JsBigInt>() {
        let decimal = Decimal::try_from_str(&bigint.0.to_string());
        return match decimal {
            Ok(decimal) => Ok(Number::Finite(decimal)),
            Err(_) => range_error(vm, "the BigInt is too big to format"),
        };
    }
    if let Some(text) = value.downcast::<JsString>() {
        let text = text.to_string_lossy();
        let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        let is_decimal = text.contains(|c: char| c.is_ascii_digit())
            && text
                .bytes()
                .all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c));
        // Only what is a finite number in JS as well.
        if is_decimal && vm.to_number(value)?.is_finite() {
            return Ok(parse_decimal(text));
        }
    }
    Ok(Number::from_f64(vm.to_number(value)?))
}

/// Parses a string that is a valid number, with all of its digits.
fn parse_decimal(text: &str) -> Number {
    let is_negative = text.starts_with('-');
    let (digits, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let digits = digits.trim_start_matches(['+', '-']);
    // The library wants digits on both sides of the point.
    let digits = match digits.split_once('.') {
        Some((integer, fraction)) => {
            let or_zero = |digits: &str| if digits.is_empty() { "0" } else { digits }.to_owned();
            format!("{}.{}", or_zero(integer), or_zero(fraction))
        }
        None => digits.to_owned(),
    };
    let sign = if is_negative { "-" } else { "" };
    let exponent = exponent.trim_start_matches('+');
    match Decimal::try_from_str(&format!("{sign}{digits}e{exponent}")) {
        Ok(mut decimal) => {
            decimal.absolute.trim_start();
            Number::Finite(decimal)
        }
        Err(_)
            if exponent.starts_with('-') || digits.bytes().all(|c| !matches!(c, b'1'..=b'9')) =>
        {
            Number::Finite(Decimal::try_from_str(&format!("{sign}0")).expect("that is valid"))
        }
        Err(_) => Number::Infinite { is_negative },
    }
}

// Digits

/// How many digits to show.
#[derive(Clone, Debug)]
enum Rounding {
    Fraction {
        min: i16,
        max: i16,
    },
    Significant {
        min: i16,
        max: i16,
    },
    /// Whichever of the two gives more or less precision.
    Both {
        fraction: (i16, i16),
        significant: (i16, i16),
        prefers_more: bool,
    },
}

/// The options about digits, which `PluralRules` has as well.
#[derive(Clone, Debug)]
pub(super) struct Digits {
    min_integer: i16,
    rounding: Rounding,
    increment: u16,
    mode: &'static str,
    /// `"auto"` for combinations without a name of their own.
    priority: &'static str,
    trailing_zeros: &'static str,
}

const INCREMENTS: [u16; 15] = [
    1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
];

const MODES: [&str; 9] = [
    "ceil",
    "floor",
    "expand",
    "trunc",
    "halfCeil",
    "halfFloor",
    "halfExpand",
    "halfTrunc",
    "halfEven",
];

impl Digits {
    /// <https://tc39.es/ecma402/#sec-setnfdigitoptions>
    pub fn read(
        vm: &mut Vm,
        options: Options,
        default: (i16, i16),
        is_compact: bool,
    ) -> Result<Self> {
        let (default_min, mut default_max) = default;
        let min_integer = number_option(vm, options, "minimumIntegerDigits", 1.0, 21.0)?;
        let min_fraction = get_option(vm, options, "minimumFractionDigits")?;
        let max_fraction = get_option(vm, options, "maximumFractionDigits")?;
        let min_significant = get_option(vm, options, "minimumSignificantDigits")?;
        let max_significant = get_option(vm, options, "maximumSignificantDigits")?;
        let increment = number_option(vm, options, "roundingIncrement", 1.0, 5000.0)?;
        let increment = increment.unwrap_or(1.0) as u16;
        if !INCREMENTS.contains(&increment) {
            return range_error(vm, "`roundingIncrement` is not one of the allowed numbers");
        }
        let mode = choice(vm, options, "roundingMode", &MODES)?.unwrap_or("halfExpand");
        let priorities = ["auto", "morePrecision", "lessPrecision"];
        let priority = choice(vm, options, "roundingPriority", &priorities)?.unwrap_or("auto");
        let zeros = ["auto", "stripIfInteger"];
        let trailing_zeros = choice(vm, options, "trailingZeroDisplay", &zeros)?;
        if increment != 1 {
            default_max = default_min;
        }

        let has_significant = !min_significant.is_undefined() || !max_significant.is_undefined();
        let has_fraction = !min_fraction.is_undefined() || !max_fraction.is_undefined();
        let needs_significant = priority != "auto" || has_significant;
        let needs_fraction =
            priority != "auto" || !(needs_significant || (!has_fraction && is_compact));
        let mut significant = (1, 21);
        if needs_significant && has_significant {
            let name = "minimumSignificantDigits";
            let min = check_number(vm, min_significant, name, 1.0, 21.0)?.unwrap_or(1.0);
            let name = "maximumSignificantDigits";
            let max = check_number(vm, max_significant, name, min, 21.0)?.unwrap_or(21.0);
            significant = (min as i16, max as i16);
        }
        let mut fraction = (default_min, default_max);
        if needs_fraction && has_fraction {
            let min = check_number(vm, min_fraction, "minimumFractionDigits", 0.0, 100.0)?;
            let max = check_number(vm, max_fraction, "maximumFractionDigits", 0.0, 100.0)?;
            fraction = match (min.map(|min| min as i16), max.map(|max| max as i16)) {
                (Some(min), Some(max)) if min > max => {
                    return range_error(vm, "`minimumFractionDigits` is more than the maximum");
                }
                (Some(min), Some(max)) => (min, max),
                (Some(min), None) => (min, default_max.max(min)),
                (None, Some(max)) => (default_min.min(max), max),
                (None, None) => fraction,
            };
        }
        let mut shown_priority = priority;
        let rounding = if !needs_significant && !needs_fraction {
            shown_priority = "morePrecision";
            Rounding::Both {
                fraction: (0, 0),
                significant: (1, 2),
                prefers_more: true,
            }
        } else if priority != "auto" {
            Rounding::Both {
                fraction,
                significant,
                prefers_more: priority == "morePrecision",
            }
        } else if has_significant {
            let (min, max) = significant;
            Rounding::Significant { min, max }
        } else {
            let (min, max) = fraction;
            Rounding::Fraction { min, max }
        };
        if increment != 1 {
            let Rounding::Fraction { min, max } = rounding else {
                let message = "`roundingIncrement` only works with fraction digits";
                return type_error(vm, message);
            };
            if min != max {
                let message = "`roundingIncrement` needs a fixed number of fraction digits";
                return range_error(vm, message);
            }
        }
        Ok(Self {
            min_integer: min_integer.unwrap_or(1.0) as i16,
            rounding,
            increment,
            mode,
            priority: shown_priority,
            trailing_zeros: trailing_zeros.unwrap_or("auto"),
        })
    }

    pub fn set_min_integer(&mut self, count: i16) {
        self.min_integer = count;
    }

    /// Digits with a number of them after the point.
    pub fn integer(min_integer: i16, fraction: (i16, i16), mode: &'static str) -> Self {
        let (min, max) = fraction;
        Self {
            min_integer,
            rounding: Rounding::Fraction { min, max },
            increment: 1,
            mode,
            priority: "auto",
            trailing_zeros: "auto",
        }
    }

    pub fn round(&self, number: &Decimal) -> Decimal {
        let mut number = match &self.rounding {
            Rounding::Fraction { min, max } => self.to_fraction(number, (*min, *max)),
            Rounding::Significant { min, max } => self.to_significant(number, (*min, *max)).0,
            Rounding::Both {
                fraction,
                significant,
                prefers_more,
            } => {
                let (precise, magnitude) = self.to_significant(number, *significant);
                if (magnitude <= -fraction.1) == *prefers_more {
                    precise
                } else {
                    self.to_fraction(number, *fraction)
                }
            }
        };
        if self.trailing_zeros == "stripIfInteger" {
            number.absolute.trim_end_if_integer();
        }
        number.absolute.pad_start(self.min_integer);
        number
    }

    fn round_at(&self, number: &mut Decimal, position: i16) {
        use SignedRoundingMode as Signed;
        use UnsignedRoundingMode as Unsigned;
        let mode = match self.mode {
            "ceil" => Signed::Ceil,
            "floor" => Signed::Floor,
            "expand" => Signed::Unsigned(Unsigned::Expand),
            "trunc" => Signed::Unsigned(Unsigned::Trunc),
            "halfCeil" => Signed::HalfCeil,
            "halfFloor" => Signed::HalfFloor,
            "halfTrunc" => Signed::Unsigned(Unsigned::HalfTrunc),
            "halfEven" => Signed::Unsigned(Unsigned::HalfEven),
            _ => Signed::Unsigned(Unsigned::HalfExpand),
        };
        let (mut increment, mut position) = (self.increment, position);
        while increment.is_multiple_of(10) {
            increment /= 10;
            position += 1;
        }
        let increment = match increment {
            2 => RoundingIncrement::MultiplesOf2,
            5 => RoundingIncrement::MultiplesOf5,
            25 => RoundingIncrement::MultiplesOf25,
            _ => RoundingIncrement::MultiplesOf1,
        };
        number.round_with_mode_and_increment(position, mode, increment);
    }

    /// <https://tc39.es/ecma402/#sec-torawfixed>
    fn to_fraction(&self, number: &Decimal, (min, max): (i16, i16)) -> Decimal {
        let mut number = number.clone();
        self.round_at(&mut number, -max);
        number.absolute.trim_end();
        number.absolute.trim_start();
        number.absolute.pad_end(-min);
        number
    }

    /// Also returns the position of the last digit that counts.
    /// <https://tc39.es/ecma402/#sec-torawprecision>
    fn to_significant(&self, number: &Decimal, (min, max): (i16, i16)) -> (Decimal, i16) {
        let mut number = number.clone();
        let start = |number: &Decimal| match number.absolute.is_zero() {
            true => 0,
            false => number.absolute.nonzero_magnitude_start(),
        };
        let position = start(&number) - max + 1;
        self.round_at(&mut number, position);
        number.absolute.trim_end();
        number.absolute.trim_start();
        number.absolute.pad_end((start(&number) - min + 1).min(0));
        (number, position)
    }

    /// Adds the first part of what `resolvedOptions` shows.
    pub fn add_counts(&self, vm: &mut Vm, object: &Properties) {
        let mut push = |name, count: i16| object.push(vm, name, Value::from_i32(count.into()));
        push("minimumIntegerDigits", self.min_integer);
        let (fraction, significant) = match self.rounding {
            Rounding::Fraction { min, max } => (Some((min, max)), None),
            Rounding::Significant { min, max } => (None, Some((min, max))),
            Rounding::Both {
                fraction,
                significant,
                ..
            } => (Some(fraction), Some(significant)),
        };
        if let Some((min, max)) = fraction {
            push("minimumFractionDigits", min);
            push("maximumFractionDigits", max);
        }
        if let Some((min, max)) = significant {
            push("minimumSignificantDigits", min);
            push("maximumSignificantDigits", max);
        }
    }

    /// Adds the second part.
    pub fn add_rounding(&self, vm: &mut Vm, object: &Properties) {
        let increment = Value::from_i32(self.increment.into());
        object.push(vm, "roundingIncrement", increment);
        object.text(vm, "roundingMode", self.mode);
        object.text(vm, "roundingPriority", self.priority);
        object.text(vm, "trailingZeroDisplay", self.trailing_zeros);
    }
}

// The formatter

#[derive(Clone, Debug)]
pub(super) enum Style {
    Decimal,
    Percent,
    Currency {
        code: String,
        display: &'static str,
        sign: &'static str,
    },
    Unit {
        unit: String,
        display: &'static str,
    },
}

#[derive(Clone)]
pub(super) struct NumberFormat {
    pub locale: String,
    pub data: Locale,
    pub numbering_system: String,
    pub style: Style,
    pub digits: Digits,
    pub notation: &'static str,
    pub compact_display: &'static str,
    /// `"false"` for none.
    pub grouping: &'static str,
    pub sign_display: &'static str,
}

/// Returns the numbering system that a locale uses by itself.
pub(super) fn default_numbering_system(locale: &Locale) -> String {
    let base = Locale::from(locale.id.clone());
    let formatter = DecimalFormatter::try_new((&base).into(), Default::default());
    let zero = formatter.map(|formatter| formatter.format_to_string(&Decimal::from(0)));
    let zero = zero.unwrap_or_default();
    let name = match zero.chars().next() {
        Some('٠') => "arab",
        Some('۰') => "arabext",
        Some('०') => "deva",
        Some('০') => "beng",
        Some('၀') => "mymr",
        Some('༠') => "tibt",
        Some('𞤐') | Some('𞥐') => "adlm",
        Some('᱐') => "olck",
        Some('𑄶') => "cakm",
        Some('੦') => "guru",
        Some('꯰') => "mtei",
        Some('߀') => "nkoo",
        _ => "latn",
    };
    name.to_owned()
}

pub(super) fn numbering_system_is_known(name: &str) -> bool {
    NUMBERING_SYSTEMS.contains(&name)
}

/// <https://tc39.es/ecma402/#sec-iswellformedunitidentifier>
fn is_unit(unit: &str) -> bool {
    let is_simple = |unit: &str| UNITS.split_whitespace().any(|known| known == unit);
    match unit.split_once("-per-") {
        Some((numerator, denominator)) => is_simple(numerator) && is_simple(denominator),
        None => is_simple(unit),
    }
}

impl NumberFormat {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        Self::with(vm, arg(args, 0), arg(args, 1))
    }

    /// <https://tc39.es/ecma402/#sec-intl.numberformat>
    pub fn with(vm: &mut Vm, locales: Value, options: Value) -> Result<Self> {
        let requested = canonical_locales(vm, locales)?;
        let options = coerce_options(vm, options)?;
        read_locale_matcher(vm, options)?;
        let system = type_option(vm, options, "numberingSystem")?;
        let mut keywords = [Keyword::new("nu", system, &numbering_system_is_known)];
        let resolved = resolve_locale(&requested, &mut keywords);
        let [system] = keywords;
        let numbering_system = system.value;
        let numbering_system =
            numbering_system.unwrap_or_else(|| default_numbering_system(&resolved.data));

        // <https://tc39.es/ecma402/#sec-setnumberformatunitoptions>
        let styles = ["decimal", "percent", "currency", "unit"];
        let style = choice(vm, options, "style", &styles)?.unwrap_or("decimal");
        let currency = parse_option(vm, options, "currency", |text| {
            let is_valid = text.len() == 3 && text.bytes().all(|c| c.is_ascii_alphabetic());
            is_valid.then(|| text.to_ascii_uppercase())
        })?;
        if currency.is_none() && style == "currency" {
            return type_error(vm, "`currency` is missing");
        }
        let displays = ["code", "symbol", "narrowSymbol", "name"];
        let currency_display = choice(vm, options, "currencyDisplay", &displays)?;
        let currency_sign = choice(vm, options, "currencySign", &["standard", "accounting"])?;
        let unit = parse_option(vm, options, "unit", |text| {
            is_unit(text).then(|| text.to_owned())
        })?;
        if unit.is_none() && style == "unit" {
            return type_error(vm, "`unit` is missing");
        }
        let unit_display = choice(vm, options, "unitDisplay", &["short", "narrow", "long"])?;
        let style = match style {
            "percent" => Style::Percent,
            "currency" => Style::Currency {
                code: currency.expect("just checked"),
                display: currency_display.unwrap_or("symbol"),
                sign: currency_sign.unwrap_or("standard"),
            },
            "unit" => Style::Unit {
                unit: unit.expect("just checked"),
                display: unit_display.unwrap_or("short"),
            },
            _ => Style::Decimal,
        };

        let notations = ["standard", "scientific", "engineering", "compact"];
        let notation = choice(vm, options, "notation", &notations)?.unwrap_or("standard");
        let default = match &style {
            Style::Currency { code, .. } if notation == "standard" => {
                let digits = currency_digits(code).into();
                (digits, digits)
            }
            Style::Percent => (0, 0),
            _ => (0, 3),
        };
        let is_compact = notation == "compact";
        let digits = Digits::read(vm, options, default, is_compact)?;
        let compact_display = choice(vm, options, "compactDisplay", &["short", "long"])?;
        let grouping = read_grouping(vm, options)?;
        let default = if is_compact { "min2" } else { "auto" };
        let signs = ["auto", "never", "always", "exceptZero", "negative"];
        let sign_display = choice(vm, options, "signDisplay", &signs)?.unwrap_or("auto");
        Ok(Self {
            locale: resolved.name,
            data: resolved.data,
            numbering_system,
            style,
            digits,
            notation,
            compact_display: compact_display.unwrap_or("short"),
            grouping: grouping.unwrap_or(default),
            sign_display,
        })
    }

    /// Creates one for the numbers in other formats.
    pub fn plain(data: Locale, digits: Digits, has_groups: bool) -> Self {
        Self {
            locale: String::new(),
            data,
            numbering_system: String::new(),
            style: Style::Decimal,
            digits,
            notation: "standard",
            compact_display: "short",
            grouping: if has_groups { "auto" } else { "false" },
            sign_display: "auto",
        }
    }

    fn decimal_formatter(&self, grouping: GroupingStrategy) -> DecimalFormatter {
        let mut options = DecimalFormatterOptions::default();
        options.grouping_strategy = Some(grouping);
        let formatter = DecimalFormatter::try_new((&self.data).into(), options);
        formatter.expect("there is data for every locale")
    }

    fn own_formatter(&self) -> DecimalFormatter {
        self.decimal_formatter(match self.grouping {
            "false" => GroupingStrategy::Never,
            "always" => GroupingStrategy::Always,
            "min2" => GroupingStrategy::Min2,
            _ => GroupingStrategy::Auto,
        })
    }

    pub fn format(&self, number: &Number) -> Pieces {
        self.format_with_sign(number, None)
    }

    /// Formats a number. `extra` is a sign for approximate values, which comes first.
    /// <https://tc39.es/ecma402/#sec-partitionnumberpattern>
    fn format_with_sign(&self, number: &Number, extra: Option<&str>) -> Pieces {
        let mut number = number.clone();
        if let (Style::Percent, Number::Finite(decimal)) = (&self.style, &mut number) {
            decimal.absolute.multiply_pow10(2);
        }
        let formatter = self.own_formatter();
        let mut middle = Pieces::default();
        // What the number looks like for plural rules.
        let mut shown = Decimal::from(0);
        let mut is_zero = false;
        match &number {
            Number::NaN => middle.push("nan", nan(&self.data)),
            Number::Infinite { .. } => middle.push("infinity", "∞"),
            Number::Finite(decimal) => {
                let mut absolute = decimal.clone();
                absolute.set_sign(fixed_decimal::Sign::None);
                // Directed rounding depends on the sign.
                let (rounded, exponent) = self.scale(decimal);
                is_zero = rounded.absolute.is_zero();
                shown = rounded;
                shown.set_sign(fixed_decimal::Sign::None);
                middle = collect(&formatter.format(&shown), false);
                self.push_exponent(&mut middle, &shown, exponent, &formatter);
                self.replace_digits(&mut middle);
            }
        }
        let is_negative = number.is_negative();
        let is_nan = matches!(number, Number::NaN);
        let sign = match self.sign_display {
            "never" => None,
            "always" => Some(is_negative),
            "exceptZero" => (!is_zero && !is_nan).then_some(is_negative),
            "negative" => (is_negative && !is_zero).then_some(true),
            _ => is_negative.then_some(true),
        };
        self.surround(middle, &shown, sign, extra)
    }

    /// Rounds a number after moving the point for the notation. Returns the exponent, too.
    /// <https://tc39.es/ecma402/#sec-computeexponent>
    fn scale(&self, number: &Decimal) -> (Decimal, i16) {
        if self.notation == "standard" {
            return (self.digits.round(number), 0);
        }
        if number.absolute.is_zero() {
            return (self.digits.round(number), 0);
        }
        let magnitude = number.absolute.nonzero_magnitude_start();
        let round = |exponent: i16| {
            let mut scaled = number.clone();
            scaled.absolute.multiply_pow10(-exponent);
            self.digits.round(&scaled)
        };
        let exponent = self.exponent_for(magnitude);
        let rounded = round(exponent);
        if rounded.absolute.is_zero()
            || rounded.absolute.nonzero_magnitude_start() == magnitude - exponent
        {
            return (rounded, exponent);
        }
        let next = self.exponent_for(magnitude + 1);
        if next == exponent {
            (rounded, exponent)
        } else {
            (round(next), next)
        }
    }

    /// <https://tc39.es/ecma402/#sec-computeexponentformagnitude>
    fn exponent_for(&self, magnitude: i16) -> i16 {
        match self.notation {
            "scientific" => magnitude,
            "engineering" => magnitude.div_euclid(3) * 3,
            "compact" => {
                let formatter = self.compact_formatter();
                formatter.compact_exponent_for_magnitude(magnitude).into()
            }
            _ => 0,
        }
    }

    fn compact_formatter(&self) -> CompactDecimalFormatter {
        let prefs = (&self.data).into();
        let formatter = if self.compact_display == "long" {
            CompactDecimalFormatter::try_new_long(prefs, Default::default())
        } else {
            CompactDecimalFormatter::try_new_short(prefs, Default::default())
        };
        formatter.expect("there is data for every locale")
    }

    fn push_exponent(
        &self,
        pieces: &mut Pieces,
        shown: &Decimal,
        exponent: i16,
        formatter: &DecimalFormatter,
    ) {
        match self.notation {
            "scientific" | "engineering" => {
                pieces.push("exponentSeparator", "E");
                if exponent < 0 {
                    pieces.push("exponentMinusSign", &self.minus());
                }
                let exponent = Decimal::from(exponent.unsigned_abs());
                pieces.push("exponentInteger", &formatter.format_to_string(&exponent));
            }
            "compact" if exponent > 0 => {
                let compact = self.compact_formatter();
                let plain = self.decimal_formatter(GroupingStrategy::Auto);
                let formatted = compact.format_with_exponent(shown, exponent as u8);
                let Ok(formatted) = formatted.map(|formatted| formatted.to_string()) else {
                    return;
                };
                let (before, after) = split(&formatted, &plain.format_to_string(shown));
                let mut result = Pieces::default();
                push_affix(&mut result, before, "compact", None);
                result.0.append(&mut pieces.0);
                push_affix(&mut result, after, "compact", None);
                *pieces = result;
            }
            _ => {}
        }
    }

    /// Uses the digits of a numbering system that ICU4X knows but has no data for.
    fn replace_digits(&self, pieces: &mut Pieces) {
        let Some(zero) = zero_digit(&self.numbering_system) else {
            return;
        };
        for piece in &mut pieces.0 {
            let replace = |c: char| match c.to_digit(10) {
                Some(digit) => char::from_u32(zero as u32 + digit).unwrap_or(c),
                None => c,
            };
            piece.text = piece.text.chars().map(replace).collect();
        }
    }

    /// The minus sign of the locale, with the marks that go around it.
    fn minus(&self) -> String {
        let formatter = self.decimal_formatter(GroupingStrategy::Never);
        let pieces = collect(&formatter.format(&Decimal::from(-1)), false);
        let minus = pieces.0.iter().find(|piece| piece.kind == "minusSign");
        minus.map_or("-".to_owned(), |piece| piece.text.clone())
    }

    /// Adds the sign and what belongs to the style. `sign` is whether the number is negative,
    /// if there is a sign.
    fn surround(
        &self,
        mut middle: Pieces,
        shown: &Decimal,
        sign: Option<bool>,
        extra: Option<&str>,
    ) -> Pieces {
        // Patterns only exist for negative numbers. A plus takes the place of the minus.
        let mut value = shown.clone();
        if sign.is_some() {
            value.set_sign(fixed_decimal::Sign::Negative);
        }
        let plain = self.decimal_formatter(GroupingStrategy::Auto);
        let digits = plain.format_to_string(shown);
        let prefs = &self.data;
        let (formatted, kind) = match &self.style {
            Style::Decimal => (plain.format_to_string(&value), "literal"),
            Style::Percent => {
                let formatter = PercentFormatter::try_new(prefs.into(), Default::default());
                let formatter = formatter.expect("there is data for every locale");
                (formatter.format(&value).to_string(), "percentSign")
            }
            Style::Currency {
                code,
                display,
                sign: usage,
            } => {
                let is_accounting = *usage == "accounting" && sign == Some(true);
                (
                    self.format_currency(code, display, is_accounting, &value),
                    "currency",
                )
            }
            Style::Unit { unit, display } => {
                let mut text = self.format_unit(unit, display, shown, &digits);
                if !text.contains(&digits) {
                    // Some languages have a word for one or two of something.
                    middle = Pieces::default();
                }
                if sign.is_some() {
                    let start = text.find(&digits).unwrap_or(0);
                    text.insert_str(start, &self.minus());
                }
                (text, "unit")
            }
        };
        // Currencies have their own number of digits here.
        let own_digits = match &self.style {
            Style::Currency { .. } => "",
            _ => &digits,
        };
        let (before, after) = split(&formatted, own_digits);
        let minus = self.minus();
        let shown_sign = sign.map(|is_negative| (minus.as_str(), is_negative));
        let mut result = Pieces::default();
        if let Some(extra) = extra {
            result.push("approximatelySign", extra);
        }
        push_affix(&mut result, before, kind, shown_sign);
        result.0.append(&mut middle.0);
        push_affix(&mut result, after, kind, shown_sign);
        result
    }

    fn format_currency(
        &self,
        code: &str,
        display: &str,
        is_accounting: bool,
        value: &Decimal,
    ) -> String {
        let currency = icu::locale::extensions::unicode::Value::try_from_str(code).ok();
        let currency = currency.and_then(|value| CurrencyType::try_from(&value).ok());
        let currency = currency.expect("it has three letters");
        let usage = if is_accounting {
            CurrencyUsage::Accounting
        } else {
            CurrencyUsage::Standard
        };
        let (prefs, options) = ((&self.data).into(), CurrencyFormatterOptions::from(usage));
        let formatter = match display {
            "code" => CurrencyFormatter::try_new_code(prefs, currency, options),
            "narrowSymbol" => CurrencyFormatter::try_new_symbol_narrow(prefs, currency, options),
            "name" => CurrencyFormatter::try_new_name(prefs, currency),
            _ => CurrencyFormatter::try_new_symbol(prefs, currency, options),
        };
        let formatter = formatter.expect("there is data for every locale");
        formatter.format_fixed_decimal(value).to_string()
    }

    /// Puts digits into the pattern of a unit.
    fn format_unit(&self, unit: &str, display: &str, shown: &Decimal, digits: &str) -> String {
        let rules = PluralRules::try_new_cardinal((&self.data).into());
        let category = rules.map_or(PluralCategory::Other, |rules| rules.category_for(shown));
        let pattern = |unit: &str| unit_pattern(&self.data, unit, display, category);
        let pattern = pattern(unit).map(str::to_owned).or_else(|| {
            // Put together, as for `meter-per-minute`.
            let (numerator, denominator) = unit.split_once("-per-")?;
            let one = unit_pattern(&self.data, denominator, display, PluralCategory::One)?;
            let name = one.replace("{0}", "");
            Some(format!("{}/{}", pattern(numerator)?, name.trim()))
        });
        pattern.map_or(digits.to_owned(), |pattern| pattern.replace("{0}", digits))
    }

    // Ranges

    /// <https://tc39.es/ecma402/#sec-partitionnumberrangepattern>
    fn format_range(&self, start: &Number, end: &Number) -> Vec<(super::Piece, &'static str)> {
        let (a, b) = (self.format(start), self.format(end));
        let shared = |pieces: Pieces| pieces.0.into_iter().map(|piece| (piece, "shared"));
        if a == b {
            return shared(self.format_with_sign(start, Some("~"))).collect();
        }
        let is_number = |piece: &super::Piece| {
            let kinds = ["integer", "group", "decimal", "fraction", "nan", "infinity"];
            kinds.contains(&piece.kind) || piece.kind.starts_with("exponent")
        };
        let edges = |pieces: &Pieces| {
            let first = pieces.0.iter().position(is_number).unwrap_or(0);
            let last = pieces.0.iter().rposition(is_number);
            (first, last.map_or(0, |last| last + 1))
        };
        let ((a_first, a_last), (b_first, b_last)) = (edges(&a), edges(&b));
        // What both sides have in common appears once, except for a lone currency sign.
        let has_sign = |pieces: &[super::Piece]| pieces.iter().any(|p| p.kind.ends_with("Sign"));
        let same_prefix = a.0[..a_first] == b.0[..b_first];
        let same_suffix = a.0[a_last..] == b.0[b_last..];
        let collapses_prefix = same_prefix && (a_first == 0 || has_sign(&a.0[..a_first]));
        let collapses_prefix = collapses_prefix && same_suffix;
        let collapses_suffix = same_suffix && a_last < a.0.len() && (same_prefix || a_first == 0);
        let is_portuguese = self.locale.starts_with("pt-PT");
        let separator = match (is_portuguese, collapses_prefix || a_first == 0) {
            (true, _) => " - ",
            (false, true) if a.0.iter().all(|piece| piece.kind != "compact") => "–",
            _ => " – ",
        };
        let mut result = Vec::new();
        for (i, piece) in a.0.into_iter().enumerate() {
            let source = match i < a_first && collapses_prefix {
                true => "shared",
                false if i >= a_last && collapses_suffix => continue,
                false => "startRange",
            };
            result.push((piece, source));
        }
        let mut literal = Pieces::default();
        literal.push("literal", separator);
        result.extend(shared(literal));
        for (i, piece) in b.0.into_iter().enumerate() {
            let source = match i < b_first && collapses_prefix {
                true => continue,
                false if i >= b_last && collapses_suffix => "shared",
                false => "endRange",
            };
            result.push((piece, source));
        }
        result
    }
}

/// How a locale writes NaN, from CLDR.
fn nan(locale: &Locale) -> &'static str {
    let mut id = locale.id.clone();
    icu::locale::LocaleExpander::new_extended().maximize(&mut id);
    match (
        id.language.as_str(),
        id.script.map(|script| script.to_string()).as_deref(),
    ) {
        ("am", _) => "በቁጥር ሊገለጽ የማይችል",
        ("ar", _) => "ليس رقمًا",
        ("ast", _) => "ND",
        ("cv", _) => "хисеп мар",
        ("ee", _) => "mnn",
        ("fa", _) => "ناعدد",
        ("fi", _) => "epäluku",
        ("ga", _) => "Nuimh",
        ("hy", _) => "ՈչԹ",
        ("ka", _) => "არ არის რიცხვი",
        ("kk", Some("Cyrl")) => "сан емес",
        ("ky", _) => "сан эмес",
        ("lv", _) => "NS",
        ("my", _) => "ဂဏန်းမဟုတ်သော",
        ("ru", _) => "не\u{a0}число",
        ("so", _) => "MaL",
        ("tk", _) => "san däl",
        ("to", _) => "TF",
        ("uz", Some("Latn")) => "son emas",
        ("yue" | "zh", Some("Hant")) => "非數值",
        ("yue", _) => "非数值",
        _ => "NaN",
    }
}

/// Finds the pattern of a unit in `units.txt`.
fn unit_pattern(
    locale: &Locale,
    unit: &str,
    display: &str,
    category: PluralCategory,
) -> Option<&'static str> {
    let find = |name: &str| {
        let start = UNIT_PATTERNS.find(&format!("@{name}\n"))?;
        let section = &UNIT_PATTERNS[start..];
        let mut lines = section
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with('@'));
        lines.find_map(|line| line.strip_prefix(unit)?.strip_prefix('\t'))
    };
    let mut id = locale.id.clone();
    icu::locale::LocaleExpander::new_extended().maximize(&mut id);
    let language = locale.id.language.to_string();
    let is_traditional = id.script.is_some_and(|script| script.as_str() == "Hant");
    let base = Locale::from(locale.id.clone()).to_string();
    let line = if language == "zh" && is_traditional {
        find("zh-Hant")
    } else {
        find(&base)
            .or_else(|| find(&language))
            .or_else(|| find("en"))
    }?;
    let forms: Vec<_> = line.split('\t').collect();
    let index = match display {
        "long" => 0,
        "narrow" => 2,
        _ => 1,
    };
    let form = forms.get(index).or(forms.last())?;
    let name = match category {
        PluralCategory::Zero => "zero=",
        PluralCategory::One => "one=",
        PluralCategory::Two => "two=",
        PluralCategory::Few => "few=",
        PluralCategory::Many => "many=",
        PluralCategory::Other => "other=",
    };
    let mut parts = form.split('|');
    let other = parts.next()?;
    Some(
        parts
            .find_map(|part| part.strip_prefix(name))
            .unwrap_or(other),
    )
}

/// Returns the digit 0 of the systems that need [`NumberFormat::replace_digits`].
fn zero_digit(numbering_system: &str) -> Option<char> {
    Some(match numbering_system {
        "adlm" => '\u{1e950}',
        "ahom" => '\u{11730}',
        "arab" => '\u{660}',
        "arabext" => '\u{6f0}',
        "bali" => '\u{1b50}',
        "beng" => '\u{9e6}',
        "bhks" => '\u{11c50}',
        "brah" => '\u{11066}',
        "cakm" => '\u{11136}',
        "cham" => '\u{aa50}',
        "deva" => '\u{966}',
        "diak" => '\u{11950}',
        "fullwide" => '\u{ff10}',
        "gara" => '\u{10d40}',
        "gong" => '\u{11da0}',
        "gonm" => '\u{11d50}',
        "gujr" => '\u{ae6}',
        "gukh" => '\u{16130}',
        "guru" => '\u{a66}',
        "hmng" => '\u{16b50}',
        "hmnp" => '\u{1e140}',
        "java" => '\u{a9d0}',
        "kali" => '\u{a900}',
        "kawi" => '\u{11f50}',
        "khmr" => '\u{17e0}',
        "knda" => '\u{ce6}',
        "krai" => '\u{16d70}',
        "lana" => '\u{1a80}',
        "lanatham" => '\u{1a90}',
        "laoo" => '\u{ed0}',
        "lepc" => '\u{1c40}',
        "limb" => '\u{1946}',
        "mathbold" => '\u{1d7ce}',
        "mathdbl" => '\u{1d7d8}',
        "mathmono" => '\u{1d7f6}',
        "mathsanb" => '\u{1d7ec}',
        "mathsans" => '\u{1d7e2}',
        "mlym" => '\u{d66}',
        "modi" => '\u{11650}',
        "mong" => '\u{1810}',
        "mroo" => '\u{16a60}',
        "mtei" => '\u{abf0}',
        "mymr" => '\u{1040}',
        "mymrepka" => '\u{116da}',
        "mymrpao" => '\u{116d0}',
        "mymrshan" => '\u{1090}',
        "mymrtlng" => '\u{a9f0}',
        "nagm" => '\u{1e4f0}',
        "newa" => '\u{11450}',
        "nkoo" => '\u{7c0}',
        "olck" => '\u{1c50}',
        "onao" => '\u{1e5f1}',
        "orya" => '\u{b66}',
        "osma" => '\u{104a0}',
        "outlined" => '\u{1ccf0}',
        "rohg" => '\u{10d30}',
        "saur" => '\u{a8d0}',
        "segment" => '\u{1fbf0}',
        "shrd" => '\u{111d0}',
        "sind" => '\u{112f0}',
        "sinh" => '\u{de6}',
        "sora" => '\u{110f0}',
        "sund" => '\u{1bb0}',
        "sunu" => '\u{11bf0}',
        "takr" => '\u{116c0}',
        "talu" => '\u{19d0}',
        "tamldec" => '\u{be6}',
        "telu" => '\u{c66}',
        "thai" => '\u{e50}',
        "tibt" => '\u{f20}',
        "tirh" => '\u{114d0}',
        "tnsa" => '\u{16ac0}',
        "tols" => '\u{11de0}',
        "vaii" => '\u{a620}',
        "wara" => '\u{118e0}',
        "wcho" => '\u{1e2f0}',
        _ => return None,
    })
}

/// Returns what is before and after the digits.
fn split<'a>(formatted: &'a str, digits: &str) -> (&'a str, &'a str) {
    if !digits.is_empty()
        && let Some(start) = formatted.find(digits)
    {
        return (&formatted[..start], &formatted[start + digits.len()..]);
    }
    let first = formatted
        .find(|c: char| c.is_numeric())
        .unwrap_or(formatted.len());
    let last = formatted.rfind(|c: char| c.is_numeric());
    let last = last.map_or(formatted.len(), |last| {
        last + formatted[last..].chars().next().map_or(0, char::len_utf8)
    });
    (&formatted[..first], &formatted[last..])
}

/// Splits what is around a number into signs, spaces, parentheses, and text of the given
/// kind. `sign` is the minus sign, and whether to keep it instead of showing a plus sign.
fn push_affix(pieces: &mut Pieces, text: &str, kind: &'static str, sign: Option<(&str, bool)>) {
    let bare = |minus: &str| {
        let is_mark = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}');
        minus.trim_matches(is_mark).to_owned()
    };
    if let Some((minus, is_negative)) = sign {
        let own = bare(minus);
        let found = text.find(minus).map(|start| (start, minus));
        let found = found.or_else(|| text.find(&own).map(|start| (start, own.as_str())));
        if let Some((start, found)) = found {
            push_affix(pieces, &text[..start], kind, None);
            if is_negative {
                pieces.push("minusSign", found);
            } else {
                pieces.push("plusSign", &found.replace(&own, "+"));
            }
            push_affix(pieces, &text[start + found.len()..], kind, None);
            return;
        }
    }
    let is_literal =
        |c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\u{200e}' | '\u{200f}' | '\u{61c}');
    // A space inside of a name belongs to it.
    let start = text.find(|c| !is_literal(c)).unwrap_or(text.len());
    let end = text.rfind(|c| !is_literal(c));
    let end = end.map_or(start, |end| {
        end + text[end..].chars().next().map_or(0, char::len_utf8)
    });
    pieces.push("literal", &text[..start]);
    pieces.push(kind, &text[start..end]);
    pieces.push("literal", &text[end..]);
}

/// <https://tc39.es/ecma402/#sec-getbooleanorstringnumberformatoption>
fn read_grouping(vm: &mut Vm, options: Options) -> Result<Option<&'static str>> {
    let value = get_option(vm, options, "useGrouping")?;
    if value.is_undefined() {
        return Ok(None);
    }
    if value.as_bool() == Some(true) {
        return Ok(Some("always"));
    }
    if !crate::convert::to_boolean(value) {
        return Ok(Some("false"));
    }
    let text = vm.to_js_string(value)?.to_string_lossy();
    match text.as_str() {
        "min2" => Ok(Some("min2")),
        "auto" => Ok(Some("auto")),
        "always" => Ok(Some("always")),
        "true" | "false" => Ok(None),
        _ => range_error(vm, format!("`{text}` is not valid for `useGrouping`")),
    }
}

/// Reads the two arguments of the methods for ranges.
fn range(vm: &mut Vm, args: &[Value]) -> Result<(Number, Number)> {
    if arg(args, 0).is_undefined() || arg(args, 1).is_undefined() {
        return type_error(vm, "a range needs a start and an end");
    }
    let start = to_number(vm, arg(args, 0))?;
    let end = to_number(vm, arg(args, 1))?;
    if matches!(start, Number::NaN) || matches!(end, Number::NaN) {
        return range_error(vm, "a range cannot start or end with NaN");
    }
    Ok((start, end))
}

pub(super) const MEMBERS: Members = Members {
    getters: &[("format", |vm, this, _| {
        let object = unwrapped::<NumberFormat>(vm, this)?;
        Ok(kept_function(vm, object, 1, |vm, values, _, args| {
            let number = to_number(vm, arg(args, 0))?;
            let object = values[0].get().downcast::<Object>();
            let object = object.expect("the function keeps it");
            let text = NumberFormat::of(&object).format(&number).text();
            Ok(vm.new_string_from(&text))
        }))
    })],
    methods: &[
        ("formatRange", 2, |vm, this, args| {
            let object = this_object::<NumberFormat>(vm, this)?;
            let (start, end) = range(vm, args)?;
            let pieces = NumberFormat::of(&object).format_range(&start, &end);
            let text: String = pieces.into_iter().map(|(piece, _)| piece.text).collect();
            Ok(vm.new_string_from(&text))
        }),
        ("formatRangeToParts", 2, |vm, this, args| {
            let object = this_object::<NumberFormat>(vm, this)?;
            let (start, end) = range(vm, args)?;
            let pieces = NumberFormat::of(&object).format_range(&start, &end);
            Ok(super::range_array(vm, &pieces))
        }),
        ("formatToParts", 1, |vm, this, args| {
            let object = this_object::<NumberFormat>(vm, this)?;
            let number = to_number(vm, arg(args, 0))?;
            let pieces = NumberFormat::of(&object).format(&number);
            Ok(pieces.to_array(vm))
        }),
        ("resolvedOptions", 0, resolved_options),
    ],
};

/// <https://tc39.es/ecma402/#sec-intl.numberformat.prototype.resolvedoptions>
fn resolved_options(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = unwrapped::<NumberFormat>(vm, this)?;
    let format = NumberFormat::of(&object);
    let mut texts = vec![
        ("locale", format.locale.as_str()),
        ("numberingSystem", format.numbering_system.as_str()),
    ];
    match &format.style {
        Style::Decimal => texts.push(("style", "decimal")),
        Style::Percent => texts.push(("style", "percent")),
        Style::Currency {
            code,
            display,
            sign,
        } => texts.extend([
            ("style", "currency"),
            ("currency", code.as_str()),
            ("currencyDisplay", *display),
            ("currencySign", *sign),
        ]),
        Style::Unit { unit, display } => texts.extend([
            ("style", "unit"),
            ("unit", unit.as_str()),
            ("unitDisplay", *display),
        ]),
    }
    let result = Properties::new(vm);
    for (name, text) in texts {
        result.text(vm, name, text);
    }
    format.digits.add_counts(vm, &result);
    match format.grouping {
        "false" => result.push(vm, "useGrouping", Value::FALSE),
        grouping => result.text(vm, "useGrouping", grouping),
    }
    result.text(vm, "notation", format.notation);
    if format.notation == "compact" {
        result.text(vm, "compactDisplay", format.compact_display);
    }
    result.text(vm, "signDisplay", format.sign_display);
    format.digits.add_rounding(vm, &result);
    Ok(result.finish())
}

fn to_locale_string(vm: &mut Vm, value: Value, args: &[Value]) -> Result {
    let format = NumberFormat::with(vm, arg(args, 0), arg(args, 1))?;
    let number = to_number(vm, value)?;
    Ok(vm.new_string_from(&format.format(&number).text()))
}

/// Returns the primitive value of `this`.
fn this_primitive(this: Value) -> Value {
    let object = this.downcast::<Object>();
    match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::Primitive(value)) => *value,
        _ => this,
    }
}

/// <https://tc39.es/ecma402/#sup-number.prototype.tolocalestring>
pub(super) fn number_to_locale_string(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let value = this_primitive(this);
    if !value.is_number() {
        return type_error(vm, "this method needs a number");
    }
    to_locale_string(vm, value, args)
}

/// <https://tc39.es/ecma402/#sup-bigint.prototype.tolocalestring>
pub(super) fn bigint_to_locale_string(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let value = this_primitive(this);
    if value.downcast::<JsBigInt>().is_none() {
        return type_error(vm, "this method needs a BigInt");
    }
    to_locale_string(vm, value, args)
}
