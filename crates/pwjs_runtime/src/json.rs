//! `JSON`: <https://tc39.es/ecma262/#sec-json-object>

use std::ops::Range;

use pwjs_gc::Gc;

use crate::builtins::{Builtin, Result, arg};
use crate::cells::{JsBigInt, JsString};
use crate::convert::number_to_string;
use crate::error::ErrorKind;
use crate::object::{Object, ObjectKind, is_callable};
use crate::operators::same_value;
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::Vm;

impl Vm {
    pub(crate) fn install_json(&mut self) {
        let json = self.new_object(Some(self.realm.object_prototype));
        let methods: [(&str, u32, Builtin); 4] = [
            ("isRawJSON", 1, is_raw_json),
            ("parse", 2, parse),
            ("rawJSON", 1, raw_json),
            ("stringify", 3, stringify),
        ];
        self.define_methods(json, &methods);
        self.define_tag(json, "JSON");
        let key = self.key_from_str("JSON");
        self.define(
            self.realm.global_object,
            key,
            Value::from_cell(json),
            Attributes::HIDDEN,
        );
    }
}

// Parsing

struct Parser<'a> {
    units: &'a [u16],
    position: usize,
    /// Every value that was parsed, if there is a reviver. Records refer to these.
    values: Option<RootedVec>,
}

/// Where a value comes from, for the reviver.
struct Record {
    /// An index into `Parser::values`.
    value: usize,
    source: Range<usize>,
    children: Children,
}

enum Children {
    None,
    Elements(Vec<Record>),
    Properties(Vec<(PropertyKey, Record)>),
}

impl Parser<'_> {
    fn error<T>(&self, vm: &mut Vm) -> Result<T> {
        let message = match self.units.get(self.position) {
            Some(unit) => {
                let text = String::from_utf16_lossy(&[*unit]);
                format!(
                    "unexpected `{text}` at position {} of the JSON text",
                    self.position
                )
            }
            None => "unexpected end of the JSON text".to_owned(),
        };
        Err(vm.throw(ErrorKind::SyntaxError, message))
    }

    fn peek(&self) -> Option<u8> {
        u8::try_from(*self.units.get(self.position)?).ok()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.position += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.position += usize::from(found);
        found
    }

    /// Parses a value and the whitespace around it.
    fn value(&mut self, vm: &mut Vm) -> Result<(Value, Option<Record>)> {
        self.skip_whitespace();
        let start = self.position;
        let mut children = Children::None;
        let value = match self.peek() {
            Some(b'"') => {
                let units = self.string(vm)?;
                vm.new_string(units)
            }
            Some(b'{') => vm.nested(|vm| self.object(vm, &mut children))?,
            Some(b'[') => vm.nested(|vm| self.array(vm, &mut children))?,
            Some(b'-' | b'0'..=b'9') => self.number(vm)?,
            Some(b't') => self.word(vm, "true", Value::TRUE)?,
            Some(b'f') => self.word(vm, "false", Value::FALSE)?,
            Some(b'n') => self.word(vm, "null", Value::NULL)?,
            _ => return self.error(vm),
        };
        let source = start..self.position;
        let record = self.values.as_ref().map(|values| {
            values.push(value);
            Record {
                value: values.len() - 1,
                source,
                children,
            }
        });
        self.skip_whitespace();
        Ok((value, record))
    }

    fn word(&mut self, vm: &mut Vm, word: &str, value: Value) -> Result {
        for byte in word.bytes() {
            if !self.eat(byte) {
                return self.error(vm);
            }
        }
        Ok(value)
    }

    fn digits(&mut self, vm: &mut Vm) -> Result<()> {
        if !matches!(self.peek(), Some(b'0'..=b'9')) {
            return self.error(vm);
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.position += 1;
        }
        Ok(())
    }

    fn number(&mut self, vm: &mut Vm) -> Result {
        let start = self.position;
        self.eat(b'-');
        if !self.eat(b'0') {
            self.digits(vm)?;
        }
        if self.eat(b'.') {
            self.digits(vm)?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            let _ = self.eat(b'+') || self.eat(b'-');
            self.digits(vm)?;
        }
        let text = self.units[start..self.position].iter();
        let text: String = text.map(|unit| char::from(*unit as u8)).collect();
        Ok(Value::from_f64(text.parse().expect("this is a number")))
    }

    fn string(&mut self, vm: &mut Vm) -> Result<Vec<u16>> {
        self.position += 1;
        let mut out = Vec::new();
        loop {
            let rest = &self.units[self.position..];
            let is_plain = |unit: &&u16| **unit >= 0x20 && **unit != 0x22 && **unit != 0x5C;
            let plain = rest.iter().take_while(is_plain).count();
            out.extend_from_slice(&rest[..plain]);
            self.position += plain;
            if self.eat(b'"') {
                return Ok(out);
            }
            if !self.eat(b'\\') {
                return self.error(vm);
            }
            let unit = match self.peek() {
                Some(b'b') => 8,
                Some(b'f') => 12,
                Some(b'n') => 10,
                Some(b'r') => 13,
                Some(b't') => 9,
                Some(byte @ (b'"' | b'\\' | b'/')) => u16::from(byte),
                Some(b'u') => {
                    let mut value = 0;
                    for _ in 0..4 {
                        self.position += 1;
                        let digit = self.peek().and_then(|b| char::from(b).to_digit(16));
                        let Some(digit) = digit else {
                            return self.error(vm);
                        };
                        value = value << 4 | digit as u16;
                    }
                    value
                }
                _ => return self.error(vm),
            };
            self.position += 1;
            out.push(unit);
        }
    }

    fn array(&mut self, vm: &mut Vm, children: &mut Children) -> Result {
        self.position += 1;
        let array = vm.new_array(0);
        let mut records = Vec::new();
        self.skip_whitespace();
        if !self.eat(b']') {
            loop {
                let (value, record) = self.value(vm)?;
                vm.append_element(array, Some(value))?;
                records.extend(record);
                if self.eat(b']') {
                    break;
                }
                if !self.eat(b',') {
                    return self.error(vm);
                }
            }
        }
        *children = Children::Elements(records);
        Ok(Value::from_cell(array))
    }

    fn object(&mut self, vm: &mut Vm, children: &mut Children) -> Result {
        self.position += 1;
        let object = vm.new_object(Some(vm.realm.object_prototype));
        let mut records: Vec<(PropertyKey, Record)> = Vec::new();
        self.skip_whitespace();
        if !self.eat(b'}') {
            loop {
                self.skip_whitespace();
                if self.peek() != Some(b'"') {
                    return self.error(vm);
                }
                let name = self.string(vm)?;
                let key = vm.key(&name);
                self.skip_whitespace();
                if !self.eat(b':') {
                    return self.error(vm);
                }
                let (value, record) = self.value(vm)?;
                vm.define(object, key, value, Attributes::DEFAULT);
                if let Some(record) = record {
                    records.retain(|(other, _)| *other != key);
                    records.push((key, record));
                }
                if self.eat(b'}') {
                    break;
                }
                if !self.eat(b',') {
                    return self.error(vm);
                }
            }
        }
        *children = Children::Properties(records);
        Ok(Value::from_cell(object))
    }
}

/// <https://tc39.es/ecma262/#sec-json.parse>
impl Vm {
    /// Parses a JSON text without a reviver.
    pub(crate) fn parse_json(&mut self, units: &[u16]) -> Result {
        let mut parser = Parser {
            units,
            position: 0,
            values: None,
        };
        let (value, _) = parser.value(self)?;
        if parser.position < units.len() {
            return parser.error(self);
        }
        Ok(value)
    }
}

fn parse(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let text = vm.to_js_string(arg(args, 0))?;
    let reviver = Some(arg(args, 1)).filter(|reviver| is_callable(*reviver));
    let mut parser = Parser {
        units: text.units(),
        position: 0,
        values: reviver.map(|_| RootedVec::new(vm)),
    };
    let (value, record) = parser.value(vm)?;
    if parser.position < parser.units.len() {
        return parser.error(vm);
    }
    let Some(reviver) = reviver else {
        text.keep_alive();
        return Ok(value);
    };
    let holder = vm.new_object(Some(vm.realm.object_prototype));
    let key = vm.key(&[]);
    vm.define(holder, key, value, Attributes::DEFAULT);
    let revival = Revival {
        reviver,
        units: parser.units,
        values: parser.values.expect("there is a reviver"),
    };
    let result = revival.run(vm, holder, key, record.as_ref());
    text.keep_alive();
    result
}

struct Revival<'a> {
    reviver: Value,
    units: &'a [u16],
    values: RootedVec,
}

impl Revival<'_> {
    /// <https://tc39.es/ecma262/#sec-internalizejsonproperty>
    fn run(
        &self,
        vm: &mut Vm,
        holder: Gc<Object>,
        key: PropertyKey,
        record: Option<&Record>,
    ) -> Result {
        let value = vm.get(holder, key)?;
        // The reviver may have replaced it, which makes the record meaningless.
        let record = record.filter(|record| same_value(self.values.get(record.value), value));
        let context = vm.new_object(Some(vm.realm.object_prototype));
        if let Some(object) = value.downcast::<Object>() {
            vm.nested(|vm| self.run_children(vm, object, record))?;
        } else if let Some(record) = record {
            let source = vm.new_string(self.units[record.source.clone()].to_vec());
            let key = vm.key_from_str("source");
            vm.define(context, key, source, Attributes::DEFAULT);
        }
        let key = vm.key_to_value(key);
        let args = [key, value, Value::from_cell(context)];
        vm.call(self.reviver, Value::from_cell(holder), &args)
    }

    fn run_children(&self, vm: &mut Vm, object: Gc<Object>, record: Option<&Record>) -> Result<()> {
        let children = record.map(|record| &record.children);
        if vm.is_array(object)? {
            let records: &[Record] = match children {
                Some(Children::Elements(records)) => records,
                _ => &[],
            };
            for index in 0..vm.length_of(object)? {
                let key = vm.key_from_str(&index.to_string());
                self.run_child(vm, object, key, records.get(index as usize))?;
            }
            return Ok(());
        }
        let records: &[(PropertyKey, Record)] = match children {
            Some(Children::Properties(records)) => records,
            _ => &[],
        };
        for key in vm.enumerable_keys(object)? {
            let record = records.iter().find(|(other, _)| *other == key);
            self.run_child(vm, object, key, record.map(|(_, record)| record))?;
        }
        Ok(())
    }

    fn run_child(
        &self,
        vm: &mut Vm,
        object: Gc<Object>,
        key: PropertyKey,
        record: Option<&Record>,
    ) -> Result<()> {
        let value = self.run(vm, object, key, record)?;
        if value.is_undefined() {
            vm.delete_property(object, key)?;
        } else {
            vm.create_data_property(object, key, value)?;
        }
        Ok(())
    }
}

/// <https://tc39.es/ecma262/#sec-json.rawjson>
fn raw_json(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let text = vm.to_js_string(arg(args, 0))?;
    let units = text.units();
    let is_space = |unit: Option<&u16>| matches!(unit, Some(9 | 10 | 13 | 32));
    if units.is_empty() || is_space(units.first()) || is_space(units.last()) {
        let message = "raw JSON cannot be empty or start or end with whitespace";
        return Err(vm.throw(ErrorKind::SyntaxError, message));
    }
    if units[0] == u16::from(b'{') || units[0] == u16::from(b'[') {
        let message = "raw JSON cannot be an object or array";
        return Err(vm.throw(ErrorKind::SyntaxError, message));
    }
    parse(vm, Value::UNDEFINED, &[Value::from_cell(text)])?;
    let structure = vm.root_structure(None);
    let object = vm.alloc(Object::new(structure, ObjectKind::RawJson));
    let key = vm.key_from_str("rawJSON");
    vm.define(object, key, Value::from_cell(text), Attributes::ENUMERABLE);
    object.is_extensible.set(false);
    Ok(Value::from_cell(object))
}

fn is_raw_json(_: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = arg(args, 0).downcast::<Object>();
    let is_raw = object.is_some_and(|object| matches!(object.kind, ObjectKind::RawJson));
    Ok(Value::from_bool(is_raw))
}

// Writing

struct Writer {
    replacer: Option<Value>,
    /// The only properties to include, if given.
    keys: Option<RootedVec<PropertyKey>>,
    gap: Vec<u16>,
    indent: Vec<u16>,
    /// The objects that the current one is in.
    stack: RootedVec<Gc<Object>>,
    depth: usize,
    out: Vec<u16>,
}

/// <https://tc39.es/ecma262/#sec-json.stringify>
fn stringify(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let replacer = arg(args, 1);
    let mut writer = Writer {
        replacer: is_callable(replacer).then_some(replacer),
        keys: None,
        gap: Vec::new(),
        indent: Vec::new(),
        stack: RootedVec::new(vm),
        depth: 0,
        out: Vec::new(),
    };
    if writer.replacer.is_none()
        && let Some(list) = replacer.downcast::<Object>()
        && vm.is_array(list)?
    {
        let keys = RootedVec::new(vm);
        for index in 0..vm.length_of(list)? {
            let item = vm.get_index(list, index)?;
            let is_wrapper = item.downcast::<Object>().is_some_and(|object| {
                matches!(object.kind, ObjectKind::Primitive(value)
                    if value.is_number() || value.downcast::<JsString>().is_some())
            });
            if is_wrapper || item.is_number() || item.downcast::<JsString>().is_some() {
                let text = vm.to_js_string(item)?;
                let key = vm.key_from_string(text);
                if !keys.values().contains(&key) {
                    keys.push(key);
                }
            }
        }
        writer.keys = Some(keys);
    }
    let mut space = arg(args, 2);
    if let Some(object) = space.downcast::<Object>()
        && let ObjectKind::Primitive(value) = object.kind
    {
        if value.is_number() {
            space = Value::from_f64(vm.to_number(space)?);
        } else if value.downcast::<JsString>().is_some() {
            space = vm.to_string(space)?;
        }
    }
    if space.is_number() {
        let count = vm.to_integer(space)?.clamp(0.0, 10.0);
        writer.gap = vec![u16::from(b' '); count as usize];
    } else if let Some(string) = space.downcast::<JsString>() {
        writer.gap = string.units().iter().take(10).copied().collect();
    }
    let holder = vm.new_object(Some(vm.realm.object_prototype));
    let key = vm.key(&[]);
    vm.define(holder, key, arg(args, 0), Attributes::DEFAULT);
    if !writer.property(vm, holder, key, arg(args, 0))? {
        return Ok(Value::UNDEFINED);
    }
    vm.check_string_length(writer.out.len())?;
    Ok(vm.new_string(writer.out))
}

impl Writer {
    fn text(&mut self, text: &str) {
        self.out.extend(text.encode_utf16());
    }

    /// Writes the value of a property. Returns `false` if it has no JSON form.
    /// <https://tc39.es/ecma262/#sec-serializejsonproperty>
    fn property(
        &mut self,
        vm: &mut Vm,
        holder: Gc<Object>,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool> {
        let mut value = value;
        if value.downcast::<Object>().is_some() || value.downcast::<JsBigInt>().is_some() {
            let method_key = vm.names.to_json;
            let method = vm.get_value(value, method_key)?;
            if is_callable(method) {
                let key = vm.key_to_value(key);
                value = vm.call(method, value, &[key])?;
            }
        }
        if let Some(replacer) = self.replacer {
            let key = vm.key_to_value(key);
            value = vm.call(replacer, Value::from_cell(holder), &[key, value])?;
        }
        if let Some(object) = value.downcast::<Object>() {
            match object.kind {
                ObjectKind::Primitive(inner) if inner.is_number() => {
                    value = Value::from_f64(vm.to_number(value)?);
                }
                ObjectKind::Primitive(inner) if inner.downcast::<JsString>().is_some() => {
                    value = vm.to_string(value)?;
                }
                ObjectKind::Primitive(inner)
                    if inner.as_bool().is_some() || inner.downcast::<JsBigInt>().is_some() =>
                {
                    value = inner;
                }
                ObjectKind::RawJson => {
                    let raw = vm.key_from_str("rawJSON");
                    let raw = vm.get(object, raw)?;
                    vm.append_string(raw, &mut self.out)?;
                    return Ok(true);
                }
                _ if object.is_callable() => return Ok(false),
                _ => {
                    vm.nested(|vm| self.object(vm, object))?;
                    return Ok(true);
                }
            }
        }
        if value.is_null() {
            self.text("null");
        } else if let Some(b) = value.as_bool() {
            self.text(if b { "true" } else { "false" });
        } else if let Some(string) = value.downcast::<JsString>() {
            quote(string.units(), &mut self.out);
        } else if let Some(n) = value.as_f64() {
            if n.is_finite() {
                self.text(&number_to_string(n));
            } else {
                self.text("null");
            }
        } else if value.downcast::<JsBigInt>().is_some() {
            let message = "a BigInt has no JSON form";
            return Err(vm.throw(ErrorKind::TypeError, message));
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn line(&mut self) {
        if !self.gap.is_empty() {
            self.out.push(u16::from(b'\n'));
            self.out.extend_from_slice(&self.indent);
        }
    }

    /// <https://tc39.es/ecma262/#sec-serializejsonobject>
    fn object(&mut self, vm: &mut Vm, object: Gc<Object>) -> Result<()> {
        if self.stack.values()[..self.depth].contains(&object) {
            let message = "the object contains itself, which has no JSON form";
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
        self.stack.truncate(self.depth);
        self.stack.push(object);
        self.depth += 1;
        let outer = self.indent.len();
        self.indent.extend_from_slice(&self.gap);
        let is_array = vm.is_array(object)?;
        self.out.push(u16::from(if is_array { b'[' } else { b'{' }));
        let mut is_empty = true;
        if is_array {
            for index in 0..vm.length_of(object)? {
                if !is_empty {
                    self.out.push(u16::from(b','));
                }
                is_empty = false;
                self.line();
                let value = vm.get_index(object, index)?;
                let key = vm.index_key(index);
                if !self.property(vm, object, key, value)? {
                    self.text("null");
                }
            }
        } else {
            let keys = match &self.keys {
                Some(keys) => {
                    let copy = RootedVec::new(vm);
                    copy.extend(&keys.values());
                    copy
                }
                None => vm.enumerable_keys(object)?,
            };
            for key in keys {
                let value = vm.get(object, key)?;
                // Taken back if there is nothing to write.
                let before = self.out.len();
                if !is_empty {
                    self.out.push(u16::from(b','));
                }
                self.line();
                match key {
                    PropertyKey::String(name) => quote(name.units(), &mut self.out),
                    _ => self.text(&format!("\"{}\"", key.to_string_lossy())),
                }
                self.out.push(u16::from(b':'));
                if !self.gap.is_empty() {
                    self.out.push(u16::from(b' '));
                }
                if self.property(vm, object, key, value)? {
                    is_empty = false;
                } else {
                    self.out.truncate(before);
                }
            }
        }
        self.indent.truncate(outer);
        if !is_empty {
            self.line();
        }
        self.out.push(u16::from(if is_array { b']' } else { b'}' }));
        self.depth -= 1;
        vm.check_string_length(self.out.len())
    }
}

/// <https://tc39.es/ecma262/#sec-quotejsonstring>
fn quote(units: &[u16], out: &mut Vec<u16>) {
    let quote = u16::from(b'"');
    out.push(quote);
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        let escape = match unit {
            0x08 => Some(b'b'),
            0x09 => Some(b't'),
            0x0A => Some(b'n'),
            0x0C => Some(b'f'),
            0x0D => Some(b'r'),
            0x22 => Some(b'"'),
            0x5C => Some(b'\\'),
            _ => None,
        };
        let (code_point, length) = crate::strings::code_point(units, index);
        if let Some(escape) = escape {
            out.extend([u16::from(b'\\'), u16::from(escape)]);
        } else if unit < 0x20 || (0xD800..=0xDFFF).contains(&code_point) {
            out.extend(format!("\\u{unit:04x}").encode_utf16());
        } else {
            out.extend_from_slice(&units[index..index + length]);
        }
        index += length;
    }
    out.push(quote);
}
