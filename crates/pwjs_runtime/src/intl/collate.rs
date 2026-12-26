//! `Intl.Collator`: <https://tc39.es/ecma402/#collator-objects>

use std::cmp::Ordering;

use icu::collator::options::{AlternateHandling, CaseLevel, CollatorOptions, Strength};
use icu::collator::{Collator as Icu, CollatorBorrowed};

use super::locale::{COLLATIONS, Keyword, canonical_locales, resolve_locale};
use super::{Class, Members, bool_option, choice, coerce_options, kept_function};
use super::{read_locale_matcher, this_object, type_option};
use crate::builtins::{Result, arg};
use crate::object::Object;
use crate::value::Value;
use crate::vm::Vm;

pub(super) struct Collator {
    locale: String,
    usage: &'static str,
    sensitivity: &'static str,
    ignores_punctuation: bool,
    collation: String,
    is_numeric: bool,
    case_first: String,
    icu: CollatorBorrowed<'static>,
}

impl Collator {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        Self::with(vm, arg(args, 0), arg(args, 1))
    }

    /// <https://tc39.es/ecma402/#sec-intl.collator>
    pub fn with(vm: &mut Vm, locales: Value, options: Value) -> Result<Self> {
        let requested = canonical_locales(vm, locales)?;
        let options = coerce_options(vm, options)?;
        let usage = choice(vm, options, "usage", &["sort", "search"])?.unwrap_or("sort");
        read_locale_matcher(vm, options)?;
        let collation = type_option(vm, options, "collation")?;
        let numeric = bool_option(vm, options, "numeric")?;
        let case_first = choice(vm, options, "caseFirst", &["upper", "lower", "false"])?;
        // The language decides which collations there are.
        let language = requested
            .first()
            .map(|locale| locale.id.language.to_string());
        let language = language.unwrap_or_default();
        let has_collation = |name: &str| {
            COLLATIONS.contains(&name)
                && match name {
                    "phonebk" => language == "de",
                    "trad" => ["bn", "es", "fi", "kn", "sv", "vi"].contains(&&*language),
                    "pinyin" | "stroke" | "zhuyin" => language == "zh",
                    "searchjl" => language == "ko",
                    "dict" => language == "si",
                    "compat" => language == "ar",
                    _ => true,
                }
        };
        let is_bool = |value: &str| matches!(value, "true" | "false");
        let is_case = |value: &str| matches!(value, "upper" | "lower" | "false");
        let mut keywords = [
            Keyword::new("co", collation, &has_collation),
            Keyword::new("kn", numeric.map(|numeric| numeric.to_string()), &is_bool),
            Keyword::new("kf", case_first.map(str::to_owned), &is_case),
        ];
        let mut resolved = resolve_locale(&requested, &mut keywords);
        if usage == "search" {
            // In CLDR, the rules for searching in German start with those of phone books.
            let is_german = resolved.data.id.language.as_str() == "de";
            let rules = if is_german { "phonebk" } else { "search" };
            super::locale::set_keyword(&mut resolved.data, "co", rules);
        }
        let [collation, numeric, case_first] = keywords.map(|keyword| keyword.value);
        let sensitivities = ["base", "accent", "case", "variant"];
        let sensitivity = choice(vm, options, "sensitivity", &sensitivities)?;
        let ignores_punctuation = bool_option(vm, options, "ignorePunctuation")?;

        let sensitivity = sensitivity.unwrap_or("variant");
        let mut icu_options = CollatorOptions::default();
        icu_options.strength = Some(match sensitivity {
            "base" | "case" => Strength::Primary,
            "accent" => Strength::Secondary,
            _ => Strength::Tertiary,
        });
        icu_options.case_level = Some(match sensitivity {
            "case" => CaseLevel::On,
            _ => CaseLevel::Off,
        });
        icu_options.alternate_handling = ignores_punctuation.map(|ignores| match ignores {
            true => AlternateHandling::Shifted,
            false => AlternateHandling::NonIgnorable,
        });
        let icu = Icu::try_new((&resolved.data).into(), icu_options);
        let icu = icu.expect("there is data for every locale");
        let own = icu.resolved_options();
        Ok(Self {
            locale: resolved.name,
            usage,
            sensitivity,
            ignores_punctuation: own.alternate_handling == AlternateHandling::Shifted,
            collation: collation.unwrap_or("default".to_owned()),
            is_numeric: numeric.as_deref() == Some("true"),
            case_first: case_first.unwrap_or("false".to_owned()),
            icu,
        })
    }

    pub fn compare(&self, a: &[u16], b: &[u16]) -> Ordering {
        self.icu.compare_utf16(a, b)
    }
}

pub(super) const MEMBERS: Members = Members {
    getters: &[("compare", |vm, this, _| {
        let object = this_object::<Collator>(vm, this)?;
        Ok(kept_function(vm, object, 2, |vm, values, _, args| {
            let a = vm.to_js_string(arg(args, 0))?;
            let b = vm.to_js_string(arg(args, 1))?;
            let object = values[0].get().downcast::<Object>();
            let object = object.expect("the function keeps it");
            let order = Collator::of(&object).compare(a.units(), b.units());
            Ok(Value::from_i32(order as i32))
        }))
    })],
    methods: &[("resolvedOptions", 0, |vm, this, _| {
        let object = this_object::<Collator>(vm, this)?;
        let collator = Collator::of(&object);
        let properties = [
            ("locale", vm.new_string_from(&collator.locale)),
            ("usage", vm.new_string_from(collator.usage)),
            ("sensitivity", vm.new_string_from(collator.sensitivity)),
            (
                "ignorePunctuation",
                Value::from_bool(collator.ignores_punctuation),
            ),
            ("collation", vm.new_string_from(&collator.collation)),
            ("numeric", Value::from_bool(collator.is_numeric)),
            ("caseFirst", vm.new_string_from(&collator.case_first)),
        ];
        Ok(vm.object_of(&properties))
    })],
};

thread_local! {
    /// For calls without arguments, which are the most common.
    static DEFAULT: CollatorBorrowed<'static> = {
        let locale: icu::locale::Locale = super::locale::DEFAULT.parse().expect("it is valid");
        let collator = Icu::try_new((&locale).into(), Default::default());
        collator.expect("there is data for every locale")
    };
}

/// <https://tc39.es/ecma402/#sup-String.prototype.localeCompare>
pub(crate) fn locale_compare(
    vm: &mut Vm,
    a: &[u16],
    b: &[u16],
    args: &[Value],
) -> Result<Ordering> {
    let (locales, options) = (arg(args, 1), arg(args, 2));
    if locales.is_undefined() && options.is_undefined() {
        return Ok(DEFAULT.with(|collator| collator.compare_utf16(a, b)));
    }
    Ok(Collator::with(vm, locales, options)?.compare(a, b))
}
