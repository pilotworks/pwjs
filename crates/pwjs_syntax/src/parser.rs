use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;

use crate::ast::*;
use crate::lexer::{LexError, LexErrorKind, Lexer};
use crate::regexp::{RegExp, RegExpFlags};
use crate::source::SourceText;
use crate::stack;
use crate::token::{Span, Token, TokenKind, TokenValue};

mod modules;

pub use modules::parse_module;

use TokenKind as T;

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
    MissingInitializer,
    MisplacedUsing,
    LetInLexicalDeclaration,
    UnaryBeforeExponent,
    ReservedInStrictMode,
    WithInStrictMode,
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
    InvalidPattern,
    RestNotLast,
    UseStrictWithComplexParams,
    NewlineAfterThrow,
    UndefinedLabel,
    ContinueLabelNotLoop,
    ReturnOutsideFunction,
    BreakOutsideLoopOrSwitch,
    ContinueOutsideLoop,
    FunctionInStatementPosition,
    ClassInStatementPosition,
    SuperNotAllowed,
    NewTargetOutsideFunction,
    ArgumentsInInitializer,
    AwaitInStaticBlock,
    /// `yield` or `await` as a name, where it is a keyword.
    ReservedInFlow,
    /// `yield` or `await` in a list of parameters.
    SuspendInParams,
    ForAwaitOutsideAsync,
    ModuleSyntaxInScript,
    /// A string with half of a surrogate pair.
    InvalidModuleName,
    InvalidExport,
    DuplicateExport,
    UndeclaredExport,
    DuplicateAttribute,
    InvalidRegExp,
    DuplicateConstructor,
    InvalidDecorator,
    InvalidConstructor,
    InvalidMemberName,
    DeletePrivateMember,
    /// Reported by scope analysis.
    UndeclaredPrivateName,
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
            MisplacedUsing => "`using` is not allowed here",
            MissingInitializer => "missing initializer in declaration",
            LetInLexicalDeclaration => "`let` is not a valid name in a lexical declaration",
            UnaryBeforeExponent => "parenthesize the unary expression before `**`",
            WithInStrictMode => "`with` is not allowed in strict mode",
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
            InvalidPattern => "invalid destructuring pattern",
            RestNotLast => "a rest element must be the last one, without a comma after it",
            UseStrictWithComplexParams => {
                "`use strict` is not allowed in a function whose parameters are not just names"
            }
            NewlineAfterThrow => "the value of `throw` must be on the same line",
            UndefinedLabel => "undefined label",
            ContinueLabelNotLoop => "`continue` label does not belong to a loop",
            ReturnOutsideFunction => "`return` outside a function",
            BreakOutsideLoopOrSwitch => "`break` outside a loop or switch",
            ContinueOutsideLoop => "`continue` outside a loop",
            FunctionInStatementPosition => "function declaration not allowed here",
            ClassInStatementPosition => "class declaration not allowed here",
            SuperNotAllowed => "`super` is not allowed here",
            NewTargetOutsideFunction => "`new.target` outside a function",
            ArgumentsInInitializer => {
                "`arguments` is not allowed in a field or static block of a class"
            }
            ReservedInFlow => "`yield` and `await` are not names in this kind of function",
            SuspendInParams => "`yield` and `await` are not allowed in parameters",
            ForAwaitOutsideAsync => "`for await` outside an async function",
            ModuleSyntaxInScript => {
                "`import` and `export` are only allowed at the top level of a module"
            }
            InvalidModuleName => "this name has half of a surrogate pair",
            InvalidExport => "only variables can be exported without `from`",
            DuplicateExport => "the module already exports this name",
            UndeclaredExport => "the module does not declare this variable",
            DuplicateAttribute => "duplicate import attribute",
            InvalidRegExp => "invalid regular expression",
            AwaitInStaticBlock => "`await` is not allowed in a static block",
            InvalidDecorator => "a decorator is not allowed here",
            DuplicateConstructor => "a class can only have one constructor",
            InvalidConstructor => {
                "the constructor of a class cannot be a field, getter, setter or generator"
            }
            InvalidMemberName => "a class member cannot have this name",
            DeletePrivateMember => "cannot delete a private member",
            UndeclaredPrivateName => "private name is not declared in a class around this",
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
pub fn parse_script<'a>(
    arena: &'a Arena,
    source: impl Into<SourceText<'a>>,
) -> Result<Program<'a>> {
    parse_eval(arena, source, Rules::default(), false)
}

/// Parses `source` for `eval`. `rules` and `strict` are those of the code around the call.
pub fn parse_eval<'a>(
    arena: &'a Arena,
    source: impl Into<SourceText<'a>>,
    rules: Rules,
    strict: bool,
) -> Result<Program<'a>> {
    let source = source.into();
    stack::enter(|| {
        let mut parser = Parser::new(arena, source)?;
        parser.context.rules = rules;
        parser.context.strict = strict;
        let body = parser.parse_body(T::Eof)?;
        // The end of a script is not the end of its variables.
        parser.check_no_using(body)?;
        let strict = parser.context.strict;
        Ok(Program { body, strict })
    })
}

/// Parses `source` as a function expression, for functions created from strings. Nothing
/// may follow it.
pub fn parse_function_expression<'a>(
    arena: &'a Arena,
    source: impl Into<SourceText<'a>>,
) -> Result<Program<'a>> {
    let source = source.into();
    stack::enter(|| {
        let mut parser = Parser::new(arena, source)?;
        let start = parser.current.span.start;
        let expr = parser.parse_primary()?;
        let ExprKind::Function(function) = expr.kind else {
            return Err(parser.unexpected(None));
        };
        if !parser.at(T::Eof) {
            return Err(parser.unexpected(Some("the end of the function")));
        }
        // Code in the function cannot use the name.
        let function = arena.alloc(Function {
            name: None,
            ..*function
        });
        let kind = StmtKind::Expr(Expr {
            kind: ExprKind::Function(function),
            ..expr
        });
        let span = parser.span_from(start);
        Ok(Program {
            body: arena.alloc_slice(&[Stmt { kind, span }]),
            strict: false,
        })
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
    /// Something in the expression just parsed that is only valid if it turns out
    /// to be a pattern, such as `{ a = 1 }`.
    pattern_only: Option<ParseError>,
    /// Where the `...` elements start that have a comma after them. That is fine
    /// in a literal, but not in a pattern.
    rest_with_comma: Vec<u32>,
    /// Where the last `yield` or `await` expression of the current function started, and
    /// the last use of `await` as a name. Neither can be in the parameters of an arrow
    /// function, which are read as an expression first.
    last_suspend: Option<u32>,
    last_await_name: Option<u32>,
    /// Where `async (` turned out to be a call.
    async_calls: HashSet<u32>,
    /// The decorators before `export`, for the class after it.
    pending_decorators: &'a [Expr<'a>],
    is_module: bool,
    has_top_level_await: bool,
    context: Context<'a>,
}

/// State that every function starts afresh.
#[derive(Default, Clone)]
struct Context<'a> {
    strict: bool,
    /// Decides whether `yield` and `await` are keywords.
    flow: Flow,
    in_params: bool,
    in_function: bool,
    loops: u32,
    switches: u32,
    labels: Vec<Label<'a>>,
    /// Set in a function with parameters that are not just names.
    complex_params: bool,
    /// Set in the head of a `for`, where `in` is not an operator.
    no_in: bool,
    /// Whether a label may be in front of a function. That is only so where the function
    /// could also be on its own.
    allows_labeled_function: bool,
    rules: Rules,
}

impl Rules {
    /// The rules of the innermost function that is not an arrow function count.
    fn of_function(kind: FunctionKind) -> Self {
        Self {
            new_target: true,
            super_property: kind != FunctionKind::Normal,
            super_call: kind == FunctionKind::DerivedConstructor,
            ..Self::default()
        }
    }
}

#[derive(Clone)]
struct Label<'a> {
    name: &'a str,
    is_loop: bool,
}

/// Whether the token is a contextual keyword.
fn is_word(token: &Token<'_>, word: &str) -> bool {
    matches!(&token.value, TokenValue::Name { name, escaped: false }
        if token.kind == T::Identifier && name == word)
}

impl<'a> Parser<'a> {
    fn new(arena: &'a Arena, source: SourceText<'a>) -> Result<Self> {
        Self::with_lexer(arena, Lexer::new(source)?, source.text)
    }

    fn with_lexer(arena: &'a Arena, lexer: Lexer<'a>, source: &'a str) -> Result<Self> {
        let mut lexer = lexer;
        let current = lexer.next_token()?;
        Ok(Self {
            arena,
            source,
            lexer,
            current,
            prev_end: 0,
            pattern_only: None,
            pending_decorators: &[],
            rest_with_comma: Vec::new(),
            last_suspend: None,
            last_await_name: None,
            async_calls: HashSet::new(),
            is_module: false,
            has_top_level_await: false,
            context: Context::default(),
        })
    }

    // Tokens

    fn at(&self, kind: TokenKind) -> bool {
        self.current.kind == kind
    }

    /// Whether the current token is this contextual word, written literally.
    fn at_word(&self, word: &str) -> bool {
        is_word(&self.current, word)
    }

    fn is_import_meta(&self) -> Result<bool> {
        let mut lexer = self.lexer.clone();
        Ok(lexer.next_token()?.kind == T::Dot && is_word(&lexer.next_token()?, "meta"))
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
        if stack::is_exhausted() {
            return Err(self.error(ParseErrorKind::TooDeep));
        }
        parse(self)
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
        if self.context.rules.no_await && ident.name == "await" {
            return Err(error_at(ident.span, ParseErrorKind::AwaitInStaticBlock));
        }
        self.check_flow_name(ident)?;
        Ok(ident)
    }

    fn check_flow_name(&mut self, ident: Ident<'a>) -> Result<()> {
        let flow = self.context.flow;
        let is_reserved = match ident.name {
            "yield" => flow.is_generator(),
            "await" => {
                self.last_await_name = Some(ident.span.start);
                flow.is_async() || self.is_module
            }
            _ => false,
        };
        if is_reserved {
            return Err(error_at(ident.span, ParseErrorKind::ReservedInFlow));
        }
        Ok(())
    }

    /// Checks a name that refers to a variable.
    fn check_reference(&self, ident: Ident<'a>) -> Result<()> {
        if self.context.rules.no_arguments && ident.name == "arguments" {
            return Err(error_at(ident.span, ParseErrorKind::ArgumentsInInitializer));
        }
        Ok(())
    }

    /// Reads the name of a new variable, parameter or function.
    fn parse_binding(&mut self) -> Result<Ident<'a>> {
        let ident = self.parse_identifier()?;
        if self.context.strict {
            check_strict_binding(ident)?;
        }
        Ok(ident)
    }

    /// Parses what a declaration or parameter binds.
    fn parse_binding_pattern(&mut self) -> Result<Pattern<'a>> {
        match self.current.kind {
            T::LBracket => self.nested(Self::parse_array_pattern),
            T::LBrace => self.nested(Self::parse_object_pattern),
            _ => Ok(Pattern::Ident(self.parse_binding()?)),
        }
    }

    fn parse_binding_element(&mut self) -> Result<PatternElement<'a>> {
        let target = self.parse_binding_pattern()?;
        let default = if self.eat(T::Eq)? {
            Some(self.with_in(Self::parse_assignment)?)
        } else {
            None
        };
        Ok(PatternElement { target, default })
    }

    fn parse_array_pattern(&mut self) -> Result<Pattern<'a>> {
        let start = self.advance()?.span.start;
        let mut elements = Vec::new();
        let mut rest = None;
        while !self.at(T::RBracket) {
            if self.eat(T::Comma)? {
                elements.push(None);
                continue;
            }
            if self.eat(T::Ellipsis)? {
                rest = Some(self.parse_binding_pattern()?);
                if !self.at(T::RBracket) {
                    return Err(self.error(ParseErrorKind::RestNotLast));
                }
                break;
            }
            elements.push(Some(self.parse_binding_element()?));
            if !self.at(T::RBracket) {
                self.expect(T::Comma, "`,` or `]`")?;
            }
        }
        self.advance()?;
        Ok(Pattern::Array(self.arena.alloc(ArrayPattern {
            elements: self.arena.alloc_slice(&elements),
            rest,
            span: self.span_from(start),
        })))
    }

    fn parse_object_pattern(&mut self) -> Result<Pattern<'a>> {
        let start = self.advance()?.span.start;
        let mut properties = Vec::new();
        let mut rest = None;
        while !self.at(T::RBrace) {
            if self.eat(T::Ellipsis)? {
                rest = Some(Pattern::Ident(self.parse_binding()?));
                if !self.at(T::RBrace) {
                    return Err(self.error(ParseErrorKind::RestNotLast));
                }
                break;
            }
            // `{ a }` is short for `{ a: a }`.
            let shorthand = if self.at(T::Identifier) && self.peek()?.kind != T::Colon {
                Some(self.parse_binding_element()?)
            } else {
                None
            };
            let (key, element) = match shorthand {
                Some(element) => {
                    let name = element.target.as_ident().expect("it starts with a name");
                    (PropertyKey::Name(name.name), element)
                }
                None => {
                    let key = self.with_in(Self::parse_property_key)?;
                    self.expect(T::Colon, "`:`")?;
                    (key, self.parse_binding_element()?)
                }
            };
            properties.push(PatternProperty { key, element });
            if !self.at(T::RBrace) {
                self.expect(T::Comma, "`,` or `}`")?;
            }
        }
        self.advance()?;
        Ok(Pattern::Object(self.arena.alloc(ObjectPattern {
            properties: self.arena.alloc_slice(&properties),
            rest,
            span: self.span_from(start),
        })))
    }

    // Expressions that turn out to be patterns

    /// Reinterprets an expression as a pattern: as parameters of an arrow function
    /// if `binds` is set, otherwise as the target of an assignment.
    fn to_pattern(&self, expr: &Expr<'a>, binds: bool) -> Result<Pattern<'a>> {
        let invalid = || Err(error_at(expr.span, ParseErrorKind::InvalidPattern));
        match expr.kind {
            ExprKind::Array(elements) => {
                let mut patterns = Vec::new();
                let mut rest = None;
                for (i, element) in elements.iter().enumerate() {
                    let Some(element) = element else {
                        patterns.push(None);
                        continue;
                    };
                    if let ExprKind::Spread(target) = element.kind {
                        self.check_rest(element, i + 1 == elements.len())?;
                        rest = Some(self.to_pattern(target, binds)?);
                    } else {
                        patterns.push(Some(self.to_pattern_element(element, binds)?));
                    }
                }
                Ok(Pattern::Array(self.arena.alloc(ArrayPattern {
                    elements: self.arena.alloc_slice(&patterns),
                    rest,
                    span: expr.span,
                })))
            }
            ExprKind::Object(properties) => {
                let mut patterns = Vec::new();
                let mut rest = None;
                for (i, property) in properties.iter().enumerate() {
                    let Property { kind, key, value } = property;
                    let element = match kind {
                        PropertyKind::Spread => {
                            self.check_rest(value, i + 1 == properties.len())?;
                            let target = self.to_pattern(value, binds)?;
                            if matches!(target, Pattern::Array(_) | Pattern::Object(_)) {
                                return invalid();
                            }
                            rest = Some(target);
                            continue;
                        }
                        PropertyKind::Getter | PropertyKind::Setter => return invalid(),
                        PropertyKind::Value | PropertyKind::Prototype | PropertyKind::Default => {
                            self.to_pattern_element(value, binds)?
                        }
                    };
                    let key = *key;
                    patterns.push(PatternProperty { key, element });
                }
                Ok(Pattern::Object(self.arena.alloc(ObjectPattern {
                    properties: self.arena.alloc_slice(&patterns),
                    rest,
                    span: expr.span,
                })))
            }
            ExprKind::Ident(name) => {
                let span = expr.span;
                let name = Ident { name, span };
                if self.context.strict {
                    check_strict_binding(name)?;
                }
                Ok(Pattern::Ident(name))
            }
            ExprKind::Member(member) if !binds => Ok(Pattern::Member(member)),
            // Parentheses are fine around a name or member.
            ExprKind::Paren(_) if !binds => match self.assignment_target(*expr)? {
                Target::Ident(name) => Ok(Pattern::Ident(name)),
                target if is_invalid(&target) => invalid(),
                Target::Member(member) => Ok(Pattern::Member(member)),
            },
            _ => invalid(),
        }
    }

    fn to_pattern_element(&self, expr: &Expr<'a>, binds: bool) -> Result<PatternElement<'a>> {
        let (target, default) = match expr.kind {
            ExprKind::Assign {
                op: None,
                target,
                value,
            } => match target {
                Target::Member(_) if binds || is_invalid(&target) => {
                    return Err(error_at(expr.span, ParseErrorKind::InvalidPattern));
                }
                Target::Ident(name) if binds && name.span.start != expr.span.start => {
                    // `(a) = 1`
                    return Err(error_at(expr.span, ParseErrorKind::InvalidPattern));
                }
                Target::Ident(name) => (Pattern::Ident(name), Some(*value)),
                Target::Member(member) => (Pattern::Member(member), Some(*value)),
            },
            ExprKind::AssignPattern { pattern, value } => {
                if binds {
                    self.check_binds(pattern)?;
                }
                (*pattern, Some(*value))
            }
            _ => (self.to_pattern(expr, binds)?, None),
        };
        Ok(PatternElement { target, default })
    }

    /// Rejects what an assignment allows but a declaration does not. Only needed
    /// for patterns that were already converted.
    fn check_binds(&self, pattern: &Pattern<'a>) -> Result<()> {
        match pattern {
            Pattern::Ident(name) => {
                // Only a name in parentheses has something else in front of it.
                let before = self.source[..name.span.start as usize].trim_end();
                if before.ends_with('(') {
                    return Err(error_at(name.span, ParseErrorKind::InvalidPattern));
                }
                Ok(())
            }
            Pattern::Member(_) => Err(error_at(pattern.span(), ParseErrorKind::InvalidPattern)),
            Pattern::Array(array) => {
                for element in array.elements.iter().flatten() {
                    self.check_binds(&element.target)?;
                }
                array.rest.map_or(Ok(()), |rest| self.check_binds(&rest))
            }
            Pattern::Object(object) => {
                for property in object.properties {
                    self.check_binds(&property.element.target)?;
                }
                object.rest.map_or(Ok(()), |rest| self.check_binds(&rest))
            }
        }
    }

    fn check_rest(&self, element: &Expr<'a>, is_last: bool) -> Result<()> {
        if is_last && !self.rest_with_comma.contains(&element.span.start) {
            return Ok(());
        }
        Err(error_at(element.span, ParseErrorKind::RestNotLast))
    }

    /// Whether `expr` is a literal that can be read as a pattern.
    fn is_pattern(expr: &Expr<'a>) -> bool {
        matches!(expr.kind, ExprKind::Array(_) | ExprKind::Object(_))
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
            if text == "use strict" {
                if self.context.complex_params {
                    return Err(error_at(token, ParseErrorKind::UseStrictWithComplexParams));
                }
                self.context.strict = true;
            }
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
                let function = self.nested(|p| p.parse_function(true, true))?;
                StmtKind::Function(function)
            }
            T::Const => {
                self.advance()?;
                self.parse_lexical_declaration(VarKind::Const)?
            }
            T::Identifier if self.at_async_function()? => {
                StmtKind::Function(self.nested(|p| p.parse_function(true, true))?)
            }
            T::Identifier if self.at_let_declaration()? => {
                self.advance()?;
                self.parse_lexical_declaration(VarKind::Let)?
            }
            T::Identifier if self.at_using()?.is_some() => {
                let kind = self.eat_using()?.expect("just checked");
                self.parse_lexical_declaration(kind)?
            }
            T::Class | T::At => StmtKind::Class(self.nested(|p| p.parse_class(true))?),
            _ => {
                self.context.allows_labeled_function = true;
                return self.parse_statement();
            }
        };
        Ok(Stmt {
            kind,
            span: self.span_from(start),
        })
    }

    fn at_async_function(&self) -> Result<bool> {
        if !self.at_word("async") {
            return Ok(false);
        }
        let next = self.peek()?;
        Ok(next.kind == T::Function && !next.newline_before)
    }

    /// `let` is also a valid identifier in sloppy mode.
    fn at_let_declaration(&self) -> Result<bool> {
        Ok(self.at_word("let")
            && matches!(
                self.peek()?.kind,
                T::Identifier | T::EscapedKeyword | T::LBracket | T::LBrace
            ))
    }

    /// Whether a `using` or `await using` declaration starts here. Both words are also valid
    /// names, so what follows decides.
    fn at_using(&self) -> Result<Option<VarKind>> {
        let is_name = |token: &Token<'a>| {
            // `in` and `instanceof` are not names, so this is no expression.
            matches!(token.kind, T::Identifier | T::EscapedKeyword) && !token.newline_before
        };
        let next = self.peek()?;
        if self.at_word("using") {
            return Ok(is_name(&next).then_some(VarKind::Using));
        }
        if !self.at_word("await") || !self.context.flow.is_async() || !is_name(&next) {
            return Ok(None);
        }
        let mut lexer = self.lexer.clone();
        let using = lexer.next_token()?;
        let is_using = is_word(&using, "using");
        Ok((is_using && is_name(&lexer.next_token()?)).then_some(VarKind::AwaitUsing))
    }

    /// Consumes the words in front of the names.
    fn eat_using(&mut self) -> Result<Option<VarKind>> {
        let kind = self.at_using()?;
        if kind == Some(VarKind::AwaitUsing) {
            self.note_suspend()?;
            self.has_top_level_await |= !self.context.in_function;
            self.advance()?;
        }
        if kind.is_some() {
            self.advance()?;
        }
        Ok(kind)
    }

    /// Fails if one of the statements itself is a `using` declaration.
    fn check_no_using(&self, stmts: &[Stmt<'a>]) -> Result<()> {
        let is_using =
            |stmt: &&Stmt<'a>| matches!(stmt.kind, StmtKind::Var(decl) if decl.kind.is_using());
        match stmts.iter().find(is_using) {
            Some(stmt) => Err(error_at(stmt.span, ParseErrorKind::MisplacedUsing)),
            None => Ok(()),
        }
    }

    fn parse_lexical_declaration(&mut self, kind: VarKind) -> Result<StmtKind<'a>> {
        let decl = self.parse_declarators(kind)?;
        self.check_initializers(&decl)?;
        self.expect_semicolon()?;
        Ok(StmtKind::Var(decl))
    }

    /// Parses what follows `var`, `let` or `const`.
    fn parse_declarators(&mut self, kind: VarKind) -> Result<VarDecl<'a>> {
        let mut declarators = Vec::new();
        loop {
            let target = if kind.is_using() {
                Pattern::Ident(self.parse_binding()?)
            } else {
                self.parse_binding_pattern()?
            };
            if kind != VarKind::Var {
                let mut names = Vec::new();
                target.for_each_name(&mut |name| names.push(name));
                if let Some(name) = names.iter().find(|name| name.name == "let") {
                    return Err(error_at(name.span, ParseErrorKind::LetInLexicalDeclaration));
                }
            }
            let init = if self.eat(T::Eq)? {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            declarators.push(Declarator { target, init });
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
    fn check_initializers(&self, decl: &VarDecl<'a>) -> Result<()> {
        let needs_one = |declarator: &&Declarator<'a>| {
            !matches!(decl.kind, VarKind::Var | VarKind::Let)
                || declarator.target.as_ident().is_none()
        };
        let mut missing = decl.declarators.iter().filter(|d| d.init.is_none());
        match missing.find(needs_one) {
            Some(declarator) => {
                let kind = ParseErrorKind::MissingInitializer;
                Err(error_at(declarator.target.span(), kind))
            }
            None => Ok(()),
        }
    }

    fn parse_statement(&mut self) -> Result<Stmt<'a>> {
        // A declaration is not allowed here, and `let[a]` must not pass for an
        // expression.
        if self.at_word("let") && self.peek()?.kind == T::LBracket {
            return Err(self.unexpected(None));
        }
        if self.at_async_function()? {
            return Err(self.error(ParseErrorKind::FunctionInStatementPosition));
        }
        let start = self.current.span.start;
        if !self.at(T::Identifier) {
            self.context.allows_labeled_function = false;
        }
        let kind = self.nested(Self::parse_statement_kind)?;
        self.context.allows_labeled_function = false;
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
                self.check_initializers(&decl)?;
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
            T::Class => Err(self.error(ParseErrorKind::ClassInStatementPosition)),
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
            T::With if self.context.strict => Err(self.error(ParseErrorKind::WithInStrictMode)),
            T::With => {
                self.advance()?;
                let object = self.parse_parenthesized_head()?;
                let body = self.parse_statement()?;
                let body = self.arena.alloc(body);
                Ok(StmtKind::With { object, body })
            }
            T::Export => Err(self.error(ParseErrorKind::ModuleSyntaxInScript)),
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
                param = Some(self.parse_binding_pattern()?);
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
        // Elsewhere, the label is read as an expression first. That would reject
        // `arguments`, which is a valid label.
        if self.context.rules.no_arguments
            && self.at(T::Identifier)
            && self.peek()?.kind == T::Colon
        {
            let label = self.parse_identifier()?;
            return self.parse_labeled(label);
        }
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
        let body = if self.at(T::Function) && !self.context.strict {
            if !self.context.allows_labeled_function {
                return Err(self.error(ParseErrorKind::FunctionInStatementPosition));
            }
            self.parse_function_statement()?
        } else {
            self.parse_statement()?
        };
        self.context.labels.truncate(outer);
        Ok(StmtKind::Labeled {
            labels: self.arena.alloc_slice(&labels),
            body: self.arena.alloc(body),
        })
    }

    /// Parses a branch of an `if`, where sloppy mode also allows a function declaration.
    /// That works as if it was in a block.
    fn parse_branch(&mut self) -> Result<Stmt<'a>> {
        if !self.at(T::Function) || self.context.strict {
            return self.parse_statement();
        }
        // The block needs a position of its own to have a scope. No other node starts
        // inside the keyword.
        let start = self.current.span.start + 1;
        let function = self.parse_function_statement()?;
        let kind = StmtKind::Block(self.arena.alloc_slice(&[function]));
        let span = self.span_from(start);
        Ok(Stmt { kind, span })
    }

    fn parse_function_statement(&mut self) -> Result<Stmt<'a>> {
        let start = self.current.span.start;
        let function = self.nested(|p| p.parse_function(true, true))?;
        if function.flow != Flow::Normal {
            let kind = ParseErrorKind::FunctionInStatementPosition;
            return Err(error_at(function.span, kind));
        }
        let kind = StmtKind::Function(function);
        let span = self.span_from(start);
        Ok(Stmt { kind, span })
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
        let is_await = self.at_word("await");
        if is_await {
            if !self.context.flow.is_async() {
                return Err(self.error(ParseErrorKind::ForAwaitOutsideAsync));
            }
            self.note_suspend()?;
            self.advance()?;
        }
        self.expect(T::LParen, "`(`")?;

        self.context.no_in = true;
        let init = self.parse_for_init();
        self.context.no_in = false;
        let init = init?;
        if let Some(init) = &init {
            if self.at(T::In) && !is_await {
                return self.parse_for_in(init, ForInKind::In);
            }
            if self.at_word("of") {
                let kind = if is_await {
                    ForInKind::AwaitOf
                } else {
                    ForInKind::Of
                };
                return self.parse_for_in(init, kind);
            }
        }
        if is_await {
            return Err(self.unexpected(Some("`of`")));
        }
        self.reject_pattern_only()?;
        if let Some(ForInit::Var(decl)) = &init {
            self.check_initializers(decl)?;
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

    /// Parses from the `in` or `of`. `init` is what came before it.
    fn parse_for_in(&mut self, init: &ForInit<'a>, kind: ForInKind) -> Result<StmtKind<'a>> {
        let head = match init {
            ForInit::Var(decl) => {
                // Old scripts have `for (var a = 1 in b)`.
                let allows_init =
                    kind == ForInKind::In && decl.kind == VarKind::Var && !self.context.strict;
                let is_valid = match decl.declarators {
                    [Declarator { init: None, .. }] => true,
                    [Declarator { target, .. }] => allows_init && target.as_ident().is_some(),
                    _ => false,
                };
                if !is_valid {
                    return Err(self.error(ParseErrorKind::InvalidForInDeclaration));
                }
                if kind == ForInKind::In && decl.kind.is_using() {
                    return Err(self.unexpected(None));
                }
                ForInHead::Var(*decl)
            }
            // `for (async of ...` would look like the start of an arrow function.
            ForInit::Expr(expr)
                if kind == ForInKind::Of
                    && expr.kind == ExprKind::Ident("async")
                    && expr.span.end - expr.span.start == 5 =>
            {
                return Err(self.unexpected(None));
            }
            ForInit::Expr(expr) => {
                self.pattern_only = None;
                ForInHead::Target(if Self::is_pattern(expr) {
                    self.to_pattern(expr, false)?
                } else {
                    match self.assignment_target(*expr)? {
                        Target::Ident(name) => Pattern::Ident(name),
                        Target::Member(member) => Pattern::Member(member),
                    }
                })
            }
        };
        self.advance()?;
        let object = match kind {
            ForInKind::In => self.parse_expression()?,
            ForInKind::Of | ForInKind::AwaitOf => self.parse_assignment()?,
        };
        self.expect(T::RParen, "`)`")?;
        let body = self.parse_loop_body()?;
        Ok(StmtKind::ForIn(self.arena.alloc(ForIn {
            kind,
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
            // `for (using of of)` loops over `of`, with a variable that exists already.
            T::Identifier if self.at_using()?.is_some() && !self.at_using_of()? => {
                let kind = self.eat_using()?.expect("just checked");
                return Ok(Some(ForInit::Var(self.parse_declarators(kind)?)));
            }
            _ => {
                let start = self.current.span.start;
                let first = self.parse_assignment_or_pattern()?;
                let expr = self.parse_sequence_rest(start, first)?;
                return Ok(Some(ForInit::Expr(expr)));
            }
        };
        self.advance()?;
        Ok(Some(ForInit::Var(self.parse_declarators(kind)?)))
    }

    fn at_using_of(&self) -> Result<bool> {
        if !self.at_word("using") {
            return Ok(false);
        }
        let mut lexer = self.lexer.clone();
        let is_of = is_word(&lexer.next_token()?, "of");
        // `for (using of = x;;)` declares `of`.
        Ok(is_of && lexer.next_token()?.kind != T::Eq)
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
            self.check_no_using(&body)?;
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

    /// Parses from `function`, or `async` in front of it.
    /// A declaration needs a name, except in an `export default`.
    fn parse_function(
        &mut self,
        is_declaration: bool,
        needs_name: bool,
    ) -> Result<&'a Function<'a>> {
        let start = self.current.span.start;
        let is_async = !self.at(T::Function);
        if is_async {
            self.advance()?;
        }
        self.advance()?;
        let flow = Flow::new(is_async, self.eat(T::Star)?);
        let (rules, outer_flow) = (self.context.rules, self.context.flow);
        if !is_declaration {
            // The name of an expression belongs to the function itself.
            self.context.rules.no_await = false;
            self.context.flow = flow;
        }
        let name = if needs_name || self.at(T::Identifier) {
            Some(self.parse_binding()?)
        } else {
            None
        };
        (self.context.rules, self.context.flow) = (rules, outer_flow);

        self.parse_function_rest(start, FunctionKind::Normal, flow, name)
    }

    /// Parses from the parameters on. `start` is where the function starts.
    fn parse_function_rest(
        &mut self,
        start: u32,
        kind: FunctionKind,
        flow: Flow,
        name: Option<Ident<'a>>,
    ) -> Result<&'a Function<'a>> {
        // These hold for the parameters too.
        let rules = std::mem::replace(&mut self.context.rules, Rules::of_function(kind));
        let outer_flow = std::mem::replace(&mut self.context.flow, flow);
        let in_params = std::mem::replace(&mut self.context.in_params, true);
        let suspends = (self.last_suspend, self.last_await_name);
        self.expect(T::LParen, "`(`")?;
        let mut items = Vec::new();
        let mut rest = None;
        while !self.at(T::RParen) {
            if self.eat(T::Ellipsis)? {
                rest = Some(self.parse_binding_pattern()?);
                if !self.at(T::RParen) {
                    return Err(self.error(ParseErrorKind::RestNotLast));
                }
                break;
            }
            items.push(self.parse_binding_element()?);
            if !self.at(T::RParen) {
                self.expect(T::Comma, "`,` or `)`")?;
            }
        }
        self.advance()?;
        let items = self.arena.alloc_slice(&items);
        let params = Params { items, rest };

        let (body, strict) = self.parse_function_block(&params, flow)?;
        self.context.rules = rules;
        self.context.flow = outer_flow;
        self.context.in_params = in_params;
        (self.last_suspend, self.last_await_name) = suspends;
        if strict && let Some(name) = name {
            // The body may have turned strict mode on after this was read.
            check_strict_binding(name)?;
        }
        check_params(&params, strict, kind != FunctionKind::Normal)?;
        Ok(self.arena.alloc(Function {
            kind,
            flow,
            name,
            params,
            body,
            strict,
            span: self.span_from(start),
        }))
    }

    /// Parses a braced function body. Returns it with whether it is strict.
    fn parse_function_block(
        &mut self,
        params: &Params<'a>,
        flow: Flow,
    ) -> Result<(FunctionBody<'a>, bool)> {
        self.expect(T::LBrace, "`{`")?;
        let complex_params = !params.is_simple();
        let (body, strict) = self.in_function_context(flow, |p| {
            p.context.complex_params = complex_params;
            let body = p.parse_body(T::RBrace)?;
            Ok((FunctionBody::Block(body), p.context.strict))
        })?;
        self.advance()?;
        Ok((body, strict))
    }

    fn in_function_context<R>(
        &mut self,
        flow: Flow,
        parse: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let context = Context {
            strict: self.context.strict,
            in_function: true,
            flow,
            rules: Rules {
                no_await: false,
                ..self.context.rules
            },
            ..Context::default()
        };
        let outer = std::mem::replace(&mut self.context, context);
        let suspends = (self.last_suspend, self.last_await_name);
        let result = parse(self);
        (self.last_suspend, self.last_await_name) = suspends;
        self.context = outer;
        result
    }

    // Classes

    /// Parses a class. All of it is strict code.
    fn parse_class(&mut self, is_declaration: bool) -> Result<&'a Class<'a>> {
        let start = self.current.span.start;
        let mut decorators = std::mem::take(&mut self.pending_decorators);
        if decorators.is_empty() {
            decorators = self.parse_decorators()?;
        }
        self.expect(T::Class, "`class`")?;
        let strict = std::mem::replace(&mut self.context.strict, true);
        let name = if is_declaration || self.at(T::Identifier) {
            Some(self.parse_binding()?)
        } else {
            None
        };
        let heritage = if self.eat(T::Extends)? {
            let outer = self.pattern_only.take();
            let heritage = self.with_in(Self::parse_call)?;
            self.reject_pattern_only()?;
            self.pattern_only = outer;
            Some(heritage)
        } else {
            None
        };

        let body_start = self.current.span.start;
        self.expect(T::LBrace, "`{`")?;
        let mut members: Vec<ClassMember<'a>> = Vec::new();
        while !self.at(T::RBrace) {
            if self.eat(T::Semicolon)? {
                continue;
            }
            let member_start = self.current.span;
            let is_derived = heritage.is_some();
            let member = self.with_in(|p| p.parse_class_member(is_derived))?;
            let is_constructor =
                |member: &ClassMember<'_>| matches!(member.kind, ClassMemberKind::Constructor(_));
            if is_constructor(&member) && members.iter().any(is_constructor) {
                return Err(error_at(member_start, ParseErrorKind::DuplicateConstructor));
            }
            members.push(member);
        }
        // What follows the class is not part of its strict code.
        self.context.strict = strict;
        self.advance()?;
        Ok(self.arena.alloc(Class {
            name,
            heritage,
            members: self.arena.alloc_slice(&members),
            decorators,
            body_span: self.span_from(body_start),
            span: self.span_from(start),
        }))
    }

    /// Parses any number of decorators, which can be none.
    /// <https://tc39.es/proposal-decorators/#prod-DecoratorList>
    #[inline(never)]
    fn parse_decorators(&mut self) -> Result<&'a [Expr<'a>]> {
        let mut decorators = Vec::new();
        while self.eat(T::At)? {
            decorators.push(self.with_in(Self::parse_decorator)?);
        }
        Ok(self.arena.alloc_slice(&decorators))
    }

    fn parse_decorator(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        if self.at(T::LParen) {
            return self.nested(Self::parse_parenthesized_head);
        }
        let name = self.parse_identifier()?;
        self.check_reference(name)?;
        let mut expr = self.expr(start, ExprKind::Ident(name.name));
        while self.eat(T::Dot)? {
            let key = if self.at(T::PrivateIdentifier) {
                let name = self.parse_private_name()?;
                MemberKey::Private(self.arena.alloc(name))
            } else {
                let name = self.parse_property_name()?;
                MemberKey::Name(self.arena.alloc(name))
            };
            let member = Member {
                object: self.arena.alloc(expr),
                key,
                optional: false,
            };
            expr = self.expr(start, ExprKind::Member(member));
        }
        if self.at(T::LParen) {
            let args = self.parse_arguments()?;
            let call = ExprKind::Call {
                callee: self.arena.alloc(expr),
                args,
                optional: false,
                eval: None,
            };
            expr = self.expr(start, call);
        }
        Ok(expr)
    }

    fn parse_class_member(&mut self, is_derived: bool) -> Result<ClassMember<'a>> {
        let decorators = self.parse_decorators()?;
        let start = self.current.span.start;
        let is_static = self.at_modifier("static")?;
        if is_static {
            self.advance()?;
        }
        let kind = if is_static && self.at(T::LBrace) {
            ClassMemberKind::StaticBlock(self.parse_static_block()?)
        } else {
            self.parse_class_element(is_static, is_derived)?
        };
        let takes_none = matches!(
            kind,
            ClassMemberKind::StaticBlock(_) | ClassMemberKind::Constructor(_)
        );
        if let (Some(first), true) = (decorators.first(), takes_none) {
            return Err(error_at(first.span, ParseErrorKind::InvalidDecorator));
        }
        Ok(ClassMember {
            kind,
            is_static,
            decorators,
            span: self.span_from(start),
        })
    }

    /// Whether the current token is this word and belongs to the member after it,
    /// rather than being the name of a member itself.
    fn at_modifier(&self, word: &str) -> Result<bool> {
        Ok(self.at_word(word)
            && !matches!(
                self.peek()?.kind,
                T::LParen | T::Eq | T::Semicolon | T::RBrace
            ))
    }

    fn parse_static_block(&mut self) -> Result<&'a Function<'a>> {
        let start = self.advance()?.span.start;
        let rules = Rules {
            no_arguments: true,
            no_await: true,
            ..Rules::of_function(FunctionKind::Method)
        };
        let mut body = Vec::new();
        self.in_class_context(rules, |p| {
            p.parse_statements_until(&mut body, |kind| kind == T::RBrace)
        })?;
        self.advance()?;
        let params = Params {
            items: &[],
            rest: None,
        };
        Ok(self.arena.alloc(Function {
            kind: FunctionKind::Method,
            flow: Flow::Normal,
            name: None,
            params,
            body: FunctionBody::Block(self.arena.alloc_slice(&body)),
            strict: true,
            span: self.span_from(start),
        }))
    }

    /// Like [`Self::in_function_context`], where `return` is not allowed.
    fn in_class_context<R>(
        &mut self,
        rules: Rules,
        parse: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let context = Context {
            strict: true,
            rules,
            ..Context::default()
        };
        let outer = std::mem::replace(&mut self.context, context);
        let result = parse(self);
        self.context = outer;
        result
    }

    /// Parses a method, getter, setter or field.
    fn parse_class_element(
        &mut self,
        is_static: bool,
        is_derived: bool,
    ) -> Result<ClassMemberKind<'a>> {
        let start = self.current.span;
        let mut kind = MethodKind::Method;
        for (word, accessor) in [("get", MethodKind::Getter), ("set", MethodKind::Setter)] {
            // A generator after `get` and a newline makes `get` a field.
            if self.at_modifier(word)? && self.peek()?.kind != T::Star {
                self.advance()?;
                kind = accessor;
                break;
            }
        }
        let is_accessor = kind == MethodKind::Method
            && self.at_modifier("accessor")?
            && !self.peek()?.newline_before
            && self.peek()?.kind != T::Star;
        if is_accessor {
            self.advance()?;
        }
        let mut flow = Flow::Normal;
        if kind == MethodKind::Method && !is_accessor {
            let is_async = self.at_modifier("async")? && !self.peek()?.newline_before;
            if is_async {
                self.advance()?;
            }
            flow = Flow::new(is_async, self.eat(T::Star)?);
        }

        let key_span = self.current.span;
        let key = if self.at(T::PrivateIdentifier) {
            let name = self.parse_private_name()?;
            if name.name == "#constructor" {
                return Err(error_at(name.span, ParseErrorKind::InvalidMemberName));
            }
            ClassKey::Private(name)
        } else {
            ClassKey::Public(self.parse_property_key()?)
        };
        let is_named = |text: &str| match key {
            ClassKey::Public(PropertyKey::Name(name)) => name == text,
            ClassKey::Public(PropertyKey::String(name)) => {
                name.iter().copied().eq(text.encode_utf16())
            }
            _ => false,
        };
        let is_method = self.at(T::LParen);
        if is_static && is_named("prototype") {
            return Err(error_at(key_span, ParseErrorKind::InvalidMemberName));
        }
        if is_named("constructor") && !(is_static && is_method) {
            if is_accessor || !is_method || kind != MethodKind::Method || flow != Flow::Normal {
                return Err(error_at(key_span, ParseErrorKind::InvalidConstructor));
            }
            let kind = if is_derived {
                FunctionKind::DerivedConstructor
            } else {
                FunctionKind::Constructor
            };
            let function = self.parse_function_rest(start.start, kind, flow, None)?;
            return Ok(ClassMemberKind::Constructor(function));
        }

        if !is_accessor && (is_method || kind != MethodKind::Method || flow != Flow::Normal) {
            let method = FunctionKind::Method;
            let function = self.parse_function_rest(start.start, method, flow, None)?;
            check_accessor(kind, function)?;
            return Ok(ClassMemberKind::Method {
                kind,
                key,
                function,
            });
        }
        let value = if self.eat(T::Eq)? {
            let rules = Rules {
                no_arguments: true,
                ..Rules::of_function(FunctionKind::Method)
            };
            Some(self.in_class_context(rules, Self::parse_assignment)?)
        } else {
            None
        };
        self.expect_semicolon()?;
        if is_accessor {
            return Ok(ClassMemberKind::Accessor { key, value });
        }
        Ok(ClassMemberKind::Field { key, value })
    }

    /// Reads a private name. The result includes the `#`.
    fn parse_private_name(&mut self) -> Result<Ident<'a>> {
        let token = self.advance()?;
        let TokenValue::Name { name, .. } = token.value else {
            unreachable!("private identifiers carry a name");
        };
        Ok(Ident {
            name: self.arena.alloc_str(&format!("#{name}")),
            span: token.span,
        })
    }

    /// Parses from the `=>`. `head` is what was read as an expression before it.
    /// `start` is where the function starts, which is before the head for `async`.
    fn parse_arrow_function(&mut self, head: Expr<'a>, flow: Flow, start: u32) -> Result<Expr<'a>> {
        self.pattern_only = None;
        let is_in_head = |position: Option<u32>| position.is_some_and(|p| p >= head.span.start);
        if is_in_head(self.last_suspend) || (flow.is_async() && is_in_head(self.last_await_name)) {
            return Err(error_at(head.span, ParseErrorKind::SuspendInParams));
        }
        let params = self.arrow_params(head)?;
        self.advance()?;
        let (body, strict) = if self.at(T::LBrace) {
            self.parse_function_block(&params, flow)?
        } else {
            let no_in = self.context.no_in;
            self.in_function_context(flow, |p| {
                p.context.no_in = no_in;
                let body = p.parse_assignment()?;
                Ok((FunctionBody::Expr(body), p.context.strict))
            })?
        };
        check_params(&params, strict, true)?;
        let function = self.arena.alloc(Function {
            kind: FunctionKind::Arrow,
            flow,
            name: None,
            params,
            body,
            strict,
            span: self.span_from(start),
        });
        Ok(self.expr(start, ExprKind::Function(function)))
    }

    /// Reinterprets an expression as arrow function parameters.
    fn arrow_params(&self, head: Expr<'a>) -> Result<Params<'a>> {
        let exprs = match head.kind {
            ExprKind::Paren(Expr {
                kind: ExprKind::Sequence(exprs),
                ..
            }) => *exprs,
            ExprKind::Paren(expr) => std::slice::from_ref(expr),
            _ => &[head],
        };
        let mut items = Vec::with_capacity(exprs.len());
        let mut rest = None;
        for (i, expr) in exprs.iter().enumerate() {
            if let ExprKind::Spread(target) = expr.kind {
                self.check_rest(expr, i + 1 == exprs.len())?;
                rest = Some(self.to_pattern(target, true)?);
            } else {
                items.push(self.to_pattern_element(expr, true)?);
            }
        }
        let items = self.arena.alloc_slice(&items);
        Ok(Params { items, rest })
    }

    // Expressions

    fn parse_expression(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        let first = self.parse_assignment()?;
        self.parse_sequence_rest(start, first)
    }

    /// Parses the rest of an expression with commas.
    fn parse_sequence_rest(&mut self, start: u32, first: Expr<'a>) -> Result<Expr<'a>> {
        if !self.at(T::Comma) {
            return Ok(first);
        }
        self.reject_pattern_only()?;
        let mut exprs = vec![first];
        while self.eat(T::Comma)? {
            exprs.push(self.parse_assignment()?);
        }
        let exprs = self.arena.alloc_slice(&exprs);
        Ok(self.expr(start, ExprKind::Sequence(exprs)))
    }

    fn parse_assignment(&mut self) -> Result<Expr<'a>> {
        let outer = self.pattern_only.take();
        let expr = self.parse_assignment_or_pattern()?;
        self.reject_pattern_only()?;
        self.pattern_only = outer;
        Ok(expr)
    }

    /// Like [`Self::parse_assignment`], but if the result is a literal, it may
    /// only be valid as a pattern. `pattern_only` tells whether that is so.
    fn parse_assignment_or_pattern(&mut self) -> Result<Expr<'a>> {
        self.nested(|p| {
            let outer = p.pattern_only.take();
            let expr = p.parse_assignment_inner()?;
            if !Self::is_pattern(&expr) && !matches!(expr.kind, ExprKind::Paren(_)) {
                p.reject_pattern_only()?;
            }
            // The first problem is the one to report.
            p.pattern_only = outer.or(p.pattern_only.take());
            Ok(expr)
        })
    }

    fn reject_pattern_only(&mut self) -> Result<()> {
        self.pattern_only.take().map_or(Ok(()), Err)
    }

    fn parse_assignment_inner(&mut self) -> Result<Expr<'a>> {
        if self.context.flow.is_generator() && self.at_word("yield") {
            return self.parse_yield();
        }
        if self.at_word("async")
            && let Some(function) = self.parse_async_arrow()?
        {
            return Ok(function);
        }
        let start = self.current.span.start;
        let left = self.parse_conditional()?;
        if self.at(T::Arrow) && !self.current.newline_before {
            return match left.kind {
                ExprKind::Ident(_) | ExprKind::Paren(_) => {
                    self.parse_arrow_function(left, Flow::Normal, start)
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
            if is_invalid(&target) {
                return Err(error_at(left.span, ParseErrorKind::InvalidAssignmentTarget));
            }
            self.advance()?;
            let value = self.parse_assignment()?;
            let value = self.arena.alloc(value);
            return Ok(self.expr(start, ExprKind::LogicalAssign { op, target, value }));
        }
        if self.at(T::Eq) && Self::is_pattern(&left) {
            self.pattern_only = None;
            let pattern = self.to_pattern(&left, false)?;
            self.advance()?;
            let value = self.parse_assignment()?;
            let kind = ExprKind::AssignPattern {
                pattern: self.arena.alloc(pattern),
                value: self.arena.alloc(value),
            };
            return Ok(self.expr(start, kind));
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

    /// Parses from `async`. Returns `None`, without having read anything, if this is not an
    /// arrow function.
    #[inline(never)]
    fn parse_async_arrow(&mut self) -> Result<Option<Expr<'a>>> {
        let start = self.current.span.start;
        let next = self.peek()?;
        if next.newline_before {
            return Ok(None);
        }
        if next.kind == T::Identifier {
            let mut lexer = self.lexer.clone();
            lexer.next_token()?;
            if lexer.next_token()?.kind != T::Arrow {
                // Such as `for await (async of a)`.
                return Ok(None);
            }
            self.advance()?;
            let ident = self.parse_identifier()?;
            if !self.at(T::Arrow) || self.current.newline_before {
                return Err(self.unexpected(Some("`=>`")));
            }
            let (kind, span) = (ExprKind::Ident(ident.name), ident.span);
            let head = Expr { kind, span };
            return self
                .parse_arrow_function(head, Flow::Async, start)
                .map(Some);
        }
        if next.kind != T::LParen || self.async_calls.contains(&start) {
            return Ok(None);
        }
        // Either parameters or the arguments of a function called `async`. Remembering the
        // latter keeps nested calls from being read over and over.
        let lexer = self.lexer.clone();
        let current = self.current.clone();
        let context = self.context.clone();
        let (prev_end, commas) = (self.prev_end, self.rest_with_comma.len());
        let pattern_only = self.pattern_only.clone();
        let suspends = (self.last_suspend, self.last_await_name);
        self.advance()?;
        if let Ok(head) = self.with_in(Self::parse_paren)
            && self.at(T::Arrow)
            && !self.current.newline_before
        {
            return self
                .parse_arrow_function(head, Flow::Async, start)
                .map(Some);
        }
        (self.lexer, self.current, self.context) = (lexer, current, context);
        (self.prev_end, self.pattern_only) = (prev_end, pattern_only);
        (self.last_suspend, self.last_await_name) = suspends;
        self.rest_with_comma.truncate(commas);
        self.async_calls.insert(start);
        Ok(None)
    }

    /// Checks whether a `yield` or `await` at the current token is allowed.
    fn note_suspend(&mut self) -> Result<()> {
        if self.context.in_params {
            return Err(self.error(ParseErrorKind::SuspendInParams));
        }
        self.last_suspend = Some(self.current.span.start);
        self.has_top_level_await |= !self.context.in_function;
        Ok(())
    }

    #[inline(never)]
    fn parse_yield(&mut self) -> Result<Expr<'a>> {
        self.note_suspend()?;
        let start = self.advance()?.span.start;
        let mut delegates = false;
        let mut value = None;
        let is_end = matches!(
            self.current.kind,
            T::RParen
                | T::RBracket
                | T::RBrace
                | T::Comma
                | T::Semicolon
                | T::Colon
                | T::In
                | T::Eof
        );
        if !self.current.newline_before && !is_end {
            delegates = self.eat(T::Star)?;
            let expr = self.parse_assignment()?;
            value = Some(self.arena.alloc(expr));
        }
        Ok(self.expr(start, ExprKind::Yield { value, delegates }))
    }

    #[inline(never)]
    fn parse_await(&mut self) -> Result<Expr<'a>> {
        self.note_suspend()?;
        let start = self.advance()?.span.start;
        let operand_is_unary = is_unary_operator(self.current.kind);
        let operand = self.nested(Self::parse_unary)?;
        if !operand_is_unary && matches!(operand.kind, ExprKind::Binary { .. }) {
            let span = self.span_from(start);
            return Err(error_at(span, ParseErrorKind::UnaryBeforeExponent));
        }
        let operand = self.arena.alloc(operand);
        Ok(self.expr(start, ExprKind::Await(operand)))
    }

    fn assignment_target(&self, expr: Expr<'a>) -> Result<Target<'a>> {
        let inner = expr.without_parens();
        match inner.kind {
            ExprKind::Ident(name) => {
                let span = inner.span;
                let target = Ident { name, span };
                if self.context.strict {
                    check_strict_binding(target)?;
                }
                Ok(Target::Ident(target))
            }
            ExprKind::Member(member) => Ok(Target::Member(member)),
            // Old web pages have such code, usually where it never runs.
            ExprKind::Call { args, .. }
                if !self.context.strict
                    && !args
                        .first()
                        .is_some_and(|arg| matches!(arg.kind, ExprKind::TemplateObject(_))) =>
            {
                Ok(Target::Member(Member {
                    object: self.arena.alloc(*inner),
                    key: MemberKey::Invalid,
                    optional: false,
                }))
            }
            _ => {
                let kind = ParseErrorKind::InvalidAssignmentTarget;
                Err(error_at(expr.span, kind))
            }
        }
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
        let mut operand = self.parse_operand(0)?;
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
            operand = self.parse_operand(precedence)?;
        }
    }

    /// Parses an operand after an operator with this precedence.
    fn parse_operand(&mut self, precedence: u8) -> Result<Expr<'a>> {
        if self.at(T::PrivateIdentifier) {
            self.parse_private_operand(precedence)
        } else {
            self.parse_unary()
        }
    }

    /// Parses the private name in `#name in object`.
    fn parse_private_operand(&mut self, precedence: u8) -> Result<Expr<'a>> {
        let in_precedence = infix_operator(T::In, self.context.no_in).map(|(_, p)| p);
        let is_allowed = in_precedence.is_some_and(|p| precedence < p);
        if !is_allowed || self.peek()?.kind != T::In {
            return Err(self.unexpected(None));
        }
        let Ident { name, span } = self.parse_private_name()?;
        let kind = ExprKind::PrivateName(name);
        Ok(Expr { kind, span })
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
            _ if self.context.flow.is_async() && self.at_word("await") => {
                return self.parse_await();
            }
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
        if op == UnaryOp::Delete {
            check_deletable(&operand)?;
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
                    let is_eval =
                        !optional && expr.without_parens().kind == ExprKind::Ident("eval");
                    if is_eval {
                        // `(eval)()` is the same.
                        expr = *expr.without_parens();
                    }
                    let callee = self.arena.alloc(expr);
                    ExprKind::Call {
                        callee,
                        args,
                        optional,
                        eval: is_eval.then_some(self.context.rules),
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
                    let args = self.with_in(Self::parse_tagged_template)?;
                    let callee = self.arena.alloc(expr);
                    let optional = false;
                    ExprKind::Call {
                        callee,
                        args,
                        optional,
                        eval: None,
                    }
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
        let key = if self.at(T::PrivateIdentifier) {
            if object.kind == ExprKind::Super {
                return Err(self.unexpected(None));
            }
            let name = self.parse_private_name()?;
            MemberKey::Private(self.arena.alloc(name))
        } else {
            let name = self.parse_property_name()?;
            MemberKey::Name(self.arena.alloc(name))
        };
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
            self.advance()?;
            if !self.at_word("target") {
                return Err(self.unexpected(Some("`target`")));
            }
            let end = self.advance()?.span.end;
            let span = Span { start, end };
            if !self.context.rules.new_target {
                return Err(error_at(span, ParseErrorKind::NewTargetOutsideFunction));
            }
            let kind = ExprKind::NewTarget;
            return Ok(Expr { kind, span });
        }
        let callee_start = self.current.span.start;
        let callee = match self.current.kind {
            T::New => self.nested(Self::parse_new)?,
            T::Import if !self.is_import_meta()? => {
                return Err(self.unexpected(Some("an expression")));
            }
            _ => self.parse_primary()?,
        };
        if let ExprKind::SuperCall(_) = callee.kind {
            return Err(error_at(callee.span, ParseErrorKind::SuperNotAllowed));
        }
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

    /// Parses an element of an array, or a parameter in parentheses, which may start
    /// with `...`.
    fn parse_element(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        if !self.eat(T::Ellipsis)? {
            return self.parse_assignment_or_pattern();
        }
        let value = self.parse_assignment_or_pattern()?;
        let value = self.arena.alloc(value);
        Ok(self.expr(start, ExprKind::Spread(value)))
    }

    fn parse_array(&mut self) -> Result<ExprKind<'a>> {
        self.advance()?;
        let mut elements = Vec::new();
        while !self.at(T::RBracket) {
            if self.eat(T::Comma)? {
                elements.push(None);
                continue;
            }
            let element = self.parse_element()?;
            elements.push(Some(element));
            if !self.at(T::RBracket) {
                self.expect(T::Comma, "`,` or `]`")?;
                self.rest_with_comma.push(element.span.start);
            }
        }
        self.advance()?;
        Ok(ExprKind::Array(self.arena.alloc_slice(&elements)))
    }

    // Templates

    fn parse_template(&mut self) -> Result<ExprKind<'a>> {
        let (parts, substitutions) = self.parse_template_parts(true)?;
        Ok(ExprKind::Template(self.arena.alloc(Template {
            parts,
            substitutions: self.arena.alloc_slice(&substitutions),
        })))
    }

    /// Returns the arguments for the tag.
    fn parse_tagged_template(&mut self) -> Result<&'a [Expr<'a>]> {
        let start = self.current.span.start;
        let (parts, mut args) = self.parse_template_parts(false)?;
        let template = self.arena.alloc(Template {
            parts,
            substitutions: &[],
        });
        args.insert(0, self.expr(start, ExprKind::TemplateObject(template)));
        Ok(self.arena.alloc_slice(&args))
    }

    /// Escapes only have to be valid if `needs_cooked` is set.
    fn parse_template_parts(
        &mut self,
        needs_cooked: bool,
    ) -> Result<(&'a [TemplatePart<'a>], Vec<Expr<'a>>)> {
        let mut parts = Vec::new();
        let mut substitutions = Vec::new();
        loop {
            let Token {
                kind, span, value, ..
            } = self.advance_in_template()?;
            let TokenValue::Template { cooked, raw } = value else {
                unreachable!("template tokens carry their text");
            };
            if cooked.is_none() && needs_cooked {
                return Err(error_at(
                    span,
                    ParseErrorKind::Lex(LexErrorKind::InvalidEscape),
                ));
            }
            parts.push(TemplatePart {
                cooked: cooked.map(|units| self.arena.alloc_slice(&units)),
                raw: self.arena.alloc_slice(&raw),
            });
            if matches!(kind, T::TemplateNoSubstitution | T::TemplateTail) {
                break;
            }
            substitutions.push(self.parse_expression()?);
            if !self.at(T::RBrace) {
                return Err(self.unexpected(Some("`}`")));
            }
        }
        Ok((self.arena.alloc_slice(&parts), substitutions))
    }

    /// Returns the next part of a template. The `}` in front of it was read as a token
    /// of its own.
    fn advance_in_template(&mut self) -> Result<Token<'a>> {
        if self.at(T::RBrace) {
            self.current = self.lexer.relex_template_continuation(&self.current)?;
        }
        self.advance()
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
                    let error = error_at(start, ParseErrorKind::DuplicatePrototype);
                    self.pattern_only.get_or_insert(error);
                }
                has_prototype = true;
            }
            properties.push(property);
            if !self.at(T::RBrace) {
                self.expect(T::Comma, "`,` or `}`")?;
                self.rest_with_comma.push(property.value.span.start);
            }
        }
        self.advance()?;
        Ok(ExprKind::Object(self.arena.alloc_slice(&properties)))
    }

    fn parse_property(&mut self) -> Result<Property<'a>> {
        if self.eat(T::Ellipsis)? {
            return Ok(Property {
                kind: PropertyKind::Spread,
                key: PropertyKey::Name(""),
                value: self.parse_assignment_or_pattern()?,
            });
        }
        let start = self.current.span.start;
        for (word, kind) in [
            ("get", Some(PropertyKind::Getter)),
            ("set", Some(PropertyKind::Setter)),
            ("async", None),
        ] {
            // Otherwise the word itself is the name of the property.
            if !self.at_word(word) {
                continue;
            }
            let next = self.peek()?;
            let is_name = matches!(
                next.kind,
                T::Comma | T::Colon | T::LParen | T::RBrace | T::Eq
            );
            if is_name || (kind.is_none() && next.newline_before) {
                continue;
            }
            self.advance()?;
            let Some(kind) = kind else {
                let flow = Flow::new(true, self.eat(T::Star)?);
                return self.parse_method(start, flow);
            };
            let key = self.parse_property_key()?;
            let method = FunctionKind::Method;
            let function = self.parse_function_rest(start, method, Flow::Normal, None)?;
            check_accessor(
                match kind {
                    PropertyKind::Setter => MethodKind::Setter,
                    _ => MethodKind::Getter,
                },
                function,
            )?;
            let value = self.expr(start, ExprKind::Function(function));
            return Ok(Property { kind, key, value });
        }
        if self.eat(T::Star)? {
            return self.parse_method(start, Flow::Generator);
        }

        let is_identifier = self.at(T::Identifier);
        let key = self.parse_property_key()?;
        let key_span = self.span_from(start);
        let mut kind = PropertyKind::Value;
        let value = match self.current.kind {
            T::LParen => {
                let method = FunctionKind::Method;
                let function = self.parse_function_rest(start, method, Flow::Normal, None)?;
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
                self.parse_assignment_or_pattern()?
            }
            T::Eq if is_identifier => {
                let PropertyKey::Name(name) = key else {
                    unreachable!("identifiers are names");
                };
                let error = self.unexpected(Some("`:`"));
                let target = Ident {
                    name,
                    span: key_span,
                };
                if self.context.strict {
                    check_strict_binding(target)?;
                }
                self.check_flow_name(target)?;
                self.advance()?;
                let value = self.parse_assignment()?;
                self.pattern_only.get_or_insert(error);
                kind = PropertyKind::Default;
                let assign = ExprKind::Assign {
                    op: None,
                    target: Target::Ident(target),
                    value: self.arena.alloc(value),
                };
                self.expr(start, assign)
            }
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
                self.check_reference(Ident { name, span })?;
                if self.context.rules.no_await && name == "await" {
                    return Err(error_at(span, ParseErrorKind::AwaitInStaticBlock));
                }
                self.check_flow_name(Ident { name, span })?;
                let kind = ExprKind::Ident(name);
                Expr { kind, span }
            }
        };
        Ok(Property { kind, key, value })
    }

    /// Parses a method of an object literal from its name on.
    fn parse_method(&mut self, start: u32, flow: Flow) -> Result<Property<'a>> {
        let key = self.parse_property_key()?;
        let function = self.parse_function_rest(start, FunctionKind::Method, flow, None)?;
        Ok(Property {
            kind: PropertyKind::Value,
            key,
            value: self.expr(start, ExprKind::Function(function)),
        })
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
            T::BigInt => Ok(PropertyKey::BigInt(self.parse_bigint()?)),
            T::PrivateIdentifier => Err(self.unexpected(None)),
            _ => Err(self.unexpected(Some("a property name"))),
        }
    }

    fn parse_bigint(&mut self) -> Result<&'a str> {
        let TokenValue::BigInt(text) = self.advance()?.value else {
            unreachable!("BigInt tokens carry their digits");
        };
        Ok(self.alloc_name(text))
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
            let start = self.current.span.start;
            if self.eat(T::Ellipsis)? {
                let value = self.parse_assignment()?;
                let value = self.arena.alloc(value);
                args.push(self.expr(start, ExprKind::Spread(value)));
            } else {
                args.push(self.parse_assignment()?);
            }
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
            // These are in a function of their own to keep the frame of this one small.
            T::Identifier | T::Function | T::Class | T::At | T::Super => {
                self.parse_named_primary()?
            }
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
            // The same goes for these.
            T::Slash | T::SlashEq | T::BigInt | T::Import => return self.parse_rare_primary(),
            T::TemplateNoSubstitution | T::TemplateHead => self.with_in(Self::parse_template)?,
            T::LBrace => self.with_in(Self::parse_object)?,
            T::LBracket => self.with_in(Self::parse_array)?,
            T::This => {
                self.advance()?;
                ExprKind::This
            }
            _ => return Err(self.unexpected(Some("an expression"))),
        };
        Ok(self.expr(start, kind))
    }

    #[inline(never)]
    fn parse_rare_primary(&mut self) -> Result<Expr<'a>> {
        let start = self.current.span.start;
        let kind = match self.current.kind {
            T::BigInt => ExprKind::BigInt(self.parse_bigint()?),
            T::Import => self.parse_import_expression()?,
            _ => {
                // The lexer read a division.
                self.current = self.lexer.relex_regexp(&self.current)?;
                self.parse_regexp()?
            }
        };
        Ok(self.expr(start, kind))
    }

    fn parse_regexp(&mut self) -> Result<ExprKind<'a>> {
        let token = self.advance()?;
        let TokenValue::RegExp { pattern, flags } = token.value else {
            unreachable!("regular expression tokens carry their parts");
        };
        let invalid = |kind| error_at(token.span, kind);
        let parsed = RegExpFlags::parse(flags.encode_utf16())
            .ok_or_else(|| invalid(ParseErrorKind::Lex(LexErrorKind::InvalidRegExpFlags)))?;
        RegExp::new(&pattern, parsed).map_err(|_| invalid(ParseErrorKind::InvalidRegExp))?;
        let pattern = self.arena.alloc_slice(&pattern);
        Ok(ExprKind::RegExp { pattern, flags })
    }

    /// Parses an expression that starts with one of these words or a name.
    fn parse_named_primary(&mut self) -> Result<ExprKind<'a>> {
        match self.current.kind {
            T::Function => self.parse_function(false, false).map(ExprKind::Function),
            T::Class | T::At => self.nested(|p| p.parse_class(false)).map(ExprKind::Class),
            T::Super => self.parse_super(),
            _ if self.at_async_function()? => {
                self.parse_function(false, false).map(ExprKind::Function)
            }
            _ => {
                let ident = self.parse_identifier()?;
                self.check_reference(ident)?;
                Ok(ExprKind::Ident(ident.name))
            }
        }
    }

    /// Parses `super` with its arguments, or only `super` if a property follows.
    fn parse_super(&mut self) -> Result<ExprKind<'a>> {
        let keyword = self.advance()?.span;
        let rules = self.context.rules;
        match self.current.kind {
            T::LParen if rules.super_call => {
                Ok(ExprKind::SuperCall(self.with_in(Self::parse_arguments)?))
            }
            T::Dot | T::LBracket if rules.super_property => Ok(ExprKind::Super),
            _ => Err(error_at(keyword, ParseErrorKind::SuperNotAllowed)),
        }
    }

    /// Parses a parenthesized expression or arrow function parameters.
    ///
    /// `()` and `(a,)` are valid only as parameters. For those this checks that
    /// `=>` follows, and [`Self::parse_assignment`] does the rest.
    fn parse_paren(&mut self) -> Result<Expr<'a>> {
        let start = self.advance()?.span.start;
        let mut exprs = Vec::new();
        let mut only_params = true;
        let mut has_rest = false;
        while !self.at(T::RParen) {
            let element = self.parse_element()?;
            exprs.push(element);
            has_rest |= matches!(element.kind, ExprKind::Spread(_));
            only_params = self.eat(T::Comma)?;
            if !only_params {
                break;
            }
            self.rest_with_comma.push(element.span.start);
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
        if !self.at(T::Arrow) {
            if only_params || has_rest {
                return Err(self.unexpected(Some("`=>`")));
            }
            self.reject_pattern_only()?;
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

/// Checks the names of parameters, once it is known whether the function is strict.
fn check_params(params: &Params<'_>, strict: bool, must_be_unique: bool) -> Result<()> {
    let mut names = Vec::new();
    params.for_each_name(&mut |name| names.push(name));
    if strict {
        names
            .iter()
            .try_for_each(|name| check_strict_binding(*name))?;
    }
    if strict || must_be_unique || !params.is_simple() {
        let mut seen = HashSet::new();
        if let Some(name) = names.iter().find(|name| !seen.insert(name.name)) {
            return Err(error_at(name.span, ParseErrorKind::DuplicateParameter));
        }
    }
    Ok(())
}

/// Whether this is a call instead of something that can be assigned.
fn is_invalid(target: &Target<'_>) -> bool {
    let Target::Member(member) = target else {
        return false;
    };
    member.key == MemberKey::Invalid
}

/// Private members cannot be deleted.
fn check_deletable(operand: &Expr<'_>) -> Result<()> {
    let mut target = operand.without_parens();
    if let ExprKind::OptionalChain(chain) = target.kind {
        target = chain;
    }
    match target.kind {
        ExprKind::Member(Member {
            key: MemberKey::Private(name),
            ..
        }) => Err(error_at(name.span, ParseErrorKind::DeletePrivateMember)),
        _ => Ok(()),
    }
}

/// Checks the parameters of a getter or setter.
fn check_accessor(kind: MethodKind, function: &Function<'_>) -> Result<()> {
    let expected = match kind {
        MethodKind::Method => return Ok(()),
        MethodKind::Getter => 0,
        MethodKind::Setter => 1,
    };
    if function.params.items.len() != expected || function.params.rest.is_some() {
        return Err(error_at(function.span, ParseErrorKind::AccessorParameters));
    }
    Ok(())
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
