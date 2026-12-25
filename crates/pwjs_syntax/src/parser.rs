use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;

use crate::ast::*;
use crate::lexer::{LexError, LexErrorKind, Lexer};
use crate::token::{Span, Token, TokenKind, TokenValue};

use TokenKind as T;

/// Nested statements and expressions allowed before the parser gives up rather
/// than overflow the native stack.
///
/// Sized for a 2 MiB stack, the default for Rust threads. Unoptimized builds use
/// several times more stack per level. `deep_nesting_is_an_error` in
/// `tests/parser.rs` covers both.
const MAX_DEPTH: u32 = if cfg!(debug_assertions) { 80 } else { 400 };

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub kind: ParseErrorKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseErrorKind {
    Lex(LexErrorKind),
    UnexpectedToken {
        found: TokenKind,
        expected: Option<&'static str>,
    },
    /// Valid or possibly valid JavaScript that pwjs does not parse yet.
    Unsupported(&'static str),
    TooDeep,
    InvalidAssignmentTarget,
    MissingConstInitializer,
    LetInLexicalDeclaration,
    UnaryBeforeExponent,
    ReservedInStrictMode,
    EvalOrArgumentsInStrictMode,
    LegacyOctalInStrictMode,
    DeleteIdentifierInStrictMode,
    DuplicateParameter,
    DuplicateDefault,
    DuplicateLabel,
    DuplicatePrototype,
    AccessorParameters,
    InvalidForInDeclaration,
    MixedNullish,
    NewlineAfterThrow,
    UndefinedLabel,
    ContinueLabelNotLoop,
    ReturnOutsideFunction,
    BreakOutsideLoopOrSwitch,
    ContinueOutsideLoop,
    FunctionInStatementPosition,
    /// Reported by scope analysis.
    Redeclaration,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use ParseErrorKind::*;
        f.write_str(match self.kind {
            Lex(kind) => {
                return LexError {
                    kind,
                    span: self.span,
                }
                .fmt(f);
            }
            UnexpectedToken { found, expected } => {
                f.write_str(if found == T::Eof {
                    "unexpected end of input"
                } else {
                    "unexpected token"
                })?;
                return match expected {
                    Some(expected) => write!(f, ", expected {expected}"),
                    None => Ok(()),
                };
            }
            Unsupported(feature) => return write!(f, "not supported yet: {feature}"),
            TooDeep => "source is nested too deeply",
            InvalidAssignmentTarget => "invalid assignment target",
            MissingConstInitializer => "missing initializer in const declaration",
            LetInLexicalDeclaration => "`let` is not a valid name in a lexical declaration",
            UnaryBeforeExponent => "parenthesize the unary expression before `**`",
            ReservedInStrictMode => "reserved word in strict mode",
            EvalOrArgumentsInStrictMode => "cannot bind `eval` or `arguments` in strict mode",
            LegacyOctalInStrictMode => "legacy octal syntax in strict mode",
            DeleteIdentifierInStrictMode => "cannot delete a variable in strict mode",
            DuplicateParameter => "duplicate parameter name",
            DuplicateDefault => "more than one default clause in switch",
            DuplicateLabel => "duplicate label",
            DuplicatePrototype => "more than one `__proto__` in an object literal",
            AccessorParameters => "a getter takes no parameters, a setter takes one",
            InvalidForInDeclaration => {
                "a for-in loop declares one variable, without an initializer"
            }
            MixedNullish => "parenthesize `??` when mixing it with `&&` or `||`",
            NewlineAfterThrow => "the value of `throw` must be on the same line",
            UndefinedLabel => "undefined label",
            ContinueLabelNotLoop => "`continue` label does not belong to a loop",
            ReturnOutsideFunction => "`return` outside a function",
            BreakOutsideLoopOrSwitch => "`break` outside a loop or switch",
            ContinueOutsideLoop => "`continue` outside a loop",
            FunctionInStatementPosition => "function declaration not allowed here",
            Redeclaration => "name is already declared",
        })
    }
}

impl std::error::Error for ParseError {}

impl From<LexError> for ParseError {
    fn from(err: LexError) -> Self {
        Self {
            kind: ParseErrorKind::Lex(err.kind),
            span: err.span,
        }
    }
}

type Result<T, E = ParseError> = std::result::Result<T, E>;

/// Parses `source` as a script, not a module.
///
/// Conflicting declarations such as `let a; let a;` are accepted here.
/// [`analyze_scopes`](crate::scope::analyze_scopes) reports them.
pub fn parse_script<'a>(arena: &'a Arena, source: &'a str) -> Result<Program<'a>> {
    let mut lexer = Lexer::new(source)?;
    let current = lexer.next_token()?;
    let mut parser = Parser {
        arena,
        source,
        lexer,
        current,
        prev_end: 0,
        depth: 0,
        context: Context::default(),
    };
    let body = parser.parse_body(T::Eof)?;
    Ok(Program {
        body,
        strict: parser.context.strict,
    })
}

struct Parser<'a> {
    arena: &'a Arena,
    source: &'a str,
    lexer: Lexer<'a>,
    /// The next token to consume. The lexer is positioned right after it.
    current: Token<'a>,
    /// Where the last consumed token ended.
    prev_end: u32,
    depth: u32,
    context: Context<'a>,
}

/// State that every function starts afresh.
#[derive(Default)]
struct Context<'a> {
    strict: bool,
    in_function: bool,
    loops: u32,
    switches: u32,
    labels: Vec<Label<'a>>,
    /// Set in the head of a `for`, where `in` is not an operator.
    no_in: bool,
}

struct Label<'a> {
    name: &'a str,
    is_loop: bool,
}

impl<'a> Parser<'a> {
    // Tokens

    fn at(&self, kind: TokenKind) -> bool {
        self.current.kind == kind
    }

    /// Whether the current token is this contextual word, written literally.
    fn at_word(&self, word: &str) -> bool {
        matches!(&self.current.value, TokenValue::Name { name, escaped: false }
            if self.at(T::Identifier) && name == word)
    }

    fn peek(&self) -> Result<Token<'a>> {
        Ok(self.lexer.clone().next_token()?)
    }

    /// Consumes the current token and returns it.
    fn advance(&mut self) -> Result<Token<'a>> {
        let next = self.lexer.next_token()?;
        self.prev_end = self.current.span.end;
        Ok(std::mem::replace(&mut self.current, next))
    }

    fn eat(&mut self, kind: TokenKind) -> Result<bool> {
        let found = self.at(kind);
        if found {
            self.advance()?;
        }
        Ok(found)
    }

    fn expect(&mut self, kind: TokenKind, text: &'static str) -> Result<()> {
        if self.eat(kind)? {
            Ok(())
        } else {
            Err(self.unexpected(Some(text)))
        }
    }

    /// Applies automatic semicolon insertion.
    fn expect_semicolon(&mut self) -> Result<()> {
        if self.eat(T::Semicolon)? || self.at_implicit_semicolon() {
            Ok(())
        } else {
            Err(self.unexpected(Some("`;`")))
        }
    }

    fn at_implicit_semicolon(&self) -> bool {
        self.current.newline_before || matches!(self.current.kind, T::RBrace | T::Eof)
    }

    // Errors

    fn error(&self, kind: ParseErrorKind) -> ParseError {
        error_at(self.current.span, kind)
    }

    fn unexpected(&self, expected: Option<&'static str>) -> ParseError {
        self.error(ParseErrorKind::UnexpectedToken {
            found: self.current.kind,
            expected,
        })
    }

    fn unsupported(&self, feature: &'static str) -> ParseError {
        self.error(ParseErrorKind::Unsupported(feature))
    }

    // Helpers

    fn span_from(&self, start: u32) -> Span {
        Span {
            start,
            end: self.prev_end,
        }
    }

    fn expr(&self, start: u32, kind: ExprKind<'a>) -> Expr<'a> {
        Expr {
            kind,
            span: self.span_from(start),
        }
    }

    fn alloc_name(&self, name: Cow<'a, str>) -> &'a str {
        match name {
            Cow::Borrowed(name) => name,
            Cow::Owned(name) => self.arena.alloc_str(&name),
        }
    }

    /// Runs a parse function that can end up calling itself.
    fn nested<R>(&mut self, parse: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        if self.depth == MAX_DEPTH {
            return Err(self.error(ParseErrorKind::TooDeep));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    fn with_in<R>(&mut self, parse: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let saved = std::mem::replace(&mut self.context.no_in, false);
        let result = parse(self);
        self.context.no_in = saved;
        result
    }

    // Names

    /// Reads an identifier in a position that refers to a variable or label.
    fn parse_identifier(&mut self) -> Result<Ident<'a>> {
        if !self.at(T::Identifier) {
            return Err(self.unexpected(Some("an identifier")));
        }
        let token = self.advance()?;
        let TokenValue::Name { name, .. } = token.value else {
            unreachable!("identifier tokens carry a name");
        };
        let ident = Ident {
            name: self.alloc_name(name),
            span: token.span,
        };
        if self.context.strict {
            check_not_strict_reserved(ident)?;
        }
        Ok(ident)
    }

    /// Reads the name of a new variable, parameter or function.
    fn parse_binding(&mut self) -> Result<Ident<'a>> {
        if matches!(self.current.kind, T::LBracket | T::LBrace) {
            return Err(self.unsupported("destructuring"));
        }
        let ident = self.parse_identifier()?;
        if self.context.strict {
            check_strict_binding(ident)?;
        }
        Ok(ident)
    }

    // Statements

    /// Parses statements up to `end`, starting with a directive prologue.
    /// Leaves `end` as the current token.
    fn parse_body(&mut self, end: TokenKind) -> Result<&'a [Stmt<'a>]> {
        let mut body = Vec::new();
        let mut first_legacy = None;
        while self.at(T::String) {
            let token = self.current.span;
            let legacy = matches!(self.current.value, TokenValue::String { legacy: true, .. });
            let stmt = self.parse_statement_list_item()?;
            body.push(stmt);
            // Only a string on its own is a directive, not `'a' + b` or `('a')`.
            let StmtKind::Expr(expr) = stmt.kind else {
                break;
            };
            if !matches!(expr.kind, ExprKind::String(_)) || expr.span != token {
                break;
            }
            if legacy {
                first_legacy.get_or_insert(token);
            }
            // Compare source text: an escape makes it an unknown directive.
            let text = &self.source[token.start as usize + 1..token.end as usize - 1];
            self.context.strict |= text == "use strict";
            if let (true, Some(span)) = (self.context.strict, first_legacy) {
                return Err(error_at(span, ParseErrorKind::LegacyOctalInStrictMode));
            }
        }
        self.parse_statements_until(&mut body, |kind| kind == end)?;
        Ok(self.arena.alloc_slice(&body))
    }

    fn parse_statements_until(
        &mut self,
        body: &mut Vec<Stmt<'a>>,
        is_end: impl Fn(TokenKind) -> bool,
    ) -> Result<()> {
        while !is_end(self.current.kind) {
            if self.at(T::Eof) {
                return Err(self.unexpected(Some("`}`")));
            }
            body.push(self.parse_statement_list_item()?);
        }
        Ok(())
    }

    /// Parses a statement where declarations are allowed too.
    fn parse_statement_list_item(&mut self) -> Result<Stmt<'a>> {
        let start = self.current.span.start;
        let kind = match self.current.kind {
            T::Function => {
                let function = self.nested(|p| p.parse_function(true))?;
                StmtKind::Function(function)
            }
            T::Const => {
                self.advance()?;
                self.parse_lexical_declaration(VarKind::Const)?
            }
            T::Identifier if self.at_let_declaration()? => {
                self.advance()?;
                self.parse_lexical_declaration(VarKind::Let)?
            }
            T::Class => return Err(self.unsupported("classes")),
            _ => return self.parse_statement(),
        };
        Ok(Stmt {
            kind,
            span: self.span_from(start),
        })
    }

    /// `let` is also a valid identifier in sloppy mode.
    fn at_let_declaration(&self) -> Result<bool> {
        Ok(self.at_word("let")
            && matches!(
                self.peek()?.kind,
                T::Identifier | T::EscapedKeyword | T::LBracket | T::LBrace
            ))
    }

    fn parse_lexical_declaration(&mut self, kind: VarKind) -> Result<StmtKind<'a>> {
        let decl = self.parse_declarators(kind)?;
        self.check_const_initializers(&decl)?;
        self.expect_semicolon()?;
        Ok(StmtKind::Var(decl))
    }

    /// Parses what follows `var`, `let` or `const`.
    fn parse_declarators(&mut self, kind: VarKind) -> Result<VarDecl<'a>> {
        let mut declarators = Vec::new();
        loop {
            let name = self.parse_binding()?;
            if kind != VarKind::Var && name.name == "let" {
                return Err(error_at(name.span, ParseErrorKind::LetInLexicalDeclaration));
            }
            let init = if self.eat(T::Eq)? {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            declarators.push(Declarator { name, init });
            if !self.eat(T::Comma)? {
                break;
            }
        }
        Ok(VarDecl {
            kind,
            declarators: self.arena.alloc_slice(&declarators),
        })
    }

    /// Separate from [`Self::parse_declarators`] because `for (const x of y)`
    /// needs no initializer.
    fn check_const_initializers(&self, decl: &VarDecl<'a>) -> Result<()> {
        let missing = decl.declarators.iter().find(|d| d.init.is_none());
        match missing {
            Some(declarator) if decl.kind == VarKind::Const => Err(error_at(
                declarator.name.span,
                ParseErrorKind::MissingConstInitializer,
            )),
            _ => Ok(()),
        }
    }

    fn parse_statement(&mut self) -> Result<Stmt<'a>> {
        // A declaration is not allowed here, and `let[a]` must not pass for an
        // expression.
        if self.at_word("let") && self.peek()?.kind == T::LBracket {
            return Err(self.unexpected(None));
        }
        let start = self.current.span.start;
        let kind = self.nested(Self::parse_statement_kind)?;
        Ok(Stmt {
            kind,
            span: self.span_from(start),
        })
    }

    fn parse_statement_kind(&mut self) -> Result<StmtKind<'a>> {
        match self.current.kind {
            T::Semicolon => {
                self.advance()?;
                Ok(StmtKind::Empty)
            }
            T::LBrace => Ok(StmtKind::Block(self.parse_block()?)),
            T::Var => {
                self.advance()?;
                let decl = self.parse_declarators(VarKind::Var)?;
                self.expect_semicolon()?;
                Ok(StmtKind::Var(decl))
            }
            T::If => self.parse_if(),
            T::While => {
                self.advance()?;
                let test = self.parse_parenthesized_head()?;
                let body = self.parse_loop_body()?;
                let body = self.arena.alloc(body);
                Ok(StmtKind::While { test, body })
            }
            T::Do => {
                self.advance()?;
                let body = self.parse_loop_body()?;
                let body = self.arena.alloc(body);
                self.expect(T::While, "`while`")?;
                let test = self.parse_parenthesized_head()?;
                // The semicolon here is optional even without a newline.
                self.eat(T::Semicolon)?;
                Ok(StmtKind::DoWhile { body, test })
            }
            T::For => self.parse_for(),
            T::Switch => self.parse_switch(),
            T::Return => {
                if !self.context.in_function {
                    return Err(self.error(ParseErrorKind::ReturnOutsideFunction));
                }
                self.advance()?;
                let value = if self.at(T::Semicolon) || self.at_implicit_semicolon() {
                    None
                } else {
                    Some(self.parse_expression()?)
                };
                self.expect_semicolon()?;
                Ok(StmtKind::Return(value))
            }
            T::Break => self.parse_break(),
            T::Continue => self.parse_continue(),
            T::Debugger => {
                self.advance()?;
                self.expect_semicolon()?;
                Ok(StmtKind::Debugger)
            }
            // Callers that allow a declaration have handled it already.
            T::Function => Err(self.error(ParseErrorKind::FunctionInStatementPosition)),
            T::Throw => {
                self.advance()?;
                // No semicolon is inserted here, as `throw` needs a value.
                if self.current.newline_before {
                    return Err(self.error(ParseErrorKind::NewlineAfterThrow));
                }
                let value = self.parse_expression()?;
                self.expect_semicolon()?;
                Ok(StmtKind::Throw(value))
            }
            T::Try => self.parse_try(),
            T::With if !self.context.strict => Err(self.unsupported("with")),
            T::Import => Err(self.unsupported("import")),
            T::Export => Err(self.unsupported("export")),
            _ => self.parse_expression_or_labeled_statement(),
        }
    }

    /// Parses statements in braces.
    fn parse_block(&mut self) -> Result<&'a [Stmt<'a>]> {
        self.expect(T::LBrace, "`{`")?;
        let mut body = Vec::new();
        self.parse_statements_until(&mut body, |kind| kind == T::RBrace)?;
        self.advance()?;
        Ok(self.arena.alloc_slice(&body))
    }

    fn parse_block_statement(&mut self) -> Result<Stmt<'a>> {
        let start = self.current.span.start;
        let kind = StmtKind::Block(self.parse_block()?);
        let span = self.span_from(start);
        Ok(Stmt { kind, span })
    }

    fn parse_try(&mut self) -> Result<StmtKind<'a>> {
        self.advance()?;
        let block = self.parse_block_statement()?;
        let mut handler = None;
        if self.at(T::Catch) {
            let start = self.advance()?.span.start;
            let mut param = None;
            if self.eat(T::LParen)? {
                param = Some(self.parse_binding()?);
                self.expect(T::RParen, "`)`")?;
            }
            let body = self.parse_block()?;
            let span = self.span_from(start);
            handler = Some(Catch { param, body, span });
        }
        let finalizer = if self.eat(T::Finally)? {
            Some(self.parse_block_statement()?)
        } else if handler.is_none() {
            return Err(self.unexpected(Some("`catch` or `finally`")));
        } else {
            None
        };
        Ok(StmtKind::Try(self.arena.alloc(Try {
            block,
            handler,
            finalizer,
        })))
    }

    fn parse_expression_or_labeled_statement(&mut self) -> Result<StmtKind<'a>> {
        let expr = self.parse_expression()?;
        if let ExprKind::Ident(name) = expr.kind
            && self.at(T::Colon)
        {
            let span = expr.span;
            return self.parse_labeled(Ident { name, span });
        }
        self.expect_semicolon()?;
        Ok(StmtKind::Expr(expr))
    }

    /// Parses from the colon after the first label.
    fn parse_labeled(&mut self, first: Ident<'a>) -> Result<StmtKind<'a>> {
        let outer = self.context.labels.len();
        let mut labels = Vec::new();
        let mut label = first;
        loop {
            self.advance()?;
            if self.context.labels.iter().any(|l| l.name == label.name) {
                return Err(error_at(label.span, ParseErrorKind::DuplicateLabel));
            }
            self.context.labels.push(Label {
                name: label.name,
                is_loop: false,
            });
            labels.push(label);
            if !(self.at(T::Identifier) && self.peek()?.kind == T::Colon) {
                break;
            }
            label = self.parse_identifier()?;
        }
        let is_loop = matches!(self.current.kind, T::For | T::While | T::Do);
        for label in &mut self.context.labels[outer..] {
            label.is_loop = is_loop;
        }
        let body = self.parse_branch()?;
        self.context.labels.truncate(outer);
        Ok(StmtKind::Labeled {
            labels: self.arena.alloc_slice(&labels),
            body: self.arena.alloc(body),
        })
    }

    /// Parses the statement after a label or in an `if`, where sloppy mode also
    /// allows a function declaration.
    fn parse_branch(&mut self) -> Result<Stmt<'a>> {
        if self.at(T::Function) && !self.context.strict {
            return Err(self.unsupported("function declaration outside a block"));
        }
        self.parse_statement()
    }

    fn parse_if(&mut self) -> Result<StmtKind<'a>> {
        self.advance()?;
        let test = self.parse_parenthesized_head()?;
        let consequent = self.parse_branch()?;
        let alternate = if self.eat(T::Else)? {
            Some(self.parse_branch()?)
        } else {
            None
        };
        Ok(StmtKind::If {
            test,
            consequent: self.arena.alloc(consequent),
            alternate: alternate.map(|stmt| self.arena.alloc(stmt)),
        })
    }

    fn parse_parenthesized_head(&mut self) -> Result<Expr<'a>> {
        self.expect(T::LParen, "`(`")?;
        let expr = self.parse_expression()?;
        self.expect(T::RParen, "`)`")?;
        Ok(expr)
    }

    fn parse_loop_body(&mut self) -> Result<Stmt<'a>> {
        self.context.loops += 1;
        let body = self.parse_statement();
        self.context.loops -= 1;
        body
    }

    fn parse_for(&mut self) -> Result<StmtKind<'a>> {
        self.advance()?;
        if self.at_word("await") {
            return Err(self.unsupported("for await"));
        }
        self.expect(T::LParen, "`(`")?;

        self.context.no_in = true;
        let init = self.parse_for_init();
        self.context.no_in = false;
        let init = init?;
        if let Some(init) = &init
            && self.at(T::In)
        {
            return self.parse_for_in(init);
        }
        if init.is_some() && self.at_word("of") {
            return Err(self.unsupported("for-of"));
        }
        if let Some(ForInit::Var(decl)) = &init {
            self.check_const_initializers(decl)?;
        }
        // Semicolons are never inserted in the head.
        self.expect(T::Semicolon, "`;`")?;

        let test = self.parse_optional_expression(T::Semicolon)?;
        self.expect(T::Semicolon, "`;`")?;
        let update = self.parse_optional_expression(T::RParen)?;
        self.expect(T::RParen, "`)`")?;
        let body = self.parse_loop_body()?;
        Ok(StmtKind::For(self.arena.alloc(For {
            init,
            test,
            update,
            body,
        })))
    }

    /// Parses from the `in`. `init` is what came before it.
    fn parse_for_in(&mut self, init: &ForInit<'a>) -> Result<StmtKind<'a>> {
        let head = match init {
            ForInit::Var(decl) => {
                if !matches!(decl.declarators, [Declarator { init: None, .. }]) {
                    return Err(self.error(ParseErrorKind::InvalidForInDeclaration));
                }
                ForInHead::Var(*decl)
            }
            ForInit::Expr(expr) => ForInHead::Target(self.assignment_target(*expr)?),
        };
        self.advance()?;
        let object = self.parse_expression()?;
        self.expect(T::RParen, "`)`")?;
        let body = self.parse_loop_body()?;
        Ok(StmtKind::ForIn(self.arena.alloc(ForIn {
            head,
            object,
            body,
        })))
    }

    fn parse_for_init(&mut self) -> Result<Option<ForInit<'a>>> {
        let kind = match self.current.kind {
            T::Semicolon => return Ok(None),
            T::Var => VarKind::Var,
            T::Const => VarKind::Const,
            T::Identifier if self.at_let_declaration()? => VarKind::Let,
            _ => return Ok(Some(ForInit::Expr(self.parse_expression()?))),
        };
        self.advance()?;
        Ok(Some(ForInit::Var(self.parse_declarators(kind)?)))
    }

    fn parse_optional_expression(&mut self, end: TokenKind) -> Result<Option<Expr<'a>>> {
        if self.at(end) {
            Ok(None)
        } else {
            self.parse_expression().map(Some)
        }
    }

    fn parse_switch(&mut self) -> Result<StmtKind<'a>> {
        self.advance()?;
        let discriminant = self.parse_parenthesized_head()?;
        self.expect(T::LBrace, "`{`")?;
        self.context.switches += 1;
        let mut cases = Vec::new();
        let mut has_default = false;
        while !self.eat(T::RBrace)? {
            let test = if self.eat(T::Case)? {
                Some(self.parse_expression()?)
            } else if self.at(T::Default) {
                if has_default {
                    return Err(self.error(ParseErrorKind::DuplicateDefault));
                }
                has_default = true;
                self.advance()?;
                None
            } else {
                return Err(self.unexpected(Some("`case`, `default` or `}`")));
            };
            self.expect(T::Colon, "`:`")?;
            let mut body = Vec::new();
            self.parse_statements_until(&mut body, |kind| {
                matches!(kind, T::Case | T::Default | T::RBrace)
            })?;
            cases.push(SwitchCase {
                test,
                body: self.arena.alloc_slice(&body),
            });
        }
        self.context.switches -= 1;
        Ok(StmtKind::Switch {
            discriminant,
            cases: self.arena.alloc_slice(&cases),
        })
    }

    fn parse_break(&mut self) -> Result<StmtKind<'a>> {
        let keyword = self.advance()?.span;
        let label = self.parse_jump_label()?;
        if label.is_none() && self.context.loops == 0 && self.context.switches == 0 {
            return Err(error_at(keyword, ParseErrorKind::BreakOutsideLoopOrSwitch));
        }
        self.expect_semicolon()?;
        Ok(StmtKind::Break(label.map(|(ident, _)| ident)))
    }

    fn parse_continue(&mut self) -> Result<StmtKind<'a>> {
        let keyword = self.advance()?.span;
        let label = self.parse_jump_label()?;
        match label {
            Some((ident, false)) => {
                return Err(error_at(ident.span, ParseErrorKind::ContinueLabelNotLoop));
            }
            None if self.context.loops == 0 => {
                return Err(error_at(keyword, ParseErrorKind::ContinueOutsideLoop));
            }
            _ => {}
        }
        self.expect_semicolon()?;
        Ok(StmtKind::Continue(label.map(|(ident, _)| ident)))
    }

    /// Reads the label after `break` or `continue`, if it is on the same line.
    /// Returns it with whether it belongs to a loop.
    fn parse_jump_label(&mut self) -> Result<Option<(Ident<'a>, bool)>> {
        if !self.at(T::Identifier) || self.current.newline_before {
            return Ok(None);
        }
        let ident = self.parse_identifier()?;
        match self.context.labels.iter().find(|l| l.name == ident.name) {
            Some(label) => Ok(Some((ident, label.is_loop))),
            None => Err(error_at(ident.span, ParseErrorKind::UndefinedLabel)),
        }
    }

    // Functions

    fn parse_function(&mut self, is_declaration: bool) -> Result<&'a Function<'a>> {
        let start = self.advance()?.span.start;
        if self.at(T::Star) {
            return Err(self.unsupported("generators"));
        }
        let name = if is_declaration || self.at(T::Identifier) {
            Some(self.parse_binding()?)
        } else {
            None
        };

        self.parse_function_rest(start, FunctionKind::Normal, name)
    }

    /// Parses from the parameters on. `start` is where the function starts.
    fn parse_function_rest(
        &mut self,
        start: u32,
        kind: FunctionKind,
        name: Option<Ident<'a>>,
    ) -> Result<&'a Function<'a>> {
        self.expect(T::LParen, "`(`")?;
        let mut params = Vec::new();
        while !self.at(T::RParen) {
            if self.at(T::Ellipsis) {
                return Err(self.unsupported("rest parameters"));
            }
            params.push(self.parse_binding()?);
            if self.at(T::Eq) {
                return Err(self.unsupported("default parameters"));
            }
            if !self.at(T::RParen) {
                self.expect(T::Comma, "`,` or `)`")?;
            }
        }
        self.advance()?;

        let (body, strict) = self.parse_function_block()?;
        if strict {
            // The body may have turned strict mode on after these were read.
            for ident in name.iter().chain(&params) {
                check_strict_binding(*ident)?;
            }
        }
        if strict || kind == FunctionKind::Method {
            check_unique_params(&params)?;
        }
        Ok(self.arena.alloc(Function {
            kind,
            name,
            params: self.arena.alloc_slice(&params),
            body,
            strict,
            span: self.span_from(start),
        }))
    }

    /// Parses a braced function body. Returns it with whether it is strict.
    fn parse_function_block(&mut self) -> Result<(FunctionBody<'a>, bool)> {
        self.expect(T::LBrace, "`{`")?;
        let (body, strict) = self.in_function_context(|p| {
            let body = p.parse_body(T::RBrace)?;
            Ok((FunctionBody::Block(body), p.context.strict))
        })?;
        self.advance()?;
        Ok((body, strict))
    }

    fn in_function_context<R>(&mut self, parse: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let context = Context {
            strict: self.context.strict,
            in_function: true,
            ..Context::default()
        };
        let outer = std::mem::replace(&mut self.context, context);
        let result = parse(self);
        self.context = outer;
        result
    }

    /// Parses from the `=>`. `head` is what was read as an expression before it.
    fn parse_arrow_function(&mut self, head: Expr<'a>) -> Result<Expr<'a>> {
        let params = self.arrow_params(head)?;
        self.advance()?;
        let (body, strict) = if self.at(T::LBrace) {
            self.parse_function_block()?
        } else {
            let no_in = self.context.no_in;
            self.in_function_context(|p| {
                p.context.no_in = no_in;
                let body = p.parse_assignment()?;
                Ok((FunctionBody::Expr(body), p.context.strict))
            })?
        };
        if strict {
            for param in params {
                check_strict_binding(*param)?;
            }
        }
        check_unique_params(params)?;
        let function = self.arena.alloc(Function {
            kind: FunctionKind::Arrow,
            name: None,
            params,
            body,
            strict,
            span: self.span_from(head.span.start),
        });
        Ok(self.expr(head.span.start, ExprKind::Function(function)))
    }

    /// Reinterprets an expression as arrow function parameters.
    fn arrow_params(&self, head: Expr<'a>) -> Result<&'a [Ident<'a>]> {
        let exprs = match head.kind {
            ExprKind::Paren(Expr {
                kind: ExprKind::Sequence(exprs),
                ..
            }) => *exprs,
            ExprKind::Paren(expr) => std::slice::from_ref(expr),
            _ => &[head],
        };
        let mut params = Vec::with_capacity(exprs.len());
        for expr in exprs {
            match expr.kind {
                ExprKind::Ident(name) => params.push(Ident {
                    name,
                    span: expr.span,
                }),
                ExprKind::Assign { op: None, .. } => {
                    let feature = ParseErrorKind::Unsupported("default parameters");
                    return Err(error_at(expr.span, feature));
                }
                ExprKind::Object(_) | ExprKind::Array(_) => {
                    let feature = ParseErrorKind::Unsupported("destructuring");
                    return Err(error_at(expr.span, feature));
                }
                _ => return Err(self.unexpected(None)),
            }
        }
        Ok(self.arena.alloc_slice(&params))
    }

    // Expressions

    fn parse_expression(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        let first = self.parse_assignment()?;
        if !self.at(T::Comma) {
            return Ok(first);
        }
        let mut exprs = vec![first];
        while self.eat(T::Comma)? {
            exprs.push(self.parse_assignment()?);
        }
        let exprs = self.arena.alloc_slice(&exprs);
        Ok(self.expr(start, ExprKind::Sequence(exprs)))
    }

    fn parse_assignment(&mut self) -> Result<Expr<'a>> {
        self.nested(Self::parse_assignment_inner)
    }

    fn parse_assignment_inner(&mut self) -> Result<Expr<'a>> {
        if self.at_word("async") {
            let next = self.peek()?;
            if matches!(next.kind, T::Function | T::Identifier) && !next.newline_before {
                return Err(self.unsupported("async functions"));
            }
        }
        let start = self.current.span.start;
        let left = self.parse_conditional()?;
        if self.at(T::Arrow) && !self.current.newline_before {
            return match left.kind {
                ExprKind::Ident(_) | ExprKind::Paren(_) => self.parse_arrow_function(left),
                ExprKind::Call { callee, .. } if callee.kind == ExprKind::Ident("async") => {
                    Err(self.unsupported("async functions"))
                }
                _ => Err(self.unexpected(None)),
            };
        }
        let logical = match self.current.kind {
            T::AmpAmpEq => Some(LogicalOp::And),
            T::PipePipeEq => Some(LogicalOp::Or),
            T::QuestionQuestionEq => Some(LogicalOp::Nullish),
            _ => None,
        };
        if let Some(op) = logical {
            let target = self.assignment_target(left)?;
            self.advance()?;
            let value = self.parse_assignment()?;
            let value = self.arena.alloc(value);
            return Ok(self.expr(start, ExprKind::LogicalAssign { op, target, value }));
        }
        let op = match self.current.kind {
            T::Eq => None,
            T::PlusEq => Some(BinaryOp::Add),
            T::MinusEq => Some(BinaryOp::Sub),
            T::StarEq => Some(BinaryOp::Mul),
            T::SlashEq => Some(BinaryOp::Div),
            T::PercentEq => Some(BinaryOp::Rem),
            T::StarStarEq => Some(BinaryOp::Exp),
            T::ShlEq => Some(BinaryOp::Shl),
            T::ShrEq => Some(BinaryOp::Shr),
            T::UShrEq => Some(BinaryOp::UShr),
            T::AmpEq => Some(BinaryOp::BitAnd),
            T::PipeEq => Some(BinaryOp::BitOr),
            T::CaretEq => Some(BinaryOp::BitXor),
            _ => return Ok(left),
        };
        let target = self.assignment_target(left)?;
        self.advance()?;
        let value = self.parse_assignment()?;
        let value = self.arena.alloc(value);
        Ok(self.expr(start, ExprKind::Assign { op, target, value }))
    }

    fn assignment_target(&self, expr: Expr<'a>) -> Result<Target<'a>> {
        let inner = expr.without_parens();
        let kind = match inner.kind {
            ExprKind::Ident(name) => {
                let span = inner.span;
                let target = Ident { name, span };
                if self.context.strict {
                    check_strict_binding(target)?;
                }
                return Ok(Target::Ident(target));
            }
            ExprKind::Member(member) => return Ok(Target::Member(member)),
            // Not in parentheses, where it is not a pattern.
            ExprKind::Object(_) | ExprKind::Array(_)
                if !matches!(expr.kind, ExprKind::Paren(_)) =>
            {
                ParseErrorKind::Unsupported("destructuring")
            }
            _ => ParseErrorKind::InvalidAssignmentTarget,
        };
        Err(error_at(expr.span, kind))
    }

    fn parse_conditional(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        let test = self.parse_binary()?;
        if !self.eat(T::Question)? {
            return Ok(test);
        }
        let consequent = self.with_in(Self::parse_assignment)?;
        self.expect(T::Colon, "`:`")?;
        let alternate = self.parse_assignment()?;
        let kind = ExprKind::Conditional {
            test: self.arena.alloc(test),
            consequent: self.arena.alloc(consequent),
            alternate: self.arena.alloc(alternate),
        };
        Ok(self.expr(start, kind))
    }

    /// Parses left-associative operators.
    ///
    /// Keeps pending operators on a heap stack. Recursing once per precedence
    /// level would take ten native frames for each level of nesting.
    fn parse_binary(&mut self) -> Result<Expr<'a>> {
        let mut pending: Vec<(Expr<'a>, Infix, u8)> = Vec::new();
        let mut operand = self.parse_unary()?;
        loop {
            let next = infix_operator(self.current.kind, self.context.no_in);
            let precedence = next.map_or(0, |(_, precedence)| precedence);
            while let Some((left, op, _)) = pending.pop_if(|(_, _, p)| *p >= precedence) {
                operand = self.infix_expr(op, left, operand)?;
            }
            let Some((op, _)) = next else {
                return Ok(operand);
            };
            self.advance()?;
            pending.push((operand, op, precedence));
            operand = self.parse_unary()?;
        }
    }

    fn infix_expr(&self, op: Infix, left: Expr<'a>, right: Expr<'a>) -> Result<Expr<'a>> {
        if let Infix::Logical(op) = op {
            let is_nullish = op == LogicalOp::Nullish;
            let mixes = |expr: &Expr<'a>| {
                matches!(expr.kind, ExprKind::Logical { op, .. }
                    if (op == LogicalOp::Nullish) != is_nullish)
            };
            if mixes(&left) || mixes(&right) {
                let span = Span {
                    start: left.span.start,
                    end: right.span.end,
                };
                return Err(error_at(span, ParseErrorKind::MixedNullish));
            }
        }
        let span = Span {
            start: left.span.start,
            end: right.span.end,
        };
        let left = self.arena.alloc(left);
        let right = self.arena.alloc(right);
        let kind = match op {
            Infix::Binary(op) => ExprKind::Binary { op, left, right },
            Infix::Logical(op) => ExprKind::Logical { op, left, right },
        };
        Ok(Expr { kind, span })
    }

    /// Parses a unary expression, including any `**` that follows its operand.
    fn parse_unary(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        let op = match self.current.kind {
            T::Delete => UnaryOp::Delete,
            T::Void => UnaryOp::Void,
            T::Typeof => UnaryOp::Typeof,
            T::Plus => UnaryOp::Plus,
            T::Minus => UnaryOp::Minus,
            T::Tilde => UnaryOp::BitNot,
            T::Bang => UnaryOp::Not,
            _ => {
                let base = self.parse_update()?;
                if !self.eat(T::StarStar)? {
                    return Ok(base);
                }
                let exponent = self.nested(Self::parse_unary)?;
                let kind = ExprKind::Binary {
                    op: BinaryOp::Exp,
                    left: self.arena.alloc(base),
                    right: self.arena.alloc(exponent),
                };
                return Ok(self.expr(start, kind));
            }
        };
        self.advance()?;
        // `-a ** b` reads `a ** b` as the operand, which the grammar forbids.
        let operand_is_unary = is_unary_operator(self.current.kind);
        let operand = self.nested(Self::parse_unary)?;
        if !operand_is_unary && matches!(operand.kind, ExprKind::Binary { .. }) {
            let span = self.span_from(start);
            return Err(error_at(span, ParseErrorKind::UnaryBeforeExponent));
        }
        let is_variable = matches!(operand.without_parens().kind, ExprKind::Ident(_));
        if op == UnaryOp::Delete && self.context.strict && is_variable {
            let kind = ParseErrorKind::DeleteIdentifierInStrictMode;
            return Err(error_at(operand.span, kind));
        }
        let operand = self.arena.alloc(operand);
        Ok(self.expr(start, ExprKind::Unary { op, operand }))
    }

    fn parse_update(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        if let Some(op) = update_operator(self.current.kind) {
            self.advance()?;
            let operand = self.parse_call()?;
            let target = self.assignment_target(operand)?;
            let prefix = true;
            return Ok(self.expr(start, ExprKind::Update { op, prefix, target }));
        }
        let operand = self.parse_call()?;
        match update_operator(self.current.kind) {
            Some(op) if !self.current.newline_before => {
                let target = self.assignment_target(operand)?;
                self.advance()?;
                let prefix = false;
                Ok(self.expr(start, ExprKind::Update { op, prefix, target }))
            }
            _ => Ok(operand),
        }
    }

    fn parse_call(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        let first = if self.at(T::New) {
            self.nested(Self::parse_new)?
        } else {
            self.parse_primary()?
        };
        self.parse_suffixes(start, first, true)
    }

    /// Parses the property accesses and calls that follow `expr`.
    fn parse_suffixes(&mut self, start: u32, expr: Expr<'a>, calls: bool) -> Result<Expr<'a>> {
        let mut expr = expr;
        let mut is_chain = false;
        loop {
            // Not allowed in the callee of `new`.
            let optional = calls && self.eat(T::QuestionDot)?;
            is_chain |= optional;
            let kind = match self.current.kind {
                T::LParen if calls => {
                    let args = self.with_in(Self::parse_arguments)?;
                    let callee = self.arena.alloc(expr);
                    ExprKind::Call {
                        callee,
                        args,
                        optional,
                    }
                }
                T::LBracket => {
                    let key = self.with_in(Self::parse_computed_key)?;
                    ExprKind::Member(Member {
                        object: self.arena.alloc(expr),
                        key: MemberKey::Computed(self.arena.alloc(key)),
                        optional,
                    })
                }
                T::TemplateNoSubstitution | T::TemplateHead if is_chain => {
                    return Err(self.unexpected(None));
                }
                T::TemplateNoSubstitution | T::TemplateHead => {
                    return Err(self.unsupported("tagged templates"));
                }
                T::Dot | T::QuestionDot if !optional => {
                    if self.at(T::QuestionDot) {
                        return Err(self.unexpected(None));
                    }
                    self.advance()?;
                    self.parse_named_member(expr, false)?
                }
                _ if optional => self.parse_named_member(expr, true)?,
                _ => break,
            };
            expr = self.expr(start, kind);
        }
        if is_chain {
            let chain = self.arena.alloc(expr);
            expr = self.expr(start, ExprKind::OptionalChain(chain));
        }
        Ok(expr)
    }

    /// Parses the name after `.` or `?.`.
    fn parse_named_member(&mut self, object: Expr<'a>, optional: bool) -> Result<ExprKind<'a>> {
        let key = MemberKey::Name(self.parse_property_name()?);
        Ok(ExprKind::Member(Member {
            object: self.arena.alloc(object),
            key,
            optional,
        }))
    }

    /// Parses `new` with its callee, which cannot contain a call, and the
    /// arguments that belong to it.
    fn parse_new(&mut self) -> Result<Expr<'a>> {
        let start = self.advance()?.span.start;
        if self.at(T::Dot) {
            return Err(self.unsupported("new.target"));
        }
        let callee_start = self.current.span.start;
        let callee = match self.current.kind {
            T::New => self.nested(Self::parse_new)?,
            T::Import => return Err(self.unexpected(Some("an expression"))),
            _ => self.parse_primary()?,
        };
        let callee = self.parse_suffixes(callee_start, callee, false)?;
        let args = if self.at(T::LParen) {
            self.with_in(Self::parse_arguments)?
        } else {
            &[]
        };
        let callee = self.arena.alloc(callee);
        Ok(self.expr(start, ExprKind::New { callee, args }))
    }

    /// Reads the name after a dot, where reserved words are allowed.
    fn parse_property_name(&mut self) -> Result<Ident<'a>> {
        if self.at(T::PrivateIdentifier) {
            return Err(self.unsupported("private members"));
        }
        let Some(name) = self.current_name() else {
            return Err(self.unexpected(Some("a property name")));
        };
        let span = self.advance()?.span;
        Ok(Ident { name, span })
    }

    /// Returns the current token as a name, if it is an identifier or a
    /// reserved word.
    fn current_name(&self) -> Option<&'a str> {
        let Span { start, end } = self.current.span;
        match &self.current.value {
            TokenValue::Name { name, .. } if !self.at(T::PrivateIdentifier) => {
                Some(self.alloc_name(name.clone()))
            }
            _ => {
                let text = &self.source[start as usize..end as usize];
                (TokenKind::from_reserved_word(text) == Some(self.current.kind)).then_some(text)
            }
        }
    }

    fn parse_computed_key(&mut self) -> Result<Expr<'a>> {
        self.advance()?;
        let key = self.parse_expression()?;
        self.expect(T::RBracket, "`]`")?;
        Ok(key)
    }

    fn parse_array(&mut self) -> Result<ExprKind<'a>> {
        self.advance()?;
        let mut elements = Vec::new();
        while !self.at(T::RBracket) {
            if self.eat(T::Comma)? {
                elements.push(None);
                continue;
            }
            if self.at(T::Ellipsis) {
                return Err(self.unsupported("spread"));
            }
            elements.push(Some(self.parse_assignment()?));
            if !self.at(T::RBracket) {
                self.expect(T::Comma, "`,` or `]`")?;
            }
        }
        self.advance()?;
        Ok(ExprKind::Array(self.arena.alloc_slice(&elements)))
    }

    // Object literals

    fn parse_object(&mut self) -> Result<ExprKind<'a>> {
        self.advance()?;
        let mut properties: Vec<Property<'a>> = Vec::new();
        let mut has_prototype = false;
        while !self.at(T::RBrace) {
            let start = self.current.span;
            let property = self.parse_property()?;
            if property.kind == PropertyKind::Prototype {
                if has_prototype {
                    return Err(error_at(start, ParseErrorKind::DuplicatePrototype));
                }
                has_prototype = true;
            }
            properties.push(property);
            if !self.at(T::RBrace) {
                self.expect(T::Comma, "`,` or `}`")?;
            }
        }
        self.advance()?;
        Ok(ExprKind::Object(self.arena.alloc_slice(&properties)))
    }

    fn parse_property(&mut self) -> Result<Property<'a>> {
        match self.current.kind {
            T::Ellipsis => return Err(self.unsupported("spread")),
            T::Star => return Err(self.unsupported("generators")),
            _ => {}
        }
        let start = self.current.span.start;
        for (word, kind) in [
            ("get", Some(PropertyKind::Getter)),
            ("set", Some(PropertyKind::Setter)),
            ("async", None),
        ] {
            // Otherwise the word itself is the name of the property.
            if !self.at_word(word)
                || matches!(
                    self.peek()?.kind,
                    T::Comma | T::Colon | T::LParen | T::RBrace | T::Eq
                )
            {
                continue;
            }
            let Some(kind) = kind else {
                return Err(self.unsupported("async functions"));
            };
            self.advance()?;
            let key = self.parse_property_key()?;
            let function = self.parse_function_rest(start, FunctionKind::Method, None)?;
            let expected = usize::from(kind == PropertyKind::Setter);
            if function.params.len() != expected {
                return Err(error_at(function.span, ParseErrorKind::AccessorParameters));
            }
            let value = self.expr(start, ExprKind::Function(function));
            return Ok(Property { kind, key, value });
        }

        let is_identifier = self.at(T::Identifier);
        let key = self.parse_property_key()?;
        let key_span = self.span_from(start);
        let mut kind = PropertyKind::Value;
        let value = match self.current.kind {
            T::LParen => {
                let function = self.parse_function_rest(start, FunctionKind::Method, None)?;
                self.expr(start, ExprKind::Function(function))
            }
            T::Colon => {
                self.advance()?;
                let is_proto = match key {
                    PropertyKey::Name(name) => name == "__proto__",
                    PropertyKey::String(name) => {
                        name.iter().copied().eq("__proto__".encode_utf16())
                    }
                    _ => false,
                };
                if is_proto {
                    kind = PropertyKind::Prototype;
                }
                self.parse_assignment()?
            }
            T::Eq if is_identifier => return Err(self.unsupported("destructuring")),
            _ => {
                let PropertyKey::Name(name) = key else {
                    return Err(self.unexpected(Some("`:`")));
                };
                if !is_identifier {
                    return Err(self.unexpected(Some("`:`")));
                }
                let span = key_span;
                if self.context.strict {
                    check_not_strict_reserved(Ident { name, span })?;
                }
                let kind = ExprKind::Ident(name);
                Expr { kind, span }
            }
        };
        Ok(Property { kind, key, value })
    }

    fn parse_property_key(&mut self) -> Result<PropertyKey<'a>> {
        if let Some(name) = self.current_name() {
            self.advance()?;
            return Ok(PropertyKey::Name(name));
        }
        match self.current.kind {
            T::LBracket => {
                self.advance()?;
                let key = self.parse_assignment()?;
                self.expect(T::RBracket, "`]`")?;
                Ok(PropertyKey::Computed(self.arena.alloc(key)))
            }
            T::String | T::Number => {
                self.check_legacy_literal()?;
                match self.advance()?.value {
                    TokenValue::String { value, .. } => {
                        Ok(PropertyKey::String(self.arena.alloc_slice(&value)))
                    }
                    TokenValue::Number { value, .. } => Ok(PropertyKey::Number(value)),
                    _ => unreachable!("these tokens carry a value"),
                }
            }
            T::BigInt => Err(self.unsupported("BigInt")),
            T::PrivateIdentifier => Err(self.unexpected(None)),
            _ => Err(self.unexpected(Some("a property name"))),
        }
    }

    /// Rejects literals such as `010` and `'\1'` in strict mode.
    fn check_legacy_literal(&self) -> Result<()> {
        let legacy = matches!(
            self.current.value,
            TokenValue::Number { legacy: true, .. } | TokenValue::String { legacy: true, .. }
        );
        if legacy && self.context.strict {
            return Err(self.error(ParseErrorKind::LegacyOctalInStrictMode));
        }
        Ok(())
    }

    fn parse_arguments(&mut self) -> Result<&'a [Expr<'a>]> {
        self.advance()?;
        let mut args = Vec::new();
        while !self.at(T::RParen) {
            if self.at(T::Ellipsis) {
                return Err(self.unsupported("spread"));
            }
            args.push(self.parse_assignment()?);
            if !self.at(T::RParen) {
                self.expect(T::Comma, "`,` or `)`")?;
            }
        }
        self.advance()?;
        Ok(self.arena.alloc_slice(&args))
    }

    fn parse_primary(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        self.check_legacy_literal()?;
        let kind = match self.current.kind {
            T::Identifier => ExprKind::Ident(self.parse_identifier()?.name),
            T::Number | T::String | T::Null | T::True | T::False => {
                let token = self.advance()?;
                match token.value {
                    TokenValue::Number { value, .. } => ExprKind::Number(value),
                    TokenValue::String { value, .. } => {
                        ExprKind::String(self.arena.alloc_slice(&value))
                    }
                    _ if token.kind == T::Null => ExprKind::Null,
                    _ => ExprKind::Bool(token.kind == T::True),
                }
            }
            T::LParen => return self.with_in(Self::parse_paren),
            T::Function => ExprKind::Function(self.parse_function(false)?),
            T::Slash | T::SlashEq => {
                // Read it again so that a malformed one is a syntax error.
                self.lexer.relex_regexp(&self.current)?;
                return Err(self.unsupported("regular expressions"));
            }
            T::BigInt => return Err(self.unsupported("BigInt")),
            T::TemplateNoSubstitution | T::TemplateHead => {
                return Err(self.unsupported("template literals"));
            }
            T::LBrace => self.with_in(Self::parse_object)?,
            T::LBracket => self.with_in(Self::parse_array)?,
            T::This => {
                self.advance()?;
                ExprKind::This
            }
            T::Class => return Err(self.unsupported("classes")),
            T::Import => return Err(self.unsupported("import")),
            T::Super => return Err(self.unsupported("super")),
            _ => return Err(self.unexpected(Some("an expression"))),
        };
        Ok(self.expr(start, kind))
    }

    /// Parses a parenthesized expression or arrow function parameters.
    ///
    /// `()` and `(a,)` are valid only as parameters. For those this checks that
    /// `=>` follows, and [`Self::parse_assignment`] does the rest.
    fn parse_paren(&mut self) -> Result<Expr<'a>> {
        let start = self.advance()?.span.start;
        let mut exprs = Vec::new();
        let mut only_params = true;
        while !self.at(T::RParen) {
            if self.at(T::Ellipsis) {
                return Err(self.unsupported("rest parameters"));
            }
            exprs.push(self.parse_assignment()?);
            only_params = self.eat(T::Comma)?;
            if !only_params {
                break;
            }
        }
        let inner = match exprs[..] {
            [expr] => expr,
            [] => self.expr(start, ExprKind::Sequence(&[])),
            [first, ..] => {
                let exprs = self.arena.alloc_slice(&exprs);
                self.expr(first.span.start, ExprKind::Sequence(exprs))
            }
        };
        self.expect(T::RParen, "`)`")?;
        if only_params && !self.at(T::Arrow) {
            return Err(self.unexpected(Some("`=>`")));
        }
        let inner = self.arena.alloc(inner);
        Ok(self.expr(start, ExprKind::Paren(inner)))
    }
}

fn error_at(span: Span, kind: ParseErrorKind) -> ParseError {
    ParseError { kind, span }
}

fn check_not_strict_reserved(ident: Ident<'_>) -> Result<()> {
    let reserved = matches!(
        ident.name,
        "implements"
            | "interface"
            | "let"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "yield"
    );
    if reserved {
        return Err(error_at(ident.span, ParseErrorKind::ReservedInStrictMode));
    }
    Ok(())
}

fn check_strict_binding(ident: Ident<'_>) -> Result<()> {
    check_not_strict_reserved(ident)?;
    if matches!(ident.name, "eval" | "arguments") {
        let kind = ParseErrorKind::EvalOrArgumentsInStrictMode;
        return Err(error_at(ident.span, kind));
    }
    Ok(())
}

fn check_unique_params(params: &[Ident<'_>]) -> Result<()> {
    let mut seen = HashSet::new();
    match params.iter().find(|param| !seen.insert(param.name)) {
        Some(param) => Err(error_at(param.span, ParseErrorKind::DuplicateParameter)),
        None => Ok(()),
    }
}

fn is_unary_operator(kind: TokenKind) -> bool {
    matches!(
        kind,
        T::Delete | T::Void | T::Typeof | T::Plus | T::Minus | T::Tilde | T::Bang
    )
}

fn update_operator(kind: TokenKind) -> Option<UpdateOp> {
    match kind {
        T::PlusPlus => Some(UpdateOp::Increment),
        T::MinusMinus => Some(UpdateOp::Decrement),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Infix {
    Binary(BinaryOp),
    Logical(LogicalOp),
}

/// Returns a left-associative operator with its precedence.
fn infix_operator(kind: TokenKind, no_in: bool) -> Option<(Infix, u8)> {
    let (op, precedence) = match kind {
        T::PipePipe => return Some((Infix::Logical(LogicalOp::Or), 1)),
        T::QuestionQuestion => return Some((Infix::Logical(LogicalOp::Nullish), 1)),
        T::AmpAmp => return Some((Infix::Logical(LogicalOp::And), 2)),
        T::Pipe => (BinaryOp::BitOr, 3),
        T::Caret => (BinaryOp::BitXor, 4),
        T::Amp => (BinaryOp::BitAnd, 5),
        T::EqEq => (BinaryOp::Eq, 6),
        T::BangEq => (BinaryOp::NotEq, 6),
        T::EqEqEq => (BinaryOp::StrictEq, 6),
        T::BangEqEq => (BinaryOp::StrictNotEq, 6),
        T::Lt => (BinaryOp::Lt, 7),
        T::LtEq => (BinaryOp::LtEq, 7),
        T::Gt => (BinaryOp::Gt, 7),
        T::GtEq => (BinaryOp::GtEq, 7),
        T::Instanceof => (BinaryOp::Instanceof, 7),
        T::In if !no_in => (BinaryOp::In, 7),
        T::Shl => (BinaryOp::Shl, 8),
        T::Shr => (BinaryOp::Shr, 8),
        T::UShr => (BinaryOp::UShr, 8),
        T::Plus => (BinaryOp::Add, 9),
        T::Minus => (BinaryOp::Sub, 9),
        T::Star => (BinaryOp::Mul, 10),
        T::Slash => (BinaryOp::Div, 10),
        T::Percent => (BinaryOp::Rem, 10),
        _ => return None,
    };
    Some((Infix::Binary(op), precedence))
}
