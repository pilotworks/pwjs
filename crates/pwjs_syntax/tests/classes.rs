//! The syntax of classes, `super`, `new.target` and private names.

use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, ParseError, ParseErrorKind, parse_script};

/// Parses `source` and checks its declarations.
fn check(source: &str) -> Result<String, ParseError> {
    let arena = Arena::new();
    let program = parse_script(&arena, source)?;
    analyze_scopes(&program)?;
    Ok(program.to_string())
}

#[test]
fn trees() {
    for (source, expected) in [
        ("class A {}", "(class A)"),
        ("(class extends a.b {})", "(class _ (extends (. a b)))"),
        (
            "class A { constructor(a) {} b() {} static get c() {} }",
            "(class A (constructor (a) { }) (b (method () { })) (static get c (method () { })))",
        ),
        (
            "class A { a; static [b] = 1; #c = this.#c; static { d } }",
            "(class A (field a) (static field [b] 1) (field #c (. this #c)) \
             (static (method () { d })))",
        ),
        (
            "(class extends a { constructor() { super(b).c; super.d; super[e] } })",
            "(class _ (extends a) (constructor () { (. (call super b) c) (. super d) \
             ([] super e) }))",
        ),
        (
            "function f() { new.target.a; new new.target(b) }",
            "(function f () { (. new.target a) (new new.target b) })",
        ),
        (
            "class A { #a; b() { #a in c in d } }",
            "(class A (field #a) (b (method () { (in (in #a c) d) })))",
        ),
    ] {
        assert_eq!(check(source).as_deref(), Ok(expected), "{source}");
    }
}

/// Node agrees on these and on the next ones.
#[test]
fn accepted() {
    for source in [
        "class A { static constructor(){} static constructor(){} }",
        "class A { prototype = 1; prototype(){} }",
        "class A { get #a(){} set #a(v){} }",
        "class A { m(){ delete this.#a.b } #a }",
        "class A { #x; b = class extends this.#x {} }",
        "class A { [this.#x] = 1; #x }",
        "class A { x = function(){ arguments } }",
        "class A { [arguments] = 1 }",
        "class A { static { () => { await } } }",
        "class A { static { (function await(await){}) } }",
        "class A { static { super.x } }",
        "class A { static { new.target } }",
        "class A { static { var a; { let a } } static { let a } }",
        "class A extends B { constructor(){ super() } }",
        "class A extends B { constructor(){ () => () => super() } }",
        "class A extends B { constructor(a = super()){} }",
        "class A extends B { constructor(){ new super.x() } }",
        "({ f(){ super.x } })",
        "({ f(a = super.x){} })",
        "({ get f(){ return () => super.x } })",
        "function f(){ () => new.target }",
        "function f(a = new.target){}",
        "function f(){ new new.target }",
        "function f(){ new new.target() }",
        "class A { x = new.target }",
        "(class {})",
        "(class A extends B {})",
        "class A extends (B = C) {}",
        "class A extends new B {}",
        "class A extends B() {}",
        "class A extends B.c[d](e) {}",
        "class A { #x; m(){ #x in a } }",
        "class A { #x; m(){ #x in a in b } }",
        "class A { #x; m(){ a && #x in b } }",
        "class A { #x; m(){ a == #x in b } }",
        "class A { static async }",
        "class A { static; }",
        "class A { static }",
        "class A { 'use strict'; }",
        "class A { static x(){} ; ; }",
        "class A { get\n x(){} }",
        "class A { static {} static{} }",
        "var x = class { }.name",
        "new class { }",
        "class A { in; instanceof; new; class; }",
        "class A { constructor(){ 'use strict' } }",
    ] {
        if let Err(err) = check(source) {
            panic!("{source}: {err}");
        }
    }
}

#[test]
fn rejected() {
    for source in [
        "class A { constructor(){} constructor(){} }",
        "class A { get constructor(){} }",
        "class A { constructor = 1 }",
        "class A { 'constructor' = 1 }",
        "class A { static constructor = 1 }",
        "class A { static prototype(){} }",
        "class A { static prototype = 1 }",
        "class A { static get 'prototype'(){} }",
        "class A { #constructor }",
        "class A { #a; #a }",
        "class A { get #a(){} static set #a(v){} }",
        "class A { get #a(){} get #a(){} }",
        "class A { #a(){} get #a(){} }",
        "class A { #a; m(){ this.#b } }",
        "class A { m(){ delete this.#a } #a }",
        "class A { m(){ delete (this?.#a) } #a }",
        "class A extends o.#x { #x }",
        "this.#x",
        "class A { x = arguments }",
        "class A { x = () => arguments }",
        "class A { x = {arguments} }",
        "class A { static { arguments } }",
        "class A { static { return } }",
        "class A { static { await } }",
        "class A { static { var await } }",
        "class A { static { (await) => 1 } }",
        "class A { static { function await(){} } }",
        "class A { static { break } }",
        "a: { class A { static { break a } } }",
        "class A { static { super() } }",
        "class A { static { let a; var a } }",
        "class A { constructor(){ super() } }",
        "class A extends B { constructor(){ function f(){ super() } } }",
        "class A extends B { m(){ super() } }",
        "class A extends B { x = super() }",
        "class A extends B { constructor(){ ({ m(){ super() } }) } }",
        "class A extends B { constructor(){ new super() } }",
        "class A extends B { constructor(){ super?.x } }",
        "class A extends B { constructor(){ super.#x } #x }",
        "class A extends B { constructor(){ super } }",
        "class A extends B { constructor(){ super`` } }",
        "super.x",
        "function f(){ super.x }",
        "({ f: function(){ super.x } })",
        "new.target",
        "() => new.target",
        "function f(){ new.target = 1 }",
        "function f(){ new.target++ }",
        r#"function f(){ new.t\u0061rget }"#,
        "({ a: new.target })",
        "class A { [new.target] }",
        "class let {}",
        "class static {}",
        "class yield {}",
        "class eval {}",
        "class arguments {}",
        "class A { m(){ with(a){} } }",
        "class A { m(a, a){} }",
        "class A { m(eval){} }",
        "class A { set a(){} }",
        "class A { get a(b){} }",
        "class A { set a(...b){} }",
        "class A { a b }",
        "class A { a, b }",
        "class A { a = 1 b = 2 }",
        "class A { a = 1, b }",
        "class A { get a }",
        "class A { a: 1 }",
        "class A",
        "class {}",
        "class A extends B, C {}",
        "class A extends B = C {}",
        "class A extends a => b {}",
        "class A extends {a = 1} {}",
        "if (1) class A {}",
        "while (0) class A {}",
        "a: class A {}",
        "class A {} class A {}",
        "let A; class A {}",
        "var A; class A {}",
        "{ class A {} var A }",
        "{ function A(){} class A {} }",
        "class A {} function A(){}",
        "#x in a",
        "class A { #x; m(){ #x } }",
        "class A { #x; m(){ #x + 1 } }",
        "class A { #x; m(){ 1 + #x in a } }",
        "class A { #x; m(){ #x in #x in a } }",
        "class A { #x; m(){ a < #x in b } }",
        "class A { #x; m(){ (#x) in b } }",
        "class A { #x; m(){ for (#x in b;;); } }",
        "class A { #x; m(){ (#x in b) = 1 } }",
        "class A { # x }",
        "class A { #x; m(){ this.# x } }",
        "class A { #x; m(){ ({ #x: 1 }) } }",
        "class A { static static static }",
        "class A { 010(){} }",
        "class A { x = 010 }",
        r#"class A { static\u0020{} }"#,
        r#"class A { st\u0061tic {} }"#,
        r#"class A { st\u0061tic m(){} }"#,
        "do class A {} while(0)",
        "for (class A {} of b);",
        "class A {}.x",
        "class A { x = a\n in; }",
        "yield = 1; class A extends yield {}",
        "class A { [yield]() {} }",
        "class A { m(){ var public } }",
        "class A { constructor(a = 1){ 'use strict' } }",
    ] {
        match check(source) {
            Ok(tree) => panic!("{source}: accepted as {tree}"),
            Err(err) => assert!(
                !matches!(err.kind, ParseErrorKind::Unsupported(_)),
                "{source}: {err}"
            ),
        }
    }
}

#[test]
fn error_kinds() {
    use ParseErrorKind::*;
    for (source, kind, at) in [
        (
            "class A { #a; b() { this.#c } }",
            UndeclaredPrivateName,
            "#c",
        ),
        ("class A { #a; /**/#a }", Redeclaration, "#a"),
        (
            "class A { b() { delete this.#a } #a }",
            DeletePrivateMember,
            "#a",
        ),
        (
            "class A { constructor() {} constructor() {} }",
            DuplicateConstructor,
            "constructor",
        ),
        (
            "class A { a = arguments }",
            ArgumentsInInitializer,
            "arguments",
        ),
        ("super.a", SuperNotAllowed, "super"),
        ("new.target", NewTargetOutsideFunction, "new.target"),
        ("if (a) class A {}", ClassInStatementPosition, "class"),
        (
            "class A { get constructor() {} }",
            InvalidConstructor,
            "constructor",
        ),
    ] {
        let err = check(source).unwrap_err();
        assert_eq!(err.kind, kind, "{source}");
        let found = &source[err.span.start as usize..err.span.end as usize];
        assert_eq!(found, at, "{source}");
    }
}
