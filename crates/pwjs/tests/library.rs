//! Scripts that use one part of the standard library each. What they print must be the same
//! as in Node, unless they say otherwise. V8 also gives each sloppy function own properties
//! `arguments` and `caller`, which `proxy` would show.

use std::cell::RefCell;
use std::rc::Rc;

use pwjs::Runtime;

fn check(source: &str, expected: &str) {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    let mut runtime = Runtime::new();
    runtime.define_print("print", move |line| sink.borrow_mut().push(line.to_owned()));
    runtime.eval(source).unwrap();
    // One at a time, for a readable failure.
    for (line, expected) in lines.borrow().iter().zip(expected.lines()) {
        assert_eq!(line, expected);
    }
    assert_eq!(lines.borrow().len(), expected.lines().count());
}

macro_rules! scripts {
    ($($name:ident,)*) => {
        $(
            #[test]
            fn $name() {
                let source = include_str!(concat!("scripts/", stringify!($name), ".js"));
                let expected = include_str!(concat!("scripts/", stringify!($name), ".txt"));
                check(source, expected);
            }
        )*
    };
}

scripts! {
    arrays,
    calls,
    inline_caches,
    inlining,
    decorators,
    instances,
    large_functions,
    last_match,
    loops,
    object_lists,
    object_literals,
    optimizer,
    polymorphism,
    proposals,
    ropes,
    temporal,
    proxy,
    regexp,
    regexp_sets,
    regexp_shortcuts,
    source_text,
    strict_globals,
    tail_calls,
    typed_arrays,
    whole_functions,
    using,
}

/// One test for all flags would take half an hour with a collection at every allocation. CI
/// runs this module in a job of its own, by its name.
mod regexp_combinations {
    use super::check;

    macro_rules! flags {
        ($($name:ident: $flags:literal,)*) => {
            $(
                #[test]
                fn $name() {
                    let script = include_str!("scripts/regexp_combinations.js");
                    // 22 patterns, 9 texts and 11 calls, without a difference.
                    check(&format!("const flags = '{}';\n{script}", $flags), "2178 0");
                }
            )*
        };
    }

    flags! {
        none: "",
        g: "g",
        gi: "gi",
        gm: "gm",
        gu: "gu",
        gy: "gy",
        u: "u",
        y: "y",
    }
}
