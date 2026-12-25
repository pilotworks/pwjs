use pwjs_syntax::ast::{ExprKind, FunctionBody, StmtKind};
use pwjs_syntax::scope::{analyze_module, analyze_scopes};
use pwjs_syntax::{Arena, LexErrorKind, ParseErrorKind, TokenKind, parse_module, parse_script};

use ParseErrorKind::*;

#[track_caller]
fn parse(source: &str) -> String {
    let arena = Arena::new();
    match parse_script(&arena, source) {
        Ok(program) => program.to_string(),
        Err(err) => panic!("{source:?}: {err:?}"),
    }
}

/// Checks each source against its printed tree, one statement per line.
#[track_caller]
fn assert_trees(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(parse(source), *expected, "{source:?}");
    }
}

/// Parses `source`, which must fail, and returns the error kind and the text it
/// points at.
#[track_caller]
fn error(source: &str) -> (ParseErrorKind, &str) {
    let arena = Arena::new();
    match parse_script(&arena, source) {
        Ok(program) => panic!("{source:?} parsed as {program}"),
        Err(err) => (
            err.kind,
            &source[err.span.start as usize..err.span.end as usize],
        ),
    }
}

#[track_caller]
fn assert_errors(expected: ParseErrorKind, sources: &[&str]) {
    for source in sources {
        assert_eq!(error(source).0, expected, "{source:?}");
    }
}

#[track_caller]
fn assert_unexpected(cases: &[(&str, &str)]) {
    for (source, token) in cases {
        let (kind, text) = error(source);
        assert!(
            matches!(kind, UnexpectedToken { .. }),
            "{source:?}: {kind:?}"
        );
        assert_eq!(text, *token, "{source:?}");
    }
}

#[test]
fn literals() {
    assert_trees(&[
        ("", ""),
        ("1.5; 0x10; 1e300", "1.5\n16\n1e300"),
        (
            "null; true; false; undefined",
            "null\ntrue\nfalse\nundefined",
        ),
        (r#"'a"\n\uD83D'"#, r#""a\"\n\u{d83d}""#),
        ("010", "8"),
    ]);
}

#[test]
fn operator_precedence() {
    assert_trees(&[
        ("a + b * c - d", "(- (+ a (* b c)) d)"),
        ("(a + b) * c", "(* (+ a b) c)"),
        (
            "a || b && c | d ^ e & f == g < h << i + j * k",
            "(|| a (&& b (| c (^ d (& e (== f (< g (<< h (+ i (* j k))))))))))",
        ),
        (
            "a * b + c << d < e == f & g ^ h | i && j || k",
            "(|| (&& (| (^ (& (== (< (<< (+ (* a b) c) d) e) f) g) h) i) j) k)",
        ),
        ("a - b - c", "(- (- a b) c)"),
        ("a % b / c", "(/ (% a b) c)"),
        ("a >>> b >> c", "(>> (>>> a b) c)"),
        ("a !== b === c != d", "(!= (=== (!== a b) c) d)"),
        ("a in b instanceof c >= d", "(>= (instanceof (in a b) c) d)"),
        ("a ** b ** c * d", "(* (** a (** b c)) d)"),
        ("2 ** -1", "(** 2 (- 1))"),
        ("(-1) ** 2", "(** (- 1) 2)"),
        ("-(1 ** 2)", "(- (** 1 2))"),
    ]);
}

#[test]
fn unary_and_update() {
    assert_trees(&[
        ("typeof void !~+-a", "(typeof (void (! (~ (+ (- a))))))"),
        ("delete a", "(delete a)"),
        ("- -a", "(- (- a))"),
        ("a++ + ++b", "(+ (_++ a) (++_ b))"),
        ("-a--", "(- (_-- a))"),
        ("++(a)", "(++_ a)"),
        ("++a ** 2", "(** (++_ a) 2)"),
    ]);
    assert_errors(
        UnaryBeforeExponent,
        &["-1 ** 2", "typeof a ** b", "- -a ** b", "delete (a) ** b"],
    );
}

#[test]
fn assignment_conditional_and_sequence() {
    assert_trees(&[
        ("a = b = c", "(= a (= b c))"),
        ("(a) = 1", "(= a 1)"),
        (
            "a += b, c >>>= d, e **= f",
            "(, (+= a b) (>>>= c d) (**= e f))",
        ),
        ("a ? b : c ? d : e", "(? a b (? c d e))"),
        ("a ? b = 1 : c = 2", "(? a (= b 1) (= c 2))"),
        ("a || b ? c : d", "(? (|| a b) c d)"),
    ]);
    assert_errors(
        InvalidAssignmentTarget,
        &["1 = 2", "a + b = c", "a++ = 1", "(a, b) = 1", "++1"],
    );
}

#[test]
fn calls() {
    assert_trees(&[
        ("f()", "(call f)"),
        ("f(a, b,)(c)", "(call (call f a b) c)"),
        ("f((a, b))", "(call f (, a b))"),
        ("f\n(a)", "(call f a)"),
        ("-f()", "(- (call f))"),
        ("(function () {})()", "(call (function _ () { }))"),
    ]);
    assert_unexpected(&[("f(,)", ","), ("f(a b)", "b"), ("f(a", "")]);
}

#[test]
fn property_access() {
    assert_trees(&[
        ("a.b.c", "(. (. a b) c)"),
        ("a[b, c].d", "(. ([] a (, b c)) d)"),
        (r"a.if.\u0069f.let", "(. (. (. a if) if) let)"),
        ("a\n.b\n[c]", "([] (. a b) c)"),
        ("a.b(c).d(e)", "(call (. (call (. a b) c) d) e)"),
        ("1..a + 1.5.b", "(+ (. 1 a) (. 1.5 b))"),
        ("a.b = c[d] = e", "(= (. a b) (= ([] c d) e))"),
        ("(a.b) += 1", "(+= (. a b) 1)"),
        ("a.b++ - --c[d]", "(- (_++ (. a b)) (--_ ([] c d)))"),
        (
            "'use strict'; delete a.b",
            "\"use strict\"\n(delete (. a b))",
        ),
        ("for (a[b in c];;) ;", "(for ([] a (in b c)) _ _ (empty))"),
        ("this.a", "(. this a)"),
    ]);
    assert_unexpected(&[
        ("a.", ""),
        ("a.1", ".1"),
        ("a.'b'", "'b'"),
        ("a[]", "]"),
        ("a[b", ""),
    ]);
    assert_errors(
        InvalidAssignmentTarget,
        &["this = 1", "new A = 1", "({}) = 1"],
    );
    assert_unexpected(&[("if (a) let[b] = c", "let")]);
}

#[test]
fn arrays() {
    assert_trees(&[
        ("[]", "(array)"),
        ("[a, b + c, [d],]", "(array a (+ b c) (array d))"),
        ("[,]", "(array _)"),
        ("[, a,, b,,]", "(array _ a _ b _)"),
        ("[a][0]", "([] (array a) 0)"),
    ]);
    assert_unexpected(&[("[a b]", "b"), ("[a", ""), ("a[]", "]")]);
    assert_errors(
        InvalidAssignmentTarget,
        &["[(a = 1)] = b", "[([a])] = b", "([a]) = b"],
    );
}

#[test]
fn templates() {
    assert_trees(&[
        ("`a${b}c`", r#"(template "a" b "c")"#),
        ("``", r#"(template "")"#),
        ("`${`${a}`}`", r#"(template "" (template "" a "") "")"#),
        ("a.b`c${d}`", r#"(call (. a b) (strings "c" "") d)"#),
        (r"a`\u`", "(call a (strings _))"),
        ("new a`b`(c)", r#"(new (call a (strings "b")) c)"#),
        ("`${{a: {}}}`", r#"(template "" (object (a (object))) "")"#),
    ]);
    assert_errors(Lex(LexErrorKind::InvalidEscape), &[r"`\u`", r"`a${b}\x`"]);
    assert_errors(Lex(LexErrorKind::UnterminatedTemplate), &["`a${b}"]);
}

#[test]
fn old_web_features() {
    assert_trees(&[
        ("with (a) b", "(with a b)"),
        (
            "if (a) function f() {}",
            "(if a (block (function f () { })))",
        ),
        ("a: function f() {}", "(label a (function f () { }))"),
        ("<!-- b\na\n --> c", "a"),
        ("f() = 1", "(= (call f) 1)"),
        ("for (var a = 1 in b);", "(for-in (var (a 1)) b (empty))"),
    ]);
    assert_errors(WithInStrictMode, &["'use strict'; with (a) b"]);
    assert_errors(
        InvalidAssignmentTarget,
        &[
            "'use strict'; f() = 1",
            "f() &&= 1",
            "a`b` = 1",
            "f?.() = 1",
        ],
    );
    assert_errors(
        FunctionInStatementPosition,
        &["while (a) b: function f() {}", "if (a) b: function f() {}"],
    );
}

#[test]
fn generators_and_async_functions() {
    assert_trees(&[
        (
            "function* f() { yield; yield a, yield* b }",
            "(*function f () { (yield) (, (yield a) (yield* b)) })",
        ),
        (
            "async function f() { await a }",
            "(async function f () { (await a) })",
        ),
        ("async a => await a", "(async => (a) (await a))"),
        ("async (a, b = 1) => {}", "(async => (a (= b 1)) { })"),
        ("async(a, b)", "(call async a b)"),
        (
            "async(async(async(a)))",
            "(call async (call async (call async a)))",
        ),
        (
            "({ *a() {}, async b() {}, async *c() {} })",
            "(object (a (*method () { })) (b (async method () { })) (c (async *method () { })))",
        ),
        (
            "async () => { for await (a of b); }",
            "(async => () { (for-await-of a b (empty)) })",
        ),
        ("var yield, await", "(var (yield) (await))"),
        (
            "async () => { await a / b }",
            "(async => () { (/ (await a) b) })",
        ),
    ]);
    assert_errors(
        ReservedInFlow,
        &["function* f() { var yield }", "async () => { var await }"],
    );
    assert_errors(
        SuspendInParams,
        &[
            "function* f(a = yield) {}",
            "async function f(a = await 1) {}",
            "async (await) => 1",
        ],
    );
    assert_errors(ForAwaitOutsideAsync, &["for await (a of b);"]);
    assert_errors(
        FunctionInStatementPosition,
        &["if (a) function* f() {}", "while (a) async function f() {}"],
    );
}

#[test]
fn regular_expressions() {
    assert_trees(&[
        ("/a/g", "/a/g"),
        ("a = /=/", "(= a /=/)"),
        ("a / b / c", "(/ (/ a b) c)"),
        ("/[/]\\//u.test(a)", "(call (. /[/]\\//u test) a)"),
    ]);
    assert_errors(
        InvalidRegExp,
        &["/(/", "/a**/", "/\\u{1/u", "/(?<a>.)(?<a>.)/"],
    );
    assert_errors(
        Lex(LexErrorKind::InvalidRegExpFlags),
        &["/a/gg", "/a/x", "/a/uv"],
    );
}

#[test]
fn optional_chains() {
    assert_trees(&[
        ("a?.b", "(chain (?. a b))"),
        ("a?.[b].c(d)", "(chain (call (. (?[] a b) c) d))"),
        ("a?.(b)", "(chain (?.call a b))"),
        ("a.b?.()?.c", "(chain (?. (?.call (. a b)) c))"),
        ("(a?.b).c", "(. (chain (?. a b)) c)"),
        ("a?.if", "(chain (?. a if))"),
        ("a?.b ? c : d", "(? (chain (?. a b)) c d)"),
        ("delete a?.b", "(delete (chain (?. a b)))"),
    ]);
    assert_errors(
        InvalidAssignmentTarget,
        &["a?.b = 1", "a?.b++", "for (a?.b in c) ;"],
    );
    assert_unexpected(&[
        ("new a?.b()", "?."),
        ("a?.", ""),
        ("a?.b`c`", "`c`"),
        ("a?.`c`", "`c`"),
    ]);
}

#[test]
fn nullish_and_logical_assignment() {
    assert_trees(&[
        ("a ?? b ?? c", "(?? (?? a b) c)"),
        ("a ?? (b || c)", "(?? a (|| b c))"),
        ("a ?? b | c", "(?? a (| b c))"),
        ("a ?? b ? c : d", "(? (?? a b) c d)"),
        ("a ||= b &&= c ??= d", "(||= a (&&= b (??= c d)))"),
        ("a.b ??= c", "(??= (. a b) c)"),
    ]);
    assert_errors(
        MixedNullish,
        &["a ?? b || c", "a || b ?? c", "a ?? b && c", "a && b ?? c"],
    );
    assert_errors(InvalidAssignmentTarget, &["1 ||= 2", "(a, b) ??= c"]);
    assert_errors(EvalOrArgumentsInStrictMode, &["'use strict'; eval ??= 1"]);
}

#[test]
fn for_in_loops() {
    assert_trees(&[
        ("for (var a in b) c", "(for-in (var (a)) b c)"),
        (
            "for (let a in b, c) ;",
            "(for-in (let (a)) (, b c) (empty))",
        ),
        ("for (const a in b) ;", "(for-in (const (a)) b (empty))"),
        ("for (a in b in c) ;", "(for-in a (in b c) (empty))"),
        ("for (a.b in c) ;", "(for-in (. a b) c (empty))"),
        ("for ((a) in b) ;", "(for-in a b (empty))"),
        ("for (let in b) ;", "(for-in let b (empty))"),
        (
            "a: for (b in c) continue a",
            "(label a (for-in b c (continue a)))",
        ),
    ]);
    assert_errors(
        InvalidForInDeclaration,
        &["for (let a, b in c) ;", "for (let a = 1 in b) ;"],
    );
    assert_errors(
        InvalidAssignmentTarget,
        &["for (1 in a) ;", "for (a + b in c) ;"],
    );
}

#[test]
fn throw_and_try() {
    assert_trees(&[
        ("throw a, b", "(throw (, a b))"),
        ("try { a } catch (e) { b }", "(try (block a) (catch e b))"),
        (
            "try {} catch {} finally { a }",
            "(try (block) (catch _) (finally (block a)))",
        ),
        ("try {} finally {} a", "(try (block) (finally (block)))\na"),
    ]);
    assert_errors(NewlineAfterThrow, &["throw\na"]);
    assert_unexpected(&[
        ("throw", ""),
        ("try {}", ""),
        ("try a; catch {}", "a"),
        ("try {} catch () {}", ")"),
        ("try {} catch (a, b) {}", ","),
        ("try {} finally {} catch {}", "catch"),
        ("catch {}", "catch"),
    ]);
    assert_errors(
        EvalOrArgumentsInStrictMode,
        &["'use strict'; try {} catch (eval) {}"],
    );
}

#[test]
fn binding_patterns() {
    assert_trees(&[
        (
            "let [a, , b = 1, ...c] = d",
            "(let ([a _ (= b 1) (... c)] d))",
        ),
        (
            "var { a, b: c, d = 1, 'e': f = 2, [g]: h, ...i } = j",
            "(var ({(a a) (b c) (d (= d 1)) (\"e\" (= f 2)) ([g] h) (... i)} j))",
        ),
        ("const [{ a: [b] }] = c", "(const ([{(a [b])}] c))"),
        ("let {} = a, [] = b", "(let ({} a) ([] b))"),
        ("let [...[a, b]] = c", "(let ([(... [a b])] c))"),
        ("try {} catch ({ a }) {}", "(try (block) (catch {(a a)}))"),
        (
            "for (const [a, b] of c) ;",
            "(for-of (const ([a b])) c (empty))",
        ),
        (
            "for (var { a } in b) ;",
            "(for-in (var ({(a a)})) b (empty))",
        ),
    ]);
    assert_errors(
        MissingInitializer,
        &["let [a]", "var { a }", "for (let [a];;) ;"],
    );
    assert_errors(
        RestNotLast,
        &[
            "let [...a, b] = c",
            "let [...a,] = c",
            "let [...a = 1] = b",
            "let { ...a, b } = c",
        ],
    );
    assert_errors(LetInLexicalDeclaration, &["let [let] = a"]);
    assert_unexpected(&[
        ("let [a.b] = c", "."),
        ("let { a: b.c } = d", "."),
        ("let { ...{ a } } = b", "{"),
        ("let { if } = a", "}"),
    ]);
}

#[test]
fn assignment_patterns() {
    assert_trees(&[
        ("[a, b.c, d[0] = 1] = e", "(= [a (. b c) (= ([] d 0) 1)] e)"),
        (
            "({ a, b: c.d, e = 1, ...f.g } = h)",
            "(= {(a a) (b (. c d)) (e (= e 1)) (... (. f g))} h)",
        ),
        ("[a, [b], { c }] = d", "(= [a [b] {(c c)}] d)"),
        ("[(a), (b.c)] = d", "(= [a (. b c)] d)"),
        ("[a] = [b] = c", "(= [a] (= [b] c))"),
        ("[[a] = b] = c", "(= [(= [a] b)] c)"),
        (
            "({ __proto__: a, '__proto__': b } = c)",
            "(= {(__proto__ a) (\"__proto__\" b)} c)",
        ),
        ("for ([a, b] of c) ;", "(for-of [a b] c (empty))"),
        ("for ({ a = 1 } of b) ;", "(for-of {(a (= a 1))} b (empty))"),
    ]);
    assert_errors(
        InvalidPattern,
        &[
            "[a + b] = c",
            "[f()] = a",
            "({ a() {} } = b)",
            "({ get a() {} } = b)",
            "({ ...[a] } = b)",
        ],
    );
    assert_errors(
        RestNotLast,
        &["[...a, b] = c", "[...a,] = c", "({ ...a, } = b)"],
    );
    assert_errors(
        InvalidAssignmentTarget,
        &["([a]) = b", "({ a }) = b", "[a] += b", "[a]++"],
    );
    assert_errors(
        EvalOrArgumentsInStrictMode,
        &[
            "'use strict'; [eval] = a",
            "'use strict'; ({ eval = 1 } = a)",
        ],
    );
    // Only a pattern may have these.
    assert_errors(DuplicatePrototype, &["({ __proto__: a, __proto__: b })"]);
    for source in [
        "({ a = 1 })",
        "f({ a = 1 })",
        "[{ a = 1 }].b",
        "({ a = 1 }) => {} + {b = 1}",
        "({ a = 1 }), b",
        "for ({ a = 1 };;) ;",
        "a ? { b = 1 } : c",
        "[...{ a = 1 }]",
        "({ a: { b = 1 } })",
    ] {
        assert!(
            matches!(error(source).0, UnexpectedToken { .. }),
            "{source}"
        );
    }
}

#[test]
fn parameters() {
    assert_trees(&[
        (
            "function f(a = 1, { b }, [c] = d, ...e) {}",
            "(function f ((= a 1) {(b b)} (= [c] d) (... e)) { })",
        ),
        (
            "(a = 1, { b, c = 2 }, [d], ...e) => a",
            "(=> ((= a 1) {(b b) (c (= c 2))} [d] (... e)) a)",
        ),
        ("({ a }) => a", "(=> ({(a a)}) a)"),
        ("([a] = b) => a", "(=> ((= [a] b)) a)"),
        ("(...[a]) => a", "(=> ((... [a])) a)"),
        (
            "({ a(b = 1) {}, set c([d]) {} })",
            "(object (a (method ((= b 1)) { })) (set c (method ([d]) { })))",
        ),
    ]);
    assert_errors(
        DuplicateParameter,
        &[
            "(a, [a]) => b",
            "function f(a, a = 1) {}",
            "function f([a, a]) {}",
        ],
    );
    assert_errors(
        RestNotLast,
        &["(...a, b) => c", "function f(...a,) {}", "(...a,) => b"],
    );
    assert_errors(
        InvalidPattern,
        &[
            "(a.b) => c",
            "([a.b]) => c",
            "([(a)]) => b",
            "((a)) => b",
            "(a, (b)) => c",
            "([(a)] = b) => c",
            "([a.b] = c) => d",
            "(a + b) => c",
        ],
    );
    assert_errors(
        UseStrictWithComplexParams,
        &[
            "function f(a = 1) { 'use strict' }",
            "(...a) => { 'use strict' }",
        ],
    );
    assert_errors(AccessorParameters, &["({ set a(...b) {} })"]);
    assert_unexpected(&[("(...a)", ""), ("(a, ...b) + 1", "+")]);
}

#[test]
fn spread() {
    assert_trees(&[
        ("[a, ...b, ...c]", "(array a (... b) (... c))"),
        ("f(a, ...b,)", "(call f a (... b))"),
        ("new A(...b)", "(new A (... b))"),
        ("({ a, ...b, c })", "(object (a a) (... b) (c c))"),
    ]);
    assert_unexpected(&[("...a", "..."), ("[...]", "]"), ("f(...)", ")")]);
}

#[test]
fn for_of_loops() {
    assert_trees(&[
        ("for (let a of b) c", "(for-of (let (a)) b c)"),
        ("for (a.b of c) ;", "(for-of (. a b) c (empty))"),
        ("for (let of of of) ;", "(for-of (let (of)) of (empty))"),
        ("for (var of of a) ;", "(for-of (var (of)) a (empty))"),
    ]);
    assert_unexpected(&[("for (let a of b, c) ;", ","), ("for (let of a) ;", "a")]);
    assert_errors(InvalidForInDeclaration, &["for (let a = 1 of b) ;"]);
}

#[test]
fn new_expressions() {
    assert_trees(&[
        ("new A", "(new A)"),
        ("new A(b, c)", "(new A b c)"),
        ("new A.B(c).d", "(. (new (. A B) c) d)"),
        ("new A()()", "(call (new A))"),
        ("new new A(b)(c)", "(new (new A b) c)"),
        ("new new A", "(new (new A))"),
        ("new A[b]", "(new ([] A b))"),
        ("new (a())()", "(new (call a))"),
        ("new (a().b)", "(new (. (call a) b))"),
        ("new function () {}", "(new (function _ () { }))"),
        ("-new A", "(- (new A))"),
    ]);
    assert_unexpected(&[("new", ""), ("new +a", "+"), ("new () => a", "=>")]);
}

#[test]
fn object_literals() {
    assert_trees(&[
        ("({})", "(object)"),
        (
            "({a: 1, b, 'c d': 2, 3: 4, [e + f]: 5,})",
            "(object (a 1) (b b) (\"c d\" 2) (3 4) ([(+ e f)] 5))",
        ),
        (
            "({if: 1, get: 2, set, async})",
            "(object (if 1) (get 2) (set set) (async async))",
        ),
        (
            "({a(b) { return b }, get() {}})",
            "(object (a (method (b) { (return b) })) (get (method () { })))",
        ),
        (
            "({get a() {}, set 'b'(c) {}, get [d]() {}, get if() {}})",
            "(object (get a (method () { })) (set \"b\" (method (c) { })) \
             (get [d] (method () { })) (get if (method () { })))",
        ),
        (
            "({__proto__: a, ['__proto__']: b, __proto__() {}})",
            "(object (proto __proto__ a) ([\"__proto__\"] b) (__proto__ (method () { })))",
        ),
        (
            "a = {b: {c: 1}}.b",
            "(= a (. (object (b (object (c 1)))) b))",
        ),
        ("() => ({})", "(=> () (object))"),
    ]);
    assert_unexpected(&[
        ("({a b})", "b"),
        ("({if})", "}"),
        ("({'a'})", "}"),
        ("({1})", "}"),
        ("({,})", ","),
        ("({a: 1", ""),
        ("({get a: 1})", ":"),
    ]);
    assert_errors(DuplicatePrototype, &["({__proto__: 1, '__proto__': 2})"]);
    assert_errors(
        AccessorParameters,
        &["({get a(b) {}})", "({set a() {}})", "({set a(b, c) {}})"],
    );
    assert_errors(DuplicateParameter, &["({a(b, b) {}})"]);
    assert_errors(ReservedInStrictMode, &["'use strict'; ({static})"]);
    assert_errors(LegacyOctalInStrictMode, &["'use strict'; ({010: 1})"]);
    assert_eq!(parse("'use strict'; ({static: 1})").lines().count(), 2);
}

#[test]
fn declarations() {
    assert_trees(&[
        ("var a, b = 1", "(var (a) (b 1))"),
        (
            "let a; const b = 1, c = 2",
            "(let (a))\n(const (b 1) (c 2))",
        ),
        ("var let = 1", "(var (let 1))"),
        ("let\na", "(let (a))"),
        (
            "let async, of, await, yield",
            "(let (async) (of) (await) (yield))",
        ),
        (r"var \u0061b", "(var (ab))"),
    ]);
    assert_errors(
        MissingInitializer,
        &["const a", "const a = 1, b", "for (const a;;);"],
    );
    assert_errors(
        LetInLexicalDeclaration,
        &["let let", "const let = 1", "let\nlet = 1"],
    );
    assert_unexpected(&[
        ("var", ""),
        ("var if", "if"),
        ("let a b", "b"),
        ("var a,", ""),
    ]);
}

#[test]
fn let_as_an_identifier() {
    assert_trees(&[
        ("let", "let"),
        ("let = 1", "(= let 1)"),
        ("let(a)", "(call let a)"),
        ("let in a", "(in let a)"),
        // No declaration is allowed here, so this is `let; a`.
        ("if (x) let\na", "(if x let)\na"),
    ]);
    assert_unexpected(&[("if (x) let a", "a"), ("while (x) const a = 1", "const")]);
    // An escaped `let` is never the keyword.
    assert_unexpected(&[(r"l\u0065t a", "a")]);
}

#[test]
fn control_flow() {
    assert_trees(&[
        (";{}{a;b}", "(empty)\n(block)\n(block a b)"),
        ("if (a) b; else if (c) d; else e", "(if a b (if c d e))"),
        ("if (a) if (b) c; else d", "(if a (if b c d))"),
        ("while (a) b", "(while a b)"),
        ("do a; while (b) c", "(do a b)\nc"),
        ("for (;;) ;", "(for _ _ _ (empty))"),
        (
            "for (let i = 0, n = 9; i < n; i++) f(i)",
            "(for (let (i 0) (n 9)) (< i n) (_++ i) (call f i))",
        ),
        ("for (var i;;) ;", "(for (var (i)) _ _ (empty))"),
        ("for (a, b;;) ;", "(for (, a b) _ _ (empty))"),
        ("debugger", "(debugger)"),
        (
            "switch (a) { case 1: case 2: b; break; default: c }",
            "(switch a (case 1) (case 2 b (break)) (default c))",
        ),
        ("switch (a) {}", "(switch a)"),
    ]);
    assert_errors(DuplicateDefault, &["switch (a) { default: default: }"]);
    assert_unexpected(&[
        ("if (a)", ""),
        ("if a", "a"),
        ("else", "else"),
        ("{ a", ""),
        ("}", "}"),
        ("switch (a) { b }", "b"),
        ("for (a) ;", ")"),
        ("do a while (b)", "while"),
        ("for (a\nb\nc) ;", "b"),
    ]);
}

#[test]
fn in_operator_inside_for_heads() {
    assert_trees(&[
        (
            "for (var a = (b in c);;) ;",
            "(for (var (a (in b c))) _ _ (empty))",
        ),
        ("for (f(b in c);;) ;", "(for (call f (in b c)) _ _ (empty))"),
        (
            "for (a ? b in c : d;;) ;",
            "(for (? a (in b c) d) _ _ (empty))",
        ),
        ("for (; a in b;) c in d", "(for _ (in a b) _ (in c d))"),
        (
            "for (var f = () => { a in b };;) ;",
            "(for (var (f (=> () { (in a b) }))) _ _ (empty))",
        ),
    ]);
    // The body of a concise arrow is still part of the head, which makes this a `for...in`
    // with an initializer.
    assert_errors(InvalidForInDeclaration, &["for (let f = () => a in b;;) ;"]);
}

#[test]
fn labels_and_jumps() {
    assert_trees(&[
        (
            "a: b: while (c) { continue a; break b }",
            "(label a b (while c (block (continue a) (break b))))",
        ),
        ("a: { break a }", "(label a (block (break a)))"),
        ("a: ; a: ;", "(label a (empty))\n(label a (empty))"),
        ("while (a) { break\nb }", "(while a (block (break) b))"),
        ("yield: await: ;", "(label yield await (empty))"),
    ]);
    assert_errors(DuplicateLabel, &["a: a: ;", "a: { a: ; }"]);
    assert_errors(
        UndefinedLabel,
        &[
            "break a",
            "a: ; while (b) break a",
            "a: while (b) { () => { break a } }",
        ],
    );
    assert_errors(ContinueLabelNotLoop, &["a: { while (b) continue a }"]);
    assert_errors(
        BreakOutsideLoopOrSwitch,
        &["break", "while (a) { () => { break } }", "a: { break }"],
    );
    assert_errors(
        ContinueOutsideLoop,
        &["continue", "switch (a) { case b: continue }"],
    );
    assert_unexpected(&[("(a): b", ":"), ("a + b: c", ":")]);
}

#[test]
fn functions() {
    assert_trees(&[
        (
            "function f(a, b,) { return a + b }",
            "(function f (a b) { (return (+ a b)) })",
        ),
        (
            "f = function g() { return }",
            "(= f (function g () { (return) }))",
        ),
        (
            "function f() { return\na }",
            "(function f () { (return) a })",
        ),
        ("function f(a, a) {}", "(function f (a a) { })"),
        ("{ function f() {} }", "(block (function f () { }))"),
    ]);
    assert_errors(ReturnOutsideFunction, &["return", "{ return 1 }"]);
    assert_errors(FunctionInStatementPosition, &["while (a) function f() {}"]);
    assert_unexpected(&[
        ("function () {}", "("),
        ("function f(,) {}", ","),
        ("function f(a b) {}", "b"),
        ("function f() {", ""),
        ("function f() {}()", ""),
    ]);
}

#[test]
fn arrow_functions() {
    assert_trees(&[
        ("a => b", "(=> (a) b)"),
        ("() => {}", "(=> () { })"),
        ("(a) => a", "(=> (a) a)"),
        ("(a, b,) => { return a }", "(=> (a b) { (return a) })"),
        ("a => b => a + b", "(=> (a) (=> (b) (+ a b)))"),
        ("f = a => b, c", "(, (= f (=> (a) b)) c)"),
        ("a ? b => c : d => e", "(? a (=> (b) c) (=> (d) e))"),
        ("(a => b)(c)", "(call (=> (a) b) c)"),
    ]);
    assert_errors(DuplicateParameter, &["(a, a) => b"]);
    assert_unexpected(&[
        ("()", ""),
        ("(a,)", ""),
        ("(a, b,) + 1", "+"),
        ("a || b => c", "=>"),
        ("a || () => c", "=>"),
        ("a\n=> b", "=>"),
        ("a => {} || b", "||"),
        ("a => {}()", "("),
    ]);
}

#[test]
fn automatic_semicolon_insertion() {
    assert_trees(&[
        ("a\nb", "a\nb"),
        ("a\n++b", "a\n(++_ b)"),
        ("a\n+b", "(+ a b)"),
        ("a = b\n(c)", "(= a (call b c))"),
        ("{ a }", "(block a)"),
        ("a /*\n*/ b", "a\nb"),
        ("var a\nvar b", "(var (a))\n(var (b))"),
    ]);
    assert_unexpected(&[("a b", "b"), ("a ++ b", "b"), ("{ a b }", "b")]);
}

#[test]
fn escaped_keywords_are_not_identifiers() {
    assert_unexpected(&[
        (r"\u0069f (a) b", r"\u0069f"),
        (r"var \u0069f", r"\u0069f"),
        (r"tru\u0065", r"tru\u0065"),
    ]);
}

#[test]
fn use_strict_directive() {
    let strict = |source: &str| {
        let arena = Arena::new();
        parse_script(&arena, source).unwrap().strict
    };
    for source in ["'use strict'", "\"use strict\"; a", "'a'\n'use strict'"] {
        assert!(strict(source), "{source}");
    }
    for source in [
        "('use strict')",
        "'use strict' + a",
        "'use strict', a",
        r"'use\u0020strict'",
        "a; 'use strict'",
        "{ 'use strict' }",
        "function f() { 'use strict' }",
    ] {
        assert!(!strict(source), "{source}");
    }
}

#[test]
fn strictness_of_functions() {
    let arena = Arena::new();
    let source = "function f() { 'use strict'; () => a }  function g() { 010 }";
    let program = parse_script(&arena, source).unwrap();
    let [f, g] = program.body else { panic!() };
    let (StmtKind::Function(f), StmtKind::Function(g)) = (f.kind, g.kind) else {
        panic!()
    };
    assert!(f.strict && !g.strict && !program.strict);
    let FunctionBody::Block([_, arrow]) = f.body else {
        panic!()
    };
    let StmtKind::Expr(arrow) = arrow.kind else {
        panic!()
    };
    assert!(matches!(arrow.kind, ExprKind::Function(arrow) if arrow.strict));
}

#[test]
fn strict_mode_errors() {
    assert_errors(
        LegacyOctalInStrictMode,
        &[
            "'use strict'; 010",
            r"'use strict'; '\01'",
            r"'\01'; 'use strict'",
            r"function f() { '\8'; 'use strict' }",
        ],
    );
    assert_errors(
        ReservedInStrictMode,
        &[
            "'use strict'; static",
            "'use strict'; let",
            "'use strict'; var yield",
            "'use strict'; package: ;",
            "function f(public) { 'use strict' }",
            "function interface() { 'use strict' }",
            "yield => { 'use strict' }",
        ],
    );
    assert_errors(
        EvalOrArgumentsInStrictMode,
        &[
            "'use strict'; eval = 1",
            "'use strict'; arguments++",
            "'use strict'; var eval",
            "'use strict'; eval => 1",
            "function eval() { 'use strict' }",
            "function f(arguments) { 'use strict' }",
        ],
    );
    assert_errors(
        DuplicateParameter,
        &[
            "'use strict'; function f(a, a) {}",
            "function f(a, b, a) { 'use strict' }",
        ],
    );
    assert_errors(
        DeleteIdentifierInStrictMode,
        &["'use strict'; delete a", "'use strict'; delete ((a))"],
    );
    assert_errors(
        FunctionInStatementPosition,
        &["'use strict'; if (a) function f() {}"],
    );
    assert_eq!(
        parse("static = eval = delete a"),
        "(= static (= eval (delete a)))"
    );
}

#[test]
fn async_alone_is_an_ordinary_name() {
    assert_eq!(parse("async(a); async\nfunction f() {}").lines().count(), 3);
}

/// Parses a module and checks its scopes, as that finds some of the errors.
fn module(source: &str) -> Result<String, ParseErrorKind> {
    let arena = Arena::new();
    let module = parse_module(&arena, source).map_err(|err| err.kind)?;
    analyze_module(&module).map_err(|err| err.kind)?;
    Ok(module.program.to_string())
}

#[test]
fn modules() {
    for (source, expected) in [
        ("import 'a'", r#"(import "a")"#),
        ("import a from 'a'", r#"(import "a" (default a))"#),
        (
            "import a, * as b from 'a'",
            r#"(import "a" (default a) (* b))"#,
        ),
        (
            "import { a, b as c, 'x y' as d, default as e } from 'a' with { type: 'json' }",
            r#"(import "a" (type "json") (a a) (b c) (x y d) (default e))"#,
        ),
        ("export * from 'a'", r#"(export-all _ "a")"#),
        ("export * as a from 'a'", r#"(export-all a "a")"#),
        (
            "export { a, default as b } from 'a'",
            r#"(export-from "a" (a a) (default b))"#,
        ),
        (
            "let a; export { a as if, a as 'x y' }",
            "(let (a))\n(export (a if) (a x y))",
        ),
        ("export let a = 1", "(export (let (a 1)))"),
        ("export default a = 1", "(export-default (= a 1))"),
        (
            "export default function () {}",
            "(export-default (function _ () { }))",
        ),
        ("export default class A {}", "(export-default (class A))"),
        (
            "import.meta.url; import(a)",
            "(. import.meta url)\n(import a)",
        ),
        (
            "await a; for await (b of c);",
            "(await a)\n(for-await-of b c (empty))",
        ),
    ] {
        assert_eq!(module(source).as_deref(), Ok(expected), "{source:?}");
    }
    for (source, kind) in [
        ("export { a }", UndeclaredExport),
        ("let a; export { a, a }", DuplicateExport),
        (
            "export default 1; export { b as default }; let b",
            DuplicateExport,
        ),
        ("export { if }", InvalidExport),
        ("export { 'a' }", InvalidExport),
        ("import { '\\ud800' as a } from 'a'", InvalidModuleName),
        ("import 'a' with { b: '', b: '' }", DuplicateAttribute),
        ("import { a } from 'a'; let a", Redeclaration),
        ("function a() {} function a() {}", Redeclaration),
        ("var a; function a() {}", Redeclaration),
        ("with (a);", WithInStrictMode),
        ("{ export let a }", ModuleSyntaxInScript),
        ("function f() { await }", ReservedInFlow),
        ("let await", ReservedInFlow),
    ] {
        assert_eq!(module(source), Err(kind), "{source:?}");
    }
    // No comments like in HTML.
    assert!(module("a\n--> b").is_err());
    assert_eq!(parse("a\n--> b"), "a");
    assert_errors(
        ModuleSyntaxInScript,
        &["import 'a'", "import.meta", "export let a"],
    );
}

#[test]
fn lexer_errors_pass_through() {
    assert_eq!(error("a = 'b").0, Lex(LexErrorKind::UnterminatedString));
    assert_eq!(error("a = /b").0, Lex(LexErrorKind::UnterminatedRegExp));
}

#[test]
fn spans_cover_the_source() {
    let arena = Arena::new();
    let source = "  (a + b) * c ; d";
    let program = parse_script(&arena, source).unwrap();
    let text = |span: pwjs_syntax::Span| &source[span.start as usize..span.end as usize];
    assert_eq!(text(program.body[0].span), "(a + b) * c ;");
    let StmtKind::Expr(expr) = program.body[0].kind else {
        panic!()
    };
    assert_eq!(text(expr.span), "(a + b) * c");
    let ExprKind::Binary { left, .. } = expr.kind else {
        panic!()
    };
    assert_eq!(text(left.span), "(a + b)");
}

#[test]
fn error_messages_and_positions() {
    let source = "a\r\nb;\n  é = ;";
    let arena = Arena::new();
    let err = parse_script(&arena, source).unwrap_err();
    assert_eq!(err.to_string(), "unexpected token, expected an expression");
    assert_eq!(err.span.line_column(source), (3, 7));
    let UnexpectedToken { found, .. } = err.kind else {
        panic!()
    };
    assert_eq!(found, TokenKind::Semicolon);
}

/// Runs on a test thread, whose stack is 2 MiB.
#[test]
fn deep_nesting_is_an_error() {
    for (open, middle, close) in [
        ("(", "a", ")"),
        ("a||a&&a|a^a&a==a<a<<a+a*(", "a", ")"),
        ("f(", "a", ")"),
        ("a?", "a", ":a"),
        ("a=", "a", ""),
        ("a**", "a", ""),
        ("!", "a", ""),
        ("{", "", "}"),
        ("try{", "", "}catch(a){}finally{}"),
        ("try{}catch(a){", "", "}"),
        ("if(a);else ", ";", ""),
        ("while(a)", ";", ""),
        ("a=>", "a", ""),
        ("(function(){return a||", "a", "})"),
        ("(()=>{switch(a){case ", "a", ":}})"),
        ("function f(){", "", "}"),
        ("a[", "a", "]"),
        ("[", "a", "]"),
        ("a?.[", "a", "]"),
        ("[...", "a", "]"),
        ("[", "a", "]=b"),
        ("for(a in b)", ";", ""),
        ("a??=", "a", ""),
        ("new ", "a", ""),
        ("({a:", "a", "})"),
        ("({a(){return ", "a", "}})"),
        ("class A{a(){", "", "}}"),
        ("class A{a=", "a", "}"),
        ("(class extends ", "a", "{})"),
        ("(class{b=", "a", "})"),
        ("class A{[", "a", "]=1}"),
        ("class A{static{", "", "}}"),
        ("new class{a=", "a", "}"),
    ] {
        let nest = |n: usize| [open.repeat(n), middle.into(), close.repeat(n)].concat();
        // Frames are several times larger in debug builds.
        let least = if cfg!(debug_assertions) { 10 } else { 40 };
        parse(&nest(least));
        assert_eq!(error(&nest(10_000)).0, TooDeep, "{open}");
        // The deepest accepted source must also be printable.
        let deepest = (least..2_000).take_while(|&n| {
            let arena = Arena::new();
            parse_script(&arena, &nest(n)).is_ok_and(|program| !program.to_string().is_empty())
        });
        assert!(deepest.count() > 0, "{open}");
    }
}

/// Also on a test thread.
#[test]
fn deeply_nested_patterns_are_an_error() {
    for (before, open, close, after) in [
        ("let ", "[", "]", "=b"),
        ("let ", "{a:", "}", "=b"),
        ("(", "[", "]", ")=>b"),
        ("(", "{a:", "}", ")=>b"),
        ("(", "[", "=c]", ")=>b"),
        ("for(", "[", "]", " of b);"),
    ] {
        let nest = |n: usize| [before, &open.repeat(n), "a", &close.repeat(n), after].concat();
        parse(&nest(25));
        assert_eq!(error(&nest(10_000)).0, TooDeep, "{before}{open}");
        for n in 25..2_000 {
            let arena = Arena::new();
            let source = nest(n);
            let Ok(program) = parse_script(&arena, &source) else {
                break;
            };
            assert!(!program.to_string().is_empty());
            assert!(analyze_scopes(&program).is_ok());
        }
    }
}

#[test]
fn long_chains_are_not_nesting() {
    let n = 50_000;
    let members = parse(&format!("a{}", ".a".repeat(n)));
    assert_eq!(members.matches("(.").count(), n);
    assert_eq!(
        parse(&format!("a{}", "+a".repeat(n))).matches('+').count(),
        n
    );
    assert_eq!(
        parse(&format!("a{}", "()".repeat(n)))
            .matches("call")
            .count(),
        n
    );
    parse(&format!(
        "{};",
        (0..1_000).map(|i| format!("l{i}:")).collect::<String>()
    ));
}

/// Joins tokens in a fixed pseudo-random order. Neither the parser nor scope
/// analysis may panic.
#[test]
fn arbitrary_tokens_do_not_panic() {
    const PARTS: &[&str] = &[
        "a",
        "b",
        "let",
        "const",
        "var",
        "function",
        "=>",
        "(",
        ")",
        "{",
        "}",
        ",",
        ";",
        ":",
        "=",
        "+",
        "-",
        "**",
        "++",
        "?",
        "/",
        "if",
        "else",
        "for",
        "while",
        "do",
        "switch",
        "case",
        "default",
        "return",
        "break",
        "continue",
        "1",
        "'use strict'",
        "in",
        "async",
        "of",
        "yield",
        "\n",
        "typeof",
        "delete",
        "`",
        "[",
        "010",
        "]",
        ".",
        "this",
        "new",
        "get",
        "set",
        "?.",
        "??",
        "??=",
        "||",
        "try",
        "catch",
        "finally",
        "throw",
        "...",
        "=>",
    ];
    let mut state: u32 = 1;
    for _ in 0..100_000 {
        let mut source = String::new();
        for _ in 0..10 {
            // xorshift32
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            source.push_str(PARTS[state as usize % PARTS.len()]);
            source.push(' ');
        }
        let arena = Arena::new();
        match parse_script(&arena, &source) {
            Ok(program) => {
                drop(program.to_string());
                drop(analyze_scopes(&program));
            }
            Err(err) => assert!(err.span.end as usize <= source.len()),
        }
    }
}
