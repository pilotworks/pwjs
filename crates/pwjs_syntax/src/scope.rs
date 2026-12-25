//! Scope analysis: declares every name, reports conflicting declarations,
//! resolves identifiers and finds the variables that closures capture.
//!
//! The syntax tree stays untouched. Results are keyed by the source position of
//! identifiers and scopes, which is unique for each of them.

use std::collections::HashMap;

use crate::ast::*;
use crate::parser::{ParseError, ParseErrorKind};
use crate::token::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BindingId(u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Script,
    /// Parameters and body share one scope, which is only valid while
    /// parameters are plain names.
    Function(FunctionKind),
    Block,
    /// The head of a `for` or `for...in` that declares with `let` or `const`. Each iteration
    /// needs its own copy of the captured bindings.
    For,
    Switch,
    /// The parameter and body of a `catch`.
    Catch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub kind: ScopeKind,
    /// `None` only for the script.
    pub parent: Option<ScopeId>,
    pub bindings: Vec<BindingId>,
    /// Whether any binding is captured, so that the scope needs an environment
    /// on the heap.
    pub has_captures: bool,
    /// Whether this is a sloppy function with parameters and an `arguments`
    /// object, which share their values. All parameters are captured then.
    pub maps_arguments: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    Param,
    Var,
    Function,
    Let,
    Const,
    CatchParam,
    /// The implicit `arguments` object, also when `var arguments` names it.
    Arguments,
    /// The value of `this` in a function, if anything uses it. Its name is
    /// `this`, which no other binding can have.
    This,
    /// The name of a function expression, visible inside it. Assigning to it
    /// does nothing in sloppy mode and throws in strict mode.
    FunctionName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding<'a> {
    pub name: &'a str,
    pub kind: BindingKind,
    pub scope: ScopeId,
    /// Whether an inner function uses it, so that it must live on the heap.
    ///
    /// Bindings of the script scope are global whatever this says, because
    /// scripts that run later can see them.
    pub captured: bool,
}

#[derive(Debug)]
pub struct ScopeTree<'a> {
    scopes: Vec<Scope>,
    bindings: Vec<Binding<'a>>,
    names: HashMap<(ScopeId, &'a str), BindingId>,
    /// Scopes by the start of the node that creates them.
    scope_starts: HashMap<u32, ScopeId>,
    /// Bindings by the start of each identifier that refers to them.
    resolved: HashMap<u32, BindingId>,
}

impl<'a> ScopeTree<'a> {
    /// The scope of the whole script.
    pub const SCRIPT: ScopeId = ScopeId(0);

    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }

    pub fn scope(&self, id: ScopeId) -> &Scope {
        &self.scopes[id.0 as usize]
    }

    pub fn binding(&self, id: BindingId) -> &Binding<'a> {
        &self.bindings[id.0 as usize]
    }

    /// Looks up a name declared directly in `scope`.
    pub fn lookup(&self, scope: ScopeId, name: &'a str) -> Option<BindingId> {
        self.names.get(&(scope, name)).copied()
    }

    /// Returns the scope of the function, block, `for` or `switch` at `span`.
    /// Functions always have one. The others have one only if they declare
    /// something.
    pub fn scope_at(&self, span: Span) -> Option<ScopeId> {
        self.scope_starts.get(&span.start).copied()
    }

    /// Returns what the identifier at `span` refers to, or `None` for a global
    /// that this script does not declare. A `this` works like an identifier, with
    /// `None` for the one at the top level. Declared names resolve too, except
    /// the name of a function expression.
    pub fn resolve(&self, span: Span) -> Option<BindingId> {
        self.resolved.get(&span.start).copied()
    }
}

/// Analyzes a parsed script. Fails on conflicting declarations, which are syntax
/// errors.
pub fn analyze_scopes<'a>(program: &Program<'a>) -> Result<ScopeTree<'a>, ParseError> {
    let mut analyzer = Analyzer {
        tree: ScopeTree {
            scopes: Vec::new(),
            bindings: Vec::new(),
            names: HashMap::new(),
            scope_starts: HashMap::new(),
            resolved: HashMap::new(),
        },
        references: Vec::new(),
        sloppy_functions: Vec::new(),
        current: ScopeTree::SCRIPT,
        strict: program.strict,
    };
    analyzer.push_scope(ScopeKind::Script, None);
    analyzer.hoist(program.body)?;
    analyzer.visit_stmts(program.body)?;
    analyzer.resolve_references();
    analyzer.map_arguments();
    Ok(analyzer.tree)
}

struct Analyzer<'a> {
    tree: ScopeTree<'a>,
    /// Identifiers with the scope they appear in. Resolved last, because a `var`
    /// further down can still declare them.
    references: Vec<(ScopeId, Ident<'a>)>,
    sloppy_functions: Vec<ScopeId>,
    current: ScopeId,
    strict: bool,
}

type Result<T, E = ParseError> = std::result::Result<T, E>;

impl<'a> Analyzer<'a> {
    // Scopes and bindings

    fn push_scope(&mut self, kind: ScopeKind, parent: Option<ScopeId>) -> ScopeId {
        let id = ScopeId(self.tree.scopes.len() as u32);
        self.tree.scopes.push(Scope {
            kind,
            parent,
            bindings: Vec::new(),
            has_captures: false,
            maps_arguments: false,
        });
        id
    }

    /// Runs `visit` inside a new scope for the node at `span`.
    fn in_scope(
        &mut self,
        kind: ScopeKind,
        span: Span,
        visit: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let outer = self.current;
        self.current = self.push_scope(kind, Some(outer));
        let previous = self.tree.scope_starts.insert(span.start, self.current);
        debug_assert!(previous.is_none(), "two scopes start at {}", span.start);
        visit(self)?;
        self.current = outer;
        Ok(())
    }

    fn add_binding(&mut self, scope: ScopeId, name: &'a str, kind: BindingKind) -> BindingId {
        let id = BindingId(self.tree.bindings.len() as u32);
        self.tree.bindings.push(Binding {
            name,
            kind,
            scope,
            captured: false,
        });
        self.tree.scopes[scope.0 as usize].bindings.push(id);
        self.tree.names.insert((scope, name), id);
        id
    }

    fn declared(&self, scope: ScopeId, name: &'a str) -> Option<BindingKind> {
        let id = self.tree.lookup(scope, name)?;
        Some(self.tree.binding(id).kind)
    }

    /// Whether `var` declarations end up in this scope.
    fn holds_vars(&self, scope: ScopeId) -> bool {
        matches!(
            self.tree.scope(scope).kind,
            ScopeKind::Script | ScopeKind::Function(_)
        )
    }

    /// Declares the `let`, `const` and function declarations directly in
    /// `stmts`, which are visible in the whole scope.
    fn hoist(&mut self, stmts: &[Stmt<'a>]) -> Result<()> {
        for stmt in stmts {
            match stmt.kind {
                StmtKind::Var(decl) => self.hoist_lexical(&decl)?,
                StmtKind::Function(function) => {
                    let name = function.name.expect("declarations have a name");
                    self.declare_function(name)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Does nothing for `var`, which [`Self::declare_var`] handles on the way.
    fn hoist_lexical(&mut self, decl: &VarDecl<'a>) -> Result<()> {
        let kind = match decl.kind {
            VarKind::Var => return Ok(()),
            VarKind::Let => BindingKind::Let,
            VarKind::Const => BindingKind::Const,
        };
        for Declarator { name, .. } in decl.declarators {
            if self.declared(self.current, name.name).is_some() {
                return Err(redeclaration(*name));
            }
            self.add_binding(self.current, name.name, kind);
        }
        Ok(())
    }

    fn declare_function(&mut self, name: Ident<'a>) -> Result<()> {
        use BindingKind::*;
        let previous = self.declared(self.current, name.name);
        if self.holds_vars(self.current) {
            // Behaves like `var`: the last declaration wins.
            return match previous {
                Some(Let | Const) => Err(redeclaration(name)),
                Some(_) => Ok(()),
                None => {
                    self.add_binding(self.current, name.name, Function);
                    Ok(())
                }
            };
        }
        match previous {
            None => {
                self.add_binding(self.current, name.name, Function);
                Ok(())
            }
            // Annex B allows this one.
            Some(Function) if !self.strict => Err(ParseError {
                kind: ParseErrorKind::Unsupported("duplicate function declarations in a block"),
                span: name.span,
            }),
            Some(_) => Err(redeclaration(name)),
        }
    }

    /// Declares a `var` in the enclosing function or script. Conflicts with
    /// lexical declarations in every scope that it is hoisted through. Those are
    /// all declared by now.
    fn declare_var(&mut self, name: Ident<'a>) -> Result<()> {
        let mut scope = self.current;
        while !self.holds_vars(scope) {
            match self.declared(scope, name.name) {
                // Allowed by Annex B. An initializer assigns the parameter, not
                // the variable that this declares.
                None | Some(BindingKind::CatchParam) => {}
                Some(_) => return Err(redeclaration(name)),
            }
            scope = self.parent(scope);
        }
        match self.declared(scope, name.name) {
            Some(BindingKind::Let | BindingKind::Const) => Err(redeclaration(name)),
            Some(_) => Ok(()),
            None => {
                let kind = if name.name == "arguments" && self.has_this(scope) {
                    BindingKind::Arguments
                } else {
                    BindingKind::Var
                };
                self.add_binding(scope, name.name, kind);
                Ok(())
            }
        }
    }

    fn has_this(&self, scope: ScopeId) -> bool {
        matches!(self.tree.scope(scope).kind, ScopeKind::Function(kind) if kind.has_this())
    }

    fn parent(&self, scope: ScopeId) -> ScopeId {
        let parent = self.tree.scope(scope).parent;
        parent.expect("the script scope ends every walk up")
    }

    // References

    fn refer(&mut self, name: Ident<'a>) {
        self.references.push((self.current, name));
    }

    fn resolve_references(&mut self) {
        for (scope, name) in std::mem::take(&mut self.references) {
            if let Some((id, captured)) = self.find(scope, name.name) {
                self.tree.resolved.insert(name.span.start, id);
                if captured {
                    self.capture(id);
                }
            }
        }
    }

    fn capture(&mut self, id: BindingId) {
        let binding = &mut self.tree.bindings[id.0 as usize];
        binding.captured = true;
        self.tree.scopes[binding.scope.0 as usize].has_captures = true;
    }

    /// Finds the functions whose parameters change along with `arguments`.
    fn map_arguments(&mut self) {
        for id in std::mem::take(&mut self.sloppy_functions) {
            if self.declared(id, "arguments") != Some(BindingKind::Arguments) {
                continue;
            }
            for binding in self.tree.scope(id).bindings.clone() {
                if self.tree.binding(binding).kind == BindingKind::Param {
                    self.capture(binding);
                    self.tree.scopes[id.0 as usize].maps_arguments = true;
                }
            }
        }
    }

    /// Finds the binding for `name` as seen from `scope`, and whether that
    /// crosses into another function.
    fn find(&mut self, mut scope: ScopeId, name: &'a str) -> Option<(BindingId, bool)> {
        let mut crossed = false;
        loop {
            if let Some(id) = self.tree.lookup(scope, name) {
                return Some((id, crossed));
            }
            let implicit = match name {
                "arguments" => Some(BindingKind::Arguments),
                "this" => Some(BindingKind::This),
                _ => None,
            };
            if let Some(kind) = implicit
                && self.has_this(scope)
            {
                return Some((self.add_binding(scope, name, kind), crossed));
            }
            let Scope { kind, parent, .. } = self.tree.scope(scope);
            crossed |= matches!(kind, ScopeKind::Function(_));
            scope = (*parent)?;
        }
    }

    // Traversal

    fn visit_stmts(&mut self, stmts: &[Stmt<'a>]) -> Result<()> {
        stmts.iter().try_for_each(|stmt| self.visit_stmt(stmt))
    }

    fn visit_stmt(&mut self, stmt: &Stmt<'a>) -> Result<()> {
        match stmt.kind {
            StmtKind::Empty
            | StmtKind::Debugger
            | StmtKind::Break(_)
            | StmtKind::Continue(_)
            | StmtKind::Return(None) => Ok(()),
            StmtKind::Expr(expr) | StmtKind::Return(Some(expr)) | StmtKind::Throw(expr) => {
                self.visit_expr(&expr)
            }
            StmtKind::Try(try_) => self.visit_try(try_),
            StmtKind::Var(decl) => self.visit_var_decl(&decl),
            StmtKind::Function(function) => {
                self.refer(function.name.expect("declarations have a name"));
                self.visit_function(function)
            }
            StmtKind::Block(body) => {
                if !declares_lexically(body) {
                    return self.visit_stmts(body);
                }
                self.in_scope(ScopeKind::Block, stmt.span, |a| {
                    a.hoist(body)?;
                    a.visit_stmts(body)
                })
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                self.visit_expr(&test)?;
                self.visit_stmt(consequent)?;
                alternate.map_or(Ok(()), |stmt| self.visit_stmt(stmt))
            }
            StmtKind::While { test, body } | StmtKind::DoWhile { body, test } => {
                self.visit_expr(&test)?;
                self.visit_stmt(body)
            }
            StmtKind::For(for_) => match &for_.init {
                Some(ForInit::Var(decl)) if decl.kind != VarKind::Var => {
                    self.in_scope(ScopeKind::For, stmt.span, |a| {
                        a.hoist_lexical(decl)?;
                        a.visit_for(for_)
                    })
                }
                _ => self.visit_for(for_),
            },
            StmtKind::ForIn(for_) => match &for_.head {
                // The names exist, uninitialized, while `object` is evaluated.
                ForInHead::Var(decl) if decl.kind != VarKind::Var => {
                    self.in_scope(ScopeKind::For, stmt.span, |a| {
                        a.hoist_lexical(decl)?;
                        a.visit_for_in(for_)
                    })
                }
                _ => self.visit_for_in(for_),
            },
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.visit_expr(&discriminant)?;
                if !cases.iter().any(|case| declares_lexically(case.body)) {
                    return self.visit_cases(cases);
                }
                self.in_scope(ScopeKind::Switch, stmt.span, |a| {
                    cases.iter().try_for_each(|case| a.hoist(case.body))?;
                    a.visit_cases(cases)
                })
            }
            StmtKind::Labeled { body, .. } => self.visit_stmt(body),
        }
    }

    fn visit_try(&mut self, try_: &Try<'a>) -> Result<()> {
        self.visit_stmt(&try_.block)?;
        if let Some(Catch { param, body, span }) = &try_.handler {
            if param.is_none() && !declares_lexically(body) {
                self.visit_stmts(body)?;
            } else {
                self.in_scope(ScopeKind::Catch, *span, |a| {
                    if let Some(param) = param {
                        a.add_binding(a.current, param.name, BindingKind::CatchParam);
                        a.refer(*param);
                    }
                    a.hoist(body)?;
                    a.visit_stmts(body)
                })?;
            }
        }
        match &try_.finalizer {
            Some(finalizer) => self.visit_stmt(finalizer),
            None => Ok(()),
        }
    }

    fn visit_var_decl(&mut self, decl: &VarDecl<'a>) -> Result<()> {
        for Declarator { name, init } in decl.declarators {
            if decl.kind == VarKind::Var {
                self.declare_var(*name)?;
            }
            self.refer(*name);
            if let Some(init) = init {
                self.visit_expr(init)?;
            }
        }
        Ok(())
    }

    fn visit_for(&mut self, for_: &For<'a>) -> Result<()> {
        match &for_.init {
            None => {}
            Some(ForInit::Var(decl)) => self.visit_var_decl(decl)?,
            Some(ForInit::Expr(expr)) => self.visit_expr(expr)?,
        }
        for expr in for_.test.iter().chain(&for_.update) {
            self.visit_expr(expr)?;
        }
        self.visit_stmt(&for_.body)
    }

    fn visit_for_in(&mut self, for_: &ForIn<'a>) -> Result<()> {
        match &for_.head {
            ForInHead::Var(decl) => self.visit_var_decl(decl)?,
            ForInHead::Target(target) => self.visit_target(target)?,
        }
        self.visit_expr(&for_.object)?;
        self.visit_stmt(&for_.body)
    }

    fn visit_cases(&mut self, cases: &[SwitchCase<'a>]) -> Result<()> {
        for case in cases {
            if let Some(test) = &case.test {
                self.visit_expr(test)?;
            }
            self.visit_stmts(case.body)?;
        }
        Ok(())
    }

    fn visit_function(&mut self, function: &Function<'a>) -> Result<()> {
        let outer_strict = std::mem::replace(&mut self.strict, function.strict);
        self.in_scope(ScopeKind::Function(function.kind), function.span, |a| {
            if !function.strict {
                a.sloppy_functions.push(a.current);
            }
            for param in function.params {
                // Sloppy functions may repeat a name.
                if a.declared(a.current, param.name).is_none() {
                    a.add_binding(a.current, param.name, BindingKind::Param);
                }
                a.refer(*param);
            }
            match &function.body {
                FunctionBody::Block(body) => {
                    a.hoist(body)?;
                    a.visit_stmts(body)
                }
                FunctionBody::Expr(expr) => a.visit_expr(expr),
            }
        })?;
        self.strict = outer_strict;
        Ok(())
    }

    fn visit_function_expr(&mut self, function: &Function<'a>) -> Result<()> {
        self.visit_function(function)?;
        // The name belongs to a scope of its own around the function. Anything
        // the function declares with that name hides it completely, so it can
        // share the function's scope. That way using it is not a capture.
        if let Some(name) = function.name {
            let scope = self.tree.scope_starts[&function.span.start];
            if self.declared(scope, name.name).is_none() {
                self.add_binding(scope, name.name, BindingKind::FunctionName);
            }
        }
        Ok(())
    }

    fn visit_expr(&mut self, expr: &Expr<'a>) -> Result<()> {
        // Loops on the left operand and the callee, where chains nest without
        // limit.
        let mut expr = expr;
        loop {
            expr = match expr.kind {
                ExprKind::Null | ExprKind::Bool(_) | ExprKind::Number(_) | ExprKind::String(_) => {
                    return Ok(());
                }
                ExprKind::Ident(name) => {
                    let span = expr.span;
                    self.refer(Ident { name, span });
                    return Ok(());
                }
                ExprKind::This => {
                    let (name, span) = ("this", expr.span);
                    self.refer(Ident { name, span });
                    return Ok(());
                }
                ExprKind::Update { target, .. } => return self.visit_target(&target),
                ExprKind::Paren(inner) | ExprKind::OptionalChain(inner) => inner,
                ExprKind::Array(elements) => {
                    return elements
                        .iter()
                        .flatten()
                        .try_for_each(|element| self.visit_expr(element));
                }
                ExprKind::LogicalAssign { target, value, .. } => {
                    self.visit_target(&target)?;
                    value
                }
                ExprKind::Unary { operand, .. } => operand,
                ExprKind::Assign { target, value, .. } => {
                    self.visit_target(&target)?;
                    value
                }
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    self.visit_expr(right)?;
                    left
                }
                ExprKind::Call { callee, args, .. } => {
                    self.visit_exprs(args)?;
                    callee
                }
                ExprKind::New { callee, args } => {
                    self.visit_exprs(args)?;
                    callee
                }
                ExprKind::Member(Member { object, key, .. }) => {
                    if let MemberKey::Computed(key) = key {
                        self.visit_expr(key)?;
                    }
                    object
                }
                ExprKind::Object(properties) => {
                    for property in properties {
                        if let PropertyKey::Computed(key) = property.key {
                            self.visit_expr(key)?;
                        }
                        self.visit_expr(&property.value)?;
                    }
                    return Ok(());
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    self.visit_expr(test)?;
                    self.visit_expr(consequent)?;
                    alternate
                }
                ExprKind::Sequence(exprs) => return self.visit_exprs(exprs),
                ExprKind::Function(function) => return self.visit_function_expr(function),
            };
        }
    }

    fn visit_target(&mut self, target: &Target<'a>) -> Result<()> {
        match target {
            Target::Ident(name) => {
                self.refer(*name);
                Ok(())
            }
            Target::Member(Member { object, key, .. }) => {
                self.visit_expr(object)?;
                match key {
                    MemberKey::Name(_) => Ok(()),
                    MemberKey::Computed(key) => self.visit_expr(key),
                }
            }
        }
    }

    fn visit_exprs(&mut self, exprs: &[Expr<'a>]) -> Result<()> {
        exprs.iter().try_for_each(|expr| self.visit_expr(expr))
    }
}

fn declares_lexically(stmts: &[Stmt<'_>]) -> bool {
    stmts.iter().any(|stmt| match stmt.kind {
        StmtKind::Var(decl) => decl.kind != VarKind::Var,
        StmtKind::Function(_) => true,
        _ => false,
    })
}

fn redeclaration(name: Ident<'_>) -> ParseError {
    ParseError {
        kind: ParseErrorKind::Redeclaration,
        span: name.span,
    }
}
