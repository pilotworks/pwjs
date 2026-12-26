//! `Intl.PluralRules`: <https://tc39.es/ecma402/#pluralrules-objects>

use icu::decimal::CompactDecimalFormatter;
use icu::locale::Locale;
use icu::plurals::{PluralCategory, PluralRuleType, PluralRules as Rules, PluralRulesOptions};
use icu::plurals::{PluralOperands, PluralRulesWithRanges};

use super::locale::{Tag, canonical_locales, is_available, is_manx, resolve_locale, string_array};
use super::number::{Digits, Number, to_number};
use super::{Class, Members, Properties, choice, coerce_options, read_locale_matcher, this_object};
use crate::builtins::{Result, arg};
use crate::options::*;
use crate::value::Value;
use crate::vm::Vm;

pub(super) struct PluralRules {
    locale: String,
    data: Locale,
    kind: &'static str,
    notation: &'static str,
    compact_display: &'static str,
    digits: Digits,
    is_manx: bool,
}

impl PluralRules {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        let requested = canonical_locales(vm, arg(args, 0))?;
        let options = coerce_options(vm, arg(args, 1))?;
        read_locale_matcher(vm, options)?;
        let kind = choice(vm, options, "type", &["cardinal", "ordinal"])?;
        let notations = ["standard", "compact", "scientific", "engineering"];
        let notation = choice(vm, options, "notation", &notations)?.unwrap_or("standard");
        let compact_display = choice(vm, options, "compactDisplay", &["short", "long"])?;
        let digits = Digits::read(vm, options, (0, 3), notation == "compact")?;
        let resolved = resolve_locale(&requested, &mut []);
        let is_supported = |tag: &&Tag| is_manx(tag) || is_available(tag);
        let is_manx = requested.iter().find(is_supported).is_some_and(is_manx);
        Ok(Self {
            is_manx,
            locale: if is_manx {
                "gv".to_owned()
            } else {
                resolved.name
            },
            data: resolved.data,
            kind: kind.unwrap_or("cardinal"),
            notation,
            compact_display: compact_display.unwrap_or("short"),
            digits,
        })
    }

    fn options(&self) -> PluralRulesOptions {
        PluralRulesOptions::default().with_type(match self.kind {
            "ordinal" => PluralRuleType::Ordinal,
            _ => PluralRuleType::Cardinal,
        })
    }

    fn rules(&self) -> Rules {
        let rules = Rules::try_new((&self.data).into(), self.options());
        rules.expect("there is data for every locale")
    }

    /// Returns what the rules look at, or `None` for infinity and NaN.
    fn operands(&self, number: &Number) -> Option<PluralOperands> {
        let Number::Finite(decimal) = number else {
            return None;
        };
        if self.notation != "compact" {
            return Some((&self.digits.round(decimal)).into());
        }
        let prefs = (&self.data).into();
        let formatter = if self.compact_display == "long" {
            CompactDecimalFormatter::try_new_long(prefs, Default::default())
        } else {
            CompactDecimalFormatter::try_new_short(prefs, Default::default())
        };
        let formatter = formatter.expect("there is data for every locale");
        let magnitude = match decimal.absolute.is_zero() {
            true => 0,
            false => decimal.absolute.nonzero_magnitude_start(),
        };
        let exponent = formatter.compact_exponent_for_magnitude(magnitude);
        let mut scaled = decimal.clone();
        scaled.absolute.multiply_pow10(-i16::from(exponent));
        let scaled = self.digits.round(&scaled);
        let compact =
            fixed_decimal::CompactDecimal::from_significand_and_exponent(scaled, exponent);
        Some((&compact).into())
    }

    fn select(&self, number: &Number) -> &'static str {
        if self.is_manx {
            return self.select_manx(number);
        }
        let operands = self.operands(number);
        let category = operands.map(|operands| self.rules().category_for(operands));
        name(category.unwrap_or(PluralCategory::Other))
    }
}

/// The rules of CLDR for Manx, which only has cardinal ones.
/// <https://www.unicode.org/cldr/charts/latest/supplemental/language_plural_rules.html>
const MANX: [&str; 5] = ["one", "two", "few", "many", "other"];

impl PluralRules {
    fn select_manx(&self, number: &Number) -> &'static str {
        let Number::Finite(decimal) = number else {
            return "other";
        };
        if self.kind == "ordinal" {
            return "other";
        }
        let rounded = self.digits.round(decimal).absolute;
        if *rounded.magnitude_range().start() < 0 {
            return "many";
        }
        match (rounded.digit_at(1), rounded.digit_at(0)) {
            (_, 1) => "one",
            (_, 2) => "two",
            (0 | 2 | 4 | 6 | 8, 0) => "few",
            _ => "other",
        }
    }
}

fn name(category: PluralCategory) -> &'static str {
    match category {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        PluralCategory::Other => "other",
    }
}

pub(super) const MEMBERS: Members = Members {
    getters: &[],
    methods: &[
        ("resolvedOptions", 0, |vm, this, _| {
            let object = this_object::<PluralRules>(vm, this)?;
            let rules = PluralRules::of(&object);
            let result = Properties::new(vm);
            result.text(vm, "locale", &rules.locale);
            result.text(vm, "type", rules.kind);
            result.text(vm, "notation", rules.notation);
            if rules.notation == "compact" {
                result.text(vm, "compactDisplay", rules.compact_display);
            }
            rules.digits.add_counts(vm, &result);
            let mut categories: Vec<_> = rules.rules().categories().collect();
            categories.sort_unstable_by_key(|category| *category as u8);
            let names = match (rules.is_manx, rules.kind) {
                (true, "cardinal") => string_array(vm, MANX),
                (true, _) => string_array(vm, ["other"]),
                _ => string_array(vm, categories.into_iter().map(name)),
            };
            result.push(vm, "pluralCategories", names);
            rules.digits.add_rounding(vm, &result);
            Ok(result.finish())
        }),
        ("select", 1, |vm, this, args| {
            let object = this_object::<PluralRules>(vm, this)?;
            let number = to_number(vm, arg(args, 0))?;
            let category = PluralRules::of(&object).select(&number);
            Ok(vm.new_string_from(category))
        }),
        ("selectRange", 2, |vm, this, args| {
            let object = this_object::<PluralRules>(vm, this)?;
            if arg(args, 0).is_undefined() || arg(args, 1).is_undefined() {
                return type_error(vm, "a range needs a start and an end");
            }
            let start = to_number(vm, arg(args, 0))?;
            let end = to_number(vm, arg(args, 1))?;
            if matches!(start, Number::NaN) || matches!(end, Number::NaN) {
                return range_error(vm, "a range cannot start or end with NaN");
            }
            let rules = PluralRules::of(&object);
            if rules.is_manx {
                // Without data for ranges, the end decides.
                return Ok(vm.new_string_from(rules.select(&end)));
            }
            let operands = rules.operands(&start).zip(rules.operands(&end));
            let category = operands.map(|(start, end)| {
                let ranges = PluralRulesWithRanges::try_new((&rules.data).into(), rules.options());
                let ranges = ranges.expect("there is data for every locale");
                ranges.category_for_range(start, end)
            });
            Ok(vm.new_string_from(name(category.unwrap_or(PluralCategory::Other))))
        }),
    ],
};
