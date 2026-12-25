//! `Intl.DisplayNames`: <https://tc39.es/ecma402/#intl-displaynames-objects>

use fixed_decimal::Decimal;
use icu::experimental::dimension::currency::CurrencyType;
use icu::experimental::dimension::currency::formatter::CurrencyFormatter;
use icu::experimental::displaynames::multi::*;
use icu::experimental::displaynames::{DisplayNamesOptions, LanguageDisplay, Style};
use icu::locale::subtags::{Region, Script};
use icu::locale::{LanguageIdentifier, Locale};

use super::locale::{canonical_locales, canonical_value, resolve_locale};
use super::number::CURRENCIES;
use super::{Class, Members, Properties, choice, is_type, read_locale_matcher, this_object};
use crate::builtins::{Result, arg};
use crate::options::*;
use crate::value::Value;
use crate::vm::Vm;

/// Names of calendars and fields of a date from CLDR, which ICU4X does not have. See
/// `docs/decisions.md`.
const NAMES: &str = include_str!("names.txt");

const FIELDS: [&str; 12] = [
    "era",
    "year",
    "quarter",
    "month",
    "weekOfYear",
    "weekday",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "timeZoneName",
];

pub(super) struct DisplayNames {
    locale: String,
    data: Locale,
    style: &'static str,
    kind: &'static str,
    fallback: &'static str,
    language_display: &'static str,
}

impl DisplayNames {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        let requested = canonical_locales(vm, arg(args, 0))?;
        if arg(args, 1).is_undefined() {
            return type_error(vm, "the options are missing");
        }
        let options = options_object(vm, arg(args, 1))?;
        read_locale_matcher(vm, options)?;
        let resolved = resolve_locale(&requested, &mut []);
        let style = choice(vm, options, "style", &["narrow", "short", "long"])?;
        let kinds = [
            "language",
            "region",
            "script",
            "currency",
            "calendar",
            "dateTimeField",
        ];
        let Some(kind) = choice(vm, options, "type", &kinds)? else {
            return type_error(vm, "`type` is missing");
        };
        let fallback = choice(vm, options, "fallback", &["code", "none"])?;
        let displays = ["dialect", "standard"];
        let language_display = choice(vm, options, "languageDisplay", &displays)?;
        Ok(Self {
            locale: resolved.name,
            data: resolved.data,
            style: style.unwrap_or("long"),
            kind,
            fallback: fallback.unwrap_or("code"),
            language_display: language_display.unwrap_or("dialect"),
        })
    }

    fn options(&self) -> DisplayNamesOptions {
        let mut options = DisplayNamesOptions::default();
        options.style = Some(match self.style {
            "narrow" => Style::Narrow,
            "short" => Style::Short,
            _ => Style::Long,
        });
        options.language_display = match self.language_display {
            "standard" => LanguageDisplay::Standard,
            _ => LanguageDisplay::Dialect,
        };
        options
    }

    /// Checks a code and brings it into its canonical form.
    /// <https://tc39.es/ecma402/#sec-canonicalcodefordisplaynames>
    fn canonical_code(&self, code: &str) -> Option<String> {
        match self.kind {
            "language" => {
                // Only a `unicode_language_id`, without extensions.
                let is_plain = !code.contains('_')
                    && code.split('-').all(|part| part.len() > 1)
                    && !matches!(code.split('-').next()?.len(), 4 | 9..)
                    && !code.eq_ignore_ascii_case("root");
                let id: LanguageIdentifier = code.parse().ok()?;
                let mut locale = Locale::from(id);
                icu::locale::LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
                is_plain.then(|| locale.to_string())
            }
            "region" => code.parse().ok().map(|region: Region| region.to_string()),
            "script" => code.parse().ok().map(|script: Script| script.to_string()),
            "currency" => {
                let is_valid = code.len() == 3 && code.bytes().all(|c| c.is_ascii_alphabetic());
                is_valid.then(|| code.to_ascii_uppercase())
            }
            "calendar" => is_type(code).then(|| canonical_value("ca", &code.to_ascii_lowercase())),
            _ => FIELDS.contains(&code).then(|| code.to_owned()),
        }
    }

    fn name(&self, code: &str) -> Option<String> {
        let (prefs, options) = ((&self.data).into(), self.options());
        match self.kind {
            "language" => {
                let locale: Locale = code.parse().ok()?;
                if locale.id.script.is_none() && locale.id.region.is_none() {
                    let names = LanguageDisplayNames::try_new(prefs, options).ok()?;
                    if locale.id.variants.is_empty() {
                        return names.of(locale.id.language).map(str::to_owned);
                    }
                }
                let names = LocaleDisplayNamesFormatter::try_new(prefs, options).ok()?;
                Some(names.of(&locale).into_owned())
            }
            "region" => {
                let names = RegionDisplayNames::try_new(prefs, options).ok()?;
                names.of(code.parse().ok()?).map(str::to_owned)
            }
            "script" => {
                let names = ScriptDisplayNames::try_new(prefs, options).ok()?;
                names.of(code.parse().ok()?).map(str::to_owned)
            }
            "currency" => self.currency(code),
            _ => self.listed(code),
        }
    }

    /// Returns the symbol, or the name for one of the currency, as ICU4X does not have the
    /// name for itself.
    fn currency(&self, code: &str) -> Option<String> {
        if !CURRENCIES.split_whitespace().any(|known| known == code) {
            return None;
        }
        let value = icu::locale::extensions::unicode::Value::try_from_str(code).ok()?;
        let currency = CurrencyType::try_from(&value).ok()?;
        let prefs = (&self.data).into();
        let formatter = match self.style {
            "long" => CurrencyFormatter::try_new_name(prefs, currency),
            "narrow" => {
                CurrencyFormatter::try_new_symbol_narrow(prefs, currency, Default::default())
            }
            _ => CurrencyFormatter::try_new_symbol(prefs, currency, Default::default()),
        };
        let text = formatter
            .ok()?
            .format_fixed_decimal(&Decimal::from(1))
            .to_string();
        let is_other = |c: char| {
            c.is_numeric()
                || c.is_whitespace()
                || matches!(c, '.' | ',' | '٫' | '-')
                || matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}')
        };
        let name = text.trim_matches(is_other);
        (!name.is_empty() && name != code).then(|| name.to_owned())
    }

    fn listed(&self, code: &str) -> Option<String> {
        let find = |language: &str| {
            let start = NAMES.find(&format!("@{language}\n"))?;
            let mut lines = NAMES[start..].lines().skip(1);
            let line = lines
                .by_ref()
                .take_while(|line| !line.starts_with('@'))
                .find_map(|line| line.strip_prefix(code)?.strip_prefix('\t'))?;
            let names: Vec<_> = line.split('\t').collect();
            let index = ["long", "short", "narrow"]
                .iter()
                .position(|s| *s == self.style)?;
            let name = names.get(index).or(names.last())?;
            Some((*name).to_owned())
        };
        let mut id = self.data.id.clone();
        icu::locale::LocaleExpander::new_extended().maximize(&mut id);
        let language = self.data.id.language.as_str();
        if language == "zh" && id.script.is_some_and(|script| script.as_str() == "Hant") {
            return find("zh-Hant");
        }
        find(language)
    }
}

pub(super) const MEMBERS: Members = Members {
    getters: &[],
    methods: &[
        ("of", 1, |vm, this, args| {
            let object = this_object::<DisplayNames>(vm, this)?;
            let code = vm.to_js_string(arg(args, 0))?.to_string_lossy();
            let names = DisplayNames::of(&object);
            let Some(code) = names.canonical_code(&code) else {
                return range_error(vm, format!("`{code}` is not a valid code"));
            };
            let name = names.name(&code);
            let name = name.or_else(|| (names.fallback == "code").then_some(code));
            Ok(vm.string_or_undefined(name.as_deref()))
        }),
        ("resolvedOptions", 0, |vm, this, _| {
            let object = this_object::<DisplayNames>(vm, this)?;
            let names = DisplayNames::of(&object);
            let result = Properties::new(vm);
            result.text(vm, "locale", &names.locale);
            result.text(vm, "style", names.style);
            result.text(vm, "type", names.kind);
            result.text(vm, "fallback", names.fallback);
            if names.kind == "language" {
                result.text(vm, "languageDisplay", names.language_display);
            }
            Ok(result.finish())
        }),
    ],
};
