//! `Intl`: <https://tc39.es/ecma402/>
//!
//! Patterns, names and symbols come from ICU4X, which contains data for the locales in
//! `locales.txt`. This module handles options and locales the way the spec describes, and
//! splits results into parts.

mod collate;
mod date;
mod duration;
mod list;
mod locale;
mod names;
mod number;
mod plural;
mod relative;
mod segment;

use std::cell::Cell;
use std::fmt;

use icu::locale::Locale;
use pwjs_gc::{Gc, Trace, Tracer};
use writeable::{Part, PartsWrite, Writeable};

use self::collate::Collator;
pub(crate) use self::collate::locale_compare;
use self::date::DateTimeFormat;
pub(crate) use self::date::{Kind, date_text, temporal_text};
use self::duration::DurationFormat;
pub(crate) use self::duration::duration_text;
use self::list::ListFormat;
use self::locale::*;
pub(crate) use self::locale::{lower_case, upper_case};
use self::names::DisplayNames;
use self::number::NumberFormat;
use self::plural::PluralRules;
use self::relative::RelativeTimeFormat;
use self::segment::{SegmentIterator, Segmenter, Segments};
use crate::builtins::{Builtin, Result, arg};
use crate::object::{NativeFunction, Object, ObjectKind};
use crate::options::*;
use crate::property::Attributes;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// What belongs to an object of one of the classes.
pub(crate) struct IntlObject {
    data: Data,
    /// The bound function that `format` and `compare` return, or the string of `Segments`.
    kept: Cell<Value>,
}

// SAFETY: reports the only value. Objects of this kind are always traced, see
// `ObjectKind::can_change`.
unsafe impl Trace for IntlObject {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.kept.get().trace(tracer);
    }
}

fn intl_object(object: &Object) -> Option<&IntlObject> {
    match &object.kind {
        ObjectKind::Intl(intl) => Some(intl),
        _ => None,
    }
}

/// The internal slots of one of the classes.
trait Class: Sized + 'static {
    const NAME: &'static str;
    const PROTO: Proto;
    fn get(data: &Data) -> Option<&Self>;
    fn wrap(self) -> Data;

    /// Returns the slots of an object that [`this_object`] checked.
    fn of(object: &Object) -> &Self {
        let data = intl_object(object).and_then(|intl| Self::get(&intl.data));
        data.expect("the caller checked")
    }
}

macro_rules! classes {
    ($($class:ident $type:ty, $proto:ident;)*) => {
        enum Data {
            $($class(Box<$type>),)*
        }

        $(impl Class for $type {
            const NAME: &'static str = stringify!($class);
            const PROTO: Proto = Proto::$proto;

            fn get(data: &Data) -> Option<&Self> {
                #[allow(unreachable_patterns)]
                match data {
                    Data::$class(value) => Some(value),
                    _ => None,
                }
            }

            fn wrap(self) -> Data {
                Data::$class(Box::new(self))
            }
        })*
    };
}

classes! {
    Collator Collator, IntlCollator;
    DateTimeFormat DateTimeFormat, IntlDateTimeFormat;
    DisplayNames DisplayNames, IntlDisplayNames;
    DurationFormat DurationFormat, IntlDurationFormat;
    ListFormat ListFormat, IntlListFormat;
    Locale Tag, IntlLocale;
    NumberFormat NumberFormat, IntlNumberFormat;
    PluralRules PluralRules, IntlPluralRules;
    RelativeTimeFormat RelativeTimeFormat, IntlRelativeTimeFormat;
    SegmentIterator SegmentIterator, IntlSegmentIterator;
    Segmenter Segmenter, IntlSegmenter;
    Segments Segments, IntlSegments;
}

/// Returns `this` if it belongs to the class.
fn this_object<T: Class>(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let is_instance = |object: &Gc<Object>| {
        let intl = intl_object(object);
        intl.is_some_and(|intl| T::get(&intl.data).is_some())
    };
    match object.filter(is_instance) {
        Some(object) => Ok(object),
        None => type_error(vm, format!("this method needs an `Intl.{}`", T::NAME)),
    }
}

/// Like [`this_object`], and also accepts what an old constructor was called on.
/// <https://tc39.es/ecma402/#sec-unwrapnumberformat>
fn unwrapped<T: Class>(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    if let Some(object) = this.downcast::<Object>()
        && intl_object(&object).is_none()
        && vm.inherits_from(object, vm.proto(T::PROTO))?
    {
        let symbol = vm.legacy_symbol();
        let inner = vm.get(object, symbol)?;
        return this_object::<T>(vm, inner);
    }
    this_object::<T>(vm, this)
}

fn new_intl_object<T: Class>(vm: &mut Vm, prototype: Gc<Object>, data: T) -> Value {
    let structure = vm.root_structure(Some(prototype));
    let kind = ObjectKind::Intl(Box::new(IntlObject {
        data: data.wrap(),
        kept: Cell::new(Value::UNDEFINED),
    }));
    Value::from_cell(vm.alloc(Object::new(structure, kind)))
}

/// Returns the bound function of an object, and creates it the first time.
fn kept_function(
    vm: &mut Vm,
    object: Gc<Object>,
    length: u32,
    call: crate::object::ClosureCall,
) -> Value {
    let kept = |object: &Object| intl_object(object).expect("the caller checked").kept.get();
    if kept(&object).is_undefined() {
        let function = vm.new_closure("", length, &[Value::from_cell(object)], call);
        intl_object(&object).expect("as above").kept.set(function);
    }
    kept(&object)
}

struct Members {
    getters: &'static [(&'static str, Builtin)],
    methods: &'static [(&'static str, u32, Builtin)],
}

/// How a class behaves without `new`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WithoutNew {
    Throws,
    Creates,
    /// Also initializes `this` if that is an instance, for old code.
    Legacy,
}

impl Vm {
    pub(crate) fn install_intl(&mut self) {
        let intl = self.new_object(Some(self.realm.object_prototype));
        self.define_tag(intl, "Intl");
        let key = self.key_from_str("Intl");
        self.define(
            self.realm.global_object,
            key,
            Value::from_cell(intl),
            Attributes::HIDDEN,
        );
        let methods: [(&str, u32, Builtin); 2] = [
            ("getCanonicalLocales", 1, |vm, _, args| {
                let locales = canonical_locales(vm, arg(args, 0))?;
                Ok(locale_array(vm, &locales))
            }),
            ("supportedValuesOf", 1, supported_values_of),
        ];
        self.define_methods(intl, &methods);

        self.intl_class::<Tag>(intl, 1, new_locale, WithoutNew::Throws);
        self.define_members(self.proto(Tag::PROTO), &LOCALE);
        self.install_formatter(
            intl,
            NumberFormat::new,
            &number::MEMBERS,
            WithoutNew::Legacy,
        );
        self.install_formatter(
            intl,
            DateTimeFormat::new,
            &date::MEMBERS,
            WithoutNew::Legacy,
        );
        self.install_formatter(intl, Collator::new, &collate::MEMBERS, WithoutNew::Creates);
        self.install_formatter(
            intl,
            DurationFormat::new,
            &duration::MEMBERS,
            WithoutNew::Throws,
        );
        self.install_formatter(intl, ListFormat::new, &list::MEMBERS, WithoutNew::Throws);
        self.install_formatter(intl, PluralRules::new, &plural::MEMBERS, WithoutNew::Throws);
        self.install_formatter(
            intl,
            RelativeTimeFormat::new,
            &relative::MEMBERS,
            WithoutNew::Throws,
        );
        self.install_formatter(intl, Segmenter::new, &segment::MEMBERS, WithoutNew::Throws);
        self.install_segments();
        let class = self.intl_class::<DisplayNames>(intl, 2, DisplayNames::new, WithoutNew::Throws);
        self.define_supported_locales(class);
        self.define_members(self.proto(DisplayNames::PROTO), &names::MEMBERS);
        let name = "toLocaleString";
        let method: Builtin = number::number_to_locale_string;
        self.define_methods(self.realm.number_prototype, &[(name, 0, method)]);
        let method: Builtin = number::bigint_to_locale_string;
        self.define_methods(self.proto(Proto::BigInt), &[(name, 0, method)]);
    }

    /// Defines a class with `supportedLocalesOf`.
    fn install_formatter<T: Class>(
        &mut self,
        intl: Gc<Object>,
        new: fn(&mut Vm, &[Value]) -> Result<T>,
        members: &Members,
        without_new: WithoutNew,
    ) {
        let class = self.intl_class(intl, 0, new, without_new);
        if T::PROTO as usize == Proto::IntlPluralRules as usize {
            let method = supported_locales_of::<true>;
            self.define_methods(class, &[("supportedLocalesOf", 1, method)]);
        } else {
            self.define_supported_locales(class);
        }
        self.define_members(self.proto(T::PROTO), members);
    }

    fn define_members(&mut self, prototype: Gc<Object>, members: &Members) {
        self.define_getters(prototype, members.getters);
        self.define_methods(prototype, members.methods);
    }

    fn define_supported_locales(&mut self, class: Gc<Object>) {
        self.define_methods(
            class,
            &[("supportedLocalesOf", 1, supported_locales_of::<false>)],
        );
    }

    fn intl_class<T: Class>(
        &mut self,
        namespace: Gc<Object>,
        length: u32,
        new: fn(&mut Vm, &[Value]) -> Result<T>,
        without_new: WithoutNew,
    ) -> Gc<Object> {
        let prototype = self.proto(T::PROTO);
        self.define_tag(prototype, &format!("Intl.{}", T::NAME));
        let construct = move |vm: &mut Vm, this: Value, args: &[Value]| {
            let new_target = vm.take_new_target(this);
            if !this.is_empty() && without_new == WithoutNew::Throws {
                return type_error(vm, format!("`Intl.{}` needs `new`", T::NAME));
            }
            let prototype = vm.prototype_for(new_target, vm.proto(T::PROTO))?;
            let data = new(vm, args)?;
            let object = new_intl_object(vm, prototype, data);
            if let Some(this) = this.downcast::<Object>()
                && without_new == WithoutNew::Legacy
                && vm.inherits_from(this, vm.proto(T::PROTO))?
            {
                // <https://tc39.es/ecma402/#sec-chainnumberformat>
                let symbol = vm.legacy_symbol();
                let descriptor = crate::property::Descriptor {
                    value: Some(object),
                    writable: Some(false),
                    enumerable: Some(false),
                    configurable: Some(false),
                    ..Default::default()
                };
                if !vm.define_own_property(this, symbol, descriptor) {
                    return type_error(vm, "the object cannot be extended");
                }
                return Ok(Value::from_cell(this));
            }
            Ok(object)
        };
        let class = self.new_native(NativeFunction {
            name: T::NAME.to_owned(),
            length,
            is_constructor: true,
            intrinsic: Cell::default(),
            call: Box::new(construct),
        });
        self.link_class(class, prototype);
        let key = self.key_from_str(T::NAME);
        self.define(namespace, key, Value::from_cell(class), Attributes::HIDDEN);
        class
    }

    /// Creates a plain object. Leaves out what is `undefined`. `properties` has to be on the
    /// stack, where the GC finds the values.
    fn object_of<const N: usize>(&mut self, properties: &[(&str, Value); N]) -> Value {
        let object = Properties::new(self);
        for (name, value) in properties {
            object.push(self, name, *value);
        }
        object.finish()
    }

    /// Returns the symbol for what an old constructor was called on.
    /// <https://tc39.es/ecma402/#sec-intl.constructor-legacy>
    fn legacy_symbol(&mut self) -> crate::property::PropertyKey {
        if let Some(symbol) = self.realm.legacy_symbol {
            return crate::property::PropertyKey::Symbol(symbol);
        }
        let description = self
            .new_string_from("IntlLegacyConstructedSymbol")
            .downcast();
        let symbol = self.alloc(crate::cells::Symbol {
            description,
            is_registered: false,
            is_private: false,
        });
        self.realm.legacy_symbol = Some(symbol);
        crate::property::PropertyKey::Symbol(symbol)
    }

    fn string_or_undefined(&mut self, text: Option<&str>) -> Value {
        text.map_or(Value::UNDEFINED, |text| self.new_string_from(text))
    }
}

/// Fills a plain object with one property after the other. A vector with the values would
/// not work, as the GC cannot see what is in it.
struct Properties(Gc<Object>);

impl Properties {
    fn new(vm: &mut Vm) -> Self {
        Self(vm.new_object(Some(vm.realm.object_prototype)))
    }

    /// Does nothing for `undefined`.
    fn push(&self, vm: &mut Vm, name: &str, value: Value) {
        if !value.is_undefined() {
            let key = vm.key_from_str(name);
            vm.define(self.0, key, value, Attributes::DEFAULT);
        }
    }

    fn text(&self, vm: &mut Vm, name: &str, text: &str) {
        let text = vm.new_string_from(text);
        self.push(vm, name, text);
    }

    fn finish(self) -> Value {
        Value::from_cell(self.0)
    }
}

/// <https://tc39.es/ecma402/#sec-coerceoptionstoobject>
fn coerce_options(vm: &mut Vm, value: Value) -> Result<Options> {
    if value.is_undefined() {
        return Ok(None);
    }
    vm.to_object(value).map(Some)
}

/// Reads an option that is one of a few strings.
fn choice(
    vm: &mut Vm,
    options: Options,
    name: &str,
    values: &[&'static str],
) -> Result<Option<&'static str>> {
    parse_option(vm, options, name, |text| {
        values.iter().find(|value| **value == text).copied()
    })
}

/// Reads an option that is any string.
fn text_option(vm: &mut Vm, options: Options, name: &str) -> Result<Option<String>> {
    parse_option(vm, options, name, |text| Some(text.to_owned()))
}

/// Reads an option that is a sequence of parts with 3 to 8 letters or digits.
fn type_option(vm: &mut Vm, options: Options, name: &str) -> Result<Option<String>> {
    parse_option(vm, options, name, |text| {
        is_type(text).then(|| text.to_ascii_lowercase())
    })
}

fn is_type(text: &str) -> bool {
    text.split('-').all(|part| {
        (3..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

fn bool_option(vm: &mut Vm, options: Options, name: &str) -> Result<Option<bool>> {
    let value = get_option(vm, options, name)?;
    Ok((!value.is_undefined()).then(|| crate::convert::to_boolean(value)))
}

/// <https://tc39.es/ecma402/#sec-defaultnumberoption>
fn check_number(vm: &mut Vm, value: Value, name: &str, min: f64, max: f64) -> Result<Option<f64>> {
    if value.is_undefined() {
        return Ok(None);
    }
    let number = vm.to_number(value)?;
    if !(min..=max).contains(&number) {
        return range_error(vm, format!("`{name}` is out of range"));
    }
    Ok(Some(number.floor()))
}

fn number_option(
    vm: &mut Vm,
    options: Options,
    name: &str,
    min: f64,
    max: f64,
) -> Result<Option<f64>> {
    let value = get_option(vm, options, name)?;
    check_number(vm, value, name, min, max)
}

fn read_locale_matcher(vm: &mut Vm, options: Options) -> Result<()> {
    choice(vm, options, "localeMatcher", &["lookup", "best fit"]).map(drop)
}

// Parts

/// A piece of formatted text with its type.
#[derive(Clone, Debug, PartialEq)]
struct Piece {
    kind: &'static str,
    text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Pieces(Vec<Piece>);

impl Pieces {
    fn push(&mut self, kind: &'static str, text: &str) {
        match self.0.last_mut() {
            _ if text.is_empty() => {}
            Some(last) if last.kind == kind && kind == "literal" => last.text.push_str(text),
            _ => self.0.push(Piece {
                kind,
                text: text.to_owned(),
            }),
        }
    }

    fn text(&self) -> String {
        self.0.iter().map(|piece| piece.text.as_str()).collect()
    }

    /// Creates the array for `formatToParts`.
    fn to_array(&self, vm: &mut Vm) -> Value {
        self.to_array_named(vm, |_| None)
    }

    /// Like [`Self::to_array`]. `more` returns another property for a piece.
    fn to_array_named(
        &self,
        vm: &mut Vm,
        more: impl Fn(usize) -> Option<(&'static str, &'static str)>,
    ) -> Value {
        let array = vm.new_array(0);
        for (i, piece) in self.0.iter().enumerate() {
            let object = Properties::new(vm);
            object.text(vm, "type", piece.kind);
            object.text(vm, "value", &piece.text);
            if let Some((name, value)) = more(i) {
                object.text(vm, name, value);
            }
            let object = object.finish();
            let key = crate::property::PropertyKey::Index(i as u32);
            vm.define(array, key, object, Attributes::DEFAULT);
        }
        Value::from_cell(array)
    }
}

/// Creates the array for `formatRangeToParts`.
fn range_array(vm: &mut Vm, pieces: &[(Piece, &str)]) -> Value {
    let array = vm.new_array(0);
    for (i, (piece, source)) in pieces.iter().enumerate() {
        let properties = [
            ("type", vm.new_string_from(piece.kind)),
            ("value", vm.new_string_from(&piece.text)),
            ("source", vm.new_string_from(source)),
        ];
        let object = vm.object_of(&properties);
        let key = crate::property::PropertyKey::Index(i as u32);
        vm.define(array, key, object, Attributes::DEFAULT);
    }
    Value::from_cell(array)
}

/// Collects what ICU4X writes. The innermost part decides, except for the parts of numbers
/// in other parts if `flattens_numbers` is set.
struct Collector {
    pieces: Pieces,
    current: &'static str,
    /// Whether the next text starts a new piece.
    is_new: bool,
    flattens_numbers: bool,
}

impl Collector {
    fn new(flattens_numbers: bool) -> Self {
        Self {
            pieces: Pieces::default(),
            current: "literal",
            is_new: true,
            flattens_numbers,
        }
    }
}

impl fmt::Write for Collector {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.is_empty() {
            return Ok(());
        }
        match self.pieces.0.last_mut() {
            Some(last) if !self.is_new && last.kind == self.current => last.text.push_str(text),
            _ => self.pieces.0.push(Piece {
                kind: self.current,
                text: text.to_owned(),
            }),
        }
        self.is_new = false;
        Ok(())
    }
}

impl PartsWrite for Collector {
    type SubPartsWrite = Self;

    fn with_part(
        &mut self,
        part: Part,
        mut f: impl FnMut(&mut Self) -> fmt::Result,
    ) -> fmt::Result {
        if self.flattens_numbers && part.category == "decimal" && self.current != "literal" {
            return f(self);
        }
        let outer = std::mem::replace(&mut self.current, part.value);
        self.is_new = true;
        f(self)?;
        self.current = outer;
        self.is_new = true;
        Ok(())
    }
}

fn collect(value: &impl Writeable, flattens_numbers: bool) -> Pieces {
    let mut collector = Collector::new(flattens_numbers);
    value
        .write_to_parts(&mut collector)
        .expect("the collector never fails");
    collector.pieces
}

/// Returns the hour cycle that a locale uses by itself.
fn hour_cycle(locale: &Locale) -> &'static str {
    use icu::datetime::fieldsets::T;
    use icu::datetime::{NoCalendarFormatter, input::Time};
    let base = Locale::from(locale.id.clone());
    let formatter = NoCalendarFormatter::try_new((&base).into(), T::short());
    let formatter = formatter.expect("there is data for every locale");
    let time = Time::try_new(0, 0, 0, 0).expect("that is midnight");
    let pattern = formatter.format(&time).pattern().to_string();
    let find = |c| pattern.contains(c);
    match (find('H'), find('h'), find('K')) {
        (true, ..) => "h23",
        (_, true, _) => "h12",
        (.., true) => "h11",
        _ => "h24",
    }
}
