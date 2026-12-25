//! `encodeURI` and the like: <https://tc39.es/ecma262/#sec-uri-handling-functions>

use crate::builtins::{Builtin, Result, arg};
use crate::error::ErrorKind;
use crate::strings::push_code_point;
use crate::value::Value;
use crate::vm::Vm;

const UNRESERVED: &str = "-_.!~*'()";
const RESERVED: &str = ";/?:@&=+$,#";

impl Vm {
    pub(crate) fn install_uri_functions(&mut self) {
        let methods: [(&str, u32, Builtin); 6] = [
            ("decodeURI", 1, |vm, _, args| decode(vm, args, RESERVED)),
            ("decodeURIComponent", 1, |vm, _, args| decode(vm, args, "")),
            ("encodeURI", 1, |vm, _, args| encode(vm, args, RESERVED)),
            ("encodeURIComponent", 1, |vm, _, args| encode(vm, args, "")),
            ("escape", 1, escape),
            ("unescape", 1, unescape),
        ];
        self.define_methods(self.realm.global_object, &methods);
    }
}

/// Escapes everything except for letters, digits and a few others, including `keep`.
fn encode(vm: &mut Vm, args: &[Value], keep: &str) -> Result {
    let string = vm.to_js_string(arg(args, 0))?;
    let mut out = String::new();
    for c in char::decode_utf16(string.units().iter().copied()) {
        let Ok(c) = c else {
            let message = "the text contains half of a surrogate pair";
            return Err(vm.throw(ErrorKind::URIError, message));
        };
        if c.is_ascii_alphanumeric() || UNRESERVED.contains(c) || keep.contains(c) {
            out.push(c);
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    vm.check_string_length(out.len())?;
    Ok(vm.new_string_from(&out))
}

/// Reads two hexadecimal digits.
fn hex_byte(units: &[u16]) -> Option<u8> {
    hex(units.get(..2)?).map(|value| value as u8)
}

fn hex(units: &[u16]) -> Option<u32> {
    units.iter().try_fold(0, |value, unit| {
        let digit = char::from_u32(u32::from(*unit))?.to_digit(16)?;
        Some(value * 16 + digit)
    })
}

/// Replaces escapes, except for those that stand for a character in `keep`.
fn decode(vm: &mut Vm, args: &[Value], keep: &str) -> Result {
    let string = vm.to_js_string(arg(args, 0))?;
    let units = string.units();
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        if units[index] != u16::from(b'%') {
            out.push(units[index]);
            index += 1;
            continue;
        }
        let Some((c, length)) = decode_character(&units[index..]) else {
            let message = "the text contains an invalid escape";
            return Err(vm.throw(ErrorKind::URIError, message));
        };
        if keep.contains(c) {
            out.extend_from_slice(&units[index..index + length]);
        } else {
            out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        }
        index += length;
    }
    Ok(vm.new_string(out))
}

/// Decodes the escaped UTF-8 bytes of one character. Returns how many units they take.
fn decode_character(units: &[u16]) -> Option<(char, usize)> {
    let byte = |index: usize| {
        let units = units.get(index * 3..)?;
        (units.first() == Some(&u16::from(b'%')))
            .then(|| hex_byte(&units[1..]))
            .flatten()
    };
    let first = byte(0)?;
    let count = match first {
        0..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => return None,
    };
    let bytes = (0..count).map(byte).collect::<Option<Vec<u8>>>()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    Some((text.chars().next()?, count * 3))
}

/// <https://tc39.es/ecma262/#sec-escape-string>
fn escape(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let string = vm.to_js_string(arg(args, 0))?;
    let mut out = String::new();
    for unit in string.units() {
        match u8::try_from(*unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || b"@*_+-./".contains(&byte) => {
                out.push(char::from(byte));
            }
            Ok(byte) => out.push_str(&format!("%{byte:02X}")),
            Err(_) => out.push_str(&format!("%u{unit:04X}")),
        }
    }
    Ok(vm.new_string_from(&out))
}

/// <https://tc39.es/ecma262/#sec-unescape-string>
fn unescape(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let string = vm.to_js_string(arg(args, 0))?;
    let units = string.units();
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let rest = &units[index..];
        let escape = match rest {
            [37, 117, digits @ ..] if digits.len() >= 4 => hex(&digits[..4]).map(|v| (v, 6)),
            [37, digits @ ..] if digits.len() >= 2 => hex(&digits[..2]).map(|v| (v, 3)),
            _ => None,
        };
        let (value, length) = escape.unwrap_or((u32::from(rest[0]), 1));
        push_code_point(&mut out, value);
        index += length;
    }
    Ok(vm.new_string(out))
}
