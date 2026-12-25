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

use std::collections::{HashMap, HashSet};
use std::fmt;

use pwjs_syntax::Span;
use pwjs_syntax::ast::*;
use pwjs_syntax::scope::{Binding, BindingId, BindingKind, ScopeId, ScopeKind, ScopeTree};

use crate::builder::{Builder, Label, Reg};
use crate::code::{CodeBlock, CodeKind, Global, GlobalKind};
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
    /// More registers or captured variables than the encoding allows.
    FunctionTooLarge,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            CompileErrorKind::Unsupported(feature) => write!(f, "not supported yet: {feature}"),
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
            kind: match binding.kind {
                BindingKind::Var => GlobalKind::Var,
                BindingKind::Function => GlobalKind::Function,
                BindingKind::Let => GlobalKind::Let,
                BindingKind::Const => GlobalKind::Const,
                BindingKind::Param
                | BindingKind::Arguments
                | BindingKind::CatchParam
                | BindingKind::This
                | BindingKind::FunctionName => {
                    unreachable!("only functions have these")
                }
            },
        }
    });
    let globals = globals.collect();
    let span = Span { start: 0, end: 0 };
    let code = compiler.finish(CodeKind::Script, String::new(), 0, span)?;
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
    builder: Builder,
    functions: Vec<CodeBlock>,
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

impl From<VarKind> for Binds {
    fn from(kind: VarKind) -> Self {
        match kind {
            VarKind::Var => Self::Existing,
            VarKind::Let | VarKind::Const => Self::New,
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
            builder: Builder::default(),
            functions: Vec::new(),
            registers: HashMap::new(),
            envs: Vec::new(),
            initialized: HashSet::new(),
            completion: None,
            control: Vec::new(),
            pending_labels: &[],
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
            name,
            strict: self.strict,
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
            globals: Vec::new(),
            handlers: self.builder.handlers,
            positions: self.builder.positions,
        })
    }

    // Functions

    /// Compiles `function` and loads a closure of it into `dst`. `name` is for
    /// functions without one of their own.
    fn closure(&mut self, function: &Function<'a>, name: &str, dst: Reg) -> Result<()> {
        let code = compile_function(function, name, self.scopes, self.slots)?;
        let index = self.functions.len() as u32;
        self.functions.push(code);
        let mark = self.builder.mark();
        let env = self.current_env();
        self.builder.emit(Op::NewClosure, &[dst, env, index]);
        self.builder.release(mark);
        Ok(())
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
        let functions = stmts.into_iter().filter_map(|stmt| match stmt.kind {
            StmtKind::Function(function) => {
                Some((function.name.expect("declarations have a name"), function))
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
                let place = self.place(name);
                self.initialize(place, |c, dst| c.closure(function, "", dst))?;
            }
        }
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
        stmts.iter().try_for_each(|stmt| self.stmt(stmt))
    }

    fn stmt(&mut self, stmt: &'a Stmt<'a>) -> Result<()> {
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
            )
        {
            self.builder.emit(Op::LoadUndefined, &[completion]);
        }
        match &stmt.kind {
            // Function declarations are hoisted.
            StmtKind::Empty | StmtKind::Debugger | StmtKind::Function(_) => {}
            StmtKind::Expr(expr) => match self.completion {
                Some(completion) => self.expr(expr, completion)?,
                None => self.effect(expr)?,
            },
            StmtKind::Var(decl) => self.var_decl(decl)?,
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
                (Exit::Return, Some(value)) => self.builder.emit(Op::Return, &[value]),
                (Exit::Return, None) => self.builder.emit(Op::ReturnUndefined, &[]),
            },
        }
        let end = self.builder.position();
        for (index, start) in left {
            if let Control::Catch(holes) | Control::Iterator(_, _, holes) = &mut self.control[index]
            {
                holes.push((start, end));
            }
        }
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

        // The way in without an exception, then the one with an exception.
        let Some(Control::Finally(Finally { label, exits, .. })) = self.control.pop() else {
            unreachable!("nested statements remove their entries");
        };
        self.builder.emit(Op::LoadInt, &[next, 0]);
        self.builder.jump(Op::Jump, &[], label);
        let end = self.builder.position();
        self.builder.handle(start, end, &[], value);
        self.builder.emit(Op::LoadInt, &[next, 1]);
        self.builder.bind(label);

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

        self.when(next, 1, |c| {
            c.builder.emit_at(span.start, Op::Throw, &[value]);
        });
        for (exit, index) in exits.into_iter().zip(2..) {
            self.when(next, index, |c| c.leave(exit, Some(value)));
        }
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
        let mark = self.builder.mark();
        match pattern {
            Pattern::Ident(name) if binds == Binds::New => {
                self.initialize_new(*name, |c, dst| {
                    c.copy(dst, value);
                    Ok(())
                })?;
            }
            Pattern::Ident(name) => {
                let place = self.place(*name);
                self.write(place, value);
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
        let end = self.builder.position();
        self.builder.emit_at(source, Op::IteratorClose, &[iterator]);
        self.abandon_on_exception(iterator, start, end, &[], source);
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
    ) {
        let after = self.builder.new_label();
        self.builder.jump(Op::Jump, &[], after);
        let mark = self.builder.mark();
        let exception = self.builder.alloc();
        self.builder.handle(start, end, holes, exception);
        self.builder
            .emit_at(source, Op::IteratorAbandon, &[iterator]);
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
            PropertyKey::Computed(expr) => {
                self.expr(expr, dst)?;
                self.builder
                    .emit_at(expr.span.start, Op::ToPropertyKey, &[dst, dst]);
            }
        }
        Ok(())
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
                self.bind(target, value, Binds::from(decl.kind))
            }
        }
    }

    fn for_in(&mut self, for_: &'a ForIn<'a>, span: Span, labels: &'a [Ident<'a>]) -> Result<()> {
        if for_.kind == ForInKind::Of {
            return self.for_of(for_, span, labels);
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
        let iterator = self.get_iterator(iterable, source);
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
        self.control
            .push(Control::Iterator(iterator, source, Vec::new()));
        let first = self.builder.position();
        self.builder.bind(start);
        let value_mark = self.builder.mark();
        let value = self.builder.alloc();
        self.builder
            .positions
            .push((self.builder.position(), source));
        self.builder.jump(Op::IteratorNext, &[value, iterator], end);
        self.bind_iteration(&for_.head, env, value)?;
        self.builder.release(value_mark);
        self.loop_body(&for_.body, target)?;
        self.builder.jump(Op::Loop, &[], start);
        let last = self.builder.position();
        let Some(Control::Iterator(_, _, holes)) = self.control.pop() else {
            unreachable!("nested statements remove their entries");
        };
        self.builder.bind(broken);
        self.builder.emit_at(source, Op::IteratorClose, &[iterator]);
        self.abandon_on_exception(iterator, first, last, &holes, source);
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
        let mark = self.builder.mark();
        match expr.kind {
            ExprKind::Null => self.builder.emit(Op::LoadNull, &[dst]),
            ExprKind::Bool(true) => self.builder.emit(Op::LoadTrue, &[dst]),
            ExprKind::Bool(false) => self.builder.emit(Op::LoadFalse, &[dst]),
            ExprKind::Number(value) => self.number(value, dst),
            ExprKind::String(value) => {
                let value = self.builder.string(value);
                self.builder.emit(Op::LoadConst, &[dst, value]);
            }
            ExprKind::Ident(name) => {
                let span = expr.span;
                let place = self.place(Ident { name, span });
                self.read(place, dst);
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
                let place = self.place(Ident { name, span });
                Ok(self.read_any(place))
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
            let place = self.place(Ident { name, span });
            if place.location == Location::Global {
                let value = self.builder.alloc();
                let name = self.builder.name(name);
                let operands = [value, name];
                self.builder
                    .emit_at(span.start, Op::GetGlobalForTypeof, &operands);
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
                    Reference::Variable(_) => unreachable!("the target is a member"),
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
        if self.scopes.resolve(inner.span).is_some() {
            // Declared variables cannot be deleted.
            self.builder.emit(Op::LoadFalse, &[dst]);
        } else {
            let name = self.builder.name(name);
            self.builder.emit(Op::DeleteGlobal, &[dst, name]);
        }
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
            Target::Ident(name) => return Ok(Reference::Variable(self.place(name))),
            Target::Member(member) => member,
        };
        let mark = self.builder.mark();
        let object = self.any(object)?;
        let object = self.protect(object, mark, &[key_operand(&key), later]);
        Ok(match key {
            MemberKey::Name(name) => Reference::Named { object, name },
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
            Reference::Variable(place) => self.read(place, dst),
            Reference::Named { object, name } => {
                let name = self.builder.name(name.name);
                let operands = [dst, object, name];
                self.builder.emit_at(source, Op::GetNamed, &operands);
            }
            Reference::Keyed { object, key, .. } => {
                let operands = [dst, object, key];
                self.builder.emit_at(source, Op::GetKeyed, &operands);
            }
        }
    }

    fn write_reference(&mut self, reference: Reference<'a>, value: Reg) {
        let source = reference.source();
        match reference {
            Reference::Variable(place) => self.write(place, value),
            Reference::Named { object, name } => {
                let name = self.builder.name(name.name);
                let operands = [object, value, name];
                self.builder.emit_at(source, Op::SetNamed, &operands);
            }
            Reference::Keyed { object, key, .. } => {
                let operands = [object, key, value];
                self.builder.emit_at(source, Op::SetKeyed, &operands);
            }
        }
    }

    // Objects

    /// Defines one property of an object literal.
    fn property(&mut self, property: &Property<'a>, object: Reg) -> Result<()> {
        let mark = self.builder.mark();
        let source = property.value.span.start;
        // The name to give to an anonymous function, if known already.
        let name = match property.key {
            PropertyKey::Name(name) => Some(name.to_owned()),
            PropertyKey::String(units) => Some(String::from_utf16_lossy(units)),
            PropertyKey::Number(_) | PropertyKey::Computed(_) => None,
        };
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
            PropertyKey::Number(_) | PropertyKey::Computed(_) => None,
        };
        let by_name = property.kind == PropertyKind::Value && constant.is_some();
        let key = if by_name { 0 } else { self.builder.alloc() };
        match property.key {
            PropertyKey::Number(value) => self.number(value, key),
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
            let known = name.map(|name| format!("{prefix}{name}"));
            self.named_expr(&property.value, known.as_deref().unwrap_or(""), value)?;
            if known.is_none() {
                self.builder
                    .emit(Op::NameFunction, &[value, key, prefix_id]);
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
        let place = self.place(target);
        if let Some(reg) = place.plain_register()
            && writes_only_result(value)
        {
            self.named_expr(value, name, reg)?;
            return Ok(reg);
        }
        let value = match value.without_parens().kind {
            ExprKind::Function(_) => {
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
            MemberKey::Name(name) => Reference::Named { object, name },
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
                | ExprKind::String(_)
                | ExprKind::Ident(_)
                | ExprKind::This
                | ExprKind::Function(_) => return false,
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
                ExprKind::AssignPattern { .. } => return true,
                ExprKind::Paren(inner)
                | ExprKind::OptionalChain(inner)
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

impl JumpTarget<'_> {
    fn has_label(&self, label: &Ident<'_>) -> bool {
        self.labels.iter().any(|l| l.name == label.name)
    }
}

/// An evaluated assignment target.
#[derive(Clone, Copy)]
enum Reference<'a> {
    Variable(Place<'a>),
    Named { object: Reg, name: Ident<'a> },
    Keyed { object: Reg, key: Reg, source: u32 },
}

impl Reference<'_> {
    /// The source offset to report for errors.
    fn source(&self) -> u32 {
        match self {
            Self::Variable(place) => place.name.span.start,
            Self::Named { name, .. } => name.span.start,
            Self::Keyed { source, .. } => *source,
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
            }) => (LinkKind::Member(key, optional), object),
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
        MemberKey::Name(_) => &[],
        MemberKey::Computed(expr) => std::slice::from_ref(expr),
    }
}

/// <https://tc39.es/ecma262/#sec-isanonymousfunctiondefinition>
fn is_anonymous_function(expr: &Expr<'_>) -> bool {
    matches!(expr.without_parens().kind, ExprKind::Function(function) if function.name.is_none())
}

fn compile_function<'a>(
    function: &Function<'a>,
    name: &str,
    scopes: &ScopeTree<'a>,
    slots: &HashMap<BindingId, u32>,
) -> Result<CodeBlock> {
    let scope = scopes.scope_at(function.span);
    let scope = scope.expect("every function has a scope");
    let mut c = Compiler::new(scopes, slots, scope, function.strict);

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
    c.open_scope(scope);
    for id in &scopes.scope(scope).bindings {
        if params.is_simple() || scopes.binding(*id).kind != BindingKind::Param {
            c.enter_binding(*id);
        }
    }
    if !params.is_simple() {
        c.bind_params(params, &args)?;
    }
    if let Some(body) = scopes.body_scope(scope) {
        c.open_body(scope, body);
    }
    match &function.body {
        FunctionBody::Block(body) => {
            c.hoist_functions(*body)?;
            c.stmts(body)?;
            c.builder.emit(Op::ReturnUndefined, &[]);
        }
        FunctionBody::Expr(expr) => {
            let value = c.any(expr)?;
            c.builder.emit(Op::Return, &[value]);
        }
    }
    let name = function.name.map_or(name, |name| name.name).to_owned();
    let kind = CodeKind::Function(function.kind);
    let code = c.finish(kind, name, args.len() as u32, function.span)?;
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

    /// Opens the separate scope for the body of a function. A `var` with the name
    /// of a parameter starts with its value.
    fn open_body(&mut self, function: ScopeId, body: ScopeId) {
        self.open_scope(body);
        for id in &self.scopes.scope(body).bindings {
            let binding = self.scopes.binding(*id);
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
            BindingKind::This => self.builder.emit(Op::LoadThis, &[reg]),
            BindingKind::Arguments => {
                let env = env.unwrap_or(reg);
                self.builder.emit(Op::CreateArguments, &[reg, env]);
            }
            // Set when hoisted, or when the declaration runs.
            BindingKind::CatchParam
            | BindingKind::Function
            | BindingKind::Let
            | BindingKind::Const => {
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
