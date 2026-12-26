//! Compiles the syntax tree to bytecode.
//!
//! # Registers
//!
//! Parameters come first, then variables as their scopes open, then temporaries.
//! They are handed out and released like a stack.
//!
//! Reading a variable that lives in a register gives that register, without a
//! copy. An operand read this way must be copied if evaluating the operands
//! after it can assign the variable, see [`Compiler::protect`].
//!
//! # Uninitialized variables
//!
//! Using a `let` or `const` before its declaration ran must throw. Within one
//! function, source order decides this at compile time: a scope is only entered
//! from the top, and the declaration is a direct part of it. That leaves run-time
//! checks for two cases: closures, which can run at any time, and `switch`, whose
//! cases can skip a declaration.
//!
//! In the constructor of a class with a parent, `this` works the same way. There
//! only `super()` initializes it, so every use needs a check.

use std::collections::{HashMap, HashSet};
use std::fmt;

use pwjs_syntax::ast::{self, *};
use pwjs_syntax::scope::{
    Binding, BindingId, BindingKind, ScopeId, ScopeKind, ScopeTree, for_each_declared_name,
    unlabeled,
};
use pwjs_syntax::{Span, stack};

use crate::builder::{Builder, Label, Reg};
use crate::code::{
    self, CodeBlock, CodeKind, EvalSite, Global, GlobalKind, Import, ModuleInfo, TemplateStrings,
};
use crate::op::Op;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    pub kind: CompileErrorKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompileErrorKind {
    /// Valid JavaScript that pwjs does not compile yet.
    Unsupported(&'static str),
    /// The program is nested too deeply for the native stack.
    TooDeep,
    /// More registers or captured variables than the encoding allows.
    FunctionTooLarge,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            CompileErrorKind::Unsupported(feature) => write!(f, "not supported yet: {feature}"),
            CompileErrorKind::TooDeep => f.write_str("source is nested too deeply"),
            CompileErrorKind::FunctionTooLarge => f.write_str("function has too many variables"),
        }
    }
}

impl std::error::Error for CompileError {}

type Result<T, E = CompileError> = std::result::Result<T, E>;

/// Compiles a script. `scopes` must be the analysis of the same `program`.
///
/// Running the code returns the completion value of the script.
pub fn compile_script<'a>(program: &Program<'a>, scopes: &ScopeTree<'a>) -> Result<CodeBlock> {
    stack::enter(|| compile_program(program, scopes))
}

fn compile_program<'a>(program: &Program<'a>, scopes: &ScopeTree<'a>) -> Result<CodeBlock> {
    let slots = env_slots(scopes);
    let mut compiler = Compiler::new(scopes, &slots, ScopeTree::SCRIPT, program.strict);
    let completion = compiler.builder.alloc();
    compiler.completion = Some(completion);
    compiler.hoist_functions(program.body)?;
    compiler.stmts(program.body)?;
    compiler.builder.emit(Op::Return, &[completion]);

    let globals = scopes.scope(ScopeTree::SCRIPT).bindings.iter();
    let globals = globals.map(|id| {
        let binding = scopes.binding(*id);
        Global {
            name: binding.name.to_owned(),
            is_deletable: false,
            kind: match binding.kind {
                BindingKind::Var => GlobalKind::Var,
                BindingKind::Function => GlobalKind::Function,
                BindingKind::Let => GlobalKind::Let,
                BindingKind::Const => GlobalKind::Const,
                BindingKind::Param
                | BindingKind::Arguments
                | BindingKind::CatchParam
                | BindingKind::This
                | BindingKind::HomeObject
                | BindingKind::NewTarget
                | BindingKind::Callee
                | BindingKind::ClassInternal
                | BindingKind::WithObject
                | BindingKind::EvalVars
                | BindingKind::Import
                | BindingKind::FunctionName => {
                    unreachable!("scripts do not have these")
                }
            },
        }
    });
    let globals = globals.collect();
    let span = Span { start: 0, end: 0 };
    let code = compiler.finish(CodeKind::Script, String::new(), 0, span)?;
    Ok(CodeBlock { globals, ..code })
}

/// Compiles a module. `scopes` and `scope` must be from its analysis.
///
/// The code runs like a function without arguments. It creates the functions, stops at
/// [`Op::StartModule`], and goes on once the modules that this one depends on have run.
pub fn compile_module<'a>(
    module: &Module<'a>,
    scopes: &ScopeTree<'a>,
    scope: ScopeId,
) -> Result<CodeBlock> {
    stack::enter(|| {
        let slots = env_slots(scopes);
        let mut c = Compiler::new(scopes, &slots, scope, true);
        let body = module.program.body;
        c.flow = if module.has_await {
            Flow::Async
        } else {
            Flow::Generator
        };
        let coroutine = c.builder.alloc();
        c.coroutine = Some(coroutine);
        if module.has_await {
            c.builder.emit(Op::StartAsync, &[coroutine]);
        }
        let covered_start = c.builder.position();
        c.open_scope(scope);
        for id in &scopes.scope(scope).bindings {
            c.enter_binding(*id);
        }
        c.hoist_functions(body)?;
        let env = c.current_env();
        c.builder.emit(Op::StartModule, &[coroutine, env]);
        c.stmts(body)?;
        c.return_(None);
        if module.has_await {
            c.reject_on_exception(covered_start);
        }
        let info = module_info(body, scopes, scope, &slots);
        let span = Span { start: 0, end: 0 };
        let kind = CodeKind::Function(FunctionKind::Normal);
        let code = c.finish(kind, String::new(), 0, span)?;
        let module = Some(Box::new(info));
        Ok(CodeBlock { module, ..code })
    })
}

/// Collects the imports and exports of a module.
/// <https://tc39.es/ecma262/#sec-parsemodule>
fn module_info<'a>(
    body: &[Stmt<'a>],
    scopes: &ScopeTree<'a>,
    scope: ScopeId,
    slots: &HashMap<BindingId, u32>,
) -> ModuleInfo {
    let mut info = ModuleInfo {
        slots: scopes.scope(scope).bindings.len() as u32,
        ..ModuleInfo::default()
    };
    let slot = |name: &'a str| slots[&scopes.lookup(scope, name).expect("it is declared")];
    // All imports first, as an export can refer to one further down.
    for stmt in body {
        let from = match stmt.kind {
            StmtKind::Import(import) => import.from,
            StmtKind::Export(ExportDecl::All { from, .. } | ExportDecl::From { from, .. }) => *from,
            _ => continue,
        };
        let request = info.request(&from);
        if let StmtKind::Import(import) = stmt.kind {
            info.imports
                .extend(import.bindings.iter().map(|binding| Import {
                    request,
                    name: binding.imported.map(str::to_owned),
                    slot: slot(binding.local.name),
                }));
        }
    }
    for stmt in body {
        let StmtKind::Export(export) = stmt.kind else {
            continue;
        };
        match export {
            ExportDecl::All { name, from } => {
                let request = info.request(from);
                match name {
                    Some(name) => {
                        let export = (name.name.to_owned(), request, None);
                        info.indirect_exports.push(export);
                    }
                    None => info.star_exports.push(request),
                }
            }
            ExportDecl::From { names, from } => {
                let request = info.request(from);
                for ExportName { local, exported } in *names {
                    let export = (
                        exported.name.to_owned(),
                        request,
                        Some(local.name.to_owned()),
                    );
                    info.indirect_exports.push(export);
                }
            }
            ExportDecl::Names(names) => {
                for ExportName { local, exported } in *names {
                    let slot = slot(local.name);
                    let exported = exported.name.to_owned();
                    let import = info.imports.iter().find(|import| import.slot == slot);
                    // An import that is exported again belongs to the other module.
                    match import {
                        Some(import) => {
                            let export = (exported, import.request, import.name.clone());
                            info.indirect_exports.push(export);
                        }
                        None => info.local_exports.push((exported, slot)),
                    }
                }
            }
            ExportDecl::Declaration(stmt) => for_each_declared_name(stmt, &mut |name| {
                let export = (name.name.to_owned(), slot(name.name));
                info.local_exports.push(export);
            }),
            ExportDecl::DefaultDeclaration(stmt) => for_each_declared_name(stmt, &mut |name| {
                let export = ("default".to_owned(), slot(name.name));
                info.local_exports.push(export);
            }),
            ExportDecl::DefaultFunction { name, .. } | ExportDecl::DefaultValue { name, .. } => {
                let export = ("default".to_owned(), slot(name.name));
                info.local_exports.push(export);
            }
        }
    }
    info
}

impl ModuleInfo {
    /// Returns the index of a request, adding it if it is new.
    fn request(&mut self, from: &ast::ModuleRequest<'_>) -> u32 {
        let owned = |(key, value): &(&str, &str)| ((*key).to_owned(), (*value).to_owned());
        let request = code::ModuleRequest {
            specifier: from.specifier.to_owned(),
            attributes: from.attributes.iter().map(owned).collect(),
            phase: from.phase,
        };
        let index = self.requests.iter().position(|other| *other == request);
        index.unwrap_or_else(|| {
            self.requests.push(request);
            self.requests.len() - 1
        }) as u32
    }
}

/// Compiles code for `eval`. `scopes` and `scope` must be from its analysis.
///
/// The code runs like a function that was created in the environment of the caller, and
/// returns the completion value.
pub fn compile_eval<'a>(
    program: &Program<'a>,
    scopes: &ScopeTree<'a>,
    scope: ScopeId,
) -> Result<CodeBlock> {
    stack::enter(|| compile_eval_program(program, scopes, scope))
}

fn compile_eval_program<'a>(
    program: &Program<'a>,
    scopes: &ScopeTree<'a>,
    scope: ScopeId,
) -> Result<CodeBlock> {
    let slots = env_slots(scopes);
    let mut c = Compiler::new(scopes, &slots, scope, program.strict);
    let completion = c.builder.alloc();
    c.builder.emit(Op::LoadUndefined, &[completion]);
    c.completion = Some(completion);
    c.open_scope(scope);
    for id in &scopes.scope(scope).bindings {
        c.enter_binding(*id);
    }
    let mut globals = Vec::new();
    match c.eval_vars() {
        Some(place) => {
            let mark = c.builder.mark();
            let object = c.read_any(place);
            for (name, _) in scopes.eval_names() {
                let name = c.builder.name(name);
                c.builder.emit(Op::DeclareDynamic, &[object, name]);
            }
            c.builder.release(mark);
        }
        None => {
            let names = scopes.eval_names().iter();
            globals.extend(names.map(|(name, is_function)| Global {
                name: (*name).to_owned(),
                kind: if *is_function {
                    GlobalKind::Function
                } else {
                    GlobalKind::Var
                },
                is_deletable: true,
            }));
        }
    }
    c.hoist_functions(program.body)?;
    c.stmts(program.body)?;
    c.builder.emit(Op::Return, &[completion]);
    let span = Span { start: 0, end: 0 };
    let code = c.finish(CodeKind::Script, String::new(), 0, span)?;
    Ok(CodeBlock { globals, ..code })
}

/// Numbers the captured variables of each scope.
fn env_slots(scopes: &ScopeTree<'_>) -> HashMap<BindingId, u32> {
    let mut slots = HashMap::new();
    for scope in scopes.scopes() {
        let captured = scope.bindings.iter();
        let captured = captured.filter(|id| scopes.binding(**id).captured);
        slots.extend(captured.copied().zip(0..));
    }
    slots
}

/// Compiles one function or the top level of a script.
struct Compiler<'a, 't> {
    scopes: &'t ScopeTree<'a>,
    slots: &'t HashMap<BindingId, u32>,
    /// The scope of this function.
    scope: ScopeId,
    strict: bool,
    /// The classes in sloppy code.
    strict_parts: Vec<(u32, u32)>,
    /// Whether this is the constructor of a class with a parent.
    is_derived: bool,
    flow: Flow,
    /// The register with the coroutine, except for normal functions.
    coroutine: Option<Reg>,
    builder: Builder,
    functions: Vec<CodeBlock>,
    templates: Vec<TemplateStrings>,
    evals: Vec<EvalSite>,
    /// Where the variables of this function that are not captured live.
    registers: HashMap<BindingId, Reg>,
    /// The environments created by the open scopes of this function.
    envs: Vec<(ScopeId, Reg)>,
    /// The `let` and `const` whose declaration has been compiled.
    initialized: HashSet<BindingId>,
    /// Holds the completion value in a script.
    completion: Option<Reg>,
    /// What `break`, `continue` and `return` can lead to or through, from the
    /// outside in.
    control: Vec<Control<'a>>,
    /// The labels in front of the statement being compiled.
    pending_labels: &'a [Ident<'a>],
    /// The register with the list for `using` declarations, inside of a scope with some.
    resources: Option<Reg>,
    /// Where an optional chain goes when it finds `undefined` or `null`.
    chain_exit: Option<Label>,
}

enum Control<'a> {
    Target(JumpTarget<'a>),
    Finally(Finally),
    /// The block of a `try` with a `catch`.
    Catch(Holes),
    /// A `for...of` loop with the registers of its iterator, and where that comes
    /// from in the source.
    Iterator(Reg, u32, Holes),
    /// The same for `for await`.
    AsyncIterator(Reg, u32, Holes),
}

/// The parts of a protected range that its handler does not cover.
///
/// Leaving a loop closes its iterator right there. An exception from that must not
/// reach the handlers that are being left.
type Holes = Vec<(u32, u32)>;

/// A `try` with a `finally` block, while its other blocks are being compiled.
///
/// Every way out of them leads to one copy of the `finally` block. A register
/// tells where to go afterwards.
struct Finally {
    label: Label,
    /// 0 to continue after the statement, 1 to throw `value` again, and from 2 on
    /// an index into `exits`.
    next: Reg,
    /// The exception, or the value to return.
    value: Reg,
    exits: Vec<Exit>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exit {
    /// To a label that belongs to the entry of `control` at `depth`.
    Jump {
        label: Label,
        depth: usize,
    },
    Return,
}

struct JumpTarget<'a> {
    labels: &'a [Ident<'a>],
    break_label: Label,
    /// `None` for anything but a loop.
    continue_label: Option<Label>,
    /// Whether a `break` without a label ends here.
    unlabeled_break: bool,
}

/// What a pattern does with its names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Binds {
    /// Assigns variables that exist already, including those of a `var`.
    Existing,
    /// Gives new variables their first value.
    New,
}

/// Returns what `with_resources` needs for the declaration in the head of a loop.
fn disposal(decl: &VarDecl<'_>, span: Span) -> Option<(u32, bool)> {
    let is_async = decl.kind == VarKind::AwaitUsing;
    decl.kind.is_using().then_some((span.start, is_async))
}

impl From<VarKind> for Binds {
    fn from(kind: VarKind) -> Self {
        match kind {
            VarKind::Var => Self::Existing,
            _ => Self::New,
        }
    }
}

/// Where an identifier leads.
#[derive(Clone, Copy)]
struct Place<'a> {
    name: Ident<'a>,
    location: Location,
    /// `None` for globals that this script does not declare.
    kind: Option<BindingKind>,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Register(Reg),
    Env { env: Reg, slot: u32 },
    Outer { hops: u32, slot: u32 },
    Global,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Initialized,
    Uninitialized,
    /// Needs a check when the code runs.
    Unknown,
}

impl Place<'_> {
    /// Returns the register to use directly for both reading and writing.
    fn plain_register(&self) -> Option<Reg> {
        use BindingKind::*;
        match (self.location, self.state, self.kind) {
            (
                Location::Register(reg),
                State::Initialized,
                Some(Param | Var | Function | Let | CatchParam),
            ) => Some(reg),
            _ => None,
        }
    }
}

impl<'a, 't> Compiler<'a, 't> {
    fn new(
        scopes: &'t ScopeTree<'a>,
        slots: &'t HashMap<BindingId, u32>,
        scope: ScopeId,
        strict: bool,
    ) -> Self {
        Self {
            scopes,
            slots,
            scope,
            strict,
            strict_parts: Vec::new(),
            is_derived: false,
            flow: Flow::Normal,
            coroutine: None,
            builder: Builder::default(),
            functions: Vec::new(),
            templates: Vec::new(),
            evals: Vec::new(),
            registers: HashMap::new(),
            envs: Vec::new(),
            initialized: HashSet::new(),
            completion: None,
            control: Vec::new(),
            pending_labels: &[],
            resources: None,
            chain_exit: None,
        }
    }

    fn finish(
        mut self,
        kind: CodeKind,
        name: String,
        params: u32,
        span: Span,
    ) -> Result<CodeBlock> {
        self.builder.resolve_jumps();
        if self.builder.too_large {
            let kind = CompileErrorKind::FunctionTooLarge;
            return Err(CompileError { kind, span });
        }
        Ok(CodeBlock {
            kind,
            flow: self.flow,
            name,
            strict: self.strict,
            strict_parts: self.strict_parts,
            source: span.start..span.end,
            params,
            has_simple_params: true,
            length: params,
            uses_arguments: false,
            mapped_params: Vec::new(),
            registers: self.builder.registers,
            ics: self.builder.ics,
            code: self.builder.code,
            constants: self.builder.constants,
            functions: self.functions,
            templates: self.templates,
            evals: self.evals,
            globals: Vec::new(),
            module: None,
            handlers: self.builder.handlers,
            positions: self.builder.positions,
        })
    }

    // Functions

    /// Compiles `function` and loads a closure of it into `dst`. `name` is for
    /// functions without one of their own.
    fn closure(&mut self, function: &Function<'a>, name: &str, dst: Reg) -> Result<()> {
        let code = compile_function(function, name, None, self.scopes, self.slots)?;
        self.closure_of(code, dst);
        Ok(())
    }

    fn add_function(&mut self, code: CodeBlock) -> u32 {
        self.functions.push(code);
        self.functions.len() as u32 - 1
    }

    fn closure_of(&mut self, code: CodeBlock, dst: Reg) {
        let index = self.add_function(code);
        let mark = self.builder.mark();
        let env = self.current_env();
        self.builder.emit(Op::NewClosure, &[dst, env, index]);
        self.builder.release(mark);
    }

    /// Like [`Self::closure`], for a method of the object in `home`.
    fn method(&mut self, function: &Function<'a>, name: &str, home: Reg, dst: Reg) -> Result<()> {
        self.closure(function, name, dst)?;
        self.set_home(function.span, dst, home);
        Ok(())
    }

    /// Tells the function whose scope is at `span` which object it is a method of, if
    /// it uses that.
    fn set_home(&mut self, span: Span, function: Reg, home: Reg) {
        let scope = self.scopes.scope_at(span);
        let scope = scope.expect("every function has a scope");
        if self.scopes.lookup(scope, "super").is_some() {
            self.builder.emit(Op::SetHomeObject, &[function, home]);
        }
    }

    /// Returns a register with the innermost environment.
    fn current_env(&mut self) -> Reg {
        if let Some((_, env)) = self.envs.last() {
            return *env;
        }
        let env = self.builder.alloc();
        self.builder.emit(Op::LoadOuterEnv, &[env]);
        env
    }

    // Scopes

    /// Allocates the variables of `scope`, except for those that have a register
    /// already.
    fn open_scope(&mut self, id: ScopeId) {
        let scope = self.scopes.scope(id);
        // Before anything uses temporaries: a `var` relies on its register still
        // being `undefined`.
        for binding_id in &scope.bindings {
            let binding = self.scopes.binding(*binding_id);
            if !binding.captured && !self.registers.contains_key(binding_id) {
                let reg = self.builder.alloc();
                self.registers.insert(*binding_id, reg);
                if scope.kind == ScopeKind::Switch && self.starts_uninitialized(binding) {
                    self.builder.emit(Op::LoadEmpty, &[reg]);
                }
            }
        }
        if scope.has_captures {
            let env = self.builder.alloc();
            let mark = self.builder.mark();
            let parent = self.current_env();
            let bindings = scope.bindings.iter();
            let count = bindings.filter(|id| self.scopes.binding(**id).captured);
            let count = count.count() as u32;
            self.builder.emit(Op::NewEnv, &[env, parent, count]);
            self.builder.release(mark);
            self.envs.push((id, env));
        }
    }

    /// Opens the scope of a block, `for` or `switch`, if it has one.
    fn in_scope(&mut self, span: Span, body: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let Some(id) = self.scopes.scope_at(span) else {
            return body(self);
        };
        let mark = self.builder.mark();
        let envs = self.envs.len();
        self.open_scope(id);
        body(self)?;
        self.envs.truncate(envs);
        self.builder.release(mark);
        Ok(())
    }

    /// Creates the functions declared directly in `stmts`, before any of them
    /// runs. Only the last of several with one name counts.
    fn hoist_functions(&mut self, stmts: impl IntoIterator<Item = &'a Stmt<'a>>) -> Result<()> {
        let functions = stmts
            .into_iter()
            .filter_map(|stmt| match unlabeled(stmt).kind {
                StmtKind::Function(function) => {
                    Some((function.name.expect("declarations have a name"), function))
                }
                StmtKind::Export(ExportDecl::DefaultFunction { name, function }) => {
                    Some((*name, *function))
                }
                _ => None,
            });
        let functions: Vec<_> = functions.collect();
        let last: HashMap<&str, usize> = functions
            .iter()
            .enumerate()
            .map(|(i, (name, _))| (name.name, i))
            .collect();
        for (i, (name, function)) in functions.into_iter().enumerate() {
            if last[name.name] == i {
                if self.is_eval_name(name) {
                    self.define_eval_function(name, function)?;
                    continue;
                }
                let place = self.place(name);
                // For the function of an `export default`, which has no name of its own.
                self.initialize(place, |c, dst| c.closure(function, "default", dst))?;
                self.initialized.extend(self.scopes.resolve(name.span));
            }
        }
        Ok(())
    }

    // Variables that depend on objects

    /// Returns the place of the object for variables that `eval` code adds to the function
    /// around it, or `None` if they are global.
    fn eval_vars(&self) -> Option<Place<'a>> {
        let mut scope = Some(self.scope);
        while let Some(id) = scope {
            if let Some(object) = self.scopes.lookup(id, "var") {
                return Some(self.object_place(object));
            }
            scope = self.scopes.scope(id).parent;
        }
        None
    }

    fn object_place(&self, object: BindingId) -> Place<'a> {
        let span = Span { start: 0, end: 0 };
        self.place_of(object, Ident { name: "with", span })
    }

    /// Whether `eval` code adds this function to the function around it.
    fn is_eval_name(&self, name: Ident<'a>) -> bool {
        let names = self.scopes.eval_names();
        self.completion.is_some()
            && self.scopes.resolve(name.span).is_none()
            && names.iter().any(|(other, _)| *other == name.name)
            && self.eval_vars().is_some()
    }

    fn define_eval_function(&mut self, name: Ident<'a>, function: &Function<'a>) -> Result<()> {
        let mark = self.builder.mark();
        let closure = self.builder.alloc();
        self.closure(function, "", closure)?;
        self.define_eval_var(name, closure);
        self.builder.release(mark);
        Ok(())
    }

    fn define_eval_var(&mut self, name: Ident<'a>, value: Reg) {
        let place = self.eval_vars().expect("the caller checked");
        let object = self.read_any(place);
        let constant = self.builder.name(name.name);
        self.builder
            .emit(Op::DefineNamed, &[object, value, constant]);
    }

    /// Sets the variable of a function in a block that is also visible outside of it.
    fn block_function(&mut self, function: &Function<'a>) {
        let name = function.name.expect("declarations have a name");
        let mark = self.builder.mark();
        if let Some(id) = self.scopes.block_function(function.span) {
            let value = self.read_any(self.place(name));
            let place = self.place_of(id, name);
            self.store(place, value);
        } else if self.scopes.is_eval_block_function(function.span) {
            let value = self.read_any(self.place(name));
            if self.eval_vars().is_some() {
                self.define_eval_var(name, value);
            } else {
                let constant = self.builder.name(name.name);
                self.builder
                    .emit_at(name.span.start, Op::SetGlobal, &[value, constant]);
            }
        }
        self.builder.release(mark);
    }

    fn is_dynamic(&self, name: Ident<'a>) -> bool {
        !self.scopes.dynamic(name.span).is_empty()
    }

    /// Whether assigning the variable throws if it does not exist yet at this point, even if
    /// evaluating the value creates it.
    /// <https://tc39.es/ecma262/#sec-putvalue>
    fn may_be_missing(&self, name: Ident<'a>) -> bool {
        let place = self.place(name);
        self.strict && place.location == Location::Global && place.kind.is_none()
    }

    /// Like [`Self::variable`], for when other code runs before the assignment.
    fn assigned_variable(&mut self, name: Ident<'a>) -> Reference<'a> {
        if self.is_dynamic(name) || !self.may_be_missing(name) {
            return self.variable(name);
        }
        let exists = self.builder.alloc();
        let constant = self.builder.name(name.name);
        let source = name.span.start;
        self.builder
            .emit_at(source, Op::HasGlobal, &[exists, constant]);
        let place = self.place(name);
        Reference::Unresolved { exists, place }
    }

    fn variable(&mut self, name: Ident<'a>) -> Reference<'a> {
        let place = self.place(name);
        if self.is_dynamic(name) {
            let base = self.lookup_dynamic(name, None);
            Reference::Dynamic { base, place }
        } else {
            Reference::Variable(place)
        }
    }

    /// Finds the object that has the variable. The result is empty if there is none, so
    /// that it is an ordinary one. `this` is for what a call passes.
    fn lookup_dynamic(&mut self, name: Ident<'a>, this: Option<Reg>) -> Reg {
        let base = self.builder.alloc();
        let end = self.builder.new_label();
        let constant = self.builder.name(name.name);
        for id in self.scopes.dynamic(name.span) {
            let mark = self.builder.mark();
            let object = self.read_any(self.object_place(*id));
            if let Some(this) = this {
                match self.scopes.binding(*id).kind {
                    BindingKind::WithObject => self.copy(this, object),
                    _ => self.builder.emit(Op::LoadUndefined, &[this]),
                }
            }
            self.builder
                .positions
                .push((self.builder.position(), name.span.start));
            self.builder
                .jump(Op::LookupScope, &[base, object, constant], end);
            self.builder.release(mark);
        }
        self.builder.emit(Op::LoadEmpty, &[base]);
        if let Some(this) = this {
            self.builder.emit(Op::LoadUndefined, &[this]);
        }
        self.builder.bind(end);
        base
    }

    /// Runs `dynamic` if there is an object that has the variable, otherwise `fixed`.
    fn either(
        &mut self,
        base: Reg,
        dynamic: impl FnOnce(&mut Self),
        fixed: impl FnOnce(&mut Self),
    ) {
        let otherwise = self.builder.new_label();
        let end = self.builder.new_label();
        self.builder.jump(Op::JumpIfEmpty, &[base], otherwise);
        dynamic(self);
        self.builder.jump(Op::Jump, &[], end);
        self.builder.bind(otherwise);
        fixed(self);
        self.builder.bind(end);
    }

    fn read_dynamic(&mut self, base: Reg, place: Place<'a>, dst: Reg) {
        let name = self.builder.name(place.name.name);
        let source = place.name.span.start;
        self.either(
            base,
            |c| {
                c.builder
                    .emit_at(source, Op::GetDynamic, &[dst, base, name])
            },
            |c| c.read(place, dst),
        );
    }

    fn write_dynamic(&mut self, base: Reg, place: Place<'a>, value: Reg) {
        let name = self.builder.name(place.name.name);
        let source = place.name.span.start;
        self.either(
            base,
            |c| {
                c.builder
                    .emit_at(source, Op::SetDynamic, &[base, value, name])
            },
            |c| c.write(place, value),
        );
    }

    /// Compiles `name(args)`, where the name is `eval` or depends on objects.
    #[inline(never)]
    fn named_call(
        &mut self,
        name: Ident<'a>,
        args: &'a [Expr<'a>],
        optional: bool,
        source: u32,
        dst: Reg,
    ) -> Result<()> {
        let outer = self.builder.mark();
        let env = self.builder.alloc();
        let callee = self.builder.alloc();
        let this = self.builder.alloc();
        let mark = self.builder.mark();
        let place = self.place(name);
        if self.is_dynamic(name) {
            let base = self.lookup_dynamic(name, Some(this));
            self.read_dynamic(base, place, callee);
        } else {
            self.read(place, callee);
            self.builder.emit(Op::LoadUndefined, &[this]);
        }
        self.builder.release(mark);
        if optional {
            self.exit_chain(callee);
        }
        let eval = self.scopes.eval_at(name.span).filter(|_| !optional);
        let Some((_, rules, strict)) = eval else {
            self.call_with_this(dst, callee, this, args, source)?;
            self.builder.release(outer);
            return Ok(());
        };
        let count = if has_spread(args) {
            self.args_array(args)?;
            u32::MAX
        } else {
            self.args(args)?;
            args.len() as u32
        };
        let current = self.current_env();
        self.copy(env, current);
        let index = self.evals.len() as u32;
        self.evals.push(EvalSite {
            scopes: self.scopes.outer_scopes(name.span),
            rules,
            strict,
        });
        let operands = [dst, callee, env, count, index];
        self.builder.emit_at(source, Op::CallEval, &operands);
        self.builder.release(outer);
        Ok(())
    }

    // Variables

    /// Returns the place of `this` at `span`, or `None` for the global one.
    fn this_place(&self, span: Span) -> Option<Place<'a>> {
        self.scopes.resolve(span)?;
        Some(self.place(Ident { name: "this", span }))
    }

    fn place(&self, name: Ident<'a>) -> Place<'a> {
        let global = Place {
            name,
            location: Location::Global,
            kind: None,
            state: State::Initialized,
        };
        match self.scopes.resolve(name.span) {
            Some(id) => self.place_of(id, name),
            None => global,
        }
    }

    /// Whether using the variable before its declaration ran is an error.
    fn starts_uninitialized(&self, binding: &Binding<'_>) -> bool {
        match binding.kind {
            BindingKind::Let | BindingKind::Const => true,
            BindingKind::Param => self.scopes.scope(binding.scope).has_param_expressions,
            BindingKind::This => {
                let kind = self.scopes.scope(binding.scope).kind;
                kind == ScopeKind::Function(FunctionKind::DerivedConstructor)
            }
            _ => false,
        }
    }

    /// Returns the place of a variable that `name` refers to.
    fn place_of(&self, id: BindingId, name: Ident<'a>) -> Place<'a> {
        let binding = self.scopes.binding(id);
        let kind = Some(binding.kind);
        if binding.scope == ScopeTree::SCRIPT {
            return Place {
                name,
                location: Location::Global,
                kind,
                state: State::Initialized,
            };
        }
        let env = self.envs.iter().find(|(scope, _)| *scope == binding.scope);
        let location = match (binding.captured, env) {
            (false, _) => Location::Register(self.registers[&id]),
            (true, Some((_, env))) => Location::Env {
                env: *env,
                slot: self.slots[&id],
            },
            (true, None) => Location::Outer {
                hops: self.hops(binding.scope),
                slot: self.slots[&id],
            },
        };
        let state = if !self.starts_uninitialized(binding) {
            State::Initialized
        } else if matches!(location, Location::Outer { .. })
            || self.scopes.scope(binding.scope).kind == ScopeKind::Switch
            || binding.kind == BindingKind::This
        {
            State::Unknown
        } else if self.initialized.contains(&id) {
            State::Initialized
        } else {
            State::Uninitialized
        };
        Place {
            name,
            location,
            kind,
            state,
        }
    }

    /// Counts the environments between the one this function was created in and
    /// the one of `target`.
    fn hops(&self, target: ScopeId) -> u32 {
        let mut hops = 0;
        let mut scope = self.scopes.scope(self.scope).parent;
        while let Some(id) = scope
            && id != target
        {
            let current = self.scopes.scope(id);
            hops += u32::from(current.has_captures);
            scope = current.parent;
        }
        hops
    }

    fn check_initialized(&mut self, place: Place<'a>, value: Reg) {
        if place.state == State::Unknown {
            let name = self.builder.name(place.name.name);
            let source = place.name.span.start;
            self.builder
                .emit_at(source, Op::CheckInitialized, &[value, name]);
        }
    }

    /// Emits a throw if `place` is certainly uninitialized. Returns whether it
    /// is.
    fn throw_uninitialized(&mut self, place: Place<'a>) -> bool {
        let uninitialized = place.state == State::Uninitialized;
        if uninitialized {
            let name = self.builder.name(place.name.name);
            let source = place.name.span.start;
            self.builder
                .emit_at(source, Op::ThrowUninitialized, &[name]);
        }
        uninitialized
    }

    /// Loads the variable into `dst`.
    fn read(&mut self, place: Place<'a>, dst: Reg) {
        if self.throw_uninitialized(place) {
            return;
        }
        match place.location {
            Location::Register(reg) => {
                self.check_initialized(place, reg);
                self.copy(dst, reg);
                return;
            }
            Location::Env { env, slot } => self.builder.emit(Op::GetEnv, &[dst, env, slot]),
            Location::Outer { hops, slot } => self.builder.emit(Op::GetOuter, &[dst, hops, slot]),
            Location::Global => {
                let name = self.builder.name(place.name.name);
                let source = place.name.span.start;
                self.builder.emit_at(source, Op::GetGlobal, &[dst, name]);
                return;
            }
        }
        if place.kind == Some(BindingKind::Import) {
            let name = self.builder.name(place.name.name);
            let source = place.name.span.start;
            self.builder
                .emit_at(source, Op::LoadImport, &[dst, dst, name]);
        }
        self.check_initialized(place, dst);
    }

    /// Returns a register with the value of the variable, its own if possible.
    fn read_any(&mut self, place: Place<'a>) -> Reg {
        if let Location::Register(reg) = place.location
            && place.state != State::Uninitialized
        {
            self.check_initialized(place, reg);
            return reg;
        }
        let dst = self.builder.alloc();
        self.read(place, dst);
        dst
    }

    /// Assigns to a variable that is already declared.
    fn write(&mut self, place: Place<'a>, value: Reg) {
        if self.throw_uninitialized(place) {
            return;
        }
        if place.state == State::Unknown {
            let mark = self.builder.mark();
            self.read_any(place);
            self.builder.release(mark);
        }
        match place.kind {
            // The runtime handles global constants, as another script may have
            // declared them.
            Some(BindingKind::Const) if place.location != Location::Global => {
                self.throw_const_assign(place);
            }
            Some(BindingKind::Import) => self.throw_const_assign(place),
            Some(BindingKind::FunctionName) => {
                if self.strict {
                    self.throw_const_assign(place);
                }
            }
            _ => self.store(place, value),
        }
    }

    fn throw_const_assign(&mut self, place: Place<'a>) {
        let name = self.builder.name(place.name.name);
        let source = place.name.span.start;
        self.builder.emit_at(source, Op::ThrowConstAssign, &[name]);
    }

    fn store(&mut self, place: Place<'a>, value: Reg) {
        match place.location {
            Location::Register(reg) => self.copy(reg, value),
            Location::Env { env, slot } => self.builder.emit(Op::SetEnv, &[env, slot, value]),
            Location::Outer { hops, slot } => {
                self.builder.emit(Op::SetOuter, &[hops, slot, value]);
            }
            Location::Global => {
                let name = self.builder.name(place.name.name);
                let source = place.name.span.start;
                self.builder.emit_at(source, Op::SetGlobal, &[value, name]);
            }
        }
    }

    /// Gives a variable its first value, which `value` loads into a register.
    fn initialize(
        &mut self,
        place: Place<'a>,
        value: impl FnOnce(&mut Self, Reg) -> Result<()>,
    ) -> Result<()> {
        if let Location::Register(reg) = place.location
            && place.state != State::Unknown
        {
            // Nothing can read the variable before this completes. With a check
            // at run time that is not certain, as an intermediate value would
            // pass for an initialized variable.
            return value(self, reg);
        }
        let mark = self.builder.mark();
        let temp = self.builder.alloc();
        value(self, temp)?;
        if place.location == Location::Global {
            let name = self.builder.name(place.name.name);
            let source = place.name.span.start;
            self.builder.emit_at(source, Op::InitGlobal, &[temp, name]);
        } else {
            self.store(place, temp);
        }
        self.builder.release(mark);
        Ok(())
    }

    fn copy(&mut self, dst: Reg, src: Reg) {
        if dst != src {
            self.builder.emit(Op::Move, &[dst, src]);
        }
    }

    // Statements

    fn stmts(&mut self, stmts: &'a [Stmt<'a>]) -> Result<()> {
        let kinds = stmts.iter().filter_map(|stmt| match &stmt.kind {
            StmtKind::Var(decl) if decl.kind.is_using() => Some((decl.kind, stmt.span.start)),
            _ => None,
        });
        let mut disposal = None;
        for (kind, source) in kinds {
            // One `await using` makes everything wait.
            let is_async = kind == VarKind::AwaitUsing;
            let (_, was_async) = disposal.unwrap_or((source, false));
            disposal = Some((source, is_async || was_async));
        }
        self.with_resources(disposal, |c| stmts.iter().try_for_each(|stmt| c.stmt(stmt)))
    }

    /// Compiles code with `using` declarations, and disposes of their values at the end.
    /// `disposal` is where in the source an error from that belongs, and whether to wait.
    /// Does nothing more than `body` if that is `None`.
    fn with_resources(
        &mut self,
        disposal: Option<(u32, bool)>,
        body: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let Some((source, is_async)) = disposal else {
            return body(self);
        };
        let mark = self.builder.mark();
        let list = self.builder.alloc();
        self.builder.emit(Op::NewResources, &[list]);
        // Like a `finally` block.
        let label = self.builder.new_label();
        let (next, value) = (self.builder.alloc(), self.builder.alloc());
        self.control.push(Control::Finally(Finally {
            label,
            next,
            value,
            exits: Vec::new(),
        }));
        let start = self.builder.position();
        let outer = self.resources.replace(list);
        body(self)?;
        self.resources = outer;
        let exits = self.finish_protected(start);

        if is_async {
            let result = self.builder.alloc();
            self.builder.alloc();
            let (again, done) = (self.builder.new_label(), self.builder.new_label());
            self.builder.bind(again);
            let position = self.builder.position();
            self.builder.positions.push((position, source));
            self.builder
                .jump(Op::DisposeNext, &[result, next, list], done);
            let operands = [result, result, self.coroutine()];
            self.builder.emit_at(source, Op::AwaitCatch, &operands);
            self.builder.emit(Op::DisposeResult, &[next, result]);
            self.builder.jump(Op::Loop, &[], again);
            self.builder.bind(done);
        } else {
            self.builder.emit_at(source, Op::Dispose, &[next, list]);
        }
        self.leave_finally(next, value, exits, source);
        self.builder.release(mark);
        Ok(())
    }

    /// Ends the blocks before a `finally` block, which comes next. Returns the ways out of
    /// them.
    fn finish_protected(&mut self, start: u32) -> Vec<Exit> {
        // The way in without an exception, then the one with an exception.
        let Some(Control::Finally(Finally {
            label,
            next,
            value,
            exits,
        })) = self.control.pop()
        else {
            unreachable!("nested statements remove their entries");
        };
        self.builder.emit(Op::LoadInt, &[next, 0]);
        self.builder.jump(Op::Jump, &[], label);
        let end = self.builder.position();
        self.builder.handle(start, end, &[], value);
        self.builder.emit(Op::LoadInt, &[next, 1]);
        self.builder.bind(label);
        exits
    }

    /// Goes on after a `finally` block.
    fn leave_finally(&mut self, next: Reg, value: Reg, exits: Vec<Exit>, source: u32) {
        self.when(next, 1, |c| {
            c.builder.emit_at(source, Op::Throw, &[value]);
        });
        for (exit, index) in exits.into_iter().zip(2..) {
            self.when(next, index, |c| c.leave(exit, Some(value)));
        }
    }

    fn stmt(&mut self, stmt: &'a Stmt<'a>) -> Result<()> {
        check_depth(stmt.span)?;
        let mark = self.builder.mark();
        let labels = std::mem::take(&mut self.pending_labels);
        // These have the value `undefined` unless something in them has another.
        // For the others the previous value stays.
        if let Some(completion) = self.completion
            && matches!(
                stmt.kind,
                StmtKind::If { .. }
                    | StmtKind::While { .. }
                    | StmtKind::DoWhile { .. }
                    | StmtKind::For(_)
                    | StmtKind::ForIn(_)
                    | StmtKind::Switch { .. }
                    | StmtKind::Try(_)
                    | StmtKind::With { .. }
            )
        {
            self.builder.emit(Op::LoadUndefined, &[completion]);
        }
        match &stmt.kind {
            // Function declarations are hoisted.
            StmtKind::Empty | StmtKind::Debugger => {}
            StmtKind::Function(function) => self.block_function(function),
            StmtKind::Expr(expr) => match self.completion {
                Some(completion) => self.expr(expr, completion)?,
                None => self.effect(expr)?,
            },
            StmtKind::Var(decl) => self.var_decl(decl)?,
            StmtKind::Import(_) => {}
            StmtKind::Export(export) => match export {
                // Functions are created before anything runs.
                ExportDecl::All { .. }
                | ExportDecl::From { .. }
                | ExportDecl::Names(_)
                | ExportDecl::DefaultFunction { .. } => {}
                ExportDecl::Declaration(stmt) | ExportDecl::DefaultDeclaration(stmt) => {
                    self.stmt(stmt)?;
                }
                ExportDecl::DefaultValue { name, value } => {
                    self.initialize_new(*name, |c, dst| c.named_expr(value, "default", dst))?;
                }
            },
            StmtKind::Class(class) => {
                let name = class.name.expect("declarations have a name");
                self.initialize_new(name, |c, dst| c.class(class, ClassName::Known(""), dst))?;
            }
            StmtKind::Block(body) => self.in_scope(stmt.span, |c| {
                c.hoist_functions(*body)?;
                c.stmts(body)
            })?,
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                let end = self.builder.new_label();
                let otherwise = self.builder.new_label();
                self.jump_if(test, otherwise, false)?;
                self.stmt(consequent)?;
                if let Some(alternate) = alternate {
                    self.builder.jump(Op::Jump, &[], end);
                    self.builder.bind(otherwise);
                    self.stmt(alternate)?;
                } else {
                    self.builder.bind(otherwise);
                }
                self.builder.bind(end);
            }
            StmtKind::While { test, body } => self.loop_(labels, |c, start, target| {
                c.builder.bind(start);
                c.jump_if(test, target.break_label, false)?;
                c.loop_body(body, target)
            })?,
            StmtKind::DoWhile { body, test } => self.loop_(labels, |c, start, target| {
                let end = target.break_label;
                c.builder.bind(start);
                c.loop_body(body, target)?;
                c.jump_if(test, end, false)
            })?,
            StmtKind::For(for_) => {
                self.in_scope(stmt.span, |c| c.for_(for_, stmt.span, labels))?;
            }
            StmtKind::ForIn(for_) => {
                self.in_scope(stmt.span, |c| c.for_in(for_, stmt.span, labels))?
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                let value = self.builder.alloc();
                self.expr(discriminant, value)?;
                self.in_scope(stmt.span, |c| c.switch(value, cases, stmt.span, labels))?;
            }
            StmtKind::Return(value) => {
                let value = match value {
                    Some(value) if self.flow == Flow::AsyncGenerator => {
                        let result = self.builder.alloc();
                        self.expr(value, result)?;
                        self.await_(result, result, value.span.start);
                        Some(result)
                    }
                    Some(value) => Some(self.any(value)?),
                    None => None,
                };
                self.leave(Exit::Return, value);
            }
            StmtKind::Throw(value) => {
                let value = self.any(value)?;
                self.builder.emit_at(stmt.span.start, Op::Throw, &[value]);
            }
            StmtKind::Try(try_) => self.try_(try_, stmt.span)?,
            StmtKind::With { object, body } => {
                let value = self.any(object)?;
                self.in_scope(stmt.span, |c| {
                    let scope = c.scopes.scope_at(stmt.span).expect("it has a scope");
                    let id = c.scopes.lookup(scope, "with").expect("it has the object");
                    c.initialize(c.object_place(id), |c, dst| {
                        c.builder
                            .emit_at(object.span.start, Op::ToObject, &[dst, value]);
                        Ok(())
                    })?;
                    c.stmt(body)
                })?;
            }
            StmtKind::Break(label) => {
                let exit = self.find_target(|target| {
                    let found = match label {
                        Some(label) => target.has_label(label),
                        None => target.unlabeled_break,
                    };
                    found.then_some(target.break_label)
                });
                self.leave(exit, None);
            }
            StmtKind::Continue(label) => {
                let exit = self.find_target(|target| {
                    let found = label.as_ref().is_none_or(|label| target.has_label(label));
                    target.continue_label.filter(|_| found)
                });
                self.leave(exit, None);
            }
            StmtKind::Labeled { labels, body } => self.labeled(labels, body)?,
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Finds the innermost target for which `label` returns something.
    fn find_target(&self, label: impl Fn(&JumpTarget<'a>) -> Option<Label>) -> Exit {
        let mut entries = self.control.iter().enumerate().rev();
        let exit = entries.find_map(|(depth, entry)| match entry {
            Control::Target(target) => label(target).map(|label| Exit::Jump { label, depth }),
            _ => None,
        });
        exit.expect("the parser checked the target")
    }

    /// Goes to `exit`, through the `finally` blocks on the way. `value` is what to
    /// return, `None` for `undefined`.
    fn leave(&mut self, exit: Exit, value: Option<Reg>) {
        let outermost = match exit {
            Exit::Jump { depth, .. } => depth,
            Exit::Return => 0,
        };
        // The protected ranges that this leaves, with where it does.
        let mut left = Vec::new();
        let mut finally = None;
        for index in (outermost..self.control.len()).rev() {
            match &self.control[index] {
                Control::Target(_) => {}
                Control::Catch(_) => left.push((index, self.builder.position())),
                Control::Iterator(iterator, source, _) => {
                    let (iterator, source) = (*iterator, *source);
                    left.push((index, self.builder.position()));
                    self.builder.emit_at(source, Op::IteratorClose, &[iterator]);
                }
                Control::AsyncIterator(iterator, source, _) => {
                    let (iterator, source) = (*iterator, *source);
                    left.push((index, self.builder.position()));
                    self.close_async(iterator, source);
                }
                Control::Finally(_) => {
                    finally = Some(index);
                    break;
                }
            }
        }
        match finally {
            Some(index) => self.enter_finally(index, exit, value),
            None => match (exit, value) {
                (Exit::Jump { label, .. }, _) => self.builder.jump(Op::Jump, &[], label),
                (Exit::Return, value) => self.return_(value),
            },
        }
        let end = self.builder.position();
        for (index, start) in left {
            if let Control::Catch(holes)
            | Control::Iterator(_, _, holes)
            | Control::AsyncIterator(_, _, holes) = &mut self.control[index]
            {
                holes.push((start, end));
            }
        }
    }

    /// Returns from the function. No handler of this function covers this.
    fn return_(&mut self, value: Option<Reg>) {
        if self.flow == Flow::Async {
            let mark = self.builder.mark();
            let value = value.unwrap_or_else(|| {
                let none = self.builder.alloc();
                self.builder.emit(Op::LoadUndefined, &[none]);
                none
            });
            let promise = self.builder.alloc();
            let operands = [promise, self.coroutine(), value];
            self.builder.emit(Op::AsyncReturn, &operands);
            self.builder.emit(Op::Return, &[promise]);
            self.builder.release(mark);
            return;
        }
        if !self.is_derived {
            match value {
                Some(value) => self.builder.emit(Op::Return, &[value]),
                None => self.builder.emit(Op::ReturnUndefined, &[]),
            }
            return;
        }
        let mark = self.builder.mark();
        let result = self.builder.alloc();
        let value = value.unwrap_or_else(|| {
            self.builder.emit(Op::LoadUndefined, &[result]);
            result
        });
        let this = self.scopes.lookup(self.scope, "this");
        let this = this.expect("such constructors always have it");
        let span = Span { start: 0, end: 0 };
        let this = self.read_unchecked(self.place_of(this, Ident { name: "this", span }));
        // There is no expression to report, so take the last one before this.
        let source = self.builder.positions.last().map_or(0, |last| last.1);
        self.builder
            .emit_at(source, Op::ConstructorResult, &[result, value, this]);
        self.builder.emit(Op::Return, &[result]);
        self.builder.release(mark);
    }

    // Functions that stop in the middle

    fn coroutine(&self) -> Reg {
        self.coroutine.expect("only such functions get here")
    }

    fn await_(&mut self, dst: Reg, value: Reg, source: u32) {
        let operands = [dst, value, self.coroutine()];
        self.builder.emit_at(source, Op::Await, &operands);
    }

    /// Closes the iterator of a `for await` loop, and waits for that.
    fn close_async(&mut self, iterator: Reg, source: u32) {
        let mark = self.builder.mark();
        let result = self.builder.alloc();
        let end = self.builder.new_label();
        self.builder
            .emit_at(source, Op::AsyncIteratorClose, &[result, iterator]);
        self.builder.jump(Op::JumpIfEmpty, &[result], end);
        self.await_(result, result, source);
        self.builder
            .emit_at(source, Op::CheckIteratorResult, &[result]);
        self.builder.bind(end);
        self.builder.release(mark);
    }

    /// Returns the value in `value` from the function, as asked by the caller of a
    /// generator.
    fn return_early(&mut self, value: Reg, source: u32) {
        if self.flow == Flow::AsyncGenerator {
            self.await_(value, value, source);
        }
        self.leave(Exit::Return, Some(value));
    }

    #[inline(never)]
    fn yield_(&mut self, value: Option<&Expr<'a>>, source: u32, dst: Reg) -> Result<()> {
        let received = self.builder.alloc();
        let returns = self.builder.alloc();
        match value {
            Some(value) => self.expr(value, received)?,
            None => self.builder.emit(Op::LoadUndefined, &[received]),
        }
        if self.flow == Flow::AsyncGenerator {
            self.await_(received, received, source);
        }
        let operands = [received, received, self.coroutine()];
        self.builder.emit_at(source, Op::Yield, &operands);
        let end = self.builder.new_label();
        self.builder.jump(Op::JumpIfFalse, &[returns], end);
        self.return_early(received, source);
        self.builder.bind(end);
        self.copy(dst, received);
        Ok(())
    }

    /// Compiles `yield* value`.
    /// <https://tc39.es/ecma262/#sec-generator-function-definitions-runtime-semantics-evaluation>
    #[inline(never)]
    fn delegate(&mut self, value: &Expr<'a>, source: u32, dst: Reg) -> Result<()> {
        let is_async = self.flow == Flow::AsyncGenerator;
        let iterable = self.builder.alloc();
        self.expr(value, iterable)?;
        let iterator = if is_async {
            self.get_async_iterator(iterable, source)
        } else {
            self.get_iterator(iterable, source)
        };
        // What comes in from the caller, with how.
        let received = self.builder.alloc();
        let mode = self.builder.alloc();
        self.builder.emit(Op::LoadUndefined, &[received]);
        self.builder.emit(Op::LoadInt, &[mode, 0]);
        let start = self.builder.new_label();
        let end = self.builder.new_label();
        self.builder.bind(start);
        let result = self.builder.alloc();
        let missing = self.builder.alloc();
        self.builder
            .emit_at(source, Op::DelegateCall, &[result, iterator, received]);
        self.when(missing, 1, |c| c.return_early(received, source));
        if is_async {
            self.when(missing, 2, |c| {
                c.close_async(iterator, source);
                c.builder.emit_at(source, Op::ThrowNoThrowMethod, &[]);
            });
            self.await_(result, result, source);
        }
        let output = self.builder.alloc();
        let done = self.builder.alloc();
        let operands = [output, result, u32::from(is_async)];
        self.builder.emit_at(source, Op::DelegateResult, &operands);
        let goes_on = self.builder.new_label();
        self.builder.jump(Op::JumpIfFalse, &[done], goes_on);
        self.when(mode, 1, |c| c.leave(Exit::Return, Some(output)));
        self.copy(dst, output);
        self.builder.jump(Op::Jump, &[], end);
        self.builder.bind(goes_on);
        let operands = [received, output, self.coroutine()];
        self.builder.emit_at(source, Op::YieldDelegate, &operands);
        if is_async {
            // Waits for a value to return first. If that fails, it is thrown instead.
            self.when(mode, 1, |c| {
                let operands = [received, received, c.coroutine()];
                c.builder.emit_at(source, Op::AwaitCatch, &operands);
                c.when(mode, 0, |c| c.builder.emit(Op::LoadInt, &[mode, 1]));
            });
        }
        self.builder.jump(Op::Loop, &[], start);
        self.builder.bind(end);
        Ok(())
    }

    fn get_async_iterator(&mut self, iterable: Reg, source: u32) -> Reg {
        let iterator = self.builder.alloc();
        self.builder.alloc();
        self.builder.alloc();
        self.builder
            .emit_at(source, Op::GetAsyncIterator, &[iterator, iterable]);
        iterator
    }

    /// Returns a register with the variable, which may be uninitialized.
    fn read_unchecked(&mut self, place: Place<'a>) -> Reg {
        let state = State::Initialized;
        self.read_any(Place { state, ..place })
    }

    /// Runs the `finally` block at `index` on the way to `exit`.
    fn enter_finally(&mut self, index: usize, exit: Exit, value: Option<Reg>) {
        let Control::Finally(finally) = &mut self.control[index] else {
            unreachable!("the caller checked");
        };
        let known = finally.exits.iter().position(|known| *known == exit);
        let index = known.unwrap_or_else(|| {
            finally.exits.push(exit);
            finally.exits.len() - 1
        });
        let (label, next, slot) = (finally.label, finally.next, finally.value);
        match value {
            Some(value) => self.copy(slot, value),
            None if exit == Exit::Return => self.builder.emit(Op::LoadUndefined, &[slot]),
            None => {}
        }
        self.builder.emit(Op::LoadInt, &[next, index as u32 + 2]);
        self.builder.jump(Op::Jump, &[], label);
    }

    fn try_(&mut self, try_: &'a Try<'a>, span: Span) -> Result<()> {
        let finally = try_.finalizer.as_ref().map(|finalizer| {
            let label = self.builder.new_label();
            let (next, value) = (self.builder.alloc(), self.builder.alloc());
            self.control.push(Control::Finally(Finally {
                label,
                next,
                value,
                exits: Vec::new(),
            }));
            (finalizer, next, value)
        });

        let start = self.builder.position();
        if try_.handler.is_some() {
            self.control.push(Control::Catch(Vec::new()));
        }
        self.stmt(&try_.block)?;
        if let Some(handler) = &try_.handler {
            let Some(Control::Catch(holes)) = self.control.pop() else {
                unreachable!("nested statements remove their entries");
            };
            let after = self.builder.new_label();
            let end = self.builder.position();
            self.builder.jump(Op::Jump, &[], after);
            let mark = self.builder.mark();
            let exception = self.builder.alloc();
            self.builder.handle(start, end, &holes, exception);
            // What the first block did so far does not count.
            if let Some(completion) = self.completion {
                self.builder.emit(Op::LoadUndefined, &[completion]);
            }
            self.in_scope(handler.span, |c| {
                if let Some(param) = &handler.param {
                    c.bind(param, exception, Binds::New)?;
                }
                // The body only has a scope of its own if the parameter contains
                // expressions.
                let param = handler.param.filter(Pattern::has_expressions);
                let body = |c: &mut Self| {
                    c.hoist_functions(handler.body)?;
                    c.stmts(handler.body)
                };
                match param {
                    Some(param) => c.in_scope(param.span(), body),
                    None => body(c),
                }
            })?;
            self.builder.release(mark);
            self.builder.bind(after);
        }
        let Some((finalizer, next, value)) = finally else {
            return Ok(());
        };

        let exits = self.finish_protected(start);

        // The block does not change the completion value, unless it is left early.
        let saved = self.completion.map(|completion| {
            let saved = self.builder.alloc();
            self.builder.emit(Op::Move, &[saved, completion]);
            self.builder.emit(Op::LoadUndefined, &[completion]);
            (completion, saved)
        });
        self.stmt(finalizer)?;
        if let Some((completion, saved)) = saved {
            self.builder.emit(Op::Move, &[completion, saved]);
        }

        self.leave_finally(next, value, exits, span.start);
        Ok(())
    }

    /// Compiles `body` to run only if `reg` is `expected`.
    fn when(&mut self, reg: Reg, expected: u32, body: impl FnOnce(&mut Self)) {
        let mark = self.builder.mark();
        let end = self.builder.new_label();
        let (number, equal) = (self.builder.alloc(), self.builder.alloc());
        self.builder.emit(Op::LoadInt, &[number, expected]);
        self.builder.emit(Op::StrictEq, &[equal, reg, number]);
        self.builder.jump(Op::JumpIfFalse, &[equal], end);
        self.builder.release(mark);
        body(self);
        self.builder.bind(end);
    }

    fn labeled(&mut self, labels: &'a [Ident<'a>], body: &'a Stmt<'a>) -> Result<()> {
        let is_loop = matches!(
            body.kind,
            StmtKind::While { .. }
                | StmtKind::DoWhile { .. }
                | StmtKind::For(_)
                | StmtKind::ForIn(_)
        );
        if is_loop {
            self.pending_labels = labels;
            return self.stmt(body);
        }
        let end = self.builder.new_label();
        self.control.push(Control::Target(JumpTarget {
            labels,
            break_label: end,
            continue_label: None,
            unlabeled_break: false,
        }));
        self.stmt(body)?;
        self.control.pop();
        self.builder.bind(end);
        Ok(())
    }

    fn var_decl(&mut self, decl: &VarDecl<'a>) -> Result<()> {
        for Declarator { target, init } in decl.declarators {
            let Some(name) = target.as_ident() else {
                let mark = self.builder.mark();
                // A copy, as the pattern may assign a variable in the value.
                let value = self.builder.alloc();
                let init = init.as_ref().expect("patterns have an initializer");
                self.expr(init, value)?;
                self.bind(target, value, Binds::from(decl.kind))?;
                self.builder.release(mark);
                continue;
            };
            if decl.kind == VarKind::Var {
                if let Some(init) = init {
                    self.assign(name, init, true)?;
                }
                continue;
            }
            if decl.kind.is_using() {
                let mark = self.builder.mark();
                let value = self.builder.alloc();
                let init = init.as_ref().expect("the parser checked");
                self.named_expr(init, name.name, value)?;
                self.add_resource(decl.kind, value, name.span.start);
                self.bind(target, value, Binds::New)?;
                self.builder.release(mark);
                continue;
            }
            self.initialize_new(name, |c, dst| match init {
                Some(init) => c.named_expr(init, name.name, dst),
                None => {
                    c.builder.emit(Op::LoadUndefined, &[dst]);
                    Ok(())
                }
            })?;
        }
        Ok(())
    }

    fn add_resource(&mut self, kind: VarKind, value: Reg, source: u32) {
        let list = self.resources.expect("the scope has a list");
        let is_async = u32::from(kind == VarKind::AwaitUsing);
        self.builder
            .emit_at(source, Op::AddResource, &[list, value, is_async]);
    }

    /// Gives a new variable its first value, after which it can be used.
    fn initialize_new(
        &mut self,
        name: Ident<'a>,
        value: impl FnOnce(&mut Self, Reg) -> Result<()>,
    ) -> Result<()> {
        let place = self.place(name);
        self.initialize(place, value)?;
        self.initialized.extend(self.scopes.resolve(name.span));
        Ok(())
    }

    // Patterns

    /// Takes `value` apart. It must not be in the register of a variable that the
    /// pattern assigns.
    fn bind(&mut self, pattern: &Pattern<'a>, value: Reg, binds: Binds) -> Result<()> {
        check_depth(pattern.span())?;
        let mark = self.builder.mark();
        match pattern {
            Pattern::Ident(name) if binds == Binds::New => {
                self.initialize_new(*name, |c, dst| {
                    c.copy(dst, value);
                    Ok(())
                })?;
            }
            Pattern::Ident(name) => {
                let reference = self.variable(*name);
                self.write_reference(reference, value);
            }
            Pattern::Member(member) => {
                let reference = self.reference(Target::Member(*member), &[], false)?;
                self.write_reference(reference, value);
            }
            Pattern::Array(pattern) => self.array_pattern(pattern, value, binds)?,
            Pattern::Object(pattern) => self.object_pattern(pattern, value, binds)?,
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Binds one part of a pattern. `load` loads its value into a register.
    fn bind_element(
        &mut self,
        element: &PatternElement<'a>,
        binds: Binds,
        load: impl FnOnce(&mut Self, Reg),
    ) -> Result<()> {
        let PatternElement { target, default } = element;
        let mark = self.builder.mark();
        let name = target.as_ident();
        let load_with_default = |c: &mut Self, dst: Reg| {
            load(c, dst);
            c.default(default.as_ref(), name, dst)
        };
        match target {
            Pattern::Ident(name) if binds == Binds::New => {
                self.initialize_new(*name, load_with_default)?;
            }
            // Where to assign is settled before the value is there.
            Pattern::Member(member) => {
                let later = default.as_slice();
                let reference = self.reference(Target::Member(*member), later, false)?;
                let value = self.builder.alloc();
                load_with_default(self, value)?;
                self.write_reference(reference, value);
            }
            Pattern::Ident(name) if self.is_dynamic(*name) || self.may_be_missing(*name) => {
                let reference = self.assigned_variable(*name);
                let value = self.builder.alloc();
                load_with_default(self, value)?;
                self.write_reference(reference, value);
            }
            _ => {
                let value = self.builder.alloc();
                load_with_default(self, value)?;
                self.bind(target, value, binds)?;
            }
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Replaces `value` by the default if it is `undefined`.
    fn default(
        &mut self,
        default: Option<&Expr<'a>>,
        name: Option<Ident<'a>>,
        value: Reg,
    ) -> Result<()> {
        if let Some(default) = default {
            let end = self.builder.new_label();
            self.builder.jump(Op::JumpIfNotUndefined, &[value], end);
            let name = name.map_or("", |name| name.name);
            self.named_expr(default, name, value)?;
            self.builder.bind(end);
        }
        Ok(())
    }

    /// Allocates the registers of an iterator over `iterable`.
    fn get_iterator(&mut self, iterable: Reg, source: u32) -> Reg {
        let iterator = self.builder.alloc();
        self.builder.alloc();
        self.builder.alloc();
        self.builder
            .emit_at(source, Op::GetIterator, &[iterator, iterable]);
        iterator
    }

    fn array_pattern(
        &mut self,
        pattern: &ArrayPattern<'a>,
        value: Reg,
        binds: Binds,
    ) -> Result<()> {
        let source = pattern.span.start;
        let iterator = self.get_iterator(value, source);
        // A `yield` in the pattern can return from here.
        self.control
            .push(Control::Iterator(iterator, source, Vec::new()));
        let start = self.builder.position();
        for element in pattern.elements {
            match element {
                Some(element) => self.bind_element(element, binds, |c, dst| {
                    c.builder
                        .emit_at(source, Op::IteratorStep, &[dst, iterator]);
                })?,
                None => {
                    let mark = self.builder.mark();
                    let ignored = self.builder.alloc();
                    self.builder
                        .emit_at(source, Op::IteratorStep, &[ignored, iterator]);
                    self.builder.release(mark);
                }
            }
        }
        if let Some(target) = pattern.rest {
            let default = None;
            let element = PatternElement { target, default };
            self.bind_element(&element, binds, |c, dst| {
                c.builder
                    .emit_at(source, Op::IteratorRest, &[dst, iterator]);
            })?;
        }
        let Some(Control::Iterator(_, _, holes)) = self.control.pop() else {
            unreachable!("expressions remove their entries");
        };
        let end = self.builder.position();
        self.builder.emit_at(source, Op::IteratorClose, &[iterator]);
        self.abandon_on_exception(iterator, start, end, &holes, source, false);
        Ok(())
    }

    /// Makes exceptions between `start` and `end` close the iterator. The code
    /// before this continues after it.
    fn abandon_on_exception(
        &mut self,
        iterator: Reg,
        start: u32,
        end: u32,
        holes: &[(u32, u32)],
        source: u32,
        is_async: bool,
    ) {
        let after = self.builder.new_label();
        self.builder.jump(Op::Jump, &[], after);
        let mark = self.builder.mark();
        let exception = self.builder.alloc();
        self.builder.handle(start, end, holes, exception);
        if is_async {
            let result = self.builder.alloc();
            let ignored = self.builder.alloc();
            self.builder.alloc();
            let end = self.builder.new_label();
            self.builder
                .emit_at(source, Op::AsyncIteratorAbandon, &[result, iterator]);
            self.builder.jump(Op::JumpIfEmpty, &[result], end);
            let operands = [ignored, result, self.coroutine()];
            self.builder.emit_at(source, Op::AwaitCatch, &operands);
            self.builder.bind(end);
        } else {
            self.builder
                .emit_at(source, Op::IteratorAbandon, &[iterator]);
        }
        self.builder.emit_at(source, Op::Throw, &[exception]);
        self.builder.release(mark);
        self.builder.bind(after);
    }

    fn object_pattern(
        &mut self,
        pattern: &ObjectPattern<'a>,
        object: Reg,
        binds: Binds,
    ) -> Result<()> {
        self.builder
            .emit_at(pattern.span.start, Op::CheckObject, &[object]);
        // For the rest, which has all other properties, the keys have to stay.
        let count = pattern.properties.len() as u32;
        let first_key = self.builder.mark();
        if pattern.rest.is_some() {
            for _ in 0..count {
                self.builder.alloc();
            }
        }
        for (property, index) in pattern.properties.iter().zip(0..) {
            let PatternProperty { key, element } = property;
            let source = element.target.span().start;
            let mark = self.builder.mark();
            if pattern.rest.is_none()
                && let PropertyKey::Name(name) = key
            {
                let name = self.builder.name(name);
                self.bind_element(element, binds, |c, dst| {
                    c.builder
                        .emit_at(source, Op::GetNamed, &[dst, object, name]);
                })?;
                continue;
            }
            let reg = match pattern.rest {
                Some(_) => first_key + index,
                None => self.builder.alloc(),
            };
            self.property_key(key, reg)?;
            self.bind_element(element, binds, |c, dst| {
                c.builder.emit_at(source, Op::GetKeyed, &[dst, object, reg]);
            })?;
            self.builder.release(mark);
        }
        if let Some(target) = pattern.rest {
            let default = None;
            let element = PatternElement { target, default };
            let first_key = if count == 0 { 0 } else { first_key };
            self.bind_element(&element, binds, |c, dst| {
                let operands = [dst, object, first_key, count];
                c.builder
                    .emit_at(pattern.span.start, Op::CopyRest, &operands);
            })?;
        }
        Ok(())
    }

    /// Loads a property key, already converted.
    fn property_key(&mut self, key: &PropertyKey<'a>, dst: Reg) -> Result<()> {
        match key {
            PropertyKey::Name(name) => {
                let name = self.builder.name(name);
                self.builder.emit(Op::LoadConst, &[dst, name]);
            }
            PropertyKey::String(units) => {
                let units = self.builder.string(units);
                self.builder.emit(Op::LoadConst, &[dst, units]);
            }
            PropertyKey::Number(value) => self.number(*value, dst),
            PropertyKey::BigInt(text) => self.bigint_key(text, dst),
            PropertyKey::Computed(expr) => {
                self.expr(expr, dst)?;
                self.builder
                    .emit_at(expr.span.start, Op::ToPropertyKey, &[dst, dst]);
            }
        }
        Ok(())
    }

    // Classes
    //
    // Not inlined, as the functions for expressions need small frames to nest deeply.

    /// Compiles a class and loads it into `dst`. `name` is for one without a name.
    #[inline(never)]
    fn class(&mut self, class: &Class<'a>, name: ClassName<'_>, dst: Reg) -> Result<()> {
        let mark = self.builder.mark();
        let decorators = self.builder.alloc();
        self.decorators(class.decorators, decorators)?;
        let start = self.builder.position();
        let outer_strict = std::mem::replace(&mut self.strict, true);
        self.in_scope(class.span, |c| {
            let heritage = match &class.heritage {
                Some(heritage) => c.any(heritage)?,
                None => {
                    let none = c.builder.alloc();
                    c.builder.emit(Op::LoadEmpty, &[none]);
                    none
                }
            };
            c.in_scope(class.body_span, |c| {
                c.class_body(class, name, (heritage, decorators), dst)
            })
        })?;
        self.strict = outer_strict;
        if !outer_strict {
            self.strict_parts.push((start, self.builder.position()));
        }
        self.builder.release(mark);
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-runtime-semantics-classdefinitionevaluation>
    #[inline(never)]
    fn class_body(
        &mut self,
        class: &Class<'a>,
        name: ClassName<'_>,
        (heritage, decorators): (Reg, Reg),
        dst: Reg,
    ) -> Result<()> {
        if let Some(scope) = self.scopes.scope_at(class.body_span) {
            for id in &self.scopes.scope(scope).bindings {
                let name = self.scopes.binding(*id).name;
                if !name.is_empty() {
                    let span = class.body_span;
                    let place = self.place_of(*id, Ident { name, span });
                    self.initialize(place, |c, dst| {
                        let name = c.builder.name(name);
                        c.builder.emit(Op::NewPrivateName, &[dst, name]);
                        Ok(())
                    })?;
                }
            }
        }

        let constructor = self.builder.alloc();
        let prototype = self.builder.alloc();
        let (known, key) = match (class.name, name) {
            (Some(name), _) => (name.name, None),
            (None, ClassName::Known(name)) => (name, None),
            (None, ClassName::Key(key)) => ("", Some(key)),
        };
        match key {
            Some(key) => self.builder.emit(Op::Move, &[prototype, key]),
            None => self.builder.emit(Op::LoadEmpty, &[prototype]),
        }
        let code = match class.constructor() {
            Some(function) => {
                compile_function(function, known, Some(class), self.scopes, self.slots)?
            }
            None => default_constructor(class, known, self.scopes, self.slots)?,
        };
        let index = self.add_function(code);
        let mark = self.builder.mark();
        let env = self.current_env();
        let source = class.heritage.map_or(class.span, |heritage| heritage.span);
        let operands = [constructor, env, heritage, index];
        self.builder.emit_at(source.start, Op::NewClass, &operands);
        self.builder.release(mark);

        let has_records = class.has_records();
        let records = self.builder.alloc();
        if has_records {
            // The first element is for the class.
            self.builder.emit(Op::NewArray, &[records, 0]);
            self.push_undefined(records);
            let place = self.records_place(class);
            self.store(place, records);
        }
        for member in class.members {
            let object = if member.is_static {
                constructor
            } else {
                prototype
            };
            let mark = self.builder.mark();
            if has_records && has_record(member) {
                self.record(member, object, records)?;
                self.builder.release(mark);
                continue;
            }
            match member.kind {
                ClassMemberKind::Constructor(_)
                | ClassMemberKind::StaticBlock(_)
                | ClassMemberKind::Accessor { .. } => {}
                ClassMemberKind::Method {
                    kind,
                    key: ClassKey::Public(key),
                    function,
                } => self.class_method(kind, &key, function, object, member.span.start)?,
                ClassMemberKind::Method {
                    kind,
                    key: ClassKey::Private(name),
                    function,
                } => {
                    let (prefix, kind) = method_prefix(kind);
                    let method = self.builder.alloc();
                    let full_name = format!("{prefix}{}", name.name);
                    self.method(function, &full_name, object, method)?;
                    let name = self.read_any(self.place(name));
                    let (op, target) = if member.is_static {
                        (Op::DefinePrivateMethod, object)
                    } else {
                        (Op::AddPrivateMethod, constructor)
                    };
                    let operands = [target, name, method, kind];
                    self.builder.emit_at(member.span.start, op, &operands);
                }
                ClassMemberKind::Field { key, .. } => {
                    if let ClassKey::Public(key @ PropertyKey::Computed(_)) = key {
                        let value = self.builder.alloc();
                        self.property_key(&key, value)?;
                        let place = self.field_key(member);
                        self.store(place, value);
                    }
                }
            }
            self.builder.release(mark);
        }

        if let Some(span) = class.initializer_span(false) {
            let mark = self.builder.mark();
            let function = self.builder.alloc();
            self.initializer(class, false, span, prototype, function)?;
            self.builder
                .emit(Op::SetFieldInitializer, &[constructor, function]);
            self.builder.release(mark);
        }
        let home = self.builder.alloc();
        self.copy(home, constructor);
        if has_records {
            let mark = self.builder.mark();
            let callee = self.helper("applyDecorators");
            let this = self.builder.alloc();
            self.builder.emit(Op::LoadUndefined, &[this]);
            for reg in [records, constructor, prototype, decorators] {
                let arg = self.builder.alloc();
                self.copy(arg, reg);
            }
            let name = self.builder.alloc();
            let known: Vec<u16> = known.encode_utf16().collect();
            let known = self.builder.string(&known);
            self.builder.emit(Op::LoadConst, &[name, known]);
            let operands = [constructor, callee, this, 5];
            self.builder
                .emit_at(class.span.start, Op::CallMethod, &operands);
            self.builder.release(mark);
        }
        // From here on, code in the class can use its name.
        if let Some(name) = class.name {
            let scope = self.scopes.scope_at(class.span);
            let scope = scope.expect("classes with a name have a scope");
            let id = self.scopes.lookup(scope, name.name);
            let id = id.expect("the scope declares the name");
            self.initialize(self.place_of(id, name), |c, dst| {
                c.copy(dst, constructor);
                Ok(())
            })?;
            self.initialized.insert(id);
        }
        if let Some(span) = class.initializer_span(true) {
            let mark = self.builder.mark();
            let function = self.builder.alloc();
            self.initializer(class, true, span, home, function)?;
            let this = self.builder.alloc();
            self.copy(this, constructor);
            let operands = [function, function, this, 0];
            self.builder.emit_at(span.start, Op::CallMethod, &operands);
            self.builder.release(mark);
        }
        if !class.decorators.is_empty() {
            let mark = self.builder.mark();
            self.call_for_record("runExtraInitializers", class, 0, constructor, None);
            self.builder.release(mark);
        }
        self.copy(dst, constructor);
        Ok(())
    }

    // Decorators
    //
    // The compiler puts what it knows about each element into an array, which the functions
    // in `self_hosted.js` go through. They explain the format.

    /// Evaluates decorators to an array with each function and its `this`, or to `undefined`.
    #[inline(never)]
    fn decorators(&mut self, decorators: &'a [Expr<'a>], dst: Reg) -> Result<()> {
        if decorators.is_empty() {
            self.builder.emit(Op::LoadUndefined, &[dst]);
            return Ok(());
        }
        self.builder.emit(Op::NewArray, &[dst, 0]);
        for decorator in decorators {
            let mark = self.builder.mark();
            let function = self.builder.alloc();
            let this = self.builder.alloc();
            match decorator.without_parens().kind {
                ExprKind::Member(member) if member.object.kind != ExprKind::Super => {
                    self.expr(member.object, this)?;
                    let reference = self.member(this, &member.key)?;
                    self.read_member(reference, function);
                }
                _ => {
                    self.expr(decorator, function)?;
                    self.builder.emit(Op::LoadUndefined, &[this]);
                }
            }
            self.builder.emit(Op::ArrayPush, &[dst, function]);
            self.builder.emit(Op::ArrayPush, &[dst, this]);
            self.builder.release(mark);
        }
        Ok(())
    }

    /// Returns the variable with the array of all elements.
    fn records_place(&self, class: &Class<'a>) -> Place<'a> {
        let (name, span) = ("", class.body_span);
        self.place(Ident { name, span })
    }

    fn push_undefined(&mut self, array: Reg) {
        let mark = self.builder.mark();
        let value = self.builder.alloc();
        self.builder.emit(Op::LoadUndefined, &[value]);
        self.builder.emit(Op::ArrayPush, &[array, value]);
        self.builder.release(mark);
    }

    fn helper(&mut self, name: &str) -> Reg {
        let callee = self.builder.alloc();
        let name = self.builder.name(name);
        self.builder.emit(Op::LoadHelper, &[callee, name]);
        callee
    }

    /// Evaluates an element and appends it to `records`. `object` is what it belongs to.
    #[inline(never)]
    fn record(&mut self, member: &'a ClassMember<'a>, object: Reg, records: Reg) -> Result<()> {
        let [record, decorators, key, value, storage, scratch] =
            [(); 6].map(|()| self.builder.alloc());
        self.decorators(member.decorators, decorators)?;
        for reg in [value, storage] {
            self.builder.emit(Op::LoadUndefined, &[reg]);
        }
        let (kind, class_key) = match member.kind {
            ClassMemberKind::Method { kind, key, .. } => (method_prefix(kind).1, key),
            ClassMemberKind::Field { key, .. } => (3, key),
            ClassMemberKind::Accessor { key, .. } => (4, key),
            _ => unreachable!("other elements have no record"),
        };
        let name = match class_key {
            ClassKey::Public(public) => {
                self.property_key(&public, key)?;
                known_name(&public)
            }
            ClassKey::Private(name) => {
                self.read(self.place(name), key);
                Some(name.name.to_owned())
            }
        };
        match member.kind {
            ClassMemberKind::Method { kind, function, .. } => {
                let (prefix, kind) = method_prefix(kind);
                let full_name = name.as_ref().map(|name| format!("{prefix}{name}"));
                self.method(function, full_name.as_deref().unwrap_or(""), object, value)?;
                if name.is_none() {
                    self.builder.emit(Op::NameFunction, &[value, key, kind]);
                }
            }
            ClassMemberKind::Field { .. } => {
                if matches!(class_key, ClassKey::Public(PropertyKey::Computed(_))) {
                    let place = self.field_key(member);
                    self.store(place, key);
                }
            }
            _ => {
                let name = self.builder.name(name.as_deref().unwrap_or("accessor"));
                self.builder.emit(Op::NewPrivateName, &[storage, name]);
                let place = self.field_key(member);
                self.store(place, storage);
            }
        }
        self.builder.emit(Op::NewArray, &[record, 0]);
        let is_private = matches!(class_key, ClassKey::Private(_));
        self.builder.emit(Op::LoadInt, &[scratch, kind]);
        self.builder.emit(Op::ArrayPush, &[record, scratch]);
        for flag in [member.is_static, is_private] {
            let op = if flag { Op::LoadTrue } else { Op::LoadFalse };
            self.builder.emit(op, &[scratch]);
            self.builder.emit(Op::ArrayPush, &[record, scratch]);
        }
        for reg in [key, value, decorators, storage] {
            self.builder.emit(Op::ArrayPush, &[record, reg]);
        }
        self.push_undefined(record);
        self.push_undefined(record);
        self.builder.emit(Op::ArrayPush, &[records, record]);
        Ok(())
    }

    /// Calls a function with `this`, the array of elements, and the position of one. `value`
    /// is another argument, which the result replaces.
    fn call_for_record(
        &mut self,
        helper: &str,
        class: &Class<'a>,
        index: u32,
        this: Reg,
        value: Option<Reg>,
    ) {
        let callee = self.helper(helper);
        let receiver = self.builder.alloc();
        self.copy(receiver, this);
        let (records, position) = (self.builder.alloc(), self.builder.alloc());
        self.read(self.records_place(class), records);
        self.builder.emit(Op::LoadInt, &[position, index]);
        if let Some(value) = value {
            let arg = self.builder.alloc();
            self.copy(arg, value);
        }
        let count = 2 + u32::from(value.is_some());
        let operands = [value.unwrap_or(callee), callee, receiver, count];
        self.builder
            .emit_at(class.span.start, Op::CallMethod, &operands);
    }

    /// Defines a method, getter or setter with a public name.
    #[inline(never)]
    fn class_method(
        &mut self,
        kind: MethodKind,
        key: &PropertyKey<'a>,
        function: &Function<'a>,
        object: Reg,
        source: u32,
    ) -> Result<()> {
        let (prefix, kind) = method_prefix(kind);
        let key_reg = self.builder.alloc();
        self.property_key(key, key_reg)?;
        let method = self.builder.alloc();
        let name = known_name(key);
        let full_name = name.as_ref().map(|name| format!("{prefix}{name}"));
        self.method(function, full_name.as_deref().unwrap_or(""), object, method)?;
        if name.is_none() {
            self.builder
                .emit(Op::NameFunction, &[method, key_reg, kind]);
        }
        let operands = [object, key_reg, method, kind];
        self.builder.emit_at(source, Op::DefineMethod, &operands);
        Ok(())
    }

    /// Returns the place for the key of a field, which is only evaluated once.
    fn field_key(&self, member: &ClassMember<'a>) -> Place<'a> {
        let (name, span) = ("", member.span);
        self.place(Ident { name, span })
    }

    /// Creates the function that runs the fields and static blocks, which starts at
    /// `span`. `home` is the constructor for the static ones, otherwise the prototype.
    #[inline(never)]
    fn initializer(
        &mut self,
        class: &Class<'a>,
        is_static: bool,
        span: Span,
        home: Reg,
        dst: Reg,
    ) -> Result<()> {
        let scope = self.scopes.scope_at(span);
        let scope = scope.expect("initializers have a scope");
        let mut c = Compiler::new(self.scopes, self.slots, scope, true);
        c.open_scope(scope);
        for id in &c.scopes.scope(scope).bindings {
            c.enter_binding(*id);
        }
        let this = c.scopes.lookup(scope, "this");
        let this = this.expect("initializers always have it");
        let this = c.place_of(this, Ident { name: "this", span });
        // What decorators of methods added comes before all fields.
        let is_method =
            |member: &&ClassMember<'_>| matches!(member.kind, ClassMemberKind::Method { .. });
        for member in class.initializers(is_static).filter(is_method) {
            let mark = c.builder.mark();
            let this = c.read_any(this);
            let index = record_index(class, member);
            c.call_for_record("runExtraInitializers", class, index, this, None);
            c.builder.release(mark);
        }
        for member in class.initializers(is_static).filter(|m| !is_method(m)) {
            let mark = c.builder.mark();
            let this = c.read_any(this);
            c.initialize_member(class, member, this)?;
            c.builder.release(mark);
        }
        c.builder.emit(Op::ReturnUndefined, &[]);
        let kind = CodeKind::Function(FunctionKind::Method);
        let name = if is_static {
            "<static_initializer>"
        } else {
            "<instance_members_initializer>"
        };
        let code = c.finish(kind, name.to_owned(), 0, span)?;
        self.closure_of(code, dst);
        self.set_home(span, dst, home);
        Ok(())
    }

    #[inline(never)]
    fn initialize_member(
        &mut self,
        class: &Class<'a>,
        member: &ClassMember<'a>,
        this: Reg,
    ) -> Result<()> {
        let source = member.span.start;
        let (key, value) = match member.kind {
            ClassMemberKind::Field { key, value } | ClassMemberKind::Accessor { key, value } => {
                (key, value)
            }
            ClassMemberKind::StaticBlock(function) => {
                let callee = self.builder.alloc();
                self.method(function, "", this, callee)?;
                let receiver = self.builder.alloc();
                self.copy(receiver, this);
                let operands = [callee, callee, receiver, 0];
                self.builder.emit_at(source, Op::CallMethod, &operands);
                return Ok(());
            }
            _ => unreachable!("only fields and static blocks are initializers"),
        };
        let is_accessor = matches!(member.kind, ClassMemberKind::Accessor { .. });
        let (key_reg, name, op) = match key {
            _ if is_accessor => {
                let storage = self.read_any(self.field_key(member));
                let name = match key {
                    ClassKey::Private(name) => Some(name.name.to_owned()),
                    ClassKey::Public(key) => known_name(&key),
                };
                (storage, name, Op::DefinePrivateField)
            }
            ClassKey::Private(name) => {
                let key = self.read_any(self.place(name));
                (key, Some(name.name.to_owned()), Op::DefinePrivateField)
            }
            ClassKey::Public(PropertyKey::Computed(_)) => {
                let key = self.read_any(self.field_key(member));
                (key, None, Op::DefineField)
            }
            ClassKey::Public(key) => {
                let reg = self.builder.alloc();
                self.property_key(&key, reg)?;
                (reg, known_name(&key), Op::DefineField)
            }
        };
        let result = self.builder.alloc();
        match &value {
            Some(value) => match name {
                Some(name) => self.named_expr(value, &name, result)?,
                // Its key is not known here.
                None if is_accessor => self.expr(value, result)?,
                None => self.expr_named_by(value, key_reg, 0, result)?,
            },
            None => self.builder.emit(Op::LoadUndefined, &[result]),
        }
        let index = (!member.decorators.is_empty()).then(|| record_index(class, member));
        if let Some(index) = index {
            self.call_for_record("initialValue", class, index, this, Some(result));
        }
        self.builder.emit_at(source, op, &[this, key_reg, result]);
        if let Some(index) = index {
            self.call_for_record("runExtraInitializers", class, index, this, None);
        }
        Ok(())
    }

    /// Like [`Self::named_expr`], where the name is only known at run time. `prefix`
    /// is the operand of `NameFunction`.
    #[inline(never)]
    fn expr_named_by(&mut self, expr: &Expr<'a>, key: Reg, prefix: u32, dst: Reg) -> Result<()> {
        if !is_anonymous_function(expr) {
            return self.expr(expr, dst);
        }
        // The code in a class can see its name already.
        if let ExprKind::Class(class) = expr.without_parens().kind {
            return self.class(class, ClassName::Key(key), dst);
        }
        self.expr(expr, dst)?;
        self.builder.emit(Op::NameFunction, &[dst, key, prefix]);
        Ok(())
    }

    /// Returns the place of one of the names that `super` stands for, see
    /// [`ScopeTree::resolve`].
    fn super_place(&self, start: u32, offset: u32, name: &'static str) -> Place<'a> {
        let start = start + offset;
        let span = Span { start, end: start };
        // Errors point to the keyword.
        let mut place = self.place(Ident { name, span });
        place.name.span.start -= offset;
        place
    }

    /// <https://tc39.es/ecma262/#sec-super-keyword-runtime-semantics-evaluation>
    #[inline(never)]
    fn super_call(&mut self, args: &[Expr<'a>], source: u32, dst: Reg) -> Result<()> {
        let result = self.builder.alloc();
        let constructor = self.builder.alloc();
        let callee = self.read_any(self.super_place(source, 0, "function"));
        self.builder
            .emit(Op::GetSuperConstructor, &[constructor, callee]);
        let mark = self.builder.mark();
        let new_target = self.builder.alloc();
        self.read(self.super_place(source, 1, "new.target"), new_target);
        if has_spread(args) {
            self.args_array(args)?;
            let operands = [result, constructor, new_target];
            self.builder.emit_at(source, Op::SuperCallSpread, &operands);
        } else {
            self.args(args)?;
            let operands = [result, constructor, new_target, args.len() as u32];
            self.builder.emit_at(source, Op::SuperCall, &operands);
        }
        self.builder.release(mark);

        let place = self.super_place(source, 2, "this");
        let this = self.read_unchecked(place);
        self.builder
            .emit_at(source, Op::CheckSuperNotCalled, &[this]);
        self.store(place, result);
        let ignored = self.builder.alloc();
        self.builder
            .emit_at(source, Op::InitializeInstance, &[ignored, result, callee]);
        self.copy(dst, result);
        Ok(())
    }

    /// Evaluates `super.name` or `super[key]`, where `super` is at `source`.
    #[inline(never)]
    fn super_reference(
        &mut self,
        source: u32,
        key: &MemberKey<'a>,
        twice: bool,
    ) -> Result<Reference<'a>> {
        let base = self.builder.alloc();
        let this = self.builder.alloc();
        self.read(self.super_place(source, 1, "this"), this);
        let key_reg = self.builder.alloc();
        let source_of_key = match key {
            MemberKey::Name(name) => {
                let constant = self.builder.name(name.name);
                self.builder.emit(Op::LoadConst, &[key_reg, constant]);
                name.span.start
            }
            MemberKey::Computed(expr) => {
                self.expr(expr, key_reg)?;
                expr.span.start
            }
            MemberKey::Private(_) | MemberKey::Invalid => {
                unreachable!("the parser rejects this")
            }
        };
        let mark = self.builder.mark();
        let home = self.read_any(self.super_place(source, 0, "super"));
        self.builder.emit(Op::LoadSuperBase, &[base, home]);
        self.builder.release(mark);
        if twice && matches!(key, MemberKey::Computed(_)) {
            let operands = [key_reg, key_reg];
            self.builder
                .emit_at(source_of_key, Op::ToPropertyKey, &operands);
        }
        Ok(Reference::Super {
            base,
            key: key_reg,
            source: source_of_key,
        })
    }

    /// Compiles a loop. `body` binds the start label and compiles everything up
    /// to the jump back.
    fn loop_(
        &mut self,
        labels: &'a [Ident<'a>],
        body: impl FnOnce(&mut Self, Label, JumpTarget<'a>) -> Result<()>,
    ) -> Result<()> {
        let start = self.builder.new_label();
        let end = self.builder.new_label();
        let target = JumpTarget {
            labels,
            break_label: end,
            continue_label: Some(self.builder.new_label()),
            unlabeled_break: true,
        };
        body(self, start, target)?;
        self.builder.jump(Op::Loop, &[], start);
        self.builder.bind(end);
        Ok(())
    }

    /// Compiles the body of a loop, then binds its `continue` label.
    fn loop_body(&mut self, body: &'a Stmt<'a>, target: JumpTarget<'a>) -> Result<()> {
        let continue_label = target.continue_label.expect("loops have one");
        self.control.push(Control::Target(target));
        self.stmt(body)?;
        self.control.pop();
        self.builder.bind(continue_label);
        Ok(())
    }

    fn for_(&mut self, for_: &'a For<'a>, span: Span, labels: &'a [Ident<'a>]) -> Result<()> {
        let disposal = match &for_.init {
            Some(ForInit::Var(decl)) => disposal(decl, span),
            _ => None,
        };
        self.with_resources(disposal, |c| c.plain_for(for_, span, labels))
    }

    fn plain_for(&mut self, for_: &'a For<'a>, span: Span, labels: &'a [Ident<'a>]) -> Result<()> {
        // Each iteration gets a copy of the `let` variables, so that closures
        // from different iterations do not share them.
        let mut iteration_env = None;
        match &for_.init {
            None => {}
            Some(ForInit::Expr(expr)) => self.effect(expr)?,
            Some(ForInit::Var(decl)) => {
                self.var_decl(decl)?;
                let scope = self.scopes.scope_at(span);
                let env = self.envs.last().filter(|(id, _)| Some(*id) == scope);
                if decl.kind == VarKind::Let {
                    iteration_env = env.map(|(_, env)| *env);
                }
            }
        }
        if let Some(env) = iteration_env {
            self.builder.emit(Op::CopyEnv, &[env, env]);
        }
        self.loop_(labels, |c, start, target| {
            c.builder.bind(start);
            if let Some(test) = &for_.test {
                c.jump_if(test, target.break_label, false)?;
            }
            c.loop_body(&for_.body, target)?;
            if let Some(env) = iteration_env {
                c.builder.emit(Op::CopyEnv, &[env, env]);
            }
            if let Some(update) = &for_.update {
                c.effect(update)?;
            }
            Ok(())
        })
    }

    /// Returns the environment of a `for` loop, if a closure captures one of its
    /// variables.
    fn iteration_env(&self, span: Span) -> Option<Reg> {
        let scope = self.scopes.scope_at(span);
        let env = self.envs.last().filter(|(id, _)| Some(*id) == scope);
        env.map(|(_, env)| *env)
    }

    /// Starts an iteration of a `for...in` or `for...of` loop with `value`.
    fn bind_iteration(&mut self, head: &ForInHead<'a>, env: Option<Reg>, value: Reg) -> Result<()> {
        // The first environment belongs to closures in the object expression, for
        // which the variables stay uninitialized.
        if let Some(env) = env {
            self.builder.emit(Op::CopyEnv, &[env, env]);
        }
        match head {
            ForInHead::Target(target) => self.bind(target, value, Binds::Existing),
            ForInHead::Var(decl) => {
                let target = &decl.declarators[0].target;
                if decl.kind.is_using() {
                    self.add_resource(decl.kind, value, target.span().start);
                }
                self.bind(target, value, Binds::from(decl.kind))
            }
        }
    }

    fn for_in(&mut self, for_: &'a ForIn<'a>, span: Span, labels: &'a [Ident<'a>]) -> Result<()> {
        if for_.kind != ForInKind::In {
            return self.for_of(for_, span, labels);
        }
        if let ForInHead::Var(decl) = &for_.head
            && let Declarator {
                target: Pattern::Ident(name),
                init: Some(init),
            } = &decl.declarators[0]
        {
            self.assign(*name, init, true)?;
        }
        let keys = self.builder.alloc();
        let mark = self.builder.mark();
        let object = self.any(&for_.object)?;
        self.builder
            .emit_at(for_.object.span.start, Op::ForInStart, &[keys, object]);
        self.builder.release(mark);
        let env = self.iteration_env(span);
        self.loop_(labels, |c, start, target| {
            c.builder.bind(start);
            let mark = c.builder.mark();
            let key = c.builder.alloc();
            c.builder
                .jump(Op::ForInNext, &[key, keys], target.break_label);
            c.bind_iteration(&for_.head, env, key)?;
            c.builder.release(mark);
            c.loop_body(&for_.body, target)
        })
    }

    fn for_of(&mut self, for_: &'a ForIn<'a>, span: Span, labels: &'a [Ident<'a>]) -> Result<()> {
        let source = for_.object.span.start;
        let mark = self.builder.mark();
        let iterable = self.any(&for_.object)?;
        // Below the registers of the iterator, which stay for the whole loop.
        if iterable >= mark {
            self.builder.release(iterable + 1);
        }
        let is_async = for_.kind == ForInKind::AwaitOf;
        let iterator = if is_async {
            self.get_async_iterator(iterable, source)
        } else {
            self.get_iterator(iterable, source)
        };
        let env = self.iteration_env(span);

        // A `break` closes the iterator, but reaching the end does not.
        let start = self.builder.new_label();
        let broken = self.builder.new_label();
        let end = self.builder.new_label();
        let target = JumpTarget {
            labels,
            break_label: broken,
            continue_label: Some(self.builder.new_label()),
            unlabeled_break: true,
        };
        self.control.push(if is_async {
            Control::AsyncIterator(iterator, source, Vec::new())
        } else {
            Control::Iterator(iterator, source, Vec::new())
        });
        let first = self.builder.position();
        self.builder.bind(start);
        let value_mark = self.builder.mark();
        let value = self.builder.alloc();
        if is_async {
            self.builder
                .emit_at(source, Op::AsyncIteratorNext, &[value, iterator]);
            self.await_(value, value, source);
        }
        self.builder
            .positions
            .push((self.builder.position(), source));
        if is_async {
            let operands = [value, iterator, value];
            self.builder.jump(Op::AsyncIteratorValue, &operands, end);
        } else {
            self.builder.jump(Op::IteratorNext, &[value, iterator], end);
        }
        let disposal = match &for_.head {
            ForInHead::Var(decl) => disposal(decl, span),
            ForInHead::Target(_) => None,
        };
        if disposal.is_some() {
            // The end of each round disposes of its value, also if that is the last one.
            let depth = self.control.len();
            self.with_resources(disposal, |c| {
                c.bind_iteration(&for_.head, env, value)?;
                let break_label = c.builder.new_label();
                let after = c.builder.new_label();
                let inner = JumpTarget {
                    break_label,
                    ..target
                };
                c.loop_body(&for_.body, inner)?;
                c.builder.jump(Op::Jump, &[], after);
                c.builder.bind(break_label);
                let exit = Exit::Jump {
                    label: broken,
                    depth,
                };
                c.leave(exit, None);
                c.builder.bind(after);
                Ok(())
            })?;
            self.builder.release(value_mark);
        } else {
            self.bind_iteration(&for_.head, env, value)?;
            self.builder.release(value_mark);
            self.loop_body(&for_.body, target)?;
        }
        self.builder.jump(Op::Loop, &[], start);
        let last = self.builder.position();
        let Some(Control::Iterator(_, _, holes) | Control::AsyncIterator(_, _, holes)) =
            self.control.pop()
        else {
            unreachable!("nested statements remove their entries");
        };
        self.builder.bind(broken);
        if is_async {
            self.close_async(iterator, source);
        } else {
            self.builder.emit_at(source, Op::IteratorClose, &[iterator]);
        }
        self.abandon_on_exception(iterator, first, last, &holes, source, is_async);
        self.builder.bind(end);
        self.builder.release(mark);
        Ok(())
    }

    fn switch(
        &mut self,
        value: Reg,
        cases: &'a [SwitchCase<'a>],
        span: Span,
        labels: &'a [Ident<'a>],
    ) -> Result<()> {
        if self.scopes.scope_at(span).is_some() {
            self.hoist_functions(cases.iter().flat_map(|case| case.body))?;
        }
        let end = self.builder.new_label();
        let mut starts = Vec::with_capacity(cases.len());
        let mut default = end;
        for case in cases {
            let start = self.builder.new_label();
            starts.push(start);
            let Some(test) = &case.test else {
                default = start;
                continue;
            };
            let mark = self.builder.mark();
            let test_value = self.any(test)?;
            let matches = self.builder.alloc();
            let operands = [matches, value, test_value];
            self.builder.emit(Op::StrictEq, &operands);
            self.builder.jump(Op::JumpIfTrue, &[matches], start);
            self.builder.release(mark);
        }
        self.builder.jump(Op::Jump, &[], default);

        self.control.push(Control::Target(JumpTarget {
            labels,
            break_label: end,
            continue_label: None,
            unlabeled_break: true,
        }));
        for (case, start) in cases.iter().zip(starts) {
            self.builder.bind(start);
            self.stmts(case.body)?;
        }
        self.control.pop();
        self.builder.bind(end);
        Ok(())
    }

    // Expressions

    /// Evaluates `expr` into `dst`.
    ///
    /// If `dst` belongs to a variable that `expr` can see, use this only when
    /// [`writes_only_result`] holds.
    fn expr(&mut self, expr: &Expr<'a>, dst: Reg) -> Result<()> {
        self.named_expr(expr, "", dst)
    }

    /// Like [`Self::expr`], and names an anonymous function `name`.
    fn named_expr(&mut self, expr: &Expr<'a>, name: &str, dst: Reg) -> Result<()> {
        check_depth(expr.span)?;
        let mark = self.builder.mark();
        match expr.kind {
            ExprKind::Null => self.builder.emit(Op::LoadNull, &[dst]),
            ExprKind::Bool(true) => self.builder.emit(Op::LoadTrue, &[dst]),
            ExprKind::Bool(false) => self.builder.emit(Op::LoadFalse, &[dst]),
            ExprKind::Number(value) => self.number(value, dst),
            ExprKind::BigInt(text) => self.bigint(text, dst),
            ExprKind::RegExp { pattern, flags } => {
                let flags: Vec<_> = flags.encode_utf16().collect();
                let (pattern, flags) = (self.builder.string(pattern), self.builder.string(&flags));
                self.builder.emit(Op::NewRegExp, &[dst, pattern, flags]);
            }
            ExprKind::String(value) => {
                let value = self.builder.string(value);
                self.builder.emit(Op::LoadConst, &[dst, value]);
            }
            ExprKind::Ident(name) => {
                let span = expr.span;
                let reference = self.variable(Ident { name, span });
                self.read_member(reference, dst);
            }
            ExprKind::This => match self.this_place(expr.span) {
                Some(place) => self.read(place, dst),
                None => self.builder.emit(Op::LoadGlobalThis, &[dst]),
            },
            ExprKind::Paren(inner) => self.named_expr(inner, name, dst)?,
            ExprKind::Unary { op, operand } => self.unary(op, operand, expr.span, dst)?,
            ExprKind::Update { op, prefix, target } => {
                self.update(op, target, Some((dst, prefix)))?;
            }
            ExprKind::Assign { op, target, value } => {
                let value = match op {
                    None => self.assign_target(target, value, expr.span)?,
                    Some(op) => self.compound_assign(op, target, value, expr.span)?,
                };
                self.copy(dst, value);
            }
            ExprKind::Member(Member { object, key, .. }) if object.kind == ExprKind::Super => {
                let reference = self.super_reference(object.span.start, &key, false)?;
                self.read_member(reference, dst);
            }
            ExprKind::Super => unreachable!("only members have this"),
            ExprKind::SuperCall(args) => self.super_call(args, expr.span.start, dst)?,
            ExprKind::NewTarget => {
                let (name, span) = ("new.target", expr.span);
                self.read(self.place(Ident { name, span }), dst);
            }
            ExprKind::PrivateName(name) => {
                let span = expr.span;
                self.read(self.place(Ident { name, span }), dst);
            }
            ExprKind::Class(class) => self.class(class, ClassName::Known(name), dst)?,
            ExprKind::Yield {
                value: Some(value),
                delegates: true,
            } => self.delegate(value, expr.span.start, dst)?,
            ExprKind::Yield { value, .. } => self.yield_(value, expr.span.start, dst)?,
            ExprKind::ImportMeta => self.builder.emit(Op::LoadImportMeta, &[dst]),
            ExprKind::ImportCall(args, phase) => {
                let args_start = self.args(args)?;
                let options = if args.len() == 2 {
                    args_start + 1
                } else {
                    let options = self.builder.alloc();
                    self.builder.emit(Op::LoadUndefined, &[options]);
                    options
                };
                let operands = [dst, args_start, options, phase as u32];
                self.builder
                    .emit_at(expr.span.start, Op::ImportCall, &operands);
            }
            ExprKind::Await(value) => {
                let result = self.builder.alloc();
                self.expr(value, result)?;
                self.await_(dst, result, expr.span.start);
            }
            ExprKind::Template(template) => self.template(template, dst)?,
            ExprKind::TemplateObject(template) => self.template_object(template, dst),
            ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Call { .. }
            | ExprKind::Member(_) => self.chain(expr, dst)?,
            ExprKind::New { callee, args } => {
                let callee_value = self.any(callee)?;
                let callee_value = self.protect(callee_value, mark, &[args]);
                if has_spread(args) {
                    let array = self.args_array(args)?;
                    let operands = [dst, callee_value, array];
                    self.builder
                        .emit_at(expr.span.start, Op::NewSpread, &operands);
                } else {
                    let first = self.args(args)?;
                    let operands = [dst, callee_value, first, args.len() as u32];
                    self.builder.emit_at(expr.span.start, Op::New, &operands);
                }
            }
            ExprKind::Array(elements) => self.array(elements, dst)?,
            ExprKind::AssignPattern { pattern, value } => {
                // A copy, as the pattern may assign a variable in the value.
                let result = self.builder.alloc();
                self.expr(value, result)?;
                self.bind(pattern, result, Binds::Existing)?;
                self.copy(dst, result);
            }
            ExprKind::Spread(_) => unreachable!("only arrays and arguments have these"),
            ExprKind::LogicalAssign { op, target, value } => {
                let bare = target_start(&target) == Some(expr.span.start);
                let value = self.logical_assign(op, target, value, bare)?;
                self.copy(dst, value);
            }
            ExprKind::OptionalChain(chain) => {
                let exit = self.builder.new_label();
                let end = self.builder.new_label();
                let outer = self.chain_exit.replace(exit);
                self.expr(chain, dst)?;
                self.chain_exit = outer;
                self.builder.jump(Op::Jump, &[], end);
                self.builder.bind(exit);
                self.builder.emit(Op::LoadUndefined, &[dst]);
                self.builder.bind(end);
            }
            ExprKind::Object(properties) => {
                self.builder.emit(Op::NewObject, &[dst]);
                for property in properties {
                    self.property(property, dst)?;
                }
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let otherwise = self.builder.new_label();
                let end = self.builder.new_label();
                self.jump_if(test, otherwise, false)?;
                self.expr(consequent, dst)?;
                self.builder.jump(Op::Jump, &[], end);
                self.builder.bind(otherwise);
                self.expr(alternate, dst)?;
                self.builder.bind(end);
            }
            ExprKind::Sequence(exprs) => {
                let (last, rest) = exprs.split_last().expect("sequences are not empty");
                rest.iter().try_for_each(|expr| self.effect(expr))?;
                self.expr(last, dst)?;
            }
            ExprKind::Function(function) => self.closure(function, name, dst)?,
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Evaluates `expr` and returns a register with the result. That is the
    /// variable's own register for a variable, otherwise a temporary one.
    fn any(&mut self, expr: &Expr<'a>) -> Result<Reg> {
        match expr.kind {
            ExprKind::Paren(inner) => self.any(inner),
            ExprKind::Ident(name) => {
                let span = expr.span;
                let reference = self.variable(Ident { name, span });
                Ok(self.read_reference(reference))
            }
            ExprKind::This if let Some(place) = self.this_place(expr.span) => {
                Ok(self.read_any(place))
            }
            _ => {
                let dst = self.builder.alloc();
                self.expr(expr, dst)?;
                Ok(dst)
            }
        }
    }

    /// Evaluates `expr` without using the result.
    fn effect(&mut self, expr: &Expr<'a>) -> Result<()> {
        check_depth(expr.span)?;
        let mark = self.builder.mark();
        match expr.kind {
            ExprKind::Paren(inner) => self.effect(inner)?,
            ExprKind::Update { op, target, .. } => self.update(op, target, None)?,
            ExprKind::Assign {
                op: None,
                target,
                value,
            } => {
                self.assign_target(target, value, expr.span)?;
            }
            ExprKind::Assign {
                op: Some(op),
                target,
                value,
            } => {
                self.compound_assign(op, target, value, expr.span)?;
            }
            ExprKind::Sequence(exprs) => exprs.iter().try_for_each(|expr| self.effect(expr))?,
            _ => {
                self.any(expr)?;
            }
        }
        self.builder.release(mark);
        Ok(())
    }

    fn number(&mut self, value: f64, dst: Reg) {
        let int = value as i32;
        if f64::from(int).to_bits() == value.to_bits() {
            self.builder.emit(Op::LoadInt, &[dst, int as u32]);
        } else {
            let value = self.builder.number(value);
            self.builder.emit(Op::LoadConst, &[dst, value]);
        }
    }

    fn bigint(&mut self, text: &str, dst: Reg) {
        let constant = self.builder.bigint(text);
        self.builder.emit(Op::LoadConst, &[dst, constant]);
    }

    fn bigint_key(&mut self, text: &str, dst: Reg) {
        self.bigint(text, dst);
        self.builder.emit(Op::ToPropertyKey, &[dst, dst]);
    }

    fn unary(&mut self, op: UnaryOp, operand: &Expr<'a>, span: Span, dst: Reg) -> Result<()> {
        let op = match op {
            UnaryOp::Minus => {
                if let ExprKind::Number(value) = operand.kind {
                    self.number(-value, dst);
                    return Ok(());
                }
                Op::Negate
            }
            UnaryOp::Plus => Op::ToNumber,
            UnaryOp::BitNot => Op::BitNot,
            UnaryOp::Not => {
                let operand = self.any(operand)?;
                self.builder.emit(Op::Not, &[dst, operand]);
                return Ok(());
            }
            UnaryOp::Typeof => {
                let operand = self.typeof_operand(operand)?;
                self.builder.emit(Op::Typeof, &[dst, operand]);
                return Ok(());
            }
            UnaryOp::Void => {
                self.effect(operand)?;
                self.builder.emit(Op::LoadUndefined, &[dst]);
                return Ok(());
            }
            UnaryOp::Delete => return self.delete(operand, dst),
        };
        let operand = self.any(operand)?;
        self.builder.emit_at(span.start, op, &[dst, operand]);
        Ok(())
    }

    fn typeof_operand(&mut self, operand: &Expr<'a>) -> Result<Reg> {
        let inner = operand.without_parens();
        if let ExprKind::Ident(name) = inner.kind {
            let span = inner.span;
            let ident = Ident { name, span };
            let place = self.place(ident);
            if place.location == Location::Global {
                let value = self.builder.alloc();
                let name = self.builder.name(name);
                let read = |c: &mut Self| {
                    let operands = [value, name];
                    c.builder
                        .emit_at(span.start, Op::GetGlobalForTypeof, &operands);
                };
                if self.is_dynamic(ident) {
                    let base = self.lookup_dynamic(ident, None);
                    let operands = [value, base, name];
                    let get = |c: &mut Self| {
                        c.builder.emit_at(span.start, Op::GetDynamic, &operands);
                    };
                    self.either(base, get, read);
                } else {
                    read(self);
                }
                return Ok(value);
            }
        }
        self.any(operand)
    }

    /// Compiles `delete` for the last part of an optional chain.
    fn delete_link(&mut self, chain: &Expr<'a>, dst: Reg) -> Result<()> {
        let ExprKind::Member(member) = chain.kind else {
            self.effect(chain)?;
            self.builder.emit(Op::LoadTrue, &[dst]);
            return Ok(());
        };
        let object = self.any(member.object)?;
        if member.optional {
            self.exit_chain(object);
        }
        let (key, source) = match member.key {
            MemberKey::Name(name) => {
                let key = self.builder.alloc();
                let constant = self.builder.name(name.name);
                self.builder.emit(Op::LoadConst, &[key, constant]);
                (key, name.span.start)
            }
            MemberKey::Computed(expr) => (self.any(expr)?, expr.span.start),
            MemberKey::Private(_) | MemberKey::Invalid => {
                unreachable!("the parser rejects this")
            }
        };
        self.builder
            .emit_at(source, Op::DeleteProperty, &[dst, object, key]);
        Ok(())
    }

    fn delete(&mut self, operand: &Expr<'a>, dst: Reg) -> Result<()> {
        let inner = operand.without_parens();
        let name = match inner.kind {
            ExprKind::Ident(name) => name,
            ExprKind::Member(member) => {
                let reference = self.reference(Target::Member(member), &[], false)?;
                let (object, key) = match reference {
                    Reference::Named { object, name } => {
                        let key = self.builder.alloc();
                        let name = self.builder.name(name.name);
                        self.builder.emit(Op::LoadConst, &[key, name]);
                        (object, key)
                    }
                    Reference::Keyed { object, key, .. } => (object, key),
                    Reference::Super { source, .. } => {
                        self.builder.emit_at(source, Op::ThrowDeleteSuper, &[]);
                        return Ok(());
                    }
                    Reference::Variable(_)
                    | Reference::Unresolved { .. }
                    | Reference::Dynamic { .. }
                    | Reference::Private { .. } => {
                        unreachable!("the parser rejects this")
                    }
                };
                let operands = [dst, object, key];
                self.builder
                    .emit_at(reference.source(), Op::DeleteProperty, &operands);
                return Ok(());
            }
            ExprKind::OptionalChain(chain) => {
                let exit = self.builder.new_label();
                let end = self.builder.new_label();
                let outer = self.chain_exit.replace(exit);
                self.delete_link(chain, dst)?;
                self.chain_exit = outer;
                self.builder.jump(Op::Jump, &[], end);
                self.builder.bind(exit);
                self.builder.emit(Op::LoadTrue, &[dst]);
                self.builder.bind(end);
                return Ok(());
            }
            _ => {
                self.effect(operand)?;
                self.builder.emit(Op::LoadTrue, &[dst]);
                return Ok(());
            }
        };
        let span = inner.span;
        let ident = Ident { name, span };
        let constant = self.builder.name(name);
        let delete_fixed = |c: &mut Self| {
            if c.scopes.resolve(span).is_some() {
                // Declared variables cannot be deleted.
                c.builder.emit(Op::LoadFalse, &[dst]);
            } else {
                c.builder.emit(Op::DeleteGlobal, &[dst, constant]);
            }
        };
        if !self.is_dynamic(ident) {
            delete_fixed(self);
            return Ok(());
        }
        let base = self.lookup_dynamic(ident, None);
        let key = self.builder.alloc();
        self.builder.emit(Op::LoadConst, &[key, constant]);
        let operands = [dst, base, key];
        let delete = |c: &mut Self| {
            c.builder.emit_at(span.start, Op::DeleteProperty, &operands);
        };
        self.either(base, delete, delete_fixed);
        Ok(())
    }

    /// Compiles `++` and `--`. `result` is where the value of the expression
    /// goes, if it is used, and whether that is the new value.
    fn update(
        &mut self,
        op: UpdateOp,
        target: Target<'a>,
        result: Option<(Reg, bool)>,
    ) -> Result<()> {
        let op = match op {
            UpdateOp::Increment => Op::Increment,
            UpdateOp::Decrement => Op::Decrement,
        };
        let reference = self.reference(target, &[], true)?;
        let source = reference.source();
        let old = self.read_reference(reference);
        let plain = reference.plain_register();
        let new = plain.unwrap_or_else(|| self.builder.alloc());
        match result {
            Some((dst, false)) => {
                self.builder.emit_at(source, Op::ToNumeric, &[dst, old]);
                self.builder.emit_at(source, op, &[new, dst]);
            }
            _ => self.builder.emit_at(source, op, &[new, old]),
        }
        if plain.is_none() {
            self.write_reference(reference, new);
        }
        if let Some((dst, true)) = result {
            self.copy(dst, new);
        }
        Ok(())
    }

    /// Compiles `target = value`, which spans `span`, and returns a register
    /// with the value.
    fn assign_target(&mut self, target: Target<'a>, value: &Expr<'a>, span: Span) -> Result<Reg> {
        match target {
            Target::Ident(name) => {
                // `(f) = function () {}` does not name the function.
                self.assign(name, value, name.span.start == span.start)
            }
            Target::Member(_) => {
                let later = std::slice::from_ref(value);
                let reference = self.reference(target, later, false)?;
                let value = self.any(value)?;
                self.write_reference(reference, value);
                Ok(value)
            }
        }
    }

    /// Compiles `target &&= value` and the like, and returns a register with the
    /// result.
    fn logical_assign(
        &mut self,
        op: LogicalOp,
        target: Target<'a>,
        value: &Expr<'a>,
        name_function: bool,
    ) -> Result<Reg> {
        let result = self.builder.alloc();
        let reference = self.reference(target, std::slice::from_ref(value), true)?;
        match reference {
            Reference::Variable(place) => self.read(place, result),
            _ => self.read_member(reference, result),
        }
        let end = self.builder.new_label();
        self.builder.jump(short_circuit(op), &[result], end);
        let name = match target {
            Target::Ident(name) if name_function => name.name,
            _ => "",
        };
        self.named_expr(value, name, result)?;
        self.write_reference(reference, result);
        self.builder.bind(end);
        Ok(result)
    }

    /// Leaves the optional chain if `value` is `undefined` or `null`.
    fn exit_chain(&mut self, value: Reg) {
        let exit = self.chain_exit.expect("optional links are in a chain");
        self.builder.jump(Op::JumpIfNullish, &[value], exit);
    }

    fn array(&mut self, elements: &[Option<Expr<'a>>], dst: Reg) -> Result<()> {
        // Up to the first `...`, the positions are known.
        let is_spread = |element: &Option<Expr<'a>>| {
            element.is_some_and(|element| matches!(element.kind, ExprKind::Spread(_)))
        };
        let known = elements.iter().position(is_spread);
        let (known, rest) = elements.split_at(known.unwrap_or(elements.len()));
        self.builder.emit(Op::NewArray, &[dst, known.len() as u32]);
        for (element, index) in known.iter().zip(0..) {
            let Some(element) = element else { continue };
            let mark = self.builder.mark();
            let value = self.any(element)?;
            self.builder.emit(Op::DefineElement, &[dst, value, index]);
            self.builder.release(mark);
        }
        for element in rest {
            match element {
                Some(element) => self.append(element, dst)?,
                None => self.builder.emit(Op::ArrayHole, &[dst]),
            }
        }
        Ok(())
    }

    /// Appends an element or argument to an array.
    fn append(&mut self, element: &Expr<'a>, array: Reg) -> Result<()> {
        let mark = self.builder.mark();
        if let ExprKind::Spread(iterable) = element.kind {
            let value = self.any(iterable)?;
            self.builder
                .emit_at(iterable.span.start, Op::ArraySpread, &[array, value]);
        } else {
            let value = self.any(element)?;
            self.builder.emit(Op::ArrayPush, &[array, value]);
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Evaluates arguments into a new array, for calls where their number is not
    /// known.
    fn args_array(&mut self, args: &[Expr<'a>]) -> Result<Reg> {
        let array = self.builder.alloc();
        self.builder.emit(Op::NewArray, &[array, 0]);
        for arg in args {
            self.append(arg, array)?;
        }
        Ok(array)
    }

    /// Compiles a template without a tag.
    #[inline(never)]
    fn template(&mut self, template: &Template<'a>, dst: Reg) -> Result<()> {
        let first = self.builder.mark();
        let mut substitutions = template.substitutions.iter();
        for part in template.parts {
            let text = part.cooked.expect("the parser checked the escapes");
            if !text.is_empty() {
                let reg = self.builder.alloc();
                let text = self.builder.string(text);
                self.builder.emit(Op::LoadConst, &[reg, text]);
            }
            if let Some(expr) = substitutions.next() {
                let reg = self.builder.alloc();
                self.expr(expr, reg)?;
                // Comes before evaluating the next one.
                self.builder
                    .emit_at(expr.span.start, Op::ToString, &[reg, reg]);
            }
        }
        let count = self.builder.mark() - first;
        if count == 0 {
            let empty = self.builder.string(&[]);
            self.builder.emit(Op::LoadConst, &[dst, empty]);
            return Ok(());
        }
        let source = self.builder.positions.last().map_or(0, |last| last.1);
        self.builder
            .emit_at(source, Op::Concat, &[dst, first, count]);
        Ok(())
    }

    fn template_object(&mut self, template: &Template<'a>, dst: Reg) {
        let parts = template.parts.iter();
        let parts = parts.map(|part| code::TemplatePart {
            cooked: part.cooked.map(Into::into),
            raw: part.raw.into(),
        });
        let index = self.templates.len() as u32;
        self.templates.push(TemplateStrings {
            parts: parts.collect(),
        });
        self.builder.emit(Op::LoadTemplateObject, &[dst, index]);
    }

    // References

    /// Evaluates the parts of `target`. `later` is what gets evaluated before
    /// the reference is used for the last time. `twice` is for targets that are
    /// both read and written.
    fn reference(
        &mut self,
        target: Target<'a>,
        later: &[Expr<'a>],
        twice: bool,
    ) -> Result<Reference<'a>> {
        let Member { object, key, .. } = match target {
            Target::Ident(name) => return Ok(self.variable(name)),
            Target::Member(member) => member,
        };
        if object.kind == ExprKind::Super {
            return self.super_reference(object.span.start, &key, twice);
        }
        let mark = self.builder.mark();
        let call = object;
        let object = self.any(object)?;
        let object = self.protect(object, mark, &[key_operand(&key), later]);
        Ok(match key {
            MemberKey::Name(&name) => Reference::Named { object, name },
            MemberKey::Private(&name) => self.private_reference(object, name),
            MemberKey::Invalid => {
                let source = call.span.start;
                self.builder.emit_at(source, Op::ThrowInvalidTarget, &[]);
                // Nothing gets to use this.
                Reference::Keyed {
                    object,
                    key: object,
                    source,
                }
            }
            MemberKey::Computed(expr) => {
                let source = expr.span.start;
                let mark = self.builder.mark();
                let mut key = self.any(expr)?;
                key = self.protect(key, mark, &[later]);
                let is_literal = matches!(expr.kind, ExprKind::Number(_) | ExprKind::String(_));
                if twice && !is_literal {
                    self.builder.emit_at(source, Op::CheckObject, &[object]);
                    let converted = self.builder.alloc();
                    self.builder
                        .emit_at(source, Op::ToPropertyKey, &[converted, key]);
                    key = converted;
                }
                Reference::Keyed {
                    object,
                    key,
                    source,
                }
            }
        })
    }

    fn private_reference(&mut self, object: Reg, name: Ident<'a>) -> Reference<'a> {
        Reference::Private {
            object,
            name: self.read_any(self.place(name)),
            source: name.span.start,
        }
    }

    /// Returns a register with the current value.
    fn read_reference(&mut self, reference: Reference<'a>) -> Reg {
        if let Reference::Variable(place) = reference {
            return self.read_any(place);
        }
        let dst = self.builder.alloc();
        self.read_member(reference, dst);
        dst
    }

    fn read_member(&mut self, reference: Reference<'a>, dst: Reg) {
        let source = reference.source();
        match reference {
            Reference::Variable(place) | Reference::Unresolved { place, .. } => {
                self.read(place, dst);
            }
            Reference::Dynamic { base, place } => self.read_dynamic(base, place, dst),
            Reference::Named { object, name } => {
                let name = self.builder.name(name.name);
                let operands = [dst, object, name];
                self.builder.emit_at(source, Op::GetNamed, &operands);
            }
            Reference::Keyed { object, key, .. } => {
                let operands = [dst, object, key];
                self.builder.emit_at(source, Op::GetKeyed, &operands);
            }
            Reference::Private { object, name, .. } => {
                let operands = [dst, object, name];
                self.builder.emit_at(source, Op::GetPrivate, &operands);
            }
            Reference::Super { base, key, .. } => {
                let operands = [dst, base, key];
                self.builder.emit_at(source, Op::GetSuper, &operands);
            }
        }
    }

    fn write_reference(&mut self, reference: Reference<'a>, value: Reg) {
        let source = reference.source();
        match reference {
            Reference::Variable(place) => self.write(place, value),
            Reference::Unresolved { exists, place } => {
                let name = self.builder.name(place.name.name);
                self.builder
                    .emit_at(source, Op::CheckGlobal, &[exists, name]);
                self.write(place, value);
            }
            Reference::Dynamic { base, place } => self.write_dynamic(base, place, value),
            Reference::Named { object, name } => {
                let name = self.builder.name(name.name);
                let operands = [object, value, name];
                self.builder.emit_at(source, Op::SetNamed, &operands);
            }
            Reference::Keyed { object, key, .. } => {
                let operands = [object, key, value];
                self.builder.emit_at(source, Op::SetKeyed, &operands);
            }
            Reference::Private { object, name, .. } => {
                let operands = [object, name, value];
                self.builder.emit_at(source, Op::SetPrivate, &operands);
            }
            Reference::Super { base, key, .. } => {
                let operands = [base, key, value];
                self.builder.emit_at(source, Op::SetSuper, &operands);
            }
        }
    }

    // Objects

    /// Defines one property of an object literal.
    fn property(&mut self, property: &Property<'a>, object: Reg) -> Result<()> {
        let mark = self.builder.mark();
        let source = property.value.span.start;
        // The name to give to an anonymous function, if known already.
        let name = known_name(&property.key);
        let (op, prefix, prefix_id) = match property.kind {
            PropertyKind::Spread => {
                let value = self.any(&property.value)?;
                self.builder
                    .emit_at(source, Op::CopyProperties, &[object, value]);
                self.builder.release(mark);
                return Ok(());
            }
            PropertyKind::Default => unreachable!("the parser rejects these"),
            PropertyKind::Prototype => {
                let value = self.any(&property.value)?;
                self.builder.emit(Op::SetPrototype, &[object, value]);
                self.builder.release(mark);
                return Ok(());
            }
            PropertyKind::Value => (Op::DefineKeyed, "", 0),
            PropertyKind::Getter => (Op::DefineGetter, "get ", 1),
            PropertyKind::Setter => (Op::DefineSetter, "set ", 2),
        };
        // A constant that holds the key, or a register.
        let constant = match property.key {
            PropertyKey::Name(name) => Some(self.builder.name(name)),
            PropertyKey::String(units) => Some(self.builder.string(units)),
            PropertyKey::Number(_) | PropertyKey::BigInt(_) | PropertyKey::Computed(_) => None,
        };
        // Without a known name, the value may need the key to get one.
        let by_name = property.kind == PropertyKind::Value && constant.is_some() && name.is_some();
        let key = if by_name { 0 } else { self.builder.alloc() };
        match property.key {
            PropertyKey::Number(value) => self.number(value, key),
            PropertyKey::BigInt(text) => self.bigint_key(text, key),
            PropertyKey::Computed(expr) => {
                self.expr(expr, key)?;
                self.builder
                    .emit_at(expr.span.start, Op::ToPropertyKey, &[key, key]);
            }
            PropertyKey::Name(_) | PropertyKey::String(_) => {
                if let (false, Some(constant)) = (by_name, constant) {
                    self.builder.emit(Op::LoadConst, &[key, constant]);
                }
            }
        }

        let value = if is_anonymous_function(&property.value) {
            let value = self.builder.alloc();
            match name.map(|name| format!("{prefix}{name}")) {
                Some(name) => self.named_expr(&property.value, &name, value)?,
                None => self.expr_named_by(&property.value, key, prefix_id, value)?,
            }
            if let ExprKind::Function(function) = property.value.kind
                && function.kind == FunctionKind::Method
            {
                self.set_home(function.span, value, object);
            }
            value
        } else {
            self.any(&property.value)?
        };
        match constant {
            Some(constant) if by_name => {
                self.builder
                    .emit_at(source, Op::DefineNamed, &[object, value, constant]);
            }
            _ => self.builder.emit_at(source, op, &[object, key, value]),
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Assigns to a variable and returns a register with the value.
    fn assign(&mut self, target: Ident<'a>, value: &Expr<'a>, name_function: bool) -> Result<Reg> {
        let name = if name_function { target.name } else { "" };
        let is_constant = matches!(
            value.without_parens().kind,
            ExprKind::Null
                | ExprKind::Bool(_)
                | ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::Function(_)
        );
        if self.is_dynamic(target) || !is_constant && self.may_be_missing(target) {
            let reference = self.assigned_variable(target);
            let result = self.builder.alloc();
            self.named_expr(value, name, result)?;
            self.write_reference(reference, result);
            return Ok(result);
        }
        let place = self.place(target);
        if let Some(reg) = place.plain_register()
            && writes_only_result(value)
        {
            self.named_expr(value, name, reg)?;
            return Ok(reg);
        }
        let value = match value.without_parens().kind {
            ExprKind::Function(_) | ExprKind::Class(_) => {
                let temp = self.builder.alloc();
                self.named_expr(value, name, temp)?;
                temp
            }
            _ => self.any(value)?,
        };
        self.write(place, value);
        Ok(value)
    }

    /// Compiles `target op= value` and returns a register with the result.
    fn compound_assign(
        &mut self,
        op: BinaryOp,
        target: Target<'a>,
        value: &Expr<'a>,
        span: Span,
    ) -> Result<Reg> {
        let later = std::slice::from_ref(value);
        let reference = self.reference(target, later, true)?;
        let mark = self.builder.mark();
        let old = self.read_reference(reference);
        let old = self.protect(old, mark, &[later]);
        let value = self.any(value)?;
        let plain = reference.plain_register();
        let result = plain.unwrap_or_else(|| self.builder.alloc());
        self.builder
            .emit_at(span.start, binary_op(op), &[result, old, value]);
        if plain.is_none() {
            self.write_reference(reference, result);
        }
        Ok(result)
    }

    /// Evaluates arguments into consecutive registers and returns the first.
    fn args(&mut self, args: &[Expr<'a>]) -> Result<Reg> {
        // Registers come in order.
        let first = self.builder.mark();
        for arg in args {
            let reg = self.builder.alloc();
            self.expr(arg, reg)?;
        }
        Ok(if args.is_empty() { 0 } else { first })
    }

    /// Compiles operators, property accesses and calls that nest to the left,
    /// such as `a + b + c` and `a.b(c).d`. Chains can be too long for recursion.
    fn chain(&mut self, expr: &Expr<'a>, dst: Reg) -> Result<()> {
        let mut links = Vec::new();
        let mut innermost = *expr;
        while let Some((link, left)) = Link::split(&innermost) {
            links.push(link);
            innermost = *left;
        }
        links.reverse();

        let mark = self.builder.mark();
        // Holds the results in between. A lone method call has none.
        let is_one_step = match &links[..] {
            [_] => true,
            [first, second] => first.is_method_of(second),
            _ => false,
        };
        let temp = if is_one_step {
            dst
        } else {
            self.builder.alloc()
        };
        let mut rest = links.iter().peekable();
        let mut left = if let Some(Link {
            kind: LinkKind::Call(args, optional),
            span,
        }) = links.first()
            && let Some(member) = chained_member(&innermost)
        {
            // `(a?.b)(c)` passes `a` as `this` too.
            rest.next();
            let result = if rest.peek().is_none() { dst } else { temp };
            let mark = self.builder.mark();
            self.chained_method_call(member, args, *optional, span.start, result)?;
            self.builder.release(mark);
            result
        } else if let Some(Link {
            kind: LinkKind::Call(args, optional),
            ..
        }) = links.first()
            && let ExprKind::Member(Member { object, key, .. }) = &innermost.kind
        {
            // Only a member of `super` is not a link itself.
            rest.next();
            let result = if rest.peek().is_none() { dst } else { temp };
            self.super_method_call(object.span.start, key, args, *optional, result)?;
            result
        } else if let Some(Link {
            kind: LinkKind::Call(args, optional),
            span,
        }) = links.first()
            && let ExprKind::Ident(name) = innermost.kind
            && let name = (Ident {
                name,
                span: innermost.span,
            })
            && (self.is_dynamic(name) || self.scopes.eval_at(name.span).is_some())
        {
            rest.next();
            let result = if rest.peek().is_none() { dst } else { temp };
            self.named_call(name, args, *optional, span.start, result)?;
            result
        } else {
            let left = self.any(&innermost)?;
            self.protect(left, mark, &[links[0].operands()])
        };
        while let Some(link) = rest.next() {
            let mark = self.builder.mark();
            // `a.b(c)` is one step, as the call needs `a` for `this`.
            if let LinkKind::Member(key, optional) = &link.kind
                && let Some(Link {
                    kind: LinkKind::Call(args, optional_call),
                    ..
                }) = rest.peek()
            {
                rest.next();
                let result = if rest.peek().is_none() { dst } else { temp };
                if *optional {
                    self.exit_chain(left);
                }
                self.method_call(left, key, args, *optional_call, result)?;
                self.builder.release(mark);
                left = result;
                continue;
            }
            let result = if rest.peek().is_none() { dst } else { temp };
            let source = link.span.start;
            match link.kind {
                LinkKind::Binary(op, right) => {
                    let right = self.any(right)?;
                    self.builder
                        .emit_at(source, binary_op(op), &[result, left, right]);
                }
                LinkKind::Logical(op, right) => {
                    self.copy(result, left);
                    let end = self.builder.new_label();
                    self.builder.jump(short_circuit(op), &[result], end);
                    self.expr(right, result)?;
                    self.builder.bind(end);
                }
                LinkKind::Call(args, optional) => {
                    if optional {
                        self.exit_chain(left);
                    }
                    if has_spread(args) {
                        let this = self.builder.alloc();
                        self.builder.emit(Op::LoadUndefined, &[this]);
                        self.args_array(args)?;
                        let operands = [result, left, this];
                        self.builder.emit_at(source, Op::CallSpread, &operands);
                    } else {
                        let first = self.args(args)?;
                        let operands = [result, left, first, args.len() as u32];
                        self.builder.emit_at(source, Op::Call, &operands);
                    }
                }
                LinkKind::Member(ref key, optional) => {
                    if optional {
                        self.exit_chain(left);
                    }
                    let member = self.member(left, key)?;
                    self.read_member(member, result);
                }
            }
            self.builder.release(mark);
            left = result;
        }
        self.builder.release(mark);
        Ok(())
    }

    /// Compiles `super[key](args)`, where `super` is at `source`.
    #[inline(never)]
    fn super_method_call(
        &mut self,
        source: u32,
        key: &MemberKey<'a>,
        args: &'a [Expr<'a>],
        optional: bool,
        dst: Reg,
    ) -> Result<()> {
        let outer = self.builder.mark();
        let callee = self.builder.alloc();
        let this = self.builder.alloc();
        let mark = self.builder.mark();
        let reference = self.super_reference(source, key, false)?;
        self.read_member(reference, callee);
        if let Reference::Super { base, .. } = reference {
            self.copy(this, base + 1);
        }
        self.builder.release(mark);
        if optional {
            self.exit_chain(callee);
        }
        self.call_with_this(dst, callee, this, args, reference.source())?;
        self.builder.release(outer);
        Ok(())
    }

    /// Compiles `object[key](args)`, where `object` is already evaluated.
    fn method_call(
        &mut self,
        object: Reg,
        key: &MemberKey<'a>,
        args: &'a [Expr<'a>],
        optional: bool,
        dst: Reg,
    ) -> Result<()> {
        let callee = self.builder.alloc();
        let this = self.builder.alloc();
        self.copy(this, object);
        let mark = self.builder.mark();
        let member = self.member(this, key)?;
        self.read_member(member, callee);
        self.builder.release(mark);
        if optional {
            self.exit_chain(callee);
        }
        self.call_with_this(dst, callee, this, args, member.source())?;
        Ok(())
    }

    /// Calls `callee`. `this` must be the last register in use.
    fn call_with_this(
        &mut self,
        dst: Reg,
        callee: Reg,
        this: Reg,
        args: &[Expr<'a>],
        source: u32,
    ) -> Result<()> {
        if has_spread(args) {
            self.args_array(args)?;
            let operands = [dst, callee, this];
            self.builder.emit_at(source, Op::CallSpread, &operands);
        } else {
            self.args(args)?;
            let operands = [dst, callee, this, args.len() as u32];
            self.builder.emit_at(source, Op::CallMethod, &operands);
        }
        Ok(())
    }

    /// Compiles `(member)(args)`, where `member` is the whole of an optional chain
    /// in parentheses.
    fn chained_method_call(
        &mut self,
        member: &Member<'a>,
        args: &'a [Expr<'a>],
        optional: bool,
        source: u32,
        dst: Reg,
    ) -> Result<()> {
        let callee = self.builder.alloc();
        let this = self.builder.alloc();
        let mark = self.builder.mark();
        let exit = self.builder.new_label();
        let end = self.builder.new_label();
        let outer = self.chain_exit.replace(exit);
        self.expr(member.object, this)?;
        if member.optional {
            self.exit_chain(this);
        }
        let reference = self.member(this, &member.key)?;
        self.read_member(reference, callee);
        self.chain_exit = outer;
        self.builder.jump(Op::Jump, &[], end);
        self.builder.bind(exit);
        self.builder.emit(Op::LoadUndefined, &[callee]);
        self.builder.bind(end);
        self.builder.release(mark);
        if optional {
            self.exit_chain(callee);
        }
        self.call_with_this(dst, callee, this, args, source)?;
        Ok(())
    }

    /// Evaluates the key of a member that is used only once.
    fn member(&mut self, object: Reg, key: &MemberKey<'a>) -> Result<Reference<'a>> {
        Ok(match *key {
            MemberKey::Name(&name) => Reference::Named { object, name },
            MemberKey::Private(&name) => self.private_reference(object, name),
            MemberKey::Invalid => unreachable!("only targets have this"),
            MemberKey::Computed(expr) => Reference::Keyed {
                object,
                key: self.any(expr)?,
                source: expr.span.start,
            },
        })
    }

    /// Returns a copy of `reg` if it is a variable that evaluating `later` could
    /// assign, otherwise `reg` itself. Registers from `mark` on are temporaries.
    fn protect(&mut self, reg: Reg, mark: Reg, later: &[&[Expr<'a>]]) -> Reg {
        let mut later = later.iter().copied().flatten();
        if reg >= mark || !later.any(|expr| self.assigns(expr, reg)) {
            return reg;
        }
        let copy = self.builder.alloc();
        self.builder.emit(Op::Move, &[copy, reg]);
        copy
    }

    /// Whether evaluating `expr` can assign the variable in register `reg`.
    /// Nested functions cannot, as that would make it a captured variable.
    fn assigns(&self, expr: &Expr<'a>, reg: Reg) -> bool {
        let any = |exprs: &[Expr<'a>]| exprs.iter().any(|expr| self.assigns(expr, reg));
        let member = |Member { object, key, .. }: &Member<'a>| {
            any(key_operand(key)) || self.assigns(object, reg)
        };
        let target = |target: &Target<'a>| match target {
            Target::Ident(name) => self.place(*name).location == Location::Register(reg),
            Target::Member(target) => member(target),
        };
        let mut expr = expr;
        loop {
            expr = match &expr.kind {
                ExprKind::Null
                | ExprKind::Bool(_)
                | ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::RegExp { .. }
                | ExprKind::String(_)
                | ExprKind::Ident(_)
                | ExprKind::This
                | ExprKind::Super
                | ExprKind::NewTarget
                | ExprKind::ImportMeta
                | ExprKind::PrivateName(_)
                | ExprKind::TemplateObject(_)
                | ExprKind::Function(_) => return false,
                ExprKind::Template(template) => return any(template.substitutions),
                ExprKind::SuperCall(args) | ExprKind::ImportCall(args, _) => return any(args),
                ExprKind::Update { target: t, .. } => return target(t),
                ExprKind::Sequence(exprs) => return any(exprs),
                ExprKind::Object(properties) => {
                    return properties.iter().any(|property| {
                        let key = match property.key {
                            PropertyKey::Computed(key) => std::slice::from_ref(key),
                            _ => &[],
                        };
                        any(key) || self.assigns(&property.value, reg)
                    });
                }
                ExprKind::Array(elements) => {
                    let mut elements = elements.iter().flatten();
                    return elements.any(|element| self.assigns(element, reg));
                }
                ExprKind::LogicalAssign {
                    target: t, value, ..
                } => {
                    if target(t) {
                        return true;
                    }
                    value
                }
                // Not worth a closer look.
                ExprKind::AssignPattern { .. } | ExprKind::Class(_) => return true,
                ExprKind::Yield { value: None, .. } => return false,
                ExprKind::Paren(inner)
                | ExprKind::OptionalChain(inner)
                | ExprKind::Await(inner)
                | ExprKind::Yield {
                    value: Some(inner), ..
                }
                | ExprKind::Spread(inner) => inner,
                ExprKind::Unary { operand, .. } => operand,
                ExprKind::Assign {
                    target: t, value, ..
                } => {
                    if target(t) {
                        return true;
                    }
                    value
                }
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    if self.assigns(right, reg) {
                        return true;
                    }
                    left
                }
                ExprKind::Call { callee, args, .. } | ExprKind::New { callee, args } => {
                    if any(args) {
                        return true;
                    }
                    callee
                }
                ExprKind::Member(Member { object, key, .. }) => {
                    if any(key_operand(key)) {
                        return true;
                    }
                    object
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    if self.assigns(test, reg) || self.assigns(consequent, reg) {
                        return true;
                    }
                    alternate
                }
            };
        }
    }

    /// Jumps to `label` if `test` converts to `when`, otherwise continues.
    fn jump_if(&mut self, test: &Expr<'a>, label: Label, when: bool) -> Result<()> {
        check_depth(test.span)?;
        let test = test.without_parens();
        match test.kind {
            ExprKind::Bool(value) => {
                if value == when {
                    self.builder.jump(Op::Jump, &[], label);
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Not,
                operand,
            } => self.jump_if(operand, label, !when)?,
            ExprKind::Logical { op, .. } if op != LogicalOp::Nullish => {
                let mut operands = Vec::new();
                let mut rest = test;
                while let ExprKind::Logical { op: o, left, right } = rest.kind
                    && o == op
                {
                    operands.push(right);
                    rest = left;
                }
                operands.push(rest);
                // The value of an operand that decides the result by itself.
                let decisive = op == LogicalOp::Or;
                let last = operands.remove(0);
                let skip = self.builder.new_label();
                let target = if when == decisive { label } else { skip };
                for operand in operands.into_iter().rev() {
                    self.jump_if(operand, target, decisive)?;
                }
                self.jump_if(last, label, when)?;
                self.builder.bind(skip);
            }
            _ => {
                let mark = self.builder.mark();
                let value = self.any(test)?;
                let op = if when {
                    Op::JumpIfTrue
                } else {
                    Op::JumpIfFalse
                };
                self.builder.jump(op, &[value], label);
                self.builder.release(mark);
            }
        }
        Ok(())
    }
}

fn check_depth(span: Span) -> Result<()> {
    if stack::is_exhausted() {
        let kind = CompileErrorKind::TooDeep;
        return Err(CompileError { kind, span });
    }
    Ok(())
}

impl JumpTarget<'_> {
    fn has_label(&self, label: &Ident<'_>) -> bool {
        self.labels.iter().any(|l| l.name == label.name)
    }
}

/// An evaluated assignment target.
#[derive(Clone, Copy)]
enum Reference<'a> {
    Variable(Place<'a>),
    /// A global variable in strict code. `exists` tells whether there was one before the value
    /// was evaluated.
    Unresolved {
        exists: Reg,
        place: Place<'a>,
    },
    /// `base` is the object that has the variable, or empty.
    Dynamic {
        base: Reg,
        place: Place<'a>,
    },
    Named {
        object: Reg,
        name: Ident<'a>,
    },
    Keyed {
        object: Reg,
        key: Reg,
        source: u32,
    },
    Private {
        object: Reg,
        name: Reg,
        source: u32,
    },
    /// `this` is in the register after `base`.
    Super {
        base: Reg,
        key: Reg,
        source: u32,
    },
}

/// The name for a class that does not have one of its own.
#[derive(Clone, Copy)]
enum ClassName<'n> {
    Known(&'n str),
    /// The register with the key to name it after.
    Key(Reg),
}

impl Reference<'_> {
    /// The source offset to report for errors.
    fn source(&self) -> u32 {
        match self {
            Self::Variable(place)
            | Self::Unresolved { place, .. }
            | Self::Dynamic { place, .. } => place.name.span.start,
            Self::Named { name, .. } => name.span.start,
            Self::Keyed { source, .. }
            | Self::Private { source, .. }
            | Self::Super { source, .. } => *source,
        }
    }

    fn plain_register(&self) -> Option<Reg> {
        match self {
            Self::Variable(place) => place.plain_register(),
            _ => None,
        }
    }
}

/// One operator, call or property access of a chain, without its left operand.
struct Link<'a> {
    kind: LinkKind<'a>,
    span: Span,
}

enum LinkKind<'a> {
    Binary(BinaryOp, &'a Expr<'a>),
    Logical(LogicalOp, &'a Expr<'a>),
    /// Whether it is optional comes last, also for members.
    Call(&'a [Expr<'a>], bool),
    Member(MemberKey<'a>, bool),
}

impl<'a> Link<'a> {
    fn split(expr: &Expr<'a>) -> Option<(Self, &'a Expr<'a>)> {
        let (kind, left) = match expr.kind {
            ExprKind::Binary { op, left, right } => (LinkKind::Binary(op, right), left),
            ExprKind::Logical { op, left, right } => (LinkKind::Logical(op, right), left),
            ExprKind::Call {
                mut callee,
                args,
                optional,
                ..
            } => {
                // `(a.b)()` passes `a` as `this` too.
                let mut inner = callee;
                while let ExprKind::Paren(expr) = inner.kind {
                    inner = expr;
                }
                if matches!(inner.kind, ExprKind::Member(_)) {
                    callee = inner;
                }
                (LinkKind::Call(args, optional), callee)
            }
            ExprKind::Member(Member {
                object,
                key,
                optional,
            }) if object.kind != ExprKind::Super => (LinkKind::Member(key, optional), object),
            _ => return None,
        };
        let span = expr.span;
        Some((Self { kind, span }, left))
    }

    /// Whether this is a property access and `next` calls the result.
    fn is_method_of(&self, next: &Self) -> bool {
        matches!(
            (&self.kind, &next.kind),
            (LinkKind::Member(..), LinkKind::Call(..))
        )
    }

    fn operands(&self) -> &[Expr<'a>] {
        match &self.kind {
            LinkKind::Binary(_, right) | LinkKind::Logical(_, right) => std::slice::from_ref(right),
            LinkKind::Call(args, _) => args,
            LinkKind::Member(key, _) => key_operand(key),
        }
    }
}

/// Returns the last member of an optional chain in parentheses.
fn chained_member<'e, 'a>(expr: &'e Expr<'a>) -> Option<&'e Member<'a>> {
    match &expr.without_parens().kind {
        ExprKind::OptionalChain(Expr {
            kind: ExprKind::Member(member),
            ..
        }) if matches!(expr.kind, ExprKind::Paren(_)) => Some(member),
        _ => None,
    }
}

fn has_spread(args: &[Expr<'_>]) -> bool {
    let mut args = args.iter();
    args.any(|arg| matches!(arg.kind, ExprKind::Spread(_)))
}

/// Returns the jump that skips the right operand.
fn short_circuit(op: LogicalOp) -> Op {
    match op {
        LogicalOp::And => Op::JumpIfFalse,
        LogicalOp::Or => Op::JumpIfTrue,
        LogicalOp::Nullish => Op::JumpIfNotNullish,
    }
}

/// Returns where the name of a variable starts.
fn target_start(target: &Target<'_>) -> Option<u32> {
    match target {
        Target::Ident(name) => Some(name.span.start),
        Target::Member(_) => None,
    }
}

/// Returns the expression that has to be evaluated for `key`, if any.
fn key_operand<'k, 'a>(key: &'k MemberKey<'a>) -> &'k [Expr<'a>] {
    match key {
        MemberKey::Name(_) | MemberKey::Private(_) | MemberKey::Invalid => &[],
        MemberKey::Computed(expr) => std::slice::from_ref(expr),
    }
}

/// <https://tc39.es/ecma262/#sec-isanonymousfunctiondefinition>
fn is_anonymous_function(expr: &Expr<'_>) -> bool {
    match expr.without_parens().kind {
        ExprKind::Function(function) => function.name.is_none(),
        ExprKind::Class(class) => class.name.is_none(),
        _ => false,
    }
}

/// Returns the name for a function with this key, unless it is only known at run
/// time. That is also so if it has a surrogate without a partner.
fn known_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::Name(name) => Some((*name).to_owned()),
        PropertyKey::String(units) => String::from_utf16(units).ok(),
        PropertyKey::Number(_) | PropertyKey::BigInt(_) | PropertyKey::Computed(_) => None,
    }
}

/// Returns what goes before the name of the function, and the operand that stands for
/// the kind.
fn method_prefix(kind: MethodKind) -> (&'static str, u32) {
    match kind {
        MethodKind::Method => ("", 0),
        MethodKind::Getter => ("get ", 1),
        MethodKind::Setter => ("set ", 2),
    }
}

/// Whether an element of a class with records has one.
fn has_record(member: &ClassMember<'_>) -> bool {
    match member.kind {
        // Private methods without decorators do not have to wait for the others.
        ClassMemberKind::Method { key, .. } => {
            matches!(key, ClassKey::Public(_)) || !member.decorators.is_empty()
        }
        ClassMemberKind::Field { .. } => !member.decorators.is_empty(),
        ClassMemberKind::Accessor { .. } => true,
        ClassMemberKind::Constructor(_) | ClassMemberKind::StaticBlock(_) => false,
    }
}

/// Returns the position of the record for an element.
fn record_index(class: &Class<'_>, member: &ClassMember<'_>) -> u32 {
    let before = class
        .members
        .iter()
        .take_while(|other| other.span != member.span);
    before.filter(|other| has_record(other)).count() as u32 + 1
}

/// Compiles the constructor of a class that does not define one.
/// <https://tc39.es/ecma262/#sec-runtime-semantics-classdefinitionevaluation>
fn default_constructor<'a>(
    class: &Class<'a>,
    name: &str,
    scopes: &ScopeTree<'a>,
    slots: &HashMap<BindingId, u32>,
) -> Result<CodeBlock> {
    // It uses no variables, so the scope does not matter.
    let mut c = Compiler::new(scopes, slots, ScopeTree::SCRIPT, true);
    let source = class.span.start;
    c.builder.emit_at(source, Op::CheckConstructs, &[]);
    let is_derived = class.heritage.is_some();
    if is_derived {
        let [callee, constructor, result, new_target, args] = [(); 5].map(|()| c.builder.alloc());
        c.builder.emit(Op::LoadCallee, &[callee]);
        c.builder
            .emit(Op::GetSuperConstructor, &[constructor, callee]);
        c.builder.emit(Op::LoadNewTarget, &[new_target]);
        c.builder.emit(Op::CreateRest, &[args, 0]);
        let operands = [result, constructor, new_target];
        c.builder.emit_at(source, Op::SuperCallSpread, &operands);
        let operands = [args, result, callee];
        c.builder.emit_at(source, Op::InitializeInstance, &operands);
        c.builder.emit(Op::Return, &[result]);
    } else {
        if class.has_instance_elements() {
            c.initialize_instance(source);
        }
        c.builder.emit(Op::ReturnUndefined, &[]);
    }
    let kind = if is_derived {
        FunctionKind::DerivedConstructor
    } else {
        FunctionKind::Constructor
    };
    let name = class.name.map_or(name, |name| name.name).to_owned();
    let code = c.finish(CodeKind::Function(kind), name, 0, class.span)?;
    Ok(CodeBlock {
        uses_arguments: is_derived,
        ..code
    })
}

/// Compiles a function. `class` is set for its constructor.
fn compile_function<'a>(
    function: &Function<'a>,
    name: &str,
    class: Option<&Class<'a>>,
    scopes: &ScopeTree<'a>,
    slots: &HashMap<BindingId, u32>,
) -> Result<CodeBlock> {
    let scope = scopes.scope_at(function.span);
    let scope = scope.expect("every function has a scope");
    let mut c = Compiler::new(scopes, slots, scope, function.strict);
    c.is_derived = function.kind == FunctionKind::DerivedConstructor;
    let span = class.map_or(function.span, |class| class.span);
    if class.is_some() {
        c.builder.emit_at(span.start, Op::CheckConstructs, &[]);
    }

    // Arguments arrive in the first registers. A parameter that is just a name
    // keeps its register. Of several with one name, the last one counts.
    let params = &function.params;
    let mut args = Vec::with_capacity(params.items.len());
    for item in params.items {
        let reg = c.builder.alloc();
        let id = item.target.as_ident().map(|name| {
            let id = scopes.resolve(name.span);
            id.expect("parameters are declared")
        });
        c.registers.extend(id.map(|id| (id, reg)));
        args.push((id, reg));
    }
    c.flow = function.flow;
    if function.flow != Flow::Normal {
        c.coroutine = Some(c.builder.alloc());
    }
    if function.flow == Flow::Async {
        c.builder.emit(Op::StartAsync, &[c.coroutine()]);
    }
    let covered_start = c.builder.position();
    c.open_scope(scope);
    for id in &scopes.scope(scope).bindings {
        if params.is_simple() || scopes.binding(*id).kind != BindingKind::Param {
            c.enter_binding(*id);
        }
    }
    if !c.is_derived && class.is_some_and(Class::has_instance_elements) {
        c.initialize_instance(span.start);
    }
    if !params.is_simple() {
        c.bind_params(params, &args)?;
    }
    if function.flow.is_generator() {
        c.builder
            .emit_at(span.start, Op::CreateGenerator, &[c.coroutine()]);
    }
    if let Some(body) = scopes.body_scope(scope) {
        c.open_body(scope, body);
    }
    match &function.body {
        FunctionBody::Block(body) => {
            c.hoist_functions(*body)?;
            c.stmts(body)?;
            c.return_(None);
        }
        FunctionBody::Expr(expr) => {
            let value = c.any(expr)?;
            c.return_(Some(value));
        }
    }
    if function.flow == Flow::Async {
        c.reject_on_exception(covered_start);
    }
    let name = function.name.map_or(name, |name| name.name).to_owned();
    let kind = CodeKind::Function(function.kind);
    let code = c.finish(kind, name, args.len() as u32, span)?;
    let scope = scopes.scope(scope);
    let mut bindings = scope.bindings.iter();
    let uses_arguments = params.rest.is_some()
        || bindings.any(|id| scopes.binding(*id).kind == BindingKind::Arguments);
    let mapped_params = if scope.maps_arguments {
        let ids: Vec<_> = args.iter().filter_map(|(id, _)| *id).collect();
        let is_hidden = |i: usize| ids[i + 1..].contains(&ids[i]);
        let slot = |i: usize| (!is_hidden(i)).then(|| slots[&ids[i]]);
        (0..ids.len()).map(slot).collect()
    } else {
        Vec::new()
    };
    Ok(CodeBlock {
        has_simple_params: params.is_simple(),
        length: params.length() as u32,
        uses_arguments,
        mapped_params,
        ..code
    })
}

impl<'a> Compiler<'a, '_> {
    /// Ends an async function. Nothing gets out of it except through the promise.
    fn reject_on_exception(&mut self, covered_start: u32) {
        let end = self.builder.position();
        let exception = self.builder.alloc();
        self.builder.handle(covered_start, end, &[], exception);
        let operands = [exception, self.coroutine(), exception];
        self.builder.emit(Op::AsyncThrow, &operands);
        self.builder.emit(Op::Return, &[exception]);
    }

    /// Binds parameters that are not just names. `args` has the variable of each, if
    /// it is a name, and the register of the argument.
    fn bind_params(
        &mut self,
        params: &Params<'a>,
        args: &[(Option<BindingId>, Reg)],
    ) -> Result<()> {
        for (item, (_, arg)) in params.items.iter().zip(args) {
            let name = item.target.as_ident();
            self.default(item.default.as_ref(), name, *arg)?;
            self.bind(&item.target, *arg, Binds::New)?;
        }
        if let Some(rest) = &params.rest {
            let mark = self.builder.mark();
            let value = self.builder.alloc();
            self.builder
                .emit(Op::CreateRest, &[value, params.items.len() as u32]);
            self.bind(rest, value, Binds::New)?;
            self.builder.release(mark);
        }
        Ok(())
    }

    /// Creates the fields and private methods of `this`, for the constructor of a class
    /// without a parent.
    fn initialize_instance(&mut self, source: u32) {
        let mark = self.builder.mark();
        let (this, callee) = (self.builder.alloc(), self.builder.alloc());
        self.builder.emit(Op::LoadThis, &[this]);
        self.builder.emit(Op::LoadCallee, &[callee]);
        self.builder
            .emit_at(source, Op::InitializeInstance, &[this, this, callee]);
        self.builder.release(mark);
    }

    /// Opens the separate scope for the body of a function. A `var` with the name
    /// of a parameter starts with its value.
    fn open_body(&mut self, function: ScopeId, body: ScopeId) {
        self.open_scope(body);
        for id in &self.scopes.scope(body).bindings {
            let binding = self.scopes.binding(*id);
            if binding.kind == BindingKind::EvalVars {
                self.enter_binding(*id);
            }
            if binding.kind != BindingKind::Var {
                continue;
            }
            // Only the location matters, there are no errors to report.
            let span = Span { start: 0, end: 0 };
            let name = Ident {
                name: binding.name,
                span,
            };
            let param = self.scopes.lookup(function, binding.name).filter(|id| {
                let kind = self.scopes.binding(*id).kind;
                matches!(kind, BindingKind::Param | BindingKind::Arguments)
            });
            let mark = self.builder.mark();
            let value = self.builder.alloc();
            match param {
                Some(param) => self.read(self.place_of(param, name), value),
                // Something else may have used the register before.
                None => self.builder.emit(Op::LoadUndefined, &[value]),
            }
            self.store(self.place_of(*id, name), value);
            self.builder.release(mark);
        }
    }

    /// Gives a variable of the function scope the value it has on entry.
    fn enter_binding(&mut self, id: BindingId) {
        let binding = self.scopes.binding(id);
        let env = self.envs.last().map(|(_, env)| *env);
        // Where to load the value, and the slot to move it to if captured.
        let mark = self.builder.mark();
        let (reg, slot) = match (binding.captured, env) {
            (true, Some(env)) => {
                let reg = match binding.kind {
                    BindingKind::Param => self.registers[&id],
                    _ => self.builder.alloc(),
                };
                (reg, Some((env, self.slots[&id])))
            }
            _ => (self.registers[&id], None),
        };
        match binding.kind {
            BindingKind::Param => {}
            // Registers start out as `undefined`, slots do not.
            BindingKind::Var => {
                if slot.is_some() {
                    self.builder.emit(Op::LoadUndefined, &[reg]);
                }
            }
            BindingKind::FunctionName => self.builder.emit(Op::LoadCallee, &[reg]),
            BindingKind::This if self.is_derived => self.builder.emit(Op::LoadEmpty, &[reg]),
            BindingKind::This => self.builder.emit(Op::LoadThis, &[reg]),
            BindingKind::HomeObject => self.builder.emit(Op::LoadHomeObject, &[reg]),
            BindingKind::NewTarget => self.builder.emit(Op::LoadNewTarget, &[reg]),
            BindingKind::Callee => self.builder.emit(Op::LoadCallee, &[reg]),
            BindingKind::EvalVars => self.builder.emit(Op::NewScopeObject, &[reg]),
            BindingKind::Arguments => {
                let env = env.unwrap_or(reg);
                self.builder.emit(Op::CreateArguments, &[reg, env]);
            }
            // Set when hoisted, or when the declaration runs.
            BindingKind::CatchParam
            | BindingKind::Function
            | BindingKind::Let
            | BindingKind::Const
            | BindingKind::Import
            | BindingKind::WithObject
            | BindingKind::ClassInternal => {
                self.builder.release(mark);
                return;
            }
        }
        if let Some((env, slot)) = slot {
            self.builder.emit(Op::SetEnv, &[env, slot, reg]);
        }
        self.builder.release(mark);
    }
}

/// Whether [`Compiler::expr`] writes to the destination only once it is done
/// with every variable that `expr` reads.
fn writes_only_result(expr: &Expr<'_>) -> bool {
    match expr.kind {
        ExprKind::Paren(inner) => writes_only_result(inner),
        ExprKind::Conditional {
            consequent,
            alternate,
            ..
        } => writes_only_result(consequent) && writes_only_result(alternate),
        ExprKind::Sequence(exprs) => exprs.last().is_some_and(writes_only_result),
        // These store an intermediate value first.
        ExprKind::Logical { .. }
        | ExprKind::Update { .. }
        | ExprKind::Object(_)
        | ExprKind::Array(_) => false,
        _ => true,
    }
}

fn binary_op(op: BinaryOp) -> Op {
    match op {
        BinaryOp::Add => Op::Add,
        BinaryOp::Sub => Op::Sub,
        BinaryOp::Mul => Op::Mul,
        BinaryOp::Div => Op::Div,
        BinaryOp::Rem => Op::Rem,
        BinaryOp::Exp => Op::Exp,
        BinaryOp::Shl => Op::Shl,
        BinaryOp::Shr => Op::Shr,
        BinaryOp::UShr => Op::UShr,
        BinaryOp::BitAnd => Op::BitAnd,
        BinaryOp::BitOr => Op::BitOr,
        BinaryOp::BitXor => Op::BitXor,
        BinaryOp::Eq => Op::Eq,
        BinaryOp::NotEq => Op::NotEq,
        BinaryOp::StrictEq => Op::StrictEq,
        BinaryOp::StrictNotEq => Op::StrictNotEq,
        BinaryOp::Lt => Op::Lt,
        BinaryOp::LtEq => Op::LtEq,
        BinaryOp::Gt => Op::Gt,
        BinaryOp::GtEq => Op::GtEq,
        BinaryOp::In => Op::In,
        BinaryOp::Instanceof => Op::Instanceof,
    }
}
