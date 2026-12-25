use pwjs_bytecode::{
    CodeBlock, CodeKind, CompileErrorKind, Constant, GlobalKind, Op, compile_script,
};
use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, parse_script};

fn try_compile(source: &str) -> Result<CodeBlock, CompileErrorKind> {
    let arena = Arena::new();
    let program = parse_script(&arena, source).unwrap_or_else(|e| panic!("{source}: {e}"));
    let scopes = analyze_scopes(&program).unwrap_or_else(|e| panic!("{source}: {e}"));
    compile_script(&program, &scopes).map_err(|err| err.kind)
}

#[track_caller]
fn compile(source: &str) -> CodeBlock {
    let code = try_compile(source).unwrap_or_else(|e| panic!("{source}: {e:?}"));
    if let Err(message) = code.verify() {
        panic!("{message}:\n{code}");
    }
    code
}

/// Checks the disassembly of the first function in `source`, without the header.
#[track_caller]
fn assert_function(source: &str, expected: &[&str]) {
    let code = compile(source);
    let listing = code.functions[0].to_string();
    let own = listing.split("\n\n").next().unwrap();
    let lines: Vec<_> = own.lines().skip(1).map(without_offset).collect();
    assert_eq!(lines, expected, "{source}\n{listing}");
}

fn without_offset(line: &str) -> &str {
    line.trim_start()
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start()
}

fn count(code: &CodeBlock, op: Op) -> usize {
    code.instructions().filter(|i| i.op == op).count()
}

#[test]
fn fib() {
    let code = compile("function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(30)");
    let expected = "\
script (params 0, registers 3, ics 2)
        global function fib
     0  LoadOuterEnv r2
     1  NewClosure r1, r2, #0
     3  InitGlobal r1, \"fib\"
     5  GetGlobal r1, \"fib\", ic0
     8  LoadInt r2, 30
    10  Call r0, r1, r2, 1, ic1
    13  Return r0

function #0 fib (params 1, registers 8, ics 8)
     0  LoadInt r3, 2
     2  Lt r2, r0, r3, ic0
     4  JumpIfFalse r2, -> 9
     6  Move r1, r0
     7  Jump -> 31
     9  GetGlobal r3, \"fib\", ic1
    12  LoadInt r5, 1
    14  Sub r4, r0, r5, ic2
    16  Call r2, r3, r4, 1, ic3
    19  GetGlobal r5, \"fib\", ic4
    22  LoadInt r7, 2
    24  Sub r6, r0, r7, ic5
    26  Call r4, r5, r6, 1, ic6
    29  Add r1, r2, r4, ic7
    31  Return r1
    32  ReturnUndefined
";
    assert_eq!(code.to_string(), expected);
}

#[test]
fn variables_are_used_in_place() {
    assert_function(
        "(a, b) => a + b * a",
        &["Mul r3, r1, r0, ic0", "Add r2, r0, r3, ic1", "Return r2"],
    );
    assert_function(
        "(a, b) => { a = b + 1 }",
        &["LoadInt r2, 1", "Add r0, r1, r2, ic0", "ReturnUndefined"],
    );
    assert_function(
        "(a) => { a++; ++a }",
        &[
            "Increment r0, r0, ic0",
            "Increment r0, r0, ic1",
            "ReturnUndefined",
        ],
    );
    assert_function("(a) => { let b = a }", &["Move r1, r0", "ReturnUndefined"]);
}

#[test]
fn operands_that_change_later_are_copied() {
    assert_function(
        "(a) => a + (a = 1)",
        &[
            "Move r2, r0",
            "LoadInt r0, 1",
            "Move r3, r0",
            "Add r1, r2, r3, ic0",
            "Return r1",
        ],
    );
    let moves = |source| count(&compile(source).functions[0], Op::Move);
    assert_eq!(moves("(a, b) => { a + b }"), 0);
    assert_eq!(moves("(a, b) => { a + f(b = 1) }"), 1);
    // The callee, the assignment and the argument.
    assert_eq!(moves("(a, b) => { a(a = b) }"), 3);
}

#[test]
fn short_circuits_do_not_clobber_the_target() {
    // `a` must keep its value until `b && a` is complete.
    assert_function(
        "(a, b) => { a = b && a }",
        &[
            "Move r2, r1",
            "JumpIfFalse r2, -> 4",
            "Move r2, r0",
            "Move r0, r2",
            "ReturnUndefined",
        ],
    );
}

#[test]
fn constructors() {
    // Without fields, the constructor of a base class costs one check.
    assert_function(
        "class A { constructor(a) { this.a = a } }",
        &[
            "CheckConstructs",
            "LoadThis r1",
            "SetNamed r1, r0, \"a\", ic0",
            "ReturnUndefined",
        ],
    );
    assert_function(
        "(class { a = 1 })",
        &[
            "CheckConstructs",
            "LoadThis r0",
            "LoadCallee r1",
            "InitializeInstance r0, r0, r1",
            "ReturnUndefined",
        ],
    );
    assert_function(
        "(class extends a { constructor() { super(1) } })",
        &[
            "CheckConstructs",
            "LoadEmpty r0",
            "LoadCallee r1",
            "LoadNewTarget r2",
            "GetSuperConstructor r5, r1",
            "Move r6, r2",
            "LoadInt r7, 1",
            "SuperCall r4, r5, r6, 1, ic0",
            "CheckSuperNotCalled r0",
            "Move r0, r4",
            "InitializeInstance r6, r4, r1",
            "Move r3, r4",
            "LoadUndefined r3",
            "ConstructorResult r3, r3, r0",
            "Return r3",
        ],
    );
}

#[test]
fn classes_in_sloppy_code_are_strict() {
    let code = compile("a; class A { [b = 1]() {} } c");
    assert!(!code.strict);
    let [(start, end)] = code.strict_parts[..] else {
        panic!("{:?}", code.strict_parts);
    };
    let of = |op| code.instructions().find(|i| i.op == op).unwrap().offset;
    assert!(of(Op::GetGlobal) < start);
    assert!((start..end).contains(&of(Op::SetGlobal)));
    assert!(compile("'use strict'; class A {}").strict_parts.is_empty());
}

#[test]
fn numbers_and_constants() {
    assert_function(
        "() => { return -1, -0, 1.5, 1.5, 4294967296, 'a', 'a' }",
        &[
            "LoadInt r1, -1",
            "LoadConst r1, -0.0",
            "LoadConst r1, 1.5",
            "LoadConst r1, 1.5",
            "LoadConst r1, 4294967296.0",
            "LoadConst r1, \"a\"",
            "LoadConst r0, \"a\"",
            "Return r0",
            "ReturnUndefined",
        ],
    );
    let code = compile("0; -0; 1.5; 1.5; 'a'; 'a'; a");
    let numbers = [-0.0, 1.5].map(Constant::Number);
    let expected = numbers.into_iter().chain([Constant::String([97].into())]);
    assert_eq!(code.constants, expected.collect::<Vec<_>>());
}

#[test]
fn conditions_jump_directly() {
    assert_function(
        "(a, b, c) => { if (!(a && b) || c) return }",
        &[
            "JumpIfFalse r0, -> 6",
            "JumpIfFalse r1, -> 6",
            "JumpIfFalse r2, -> 7",
            "ReturnUndefined",
            "ReturnUndefined",
        ],
    );
    assert_function(
        "() => { while (true) ; }",
        &["Loop -> 0", "ReturnUndefined"],
    );
}

#[test]
fn loops() {
    assert_function(
        "(n) => { for (let i = 0; i < n; i++) { if (i) continue; break } }",
        &[
            "LoadInt r1, 0",
            "Lt r2, r1, r0, ic0",
            "JumpIfFalse r2, -> 16",
            "JumpIfFalse r1, -> 10",
            "Jump -> 12",
            "Jump -> 16",
            "Increment r1, r1, ic1",
            "Loop -> 2",
            "ReturnUndefined",
        ],
    );
}

#[test]
fn closures_use_environments() {
    assert_function(
        "function f(a) { let b = 1; return () => a + b }",
        &[
            "LoadOuterEnv r2",
            "NewEnv r1, r2, 2",
            "SetEnv r1, slot 0, r0",
            "LoadInt r2, 1",
            "SetEnv r1, slot 1, r2",
            "NewClosure r2, r1, #0",
            "Return r2",
            "ReturnUndefined",
        ],
    );
    let code = compile("a => { { let b; () => () => a + b } }");
    let inner = &code.functions[0].functions[0].functions[0];
    let hops: Vec<_> = inner
        .instructions()
        .filter(|i| i.op == Op::GetOuter)
        .map(|i| (i.narrow[1], i.narrow[2]))
        .collect();
    // The function in between has no environment and does not count.
    assert_eq!(hops, [(1, 0), (0, 0)]);
}

#[test]
fn loops_copy_captured_variables() {
    let copies = |source| count(&compile(source), Op::CopyEnv);
    assert_eq!(copies("for (let i = 0; i < 3; i++) () => i"), 2);
    assert_eq!(copies("for (let i = 0; i < 3; i++) i"), 0);
    assert_eq!(copies("for (const i = 0; i < 3;) () => i"), 0);
    // This captures a variable of the body, not of the loop.
    assert_eq!(copies("for (let i = 0; i < 3; i++) { let j; () => j }"), 0);
}

#[test]
fn uninitialized_variables() {
    let ops = |source| {
        let code = compile(source);
        let checks = count(&code, Op::CheckInitialized);
        (checks, count(&code, Op::ThrowUninitialized))
    };
    assert_eq!(ops("{ let a = 1; a }"), (0, 0));
    assert_eq!(ops("{ a; let a }"), (0, 1));
    assert_eq!(ops("{ let a = a }"), (0, 1));
    assert_eq!(ops("switch (1) { case 0: let a; case 1: a }"), (1, 0));
    // Closures can run at any time.
    let code = compile("{ let a; () => a; var b }");
    assert_eq!(count(&code.functions[0], Op::CheckInitialized), 1);
    let code = compile("(function () { var a; return () => a })");
    assert_eq!(
        count(&code.functions[0].functions[0], Op::CheckInitialized),
        0
    );
}

#[test]
fn constant_assignment() {
    let throws = |source| count(&compile(source), Op::ThrowConstAssign);
    assert_eq!(throws("{ const a = 1; a = 2; a++; a += 1 }"), 3);
    // Left to the runtime.
    assert_eq!(throws("const a = 1; a = 2"), 0);
    let name = |source| count(&compile(source).functions[0], Op::ThrowConstAssign);
    assert_eq!(name("(function f() { f = 1 })"), 0);
    assert_eq!(name("(function f() { 'use strict'; f = 1 })"), 1);
}

#[test]
fn members() {
    assert_function(
        "(a, b) => a.x[b].y",
        &[
            "GetNamed r3, r0, \"x\", ic0",
            "GetKeyed r3, r3, r1, ic1",
            "GetNamed r2, r3, \"y\", ic2",
            "Return r2",
        ],
    );
    assert_function(
        "(a, b) => { a.x = b; a[b] += 1 }",
        &[
            "SetNamed r0, r1, \"x\", ic0",
            "CheckObject r0",
            "ToPropertyKey r2, r1",
            "GetKeyed r3, r0, r2, ic1",
            "LoadInt r4, 1",
            "Add r5, r3, r4, ic2",
            "SetKeyed r0, r2, r5, ic3",
            "ReturnUndefined",
        ],
    );
}

#[test]
fn method_calls_pass_this() {
    assert_function(
        "(a, b) => a.f(b)",
        &[
            "Move r4, r0",
            "GetNamed r3, r4, \"f\", ic0",
            "Move r5, r1",
            "CallMethod r2, r3, r4, 1, ic1",
            "Return r2",
        ],
    );
    assert_eq!(count(&compile("(a.f)()"), Op::CallMethod), 1);
    assert_eq!(count(&compile("(0, a.f)()"), Op::CallMethod), 0);
}

#[test]
fn this_is_loaded_once() {
    let code = compile("(function () { this.a = this.b })");
    assert_eq!(count(&code.functions[0], Op::LoadThis), 1);
    let code = compile("(function () { return () => this })");
    assert_eq!(count(&code.functions[0].functions[0], Op::GetOuter), 1);
    assert_eq!(count(&compile("this"), Op::LoadGlobalThis), 1);
}

#[test]
fn globals() {
    let code = compile("var a; let b; const c = 1; function d() {} { let e }");
    let globals: Vec<_> = code
        .globals
        .iter()
        .map(|g| (g.name.as_str(), g.kind))
        .collect();
    assert_eq!(
        globals,
        [
            ("b", GlobalKind::Let),
            ("c", GlobalKind::Const),
            ("d", GlobalKind::Function),
            ("a", GlobalKind::Var),
        ]
    );
    assert_eq!(count(&compile("typeof a"), Op::GetGlobalForTypeof), 1);
    assert_eq!(count(&compile("delete a"), Op::DeleteGlobal), 1);
    assert_eq!(count(&compile("var a; delete a"), Op::DeleteGlobal), 0);
}

#[test]
fn function_metadata() {
    let source = "f = (a, a, b) => 1";
    assert!(parse_script(&Arena::new(), source).is_err());
    let code = compile(
        "function f(a, a, b) {} let g = () => { 'use strict' }; h = function () {}; (i) = () => 1; (function j() {})",
    );
    let functions: Vec<_> = code
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.params, f.strict))
        .collect();
    assert_eq!(
        functions,
        [
            ("f", 3, false),
            ("g", 0, true),
            ("h", 0, false),
            ("", 0, false),
            ("j", 0, false)
        ]
    );
    assert_eq!((code.kind, code.strict), (CodeKind::Script, false));
}

#[test]
fn only_the_last_duplicate_function_is_created() {
    let code = compile("function f() { return 1 } function f() { return 2 }");
    assert_eq!(code.functions.len(), 1);
    assert!(code.functions[0].to_string().contains("LoadInt r0, 2"));
}

#[test]
fn positions_point_at_the_source() {
    let source = "a;  b + f()";
    let code = compile(source);
    let at = |op: Op, nth: usize| {
        let instruction = code.instructions().filter(|i| i.op == op).nth(nth).unwrap();
        code.position(instruction.offset).map(|p| p as usize)
    };
    assert_eq!(at(Op::GetGlobal, 0), source.find('a'));
    assert_eq!(at(Op::GetGlobal, 1), source.find('b'));
    assert_eq!(at(Op::Call, 0), source.find('f'));
    assert_eq!(at(Op::Return, 0), None);
}

#[test]
fn wide_operands() {
    let names: Vec<_> = (0..300).map(|i| format!("v{i}")).collect();
    let list = names.join(", ");
    let code = compile(&format!("(function ({list}) {{ return v0 + v299 }})"));
    let function = &code.functions[0];
    assert!(
        function.to_string().contains("Add r300, r0, r299, ic0"),
        "{function}"
    );
    // Every word operand still follows.
    let code = compile(&format!("(function ({list}) {{ v299(v298, v297) }})"));
    assert!(
        code.functions[0]
            .to_string()
            .contains("Call r300, r299, r301, 2, ic0")
    );

    let names: Vec<_> = (0..70_000).map(|i| format!("v{i}")).collect();
    let source = format!("(function () {{ var {}; v69999 = 1 }})", names.join(", "));
    assert_eq!(
        try_compile(&source),
        Err(CompileErrorKind::FunctionTooLarge)
    );
}

#[test]
fn arguments_object() {
    let function = |source: &str| compile(source).functions.remove(0);
    let code = function("(function (a, b, a) { arguments })");
    assert!(code.uses_arguments);
    // The first `a` is hidden by the second.
    assert_eq!(code.mapped_params, [None, Some(1), Some(0)]);
    let code = function("(function (a) { 'use strict'; arguments })");
    assert!(code.uses_arguments && code.mapped_params.is_empty());
    assert!(!function("(function (a) {})").uses_arguments);
}

#[test]
fn optional_chains_share_one_exit() {
    assert_function(
        "(a, b) => a?.x.y?.(b)",
        &[
            "JumpIfNullish r0, -> 17",
            "GetNamed r3, r0, \"x\", ic0",
            "Move r5, r3",
            "GetNamed r4, r5, \"y\", ic1",
            "JumpIfNullish r4, -> 17",
            "Move r6, r1",
            "CallMethod r2, r4, r5, 1, ic2",
            "Jump -> 18",
            "LoadUndefined r2",
            "Return r2",
        ],
    );
}

#[test]
fn try_and_catch() {
    assert_function(
        "(a) => { try { a() } catch (e) { return e } }",
        &[
            "Call r1, r0, r0, 0, ic0",
            "Jump -> 7",
            "Move r2, r1",
            "Return r2",
            "ReturnUndefined",
            "handler 0..3 -> 5, r1",
        ],
    );
}

#[test]
fn finally_is_compiled_once() {
    let source =
        "(a) => { for (;;) { try { if (a) break; if (a) continue; return 1 } finally { a() } } }";
    let code = compile(source);
    assert_eq!(count(&code.functions[0], Op::Call), 1);
    assert_eq!(count(&code.functions[0], Op::Throw), 1);
    // Through both blocks.
    let source = "() => { try { try { return 1 } finally { 2 } } finally { 3 } }";
    let handlers = compile(source).functions.remove(0).handlers;
    assert_eq!(handlers.len(), 2);
    assert!(handlers[1].start <= handlers[0].start && handlers[0].end < handlers[1].end);
}

#[test]
fn for_in_loops() {
    assert_function(
        "(o) => { for (let k in o) k }",
        &[
            "ForInStart r2, r0",
            "ForInNext r3, r2, -> 6",
            "Move r1, r3",
            "Loop -> 1",
            "ReturnUndefined",
        ],
    );
}

/// Runs on a test thread, whose stack is 2 MiB. Whatever the parser accepts, the
/// compiler must handle.
#[test]
fn deep_nesting_and_long_chains() {
    for (open, middle, close) in [
        ("(", "a", ")"),
        ("a||a*f(", "a", ")"),
        ("a?", "a", ":a"),
        ("a=", "a", ""),
        ("!", "a", ""),
        ("{let a;", "", "}"),
        ("try{", "", "}catch(a){}finally{}"),
        ("try{}finally{", "", "}"),
        ("if(a);else ", ";", ""),
        ("for(let a;;)", ";", ""),
        ("a=>", "a", ""),
        ("a[", "a", "]"),
        ("[", "a", "]"),
        ("a?.[", "a", "]"),
        ("(a?.b)(", "a", ")"),
        ("for(let a in b)", ";", ""),
        ("a??=", "a", ""),
        ("new ", "a", ""),
        ("({a:", "a", "})"),
        ("({a(){return ", "a", "}})"),
        ("(function(){return a||", "a", "})"),
        ("(()=>{switch(a){case ", "a", ":let b}})"),
        ("class A{a(){", "", "}}"),
        ("class A{a=", "a", "}"),
        ("class A{static{", "", "}}"),
        ("(class{[", "a", "]=1})"),
        ("(class extends ", "a", "{})"),
        ("(class extends a{constructor(){super(", "a", ")}})"),
    ] {
        let mut deepest = 0;
        for n in (1..).step_by(9) {
            let source = [open.repeat(n), middle.into(), close.repeat(n)].concat();
            if parse_script(&Arena::new(), &source).is_err() {
                break;
            }
            // Printing recurses as well.
            match try_compile(&source) {
                Ok(code) => drop(code.to_string()),
                Err(kind) => {
                    assert_eq!(kind, CompileErrorKind::TooDeep, "{open}");
                    break;
                }
            }
            deepest = n;
        }
        // Frames are several times larger in debug builds.
        let least = if cfg!(debug_assertions) { 10 } else { 40 };
        assert!(deepest >= least, "{open}: {deepest}");
    }
    let n = 20_000;
    assert_eq!(count(&compile(&format!("a{}", "+a".repeat(n))), Op::Add), n);
    assert_eq!(
        count(&compile(&format!("a{}", "()".repeat(n))), Op::Call),
        n
    );
    compile(&format!("if (a{}) b", "&&a".repeat(n)));
    compile(&format!("a{} = 1", ".a()[a]".repeat(n)));
}

/// The way out of the loop closes the iterator. An exception from that belongs to
/// the `catch` around the loop, but not to the handler of the loop itself.
#[test]
fn for_of_closes_its_iterator() {
    assert_function(
        "function f(a) { try { for (const x of a) return x; } catch {} }",
        &[
            "GetIterator r2, r0",
            "IteratorNext r5, r2, -> 13",
            "Move r1, r5",
            "IteratorClose r2",
            "Return r1",
            "Loop -> 1",
            "IteratorClose r2",
            "Jump -> 13",
            "IteratorAbandon r2",
            "Throw r5",
            "Jump -> 15",
            "ReturnUndefined",
            "handler 1..4 -> 11, r5",
            "handler 6..8 -> 11, r5",
            "handler 0..5 -> 15, r1",
            "handler 6..13 -> 15, r1",
        ],
    );
}

#[test]
fn parameters_are_bound_in_order() {
    let source = "function f([a], b = 1, ...c) { return a; }";
    assert_function(
        source,
        &[
            "GetIterator r4, r0",
            "IteratorStep r2, r4",
            "IteratorClose r4",
            "Jump -> 7",
            "IteratorAbandon r4",
            "Throw r7",
            "JumpIfNotUndefined r1, -> 11",
            "LoadInt r1, 1",
            "CreateRest r4, 2",
            "Move r3, r4",
            "Return r2",
            "ReturnUndefined",
            "handler 1..2 -> 5, r7",
        ],
    );
    let code = compile(source);
    let function = &code.functions[0];
    assert_eq!((function.params, function.length), (2, 1));
    assert!(function.uses_arguments && !function.has_simple_params);
}

#[test]
fn arguments_are_only_collected_for_spread() {
    let code = compile("f(1, 2); f(...a); a.b(...a, 1); new f(...a); [1, , 2]; [1, ...a, , 2]");
    assert_eq!((count(&code, Op::Call), count(&code, Op::New)), (1, 0));
    assert_eq!(
        (count(&code, Op::CallSpread), count(&code, Op::NewSpread)),
        (2, 1)
    );
    assert_eq!(
        (count(&code, Op::DefineElement), count(&code, Op::ArrayHole)),
        (3, 1)
    );
}
