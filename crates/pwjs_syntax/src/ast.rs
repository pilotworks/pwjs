//! The syntax tree.
//!
//! Every node is `Copy` and lives in an [`Arena`], which frees them all at once
//! when bytecode generation is done with them.
//!
//! The parser limits how deeply nodes nest, so consumers may recurse, with one
//! exception: chains that the parser reads in a loop, such as `a + b + c`,
//! `a.b.c` and `f()()()`, nest to the left without limit. Walk
//! [`ExprKind::Binary`], [`ExprKind::Logical`], [`ExprKind::Call`] and
//! [`ExprKind::Member`] iteratively on that side.

use crate::token::Span;

/// Owns the nodes of one or more syntax trees.
#[derive(Default)]
pub struct Arena(bumpalo::Bump);

impl Arena {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn alloc<T: Copy>(&self, value: T) -> &T {
        self.0.alloc(value)
    }

    pub(crate) fn alloc_slice<T: Copy>(&self, values: &[T]) -> &[T] {
        self.0.alloc_slice_copy(values)
    }

    pub(crate) fn alloc_str(&self, value: &str) -> &str {
        self.0.alloc_str(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Program<'a> {
    pub body: &'a [Stmt<'a>],
    pub strict: bool,
}

/// A parsed module.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Module<'a> {
    pub program: Program<'a>,
    /// Whether there is an `await` outside of functions.
    pub has_await: bool,
}

/// The variable for `export default` with a value that has no name.
pub const DEFAULT_EXPORT: &str = "*default*";

/// How far an import goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImportPhase {
    #[default]
    Evaluation,
    /// The module only runs once something reads from its namespace.
    /// <https://tc39.es/proposal-defer-import-eval/>
    Defer,
    /// The source of the module as an object.
    /// <https://tc39.es/proposal-source-phase-imports/>
    Source,
}

/// The module after `from`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModuleRequest<'a> {
    pub specifier: &'a str,
    pub attributes: &'a [(&'a str, &'a str)],
    pub phase: ImportPhase,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImportDecl<'a> {
    pub from: ModuleRequest<'a>,
    pub bindings: &'a [ImportBinding<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImportBinding<'a> {
    /// `None` for `* as local`, and for the source of the module.
    pub imported: Option<&'a str>,
    pub local: Ident<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportName<'a> {
    /// A variable, or with `from` a name that the other module exports.
    pub local: Ident<'a>,
    pub exported: Ident<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExportDecl<'a> {
    /// `export * from "module"`, possibly as an object with a name.
    All {
        name: Option<Ident<'a>>,
        from: ModuleRequest<'a>,
    },
    From {
        names: &'a [ExportName<'a>],
        from: ModuleRequest<'a>,
    },
    Names(&'a [ExportName<'a>]),
    Declaration(&'a Stmt<'a>),
    /// A function or class with a name.
    DefaultDeclaration(&'a Stmt<'a>),
    /// `name` is [`DEFAULT_EXPORT`].
    DefaultFunction {
        name: Ident<'a>,
        function: &'a Function<'a>,
    },
    DefaultValue {
        name: Ident<'a>,
        value: Expr<'a>,
    },
}

/// What code depends on besides its own text. For `eval`, this comes from the function that
/// calls it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// Whether `new.target` is allowed.
    pub new_target: bool,
    /// Whether `super.name` is allowed.
    pub super_property: bool,
    /// Whether `super()` is allowed.
    pub super_call: bool,
    /// Set in the fields and static blocks of a class.
    pub no_arguments: bool,
    /// Set in static blocks, but not in the functions there.
    pub no_await: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ident<'a> {
    pub name: &'a str,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stmt<'a> {
    pub kind: StmtKind<'a>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StmtKind<'a> {
    Empty,
    Debugger,
    Expr(Expr<'a>),
    Var(VarDecl<'a>),
    Function(&'a Function<'a>),
    Class(&'a Class<'a>),
    Block(&'a [Stmt<'a>]),
    If {
        test: Expr<'a>,
        consequent: &'a Stmt<'a>,
        alternate: Option<&'a Stmt<'a>>,
    },
    While {
        test: Expr<'a>,
        body: &'a Stmt<'a>,
    },
    DoWhile {
        body: &'a Stmt<'a>,
        test: Expr<'a>,
    },
    For(&'a For<'a>),
    ForIn(&'a ForIn<'a>),
    Switch {
        discriminant: Expr<'a>,
        cases: &'a [SwitchCase<'a>],
    },
    Return(Option<Expr<'a>>),
    Throw(Expr<'a>),
    Try(&'a Try<'a>),
    With {
        object: Expr<'a>,
        body: &'a Stmt<'a>,
    },
    Break(Option<Ident<'a>>),
    Continue(Option<Ident<'a>>),
    /// All the labels directly in front of one statement.
    Labeled {
        labels: &'a [Ident<'a>],
        body: &'a Stmt<'a>,
    },
    /// These two only appear at the top level of a module.
    Import(&'a ImportDecl<'a>),
    Export(&'a ExportDecl<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct For<'a> {
    pub init: Option<ForInit<'a>>,
    pub test: Option<Expr<'a>>,
    pub update: Option<Expr<'a>>,
    pub body: Stmt<'a>,
}

/// A `for...in` or `for...of` loop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForIn<'a> {
    pub kind: ForInKind,
    pub head: ForInHead<'a>,
    pub object: Expr<'a>,
    pub body: Stmt<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForInKind {
    In,
    Of,
    /// `for await (... of ...)`
    AwaitOf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ForInHead<'a> {
    /// Has one declarator, without an initializer.
    Var(VarDecl<'a>),
    Target(Pattern<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ForInit<'a> {
    Var(VarDecl<'a>),
    Expr(Expr<'a>),
}

/// Has a handler, a finalizer or both.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Try<'a> {
    /// The blocks here and in `finalizer` are statements of kind `Block`.
    pub block: Stmt<'a>,
    pub handler: Option<Catch<'a>>,
    pub finalizer: Option<Stmt<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Catch<'a> {
    pub param: Option<Pattern<'a>>,
    pub body: &'a [Stmt<'a>],
    /// Starts at the `catch` keyword.
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchCase<'a> {
    /// `None` for `default`.
    pub test: Option<Expr<'a>>,
    pub body: &'a [Stmt<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
    /// `using`. Like `const`, but the end of the scope disposes of the value.
    Using,
    /// `await using`
    AwaitUsing,
}

impl VarKind {
    /// Whether the end of the scope disposes of the value.
    pub fn is_using(self) -> bool {
        matches!(self, Self::Using | Self::AwaitUsing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VarDecl<'a> {
    pub kind: VarKind,
    pub declarators: &'a [Declarator<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Declarator<'a> {
    pub target: Pattern<'a>,
    pub init: Option<Expr<'a>>,
}

/// What a declaration binds, or what an assignment writes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pattern<'a> {
    Ident(Ident<'a>),
    /// Only in assignments.
    Member(Member<'a>),
    Array(&'a ArrayPattern<'a>),
    Object(&'a ObjectPattern<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrayPattern<'a> {
    /// `None` for holes, which skip an element.
    pub elements: &'a [Option<PatternElement<'a>>],
    pub rest: Option<Pattern<'a>>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObjectPattern<'a> {
    pub properties: &'a [PatternProperty<'a>],
    /// Either a name or a member.
    pub rest: Option<Pattern<'a>>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatternProperty<'a> {
    pub key: PropertyKey<'a>,
    pub element: PatternElement<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatternElement<'a> {
    pub target: Pattern<'a>,
    /// Used if the value is `undefined`.
    pub default: Option<Expr<'a>>,
}

impl<'a> Pattern<'a> {
    pub fn as_ident(&self) -> Option<Ident<'a>> {
        match self {
            Self::Ident(name) => Some(*name),
            _ => None,
        }
    }

    /// Returns where the pattern is. For a member, that is its object.
    pub fn span(&self) -> Span {
        match self {
            Self::Ident(name) => name.span,
            Self::Member(member) => member.object.span,
            Self::Array(pattern) => pattern.span,
            Self::Object(pattern) => pattern.span,
        }
    }

    /// Calls `visit` for each name that the pattern binds, from left to right.
    pub fn for_each_name(&self, visit: &mut impl FnMut(Ident<'a>)) {
        match self {
            Self::Ident(name) => visit(*name),
            Self::Member(_) => {}
            Self::Array(pattern) => {
                for element in pattern.elements.iter().flatten() {
                    element.target.for_each_name(visit);
                }
                if let Some(rest) = &pattern.rest {
                    rest.for_each_name(visit);
                }
            }
            Self::Object(pattern) => {
                for property in pattern.properties {
                    property.element.target.for_each_name(visit);
                }
                if let Some(rest) = &pattern.rest {
                    rest.for_each_name(visit);
                }
            }
        }
    }

    /// Whether binding the pattern can evaluate expressions of the script.
    pub fn has_expressions(&self) -> bool {
        match self {
            Self::Ident(_) => false,
            Self::Member(_) => true,
            Self::Array(pattern) => {
                let mut elements = pattern.elements.iter().flatten();
                elements.any(PatternElement::has_expressions)
                    || pattern.rest.is_some_and(|rest| rest.has_expressions())
            }
            Self::Object(pattern) => pattern.properties.iter().any(|property| {
                matches!(property.key, PropertyKey::Computed(_))
                    || property.element.has_expressions()
            }),
        }
    }
}

impl PatternElement<'_> {
    fn has_expressions(&self) -> bool {
        self.default.is_some() || self.target.has_expressions()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params<'a> {
    pub items: &'a [PatternElement<'a>],
    pub rest: Option<Pattern<'a>>,
}

impl<'a> Params<'a> {
    /// Whether there are only names. The spec treats such lists differently in
    /// several places.
    pub fn is_simple(&self) -> bool {
        let is_simple =
            |item: &PatternElement<'_>| item.default.is_none() && item.target.as_ident().is_some();
        self.rest.is_none() && self.items.iter().all(is_simple)
    }

    /// Whether binding the parameters can evaluate expressions of the script.
    pub fn has_expressions(&self) -> bool {
        self.items.iter().any(PatternElement::has_expressions)
            || self.rest.is_some_and(|rest| rest.has_expressions())
    }

    pub fn for_each_name(&self, visit: &mut impl FnMut(Ident<'a>)) {
        for item in self.items {
            item.target.for_each_name(visit);
        }
        if let Some(rest) = &self.rest {
            rest.for_each_name(visit);
        }
    }

    /// The `length` of the function.
    pub fn length(&self) -> usize {
        let required = self.items.iter().take_while(|item| item.default.is_none());
        required.count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Function<'a> {
    pub kind: FunctionKind,
    pub flow: Flow,
    pub name: Option<Ident<'a>>,
    pub params: Params<'a>,
    pub body: FunctionBody<'a>,
    pub strict: bool,
    pub span: Span,
}

/// How a function runs. The last three can stop in the middle and go on later.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    #[default]
    Normal,
    Generator,
    Async,
    AsyncGenerator,
}

impl Flow {
    pub fn new(is_async: bool, is_generator: bool) -> Self {
        match (is_async, is_generator) {
            (false, false) => Self::Normal,
            (false, true) => Self::Generator,
            (true, false) => Self::Async,
            (true, true) => Self::AsyncGenerator,
        }
    }

    pub fn is_async(self) -> bool {
        matches!(self, Self::Async | Self::AsyncGenerator)
    }

    pub fn is_generator(self) -> bool {
        matches!(self, Self::Generator | Self::AsyncGenerator)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    Normal,
    Arrow,
    /// A method, getter or setter, or a static block of a class. Unlike a normal
    /// function it is not a constructor.
    Method,
    /// The constructor of a class without `extends`.
    Constructor,
    /// The constructor of a class with `extends`, where `super()` creates `this`.
    DerivedConstructor,
}

impl FunctionKind {
    /// Whether the function has a `this` and `arguments` of its own.
    pub fn has_this(self) -> bool {
        self != Self::Arrow
    }

    /// Whether `new` accepts the function.
    pub fn is_constructor(self) -> bool {
        matches!(
            self,
            Self::Normal | Self::Constructor | Self::DerivedConstructor
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Class<'a> {
    pub name: Option<Ident<'a>>,
    /// What comes after `extends`.
    pub heritage: Option<Expr<'a>>,
    pub members: &'a [ClassMember<'a>],
    /// What comes after each `@`.
    pub decorators: &'a [Expr<'a>],
    /// The part in braces.
    pub body_span: Span,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassMember<'a> {
    pub kind: ClassMemberKind<'a>,
    pub is_static: bool,
    pub decorators: &'a [Expr<'a>],
    /// Includes `static`, but not the decorators.
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClassMemberKind<'a> {
    /// At most one member is this.
    Constructor(&'a Function<'a>),
    Method {
        kind: MethodKind,
        key: ClassKey<'a>,
        function: &'a Function<'a>,
    },
    Field {
        key: ClassKey<'a>,
        value: Option<Expr<'a>>,
    },
    /// A getter and a setter for a value that nothing else can reach.
    Accessor {
        key: ClassKey<'a>,
        value: Option<Expr<'a>>,
    },
    /// The statements are in a function without parameters.
    StaticBlock(&'a Function<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Getter,
    Setter,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClassKey<'a> {
    Public(PropertyKey<'a>),
    /// The name starts with `#`.
    Private(Ident<'a>),
}

impl<'a> Class<'a> {
    pub fn constructor(&self) -> Option<&'a Function<'a>> {
        self.members.iter().find_map(|member| match member.kind {
            ClassMemberKind::Constructor(function) => Some(function),
            _ => None,
        })
    }

    /// Whether the elements are in a list for a while, which the functions for decorators and
    /// for `accessor` work with.
    pub fn has_records(&self) -> bool {
        !self.decorators.is_empty()
            || self.members.iter().any(|member| {
                let is_accessor = matches!(member.kind, ClassMemberKind::Accessor { .. });
                is_accessor || !member.decorators.is_empty()
            })
    }

    /// Returns the fields and static blocks, which run in order in one function: for
    /// each new instance, or once for the class itself. Methods with decorators can have
    /// something to run there, too.
    pub fn initializers(&self, is_static: bool) -> impl Iterator<Item = &'a ClassMember<'a>> {
        self.members.iter().filter(move |member| {
            let is_initializer = matches!(
                member.kind,
                ClassMemberKind::Field { .. }
                    | ClassMemberKind::Accessor { .. }
                    | ClassMemberKind::StaticBlock(_)
            );
            (is_initializer || !member.decorators.is_empty()) && member.is_static == is_static
        })
    }

    /// Returns where the function for [`Self::initializers`] is in the source, if there are any.
    /// No other function starts there.
    pub fn initializer_span(&self, is_static: bool) -> Option<Span> {
        let first = self.initializers(is_static).next()?;
        let mut span = first.span;
        if let (ClassMemberKind::Method { .. }, Some(decorator)) =
            (first.kind, first.decorators.first())
        {
            // The method can start at the same position as the member. This is an `@` or `(`.
            span.start = decorator.span.start - 1;
        }
        Some(span)
    }

    /// Whether each new instance gets fields or private methods.
    pub fn has_instance_elements(&self) -> bool {
        self.members.iter().any(|member| {
            let is_element = matches!(
                member.kind,
                ClassMemberKind::Field { .. }
                    | ClassMemberKind::Accessor { .. }
                    | ClassMemberKind::Method {
                        key: ClassKey::Private(_),
                        ..
                    }
            );
            (is_element || !member.decorators.is_empty()) && !member.is_static
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FunctionBody<'a> {
    Block(&'a [Stmt<'a>]),
    /// An arrow function that returns this expression.
    Expr(Expr<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Expr<'a> {
    pub kind: ExprKind<'a>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExprKind<'a> {
    Null,
    Bool(bool),
    Number(f64),
    /// The text without the `n` and separators.
    BigInt(&'a str),
    /// `import()` with one or two arguments.
    ImportCall(&'a [Expr<'a>], ImportPhase),
    /// `import.meta`
    ImportMeta,
    /// Both are valid.
    RegExp {
        pattern: &'a [u16],
        flags: &'a str,
    },
    String(&'a [u16]),
    Ident(&'a str),
    /// Kept because parentheses are visible to a few early errors.
    Paren(&'a Expr<'a>),
    Unary {
        op: UnaryOp,
        operand: &'a Expr<'a>,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        target: Target<'a>,
    },
    Binary {
        op: BinaryOp,
        left: &'a Expr<'a>,
        right: &'a Expr<'a>,
    },
    Logical {
        op: LogicalOp,
        left: &'a Expr<'a>,
        right: &'a Expr<'a>,
    },
    Assign {
        /// The operator of a compound assignment such as `+=`.
        op: Option<BinaryOp>,
        target: Target<'a>,
        value: &'a Expr<'a>,
    },
    Conditional {
        test: &'a Expr<'a>,
        consequent: &'a Expr<'a>,
        alternate: &'a Expr<'a>,
    },
    Call {
        callee: &'a Expr<'a>,
        args: &'a [Expr<'a>],
        /// Whether this is `callee?.(args)`.
        optional: bool,
        /// Set if the code that this runs can use variables from here, as the callee is
        /// the name `eval`.
        eval: Option<Rules>,
    },
    Sequence(&'a [Expr<'a>]),
    Function(&'a Function<'a>),
    Class(&'a Class<'a>),
    This,
    /// `super`, only as the object of a member.
    Super,
    /// `super(args)`
    SuperCall(&'a [Expr<'a>]),
    /// `new.target`
    NewTarget,
    Yield {
        value: Option<&'a Expr<'a>>,
        /// Whether this is `yield* value`.
        delegates: bool,
    },
    Await(&'a Expr<'a>),
    /// A template literal without a tag.
    Template(&'a Template<'a>),
    /// The first argument of a call with a template: `tag`a${b}`` is a call with
    /// this and `b`.
    TemplateObject(&'a Template<'a>),
    /// `#name`, only as the left side of `in`. The name starts with `#`.
    PrivateName(&'a str),
    Member(Member<'a>),
    New {
        callee: &'a Expr<'a>,
        args: &'a [Expr<'a>],
    },
    Object(&'a [Property<'a>]),
    /// `None` for holes.
    Array(&'a [Option<Expr<'a>>]),
    /// `target &&= value` and the like.
    LogicalAssign {
        op: LogicalOp,
        target: Target<'a>,
        value: &'a Expr<'a>,
    },
    /// `pattern = value`, where the target is not just a name or member.
    AssignPattern {
        pattern: &'a Pattern<'a>,
        value: &'a Expr<'a>,
    },
    /// `...value`, only as an element of an array or an argument.
    Spread(&'a Expr<'a>),
    /// Marks where the parts of a chain with `?.` end. If one of them finds
    /// `undefined` or `null`, this is `undefined`.
    OptionalChain(&'a Expr<'a>),
}

/// The text of a template has one part more than there are substitutions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Template<'a> {
    pub parts: &'a [TemplatePart<'a>],
    /// Empty for templates with a tag, where these are arguments.
    pub substitutions: &'a [Expr<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TemplatePart<'a> {
    /// `None` if it contains an invalid escape, which needs a tag.
    pub cooked: Option<&'a [u16]>,
    pub raw: &'a [u16],
}

/// What an assignment or update writes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target<'a> {
    Ident(Ident<'a>),
    Member(Member<'a>),
}

/// `object.name` or `object[key]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Member<'a> {
    pub object: &'a Expr<'a>,
    pub key: MemberKey<'a>,
    /// Whether this is `object?.name` or `object?.[key]`.
    pub optional: bool,
}

/// Only has references, to keep [`Expr`] small.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MemberKey<'a> {
    Name(&'a Ident<'a>),
    Computed(&'a Expr<'a>),
    /// The name starts with `#`.
    Private(&'a Ident<'a>),
    /// Only in assignments: the object is a call, which cannot be assigned. In sloppy code
    /// that is an error at run time, after the call.
    Invalid,
}

/// One entry of an object literal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Property<'a> {
    pub kind: PropertyKind,
    pub key: PropertyKey<'a>,
    /// For methods, getters and setters, this is the function.
    pub value: Expr<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyKind {
    /// Includes shorthands and methods.
    Value,
    Getter,
    Setter,
    /// `__proto__: value`, which sets the prototype.
    Prototype,
    /// `...value`. The key has no meaning.
    Spread,
    /// `name = value`. Only valid in a pattern, so it never gets past the parser.
    Default,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PropertyKey<'a> {
    Name(&'a str),
    String(&'a [u16]),
    Number(f64),
    /// The text, as in [`ExprKind::BigInt`].
    BigInt(&'a str),
    Computed(&'a Expr<'a>),
}

impl<'a> Expr<'a> {
    pub fn without_parens(&self) -> &Expr<'a> {
        let mut expr = self;
        while let ExprKind::Paren(inner) = expr.kind {
            expr = inner;
        }
        expr
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Delete,
    Void,
    Typeof,
    Plus,
    Minus,
    BitNot,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Increment,
    Decrement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    /// `??`
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    Instanceof,
}
