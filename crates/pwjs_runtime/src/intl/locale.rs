//! Locales, and the class `Intl.Locale`.

use std::collections::HashSet;
use std::sync::LazyLock;

use icu::calendar::types::Weekday;
use icu::calendar::week::WeekInformation;
use icu::locale::extensions::unicode::{Key, Value as KeywordValue};
use icu::locale::{Locale, LocaleCanonicalizer, LocaleDirectionality, LocaleExpander};
use pwjs_gc::Gc;

use super::{Class, bool_option, read_locale_matcher, text_option, type_option};
use super::{Members, choice, coerce_options, intl_object, is_type, this_object};
use crate::builtins::{Result, arg};
use crate::cells::JsString;
use crate::object::Object;
use crate::options::*;
use crate::property::{Attributes, PropertyKey};
use crate::value::Value;
use crate::vm::Vm;

/// The locale if a script does not ask for one.
pub(super) const DEFAULT: &str = "en-US";

/// Those that ICU4X has data for, at least for their language.
static AVAILABLE: LazyLock<HashSet<&str>> =
    LazyLock::new(|| include_str!("locales.txt").lines().collect());

/// The digits that ICU4X has.
pub(super) const NUMBERING_SYSTEMS: &[&str] = &[
    "adlm", "ahom", "arab", "arabext", "bali", "beng", "bhks", "brah", "cakm", "cham", "deva",
    "diak", "fullwide", "gara", "gong", "gonm", "gujr", "gukh", "guru", "hanidec", "hmng", "hmnp",
    "java", "kali", "kawi", "khmr", "knda", "krai", "lana", "lanatham", "laoo", "latn", "lepc",
    "limb", "mathbold", "mathdbl", "mathmono", "mathsanb", "mathsans", "mlym", "modi", "mong",
    "mroo", "mtei", "mymr", "mymrepka", "mymrpao", "mymrshan", "mymrtlng", "nagm", "newa", "nkoo",
    "olck", "onao", "orya", "osma", "outlined", "rohg", "saur", "segment", "shrd", "sind", "sinh",
    "sora", "sund", "sunu", "takr", "talu", "tamldec", "telu", "thai", "tibt", "tirh", "tnsa",
    "tols", "vaii", "wara", "wcho",
];

pub(super) const CALENDARS: &[&str] = &[
    "buddhist",
    "chinese",
    "coptic",
    "dangi",
    "ethioaa",
    "ethiopic",
    "gregory",
    "hebrew",
    "indian",
    "islamic-civil",
    "islamic-tbla",
    "islamic-umalqura",
    "iso8601",
    "japanese",
    "persian",
    "roc",
];

pub(super) const COLLATIONS: &[&str] = &[
    "compat", "dict", "emoji", "eor", "phonebk", "pinyin", "searchjl", "stroke", "trad", "zhuyin",
];

/// Whether a currency has another number of digits than two.
/// <https://tc39.es/ecma402/#sec-currencydigits>
pub(super) fn currency_digits(currency: &str) -> u8 {
    match currency {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        "CLF" | "UYW" => 4,
        _ => 2,
    }
}

/// Parses a language tag and brings it into its canonical form.
/// <https://tc39.es/ecma402/#sec-isstructurallyvalidlanguagetag>
fn parse_tag(tag: &str) -> Option<Locale> {
    // ICU4X also accepts underscores, and an empty string for `und`.
    if tag.is_empty() || tag.contains('_') || !tag.is_ascii() {
        return None;
    }
    let mut locale = Locale::try_from_str(tag).ok()?;
    canonicalize(&mut locale);
    Some(locale)
}

fn canonicalize(locale: &mut Locale) {
    LocaleCanonicalizer::new_extended().canonicalize(locale);
    // What ICU4X leaves out: the aliases of values in extensions.
    // <https://unicode.org/reports/tr35/#Canonical_Unicode_Locale_Identifiers>
    let keywords = &mut locale.extensions.unicode.keywords;
    for (name, alias, value) in [
        ("ca", "ethiopic-amete-alem", "ethioaa"),
        ("ca", "islamicc", "islamic-civil"),
        ("kb", "yes", ""),
        ("kc", "yes", ""),
        ("kh", "yes", ""),
        ("kk", "yes", ""),
        ("kn", "yes", ""),
        ("ks", "primary", "level1"),
        ("ks", "tertiary", "level3"),
        ("ms", "imperial", "uksystem"),
        ("tz", "cnckg", "cnsha"),
        ("tz", "eire", "iedub"),
        ("tz", "est", "papty"),
        ("tz", "gmt0", "gmt"),
        ("tz", "uct", "utc"),
        ("tz", "zulu", "utc"),
    ] {
        let is_alias = |old: &KeywordValue| old.to_string() == alias;
        if keywords.get(&key(name)).is_some_and(is_alias) {
            let value = KeywordValue::try_from_str(value).expect("the table is valid");
            keywords.set(key(name), value);
        }
    }
    let text = locale.to_string();
    if text.contains("-m0-names") {
        let text = text.replace("-m0-names", "-m0-prprname");
        *locale = text.parse().expect("it is still valid");
    }
}

/// <https://tc39.es/ecma402/#sec-canonicalizelocalelist>
pub(super) fn canonical_locales(vm: &mut Vm, value: Value) -> Result<Vec<Locale>> {
    if value.is_undefined() {
        return Ok(Vec::new());
    }
    let locale_of = |value: Value| {
        let object = value.downcast::<Object>()?;
        <Locale as Class>::get(&intl_object(&object)?.data).cloned()
    };
    let parse = |vm: &mut Vm, value: Value| {
        let tag = vm.to_js_string(value)?.to_string_lossy();
        match parse_tag(&tag) {
            Some(locale) => Ok(locale),
            None => range_error(vm, format!("`{tag}` is not a language tag")),
        }
    };
    if let Some(locale) = locale_of(value) {
        return Ok(vec![locale]);
    }
    if value.downcast::<JsString>().is_some() {
        return Ok(vec![parse(vm, value)?]);
    }
    let object = vm.to_object(value)?;
    let mut locales = Vec::new();
    for index in 0..vm.length_of(object)? {
        let key = crate::arrays::key_at(vm, index);
        if !vm.has_property(object, key)? {
            continue;
        }
        let value = vm.get(object, key)?;
        let locale = if let Some(locale) = locale_of(value) {
            locale
        } else if value.downcast::<JsString>().is_some() || value.downcast::<Object>().is_some() {
            parse(vm, value)?
        } else {
            return type_error(vm, "a locale must be a string or an object");
        };
        if !locales.contains(&locale) {
            locales.push(locale);
        }
    }
    Ok(locales)
}

pub(super) fn string_array(vm: &mut Vm, texts: impl IntoIterator<Item = impl AsRef<str>>) -> Value {
    let array = vm.new_array(0);
    for (i, text) in texts.into_iter().enumerate() {
        let text = vm.new_string_from(text.as_ref());
        vm.define(
            array,
            PropertyKey::Index(i as u32),
            text,
            Attributes::DEFAULT,
        );
    }
    Value::from_cell(array)
}

pub(super) fn locale_array(vm: &mut Vm, locales: &[Locale]) -> Value {
    string_array(vm, locales.iter().map(Locale::to_string))
}

/// Returns the best available locale for one that a script asks for.
/// <https://tc39.es/ecma402/#sec-lookupmatchinglocalebyprefix>
fn best_available(locale: &Locale) -> Option<&'static str> {
    let mut tag = locale.id.to_string();
    loop {
        if let Some(found) = AVAILABLE.get(tag.as_str()) {
            return Some(found);
        }
        let mut end = tag.rfind('-')?;
        if end >= 2 && tag.as_bytes()[end - 2] == b'-' {
            end -= 2;
        }
        tag.truncate(end);
    }
}

/// <https://tc39.es/ecma402/#sec-supportedlocales>
pub(super) fn supported_locales_of(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let mut locales = canonical_locales(vm, arg(args, 0))?;
    let options = coerce_options(vm, arg(args, 1))?;
    read_locale_matcher(vm, options)?;
    locales.retain(|locale| best_available(locale).is_some());
    Ok(locale_array(vm, &locales))
}

/// A setting that a locale can contain, such as `nu` for the numbering system.
pub(super) struct Keyword<'a> {
    pub key: &'static str,
    /// What the options say.
    pub option: Option<String>,
    pub supports: &'a dyn Fn(&str) -> bool,
    /// The result, unless it is up to the locale.
    pub value: Option<String>,
}

impl<'a> Keyword<'a> {
    pub fn new(
        key: &'static str,
        option: Option<String>,
        supports: &'a dyn Fn(&str) -> bool,
    ) -> Self {
        Self {
            key,
            option,
            supports,
            value: None,
        }
    }
}

fn key(name: &str) -> Key {
    Key::try_from_str(name).expect("it has two letters")
}

/// Brings the value of a keyword into its canonical form.
pub(super) fn canonical_value(name: &str, value: &str) -> String {
    let mut locale = Locale::UNKNOWN;
    if let Ok(value) = KeywordValue::try_from_str(value) {
        locale.extensions.unicode.keywords.set(key(name), value);
        canonicalize(&mut locale);
    }
    keyword(&locale, name).unwrap_or_else(|| value.to_owned())
}

fn keyword(locale: &Locale, name: &str) -> Option<String> {
    let value = locale.extensions.unicode.keywords.get(&key(name))?;
    Some(value.to_string())
}

pub(super) fn set_keyword(locale: &mut Locale, name: &str, value: &str) {
    let value = KeywordValue::try_from_str(value).expect("the caller checked");
    locale.extensions.unicode.keywords.set(key(name), value);
}

pub(super) struct Resolved {
    /// The locale for `resolvedOptions`.
    pub name: String,
    /// The same with all keywords, for ICU4X.
    pub data: Locale,
}

/// <https://tc39.es/ecma402/#sec-resolvelocale>
pub(super) fn resolve_locale(requested: &[Locale], keywords: &mut [Keyword<'_>]) -> Resolved {
    let found = requested
        .iter()
        .find_map(|locale| Some((best_available(locale)?, locale)));
    let (name, extensions) = match found {
        Some((name, locale)) => (name, Some(locale)),
        None => (DEFAULT, None),
    };
    let mut result: Locale = name.parse().expect("the list is valid");
    let mut data = result.clone();
    for keyword_ in keywords {
        let asked = extensions.and_then(|locale| keyword(locale, keyword_.key));
        // `-u-kn` is short for `-u-kn-true`.
        let normalized = |value: String| {
            if value.is_empty() {
                "true".to_owned()
            } else {
                value
            }
        };
        let asked = asked
            .map(normalized)
            .filter(|value| (keyword_.supports)(value));
        let option = keyword_.option.take();
        let option = option.map(|value| canonical_value(keyword_.key, &value));
        let option = option
            .map(normalized)
            .filter(|value| (keyword_.supports)(value));
        let set = |locale: &mut Locale, value: &str| {
            let value = if value == "true" { "" } else { value };
            let value = KeywordValue::try_from_str(value).expect("it is supported");
            let keywords = &mut locale.extensions.unicode.keywords;
            keywords.set(key(keyword_.key), value);
        };
        if let Some(asked) = &asked
            && option.as_ref().is_none_or(|option| option == asked)
        {
            set(&mut result, asked);
        }
        keyword_.value = option.or(asked);
        if let Some(value) = &keyword_.value {
            set(&mut data, value);
        }
    }
    Resolved {
        name: result.to_string(),
        data,
    }
}

/// <https://tc39.es/ecma402/#sec-intl.supportedvaluesof>
pub(super) fn supported_values_of(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let name = vm.to_js_string(arg(args, 0))?.to_string_lossy();
    let mut values: Vec<String> = match name.as_str() {
        "calendar" => CALENDARS.iter().map(|value| (*value).to_owned()).collect(),
        "collation" => COLLATIONS.iter().map(|value| (*value).to_owned()).collect(),
        "currency" => super::number::CURRENCIES
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        "numberingSystem" => NUMBERING_SYSTEMS
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        "timeZone" => time_zones(),
        "unit" => super::number::UNITS
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        _ => return range_error(vm, format!("`{name}` is not a kind of value")),
    };
    values.sort_unstable();
    values.dedup();
    Ok(string_array(vm, values))
}

/// Returns the primary names of all time zones.
fn time_zones() -> Vec<String> {
    let parser = icu::time::zone::iana::IanaParserExtended::new();
    let zones = parser.iter().filter(|zone| {
        // `Etc/Unknown` is only for ICU.
        !zone.time_zone.is_unknown()
    });
    let names = zones.map(|zone| zone.canonical.to_owned());
    let is_utc = |name: &str| matches!(name, "Etc/UTC" | "Etc/GMT" | "Etc/GMT0" | "GMT");
    names
        .map(|name| {
            if is_utc(&name) {
                "UTC".to_owned()
            } else {
                name
            }
        })
        .filter(|name| temporal::TimeZone::try_from_identifier_str(name).is_ok())
        .collect()
}

// `Intl.Locale`

/// <https://tc39.es/ecma402/#sec-Intl.Locale>
pub(super) fn new_locale(vm: &mut Vm, args: &[Value]) -> Result<Locale> {
    let tag = arg(args, 0);
    let object = tag.downcast::<Object>();
    if object.is_none() && tag.downcast::<JsString>().is_none() {
        return type_error(vm, "the language tag must be a string or an object");
    }
    let inner = object.and_then(|object| {
        let data = &intl_object(&object)?.data;
        <Locale as Class>::get(data).cloned()
    });
    let text = match &inner {
        Some(locale) => locale.to_string(),
        None => vm.to_js_string(tag)?.to_string_lossy(),
    };
    let options = coerce_options(vm, arg(args, 1))?;
    let Some(mut locale) = parse_tag(&text) else {
        return range_error(vm, format!("`{text}` is not a language tag"));
    };
    // <https://tc39.es/ecma402/#sec-updatelanguageid>
    let language = parse_option(vm, options, "language", |text| {
        // `root` and four letters are only valid in ICU.
        let is_valid = matches!(text.len(), 2..=3 | 5..=8);
        text.parse().ok().filter(|_| is_valid)
    })?;
    let script = parse_option(vm, options, "script", |text| text.parse().ok())?;
    let region = parse_option(vm, options, "region", |text| text.parse().ok())?;
    let variants = parse_option(vm, options, "variants", |text| {
        let variants: Option<Vec<icu::locale::subtags::Variant>> = text
            .split('-')
            .map(|variant| variant.parse().ok())
            .collect();
        let mut variants = variants?;
        let count = variants.len();
        variants.sort_unstable();
        variants.dedup();
        (variants.len() == count).then_some(variants)
    })?;
    if let Some(language) = language {
        locale.id.language = language;
    }
    locale.id.script = script.or(locale.id.script);
    locale.id.region = region.or(locale.id.region);
    if let Some(variants) = variants {
        locale.id.variants = icu::locale::subtags::Variants::from_vec_unchecked(variants);
    }
    canonicalize(&mut locale);

    let calendar = type_option(vm, options, "calendar")?;
    let collation = type_option(vm, options, "collation")?;
    let first_day = text_option(vm, options, "firstDayOfWeek")?;
    let first_day = match first_day {
        Some(day) => {
            let day = match day.as_str() {
                "0" | "7" => "sun",
                "1" => "mon",
                "2" => "tue",
                "3" => "wed",
                "4" => "thu",
                "5" => "fri",
                "6" => "sat",
                other => other,
            };
            if !is_type(day) {
                return range_error(vm, "`firstDayOfWeek` is not valid");
            }
            Some(day.to_ascii_lowercase())
        }
        None => None,
    };
    let cycle = choice(vm, options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    let case_first = choice(vm, options, "caseFirst", &["upper", "lower", "false"])?;
    let numeric = bool_option(vm, options, "numeric")?;
    let numbering_system = type_option(vm, options, "numberingSystem")?;
    for (name, value) in [
        ("ca", calendar),
        ("co", collation),
        ("fw", first_day),
        ("hc", cycle.map(str::to_owned)),
        ("kf", case_first.map(str::to_owned)),
        ("kn", numeric.map(|numeric| numeric.to_string())),
        ("nu", numbering_system),
    ] {
        if let Some(value) = value {
            let value = if value == "true" { "" } else { &value };
            let value = KeywordValue::try_from_str(value).expect("it was checked");
            locale.extensions.unicode.keywords.set(key(name), value);
        }
    }
    canonicalize(&mut locale);
    Ok(locale)
}

macro_rules! getters {
    ($($name:literal: |$locale:ident| $get:expr,)*) => {
        &[$((
            $name,
            |vm: &mut Vm, this: Value, _: &[Value]| {
                let object = this_object::<Locale>(vm, this)?;
                let $locale = Locale::of(&object);
                let text: Option<String> = $get;
                Ok(vm.string_or_undefined(text.as_deref()))
            },
        ),)*
        ("numeric", |vm: &mut Vm, this: Value, _: &[Value]| {
            let object = this_object::<Locale>(vm, this)?;
            let value = keyword(Locale::of(&object), "kn");
            Ok(Value::from_bool(value.is_some_and(|value| value.is_empty())))
        })]
    };
}

fn likely(vm: &mut Vm, this: Value, change: fn(&LocaleExpander, &mut Locale)) -> Result {
    let object = this_object::<Locale>(vm, this)?;
    let mut locale = Locale::of(&object).clone();
    let expander = LocaleExpander::new_extended();
    change(&expander, &mut locale);
    canonicalize(&mut locale);
    let prototype = vm.proto(Locale::PROTO);
    Ok(super::new_intl_object(vm, prototype, locale))
}

/// Adds the likely subtags. Unlike in ICU4X, that is English for an unknown language.
fn maximize(expander: &LocaleExpander, locale: &mut Locale) {
    expander.maximize(&mut locale.id);
    let id = &mut locale.id;
    if id.language.is_unknown() {
        id.language = "en".parse().expect("it is valid");
        id.script = id.script.or("Latn".parse().ok());
        id.region = id.region.or("US".parse().ok());
    }
}

/// Implements the methods that list what is common in a region.
fn list(vm: &mut Vm, this: Value, name: &str, find: fn(&Locale) -> Vec<String>) -> Result {
    let object = this_object::<Locale>(vm, this)?;
    let locale = Locale::of(&object);
    let values = match keyword(locale, name) {
        Some(value) => vec![value],
        _ => find(locale),
    };
    Ok(string_array(vm, values))
}

/// Returns the region whose customs apply.
/// <https://tc39.es/ecma402/#sec-regionpreference>
fn region_of(locale: &Locale) -> String {
    let region_in = |name| {
        let value = keyword(locale, name)?;
        let end = if value.starts_with(|c: char| c.is_ascii_digit()) {
            3
        } else {
            2
        };
        Some(value.get(..end)?.to_ascii_uppercase())
    };
    let own = locale.id.region.map(|region| region.to_string());
    if let Some(region) = region_in("rg").or(own).or_else(|| region_in("sd")) {
        return region;
    }
    let mut id = locale.id.clone();
    LocaleExpander::new_extended().maximize(&mut id);
    id.region
        .map(|region| region.to_string())
        .unwrap_or_default()
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub(super) const LOCALE: Members = Members {
    getters: getters! {
        "baseName": |locale| Some(locale.id.to_string()),
        "calendar": |locale| keyword(locale, "ca"),
        "caseFirst": |locale| keyword(locale, "kf"),
        "collation": |locale| keyword(locale, "co"),
        "firstDayOfWeek": |locale| keyword(locale, "fw"),
        "hourCycle": |locale| keyword(locale, "hc"),
        "language": |locale| Some(locale.id.language.to_string()),
        "numberingSystem": |locale| keyword(locale, "nu"),
        "region": |locale| locale.id.region.map(|region| region.to_string()),
        "script": |locale| locale.id.script.map(|script| script.to_string()),
        "variants": |locale| {
            (!locale.id.variants.is_empty()).then(|| locale.id.variants.to_string())
        },
    },
    methods: &[
        ("getCalendars", 0, |vm, this, _| {
            list(vm, this, "ca", |locale| {
                owned(match region_of(locale).as_str() {
                    "TH" => &["buddhist", "gregory"],
                    "IR" | "AF" => &["persian", "gregory", "islamic-civil", "islamic-tbla"],
                    "SA" => &["gregory", "islamic-umalqura"],
                    "ET" => &["gregory", "ethiopic"],
                    "IL" => &["gregory", "hebrew", "islamic-civil", "islamic-tbla"],
                    "IN" => &["gregory", "indian"],
                    "JP" => &["gregory", "japanese"],
                    "KR" => &["gregory", "dangi"],
                    "TW" => &["gregory", "roc", "chinese"],
                    "CN" | "HK" | "MO" | "SG" => &["gregory", "chinese"],
                    _ => &["gregory"],
                })
            })
        }),
        ("getCollations", 0, |vm, this, _| {
            list(vm, this, "co", |locale| {
                owned(match locale.id.language.as_str() {
                    "de" => &["emoji", "eor", "phonebk"],
                    "es" | "bn" | "kn" | "vi" | "fi" | "sv" => &["emoji", "eor", "trad"],
                    "zh" => &["emoji", "eor", "pinyin", "stroke", "zhuyin"],
                    "ko" => &["emoji", "eor", "searchjl"],
                    "ln" => &["emoji", "eor", "phonetic"],
                    "si" => &["dict", "emoji", "eor"],
                    "ar" => &["compat", "emoji", "eor"],
                    _ => &["emoji", "eor"],
                })
            })
        }),
        ("getHourCycles", 0, |vm, this, _| {
            list(vm, this, "hc", |locale| {
                let mut regional = locale.clone();
                let region = region_of(locale);
                if region == "001" {
                    return owned(&["h23"]);
                }
                regional.id.region = region.parse().ok();
                vec![super::hour_cycle(&regional).to_owned()]
            })
        }),
        ("getNumberingSystems", 0, |vm, this, _| {
            list(vm, this, "nu", |locale| {
                let default = super::number::default_numbering_system(locale);
                let native = match locale.id.language.as_str() {
                    "ar" => "arab",
                    "fa" | "ps" | "ur" | "ks" | "sd" => "arabext",
                    "hi" | "mr" | "ne" | "sa" | "kok" | "doi" | "mai" => "deva",
                    "as" | "bn" | "mni" => "beng",
                    "gu" => "gujr",
                    "kn" => "knda",
                    "km" => "khmr",
                    "lo" => "laoo",
                    "ml" => "mlym",
                    "my" => "mymr",
                    "or" => "orya",
                    "pa" => "guru",
                    "ta" => "tamldec",
                    "te" => "telu",
                    "th" => "thai",
                    _ => "latn",
                };
                let mut systems = vec![default];
                if native != systems[0] && systems[0] == "latn" {
                    systems.push(native.to_owned());
                }
                systems
            })
        }),
        ("getTextInfo", 0, |vm, this, _| {
            let object = this_object::<Locale>(vm, this)?;
            let directions = LocaleDirectionality::new_extended();
            let id = &Locale::of(&object).id;
            let has_none = |script: &str| matches!(script, "Zyyy" | "Zinh" | "Zzzz" | "Brai");
            let has_none = id.script.is_some_and(|script| has_none(script.as_str()));
            let direction = match &id.script {
                None => {
                    let mut locale = Locale::of(&object).clone();
                    maximize(&LocaleExpander::new_extended(), &mut locale);
                    directions.get(&locale.id)
                }
                Some(_) => directions.get(id).filter(|_| !has_none),
            };
            let direction = direction.map(|direction| match direction {
                icu::locale::Direction::RightToLeft => "rtl",
                _ => "ltr",
            });
            let direction = vm.string_or_undefined(direction);
            Ok(vm.object_of(&[("direction", direction)]))
        }),
        ("getTimeZones", 0, |vm, this, _| {
            let object = this_object::<Locale>(vm, this)?;
            let Some(region) = Locale::of(&object).id.region else {
                return Ok(Value::UNDEFINED);
            };
            let mut zones: Vec<_> = ZONES_OF_REGIONS
                .lines()
                .filter(|line| line.starts_with(region.as_str()))
                .flat_map(|line| line.split_whitespace().skip(1))
                .collect();
            zones.sort_unstable();
            Ok(string_array(vm, zones))
        }),
        ("getWeekInfo", 0, |vm, this, _| {
            let object = this_object::<Locale>(vm, this)?;
            let (first, weekend) = week_info(Locale::of(&object));
            let days: Vec<_> = weekend.iter().map(|day| Value::from_i32(*day)).collect();
            let array = vm.new_array(0);
            for (i, day) in days.into_iter().enumerate() {
                vm.define(
                    array,
                    PropertyKey::Index(i as u32),
                    day,
                    Attributes::DEFAULT,
                );
            }
            let properties = [
                ("firstDay", Value::from_i32(first)),
                ("weekend", Value::from_cell(array)),
            ];
            Ok(vm.object_of(&properties))
        }),
        ("maximize", 0, |vm, this, _| {
            likely(vm, this, |expander, locale| {
                maximize(expander, locale);
            })
        }),
        ("minimize", 0, |vm, this, _| {
            likely(vm, this, |expander, locale| {
                maximize(expander, locale);
                expander.minimize(&mut locale.id);
            })
        }),
        ("toString", 0, |vm, this, _| {
            let object: Gc<Object> = this_object::<Locale>(vm, this)?;
            let text = Locale::of(&object).to_string();
            Ok(vm.new_string_from(&text))
        }),
    ],
};

/// From `zone.tab` of the time zone database.
const ZONES_OF_REGIONS: &str = include_str!("zones.txt");

/// Returns the first day of the week, and those of the weekend, from 1 for Monday.
fn week_info(locale: &Locale) -> (i32, Vec<i32>) {
    let number = |day: Weekday| day as i32;
    let Ok(info) = WeekInformation::try_new(locale.into()) else {
        return (1, vec![6, 7]);
    };
    let days = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let asked = keyword(locale, "fw");
    let asked = days.iter().position(|day| asked.as_deref() == Some(*day));
    let first = asked.map_or(number(info.first_weekday), |index| index as i32 + 1);
    let mut weekend: Vec<_> = info.weekend().map(number).collect();
    weekend.sort_unstable();
    (first, weekend)
}

/// Whether the first locale has rules of its own for changing the case.
/// <https://tc39.es/ecma402/#sec-transform-case>
fn special_language(vm: &mut Vm, locales: Value, special: &[&str]) -> Result<Option<Locale>> {
    let requested = canonical_locales(vm, locales)?;
    let first = requested.into_iter().next();
    Ok(first.filter(|locale| special.contains(&locale.id.language.as_str())))
}

/// Returns `None` if the usual rules apply.
pub(crate) fn lower_case(vm: &mut Vm, text: &str, locales: Value) -> Result<Option<String>> {
    let locale = special_language(vm, locales, &["az", "lt", "tr"])?;
    let mapper = icu::casemap::CaseMapper::new();
    let lower = locale.map(|locale| mapper.lowercase_to_string(text, &locale.id).into_owned());
    Ok(lower)
}

/// Returns `None` if the usual rules apply.
pub(crate) fn upper_case(vm: &mut Vm, text: &str, locales: Value) -> Result<Option<String>> {
    let locale = special_language(vm, locales, &["az", "el", "hy", "lt", "tr"])?;
    let mapper = icu::casemap::CaseMapper::new();
    let upper = locale.map(|locale| mapper.uppercase_to_string(text, &locale.id).into_owned());
    Ok(upper)
}
