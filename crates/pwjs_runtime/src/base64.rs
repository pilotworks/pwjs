//! Bytes as text: <https://tc39.es/ecma262/#sec-uint8array.prototype.tobase64>

use pwjs_gc::Gc;

use crate::buffers::ElementKind;
use crate::builtins::{Builtin, Result, arg};
use crate::cells::JsString;
use crate::convert::to_boolean;
use crate::error::ErrorKind;
use crate::object::Object;
use crate::typed_arrays::{TypedArray, typed_array};
use crate::value::Value;
use crate::vm::Vm;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Clone, Copy, PartialEq, Eq)]
enum LastChunk {
    Loose,
    Strict,
    StopBeforePartial,
}

/// What came out of some text.
struct Decoded {
    bytes: Vec<u8>,
    /// How much of the text these are from.
    read: usize,
    /// Set if the text after that is invalid.
    error: Option<&'static str>,
}

impl Vm {
    pub(crate) fn install_base64(&mut self) {
        let (prototype, class) = self.realm.typed_arrays[ElementKind::Uint8 as usize];
        let methods: [(&str, u32, Builtin); 2] =
            [("fromBase64", 1, from_base64), ("fromHex", 1, from_hex)];
        self.define_methods(class, &methods);
        let methods: [(&str, u32, Builtin); 4] = [
            ("setFromBase64", 1, set_from_base64),
            ("setFromHex", 1, set_from_hex),
            ("toBase64", 0, to_base64),
            ("toHex", 0, to_hex),
        ];
        self.define_methods(prototype, &methods);
    }

    /// <https://tc39.es/ecma262/#sec-validateuint8array>
    fn this_bytes(&mut self, this: Value) -> Result<Gc<Object>> {
        let object = this.downcast::<Object>().filter(|object| {
            typed_array(object).is_some_and(|array| array.kind == ElementKind::Uint8)
        });
        object.ok_or_else(|| self.throw(ErrorKind::TypeError, "this method needs a Uint8Array"))
    }

    fn check_mutable(&mut self, target: Gc<Object>) -> Result<()> {
        if typed_array(&target).is_some_and(TypedArray::is_immutable) {
            return Err(self.throw_immutable());
        }
        Ok(())
    }

    fn text(&mut self, value: Value) -> Result<Gc<JsString>> {
        value
            .downcast()
            .ok_or_else(|| self.throw(ErrorKind::TypeError, "the text must be a string"))
    }

    /// Returns the options object, if there is one.
    /// <https://tc39.es/ecma262/#sec-getoptionsobject>
    fn options(&mut self, value: Value) -> Result<Option<Gc<Object>>> {
        if value.is_undefined() {
            return Ok(None);
        }
        let object = value.downcast();
        let error = "the options must be an object";
        object
            .map(Some)
            .ok_or_else(|| self.throw(ErrorKind::TypeError, error))
    }

    /// Returns the index of the option's value among `names`. The first one is the default.
    fn choice(&mut self, options: Option<Gc<Object>>, name: &str, names: &[&str]) -> Result<usize> {
        let Some(options) = options else {
            return Ok(0);
        };
        let key = self.key_from_str(name);
        let value = self.get(options, key)?;
        if value.is_undefined() {
            return Ok(0);
        }
        let text = value
            .downcast::<JsString>()
            .map(|text| text.to_string_lossy());
        let index = names.iter().position(|name| text.as_deref() == Some(name));
        index.ok_or_else(|| {
            let message = format!("`{name}` must be one of {}", names.join(", "));
            self.throw(ErrorKind::TypeError, message)
        })
    }

    fn is_url_alphabet(&mut self, options: Option<Gc<Object>>) -> Result<bool> {
        Ok(self.choice(options, "alphabet", &["base64", "base64url"])? == 1)
    }

    fn decoding_options(&mut self, value: Value) -> Result<(bool, LastChunk)> {
        let options = self.options(value)?;
        let is_url = self.is_url_alphabet(options)?;
        let names = ["loose", "strict", "stop-before-partial"];
        let last = match self.choice(options, "lastChunkHandling", &names)? {
            0 => LastChunk::Loose,
            1 => LastChunk::Strict,
            _ => LastChunk::StopBeforePartial,
        };
        Ok((is_url, last))
    }

    fn new_bytes(&mut self, decoded: Decoded) -> Result {
        if let Some(message) = decoded.error {
            return Err(self.throw(ErrorKind::SyntaxError, message));
        }
        let (prototype, _) = self.realm.typed_arrays[ElementKind::Uint8 as usize];
        let array = self.new_byte_array(prototype, &decoded.bytes)?;
        Ok(Value::from_cell(array))
    }

    /// Writes the bytes, also those before an error, and returns how much was used.
    fn write_decoded(&mut self, target: Gc<Object>, decoded: &Decoded) -> Result {
        typed_array(&target)
            .expect("the caller checked")
            .write_bytes(&decoded.bytes);
        if let Some(message) = decoded.error {
            return Err(self.throw(ErrorKind::SyntaxError, message));
        }
        let result = self.new_object(Some(self.realm.object_prototype));
        for (name, count) in [("read", decoded.read), ("written", decoded.bytes.len())] {
            let key = self.key_from_str(name);
            let count = Value::from_f64(count as f64);
            self.define(result, key, count, crate::property::Attributes::DEFAULT);
        }
        Ok(Value::from_cell(result))
    }
}

fn from_base64(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let text = vm.text(arg(args, 0))?;
    let (is_url, last) = vm.decoding_options(arg(args, 1))?;
    vm.new_bytes(decode_base64(text.units(), is_url, last, usize::MAX))
}

fn set_from_base64(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let target = vm.this_bytes(this)?;
    vm.check_mutable(target)?;
    let text = vm.text(arg(args, 0))?;
    let (is_url, last) = vm.decoding_options(arg(args, 1))?;
    let (_, length) = vm.check_typed_array(this)?;
    let decoded = decode_base64(text.units(), is_url, last, length);
    vm.write_decoded(target, &decoded)
}

fn from_hex(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let text = vm.text(arg(args, 0))?;
    vm.new_bytes(decode_hex(text.units(), usize::MAX))
}

fn set_from_hex(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let target = vm.this_bytes(this)?;
    vm.check_mutable(target)?;
    let text = vm.text(arg(args, 0))?;
    let (_, length) = vm.check_typed_array(this)?;
    let decoded = decode_hex(text.units(), length);
    vm.write_decoded(target, &decoded)
}

fn to_base64(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.this_bytes(this)?;
    let options = vm.options(arg(args, 0))?;
    let is_url = vm.is_url_alphabet(options)?;
    let mut omits_padding = false;
    if let Some(options) = options {
        let key = vm.key_from_str("omitPadding");
        omits_padding = to_boolean(vm.get(options, key)?);
    }
    vm.check_typed_array(this)?;
    let bytes = typed_array(&object).expect("just checked").to_bytes();
    vm.check_string_length(bytes.len().div_ceil(3) * 4)?;
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let bits = chunk
            .iter()
            .zip([16, 8, 0])
            .fold(0, |bits, (byte, shift)| bits | u32::from(*byte) << shift);
        for index in 0..4 {
            if index <= chunk.len() {
                let digit = ALPHABET[(bits >> (18 - index * 6) & 63) as usize];
                out.push(u16::from(match digit {
                    b'+' if is_url => b'-',
                    b'/' if is_url => b'_',
                    digit => digit,
                }));
            } else if !omits_padding {
                out.push(u16::from(b'='));
            }
        }
    }
    Ok(vm.new_string(out))
}

fn to_hex(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.this_bytes(this)?;
    vm.check_typed_array(this)?;
    let bytes = typed_array(&object).expect("just checked").to_bytes();
    vm.check_string_length(bytes.len() * 2)?;
    let digits = bytes.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    let text: Vec<u16> = digits
        .map(|digit| u16::from(b"0123456789abcdef"[usize::from(digit)]))
        .collect();
    Ok(vm.new_string(text))
}

/// <https://tc39.es/ecma262/#sec-fromhex>
fn decode_hex(units: &[u16], max: usize) -> Decoded {
    let mut decoded = Decoded {
        bytes: Vec::new(),
        read: 0,
        error: None,
    };
    if !units.len().is_multiple_of(2) {
        decoded.error = Some("the text must have an even length");
        return decoded;
    }
    for pair in units.chunks(2).take(max) {
        let digit = |unit: u16| char::from_u32(unit.into())?.to_digit(16);
        let (Some(high), Some(low)) = (digit(pair[0]), digit(pair[1])) else {
            decoded.error = Some("the text has a character that is not a hexadecimal digit");
            return decoded;
        };
        decoded.bytes.push((high << 4 | low) as u8);
        decoded.read += 2;
    }
    decoded
}

/// <https://tc39.es/ecma262/#sec-frombase64>
fn decode_base64(units: &[u16], is_url: bool, last: LastChunk, max: usize) -> Decoded {
    let mut decoded = Decoded {
        bytes: Vec::new(),
        read: 0,
        error: None,
    };
    if max == 0 {
        return decoded;
    }
    let skip_spaces = |mut index: usize| {
        while matches!(units.get(index), Some(9 | 10 | 12 | 13 | 32)) {
            index += 1;
        }
        index
    };
    let (mut chunk, mut count) = (0_u32, 0);
    let mut index = 0;
    // Turns an incomplete chunk into bytes. Returns `None` if the bits left over are not 0.
    let finish = |chunk: u32, count: usize| -> (Vec<u8>, bool) {
        if count == 2 {
            (vec![(chunk >> 4) as u8], chunk & 15 == 0)
        } else {
            (
                vec![(chunk >> 10) as u8, (chunk >> 2) as u8],
                chunk & 3 == 0,
            )
        }
    };
    loop {
        index = skip_spaces(index);
        let Some(&unit) = units.get(index) else {
            if count > 0 {
                match last {
                    LastChunk::StopBeforePartial => return decoded,
                    LastChunk::Loose if count > 1 => {
                        decoded.bytes.extend(finish(chunk, count).0);
                    }
                    _ => {
                        decoded.error = Some("the last part of the text is not complete");
                        return decoded;
                    }
                }
            }
            decoded.read = units.len();
            return decoded;
        };
        index += 1;
        if unit == u16::from(b'=') {
            if count < 2 {
                decoded.error = Some("the padding of the text is in the wrong place");
                return decoded;
            }
            index = skip_spaces(index);
            if count == 2 {
                if index == units.len() {
                    if last != LastChunk::StopBeforePartial {
                        decoded.error = Some("the padding of the text is not complete");
                    }
                    return decoded;
                }
                if units[index] == u16::from(b'=') {
                    index = skip_spaces(index + 1);
                }
            }
            if index < units.len() {
                decoded.error = Some("the text goes on after the padding");
                return decoded;
            }
            let (bytes, is_exact) = finish(chunk, count);
            if last == LastChunk::Strict && !is_exact {
                decoded.error = Some("the last part of the text has bits that are not used");
                return decoded;
            }
            decoded.bytes.extend(bytes);
            decoded.read = units.len();
            return decoded;
        }
        let unit = match u8::try_from(unit) {
            Ok(b'+' | b'/') if is_url => None,
            Ok(b'-') if is_url => Some(b'+'),
            Ok(b'_') if is_url => Some(b'/'),
            other => other.ok(),
        };
        let digit = unit.and_then(|unit| ALPHABET.iter().position(|digit| *digit == unit));
        let Some(digit) = digit else {
            decoded.error = Some("the text has a character that is not valid in base64");
            return decoded;
        };
        let room = max - decoded.bytes.len();
        if (room == 1 && count == 2) || (room == 2 && count == 3) {
            return decoded;
        }
        chunk = chunk << 6 | digit as u32;
        count += 1;
        if count == 4 {
            decoded
                .bytes
                .extend([(chunk >> 16) as u8, (chunk >> 8) as u8, chunk as u8]);
            (chunk, count) = (0, 0);
            decoded.read = index;
            if decoded.bytes.len() == max {
                return decoded;
            }
        }
    }
}
