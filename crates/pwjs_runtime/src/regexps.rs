//! `RegExp`: <https://tc39.es/ecma262/#sec-regexp-regular-expression-objects>

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use pwjs_gc::{Gc, Trace, Tracer};
use pwjs_syntax::is_line_terminator;
use pwjs_syntax::regexp::{Match, RegExp, RegExpFlags, Stopped};

use crate::builtins::{Builtin, Result, arg};
use crate::cells::{Accessor, JsString};
use crate::convert::to_boolean;
use crate::error::ErrorKind;
use crate::object::{NativeFunction, Object, ObjectKind, is_callable};
use crate::operators::same_value;
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::strings;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// What a `RegExp` object keeps. Only `compile` changes it.
pub(crate) struct RegExpData {
    source: Cell<Gc<JsString>>,
    flags: Cell<Gc<JsString>>,
    program: RefCell<Rc<RegExp>>,
    /// Whether `RegExp` itself created it. Only then do the static properties of that show the
    /// last match.
    is_plain: bool,
}

/// What the old static properties such as `RegExp.$1` show.
/// <https://github.com/tc39/proposal-regexp-legacy-features>
#[derive(Default)]
pub(crate) enum LastMatch {
    /// There was no match yet.
    #[default]
    None,
    /// The last match was by an instance of a subclass, which hides everything.
    Hidden,
    Of {
        input: Gc<JsString>,
        /// The string that the match is in.
        text: Gc<JsString>,
        groups: Vec<Option<std::ops::Range<usize>>>,
    },
}

// SAFETY: reports the string.
unsafe impl Trace for LastMatch {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        if let Self::Of { input, text, .. } = self {
            input.trace(tracer);
            text.trace(tracer);
        }
    }
}

// SAFETY: reports both strings. The program holds no cells.
unsafe impl Trace for RegExpData {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.source.get().trace(tracer);
        self.flags.get().trace(tracer);
    }
}

/// The iterator that `matchAll` returns.
pub(crate) struct RegExpStringIterator {
    regexp: Gc<Object>,
    string: Gc<JsString>,
    is_global: bool,
    has_code_points: bool,
    is_done: Cell<bool>,
}

// SAFETY: reports both cells.
unsafe impl Trace for RegExpStringIterator {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.regexp.trace(tracer);
        self.string.trace(tracer);
    }
}

/// Compiled expressions by pattern and flags, as scripts often run the same literal
/// many times.
#[derive(Default)]
pub(crate) struct RegExpCache(HashMap<RegExpKey, Rc<RegExp>>);

/// The pattern and the flags.
type RegExpKey = (Box<[u16]>, Box<[u16]>);

impl RegExpCache {
    /// More than this is most likely a program that builds its patterns.
    const LIMIT: usize = 256;
}

/// The getters for single flags.
const FLAGS: [(&str, char, Builtin); 8] = [
    ("hasIndices", 'd', |vm, this, _| {
        flag(vm, this, |flags| flags.has_indices)
    }),
    ("global", 'g', |vm, this, _| flag(vm, this, |f| f.global)),
    ("ignoreCase", 'i', |vm, this, _| {
        flag(vm, this, |flags| flags.ignore_case)
    }),
    ("multiline", 'm', |vm, this, _| {
        flag(vm, this, |flags| flags.multiline)
    }),
    ("dotAll", 's', |vm, this, _| flag(vm, this, |f| f.dot_all)),
    ("unicode", 'u', |vm, this, _| flag(vm, this, |f| f.unicode)),
    ("unicodeSets", 'v', |vm, this, _| {
        flag(vm, this, |flags| flags.unicode_sets)
    }),
    ("sticky", 'y', |vm, this, _| flag(vm, this, |f| f.sticky)),
];

impl Vm {
    pub(crate) fn install_regexp(&mut self) {
        let prototype = self.proto(Proto::RegExp);
        let methods: [(&str, u32, Builtin); 4] = [
            ("compile", 2, compile),
            ("exec", 1, exec),
            ("test", 1, test),
            ("toString", 0, to_string),
        ];
        self.define_methods(prototype, &methods);
        for (name, _, get) in FLAGS {
            let key = self.key_from_str(name);
            self.define_getter(prototype, key, &format!("get {name}"), get);
        }
        let exec = self.own_property(prototype, self.names.exec);
        self.realm.regexp_exec = exec.expect("just defined").value;
        let key = self.names.flags;
        self.define_getter(prototype, key, "get flags", flags);
        let key = self.names.source;
        self.define_getter(prototype, key, "get source", source);
        let symbols = &self.symbols;
        let methods: [(PropertyKey, &str, u32, Builtin); 5] = [
            (symbols.match_, "[Symbol.match]", 1, match_),
            (symbols.match_all, "[Symbol.matchAll]", 1, match_all),
            (symbols.replace, "[Symbol.replace]", 2, replace),
            (symbols.search, "[Symbol.search]", 1, search),
            (symbols.split, "[Symbol.split]", 2, split),
        ];
        for (key, name, length, call) in methods {
            self.define_method(prototype, key, name, length, call, Attributes::HIDDEN);
        }

        let class = self.define_class("RegExp", 2, Box::new(constructor), prototype);
        self.remember_regexp_methods(prototype);
        self.realm.regexp_class = Value::from_cell(class);
        self.define_methods(class, &[("escape", 1, escape)]);
        self.install_last_match(class);
        let species = self.symbols.species;
        self.define_getter(class, species, "get [Symbol.species]", |_, this, _| {
            Ok(this)
        });
        let slot = self.own_property(class, species);
        self.realm.regexp_species = slot.expect("just defined").value;

        let iterator = self.proto(Proto::RegExpStringIterator);
        self.set_prototype(iterator, Some(self.realm.iterator_prototype));
        self.define_methods(iterator, &[("next", 0, iterator_next)]);
        self.define_tag(iterator, "RegExp String Iterator");
    }

    fn compile_regexp(&mut self, source: &[u16], flags: &[u16]) -> Result<Rc<RegExp>> {
        let key = (source.into(), flags.into());
        if let Some(program) = self.regexp_cache.0.get(&key) {
            return Ok(program.clone());
        }
        let Some(parsed) = RegExpFlags::parse(flags.iter().copied()) else {
            let flags = String::from_utf16_lossy(flags);
            let message = format!("invalid regular expression flags `{flags}`");
            return Err(self.throw(ErrorKind::SyntaxError, message));
        };
        match RegExp::new(source, parsed) {
            Ok(program) => {
                if self.regexp_cache.0.len() >= RegExpCache::LIMIT {
                    self.regexp_cache.0.clear();
                }
                let program = Rc::new(program);
                self.regexp_cache.0.insert(key, program.clone());
                Ok(program)
            }
            Err(err) => {
                let source = String::from_utf16_lossy(source);
                let message = format!("invalid regular expression /{source}/: {err}");
                Err(self.throw(ErrorKind::SyntaxError, message))
            }
        }
    }

    /// Creates an object for strings that are the source and the flags.
    /// <https://tc39.es/ecma262/#sec-regexpcreate>
    pub(crate) fn create_regexp(
        &mut self,
        prototype: Gc<Object>,
        source: Gc<JsString>,
        flags: Gc<JsString>,
        is_plain: bool,
    ) -> Result {
        let program = self.compile_regexp(source.units(), flags.units())?;
        let structure = self.root_structure(Some(prototype));
        let object = self.alloc(Object::new(
            structure,
            ObjectKind::RegExp(RegExpData {
                source: Cell::new(source),
                flags: Cell::new(flags),
                program: RefCell::new(program),
                is_plain,
            }),
        ));
        object.realm.set(self.realm.id);
        let (key, zero) = (self.names.last_index, Value::from_i32(0));
        self.define(object, key, zero, Attributes::WRITABLE);
        let is_own = prototype == self.proto(Proto::RegExp);
        if is_own && self.realm.regexp_structure.is_none() {
            self.realm.regexp_structure = Some(object.structure.get());
        }
        Ok(Value::from_cell(object))
    }

    /// Keeps what the prototype has at first, see [`Self::unchanged_regexp`].
    fn remember_regexp_methods(&mut self, prototype: Gc<Object>) {
        let mut keys = vec![self.names.exec, self.names.flags, self.names.constructor];
        keys.extend(FLAGS.map(|(name, ..)| self.key_from_str(name)));
        for key in keys {
            let slot = self.own_property(prototype, key).expect("just defined");
            self.realm.regexp_methods.push((key, slot.value));
        }
    }

    /// Returns the program of a regular expression if no script can tell that the engine
    /// takes a shortcut: neither the object nor `RegExp.prototype` has changed.
    fn unchanged_regexp(&mut self, object: Gc<Object>) -> Option<Rc<RegExp>> {
        let program = regexp_data(&object)?.program.borrow().clone();
        if Some(object.structure.get()) != self.realm.regexp_structure || program.flags.sticky {
            return None;
        }
        // Reading it converts it, unless it is set first.
        let last_index = self.own_property(object, self.names.last_index)?.value;
        if !program.flags.global && !last_index.is_number() {
            return None;
        }
        let prototype = self.proto(Proto::RegExp);
        for index in 0..self.realm.regexp_methods.len() {
            let (key, value) = self.realm.regexp_methods[index];
            if self.own_property(prototype, key)?.value != value {
                return None;
            }
        }
        Some(program)
    }

    /// Whether `RegExp[Symbol.species]` is still `RegExp`.
    fn has_own_species(&mut self) -> bool {
        let class = self.realm.regexp_class.downcast::<Object>();
        let class = class.expect("it is a function");
        let slot = self.own_property(class, self.symbols.species);
        slot.is_some_and(|slot| slot.value == self.realm.regexp_species)
    }

    /// Finds all matches, or only the first one without the flag `g`. Returns `None` if there
    /// are groups with names, for which there is no shortcut.
    fn all_matches(
        &mut self,
        program: &RegExp,
        string: Gc<JsString>,
    ) -> Result<Option<Vec<Match>>> {
        let units = string.units();
        let mut matches = Vec::new();
        let mut start = 0;
        while start <= units.len() {
            let found = program.find(units, start, self.interrupt.flag());
            let Some(found) = found.map_err(|Stopped| self.throw_interrupt())? else {
                break;
            };
            if found.named_groups().next().is_some() {
                return Ok(None);
            }
            start = found.end();
            if found.start() == found.end() {
                start = advance(units, start as f64, program.flags.has_code_points()) as usize;
            }
            matches.push(found);
            if !program.flags.global {
                break;
            }
        }
        Ok(Some(matches))
    }

    /// Does what the last call of `exec` would have done.
    fn finish_matches(
        &mut self,
        object: Gc<Object>,
        string: Gc<JsString>,
        last: Option<&Match>,
        is_global: bool,
    ) -> Result<()> {
        if is_global {
            self.set_last_index(Value::from_cell(object), 0.0)?;
        }
        if let Some(found) = last {
            self.realm.last_match = LastMatch::Of {
                input: string,
                text: string,
                groups: found.groups().collect(),
            };
        }
        Ok(())
    }

    /// Creates an object for a literal.
    pub(crate) fn regexp_literal(&mut self, source: Value, flags: Value) -> Result {
        let string = |value: Value| value.downcast().expect("the compiler emits strings");
        let prototype = self.proto(Proto::RegExp);
        self.create_regexp(prototype, string(source), string(flags), true)
    }

    /// Creates a regular expression from a pattern given as any value.
    pub(crate) fn new_regexp(&mut self, pattern: Value, flags: &str) -> Result {
        let source = self.pattern_string(pattern)?;
        let flags = JsString::new(flags.encode_utf16().collect::<Vec<_>>());
        let flags = self.alloc(flags);
        self.create_regexp(self.proto(Proto::RegExp), source, flags, true)
    }

    /// Converts a pattern or flags, for which `undefined` is the same as an empty string.
    fn pattern_string(&mut self, value: Value) -> Result<Gc<JsString>> {
        if value.is_undefined() {
            return Ok(self.alloc(JsString::new([])));
        }
        self.to_js_string(value)
    }

    /// <https://tc39.es/ecma262/#sec-tolength>
    pub(crate) fn to_length(&mut self, value: Value) -> Result<f64> {
        let length = self.to_integer(value)?;
        Ok(length.clamp(0.0, crate::numbers::MAX_SAFE_INTEGER))
    }

    fn set_last_index(&mut self, regexp: Value, index: f64) -> Result<()> {
        self.set_value(regexp, self.names.last_index, Value::from_f64(index), true)
    }

    /// Goes on after an empty match, which would otherwise be found again.
    fn skip_empty_match(
        &mut self,
        regexp: Value,
        string: Gc<JsString>,
        has_code_points: bool,
    ) -> Result<()> {
        let last_index = self.get_value(regexp, self.names.last_index)?;
        let last_index = self.to_length(last_index)?;
        let next = advance(string.units(), last_index, has_code_points);
        self.set_last_index(regexp, next)
    }

    /// Returns an array for the match, or `null`.
    /// <https://tc39.es/ecma262/#sec-regexpexec>
    fn regexp_exec(&mut self, regexp: Value, string: Gc<JsString>) -> Result {
        let exec = self.get_value(regexp, self.names.exec)?;
        self.regexp_exec_with(exec, regexp, string)
    }

    fn regexp_exec_with(&mut self, exec: Value, regexp: Value, string: Gc<JsString>) -> Result {
        if is_callable(exec) {
            let result = self.call(exec, regexp, &[Value::from_cell(string)])?;
            if !result.is_null() && result.downcast::<Object>().is_none() {
                let message = "`exec` must return an object or null";
                return Err(self.throw(ErrorKind::TypeError, message));
            }
            return Ok(result);
        }
        self.regexp_builtin_exec(regexp, string)
    }

    /// <https://tc39.es/ecma262/#sec-regexpbuiltinexec>
    fn regexp_builtin_exec(&mut self, this: Value, string: Gc<JsString>) -> Result {
        match self.regexp_match(this, string)? {
            Some((found, has_indices)) => self.match_array(&found, string, has_indices),
            None => Ok(Value::NULL),
        }
    }

    /// Finds the next match, and updates `lastIndex`. The flag is for `hasIndices`.
    fn regexp_match(&mut self, this: Value, string: Gc<JsString>) -> Result<Option<(Match, bool)>> {
        let object = this_regexp(self, this)?;
        let last_index = self.get_value(this, self.names.last_index)?;
        let last_index = self.to_length(last_index)?;
        // The conversion can call `compile`.
        let data = regexp_data(&object).expect("just checked");
        let program = data.program.borrow().clone();
        let keeps_index = program.flags.global || program.flags.sticky;
        let start = if keeps_index { last_index } else { 0.0 };
        let units = string.units();
        let mut found = None;
        if start <= units.len() as f64 {
            let mut start = start as usize;
            if program.flags.has_code_points() && splits_pair(units, start) {
                start -= 1;
            }
            let stop = self.interrupt.flag();
            let result = if program.flags.sticky {
                program.match_at(units, start, stop)
            } else {
                program.find(units, start, stop)
            };
            found = result.map_err(|Stopped| self.throw_interrupt())?;
        }
        if keeps_index {
            let end = found.as_ref().map_or(0, Match::end);
            self.set_last_index(this, end as f64)?;
        }
        if let Some(found) = &found {
            self.realm.last_match = if data.is_plain {
                LastMatch::Of {
                    input: string,
                    text: string,
                    groups: found.groups().collect(),
                }
            } else {
                LastMatch::Hidden
            };
        }
        Ok(found.map(|found| (found, program.flags.has_indices)))
    }

    fn match_array(&mut self, found: &Match, string: Gc<JsString>, has_indices: bool) -> Result {
        let array = self.new_array(0);
        let index = Value::from_f64(found.start() as f64);
        let input = Value::from_cell(string);
        for (key, value) in [(self.names.index, index), (self.names.input, input)] {
            self.define(array, key, value, Attributes::DEFAULT);
        }
        let text =
            |vm: &mut Self, range: std::ops::Range<usize>| vm.new_string(&string.units()[range]);
        self.fill_match(array, found, text)?;
        if has_indices {
            let indices = self.new_array(0);
            self.fill_match(indices, found, |vm, range| {
                let pair = vm.new_array(0);
                for (index, bound) in [range.start, range.end].into_iter().enumerate() {
                    let key = PropertyKey::Index(index as u32);
                    vm.define(
                        pair,
                        key,
                        Value::from_f64(bound as f64),
                        Attributes::DEFAULT,
                    );
                }
                Value::from_cell(pair)
            })?;
            let key = self.key_from_str("indices");
            self.define(array, key, Value::from_cell(indices), Attributes::DEFAULT);
        }
        Ok(Value::from_cell(array))
    }

    /// Adds a value for the match and each group, and the ones with names in `groups`.
    fn fill_match(
        &mut self,
        array: Gc<Object>,
        found: &Match,
        mut value: impl FnMut(&mut Self, std::ops::Range<usize>) -> Value,
    ) -> Result<()> {
        // Defined first for the order of the properties.
        let mut groups = None;
        if found.named_groups().next().is_some() {
            groups = Some(self.new_object(None));
        }
        let groups_value = groups.map_or(Value::UNDEFINED, Value::from_cell);
        self.define(array, self.names.groups, groups_value, Attributes::DEFAULT);
        for range in found.groups() {
            let value = match range {
                Some(range) => value(self, range),
                None => Value::UNDEFINED,
            };
            self.append_element(array, Some(value))?;
        }
        let Some(groups) = groups else {
            return Ok(());
        };
        for (name, range) in found.named_groups() {
            let key = self.key_from_str(name);
            // Of several groups with the same name, at most one took part.
            if range.is_none() && self.own_property(groups, key).is_some() {
                continue;
            }
            let value = match range {
                Some(range) => value(self, range),
                None => Value::UNDEFINED,
            };
            self.define(groups, key, value, Attributes::DEFAULT);
        }
        Ok(())
    }

    /// Reads the flags of any object as a string.
    fn flags_of(&mut self, regexp: Value) -> Result<Gc<JsString>> {
        let flags = self.get_value(regexp, self.names.flags)?;
        self.to_js_string(flags)
    }
}

/// Whether `index` is between the two halves of a surrogate pair.
fn splits_pair(units: &[u16], index: usize) -> bool {
    let is = |index: usize, range: std::ops::Range<u16>| {
        units.get(index).is_some_and(|unit| range.contains(unit))
    };
    index > 0 && is(index - 1, 0xd800..0xdc00) && is(index, 0xdc00..0xe000)
}

/// <https://tc39.es/ecma262/#sec-advancestringindex>
fn advance(units: &[u16], index: f64, has_code_points: bool) -> f64 {
    let is_pair = has_code_points && splits_pair(units, index as usize + 1);
    index + if is_pair { 2.0 } else { 1.0 }
}

fn has_flag(flags: Gc<JsString>, flag: u8) -> bool {
    flags.units().contains(&u16::from(flag))
}

fn has_code_points(flags: Gc<JsString>) -> bool {
    has_flag(flags, b'u') || has_flag(flags, b'v')
}

fn regexp_data(object: &Object) -> Option<&RegExpData> {
    match &object.kind {
        ObjectKind::RegExp(data) => Some(data),
        _ => None,
    }
}

fn this_regexp(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let object = object.filter(|object| regexp_data(object).is_some());
    object.ok_or_else(|| {
        let message = "this method needs a regular expression";
        vm.throw(ErrorKind::TypeError, message)
    })
}

/// Most methods work for any object with the right properties.
fn check_object(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    this.downcast::<Object>().ok_or_else(|| {
        let message = "this method needs an object";
        vm.throw(ErrorKind::TypeError, message)
    })
}

/// <https://tc39.es/ecma262/#sec-regexp-pattern-flags>
fn constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let is_call = !this.is_empty();
    let new_target = vm.take_new_target(this);
    let (pattern, flags) = (arg(args, 0), arg(args, 1));
    let is_regexp = vm.is_regexp(pattern)?;
    if is_call && is_regexp && flags.is_undefined() {
        let class = vm.get_value(pattern, vm.names.constructor)?;
        if class == vm.realm.regexp_class {
            return Ok(pattern);
        }
    }
    let object = pattern.downcast::<Object>();
    let (source, flags) = if let Some(data) = object.as_deref().and_then(regexp_data) {
        let own = Value::from_cell(data.flags.get());
        let flags = if flags.is_undefined() { own } else { flags };
        (Value::from_cell(data.source.get()), flags)
    } else if is_regexp {
        let source = vm.get_value(pattern, vm.names.source)?;
        let flags = if flags.is_undefined() {
            vm.get_value(pattern, vm.names.flags)?
        } else {
            flags
        };
        (source, flags)
    } else {
        (pattern, flags)
    };
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::RegExp))?;
    let is_plain = new_target.is_none_or(|class| Value::from_cell(class) == vm.realm.regexp_class);
    let source = vm.pattern_string(source)?;
    let flags = vm.pattern_string(flags)?;
    vm.create_regexp(prototype, source, flags, is_plain)
}

/// <https://tc39.es/ecma262/#sec-regexp.prototype.compile>
fn compile(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_regexp(vm, this)?;
    let is_plain = regexp_data(&object).expect("just checked").is_plain;
    if !is_plain || object.realm.get() != vm.realm.id {
        let message = "`compile` only works for plain objects of this `RegExp`";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let (pattern, flags) = (arg(args, 0), arg(args, 1));
    let other = pattern.downcast::<Object>();
    let (source, flags) = if let Some(other) = other.as_deref().and_then(regexp_data) {
        if !flags.is_undefined() {
            let message = "flags are not allowed together with a regular expression";
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
        (other.source.get(), other.flags.get())
    } else {
        (vm.pattern_string(pattern)?, vm.pattern_string(flags)?)
    };
    let program = vm.compile_regexp(source.units(), flags.units())?;
    let data = regexp_data(&object).expect("just checked");
    data.source.set(source);
    data.flags.set(flags);
    data.program.replace(program);
    vm.set_last_index(this, 0.0)?;
    Ok(this)
}

fn exec(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    this_regexp(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    vm.regexp_builtin_exec(this, string)
}

/// <https://tc39.es/ecma262/#sec-regexp.prototype.test>
fn test(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = check_object(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    let exec = vm.get_value(this, vm.names.exec)?;
    if regexp_data(&object).is_some() && exec == vm.realm.regexp_exec {
        // Nobody can see the array.
        let found = vm.regexp_match(this, string)?;
        return Ok(Value::from_bool(found.is_some()));
    }
    let result = vm.regexp_exec_with(exec, this, string)?;
    Ok(Value::from_bool(!result.is_null()))
}

fn to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    check_object(vm, this)?;
    let slash = u16::from(b'/');
    let mut units = vec![slash];
    let source = vm.get_value(this, vm.names.source)?;
    vm.append_string(source, &mut units)?;
    units.push(slash);
    let flags = vm.get_value(this, vm.names.flags)?;
    vm.append_string(flags, &mut units)?;
    vm.check_string_length(units.len())?;
    Ok(vm.new_string(units))
}

/// <https://tc39.es/ecma262/#sec-regexphasflag>
fn flag(vm: &mut Vm, this: Value, get: fn(RegExpFlags) -> bool) -> Result {
    if this == Value::from_cell(vm.proto(Proto::RegExp)) {
        return Ok(Value::UNDEFINED);
    }
    let object = this_regexp(vm, this)?;
    let data = regexp_data(&object).expect("just checked");
    let flags = data.program.borrow().flags;
    Ok(Value::from_bool(get(flags)))
}

/// <https://tc39.es/ecma262/#sec-get-regexp.prototype.flags>
fn flags(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = check_object(vm, this)?;
    let mut flags = Vec::new();
    for (name, letter, _) in FLAGS {
        let key = vm.key_from_str(name);
        let value = vm.get(object, key)?;
        if to_boolean(value) {
            flags.push(letter as u16);
        }
    }
    Ok(vm.new_string(flags))
}

/// <https://tc39.es/ecma262/#sec-get-regexp.prototype.source>
fn source(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    if this == Value::from_cell(vm.proto(Proto::RegExp)) {
        return Ok(vm.new_string_from("(?:)"));
    }
    let object = this_regexp(vm, this)?;
    let data = regexp_data(&object).expect("just checked");
    let source = data.source.get();
    let is_plain = |unit: &u16| *unit != u16::from(b'/') && !is_line_terminator(char_of(*unit));
    match source.units() {
        [] => Ok(vm.new_string_from("(?:)")),
        units if units.iter().all(is_plain) => Ok(Value::from_cell(source)),
        units => Ok(vm.new_string(escape_pattern(units))),
    }
}

/// A character that means nothing special for the halves of surrogate pairs.
fn char_of(unit: u16) -> char {
    char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// Makes a pattern valid between slashes.
/// <https://tc39.es/ecma262/#sec-escaperegexppattern>
fn escape_pattern(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len() + 1);
    let mut in_class = false;
    let mut is_escaped = false;
    for &unit in units {
        let c = char_of(unit);
        let escape = match c {
            '\n' => "n",
            '\r' => "r",
            '\u{2028}' => "u2028",
            '\u{2029}' => "u2029",
            '/' if !in_class => "/",
            _ => "",
        };
        if escape.is_empty() {
            out.push(unit);
        } else {
            if !is_escaped {
                out.push(u16::from(b'\\'));
            }
            out.extend(escape.encode_utf16());
        }
        if !is_escaped {
            match c {
                '[' => in_class = true,
                ']' => in_class = false,
                _ => {}
            }
        }
        is_escaped = c == '\\' && !is_escaped;
    }
    out
}

/// <https://tc39.es/ecma262/#sec-regexp.escape>
fn escape(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let Some(string) = arg(args, 0).downcast::<JsString>() else {
        return Err(vm.throw(ErrorKind::TypeError, "the argument must be a string"));
    };
    let mut out = Vec::with_capacity(string.units().len());
    for c in char::decode_utf16(string.units().iter().copied()) {
        let c = match c {
            Ok(c) => c,
            Err(err) => {
                out.extend(format!("\\u{:04x}", err.unpaired_surrogate()).encode_utf16());
                continue;
            }
        };
        let text = match c {
            _ if out.is_empty() && c.is_ascii_alphanumeric() => format!("\\x{:02x}", c as u32),
            '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
            | '/' => format!("\\{c}"),
            '\t' => "\\t".to_owned(),
            '\n' => "\\n".to_owned(),
            '\u{b}' => "\\v".to_owned(),
            '\u{c}' => "\\f".to_owned(),
            '\r' => "\\r".to_owned(),
            _ if ",-=<>#&!%:;@~'`\"".contains(c)
                || pwjs_syntax::is_whitespace(c)
                || is_line_terminator(c) =>
            {
                match c as u32 {
                    code @ ..=0xff => format!("\\x{code:02x}"),
                    code => format!("\\u{code:04x}"),
                }
            }
            _ => c.to_string(),
        };
        out.extend(text.encode_utf16());
    }
    vm.check_string_length(out.len())?;
    Ok(vm.new_string(out))
}

// The methods behind those of `String.prototype`

/// <https://tc39.es/ecma262/#sec-regexp.prototype-%symbol.match%>
fn match_(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = check_object(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    if let Some(program) = vm.unchanged_regexp(object)
        && program.flags.global
        && let Some(matches) = vm.all_matches(&program, string)?
    {
        vm.finish_matches(object, string, matches.last(), true)?;
        if matches.is_empty() {
            return Ok(Value::NULL);
        }
        let array = vm.new_array(0);
        for found in &matches {
            let text = vm.new_string(&string.units()[found.start()..found.end()]);
            vm.append_element(array, Some(text))?;
        }
        return Ok(Value::from_cell(array));
    }
    let flags = vm.flags_of(this)?;
    if !has_flag(flags, b'g') {
        return vm.regexp_exec(this, string);
    }
    vm.set_last_index(this, 0.0)?;
    let mut array = None;
    loop {
        let result = vm.regexp_exec(this, string)?;
        let Some(result) = result.downcast::<Object>() else {
            return Ok(array.map_or(Value::NULL, Value::from_cell));
        };
        let text = vm.get(result, PropertyKey::Index(0))?;
        let text = vm.to_js_string(text)?;
        let array = *array.get_or_insert_with(|| vm.new_array(0));
        vm.append_element(array, Some(Value::from_cell(text)))?;
        if text.units().is_empty() {
            vm.skip_empty_match(this, string, has_code_points(flags))?;
        }
    }
}

/// <https://tc39.es/ecma262/#sec-regexp-prototype-matchall>
fn match_all(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = check_object(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    let class = vm.species_constructor(object, vm.realm.regexp_class)?;
    let flags = vm.flags_of(this)?;
    let matcher = vm.construct(class, &[this, Value::from_cell(flags)])?;
    let last_index = vm.get_value(this, vm.names.last_index)?;
    let last_index = vm.to_length(last_index)?;
    vm.set_last_index(matcher, last_index)?;
    let regexp = matcher.downcast().expect("constructors return objects");
    let structure = vm.root_structure(Some(vm.proto(Proto::RegExpStringIterator)));
    let iterator = ObjectKind::RegExpStringIterator(RegExpStringIterator {
        regexp,
        string,
        is_global: has_flag(flags, b'g'),
        has_code_points: has_code_points(flags),
        is_done: Cell::new(false),
    });
    let iterator = vm.alloc(Object::new(structure, iterator));
    Ok(Value::from_cell(iterator))
}

/// <https://tc39.es/ecma262/#sec-createregexpstringiterator>
fn iterator_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let Some(ObjectKind::RegExpStringIterator(iterator)) = object.as_ref().map(|o| &o.kind) else {
        let message = "this method needs a RegExp String Iterator";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    // Also if this throws.
    if iterator.is_done.replace(true) {
        return Ok(vm.iterator_result(None));
    }
    let regexp = Value::from_cell(iterator.regexp);
    let result = vm.regexp_exec(regexp, iterator.string)?;
    if result.is_null() {
        return Ok(vm.iterator_result(None));
    }
    if iterator.is_global {
        let text = vm.get_value(result, PropertyKey::Index(0))?;
        if vm.to_js_string(text)?.units().is_empty() {
            vm.skip_empty_match(regexp, iterator.string, iterator.has_code_points)?;
        }
        iterator.is_done.set(false);
    }
    Ok(vm.iterator_result(Some(result)))
}

/// <https://tc39.es/ecma262/#sec-regexp.prototype-%symbol.replace%>
fn replace(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = check_object(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    let replacement = arg(args, 1);
    let template = if is_callable(replacement) {
        None
    } else {
        Some(vm.to_js_string(replacement)?)
    };
    if let Some(program) = vm.unchanged_regexp(object)
        && let Some(matches) = vm.all_matches(&program, string)?
    {
        vm.finish_matches(object, string, matches.last(), program.flags.global)?;
        return replace_matches(vm, string, &matches, replacement, template);
    }
    let flags = vm.flags_of(this)?;
    let is_global = has_flag(flags, b'g');
    if is_global {
        vm.set_last_index(this, 0.0)?;
    }
    // All matches come first, as the replacements can run JS.
    let results = RootedVec::new(vm);
    loop {
        let result = vm.regexp_exec(this, string)?;
        if result.is_null() {
            break;
        }
        results.push(result);
        if !is_global {
            break;
        }
        let text = vm.get_value(result, PropertyKey::Index(0))?;
        if vm.to_js_string(text)?.units().is_empty() {
            vm.skip_empty_match(this, string, has_code_points(flags))?;
        }
    }

    let units = string.units();
    let mut out = Vec::new();
    let mut end = 0;
    for index in 0..results.len() {
        let result = results.get(index);
        let result = result.downcast::<Object>().expect("`exec` returns objects");
        let group_count = vm.length_of(result)?.saturating_sub(1);
        let matched = vm.get(result, PropertyKey::Index(0))?;
        let matched = vm.to_js_string(matched)?;
        let position = vm.get(result, vm.names.index)?;
        let position = vm.to_integer(position)?;
        let position = position.clamp(0.0, units.len() as f64) as usize;
        // The arguments for a function.
        let values = RootedVec::new(vm);
        values.push(Value::from_cell(matched));
        for group in 1..=group_count {
            let key = vm.index_key(group);
            let mut capture = vm.get(result, key)?;
            if !capture.is_undefined() {
                capture = vm.to_string(capture)?;
            }
            values.push(capture);
        }
        let groups = vm.get(result, vm.names.groups)?;
        let mut text = Vec::new();
        match template {
            Some(template) => {
                let groups = if groups.is_undefined() {
                    None
                } else {
                    Some(vm.to_object(groups)?)
                };
                let values = values.values();
                let found = strings::Match {
                    string: units,
                    matched: matched.units(),
                    start: position,
                    captures: &values[1..],
                    groups,
                };
                found.substitute(vm, template.units(), &mut text)?;
            }
            None => {
                values.push(Value::from_f64(position as f64));
                values.push(Value::from_cell(string));
                if !groups.is_undefined() {
                    values.push(groups);
                }
                let args = values.values();
                let value = vm.call(replacement, Value::UNDEFINED, &args)?;
                vm.append_string(value, &mut text)?;
            }
        }
        if position >= end {
            out.extend_from_slice(&units[end..position]);
            out.extend(text);
            vm.check_string_length(out.len())?;
            end = position + matched.units().len();
        }
    }
    if end < units.len() {
        out.extend_from_slice(&units[end..]);
    }
    vm.check_string_length(out.len())?;
    Ok(vm.new_string(out))
}

/// The second half of [`replace`], for matches that no script has seen.
fn replace_matches(
    vm: &mut Vm,
    string: Gc<JsString>,
    matches: &[Match],
    replacement: Value,
    template: Option<Gc<JsString>>,
) -> Result {
    let units = string.units();
    let is_simple = |template: &Gc<JsString>| !template.units().contains(&u16::from(b'$'));
    let mut out = Vec::with_capacity(units.len());
    let mut end = 0;
    for found in matches {
        out.extend_from_slice(&units[end..found.start()]);
        end = found.end();
        if let Some(template) = template.filter(is_simple) {
            out.extend_from_slice(template.units());
            vm.check_string_length(out.len())?;
            continue;
        }
        // The match, the groups, and the other arguments for a function.
        let values = RootedVec::new(vm);
        for range in found.groups() {
            let value = range.map(|range| vm.new_string(&units[range]));
            values.push(value.unwrap_or(Value::UNDEFINED));
        }
        if let Some(template) = template {
            let values = values.values();
            let found = strings::Match {
                string: units,
                matched: &units[found.start()..found.end()],
                start: found.start(),
                captures: &values[1..],
                groups: None,
            };
            found.substitute(vm, template.units(), &mut out)?;
        } else {
            values.push(Value::from_f64(found.start() as f64));
            values.push(Value::from_cell(string));
            let value = vm.call(replacement, Value::UNDEFINED, &values.values())?;
            vm.append_string(value, &mut out)?;
        }
        vm.check_string_length(out.len())?;
    }
    out.extend_from_slice(&units[end..]);
    vm.check_string_length(out.len())?;
    Ok(vm.new_string(out))
}

/// <https://tc39.es/ecma262/#sec-regexp.prototype-%symbol.search%>
fn search(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_object(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    let before = vm.get_value(this, vm.names.last_index)?;
    if !same_value(before, Value::from_i32(0)) {
        vm.set_last_index(this, 0.0)?;
    }
    let result = vm.regexp_exec(this, string)?;
    let after = vm.get_value(this, vm.names.last_index)?;
    if !same_value(after, before) {
        vm.set_value(this, vm.names.last_index, before, true)?;
    }
    if result.is_null() {
        return Ok(Value::from_i32(-1));
    }
    vm.get_value(result, vm.names.index)
}

/// <https://tc39.es/ecma262/#sec-regexp.prototype-%symbol.split%>
fn split(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = check_object(vm, this)?;
    let string = vm.to_js_string(arg(args, 0))?;
    if arg(args, 1).is_undefined()
        && !string.units().is_empty()
        && let Some(program) = vm.unchanged_regexp(object)
        && vm.has_own_species()
    {
        return split_unchanged(vm, &program, string);
    }
    let class = vm.species_constructor(object, vm.realm.regexp_class)?;
    let flags = vm.flags_of(this)?;
    let mut new_flags = flags.units().to_vec();
    if !has_flag(flags, b'y') {
        new_flags.push(u16::from(b'y'));
    }
    let new_flags = vm.new_string(new_flags);
    let splitter = vm.construct(class, &[this, new_flags])?;
    let array = vm.new_array(0);
    let result = Value::from_cell(array);
    let limit = match arg(args, 1) {
        limit if limit.is_undefined() => u32::MAX,
        limit => vm.to_int32(limit)? as u32,
    };
    if limit == 0 {
        return Ok(result);
    }
    let units = string.units();
    if units.is_empty() {
        if vm.regexp_exec(splitter, string)?.is_null() {
            vm.append_element(array, Some(Value::from_cell(string)))?;
        }
        return Ok(result);
    }
    let mut count = 0;
    let mut push = |vm: &mut Vm, value| {
        count += 1;
        vm.append_element(array, Some(value))?;
        Ok(count == limit)
    };
    // Where the current part starts, and where to look for its end.
    let (mut start, mut index) = (0, 0);
    while index < units.len() {
        vm.set_last_index(splitter, index as f64)?;
        let found = vm.regexp_exec(splitter, string)?;
        let mut end = start;
        if let Some(found) = found.downcast::<Object>() {
            let last_index = vm.get_value(splitter, vm.names.last_index)?;
            end = vm.to_length(last_index)?.min(units.len() as f64) as usize;
            if end != start {
                let part = vm.new_string(&units[start..index]);
                if push(vm, part)? {
                    return Ok(result);
                }
                start = end;
                let group_count = vm.length_of(found)?.saturating_sub(1);
                for group in 1..=group_count {
                    let key = vm.index_key(group);
                    let capture = vm.get(found, key)?;
                    if push(vm, capture)? {
                        return Ok(result);
                    }
                }
                index = start;
                continue;
            }
        }
        debug_assert_eq!(end, start);
        index = advance(units, index as f64, has_code_points(flags)) as usize;
    }
    let rest = vm.new_string(&units[start..]);
    push(vm, rest)?;
    Ok(result)
}

/// Does the same as [`split`] with a search, instead of a new object that tries one position
/// after the other.
fn split_unchanged(vm: &mut Vm, program: &RegExp, string: Gc<JsString>) -> Result {
    let units = string.units();
    let array = vm.new_array(0);
    let (mut start, mut index) = (0, 0);
    let mut last = None;
    while index < units.len() {
        let found = program.find(units, index, vm.interrupt.flag());
        let Some(found) = found.map_err(|Stopped| vm.throw_interrupt())? else {
            break;
        };
        if found.start() >= units.len() {
            // The original does not look there.
            break;
        }
        if found.end() == start {
            index = advance(units, found.start() as f64, program.flags.has_code_points()) as usize;
            last = Some(found);
            continue;
        }
        let part = vm.new_string(&units[start..found.start()]);
        vm.append_element(array, Some(part))?;
        for range in found.groups().skip(1) {
            let group = range.map(|range| vm.new_string(&units[range]));
            vm.append_element(array, Some(group.unwrap_or(Value::UNDEFINED)))?;
        }
        start = found.end();
        index = start;
        last = Some(found);
    }
    let rest = vm.new_string(&units[start..]);
    vm.append_element(array, Some(rest))?;
    if let Some(found) = last {
        vm.realm.last_match = LastMatch::Of {
            input: string,
            text: string,
            groups: found.groups().collect(),
        };
    }
    Ok(Value::from_cell(array))
}

// The old static properties

/// A property that shows a part of the last match.
#[derive(Clone, Copy)]
enum Part {
    Input,
    Whole,
    LastGroup,
    Before,
    After,
    Group(usize),
}

impl Vm {
    fn install_last_match(&mut self, class: Gc<Object>) {
        let mut names = vec![
            ("input".to_owned(), Part::Input),
            ("$_".to_owned(), Part::Input),
            ("lastMatch".to_owned(), Part::Whole),
            ("$&".to_owned(), Part::Whole),
            ("lastParen".to_owned(), Part::LastGroup),
            ("$+".to_owned(), Part::LastGroup),
            ("leftContext".to_owned(), Part::Before),
            ("$`".to_owned(), Part::Before),
            ("rightContext".to_owned(), Part::After),
            ("$'".to_owned(), Part::After),
        ];
        names.extend((1..10).map(|group| (format!("${group}"), Part::Group(group))));
        for (name, part) in names {
            let get = self.new_native(NativeFunction {
                name: format!("get {name}"),
                length: 0,
                is_constructor: false,
                intrinsic: Default::default(),
                call: Box::new(move |vm: &mut Self, this, _: &[Value]| vm.last_match(this, part)),
            });
            let mut set = Value::UNDEFINED;
            if matches!(part, Part::Input) {
                set = Value::from_cell(self.new_native(NativeFunction {
                    name: format!("set {name}"),
                    length: 1,
                    is_constructor: false,
                    intrinsic: Default::default(),
                    call: Box::new(set_input),
                }));
            }
            let get = Value::from_cell(get);
            let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
            let key = self.key_from_str(&name);
            let attributes = Attributes::ACCESSOR | Attributes::CONFIGURABLE;
            self.define(class, key, accessor, attributes);
        }
    }

    fn check_regexp_class(&mut self, this: Value) -> Result<()> {
        if this != self.realm.regexp_class {
            let message = "this property only works on `RegExp` itself";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(())
    }

    fn last_match(&mut self, this: Value, part: Part) -> Result {
        self.check_regexp_class(this)?;
        let (input, string, groups) = match &self.realm.last_match {
            LastMatch::None => return Ok(self.new_string([])),
            LastMatch::Hidden => {
                let message = "the last match was by a subclass of `RegExp`";
                return Err(self.throw(ErrorKind::TypeError, message));
            }
            LastMatch::Of {
                input,
                text,
                groups,
            } => (*input, *text, groups),
        };
        if matches!(part, Part::Input) {
            return Ok(Value::from_cell(input));
        }
        let units = string.units();
        let whole = groups.first().cloned().flatten().unwrap_or(0..0);
        let range = match part {
            Part::Input => unreachable!("handled above"),
            Part::Whole => whole,
            Part::LastGroup => match &groups[..] {
                [_, .., last] => last.clone().unwrap_or(0..0),
                _ => 0..0,
            },
            Part::Before => 0..whole.start,
            Part::After => whole.end..units.len(),
            Part::Group(group) => groups.get(group).cloned().flatten().unwrap_or(0..0),
        };
        let text = units[range].to_vec();
        Ok(self.new_string(text))
    }
}

/// Replaces only what `RegExp.input` shows.
fn set_input(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    vm.check_regexp_class(this)?;
    let new = vm.to_js_string(arg(args, 0))?;
    vm.realm.last_match = match std::mem::take(&mut vm.realm.last_match) {
        LastMatch::Of { text, groups, .. } => LastMatch::Of {
            input: new,
            text,
            groups,
        },
        _ => LastMatch::Of {
            input: new,
            text: vm.alloc(JsString::new([])),
            groups: Vec::new(),
        },
    };
    Ok(Value::UNDEFINED)
}
