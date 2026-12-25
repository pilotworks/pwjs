//! Scope analysis: declares every name, reports conflicting declarations,
//! resolves identifiers and finds the variables that closures capture.
//!
//! The syntax tree stays untouched. Results are keyed by the source position of
//! identifiers and scopes, which is unique for each of them.

use std::collections::HashMap;

use crate::ast::*;
use crate::parser::{ParseError, ParseErrorKind};
use crate::stack;
use crate::token::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BindingId(u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Script,
    /// Holds the parameters, and usually the variables of the body too.
    Function(FunctionKind),
    /// The body of a function whose parameters contain expressions. Closures in
    /// those do not see the variables of the body.
    Body,
    Block,
    /// The name of a class as seen from inside, or the private names in its body and
    /// the keys of its fields.
    Class,
    /// The head of a `for` or `for...in` that declares with `let` or `const`. Each iteration
    /// needs its own copy of the captured bindings.
    For,
    Switch,
    /// The parameter of a `catch`, and usually its body too.
    Catch,
    /// The body of a `catch` whose parameter contains expressions, for the same
    /// reason as with functions.
    CatchBody,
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
    /// Whether this is a function whose parameters contain expressions, which can
    /// refer to parameters that do not have a value yet.
    pub has_param_expressions: bool,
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
    /// The object with the method that is running, where `super.name` starts. Its
    /// name is `super`.
    HomeObject,
    /// Named `new.target`.
    NewTarget,
    /// The function that is running, for `super()`. Its name is `function`.
    Callee,
    /// A private name, which includes the `#`, or the key of a field in brackets,
    /// which has no name.
    ClassInternal,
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
    /// The scopes of kind `Body`, by the one of their function.
    bodies: HashMap<ScopeId, ScopeId>,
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

    /// Returns the scope for the body of a function, if that is separate from the
    /// one of its parameters.
    pub fn body_scope(&self, function: ScopeId) -> Option<ScopeId> {
        self.bodies.get(&function).copied()
    }

    /// Returns what the identifier at `span` refers to, or `None` for a global
    /// that this script does not declare. A `this` works like an identifier, with
    /// `None` for the one at the top level. Declared names resolve too, except
    /// the name of a function or class expression.
    ///
    /// `super` stands for up to three names, which resolve at the positions after
    /// each other: `super` and `this` for a property, and `function`, `new.target`
    /// and `this` for a call. A field of a class whose key is in brackets resolves to
    /// that key.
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
            bodies: HashMap::new(),
            resolved: HashMap::new(),
        },
        references: Vec::new(),
        sloppy_functions: Vec::new(),
        current: ScopeTree::SCRIPT,
        strict: program.strict,
    };
    analyzer.push_scope(ScopeKind::Script, None);
    analyzer.hoist(program.body)?;
    stack::enter(|| analyzer.visit_stmts(program.body))?;
    analyzer.resolve_references()?;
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
            has_param_expressions: false,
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
            ScopeKind::Script | ScopeKind::Function(_) | ScopeKind::Body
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
                StmtKind::Class(class) => {
                    let name = class.name.expect("declarations have a name");
                    self.declare_lexical(name, BindingKind::Let)?;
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
        for Declarator { target, .. } in decl.declarators {
            self.declare_names(target, |a, name| a.declare_lexical(name, kind))?;
        }
        Ok(())
    }

    fn declare_lexical(&mut self, name: Ident<'a>, kind: BindingKind) -> Result<()> {
        if self.declared(self.current, name.name).is_some() || self.is_param_of_body(name.name) {
            return Err(redeclaration(name));
        }
        self.add_binding(self.current, name.name, kind);
        Ok(())
    }

    /// Calls `declare` for each name in `pattern`.
    fn declare_names(
        &mut self,
        pattern: &Pattern<'a>,
        mut declare: impl FnMut(&mut Self, Ident<'a>) -> Result<()>,
    ) -> Result<()> {
        let mut result = Ok(());
        pattern.for_each_name(&mut |name| {
            if result.is_ok() {
                result = declare(self, name);
            }
        });
        result
    }

    /// Whether this is the body of a function or `catch` that has a parameter with
    /// this name in a scope of its own.
    fn is_param_of_body(&self, name: &'a str) -> bool {
        match self.tree.scope(self.current).kind {
            ScopeKind::Body => {
                self.declared(self.parent(self.current), name) == Some(BindingKind::Param)
            }
            ScopeKind::CatchBody => self.declared(self.parent(self.current), name).is_some(),
            _ => false,
        }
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
        if self.is_param_of_body(name.name) {
            return Err(redeclaration(name));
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
                if self.tree.scope(scope).kind == ScopeKind::Body && name.name == "arguments" {
                    // The variable starts with the value of the implicit one.
                    let function = self.parent(scope);
                    if self.has_this(function) && self.declared(function, name.name).is_none() {
                        self.add_binding(function, name.name, BindingKind::Arguments);
                    }
                }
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

    /// Fails if a private name is not declared.
    fn resolve_references(&mut self) -> Result<()> {
        for (scope, name) in std::mem::take(&mut self.references) {
            if let Some((id, captured)) = self.find(scope, name.name) {
                self.tree.resolved.insert(name.span.start, id);
                if captured {
                    self.capture(id);
                }
            } else if name.name.starts_with('#') {
                let (kind, span) = (ParseErrorKind::UndeclaredPrivateName, name.span);
                return Err(ParseError { kind, span });
            }
        }
        Ok(())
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
                "super" => Some(BindingKind::HomeObject),
                "new.target" => Some(BindingKind::NewTarget),
                "function" => Some(BindingKind::Callee),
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
        check_depth(stmt.span)?;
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
            StmtKind::Class(class) => {
                self.refer(class.name.expect("declarations have a name"));
                self.visit_class(class)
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
                        // Annex B only allows a `var` with the same name for a
                        // parameter that is a name.
                        let kind = match param {
                            Pattern::Ident(_) => BindingKind::CatchParam,
                            _ => BindingKind::Let,
                        };
                        a.declare_names(param, |a, name| {
                            if a.declared(a.current, name.name).is_some() {
                                return Err(redeclaration(name));
                            }
                            a.add_binding(a.current, name.name, kind);
                            Ok(())
                        })?;
                        a.visit_pattern(param)?;
                        if param.has_expressions() {
                            return a.in_scope(ScopeKind::CatchBody, param.span(), |a| {
                                a.hoist(body)?;
                                a.visit_stmts(body)
                            });
                        }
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
        for Declarator { target, init } in decl.declarators {
            if decl.kind == VarKind::Var {
                self.declare_names(target, Self::declare_var)?;
            }
            self.visit_pattern(target)?;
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
            ForInHead::Target(target) => self.visit_pattern(target)?,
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
            let params = &function.params;
            a.tree.scopes[a.current.0 as usize].has_param_expressions = params.has_expressions();
            if !function.strict && params.is_simple() {
                a.sloppy_functions.push(a.current);
            }
            params.for_each_name(&mut |name| {
                // Sloppy functions may repeat a name.
                if a.declared(a.current, name.name).is_none() {
                    a.add_binding(a.current, name.name, BindingKind::Param);
                }
            });
            if function.kind == FunctionKind::DerivedConstructor {
                // `super()` sets it, and the end of the function reads it.
                a.add_binding(a.current, "this", BindingKind::This);
            }
            for item in params.items {
                a.visit_element(item)?;
            }
            if let Some(rest) = &params.rest {
                a.visit_pattern(rest)?;
            }
            let body = match &function.body {
                FunctionBody::Block(body) => body,
                FunctionBody::Expr(expr) => return a.visit_expr(expr),
            };
            if params.has_expressions() {
                let function = a.current;
                a.current = a.push_scope(ScopeKind::Body, Some(function));
                a.tree.bodies.insert(function, a.current);
                a.hoist(body)?;
                a.visit_stmts(body)?;
                a.current = function;
                return Ok(());
            }
            a.hoist(body)?;
            a.visit_stmts(body)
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

    fn visit_class(&mut self, class: &Class<'a>) -> Result<()> {
        let outer_strict = std::mem::replace(&mut self.strict, true);
        match class.name {
            Some(name) => self.in_scope(ScopeKind::Class, class.span, |a| {
                a.add_binding(a.current, name.name, BindingKind::Const);
                a.visit_class_parts(class)
            })?,
            None => self.visit_class_parts(class)?,
        }
        self.strict = outer_strict;
        Ok(())
    }

    fn visit_class_parts(&mut self, class: &Class<'a>) -> Result<()> {
        // Private names in here belong to a class further out.
        if let Some(heritage) = &class.heritage {
            self.visit_expr(heritage)?;
        }
        let needs_scope = class.members.iter().any(|member| match member.kind {
            ClassMemberKind::Method { key, .. } => matches!(key, ClassKey::Private(_)),
            ClassMemberKind::Field { key, .. } => matches!(
                key,
                ClassKey::Private(_) | ClassKey::Public(PropertyKey::Computed(_))
            ),
            _ => false,
        });
        if !needs_scope {
            return self.visit_class_members(class);
        }
        self.in_scope(ScopeKind::Class, class.body_span, |a| {
            a.declare_private_names(class)?;
            a.visit_class_members(class)
        })
    }

    fn declare_private_names(&mut self, class: &Class<'a>) -> Result<()> {
        // What each name has so far, and whether that is static.
        let mut seen: HashMap<&str, (Option<MethodKind>, bool)> = HashMap::new();
        for member in class.members {
            let (key, kind) = match member.kind {
                ClassMemberKind::Method { kind, key, .. } => (key, Some(kind)),
                ClassMemberKind::Field { key, .. } => (key, None),
                _ => continue,
            };
            let ClassKey::Private(name) = key else {
                continue;
            };
            let Some(previous) = seen.get_mut(name.name) else {
                seen.insert(name.name, (kind, member.is_static));
                self.add_binding(self.current, name.name, BindingKind::ClassInternal);
                continue;
            };
            // Only one getter and one setter can share a name.
            let completes = match kind {
                Some(MethodKind::Getter) => Some(MethodKind::Setter),
                Some(MethodKind::Setter) => Some(MethodKind::Getter),
                _ => return Err(redeclaration(name)),
            };
            if *previous != (completes, member.is_static) {
                return Err(redeclaration(name));
            }
            previous.0 = None;
        }
        Ok(())
    }

    fn visit_class_members(&mut self, class: &Class<'a>) -> Result<()> {
        for member in class.members {
            match member.kind {
                ClassMemberKind::Constructor(function) => self.visit_function(function)?,
                ClassMemberKind::Method { key, function, .. } => {
                    match key {
                        ClassKey::Private(name) => self.refer(name),
                        ClassKey::Public(PropertyKey::Computed(key)) => self.visit_expr(key)?,
                        ClassKey::Public(_) => {}
                    }
                    self.visit_function(function)?;
                }
                ClassMemberKind::Field { key, .. } => {
                    if let ClassKey::Public(PropertyKey::Computed(key)) = key {
                        // Evaluated here, but used by the function for the fields.
                        self.visit_expr(key)?;
                        let id = self.add_binding(self.current, "", BindingKind::ClassInternal);
                        self.tree.resolved.insert(member.span.start, id);
                        self.capture(id);
                    }
                }
                ClassMemberKind::StaticBlock(_) => {}
            }
        }
        for is_static in [false, true] {
            let Some(first) = class.initializers(is_static).next() else {
                continue;
            };
            let kind = ScopeKind::Function(FunctionKind::Method);
            self.in_scope(kind, first.span, |a| {
                a.add_binding(a.current, "this", BindingKind::This);
                class
                    .initializers(is_static)
                    .try_for_each(|member| a.visit_initializer(member))
            })?;
        }
        Ok(())
    }

    fn visit_initializer(&mut self, member: &ClassMember<'a>) -> Result<()> {
        match member.kind {
            ClassMemberKind::Field { key, value } => {
                if let ClassKey::Private(name) = key {
                    self.refer(name);
                }
                value.map_or(Ok(()), |value| self.visit_expr(&value))
            }
            ClassMemberKind::StaticBlock(function) => self.visit_function(function),
            _ => unreachable!("only fields and static blocks are initializers"),
        }
    }

    /// Refers to names that `super` stands for, see [`ScopeTree::resolve`].
    fn refer_implicit(&mut self, names: &[&'static str], span: Span) {
        for (name, start) in names.iter().zip(span.start..) {
            let end = span.end;
            let span = Span { start, end };
            self.refer(Ident { name, span });
        }
    }

    fn visit_expr(&mut self, expr: &Expr<'a>) -> Result<()> {
        check_depth(expr.span)?;
        // Loops on the left operand and the callee, where chains nest without
        // limit.
        let mut expr = expr;
        loop {
            expr = match expr.kind {
                ExprKind::Null
                | ExprKind::Bool(_)
                | ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::String(_)
                | ExprKind::TemplateObject(_) => return Ok(()),
                ExprKind::Template(template) => return self.visit_exprs(template.substitutions),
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
                ExprKind::NewTarget => {
                    self.refer_implicit(&["new.target"], expr.span);
                    return Ok(());
                }
                ExprKind::Super => {
                    self.refer_implicit(&["super", "this"], expr.span);
                    return Ok(());
                }
                ExprKind::SuperCall(args) => {
                    self.refer_implicit(&["function", "new.target", "this"], expr.span);
                    return self.visit_exprs(args);
                }
                ExprKind::PrivateName(name) => {
                    let span = expr.span;
                    self.refer(Ident { name, span });
                    return Ok(());
                }
                ExprKind::Class(class) => return self.visit_class(class),
                ExprKind::Update { target, .. } => return self.visit_target(&target),
                ExprKind::Paren(inner)
                | ExprKind::OptionalChain(inner)
                | ExprKind::Spread(inner) => inner,
                ExprKind::AssignPattern { pattern, value } => {
                    self.visit_pattern(pattern)?;
                    value
                }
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
                    self.visit_member_key(&key)?;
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

    /// Visits the names and expressions of a pattern.
    fn visit_pattern(&mut self, pattern: &Pattern<'a>) -> Result<()> {
        match pattern {
            Pattern::Ident(name) => {
                self.refer(*name);
                Ok(())
            }
            Pattern::Member(member) => self.visit_target(&Target::Member(*member)),
            Pattern::Array(pattern) => {
                for element in pattern.elements.iter().flatten() {
                    self.visit_element(element)?;
                }
                pattern
                    .rest
                    .map_or(Ok(()), |rest| self.visit_pattern(&rest))
            }
            Pattern::Object(pattern) => {
                for property in pattern.properties {
                    if let PropertyKey::Computed(key) = property.key {
                        self.visit_expr(key)?;
                    }
                    self.visit_element(&property.element)?;
                }
                pattern
                    .rest
                    .map_or(Ok(()), |rest| self.visit_pattern(&rest))
            }
        }
    }

    fn visit_element(&mut self, element: &PatternElement<'a>) -> Result<()> {
        self.visit_pattern(&element.target)?;
        element
            .default
            .map_or(Ok(()), |default| self.visit_expr(&default))
    }

    fn visit_target(&mut self, target: &Target<'a>) -> Result<()> {
        match target {
            Target::Ident(name) => {
                self.refer(*name);
                Ok(())
            }
            Target::Member(Member { object, key, .. }) => {
                self.visit_expr(object)?;
                self.visit_member_key(key)
            }
        }
    }

    fn visit_member_key(&mut self, key: &MemberKey<'a>) -> Result<()> {
        match key {
            MemberKey::Name(_) => Ok(()),
            MemberKey::Computed(key) => self.visit_expr(key),
            MemberKey::Private(name) => {
                self.refer(**name);
                Ok(())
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
        StmtKind::Function(_) | StmtKind::Class(_) => true,
        _ => false,
    })
}

fn check_depth(span: Span) -> Result<()> {
    if stack::is_exhausted() {
        let kind = ParseErrorKind::TooDeep;
        return Err(ParseError { kind, span });
    }
    Ok(())
}

fn redeclaration(name: Ident<'_>) -> ParseError {
    ParseError {
        kind: ParseErrorKind::Redeclaration,
        span: name.span,
    }
}
