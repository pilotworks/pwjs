//! `Intl.ListFormat`: <https://tc39.es/ecma402/#listformat-objects>

use icu::list::ListFormatter;
use icu::list::options::{ListFormatterOptions, ListLength};
use icu::locale::Locale;

use super::locale::{canonical_locales, resolve_locale};
use super::{Class, Members, Pieces, choice, collect, read_locale_matcher, this_object};
use crate::builtins::{Result, arg};
use crate::cells::JsString;
use crate::options::*;
use crate::value::Value;
use crate::vm::Vm;

pub(super) struct ListFormat {
    locale: String,
    data: Locale,
    kind: &'static str,
    style: &'static str,
}

impl ListFormat {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        let requested = canonical_locales(vm, arg(args, 0))?;
        let options = options_object(vm, arg(args, 1))?;
        read_locale_matcher(vm, options)?;
        let resolved = resolve_locale(&requested, &mut []);
        let kinds = ["conjunction", "disjunction", "unit"];
        let kind = choice(vm, options, "type", &kinds)?.unwrap_or("conjunction");
        let style = choice(vm, options, "style", &["long", "short", "narrow"])?;
        Ok(Self {
            locale: resolved.name,
            data: resolved.data,
            kind,
            style: style.unwrap_or("long"),
        })
    }

    /// Creates one for the parts of a duration.
    pub fn for_units(data: Locale, style: &'static str) -> Self {
        Self {
            locale: String::new(),
            data,
            kind: "unit",
            style,
        }
    }

    pub fn format(&self, texts: &[String]) -> Pieces {
        let options = ListFormatterOptions::default().with_length(match self.style {
            "short" => ListLength::Short,
            "narrow" => ListLength::Narrow,
            _ => ListLength::Wide,
        });
        let prefs = (&self.data).into();
        let formatter = match self.kind {
            "disjunction" => ListFormatter::try_new_or(prefs, options),
            "unit" => ListFormatter::try_new_unit(prefs, options),
            _ => ListFormatter::try_new_and(prefs, options),
        };
        let formatter = formatter.expect("there is data for every locale");
        let pieces = collect(&formatter.format(texts.iter()), false);
        // Empty elements count as well.
        if texts.iter().all(|text| !text.is_empty()) {
            return pieces;
        }
        let marked: Vec<_> = texts.iter().map(|text| format!("\u{1}{text}")).collect();
        let mut pieces = collect(&formatter.format(marked.iter()), false);
        for piece in &mut pieces.0 {
            piece.text = piece.text.replace('\u{1}', "");
        }
        pieces
    }
}

/// <https://tc39.es/ecma402/#sec-createstringlistfromiterable>
fn string_list(vm: &mut Vm, iterable: Value) -> Result<Vec<String>> {
    if iterable.is_undefined() {
        return Ok(Vec::new());
    }
    let iterator = vm.get_iterator(iterable)?;
    let mut list = Vec::new();
    while let Some(value) = vm.step(iterator)? {
        let Some(text) = value.downcast::<JsString>() else {
            vm.close_iterator(iterator.object)?;
            return type_error(vm, "a list can only contain strings");
        };
        list.push(text.to_string_lossy());
    }
    Ok(list)
}

pub(super) const MEMBERS: Members = Members {
    getters: &[],
    methods: &[
        ("format", 1, |vm, this, args| {
            let object = this_object::<ListFormat>(vm, this)?;
            let list = string_list(vm, arg(args, 0))?;
            let text = ListFormat::of(&object).format(&list).text();
            Ok(vm.new_string_from(&text))
        }),
        ("formatToParts", 1, |vm, this, args| {
            let object = this_object::<ListFormat>(vm, this)?;
            let list = string_list(vm, arg(args, 0))?;
            let pieces = ListFormat::of(&object).format(&list);
            Ok(pieces.to_array(vm))
        }),
        ("resolvedOptions", 0, |vm, this, _| {
            let object = this_object::<ListFormat>(vm, this)?;
            let format = ListFormat::of(&object);
            let properties = [
                ("locale", vm.new_string_from(&format.locale)),
                ("type", vm.new_string_from(format.kind)),
                ("style", vm.new_string_from(format.style)),
            ];
            Ok(vm.object_of(&properties))
        }),
    ],
};
