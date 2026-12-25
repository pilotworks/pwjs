use pwjs_syntax::ast::FunctionKind;
use pwjs_syntax::scope::{BindingKind, ScopeKind, ScopeTree, analyze_scopes};
use pwjs_syntax::{Arena, ParseErrorKind, Span, parse_script};

/// Describes each scope on a line of its own, in the order they are entered.
/// Captured bindings have a `*`.
fn describe(tree: &ScopeTree<'_>) -> String {
    let scopes = tree.scopes().iter().map(|scope| {
        let mut line = String::from(match scope.kind {
            ScopeKind::Script => "script",
            ScopeKind::Module => "module",
            ScopeKind::Function(FunctionKind::Normal) => "function",
            ScopeKind::Function(FunctionKind::Arrow) => "arrow",
            ScopeKind::Function(FunctionKind::Method) => "method",
            ScopeKind::Function(FunctionKind::Constructor) => "constructor",
            ScopeKind::Function(FunctionKind::DerivedConstructor) => "derived",
            ScopeKind::Class => "class",
            ScopeKind::With => "with",
            ScopeKind::Block => "block",
            ScopeKind::Body => "body",
            ScopeKind::For => "for",
            ScopeKind::Switch => "switch",
            ScopeKind::Catch => "catch",
            ScopeKind::CatchBody => "catch-body",
        });
        for id in &scope.bindings {
            let binding = tree.binding(*id);
            let kind = match binding.kind {
                BindingKind::Param => "param",
                BindingKind::Var => "var",
                BindingKind::Function => "function",
                BindingKind::Let => "let",
                BindingKind::Const => "const",
                BindingKind::Arguments => "arguments",
                BindingKind::This => "this",
                BindingKind::CatchParam => "catch",
                BindingKind::FunctionName => "name",
                BindingKind::HomeObject => "home",
                BindingKind::NewTarget => "new",
                BindingKind::Callee => "callee",
                BindingKind::ClassInternal => "internal",
                BindingKind::WithObject => "object",
                BindingKind::EvalVars => "eval",
                BindingKind::Import => "import",
            };
            let star = if binding.captured { "*" } else { "" };
            line += &format!(" {}:{kind}{star}", binding.name);
        }
        let captures = scope.bindings.iter().any(|id| tree.binding(*id).captured);
        assert_eq!(scope.has_captures, captures);
        line
    });
    scopes.collect::<Vec<_>>().join("\n")
}

#[track_caller]
fn assert_scopes(source: &str, expected: &[&str]) {
    let arena = Arena::new();
    let program = parse_script(&arena, source).unwrap();
    match analyze_scopes(&program) {
        Ok(tree) => assert_eq!(describe(&tree), expected.join("\n"), "{source}"),
        Err(err) => panic!("{source}: {err}"),
    }
}

/// Checks that analysis fails at the last occurrence of `a` in `source`, or at
/// the one marked by a preceding `/**/`.
#[track_caller]
fn assert_conflict(source: &str) {
    let arena = Arena::new();
    let program = parse_script(&arena, source).unwrap();
    let err = match analyze_scopes(&program) {
        Ok(tree) => panic!("{source}: accepted\n{}", describe(&tree)),
        Err(err) => err,
    };
    assert_eq!(err.kind, ParseErrorKind::Redeclaration, "{source}");
    let expected = match source.find("/**/") {
        Some(marker) => marker + 4,
        None => source.rfind('a').unwrap(),
    };
    assert_eq!(err.span.start as usize, expected, "{source}");
}

#[track_caller]
fn assert_accepted(source: &str) {
    let arena = Arena::new();
    let program = parse_script(&arena, source).unwrap();
    if let Err(err) = analyze_scopes(&program) {
        panic!("{source}: {err}");
    }
}

#[test]
fn declarations_by_scope() {
    assert_scopes(
        "var a; let b; const c = 1; function d() {}",
        &["script b:let c:const d:function a:var", "function"],
    );
    assert_scopes(
        "function f(a, b) { var c; let d; function e() {} }",
        &[
            "script f:function",
            "function a:param b:param d:let e:function c:var",
            "function",
        ],
    );
    assert_scopes(
        "{ let a; function f() {} }",
        &["script f:var", "block a:let f:function", "function"],
    );
    assert_scopes("for (let i = 0;;) ;", &["script", "for i:let"]);
    assert_scopes("for (var i = 0;;) ;", &["script i:var"]);
    assert_scopes(
        "switch (a) { case 1: let b; default: const c = 1 }",
        &["script", "switch b:let c:const"],
    );
}

#[test]
fn scopes_without_declarations_are_left_out() {
    assert_scopes("{ { a } } switch (b) { case c: d }", &["script"]);
    // Functions always have one.
    assert_scopes("() => a", &["script", "arrow"]);
}

#[test]
fn var_is_hoisted_to_the_function() {
    assert_scopes(
        "function f() { { let a; if (b) { for (var c;;) { var d } } } }",
        &["script f:function", "function c:var d:var", "block a:let"],
    );
    assert_scopes(
        "function f(a) { var a, b, b }",
        &["script f:function", "function a:param b:var"],
    );
}

#[test]
fn captures() {
    assert_scopes(
        "function counter() { let n = 0, m; return () => { n++; m2 } }",
        &["script counter:function", "function n:let* m:let", "arrow"],
    );
    // Used before the `var` that declares it.
    assert_scopes(
        "function f() { (() => a)(); { var a } }",
        &["script f:function", "function a:var*", "arrow"],
    );
    // Through a function that does not use it.
    assert_scopes(
        "a => () => () => a",
        &["script", "arrow a:param*", "arrow", "arrow"],
    );
    // The inner declaration is the one that counts.
    assert_scopes(
        "a => { let b; return a => { a; { let b; b } } }",
        &[
            "script",
            "arrow a:param b:let",
            "arrow a:param",
            "block b:let",
        ],
    );
    assert_scopes(
        "for (let i = 0; i < 9; i++) f(() => i)",
        &["script", "for i:let*", "arrow"],
    );
    // Blocks do not count as functions.
    assert_scopes(
        "x => { { x } let y; { y } }",
        &["script", "arrow x:param y:let"],
    );
}

#[test]
fn assignment_updates_and_declarations_are_references() {
    assert_scopes(
        "a => { let b, c; () => { a = 1; b += 1; c-- } }",
        &["script", "arrow a:param* b:let* c:let*", "arrow"],
    );
    let source = "let a = 1; a; b; { var c } c";
    let arena = Arena::new();
    let tree = analyze_scopes(&parse_script(&arena, source).unwrap()).unwrap();
    let resolve = |start: usize| {
        let (start, end) = (start as u32, start as u32 + 1);
        let id = tree.resolve(Span { start, end })?;
        Some(tree.binding(id).name)
    };
    for (name, expected) in [('a', Some("a")), ('b', None)] {
        let positions = source.match_indices(name).map(|(start, _)| start);
        for start in positions.filter(|&start| !source[start..].starts_with("ar")) {
            assert_eq!(resolve(start), expected, "{start}");
        }
    }
    assert_eq!(resolve(source.len() - 1), Some("c"));
}

#[test]
fn function_expression_names() {
    // Recursion alone is not a capture.
    assert_scopes("(function f() { f() })", &["script", "function f:name"]);
    assert_scopes(
        "(function f() { () => f })",
        &["script", "function f:name*", "arrow"],
    );
    // Hidden by anything the function declares.
    assert_scopes("(function f(f) {})", &["script", "function f:param"]);
    assert_scopes(
        "(function f() { let f; var g })",
        &["script", "function f:let g:var"],
    );
    // Not visible outside.
    assert_scopes(
        "let f; (function f() { f })",
        &["script f:let", "function f:name"],
    );
}

#[test]
fn arguments_object() {
    assert_scopes(
        "(function () { arguments })",
        &["script", "function arguments:arguments"],
    );
    // Arrow functions use the one of the function around them.
    assert_scopes(
        "(function () { () => arguments })",
        &["script", "function arguments:arguments*", "arrow"],
    );
    assert_scopes("() => arguments", &["script", "arrow"]);
    assert_scopes(
        "(function () { var arguments })",
        &["script", "function arguments:arguments"],
    );
    assert_scopes(
        "(function (arguments) { arguments })",
        &["script", "function arguments:param"],
    );
    assert_scopes(
        "(function () { let arguments })",
        &["script", "function arguments:let"],
    );
    assert_scopes(
        "() => { var arguments }",
        &["script", "arrow arguments:var"],
    );
}

#[test]
fn this_is_resolved_like_a_variable() {
    assert_scopes("(function () { this })", &["script", "function this:this"]);
    // Arrow functions use the one of the function around them.
    assert_scopes(
        "(function () { () => this })",
        &["script", "function this:this*", "arrow"],
    );
    assert_scopes("this; () => this", &["script", "arrow"]);
    assert_scopes(
        "({ a() { this; arguments } })",
        &["script", "method this:this arguments:arguments"],
    );
}

#[test]
fn identifiers_inside_objects_and_members() {
    assert_scopes(
        "(a, b, c, d) => () => ({ [a]: b, c() { d } })",
        &[
            "script",
            "arrow a:param* b:param* c:param d:param*",
            "arrow",
            "method",
        ],
    );
    assert_scopes(
        "(a, b, c, d) => () => { a.b[b] = new c(d.a) }",
        &[
            "script",
            "arrow a:param* b:param* c:param* d:param*",
            "arrow",
        ],
    );
    assert_scopes(
        "(a, b) => () => ({ a, b: 1 })",
        &["script", "arrow a:param* b:param", "arrow"],
    );
}

#[test]
fn sloppy_arguments_share_their_values_with_parameters() {
    let maps = |source: &str| {
        let arena = Arena::new();
        let tree = analyze_scopes(&parse_script(&arena, source).unwrap()).unwrap();
        let function = &tree.scopes()[1];
        assert_eq!(function.maps_arguments, function.has_captures);
        function.maps_arguments
    };
    assert!(maps("(function (a) { arguments })"));
    assert!(maps("(function (a) { var arguments })"));
    assert!(!maps("(function () { arguments })"));
    assert!(!maps("(function (a) { 'use strict'; arguments })"));
    assert!(!maps("(function (a) {})"));
    assert!(!maps("(function (a, arguments) { arguments })"));
}

#[test]
fn for_in_scopes() {
    assert_scopes("for (let a in b) ;", &["script", "for a:let"]);
    assert_scopes("for (var a in b) ;", &["script a:var"]);
    assert_scopes(
        "for (const a in b) () => a",
        &["script", "for a:const*", "arrow"],
    );
    assert_scopes(
        "(a, b, c) => () => { for (a.b in b) [, c, a?.c] }",
        &["script", "arrow a:param* b:param* c:param*", "arrow"],
    );
}

#[test]
fn catch_scopes() {
    assert_scopes(
        "try { let a } catch (e) { let b; () => e } finally { let c }",
        &[
            "script",
            "block a:let",
            "catch e:catch* b:let",
            "arrow",
            "block c:let",
        ],
    );
    assert_scopes(
        "try {} catch (e) { var e = 1 }",
        &["script e:var", "catch e:catch"],
    );
    assert_scopes("try {} catch { a }", &["script"]);
}

#[test]
fn patterns_declare_and_refer() {
    assert_scopes("let [a, { b: c, ...d }] = e", &["script a:let c:let d:let"]);
    assert_scopes("{ var [a] = b }", &["script a:var"]);
    assert_scopes(
        "try {} catch ({ a }) { () => a }",
        &["script", "catch a:let*", "arrow"],
    );
    assert_scopes(
        "for (const [a] of b) () => a",
        &["script", "for a:const*", "arrow"],
    );
    assert_scopes(
        "(a, b, c, d) => () => { [a, b.x = c] = d }",
        &[
            "script",
            "arrow a:param* b:param* c:param* d:param*",
            "arrow",
        ],
    );
}

#[test]
fn parameters_with_expressions_have_a_scope_of_their_own() {
    assert_scopes(
        "(function ({ a }, ...b) { var c })",
        &["script", "function a:param b:param c:var"],
    );
    assert_scopes(
        "(function (a, b = () => a) { var a, c; let d })",
        &[
            "script",
            "function a:param* b:param",
            "arrow",
            "body d:let a:var c:var",
        ],
    );
    assert_scopes(
        "(function (a = 1) { var arguments })",
        &[
            "script",
            "function a:param arguments:arguments",
            "body arguments:var",
        ],
    );
    assert_scopes("(a = 1) => a", &["script", "arrow a:param"]);
    assert_scopes(
        "try {} catch ([a = () => b]) { let b; () => b }",
        &[
            "script",
            "catch a:let",
            "arrow",
            "catch-body b:let*",
            "arrow",
        ],
    );
}

#[test]
fn classes() {
    // The outer name can change, the inner one cannot.
    assert_scopes(
        "class A { b() { A } }",
        &["script A:let", "class A:const*", "method"],
    );
    assert_scopes("(class { b() {} })", &["script", "method"]);
    // Fields share a function, and the key in brackets is evaluated outside of it.
    assert_scopes(
        "(class { a = b => this; #c; [d] = e; static f = 1; static { var g } })",
        &[
            "script",
            "class #c:internal* :internal*",
            "method this:this*",
            "arrow b:param",
            "method this:this",
            "method g:var",
        ],
    );
    assert_scopes(
        "(class extends a { constructor() { () => super(); super.b } })",
        &[
            "script",
            "derived this:this* function:callee* new.target:new* super:home",
            "arrow",
        ],
    );
}

#[test]
fn conflicting_declarations() {
    for source in [
        "let a; let a",
        "let a, a",
        "const a = 1; let a",
        "let a; var a",
        "var /**/a; let a",
        "let a; function a() {}",
        "function a() {} let a",
        "let a; { var a }",
        "{ let a; var a }",
        "{ let a; { var a } }",
        "{ { var /**/a } let a }",
        "{ function a() {} var a }",
        "{ function a() {} let a }",
        "{ let a; function a() {} }",
        "for (let a, a;;) ;",
        "for (let a;;) var a",
        "for (let a in b) { var a }",
        "let [a, a] = b",
        "let { a } = b; var [a] = c",
        "(b = 1, a) => { let a }",
        "try {} catch ([a]) { var a }",
        "try {} catch ([a, a]) {}",
        "try {} catch ([a = 1]) { let a }",
        "try {} catch ([a = 1]) { function a() {} }",
        "try {} catch ([a = 1]) { var a }",
        "try {} catch (a) { let a }",
        "try {} catch (a) { function a() {} }",
        "for (let a;;) { { var a } }",
        "switch (1) { case 1: let a; case 2: let a }",
        "switch (1) { case 1: let a; case 2: var a }",
        "function f(a) { let a }",
        "a => { const a = 1 }",
        "function f() { let a; if (1) for (var a;;) ; }",
        "'use strict'; { function a() {} function a() {} }",
    ] {
        assert_conflict(source);
    }
}

#[test]
fn allowed_redeclarations() {
    for source in [
        "var a; var a",
        "var a; function a() {} function a() {}",
        "function f(a) { var a; function a() {} }",
        "function f(a, a) {}",
        "let a; { let a; { let a } }",
        "let a; function f() { var a }",
        "let a; a => a",
        "for (let a;;) { let a }",
        "function f(a) { { let a } }",
        "{ let a } var a",
        "{ let a } { let a }",
        "{ function a() {} } { function a() {} } var a",
        "switch (1) { case 1: let a } let a",
    ] {
        assert_accepted(source);
    }
}

#[test]
fn functions_in_blocks_are_visible_outside() {
    assert_accepted("{ function a() {} function a() {} }");
    assert_scopes(
        "{ function a() {} }",
        &["script a:var", "block a:function", "function"],
    );
    // Not where a `var` would be an error, nor in strict code.
    assert_scopes(
        "let a; { function a() {} }",
        &["script a:let", "block a:function", "function"],
    );
    assert_scopes(
        "'use strict'; { function a() {} }",
        &["script", "block a:function", "function"],
    );
}

#[test]
fn eval_captures_everything_around_it() {
    assert_scopes(
        "function f(a) { let b; { let c; eval('') } }",
        &[
            "script f:function",
            "function a:param* b:let* this:this* arguments:arguments* new.target:new* var:eval*",
            "block c:let*",
        ],
    );
    // Strict code keeps its variables to itself.
    assert_scopes(
        "function f() { 'use strict'; eval('') }",
        &[
            "script f:function",
            "function this:this* arguments:arguments* new.target:new*",
        ],
    );
}

#[test]
fn with_objects_come_before_variables() {
    assert_scopes(
        "function f(a) { with (a) { b; () => c } }",
        &[
            "script f:function",
            "function a:param",
            "with with:object*",
            "arrow",
        ],
    );
}

#[test]
fn scopes_are_found_by_their_node() {
    // The function starts at the same offset as the script and its statement.
    let source = "function f() {} { let a }";
    let arena = Arena::new();
    let program = parse_script(&arena, source).unwrap();
    let tree = analyze_scopes(&program).unwrap();
    let kind = |span| tree.scope(tree.scope_at(span).unwrap()).kind;
    assert_eq!(
        kind(program.body[0].span),
        ScopeKind::Function(FunctionKind::Normal)
    );
    assert_eq!(kind(program.body[1].span), ScopeKind::Block);
    assert_eq!(tree.scope(ScopeTree::SCRIPT).kind, ScopeKind::Script);
    assert!(tree.lookup(ScopeTree::SCRIPT, "f").is_some());
}

/// Runs on a test thread, whose stack is 2 MiB. Whatever the parser accepts, the
/// analyzer must handle.
#[test]
fn deep_nesting_and_long_chains() {
    for (open, middle, close) in [
        ("(", "a", ")"),
        ("a||a*f(", "a", ")"),
        ("{let a;", "", "}"),
        ("if(a);else ", ";", ""),
        ("for(let a;;)", ";", ""),
        ("a=>", "a", ""),
        ("(function(){return a||", "a", "})"),
        ("(()=>{switch(a){case ", "a", ":let b}})"),
    ] {
        let mut deepest = 0;
        for n in 1.. {
            let source = [open.repeat(n), middle.into(), close.repeat(n)].concat();
            let arena = Arena::new();
            let Ok(program) = parse_script(&arena, &source) else {
                break;
            };
            analyze_scopes(&program).unwrap();
            deepest = n;
        }
        assert!(deepest >= 25, "{open}: {deepest}");
    }
    assert_accepted(&format!("a{}", "+a".repeat(50_000)));
    assert_accepted(&format!("a{}", "()".repeat(50_000)));
    assert_accepted(&format!("a{}", ".a".repeat(50_000)));
}
