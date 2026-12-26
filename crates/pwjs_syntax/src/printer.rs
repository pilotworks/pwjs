//! Prints the syntax tree as S-expressions, for snapshots and `--dump-ast`.

use std::fmt::{self, Display, Formatter, Write};

use crate::ast::*;
use crate::stack;

/// Stands for what is nested too deeply to print.
const TOO_DEEP: &str = "…";

/// Writes one top-level statement per line. Parentheses are not shown.
impl Display for Program<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        stack::enter(|| {
            for (i, stmt) in self.body.iter().enumerate() {
                if i > 0 {
                    f.write_char('\n')?;
                }
                stmt.fmt(f)?;
            }
            Ok(())
        })
    }
}

/// Writes each item with a space in front.
fn spaced<T: Display>(f: &mut Formatter<'_>, items: impl IntoIterator<Item = T>) -> fmt::Result {
    items.into_iter().try_for_each(|item| write!(f, " {item}"))
}

/// Shows an absent part as `_`.
struct Optional<T>(Option<T>);

impl<T: Display> Display for Optional<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => f.write_char('_'),
        }
    }
}

impl Display for Ident<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl Display for ModuleRequest<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.specifier)?;
        for (key, value) in self.attributes {
            write!(f, " ({key} {value:?})")?;
        }
        Ok(())
    }
}

impl Display for ImportDecl<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self.from.phase {
            ImportPhase::Evaluation => "(import ",
            ImportPhase::Defer => "(import-defer ",
            ImportPhase::Source => "(import-source ",
        })?;
        self.from.fmt(f)?;
        for binding in self.bindings {
            write!(
                f,
                " ({} {})",
                binding.imported.unwrap_or("*"),
                binding.local
            )?;
        }
        f.write_char(')')
    }
}

impl Display for ExportName<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "({} {})", self.local, self.exported)
    }
}

impl Display for ExportDecl<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::All { name, from } => write!(f, "(export-all {} {from})", Optional(*name)),
            Self::From { names, from } => {
                write!(f, "(export-from {from}")?;
                spaced(f, *names)?;
                f.write_char(')')
            }
            Self::Names(names) => {
                f.write_str("(export")?;
                spaced(f, *names)?;
                f.write_char(')')
            }
            Self::Declaration(stmt) => write!(f, "(export {stmt})"),
            Self::DefaultDeclaration(stmt) => write!(f, "(export-default {stmt})"),
            Self::DefaultFunction { function, .. } => write!(f, "(export-default {function})"),
            Self::DefaultValue { value, .. } => write!(f, "(export-default {value})"),
        }
    }
}

impl Display for Stmt<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if stack::is_exhausted() {
            return f.write_str(TOO_DEEP);
        }
        match self.kind {
            StmtKind::Empty => f.write_str("(empty)"),
            StmtKind::Debugger => f.write_str("(debugger)"),
            StmtKind::Expr(expr) => expr.fmt(f),
            StmtKind::Var(decl) => decl.fmt(f),
            StmtKind::Function(function) => function.fmt(f),
            StmtKind::Class(class) => class.fmt(f),
            StmtKind::Import(import) => import.fmt(f),
            StmtKind::Export(export) => export.fmt(f),
            StmtKind::Block(body) => {
                f.write_str("(block")?;
                spaced(f, body)?;
                f.write_char(')')
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                write!(f, "(if {test} {consequent}")?;
                spaced(f, alternate)?;
                f.write_char(')')
            }
            StmtKind::While { test, body } => write!(f, "(while {test} {body})"),
            StmtKind::DoWhile { body, test } => write!(f, "(do {body} {test})"),
            StmtKind::For(for_) => {
                let (test, update) = (Optional(for_.test), Optional(for_.update));
                match for_.init {
                    None => f.write_str("(for _")?,
                    Some(ForInit::Var(decl)) => write!(f, "(for {decl}")?,
                    Some(ForInit::Expr(expr)) => write!(f, "(for {expr}")?,
                }
                write!(f, " {test} {update} {})", for_.body)
            }
            StmtKind::ForIn(for_) => {
                f.write_str(match for_.kind {
                    ForInKind::In => "(for-in ",
                    ForInKind::Of => "(for-of ",
                    ForInKind::AwaitOf => "(for-await-of ",
                })?;
                match for_.head {
                    ForInHead::Var(decl) => decl.fmt(f)?,
                    ForInHead::Target(target) => target.fmt(f)?,
                }
                write!(f, " {} {})", for_.object, for_.body)
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                write!(f, "(switch {discriminant}")?;
                for case in cases {
                    match case.test {
                        Some(test) => write!(f, " (case {test}")?,
                        None => f.write_str(" (default")?,
                    }
                    spaced(f, case.body)?;
                    f.write_char(')')?;
                }
                f.write_char(')')
            }
            StmtKind::Return(value) => {
                f.write_str("(return")?;
                spaced(f, value)?;
                f.write_char(')')
            }
            StmtKind::Throw(value) => write!(f, "(throw {value})"),
            StmtKind::Try(Try {
                block,
                handler,
                finalizer,
            }) => {
                write!(f, "(try {block}")?;
                if let Some(Catch { param, body, .. }) = handler {
                    write!(f, " (catch {}", Optional(*param))?;
                    spaced(f, *body)?;
                    f.write_char(')')?;
                }
                if let Some(finalizer) = finalizer {
                    write!(f, " (finally {finalizer})")?;
                }
                f.write_char(')')
            }
            StmtKind::With { object, body } => write!(f, "(with {object} {body})"),
            StmtKind::Break(label) => {
                f.write_str("(break")?;
                spaced(f, label)?;
                f.write_char(')')
            }
            StmtKind::Continue(label) => {
                f.write_str("(continue")?;
                spaced(f, label)?;
                f.write_char(')')
            }
            StmtKind::Labeled { labels, body } => {
                f.write_str("(label")?;
                spaced(f, labels)?;
                write!(f, " {body})")
            }
        }
    }
}

impl Display for VarDecl<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            VarKind::Var => "(var",
            VarKind::Let => "(let",
            VarKind::Using => "(using",
            VarKind::AwaitUsing => "(await-using",
            VarKind::Const => "(const",
        })?;
        for Declarator { target, init } in self.declarators {
            write!(f, " ({target}")?;
            spaced(f, init)?;
            f.write_char(')')?;
        }
        f.write_char(')')
    }
}

impl Display for Function<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self.flow {
            Flow::Normal => "(",
            Flow::Generator => "(*",
            Flow::Async => "(async ",
            Flow::AsyncGenerator => "(async *",
        })?;
        match self.kind {
            FunctionKind::Normal => write!(f, "function {} (", Optional(self.name))?,
            FunctionKind::Arrow => f.write_str("=> (")?,
            FunctionKind::Method => f.write_str("method (")?,
            FunctionKind::Constructor | FunctionKind::DerivedConstructor => {
                f.write_str("constructor (")?;
            }
        }
        let items = self.params.items.iter().map(ToString::to_string);
        let rest = self.params.rest.map(|rest| format!("(... {rest})"));
        let params: Vec<_> = items.chain(rest).collect();
        f.write_str(&params.join(" "))?;
        f.write_char(')')?;
        match self.body {
            FunctionBody::Block(body) => {
                f.write_str(" {")?;
                spaced(f, body)?;
                f.write_str(" })")
            }
            FunctionBody::Expr(expr) => write!(f, " {expr})"),
        }
    }
}

impl Display for Class<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "(class {}", Optional(self.name))?;
        for decorator in self.decorators {
            write!(f, " (@ {decorator})")?;
        }
        if let Some(heritage) = self.heritage {
            write!(f, " (extends {heritage})")?;
        }
        spaced(f, self.members)?;
        f.write_char(')')
    }
}

impl Display for ClassMember<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if let ClassMemberKind::Constructor(function) = self.kind {
            return function.fmt(f);
        }
        f.write_str(if self.is_static { "(static " } else { "(" })?;
        for decorator in self.decorators {
            write!(f, "(@ {decorator}) ")?;
        }
        match self.kind {
            ClassMemberKind::Constructor(_) => unreachable!("handled above"),
            ClassMemberKind::Method {
                kind,
                key,
                function,
            } => {
                f.write_str(match kind {
                    MethodKind::Method => "",
                    MethodKind::Getter => "get ",
                    MethodKind::Setter => "set ",
                })?;
                write!(f, "{key} {function}")?;
            }
            ClassMemberKind::Field { key, value } => {
                write!(f, "field {key}")?;
                spaced(f, value)?;
            }
            ClassMemberKind::Accessor { key, value } => {
                write!(f, "accessor {key}")?;
                spaced(f, value)?;
            }
            ClassMemberKind::StaticBlock(function) => function.fmt(f)?,
        }
        f.write_char(')')
    }
}

impl Display for ClassKey<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Public(key) => key.fmt(f),
            Self::Private(name) => name.fmt(f),
        }
    }
}

impl Display for Expr<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if stack::is_exhausted() {
            return f.write_str(TOO_DEEP);
        }
        // Left-nested chains can be arbitrarily long, so open them in a loop and
        // close them on the way back.
        let mut chain = Vec::new();
        let mut expr = self;
        loop {
            let left = match expr.kind {
                ExprKind::Binary { op, left, .. } => {
                    write!(f, "({op} ")?;
                    left
                }
                ExprKind::Logical { op, left, .. } => {
                    write!(f, "({op} ")?;
                    left
                }
                ExprKind::Call {
                    callee, optional, ..
                } => {
                    f.write_str(if optional { "(?.call " } else { "(call " })?;
                    callee
                }
                ExprKind::Member(Member {
                    object,
                    key,
                    optional,
                }) => {
                    if optional {
                        f.write_str("(?")?;
                    }
                    f.write_str(match key {
                        MemberKey::Name(_) | MemberKey::Private(_) if optional => ". ",
                        MemberKey::Computed(_) if optional => "[] ",
                        MemberKey::Name(_) | MemberKey::Private(_) => "(. ",
                        MemberKey::Computed(_) => "([] ",
                        MemberKey::Invalid => unreachable!("only targets have this"),
                    })?;
                    object
                }
                _ => break,
            };
            chain.push(expr);
            expr = left;
        }
        fmt_unchained(expr, f)?;
        for expr in chain.into_iter().rev() {
            match expr.kind {
                ExprKind::Binary { right, .. } | ExprKind::Logical { right, .. } => {
                    write!(f, " {right}")?;
                }
                ExprKind::Call { args, .. } => spaced(f, args)?,
                ExprKind::Member(Member { key, .. }) => match key {
                    MemberKey::Name(name) | MemberKey::Private(name) => write!(f, " {name}")?,
                    MemberKey::Computed(key) => write!(f, " {key}")?,
                    MemberKey::Invalid => {}
                },
                _ => unreachable!("only chain links are pushed"),
            }
            f.write_char(')')?;
        }
        Ok(())
    }
}

fn fmt_unchained(expr: &Expr<'_>, f: &mut Formatter<'_>) -> fmt::Result {
    match expr.kind {
        ExprKind::Null => f.write_str("null"),
        ExprKind::Bool(value) => value.fmt(f),
        ExprKind::Number(value) => {
            let text = format!("{value:?}");
            f.write_str(text.strip_suffix(".0").unwrap_or(&text))
        }
        ExprKind::BigInt(text) => write!(f, "{text}n"),
        ExprKind::RegExp { pattern, flags } => {
            write!(f, "/{}/{flags}", String::from_utf16_lossy(pattern))
        }
        ExprKind::String(value) => fmt_string(value, f),
        ExprKind::Ident(name) => f.write_str(name),
        ExprKind::Paren(inner) => inner.fmt(f),
        ExprKind::Unary { op, operand } => write!(f, "({op} {operand})"),
        ExprKind::Update { op, prefix, target } => {
            let op = match op {
                UpdateOp::Increment => "++",
                UpdateOp::Decrement => "--",
            };
            if prefix {
                write!(f, "({op}_ {target})")
            } else {
                write!(f, "(_{op} {target})")
            }
        }
        ExprKind::Assign { op, target, value } => {
            f.write_char('(')?;
            if let Some(op) = op {
                op.fmt(f)?;
            }
            write!(f, "= {target} {value})")
        }
        ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } => write!(f, "(? {test} {consequent} {alternate})"),
        ExprKind::Sequence(exprs) => {
            f.write_str("(,")?;
            spaced(f, exprs)?;
            f.write_char(')')
        }
        ExprKind::Function(function) => function.fmt(f),
        ExprKind::Class(class) => class.fmt(f),
        ExprKind::This => f.write_str("this"),
        ExprKind::Super => f.write_str("super"),
        ExprKind::SuperCall(args) => {
            f.write_str("(call super")?;
            spaced(f, args)?;
            f.write_char(')')
        }
        ExprKind::NewTarget => f.write_str("new.target"),
        ExprKind::ImportMeta => f.write_str("import.meta"),
        ExprKind::ImportCall(args, phase) => {
            f.write_str(match phase {
                ImportPhase::Evaluation => "(import",
                ImportPhase::Defer => "(import.defer",
                ImportPhase::Source => "(import.source",
            })?;
            spaced(f, args)?;
            f.write_char(')')
        }
        ExprKind::Yield { value, delegates } => {
            f.write_str(if delegates { "(yield*" } else { "(yield" })?;
            spaced(f, value)?;
            f.write_char(')')
        }
        ExprKind::Await(value) => write!(f, "(await {value})"),
        ExprKind::Template(template) => {
            f.write_str("(template")?;
            for (i, part) in template.parts.iter().enumerate() {
                f.write_char(' ')?;
                fmt_string(part.cooked.unwrap_or(part.raw), f)?;
                spaced(f, template.substitutions.get(i))?;
            }
            f.write_char(')')
        }
        ExprKind::TemplateObject(template) => {
            f.write_str("(strings")?;
            for part in template.parts {
                f.write_char(' ')?;
                match part.cooked {
                    Some(cooked) => fmt_string(cooked, f)?,
                    None => f.write_char('_')?,
                }
            }
            f.write_char(')')
        }
        ExprKind::PrivateName(name) => f.write_str(name),
        ExprKind::New { callee, args } => {
            write!(f, "(new {callee}")?;
            spaced(f, args)?;
            f.write_char(')')
        }
        ExprKind::Object(properties) => {
            f.write_str("(object")?;
            spaced(f, properties)?;
            f.write_char(')')
        }
        ExprKind::Array(elements) => {
            f.write_str("(array")?;
            spaced(f, elements.iter().map(|element| Optional(*element)))?;
            f.write_char(')')
        }
        ExprKind::LogicalAssign { op, target, value } => write!(f, "({op}= {target} {value})"),
        ExprKind::AssignPattern { pattern, value } => write!(f, "(= {pattern} {value})"),
        ExprKind::Spread(value) => write!(f, "(... {value})"),
        ExprKind::OptionalChain(chain) => write!(f, "(chain {chain})"),
        ExprKind::Binary { .. }
        | ExprKind::Logical { .. }
        | ExprKind::Call { .. }
        | ExprKind::Member(_) => unreachable!("the caller unrolls chains"),
    }
}

impl Display for Target<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ident(name) => name.fmt(f),
            Self::Member(Member { object, key, .. }) => match key {
                MemberKey::Name(name) | MemberKey::Private(name) => {
                    write!(f, "(. {object} {name})")
                }
                MemberKey::Computed(key) => write!(f, "([] {object} {key})"),
                MemberKey::Invalid => object.fmt(f),
            },
        }
    }
}

impl Display for Pattern<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if stack::is_exhausted() {
            return f.write_str(TOO_DEEP);
        }
        match self {
            Self::Ident(name) => name.fmt(f),
            Self::Member(member) => Target::Member(*member).fmt(f),
            Self::Array(pattern) => {
                f.write_str("[")?;
                let elements = pattern.elements.iter().map(|e| Optional(*e).to_string());
                let rest = pattern.rest.map(|rest| format!("(... {rest})"));
                f.write_str(&elements.chain(rest).collect::<Vec<_>>().join(" "))?;
                f.write_char(']')
            }
            Self::Object(pattern) => {
                f.write_str("{")?;
                let properties = pattern.properties.iter().map(ToString::to_string);
                let rest = pattern.rest.map(|rest| format!("(... {rest})"));
                f.write_str(&properties.chain(rest).collect::<Vec<_>>().join(" "))?;
                f.write_char('}')
            }
        }
    }
}

/// Shows a default as `(= target default)`.
impl Display for PatternElement<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.default {
            Some(default) => write!(f, "(= {} {default})", self.target),
            None => self.target.fmt(f),
        }
    }
}

impl Display for PatternProperty<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "({} {})", self.key, self.element)
    }
}

impl Display for PropertyKey<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::String(value) => fmt_string(value, f),
            Self::Number(value) => write!(f, "{value}"),
            Self::BigInt(text) => write!(f, "{text}n"),
            Self::Computed(key) => write!(f, "[{key}]"),
        }
    }
}

impl Display for Property<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            PropertyKind::Value | PropertyKind::Default => "(",
            PropertyKind::Getter => "(get ",
            PropertyKind::Setter => "(set ",
            PropertyKind::Prototype => "(proto ",
            PropertyKind::Spread => return write!(f, "(... {})", self.value),
        })?;
        write!(f, "{} {})", self.key, self.value)
    }
}

fn fmt_string(value: &[u16], f: &mut Formatter<'_>) -> fmt::Result {
    f.write_char('"')?;
    for unit in char::decode_utf16(value.iter().copied()) {
        match unit {
            Ok('"') => f.write_str("\\\"")?,
            Ok('\'') => f.write_char('\'')?,
            Ok(c) => write!(f, "{}", c.escape_debug())?,
            Err(lone) => write!(f, "\\u{{{:x}}}", lone.unpaired_surrogate())?,
        }
    }
    f.write_char('"')
}

impl Display for UnaryOp {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Delete => "delete",
            Self::Void => "void",
            Self::Typeof => "typeof",
            Self::Plus => "+",
            Self::Minus => "-",
            Self::BitNot => "~",
            Self::Not => "!",
        })
    }
}

impl Display for LogicalOp {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::And => "&&",
            Self::Or => "||",
            Self::Nullish => "??",
        })
    }
}

impl Display for BinaryOp {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Exp => "**",
            Self::Shl => "<<",
            Self::Shr => ">>",
            Self::UShr => ">>>",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::Eq => "==",
            Self::NotEq => "!=",
            Self::StrictEq => "===",
            Self::StrictNotEq => "!==",
            Self::Lt => "<",
            Self::LtEq => "<=",
            Self::Gt => ">",
            Self::GtEq => ">=",
            Self::In => "in",
            Self::Instanceof => "instanceof",
        })
    }
}
