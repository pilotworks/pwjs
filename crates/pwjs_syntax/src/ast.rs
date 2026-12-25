//! The syntax tree.
//!
//! Every node is `Copy` and lives in an [`Arena`], which frees them all at once
//! when bytecode generation is done with them.
//!
//! The parser limits how deeply nodes nest, so consumers may recurse, with one
//! exception: chains that the parser reads in a loop, `a + b + c` and
//! `f()()()`, nest to the left without limit. Walk [`ExprKind::Binary`],
//! [`ExprKind::Logical`] and [`ExprKind::Call`] iteratively on that side.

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
    Switch {
        discriminant: Expr<'a>,
        cases: &'a [SwitchCase<'a>],
    },
    Return(Option<Expr<'a>>),
    Break(Option<Ident<'a>>),
    Continue(Option<Ident<'a>>),
    /// All the labels directly in front of one statement.
    Labeled {
        labels: &'a [Ident<'a>],
        body: &'a Stmt<'a>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct For<'a> {
    pub init: Option<ForInit<'a>>,
    pub test: Option<Expr<'a>>,
    pub update: Option<Expr<'a>>,
    pub body: Stmt<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ForInit<'a> {
    Var(VarDecl<'a>),
    Expr(Expr<'a>),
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
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VarDecl<'a> {
    pub kind: VarKind,
    pub declarators: &'a [Declarator<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Declarator<'a> {
    pub name: Ident<'a>,
    pub init: Option<Expr<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Function<'a> {
    pub kind: FunctionKind,
    pub name: Option<Ident<'a>>,
    pub params: &'a [Ident<'a>],
    pub body: FunctionBody<'a>,
    pub strict: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    Normal,
    Arrow,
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
        target: Ident<'a>,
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
        target: Ident<'a>,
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
    },
    Sequence(&'a [Expr<'a>]),
    Function(&'a Function<'a>),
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
