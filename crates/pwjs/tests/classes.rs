//! Classes, `super`, `new.target` and private members.

use pwjs::{ErrorKind, Runtime, Value};

const HELPERS: &str = "
    var frozen = Object.freeze({ a: 1 });
    function entries(o) { return Object.keys(o).map(k => k + '=' + o[k]).join(); }
    function run(f) {
      try {
        return String(f());
      } catch (e) {
        return 'throws ' + (e instanceof Error ? e.name : e);
      }
    }
";

/// Runs each source as the body of a function. All of these give the same in Node.
#[track_caller]
fn assert_runs(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let mut runtime = Runtime::new();
        runtime.eval(HELPERS).unwrap();
        let actual = runtime.eval(&format!("run(function () {{ {source} }})"));
        let actual = actual.map(|value| value.to_string());
        assert_eq!(actual.as_deref(), Ok(*expected), "{source}");
    }
}

#[test]
fn methods_and_accessors() {
    assert_runs(&[
        (
            "class A { constructor(x) { this.x = x; } get y() { return this.x + 1; } set y(v) { this.x = v; } m() { return this.y; } static s() { return this.name; } } var a = new A(1); a.y = 5; return [a.m(), A.s(), typeof A, A.length, Object.keys(A.prototype).length];",
            "6,A,function,1,0",
        ),
        ("class A {} return A();", "throws TypeError"),
        (
            "class A { static name() { return 1; } } return [typeof A.name, Object.getOwnPropertyNames(A)];",
            "function,length,name,prototype",
        ),
        ("class A { static ['prototype']() {} }", "throws TypeError"),
        (
            "class A { static async; static get; static set; static static; get; set; async; static; } return [Object.getOwnPropertyNames(A), Object.keys(new A())];",
            "length,name,prototype,async,get,set,static,get,set,async,static",
        ),
        (
            "class A { 'constructor'() { this.z = 1; } } return new A().z;",
            "1",
        ),
        (
            "class A { ['constructor']() { return 2; } } return [A.prototype.constructor === A, new A().constructor()];",
            "false,2",
        ),
        (
            "class A { static m() {} static get g() { return 1; } n() {} } var d = Object.getOwnPropertyDescriptor(A, 'm'), e = Object.getOwnPropertyDescriptor(A, 'g'), p = Object.getOwnPropertyDescriptor(A, 'prototype'); return [d.writable, d.enumerable, d.configurable, e.enumerable, e.get.name, e.set, p.writable, p.enumerable, p.configurable, 'prototype' in A.m];",
            "true,false,true,false,get g,,false,false,false,false",
        ),
        (
            "class A { m() {} } return new (new A().m)();",
            "throws TypeError",
        ),
        (
            "class A { static m(a, b = 1) {} constructor(a, b) {} } return [A.length, A.m.length];",
            "2,1",
        ),
        (
            "var order = []; class A { static [Symbol.hasInstance](x) { return x === 1; } } return [1 instanceof A, 2 instanceof A];",
            "true,false",
        ),
        (
            "class A { constructor() { this.a = 1; return 5; } } return new A().a;",
            "1",
        ),
        (
            "class A { get a() { return 1; } get a() { return 2; } a() { return 3; } } return new A().a();",
            "3",
        ),
        (
            "class A { a() { return 3; } get a() { return 2; } } return new A().a;",
            "2",
        ),
        (
            "var x = 0; class A { [x++]() { return 'm'; } } return [new A()[0](), x];",
            "m,1",
        ),
        (
            "var a = 1; var b = [a, class { [a = 2]() {} }, a]; return [b[0], b[2]];",
            "1,2",
        ),
        (
            "class A { get [Symbol.toStringTag]() { return 'TT'; } } return String(new A());",
            "[object TT]",
        ),
    ]);
}

#[test]
fn names_and_source_text() {
    assert_runs(&[
        (
            "var C = class {}, D = class X { static n() { return X.name; } }; return [C.name, D.name, D.n(), typeof X, ({ ['a' + 'b']: class {} }).ab.name, ({ k: class { static name = 'z'; } }).k.name, (class {}).name];",
            "C,X,X,undefined,ab,z,",
        ),
        (
            "var k = Symbol('d'); var o = { [k]: class { static n = this.name; } }; return [o[k].name, o[k].n];",
            "[d],[d]",
        ),
        (
            "return (class A { /* c */ x = 1; static  foo ( ) { } }).toString()",
            "class A { /* c */ x = 1; static  foo ( ) { } }",
        ),
        (
            "class A { static  foo ( a ) { return 1 } get  [ 'b' ] ( ) { return 2 } } return [A.foo.toString(), Object.getOwnPropertyDescriptor(A.prototype, 'b').get.toString()];",
            "foo ( a ) { return 1 },get  [ 'b' ] ( ) { return 2 }",
        ),
        (
            "var o = { f: class { static { this.z = this.name; } } }; return o.f.z;",
            "f",
        ),
    ]);
}

#[test]
fn the_name_is_a_constant_inside() {
    assert_runs(&[
        ("class A extends A {}", "throws ReferenceError"),
        ("class A { static [A.name] = 1; }", "throws ReferenceError"),
        ("class A { static x = A.name; } return A.x;", "A"),
        (
            "class A { m() { A = 1; } } new A().m();",
            "throws TypeError",
        ),
        (
            "class A { m() { return A; } } var B = A; A = 1; return new B().m() === B;",
            "true",
        ),
        (
            "switch (1) { case 0: class A {} case 1: return typeof A; }",
            "throws ReferenceError",
        ),
        ("return typeof A; class A {}", "throws ReferenceError"),
        (
            "var c = class A { static x = () => A; }; return c.x() === c;",
            "true",
        ),
        (
            "class A { static a = (() => { try { return A.b; } finally { } })(); static b = 1; } return String(A.a);",
            "undefined",
        ),
    ]);
}

#[test]
fn inheritance() {
    assert_runs(&[
        (
            "class A { m() { return 'A' + this.n; } } class B extends A { constructor() { super(); this.n = 1; } m() { return 'B' + super.m(); } } return new B().m();",
            "BA1",
        ),
        (
            "class A { constructor(...a) { this.a = a; } } class B extends A {} return [new B(1, 2, 3).a, new B() instanceof A];",
            "1,2,3,true",
        ),
        (
            "class A extends null {} return [Object.getPrototypeOf(A.prototype), Object.getPrototypeOf(A) === Function.prototype];",
            ",true",
        ),
        (
            "class A extends null {} return new A();",
            "throws TypeError",
        ),
        ("class A extends 5 {}", "throws TypeError"),
        ("class A extends (() => {}) {}", "throws TypeError"),
        (
            "function F() {} F.prototype = 3; class A extends F {}",
            "throws TypeError",
        ),
        (
            "class A { static m() { return super.toString === Function.prototype.toString; } } return A.m();",
            "true",
        ),
        (
            "function P(x) { this.x = x; } P.prototype.g = function () { return this.x; }; class A extends P { constructor() { super(9); } } class B extends P.bind(null, 7) {} return [new A().g()];",
            "throws TypeError",
        ),
        (
            "let n = 0; class A { constructor() { n++; } } class B extends A { constructor(d) { super(); if (d) new B(d - 1); } } new B(50); return n;",
            "51",
        ),
        (
            "class A { static x = 1; } class B extends A {} B.x = 2; return [A.x, B.x, Object.keys(A)];",
            "1,2,x",
        ),
    ]);
}

#[test]
fn super_calls() {
    assert_runs(&[
        (
            "class A {} class B extends A { constructor() { this.x = 1; super(); } } return new B();",
            "throws ReferenceError",
        ),
        (
            "class A {} class B extends A { constructor() { } } return new B();",
            "throws ReferenceError",
        ),
        (
            "class A {} class B extends A { constructor() { super(); super(); } } return new B();",
            "throws ReferenceError",
        ),
        (
            "class A {} class B extends A { constructor() { return 1; } } return new B();",
            "throws TypeError",
        ),
        (
            "class A {} class B extends A { constructor() { return { z: 1 }; } } return new B().z;",
            "1",
        ),
        (
            "class A {} class B extends A { constructor() { var f = () => super(); f(); this.k = 1; } } return new B().k;",
            "1",
        ),
        (
            "class A { x() { return 1; } } class B extends A { constructor() { var f = () => super.x(); super(); this.r = f(); } } return new B().r;",
            "1",
        ),
        (
            "class A {} class B extends A { constructor() { try { return; } finally { super(); this.q = 2; } } } return new B().q;",
            "2",
        ),
        (
            "class A {} class B extends A { constructor() { super(); try { return 1; } catch (e) { return { caught: 1 }; } } } return new B().caught;",
            "throws TypeError",
        ),
        (
            "class A {} class B extends A { constructor() { super(); for (var x of [1]) { return 1; } } } return new B();",
            "throws TypeError",
        ),
        (
            "class A {} class B extends A { constructor(x) { super(...x, ...x); } } class C { constructor(...a) { this.a = a; } } Object.setPrototypeOf(B, C); return new B([1, 2]).a;",
            "1,2,1,2",
        ),
        (
            "class A { constructor(f) { f(this); } } class B extends A { constructor() { super(o => { this; }); } } return new B();",
            "throws ReferenceError",
        ),
        (
            "var log = []; class P { constructor(...a) { log.push('P' + a); } } class C extends P { f = log.push('field'); constructor() { log.push('before'); super(log.push('arg'), new.target.name); log.push('after'); } } new C(); return log;",
            "before,arg,P2,C,field,after",
        ),
        (
            "class A extends Object { constructor() { return super(); } } return new A() instanceof A;",
            "true",
        ),
        (
            "class A { constructor() { throw new Error('x'); } } class B extends A { constructor() { try { super(); } catch (e) { return { m: e.message }; } } } return new B().m;",
            "x",
        ),
    ]);
}

#[test]
fn super_properties() {
    assert_runs(&[
        (
            "var o = { __proto__: { m() { return 'p' + this.x; } }, x: 1, m() { return 'c' + super.m(); }, get g() { return super.m; } }; return [o.m(), typeof o.g];",
            "cp1,function",
        ),
        (
            "class A { get x() { return this._x; } set x(v) { this._x = v + 1; } } class B extends A { t() { super.x = 5; super.y = 6; return [super.x, this.y, super.y, super['x'], (super.x += 2), super.x++, super.x]; } } return new B().t();",
            "6,6,,6,8,9,11",
        ),
        (
            "class A { m() { delete super.x; } } new A().m();",
            "throws ReferenceError",
        ),
        (
            "class A { m() { return super.nope; } n() { return super.nope(); } } return [new A().m(), new A().n()];",
            "throws TypeError",
        ),
        (
            "var o = { m() { return super.x; } }; Object.setPrototypeOf(o, null); return o.m();",
            "throws TypeError",
        ),
        (
            "class A { static m() { return () => super.name; } } return A.m()();",
            "",
        ),
        (
            "class A { static m() { return super.zz = 5, this.zz; } } return A.m();",
            "5",
        ),
        (
            "class A {} class B extends A { m() { Object.defineProperty(this, 'ro', { value: 1 }); super.ro = 2; } } new B().m();",
            "throws TypeError",
        ),
        (
            "class B { m() { Object.defineProperty(this, 'g', { get() { return 1; } }); super.g = 2; } } new B().m();",
            "throws TypeError",
        ),
        (
            "var o = { m() { super.x = 1; super.x = 2; return Object.keys(this).join(); } }; return [o.m(), o.x];",
            "m,x,2",
        ),
        (
            "var log = []; class A { set v(x) { log.push('set' + x); } get v() { log.push('get'); return 1; } } class B extends A { m() { super[(log.push('key'), 'v')] += (log.push('rhs'), 2); super.v++; super.v ||= 3; super.v &&= 4; } } new B().m(); return log;",
            "key,get,rhs,set3,get,set2,get,get,set4",
        ),
    ]);
}

#[test]
fn new_target() {
    assert_runs(&[
        (
            "class A { constructor() { this.t = new.target.name; } } class B extends A {} return [new A().t, new B().t];",
            "A,B",
        ),
        (
            "class A { constructor() { this.f = () => new.target; } } return new A().f() === A;",
            "true",
        ),
        (
            "function F(a) { return new.target; } return [F() === undefined, new F() instanceof F, new (F.bind(null))() instanceof F];",
            "true,false,false",
        ),
        (
            "class A { constructor() { this.n = new.target === B; } } class B extends A {} return new B().n;",
            "true",
        ),
        (
            "class A { constructor(x = new.target.d) { this.x = x; } static d = 3; } return new A().x;",
            "3",
        ),
        (
            "class A { constructor() { var arguments_ = arguments.length; this.n = arguments_; } } class B extends A { } return new B(1, 2, 3).n;",
            "3",
        ),
    ]);
}

#[test]
fn fields() {
    assert_runs(&[
        (
            "class A { x = 1; y = this.x + 1; ['z' + 1] = 3; 'q r' = 4; 5 = 6; u; } return entries(new A());",
            "5=6,x=1,y=2,z1=3,q r=4,u=undefined",
        ),
        (
            "var log = []; class A { [(log.push('k1'), 'a')] = log.push('v1'); static [(log.push('k2'), 'b')] = log.push('v2'); [(log.push('k3'), 'c')]() {} } new A(); return log;",
            "k1,k2,k3,v2,v1",
        ),
        (
            "class A { static f = () => this; g = () => this; } var a = new A(); return [A.f() === A, a.g() === a];",
            "true,true",
        ),
        ("class A { static ['prototype'] = 1; }", "throws TypeError"),
        (
            "class A { a = 1; constructor(b = this.a) { this.b = b; } } return new A().b;",
            "1",
        ),
        (
            "class A { constructor() { this.log = ['A', this.x]; } x = 'ax'; } class B extends A { x = 'bx'; constructor() { super(); this.log.push('B', this.x); } } return new B().log;",
            "A,ax,B,bx",
        ),
        (
            "var r = []; for (let i = 0; i < 3; i++) { r.push(class { static n = i; m() { return i; } }); } return r.map(c => c.n + new c().m());",
            "0,2,4",
        ),
        (
            "class A { f = 1; static f = 2; ['f' + 1] = this.f; static ['f' + 1] = this.f; } return [new A().f1, A.f1];",
            "1,2",
        ),
        (
            "class A { constructor() { Object.defineProperty(this, 'x', { value: 1 }); } } class B extends A { x = 2; } return new B().x;",
            "throws TypeError",
        ),
        (
            "class A { set x(v) { throw 1; } } class B extends A { x = 2; } return new B().x;",
            "2",
        ),
        (
            "class A { static x = arguments_(); } function arguments_() { return 3; } return A.x;",
            "3",
        ),
        (
            "class A { x = 1
 ['y'] = 2 }",
            "undefined",
        ),
        (
            "class A { x
 y = 2
 static
 z } return [Object.keys(new A()), 'z' in A];",
            "x,y,true",
        ),
        (
            "let f = []; for (const k of ['a', 'b']) { f.push(class { [k] = k; static #s = k; static g() { return this.#s; } }); } return f.map(C => new C()[C.g()]);",
            "a,b",
        ),
        (
            "class A { f = (() => { throw 'init'; })(); } new A();",
            "throws init",
        ),
    ]);
}

#[test]
fn static_blocks() {
    assert_runs(&[
        (
            "var r = []; class A { static a = 1; static { r.push(this === A, this.a); var a = 5; this.b = a; } static c = this.b + 1; } r.push(A.c); return r;",
            "true,1,6",
        ),
        (
            "class A { static x = 1; static y = this.x + super.name.length; } return A.y;",
            "1",
        ),
    ]);
}

#[test]
fn private_members() {
    assert_runs(&[
        (
            "class A { #x = 1; get() { return this.#x; } set(v) { this.#x = v; return this; } static has(o) { return #x in o; } inc() { return [this.#x++, ++this.#x, this.#x += 5]; } } return [new A().set(4).get(), A.has(new A()), A.has({}), new A().inc()];",
            "4,true,false,1,3,8",
        ),
        (
            "class A { #x; static r(o) { return o.#x; } } return A.r({});",
            "throws TypeError",
        ),
        (
            "class A { #m() { return 'm' + this.v; } v = 3; call() { return this.#m(); } name() { return this.#m.name; } same(o) { return this.#m === o.#m; } } return [new A().call(), new A().name(), new A().same(new A())];",
            "m3,#m,true",
        ),
        (
            "class A { #m() {} s() { this.#m = 1; } } new A().s();",
            "throws TypeError",
        ),
        (
            "class A { get #g() { return this.a; } set #g(v) { this.a = v * 2; } t() { this.#g = 4; return this.#g; } } return new A().t();",
            "8",
        ),
        (
            "class A { get #g() { return 1; } t() { this.#g = 4; } } return new A().t();",
            "throws TypeError",
        ),
        (
            "class A { set #g(v) { } t() { return this.#g; } } return new A().t();",
            "throws TypeError",
        ),
        (
            "class A { static #c = 0; static n() { return ++A.#c; } static #p() { return 'p'; } static q() { return this.#p(); } } A.n(); return [A.n(), A.q()];",
            "2,p",
        ),
        (
            "class A { static #p() { return 'p'; } static q() { return this.#p(); } } class B extends A {} return B.q();",
            "throws TypeError",
        ),
        (
            "class A { #a = 1; m(o) { return o?.#a; } n() { return this?.#a; } } return [new A().m(null), new A().n()];",
            ",1",
        ),
        (
            "class Out { #a = 1; mk() { var self = this; return class In { #b = 2; r() { return self.#a + this.#b; } }; } } return new (new Out().mk())().r();",
            "3",
        ),
        (
            "class Out { #a = 1; mk() { return class In { #a = 2; r(o) { return o.#a; } }; } t() { return new (this.mk())().r(this); } } return new Out().t();",
            "throws TypeError",
        ),
        (
            "class A { #x = 1; clone() { var c = Object.assign({}, this), k = Object.getOwnPropertySymbols(this).length, f = Object.freeze(this); this.#x = 2; return [Object.keys(c).length, k, this.#x]; } } return new A().clone();",
            "0,0,2",
        ),
        (
            "class A { static #x = 1; static t(o) { try { return o.#x; } catch (e) { return e.name; } } } return [A.t(A), A.t(1), A.t(null), A.t('a')];",
            "1,TypeError,TypeError,TypeError",
        ),
        (
            "class A { static t(o) { return #x in o; } #x; } return A.t(1);",
            "throws TypeError",
        ),
        (
            "class A { #x = 1; t() { [this.#x] = [5]; ({ a: this.#x = 7 } = {}); return this.#x; } u() { for (this.#x of [1, 2, 3]); return this.#x; } v() { this.#x &&= 0; this.#x ||= 8; this.#x ??= 1; return this.#x; } } return [new A().t(), new A().u(), new A().v()];",
            "7,3,8",
        ),
        (
            "class A { #f = function () { return this; }; t() { return [this.#f() === this, (this.#f)() === this, this.#f?.() === this]; } n() { return this.#f.name; } } return [new A().t(), new A().n()];",
            "true,true,true,#f",
        ),
        (
            "class A { static #a = 1; static b = class { static c = A.#a; }.c; } return A.b;",
            "1",
        ),
        (
            "class A { #p = 1; eq(o) { return #p in o && 'q' in o; } q = 1; } return new A().eq(new A());",
            "true",
        ),
        (
            "class A { static #m() { return 1; } static t() { return A.#m() + (() => this.#m())(); } } return A.t();",
            "2",
        ),
        (
            "class A { #a; #b; constructor() { ({ x: this.#a, ...this.#b } = { x: 1, y: 2 }); } s() { return this.#a + this.#b.y; } } return new A().s();",
            "3",
        ),
    ]);
}

#[test]
fn returned_objects_get_private_fields_too() {
    assert_runs(&[
        (
            "class A { constructor() { return Object.create(null); } } class B extends A { #x = 1; static g(o) { return o.#x; } } return B.g(new B());",
            "1",
        ),
        (
            "var o = {}; class A { constructor() { return o; } } class B extends A { #x = 1; } new B(); new B();",
            "throws TypeError",
        ),
    ]);
}

#[test]
fn builtin_classes_can_be_extended() {
    assert_runs(&[
        (
            "class E extends Error { constructor(m) { super(m); this.name = 'E'; } } var e = new E('hi'); return [e instanceof E, e instanceof Error, e.message, String(e), Object.prototype.toString.call(e)];",
            "true,true,hi,E: hi,[object Error]",
        ),
        (
            "class L extends Array { sum() { return this.reduce((a, b) => a + b, 0); } } var l = new L(1, 2, 3); l.push(4); return [l.length, l.sum(), l instanceof L, Array.isArray(l), l.map(x => x * 2) instanceof L, l.map(x => x * 2).sum(), L.from([1, 2]).sum(), L.of(7).sum()];",
            "4,10,true,true,true,20,3,7",
        ),
        (
            "class N extends Number { d() { return this * 2; } } class S extends String {} class B extends Boolean {} class O extends Object { constructor(a) { super(a); } } return [new N(4).d(), new S('abc').length, new B(true).valueOf(), new O(1) instanceof O, typeof new O(1).valueOf()];",
            "8,3,true,true,object",
        ),
        (
            "class S { static [Symbol.species] = null; } class L extends Array { static get [Symbol.species]() { return Array; } } var l = new L(1, 2); return l.map(x => x) instanceof L;",
            "false",
        ),
    ]);
}

#[test]
fn classes_in_sloppy_code_are_strict() {
    assert_runs(&[
        (
            "class A { [(missing = 1, 'a')]() {} }",
            "throws ReferenceError",
        ),
        (
            "class A extends (frozen.a = 2, Object) {}",
            "throws TypeError",
        ),
        (
            "frozen.a = 2; missing = 1; class A {} frozen.a = 3; delete frozen.a; return missing;",
            "1",
        ),
        ("class A { [delete frozen.a]() {} }", "throws TypeError"),
        (
            "class A { static [frozen['a'] = 1] = 1 }",
            "throws TypeError",
        ),
        (
            "return (function f() { class A extends (f = 1, Object) {} })();",
            "throws TypeError",
        ),
        (
            "return (function () { return class { [this === undefined ? 'u' : 'g']() {} }; })().prototype.g !== undefined;",
            "true",
        ),
    ]);
}

#[test]
fn errors_explain_the_problem() {
    let mut runtime = Runtime::new();
    for (source, expected) in [
        ("class A {} A()", "the class `A` needs `new`"),
        (
            "class B extends Object { constructor() { this.x } } new B",
            "call `super()` before using `this`",
        ),
        (
            "class C extends Object { constructor() {} } new C",
            "the constructor has to call `super()`",
        ),
        (
            "class D { #x; static t(o) { o.#x } } D.t({})",
            "an object has no `#x`",
        ),
        ("(class extends 5 {})", "a class cannot extend 5"),
    ] {
        let err = runtime.eval(source).unwrap_err();
        assert_eq!(err.message, expected, "{source}");
    }
}

#[test]
fn stack_traces_show_constructors() {
    let mut runtime = Runtime::new();
    let source = "class A { constructor() { throw new Error('a') } }\nclass B extends A {}\nnew B";
    let err = runtime.eval(source).unwrap_err();
    let stack = err.stack.unwrap();
    assert!(stack.contains("at new A ("), "{stack}");
    assert!(stack.contains("at new B ("), "{stack}");
}

#[test]
fn classes_are_visible_to_later_scripts() {
    let mut runtime = Runtime::new();
    runtime.eval("class A { static x = 1 }").unwrap();
    assert_eq!(runtime.eval("A.x"), Ok(Value::Number(1.0)));
    assert_eq!(runtime.eval("this.A"), Ok(Value::Undefined));
    let err = runtime.eval("class A {}").unwrap_err();
    assert_eq!(err.kind, ErrorKind::SyntaxError);
}

#[test]
fn constructors_do_not_use_the_native_stack() {
    let mut runtime = Runtime::new();
    let source = "
        class A { constructor(n) { this.n = n && new.target.make(n - 1).n + 1 } }
        class B extends A { x = 1; static make(n) { return new B(n) } }
        B.make(1000).n";
    assert_eq!(runtime.eval(source), Ok(Value::Number(1000.0)));
}

#[test]
fn infinite_construction_is_an_error() {
    let mut runtime = Runtime::new();
    // Each level allocates an object, so this would scan the whole stack every time.
    runtime.set_gc_stress(None);
    for source in [
        "class C { constructor() { new C } } new C",
        "class D { d = new D } new D",
        "class E extends Array { constructor() { super(); new E } } new E",
    ] {
        let err = runtime.eval(source).unwrap_err();
        assert_eq!(err.kind, ErrorKind::RangeError, "{source}");
    }
}
