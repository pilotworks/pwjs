//! Takes the place of `intl` in builds without that feature. There is no global `Intl`, and
//! the methods that depend on the locale always behave like for American English.

use std::cmp::Ordering;

use pwjs_gc::{Trace, Tracer};
use temporal::Duration;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::builtins::Result;
use crate::value::Value;
use crate::vm::Vm;

/// No object is of this kind.
pub(crate) enum IntlObject {}

// SAFETY: there is nothing to report.
unsafe impl Trace for IntlObject {
    fn trace(&self, _: &mut Tracer<'_>) {
        match *self {}
    }
}

/// Which of the methods of `Date` this is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    All,
    Date,
    Time,
}

impl Vm {
    pub(crate) fn install_intl(&mut self) {}
}

pub(crate) fn date_text(vm: &mut Vm, time: f64, _: &[Value], kind: Kind) -> Result {
    let (date, clock) = match crate::dates::american_text(time) {
        Some(texts) => texts,
        None => return Ok(vm.new_string_from("Invalid Date")),
    };
    let text = match kind {
        Kind::All => format!("{date}, {clock}"),
        Kind::Date => date,
        Kind::Time => clock,
    };
    Ok(vm.new_string_from(&text))
}

pub(crate) fn temporal_text(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let key = vm.key_from_str("toJSON");
    let method = vm.get_value(this, key)?;
    vm.call(method, this, &[])
}

pub(crate) fn duration_text(vm: &mut Vm, duration: &Duration, _: &[Value]) -> Result {
    Ok(vm.new_string_from(&duration.to_string()))
}

pub(crate) fn lower_case(_: &mut Vm, _: &str, _: Value) -> Result<Option<String>> {
    Ok(None)
}

pub(crate) fn upper_case(_: &mut Vm, _: &str, _: Value) -> Result<Option<String>> {
    Ok(None)
}

/// Compares letters first, then accents, then the case.
pub(crate) fn locale_compare(_: &mut Vm, a: &[u16], b: &[u16], _: &[Value]) -> Result<Ordering> {
    let decompose = |units| -> String { String::from_utf16_lossy(units).nfd().collect() };
    let (a, b): (String, String) = (decompose(a), decompose(b));
    let letters = |text: &str| -> String {
        let letters = text.chars().filter(|c| !is_combining_mark(*c));
        letters.flat_map(char::to_lowercase).collect()
    };
    let accents = |text: &str| -> String { text.chars().flat_map(char::to_lowercase).collect() };
    let order = letters(&a)
        .cmp(&letters(&b))
        .then_with(|| accents(&a).cmp(&accents(&b)))
        // Lower case comes first.
        .then_with(|| b.cmp(&a));
    Ok(order)
}
