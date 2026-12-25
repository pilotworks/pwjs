//! `Intl.Segmenter`: <https://tc39.es/ecma402/#segmenter-objects>

use std::cell::Cell;
use std::rc::Rc;

use icu::segmenter::{GraphemeClusterSegmenter, SentenceSegmenter, WordSegmenter};

use super::locale::{canonical_locales, resolve_locale};
use super::this_object;
use super::{Class, Members, choice, intl_object, new_intl_object, read_locale_matcher};
use crate::builtins::{Result, arg};
use crate::cells::JsString;
use crate::object::Object;
use crate::options::*;
use crate::value::Value;
use crate::vm::{Proto, Vm};

pub(super) struct Segmenter {
    locale: String,
    granularity: &'static str,
}

/// Where the segments of a string end, and whether each is like a word.
type Ends = Rc<[(usize, bool)]>;

/// The result of `segment`. The string is in `IntlObject::kept`.
pub(super) struct Segments {
    ends: Ends,
    granularity: &'static str,
}

pub(super) struct SegmentIterator {
    ends: Ends,
    granularity: &'static str,
    next: Cell<usize>,
}

impl Segmenter {
    pub fn new(vm: &mut Vm, args: &[Value]) -> Result<Self> {
        let requested = canonical_locales(vm, arg(args, 0))?;
        let options = options_object(vm, arg(args, 1))?;
        read_locale_matcher(vm, options)?;
        let resolved = resolve_locale(&requested, &mut []);
        let kinds = ["grapheme", "word", "sentence"];
        let granularity = choice(vm, options, "granularity", &kinds)?;
        Ok(Self {
            locale: resolved.name,
            granularity: granularity.unwrap_or("grapheme"),
        })
    }

    fn ends(&self, units: &[u16]) -> Ends {
        if units.is_empty() {
            return Rc::new([]);
        }
        // All of them start with 0.
        match self.granularity {
            "word" => {
                let segmenter = WordSegmenter::new_auto(Default::default());
                let ends = segmenter.segment_utf16(units).iter_with_word_type();
                ends.skip(1)
                    .map(|(end, kind)| (end, kind.is_word_like()))
                    .collect()
            }
            "sentence" => {
                let segmenter = SentenceSegmenter::new(Default::default());
                let ends = segmenter.segment_utf16(units).skip(1);
                ends.map(|end| (end, false)).collect()
            }
            _ => {
                let segmenter = GraphemeClusterSegmenter::new();
                let ends = segmenter.segment_utf16(units).skip(1);
                ends.map(|end| (end, false)).collect()
            }
        }
    }
}

/// Returns the string that an object keeps.
fn string_of(object: &Object) -> Value {
    intl_object(object).expect("the caller checked").kept.get()
}

/// <https://tc39.es/ecma402/#sec-createsegmentdataobject>
fn segment_data(vm: &mut Vm, string: Value, ends: &Ends, index: usize, granularity: &str) -> Value {
    let start = index.checked_sub(1).map_or(0, |before| ends[before].0);
    let (end, is_word_like) = ends[index];
    let text = string.downcast::<JsString>().expect("the object keeps it");
    let segment = vm.new_string(&text.units()[start..end]);
    let is_word_like = match granularity {
        "word" => Value::from_bool(is_word_like),
        _ => Value::UNDEFINED,
    };
    vm.object_of(&[
        ("segment", segment),
        ("index", Value::from_f64(start as f64)),
        ("input", string),
        ("isWordLike", is_word_like),
    ])
}

pub(super) const MEMBERS: Members = Members {
    getters: &[],
    methods: &[
        ("resolvedOptions", 0, |vm, this, _| {
            let object = this_object::<Segmenter>(vm, this)?;
            let segmenter = Segmenter::of(&object);
            let properties = [
                ("locale", vm.new_string_from(&segmenter.locale)),
                ("granularity", vm.new_string_from(segmenter.granularity)),
            ];
            Ok(vm.object_of(&properties))
        }),
        ("segment", 1, |vm, this, args| {
            let object = this_object::<Segmenter>(vm, this)?;
            let string = vm.to_js_string(arg(args, 0))?;
            let segmenter = Segmenter::of(&object);
            let segments = Segments {
                ends: segmenter.ends(string.units()),
                granularity: segmenter.granularity,
            };
            let prototype = vm.proto(Segments::PROTO);
            let result = new_intl_object(vm, prototype, segments);
            keep(result, Value::from_cell(string));
            Ok(result)
        }),
    ],
};

fn keep(object: Value, string: Value) {
    let object = object.downcast::<Object>().expect("just created");
    intl_object(&object).expect("as above").kept.set(string);
}

impl Vm {
    /// Defines the prototypes for the results, which have no constructors.
    pub(super) fn install_segments(&mut self) {
        let prototype = self.proto(Proto::IntlSegments);
        let methods: [(&str, u32, crate::builtins::Builtin); 1] =
            [("containing", 1, |vm, this, args| {
                let object = this_object::<Segments>(vm, this)?;
                let position = vm.to_integer(arg(args, 0))?;
                let segments = Segments::of(&object);
                let length = segments.ends.last().map_or(0, |(end, _)| *end);
                if position < 0.0 || position >= length as f64 {
                    return Ok(Value::UNDEFINED);
                }
                let position = position as usize;
                let index = segments.ends.partition_point(|(end, _)| *end <= position);
                let string = string_of(&object);
                Ok(segment_data(
                    vm,
                    string,
                    &segments.ends,
                    index,
                    segments.granularity,
                ))
            })];
        self.define_methods(prototype, &methods);
        let key = self.symbols.iterator;
        let attributes = crate::property::Attributes::HIDDEN;
        self.define_method(
            prototype,
            key,
            "[Symbol.iterator]",
            0,
            |vm, this, _| {
                let object = this_object::<Segments>(vm, this)?;
                let segments = Segments::of(&object);
                let iterator = SegmentIterator {
                    ends: segments.ends.clone(),
                    granularity: segments.granularity,
                    next: Cell::new(0),
                };
                let prototype = vm.proto(SegmentIterator::PROTO);
                let result = new_intl_object(vm, prototype, iterator);
                keep(result, string_of(&object));
                Ok(result)
            },
            attributes,
        );

        let prototype = self.proto(Proto::IntlSegmentIterator);
        self.set_prototype(prototype, Some(self.realm.iterator_prototype));
        let methods: [(&str, u32, crate::builtins::Builtin); 1] = [("next", 0, |vm, this, _| {
            let object = this_object::<SegmentIterator>(vm, this)?;
            let iterator = SegmentIterator::of(&object);
            let index = iterator.next.get();
            if index >= iterator.ends.len() {
                return Ok(vm.iterator_result(None));
            }
            iterator.next.set(index + 1);
            let string = string_of(&object);
            let data = segment_data(vm, string, &iterator.ends, index, iterator.granularity);
            Ok(vm.iterator_result(Some(data)))
        })];
        self.define_methods(prototype, &methods);
        self.define_tag(prototype, "Segmenter String Iterator");
    }
}
