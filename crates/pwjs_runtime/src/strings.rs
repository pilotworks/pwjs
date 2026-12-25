//! `String`: <https://tc39.es/ecma262/#sec-string-objects>

use std::cmp::Ordering;

use pwjs_gc::Gc;
use pwjs_syntax::{is_line_terminator, is_whitespace};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::builtins::{Builtin, Result, arg};
use crate::cells::JsString;
use crate::code::TemplateSite;
use crate::convert::to_boolean;
use crate::error::ErrorKind;
use crate::object::{Object, is_callable};
use crate::operators::is_nullish;
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::Vm;

const METHODS: [(&str, u32, Builtin); 47] = [
    ("anchor", 1, |vm, this, args| {
        html(vm, this, args, "a", "name")
    }),
    ("at", 1, at),
    ("big", 0, |vm, this, args| html(vm, this, args, "big", "")),
    ("blink", 0, |vm, this, args| {
        html(vm, this, args, "blink", "")
    }),
    ("bold", 0, |vm, this, args| html(vm, this, args, "b", "")),
    ("charAt", 1, char_at),
    ("charCodeAt", 1, char_code_at),
    ("codePointAt", 1, code_point_at),
    ("concat", 1, concat),
    ("endsWith", 1, ends_with),
    ("fixed", 0, |vm, this, args| html(vm, this, args, "tt", "")),
    ("fontcolor", 1, |vm, this, args| {
        html(vm, this, args, "font", "color")
    }),
    ("fontsize", 1, |vm, this, args| {
        html(vm, this, args, "font", "size")
    }),
    ("includes", 1, includes),
    ("indexOf", 1, index_of),
    ("isWellFormed", 0, is_well_formed),
    ("italics", 0, |vm, this, args| html(vm, this, args, "i", "")),
    ("lastIndexOf", 1, last_index_of),
    ("link", 1, |vm, this, args| {
        html(vm, this, args, "a", "href")
    }),
    ("localeCompare", 1, locale_compare),
    ("match", 1, match_),
    ("matchAll", 1, match_all),
    ("normalize", 0, normalize),
    ("padEnd", 1, |vm, this, args| pad(vm, this, args, false)),
    ("padStart", 1, |vm, this, args| pad(vm, this, args, true)),
    ("repeat", 1, repeat),
    ("replace", 2, |vm, this, args| {
        replace(vm, this, args, false)
    }),
    ("replaceAll", 2, |vm, this, args| {
        replace(vm, this, args, true)
    }),
    ("search", 1, search),
    ("slice", 2, slice),
    ("small", 0, |vm, this, args| {
        html(vm, this, args, "small", "")
    }),
    ("split", 2, split),
    ("startsWith", 1, starts_with),
    ("strike", 0, |vm, this, args| {
        html(vm, this, args, "strike", "")
    }),
    ("sub", 0, |vm, this, args| html(vm, this, args, "sub", "")),
    ("substr", 2, substr),
    ("substring", 2, substring),
    ("sup", 0, |vm, this, args| html(vm, this, args, "sup", "")),
    ("toLocaleLowerCase", 0, to_lower_case),
    ("toLocaleUpperCase", 0, to_upper_case),
    ("toLowerCase", 0, to_lower_case),
    ("toUpperCase", 0, to_upper_case),
    ("toWellFormed", 0, to_well_formed),
    ("trim", 0, |vm, this, _| trim(vm, this, true, true)),
    ("trimEnd", 0, |vm, this, _| trim(vm, this, false, true)),
    ("trimStart", 0, |vm, this, _| trim(vm, this, true, false)),
    // Replaced below, so that the order of the properties is known.
    ("valueOf", 0, |_, this, _| Ok(this)),
];

impl Vm {
    /// Must come before the conversions of `String.prototype` are defined.
    pub(crate) fn install_string_methods(&mut self) {
        let prototype = self.string_prototype;
        self.define_methods(prototype, &METHODS);
        // The same functions under their old names.
        for (old, new) in [("trimLeft", "trimStart"), ("trimRight", "trimEnd")] {
            let (old, new) = (self.key_from_str(old), self.key_from_str(new));
            let method = self.own_property(prototype, new).expect("just defined");
            self.define(prototype, old, method.value, Attributes::HIDDEN);
        }
    }

    /// <https://tc39.es/ecma262/#sec-isregexp>
    pub(crate) fn is_regexp(&mut self, value: Value) -> Result<bool> {
        if value.downcast::<Object>().is_none() {
            return Ok(false);
        }
        let matcher = self.get_value(value, self.symbols.match_)?;
        Ok(!matcher.is_undefined() && to_boolean(matcher))
    }

    /// Creates a regular expression from a pattern given as any value.
    fn new_regexp(&mut self, _pattern: Value, _flags: &str) -> Result {
        Err(self.throw(ErrorKind::Unsupported, "regular expressions"))
    }

    /// Joins strings that are already converted.
    pub(crate) fn concat_strings(&mut self, strings: &[Value]) -> Result {
        if let [string] = strings {
            return Ok(*string);
        }
        let parts = || {
            strings.iter().map(|string| {
                let string = string.downcast::<JsString>();
                string.expect("the compiler converted these")
            })
        };
        let length = parts().map(|part| part.units().len()).sum();
        self.check_string_length(length)?;
        let mut units = Vec::with_capacity(length);
        for part in parts() {
            units.extend_from_slice(part.units());
        }
        Ok(self.new_string(units))
    }

    /// <https://tc39.es/ecma262/#sec-gettemplateobject>
    pub(crate) fn template_object(&mut self, site: &TemplateSite) -> Value {
        if let Some(object) = site.object.get() {
            return Value::from_cell(object);
        }
        let (cooked, raw) = (RootedVec::new(self), RootedVec::new(self));
        for part in &site.strings.parts {
            let text = part.cooked.clone();
            cooked.push(text.map_or(Value::UNDEFINED, |units| self.new_string(units)));
            raw.push(self.new_string(part.raw.clone()));
        }
        let (object, raw) = (self.array_from(&cooked), self.array_from(&raw));
        let key = self.key_from_str("raw");
        self.define(object, key, Value::from_cell(raw), Attributes::NONE);
        for array in [object, raw] {
            crate::builtins::freeze(self, array);
        }
        // The write barrier goes here.
        site.object.set(Some(object));
        Value::from_cell(object)
    }
}

/// Converts `this` for a method that works on any value except `undefined` and `null`.
fn this_string(vm: &mut Vm, this: Value) -> Result<Gc<JsString>> {
    check_this(vm, this)?;
    vm.to_js_string(this)
}

fn check_this(vm: &mut Vm, this: Value) -> Result<()> {
    if is_nullish(this) {
        let message = format!("a method of String.prototype was called on {this:?}");
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(())
}

/// Finds `needle` from `start` on.
pub(crate) fn find(haystack: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    let Some(first) = needle.first() else {
        return (start <= haystack.len()).then_some(start);
    };
    let last = haystack.len().checked_sub(needle.len())?;
    let mut position = start;
    while position <= last {
        let rest = &haystack[position..=last];
        position += rest.iter().position(|unit| unit == first)?;
        if haystack[position..].starts_with(needle) {
            return Some(position);
        }
        position += 1;
    }
    None
}

/// Returns the code point at `index`, which may be a lone surrogate, with its length.
pub(crate) fn code_point(units: &[u16], index: usize) -> (u32, usize) {
    match units[index..] {
        [high @ 0xD800..=0xDBFF, low @ 0xDC00..=0xDFFF, ..] => {
            let high = (u32::from(high) - 0xD800) << 10;
            (0x10000 + high + (u32::from(low) - 0xDC00), 2)
        }
        _ => (u32::from(units[index]), 1),
    }
}

pub(crate) fn push_code_point(units: &mut Vec<u16>, code_point: u32) {
    match char::from_u32(code_point) {
        Some(c) => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        None => units.push(code_point as u16),
    }
}

/// Applies `convert` to the valid parts of a string, and keeps lone surrogates.
fn map_text(units: &[u16], convert: impl Fn(&str) -> String) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut text = String::new();
    for c in char::decode_utf16(units.iter().copied()) {
        match c {
            Ok(c) => text.push(c),
            Err(lone) => {
                out.extend(convert(&text).encode_utf16());
                text.clear();
                out.push(lone.unpaired_surrogate());
            }
        }
    }
    out.extend(convert(&text).encode_utf16());
    out
}

// Characters

fn unit_at(vm: &mut Vm, this: Value, position: Value) -> Result<Option<(Gc<JsString>, usize)>> {
    let string = this_string(vm, this)?;
    let position = vm.to_integer(position)?;
    let is_inside = position >= 0.0 && position < string.units().len() as f64;
    Ok(is_inside.then_some((string, position as usize)))
}

fn at(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let position = vm.to_integer(arg(args, 0))?;
    let length = string.units().len() as f64;
    let position = if position < 0.0 {
        length + position
    } else {
        position
    };
    if position < 0.0 || position >= length {
        return Ok(Value::UNDEFINED);
    }
    Ok(vm.new_string([string.units()[position as usize]]))
}

fn char_at(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    Ok(match unit_at(vm, this, arg(args, 0))? {
        Some((string, index)) => vm.new_string([string.units()[index]]),
        None => vm.new_string([]),
    })
}

fn char_code_at(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    Ok(match unit_at(vm, this, arg(args, 0))? {
        Some((string, index)) => Value::from_i32(i32::from(string.units()[index])),
        None => Value::from_f64(f64::NAN),
    })
}

fn code_point_at(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    Ok(match unit_at(vm, this, arg(args, 0))? {
        Some((string, index)) => Value::from_i32(code_point(string.units(), index).0 as i32),
        None => Value::UNDEFINED,
    })
}

/// <https://tc39.es/ecma262/#sec-string.fromcodepoint>
pub(crate) fn from_code_point(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let mut units = Vec::with_capacity(args.len());
    for value in args {
        let n = vm.to_number(*value)?;
        if n.trunc() != n || !(0.0..=f64::from(0x10_FFFF)).contains(&n) {
            let message = format!("{} is not a code point", crate::number_to_string(n));
            return Err(vm.throw(ErrorKind::RangeError, message));
        }
        push_code_point(&mut units, n as u32);
    }
    Ok(vm.new_string(units))
}

/// <https://tc39.es/ecma262/#sec-string.raw>
pub(crate) fn raw(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let cooked = vm.to_object(arg(args, 0))?;
    let key = vm.key_from_str("raw");
    let literals = vm.get(cooked, key)?;
    let literals = vm.to_object(literals)?;
    let length = vm.length_of(literals)?;
    let mut units = Vec::new();
    for index in 0..length {
        let part = vm.get_index(literals, index)?;
        vm.append_string(part, &mut units)?;
        if index + 1 < length
            && let Some(value) = args.get(index as usize + 1)
        {
            vm.append_string(*value, &mut units)?;
        }
        vm.check_string_length(units.len())?;
    }
    Ok(vm.new_string(units))
}

// Parts

fn concat(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let mut units = string.units().to_vec();
    for value in args {
        vm.append_string(*value, &mut units)?;
        vm.check_string_length(units.len())?;
    }
    Ok(vm.new_string(units))
}

/// Converts a position, where `undefined` stands for `default`, and limits it.
fn clamped(vm: &mut Vm, value: Value, length: usize, default: usize) -> Result<usize> {
    if value.is_undefined() {
        return Ok(default);
    }
    Ok(vm.to_integer(value)?.clamp(0.0, length as f64) as usize)
}

/// Like [`clamped`], and negative numbers count from the end.
fn relative(vm: &mut Vm, value: Value, length: usize, default: usize) -> Result<usize> {
    if value.is_undefined() {
        return Ok(default);
    }
    let position = vm.to_integer(value)?;
    let length = length as f64;
    let position = if position < 0.0 {
        length + position
    } else {
        position
    };
    Ok(position.clamp(0.0, length) as usize)
}

fn part(vm: &mut Vm, string: Gc<JsString>, start: usize, end: usize) -> Value {
    if start == 0 && end == string.units().len() {
        return Value::from_cell(string);
    }
    let units = string.units().get(start..end).unwrap_or(&[]);
    vm.new_string(units.to_vec())
}

fn slice(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let length = string.units().len();
    let start = relative(vm, arg(args, 0), length, 0)?;
    let end = relative(vm, arg(args, 1), length, length)?;
    Ok(part(vm, string, start, end))
}

fn substring(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let length = string.units().len();
    let start = clamped(vm, arg(args, 0), length, 0)?;
    let end = clamped(vm, arg(args, 1), length, length)?;
    Ok(part(vm, string, start.min(end), start.max(end)))
}

/// <https://tc39.es/ecma262/#sec-string.prototype.substr>
fn substr(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let length = string.units().len();
    let start = relative(vm, arg(args, 0), length, 0)?;
    let count = clamped(vm, arg(args, 1), length, length)?;
    Ok(part(vm, string, start, (start + count).min(length)))
}

fn trim(vm: &mut Vm, this: Value, start: bool, end: bool) -> Result {
    let string = this_string(vm, this)?;
    let units = string.units();
    let is_space = |unit: &u16| {
        char::from_u32(u32::from(*unit)).is_some_and(|c| is_whitespace(c) || is_line_terminator(c))
    };
    let mut from = 0;
    let mut to = units.len();
    if start {
        from = units.iter().take_while(|unit| is_space(unit)).count();
    }
    if end {
        let spaces = units[from..].iter().rev().take_while(|unit| is_space(unit));
        to -= spaces.count();
    }
    Ok(part(vm, string, from, to))
}

/// <https://tc39.es/ecma262/#sec-stringpaddingbuiltinsimpl>
fn pad(vm: &mut Vm, this: Value, args: &[Value], at_start: bool) -> Result {
    let string = this_string(vm, this)?;
    let length = vm.to_integer(arg(args, 0))?;
    let current = string.units().len();
    if length <= current as f64 {
        return Ok(Value::from_cell(string));
    }
    let filler = match arg(args, 1) {
        value if value.is_undefined() => vec![u16::from(b' ')],
        value => vm.to_js_string(value)?.units().to_vec(),
    };
    if filler.is_empty() {
        return Ok(Value::from_cell(string));
    }
    vm.check_string_length(length.min(usize::MAX as f64) as usize)?;
    let padding = filler.iter().copied().cycle();
    let padding = padding.take(length as usize - current);
    let own = string.units().iter().copied();
    let units: Vec<u16> = if at_start {
        padding.chain(own).collect()
    } else {
        own.chain(padding).collect()
    };
    Ok(vm.new_string(units))
}

fn repeat(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let count = vm.to_integer(arg(args, 0))?;
    if count < 0.0 || count.is_infinite() {
        let message = "a string cannot be repeated this many times";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    if string.units().is_empty() {
        return Ok(vm.new_string([]));
    }
    let length = string.units().len() as f64 * count;
    vm.check_string_length(length as usize)?;
    Ok(vm.new_string(string.units().repeat(count as usize)))
}

/// <https://tc39.es/ecma262/#sec-createhtml>
fn html(vm: &mut Vm, this: Value, args: &[Value], tag: &str, attribute: &str) -> Result {
    let string = this_string(vm, this)?;
    let mut units: Vec<u16> = format!("<{tag}").encode_utf16().collect();
    if !attribute.is_empty() {
        units.extend(format!(" {attribute}=\"").encode_utf16());
        let value = vm.to_js_string(arg(args, 0))?;
        for unit in value.units() {
            if *unit == u16::from(b'"') {
                units.extend("&quot;".encode_utf16());
            } else {
                units.push(*unit);
            }
        }
        units.push(u16::from(b'"'));
    }
    units.push(u16::from(b'>'));
    units.extend_from_slice(string.units());
    units.extend(format!("</{tag}>").encode_utf16());
    Ok(vm.new_string(units))
}

// Searching

/// Converts what to search for. Regular expressions are most likely a mistake.
fn search_string(vm: &mut Vm, value: Value) -> Result<Gc<JsString>> {
    if vm.is_regexp(value)? {
        let message = "this method does not accept a regular expression";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    vm.to_js_string(value)
}

fn includes(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let wanted = search_string(vm, arg(args, 0))?;
    let start = clamped(vm, arg(args, 1), string.units().len(), 0)?;
    let found = find(string.units(), wanted.units(), start);
    Ok(Value::from_bool(found.is_some()))
}

fn starts_with(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let wanted = search_string(vm, arg(args, 0))?;
    let start = clamped(vm, arg(args, 1), string.units().len(), 0)?;
    let found = string.units()[start..].starts_with(wanted.units());
    Ok(Value::from_bool(found))
}

fn ends_with(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let wanted = search_string(vm, arg(args, 0))?;
    let length = string.units().len();
    let end = clamped(vm, arg(args, 1), length, length)?;
    let found = string.units()[..end].ends_with(wanted.units());
    Ok(Value::from_bool(found))
}

fn position(index: Option<usize>) -> Value {
    index.map_or(Value::from_i32(-1), |index| Value::from_f64(index as f64))
}

fn index_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let wanted = vm.to_js_string(arg(args, 0))?;
    let start = clamped(vm, arg(args, 1), string.units().len(), 0)?;
    Ok(position(find(string.units(), wanted.units(), start)))
}

fn last_index_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let wanted = vm.to_js_string(arg(args, 0))?;
    let start = vm.to_number(arg(args, 1))?;
    let units = string.units();
    let Some(last) = units.len().checked_sub(wanted.units().len()) else {
        return Ok(position(None));
    };
    let start = if start.is_nan() {
        last
    } else {
        start.trunc().clamp(0.0, last as f64) as usize
    };
    let mut candidates = (0..=start).rev();
    Ok(position(
        candidates.find(|start| units[*start..].starts_with(wanted.units())),
    ))
}

// Comparing and converting

fn is_well_formed(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let mut characters = char::decode_utf16(string.units().iter().copied());
    Ok(Value::from_bool(characters.all(|c| c.is_ok())))
}

fn to_well_formed(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    Ok(vm.new_string_from(&string.to_string_lossy()))
}

fn to_lower_case(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    Ok(vm.new_string(map_text(string.units(), str::to_lowercase)))
}

fn to_upper_case(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    Ok(vm.new_string(map_text(string.units(), str::to_uppercase)))
}

/// <https://tc39.es/ecma262/#sec-string.prototype.normalize>
fn normalize(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let string = this_string(vm, this)?;
    let form = match arg(args, 0) {
        value if value.is_undefined() => "NFC".to_owned(),
        value => vm.to_js_string(value)?.to_string_lossy(),
    };
    let convert: fn(&str) -> String = match form.as_str() {
        "NFC" => |text| text.nfc().collect(),
        "NFD" => |text| text.nfd().collect(),
        "NFKC" => |text| text.nfkc().collect(),
        "NFKD" => |text| text.nfkd().collect(),
        _ => {
            let message = "the normalization form must be NFC, NFD, NFKC or NFKD";
            return Err(vm.throw(ErrorKind::RangeError, message));
        }
    };
    Ok(vm.new_string(map_text(string.units(), convert)))
}

/// Compares letters first, then accents, then upper and lower case. Without `Intl`, the
/// spec leaves the order open, except that canonically equivalent strings are equal.
fn locale_compare(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let a = this_string(vm, this)?;
    let b = vm.to_js_string(arg(args, 0))?;
    let decompose = |string: Gc<JsString>| -> String { string.to_string_lossy().nfd().collect() };
    let (a, b) = (decompose(a), decompose(b));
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
    Ok(Value::from_i32(match order {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }))
}

// Methods that leave the work to a regular expression

/// Calls the method of `pattern` with this symbol, if it is an object that has one.
fn delegate(
    vm: &mut Vm,
    pattern: Value,
    symbol: PropertyKey,
    args: &[Value],
) -> Result<Option<Value>> {
    if pattern.downcast::<Object>().is_none() {
        return Ok(None);
    }
    match vm.get_method(pattern, symbol)? {
        Some(method) => vm.call(method, pattern, args).map(Some),
        None => Ok(None),
    }
}

/// Creates a regular expression and calls its method with this symbol.
fn with_new_regexp(
    vm: &mut Vm,
    string: Gc<JsString>,
    pattern: Value,
    flags: &str,
    symbol: PropertyKey,
) -> Result {
    let regexp = vm.new_regexp(pattern, flags)?;
    let method = vm.get_value(regexp, symbol)?;
    vm.call(method, regexp, &[Value::from_cell(string)])
}

fn match_(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_this(vm, this)?;
    let (pattern, symbol) = (arg(args, 0), vm.symbols.match_);
    if let Some(result) = delegate(vm, pattern, symbol, &[this])? {
        return Ok(result);
    }
    let string = vm.to_js_string(this)?;
    with_new_regexp(vm, string, pattern, "", symbol)
}

fn search(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_this(vm, this)?;
    let (pattern, symbol) = (arg(args, 0), vm.symbols.search);
    if let Some(result) = delegate(vm, pattern, symbol, &[this])? {
        return Ok(result);
    }
    let string = vm.to_js_string(this)?;
    with_new_regexp(vm, string, pattern, "", symbol)
}

/// Throws for a regular expression without the `g` flag.
fn check_global(vm: &mut Vm, pattern: Value) -> Result<()> {
    if !vm.is_regexp(pattern)? {
        return Ok(());
    }
    let key = vm.key_from_str("flags");
    let flags = vm.get_value(pattern, key)?;
    check_this(vm, flags)?;
    let flags = vm.to_js_string(flags)?;
    if !flags.units().contains(&u16::from(b'g')) {
        let message = "this method needs a regular expression with the `g` flag";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(())
}

fn match_all(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_this(vm, this)?;
    let (pattern, symbol) = (arg(args, 0), vm.symbols.match_all);
    if pattern.downcast::<Object>().is_some() {
        check_global(vm, pattern)?;
        if let Some(result) = delegate(vm, pattern, symbol, &[this])? {
            return Ok(result);
        }
    }
    let string = vm.to_js_string(this)?;
    with_new_regexp(vm, string, pattern, "g", symbol)
}

/// <https://tc39.es/ecma262/#sec-string.prototype.replace>
fn replace(vm: &mut Vm, this: Value, args: &[Value], all: bool) -> Result {
    check_this(vm, this)?;
    let (pattern, replacement) = (arg(args, 0), arg(args, 1));
    if pattern.downcast::<Object>().is_some() {
        if all {
            check_global(vm, pattern)?;
        }
        let symbol = vm.symbols.replace;
        if let Some(result) = delegate(vm, pattern, symbol, &[this, replacement])? {
            return Ok(result);
        }
    }
    let string = vm.to_js_string(this)?;
    let wanted = vm.to_js_string(pattern)?;
    let template = if is_callable(replacement) {
        None
    } else {
        Some(vm.to_js_string(replacement)?)
    };
    let (units, wanted_units) = (string.units(), wanted.units());
    let mut out = Vec::new();
    let mut end = 0;
    let mut next = find(units, wanted_units, 0);
    while let Some(start) = next {
        out.extend_from_slice(&units[end..start]);
        match template {
            Some(template) => {
                let matched = Match {
                    string: units,
                    start,
                    end: start + wanted_units.len(),
                    captures: &[],
                    groups: None,
                };
                matched.substitute(vm, template.units(), &mut out)?;
            }
            None => {
                let args = [
                    Value::from_cell(wanted),
                    Value::from_f64(start as f64),
                    Value::from_cell(string),
                ];
                let result = vm.call(replacement, Value::UNDEFINED, &args)?;
                vm.append_string(result, &mut out)?;
            }
        }
        vm.check_string_length(out.len())?;
        end = start + wanted_units.len();
        if !all {
            break;
        }
        next = find(units, wanted_units, start + wanted_units.len().max(1));
    }
    if end == 0 && out.is_empty() {
        return Ok(Value::from_cell(string));
    }
    out.extend_from_slice(&units[end..]);
    vm.check_string_length(out.len())?;
    Ok(vm.new_string(out))
}

/// What a replacement text can refer to.
pub(crate) struct Match<'a> {
    pub string: &'a [u16],
    pub start: usize,
    pub end: usize,
    /// Strings, or `undefined` for groups that did not take part.
    pub captures: &'a [Value],
    pub groups: Option<Gc<Object>>,
}

impl Match<'_> {
    /// <https://tc39.es/ecma262/#sec-getsubstitution>
    pub fn substitute(&self, vm: &mut Vm, template: &[u16], out: &mut Vec<u16>) -> Result<()> {
        const DOLLAR: u16 = b'$' as u16;
        let digit = |index: usize| {
            let unit = *template.get(index)?;
            let digit = unit
                .checked_sub(u16::from(b'0'))
                .filter(|digit| *digit < 10)?;
            Some(usize::from(digit))
        };
        let mut index = 0;
        while index < template.len() {
            if template[index] != DOLLAR || index + 1 == template.len() {
                out.push(template[index]);
                index += 1;
                continue;
            }
            let next = u8::try_from(template[index + 1]).unwrap_or(0);
            let mut used = 2;
            match next {
                b'$' => out.push(DOLLAR),
                b'&' => out.extend_from_slice(&self.string[self.start..self.end]),
                b'`' => out.extend_from_slice(&self.string[..self.start]),
                b'\'' => {
                    out.extend_from_slice(self.string.get(self.end..).unwrap_or(&[]));
                }
                b'0'..=b'9' => {
                    let first = digit(index + 1).unwrap_or(0);
                    let mut number = first;
                    // Two digits, unless there are fewer groups.
                    if let Some(second) = digit(index + 2)
                        && (1..=self.captures.len()).contains(&(first * 10 + second))
                    {
                        number = first * 10 + second;
                        used = 3;
                    }
                    match number.checked_sub(1).and_then(|n| self.captures.get(n)) {
                        Some(capture) if capture.is_undefined() => {}
                        Some(capture) => vm.append_string(*capture, out)?,
                        None => out.extend_from_slice(&template[index..index + used]),
                    }
                }
                b'<' if let Some(groups) = self.groups => {
                    let name = &template[index + 2..];
                    match name.iter().position(|unit| *unit == u16::from(b'>')) {
                        Some(length) => {
                            let key = vm.key(&name[..length]);
                            let capture = vm.get(groups, key)?;
                            if !capture.is_undefined() {
                                vm.append_string(capture, out)?;
                            }
                            used = length + 3;
                        }
                        None => {
                            out.push(DOLLAR);
                            used = 1;
                        }
                    }
                }
                _ => {
                    out.push(DOLLAR);
                    used = 1;
                }
            }
            index += used;
        }
        Ok(())
    }
}

/// <https://tc39.es/ecma262/#sec-string.prototype.split>
fn split(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_this(vm, this)?;
    let (separator, limit) = (arg(args, 0), arg(args, 1));
    let symbol = vm.symbols.split;
    if let Some(result) = delegate(vm, separator, symbol, &[this, limit])? {
        return Ok(result);
    }
    let string = vm.to_js_string(this)?;
    let limit = if limit.is_undefined() {
        u32::MAX
    } else {
        vm.to_int32(limit)? as u32
    };
    let separator_string = vm.to_js_string(separator)?;
    let parts = RootedVec::new(vm);
    if limit == 0 {
        return Ok(Value::from_cell(vm.array_from(&parts)));
    }
    let (units, separator_units) = (string.units(), separator_string.units());
    if separator.is_undefined() {
        parts.push(Value::from_cell(string));
    } else if separator_units.is_empty() {
        for unit in units.iter().take(limit as usize) {
            parts.push(vm.new_string([*unit]));
        }
    } else {
        let mut start = 0;
        while let Some(end) = find(units, separator_units, start) {
            parts.push(vm.new_string(units[start..end].to_vec()));
            if parts.len() == limit as usize {
                return Ok(Value::from_cell(vm.array_from(&parts)));
            }
            start = end + separator_units.len();
        }
        parts.push(vm.new_string(units[start..].to_vec()));
    }
    Ok(Value::from_cell(vm.array_from(&parts)))
}
