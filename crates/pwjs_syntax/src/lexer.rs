use std::borrow::Cow;
use std::fmt;

use crate::source::SourceText;
use crate::token::{Span, Token, TokenKind, TokenValue};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub kind: LexErrorKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LexErrorKind {
    SourceTooLong,
    UnexpectedCharacter,
    UnterminatedComment,
    UnterminatedString,
    UnterminatedTemplate,
    UnterminatedRegExp,
    InvalidEscape,
    InvalidRegExpFlags,
    MissingDigits,
    MisplacedNumericSeparator,
    /// An identifier or digit directly after a number, as in `3in`.
    UnexpectedAfterNumber,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            LexErrorKind::SourceTooLong => "source text is too long",
            LexErrorKind::UnexpectedCharacter => "unexpected character",
            LexErrorKind::UnterminatedComment => "unterminated comment",
            LexErrorKind::UnterminatedString => "unterminated string literal",
            LexErrorKind::UnterminatedTemplate => "unterminated template literal",
            LexErrorKind::UnterminatedRegExp => "unterminated regular expression literal",
            LexErrorKind::InvalidEscape => "invalid escape sequence",
            LexErrorKind::InvalidRegExpFlags => "invalid regular expression flags",
            LexErrorKind::MissingDigits => "expected digits in numeric literal",
            LexErrorKind::MisplacedNumericSeparator => "misplaced numeric separator",
            LexErrorKind::UnexpectedAfterNumber => {
                "identifier or digit directly after numeric literal"
            }
        })
    }
}

impl std::error::Error for LexError {}

/// Produces tokens on demand.
///
/// `/` and `}` are ambiguous without grammar context, so [`Lexer::next_token`]
/// always reads them as punctuators. Where the grammar expects a regular
/// expression or the rest of a template, the parser passes that token to
/// [`Lexer::relex_regexp`] or [`Lexer::relex_template_continuation`].
///
/// Cloning is cheap and gives the parser a checkpoint for lookahead. After an
/// error the position is unspecified.
#[derive(Debug, Clone)]
pub struct Lexer<'a> {
    source: &'a str,
    /// The same text, with its surrogates.
    original: SourceText<'a>,
    pos: usize,
    /// Whether comments like in HTML are errors.
    is_module: bool,
}

type Lexed<'a> = Result<(TokenKind, TokenValue<'a>), LexErrorKind>;

impl<'a> Lexer<'a> {
    pub fn new(source: impl Into<SourceText<'a>>) -> Result<Self, LexError> {
        let original = source.into();
        let source = original.text;
        if u32::try_from(source.len()).is_err() {
            return Err(LexError {
                kind: LexErrorKind::SourceTooLong,
                span: Span { start: 0, end: 0 },
            });
        }
        Ok(Self {
            source,
            original,
            pos: 0,
            is_module: false,
        })
    }

    pub fn for_module(source: &'a str) -> Result<Self, LexError> {
        let is_module = true;
        Ok(Self {
            is_module,
            ..Self::new(source)?
        })
    }

    /// Returns the next token, or `Eof` repeatedly at the end of the source.
    pub fn next_token(&mut self) -> Result<Token<'a>, LexError> {
        let trivia_start = self.pos;
        let newline_before = self
            .skip_trivia()
            .map_err(|kind| self.error(kind, trivia_start))?;
        let start = self.pos;
        let result = self.scan_token();
        self.finish(start, newline_before, result)
    }

    /// Reads a regular expression that starts at `token`, a `/` or `/=`.
    pub fn relex_regexp(&mut self, token: &Token<'a>) -> Result<Token<'a>, LexError> {
        debug_assert!(matches!(token.kind, TokenKind::Slash | TokenKind::SlashEq));
        let start = token.span.start as usize;
        self.pos = start + 1;
        let result = self.scan_regexp();
        self.finish(start, token.newline_before, result)
    }

    /// Reads the template part that starts at `token`, the `}` that closes a
    /// substitution.
    pub fn relex_template_continuation(
        &mut self,
        token: &Token<'a>,
    ) -> Result<Token<'a>, LexError> {
        debug_assert_eq!(token.kind, TokenKind::RBrace);
        let start = token.span.start as usize;
        self.pos = start + 1;
        let result = self.scan_template(TokenKind::TemplateTail, TokenKind::TemplateMiddle);
        self.finish(start, token.newline_before, result)
    }

    fn finish(
        &self,
        start: usize,
        newline_before: bool,
        result: Lexed<'a>,
    ) -> Result<Token<'a>, LexError> {
        let (kind, value) = result.map_err(|kind| self.error(kind, start))?;
        Ok(Token {
            kind,
            span: self.span_from(start),
            newline_before,
            value,
        })
    }

    fn error(&self, kind: LexErrorKind, start: usize) -> LexError {
        LexError {
            kind,
            span: self.span_from(start),
        }
    }

    fn span_from(&self, start: usize) -> Span {
        // `new` checked that every offset fits in a u32.
        Span {
            start: start as u32,
            end: self.pos as u32,
        }
    }

    // Cursor

    fn peek(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    fn peek_byte(&self) -> Option<u8> {
        self.byte_at(0)
    }

    fn byte_at(&self, offset: usize) -> Option<u8> {
        self.source.as_bytes().get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Consumes `byte`, which must be ASCII, if it comes next.
    fn eat(&mut self, byte: u8) -> bool {
        debug_assert!(byte.is_ascii());
        let found = self.peek_byte() == Some(byte);
        self.pos += usize::from(found);
        found
    }

    // Trivia

    /// Skips whitespace and comments. Returns whether a newline was crossed.
    fn skip_trivia(&mut self) -> Result<bool, LexErrorKind> {
        if self.pos == 0 && self.source.starts_with("#!") {
            self.skip_line();
        }
        let mut newline = false;
        let is_at_start = self.pos == 0;
        while let Some(c) = self.peek() {
            match c {
                // Comments like in HTML, for old scripts.
                '<' if !self.is_module && self.source[self.pos..].starts_with("<!--") => {
                    self.skip_line();
                }
                '-' if !self.is_module
                    && (newline || is_at_start)
                    && self.source[self.pos..].starts_with("-->") =>
                {
                    self.skip_line();
                }
                '/' if self.byte_at(1) == Some(b'/') => self.skip_line(),
                '/' if self.byte_at(1) == Some(b'*') => newline |= self.skip_block_comment()?,
                _ if is_line_terminator(c) => {
                    newline = true;
                    self.bump();
                }
                _ if is_whitespace(c) => {
                    self.bump();
                }
                _ => break,
            }
        }
        Ok(newline)
    }

    /// Stops before the line terminator so that the caller still sees it.
    fn skip_line(&mut self) {
        while self.peek().is_some_and(|c| !is_line_terminator(c)) {
            self.bump();
        }
    }

    fn skip_block_comment(&mut self) -> Result<bool, LexErrorKind> {
        self.pos += 2;
        let mut newline = false;
        loop {
            match self.bump() {
                None => return Err(LexErrorKind::UnterminatedComment),
                Some('*') if self.eat(b'/') => return Ok(newline),
                Some(c) => newline |= is_line_terminator(c),
            }
        }
    }

    // Tokens

    fn scan_token(&mut self) -> Lexed<'a> {
        let Some(c) = self.peek() else {
            return Ok((TokenKind::Eof, TokenValue::None));
        };
        match c {
            '0'..='9' => self.scan_number(),
            '.' if self.byte_at(1).is_some_and(|b| b.is_ascii_digit()) => self.scan_number(),
            '"' | '\'' => {
                self.bump();
                self.scan_string(c)
            }
            '`' => {
                self.bump();
                self.scan_template(TokenKind::TemplateNoSubstitution, TokenKind::TemplateHead)
            }
            '#' => {
                self.bump();
                let (name, escaped) = self.scan_name()?;
                Ok((
                    TokenKind::PrivateIdentifier,
                    TokenValue::Name { name, escaped },
                ))
            }
            _ if c == '\\' || is_id_start(c) => self.scan_word(),
            _ => {
                self.bump();
                let kind = self
                    .scan_punctuator(c)
                    .ok_or(LexErrorKind::UnexpectedCharacter)?;
                Ok((kind, TokenValue::None))
            }
        }
    }

    /// Reads a punctuator whose first character `c` is already consumed.
    fn scan_punctuator(&mut self, c: char) -> Option<TokenKind> {
        use TokenKind::*;
        Some(match c {
            '{' => LBrace,
            '}' => RBrace,
            '(' => LParen,
            ')' => RParen,
            '[' => LBracket,
            ']' => RBracket,
            ';' => Semicolon,
            ',' => Comma,
            ':' => Colon,
            '~' => Tilde,
            '@' => At,
            '.' => {
                if self.source[self.pos..].starts_with("..") {
                    self.pos += 2;
                    Ellipsis
                } else {
                    Dot
                }
            }
            '?' => {
                if self.eat(b'?') {
                    self.or_eq(QuestionQuestion, QuestionQuestionEq)
                } else if self.peek_byte() == Some(b'.')
                    // `a?.5:b` is a conditional with the number `.5`.
                    && !self.byte_at(1).is_some_and(|b| b.is_ascii_digit())
                {
                    self.pos += 1;
                    QuestionDot
                } else {
                    Question
                }
            }
            '=' => {
                if self.eat(b'>') {
                    Arrow
                } else if self.eat(b'=') {
                    self.or_eq(EqEq, EqEqEq)
                } else {
                    Eq
                }
            }
            '!' => {
                if self.eat(b'=') {
                    self.or_eq(BangEq, BangEqEq)
                } else {
                    Bang
                }
            }
            '+' => {
                if self.eat(b'+') {
                    PlusPlus
                } else {
                    self.or_eq(Plus, PlusEq)
                }
            }
            '-' => {
                if self.eat(b'-') {
                    MinusMinus
                } else {
                    self.or_eq(Minus, MinusEq)
                }
            }
            '*' => {
                if self.eat(b'*') {
                    self.or_eq(StarStar, StarStarEq)
                } else {
                    self.or_eq(Star, StarEq)
                }
            }
            '/' => self.or_eq(Slash, SlashEq),
            '%' => self.or_eq(Percent, PercentEq),
            '^' => self.or_eq(Caret, CaretEq),
            '<' => {
                if self.eat(b'<') {
                    self.or_eq(Shl, ShlEq)
                } else {
                    self.or_eq(Lt, LtEq)
                }
            }
            '>' => {
                if !self.eat(b'>') {
                    self.or_eq(Gt, GtEq)
                } else if !self.eat(b'>') {
                    self.or_eq(Shr, ShrEq)
                } else {
                    self.or_eq(UShr, UShrEq)
                }
            }
            '&' => {
                if self.eat(b'&') {
                    self.or_eq(AmpAmp, AmpAmpEq)
                } else {
                    self.or_eq(Amp, AmpEq)
                }
            }
            '|' => {
                if self.eat(b'|') {
                    self.or_eq(PipePipe, PipePipeEq)
                } else {
                    self.or_eq(Pipe, PipeEq)
                }
            }
            _ => return None,
        })
    }

    fn or_eq(&mut self, plain: TokenKind, with_eq: TokenKind) -> TokenKind {
        if self.eat(b'=') { with_eq } else { plain }
    }

    // Names

    fn scan_word(&mut self) -> Lexed<'a> {
        let (name, escaped) = self.scan_name()?;
        let kind = match TokenKind::from_reserved_word(&name) {
            Some(keyword) if !escaped => return Ok((keyword, TokenValue::None)),
            Some(_) => TokenKind::EscapedKeyword,
            None => TokenKind::Identifier,
        };
        Ok((kind, TokenValue::Name { name, escaped }))
    }

    /// Reads an identifier name. Returns it with whether it had any escape.
    fn scan_name(&mut self) -> Result<(Cow<'a, str>, bool), LexErrorKind> {
        let start = self.pos;
        // Filled only once an escape makes the name differ from the source.
        let mut unescaped: Option<String> = None;
        let mut first = true;
        while let Some(next) = self.peek() {
            let allowed = if first { is_id_start } else { is_id_continue };
            let c = if next == '\\' {
                let prefix = &self.source[start..self.pos];
                unescaped.get_or_insert_with(|| prefix.to_owned());
                self.bump();
                if !self.eat(b'u') {
                    return Err(LexErrorKind::InvalidEscape);
                }
                self.scan_unicode_escape()
                    .and_then(char::from_u32)
                    .filter(|&c| allowed(c))
                    .ok_or(LexErrorKind::InvalidEscape)?
            } else if allowed(next) {
                self.bump();
                next
            } else {
                break;
            };
            if let Some(name) = &mut unescaped {
                name.push(c);
            }
            first = false;
        }
        if first {
            return Err(LexErrorKind::UnexpectedCharacter);
        }
        Ok(match unescaped {
            Some(name) => (Cow::Owned(name), true),
            None => (Cow::Borrowed(&self.source[start..self.pos]), false),
        })
    }

    // Numbers

    fn scan_number(&mut self) -> Lexed<'a> {
        let (kind, value) = self.scan_number_body()?;
        // `3in []` and `0b12` are errors, not two tokens.
        if self.peek().is_some_and(|c| c == '\\' || is_id_continue(c)) {
            return Err(LexErrorKind::UnexpectedAfterNumber);
        }
        Ok((kind, value))
    }

    fn scan_number_body(&mut self) -> Lexed<'a> {
        let start = self.pos;
        let mut legacy = false;
        if self.peek_byte() == Some(b'0') {
            match self.byte_at(1) {
                Some(b'x' | b'X') => return self.scan_radix_number(16),
                Some(b'o' | b'O') => return self.scan_radix_number(8),
                Some(b'b' | b'B') => return self.scan_radix_number(2),
                Some(b'_') => return Err(LexErrorKind::MisplacedNumericSeparator),
                Some(b'0'..=b'9') => {
                    legacy = true;
                    while self.peek_byte().is_some_and(|b| b.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    let digits = &self.source[start..self.pos];
                    if !digits.contains(['8', '9']) {
                        let value = parse_power_of_two_radix(digits, 8);
                        return Ok((TokenKind::Number, TokenValue::Number { value, legacy }));
                    }
                    // `089` is decimal and may continue as `089.5`.
                }
                _ => {}
            }
        }

        if !legacy && self.peek_byte() != Some(b'.') {
            self.scan_digits(10)?;
            let digits = &self.source[start..self.pos];
            if self.eat(b'n') {
                return Ok((
                    TokenKind::BigInt,
                    TokenValue::BigInt(without_separators(digits)),
                ));
            }
        }
        if self.eat(b'.') {
            self.scan_digits(10)?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            if !self.scan_digits(10)? {
                return Err(LexErrorKind::MissingDigits);
            }
        }
        let text = without_separators(&self.source[start..self.pos]);
        let value = text
            .parse()
            .expect("the scanned text is a valid Rust float literal");
        Ok((TokenKind::Number, TokenValue::Number { value, legacy }))
    }

    fn scan_radix_number(&mut self, radix: u32) -> Lexed<'a> {
        let start = self.pos;
        self.pos += 2;
        if !self.scan_digits(radix)? {
            return Err(LexErrorKind::MissingDigits);
        }
        let text = without_separators(&self.source[start..self.pos]);
        if self.eat(b'n') {
            return Ok((TokenKind::BigInt, TokenValue::BigInt(text)));
        }
        let value = parse_power_of_two_radix(&text[2..], radix);
        Ok((
            TokenKind::Number,
            TokenValue::Number {
                value,
                legacy: false,
            },
        ))
    }

    /// Consumes digits and separators. Returns whether there was any digit.
    fn scan_digits(&mut self, radix: u32) -> Result<bool, LexErrorKind> {
        let mut after_digit = false;
        let mut any = false;
        while let Some(b) = self.peek_byte() {
            if char::from(b).is_digit(radix) {
                after_digit = true;
                any = true;
            } else if b == b'_' {
                if !after_digit {
                    return Err(LexErrorKind::MisplacedNumericSeparator);
                }
                after_digit = false;
            } else {
                break;
            }
            self.pos += 1;
        }
        if any && !after_digit {
            return Err(LexErrorKind::MisplacedNumericSeparator);
        }
        Ok(any)
    }

    // Strings and templates

    fn scan_string(&mut self, quote: char) -> Lexed<'a> {
        let mut value = Vec::new();
        let mut legacy = false;
        loop {
            match self.bump() {
                // U+2028 and U+2029 are allowed in strings, unlike CR and LF.
                None | Some('\n' | '\r') => return Err(LexErrorKind::UnterminatedString),
                Some('\\') => match self.scan_escape(&mut value) {
                    Escape::Valid => {}
                    Escape::Legacy => legacy = true,
                    Escape::Invalid => {
                        return Err(if self.peek().is_none() {
                            LexErrorKind::UnterminatedString
                        } else {
                            LexErrorKind::InvalidEscape
                        });
                    }
                },
                Some(c) if c == quote => {
                    return Ok((TokenKind::String, TokenValue::String { value, legacy }));
                }
                Some(c) => self.push_last(&mut value, c),
            }
        }
    }

    /// Reads template characters up to a closing backtick, giving `complete`,
    /// or up to `${`, giving `open`.
    fn scan_template(&mut self, complete: TokenKind, open: TokenKind) -> Lexed<'a> {
        let start = self.pos;
        let mut cooked = Vec::new();
        let mut valid = true;
        let (kind, end) = loop {
            let end = self.pos;
            match self.bump() {
                None => return Err(LexErrorKind::UnterminatedTemplate),
                Some('`') => break (complete, end),
                Some('$') if self.eat(b'{') => break (open, end),
                Some('\\') => {
                    // An invalid escape leaves the position right after its first
                    // character, so scanning still finds the end of the template.
                    valid &= matches!(self.scan_escape(&mut cooked), Escape::Valid);
                }
                Some('\r') => {
                    self.eat(b'\n');
                    cooked.push(u16::from(b'\n'));
                }
                Some(c) => self.push_last(&mut cooked, c),
            }
        };
        let mut raw = self.original.units(start, end);
        let (cr, lf) = (u16::from(b'\r'), u16::from(b'\n'));
        if raw.contains(&cr) {
            let mut after_cr = false;
            raw.retain(|unit| !(std::mem::replace(&mut after_cr, *unit == cr) && *unit == lf));
            raw.iter_mut()
                .filter(|unit| **unit == cr)
                .for_each(|unit| *unit = lf);
        }
        let cooked = valid.then_some(cooked);
        Ok((kind, TokenValue::Template { cooked, raw }))
    }

    /// Adds `c`, which was just read, as it is in the original source.
    fn push_last(&self, out: &mut Vec<u16>, c: char) {
        if c == char::REPLACEMENT_CHARACTER
            && let Some(unit) = self.original.surrogate_at(self.pos - c.len_utf8())
        {
            out.push(unit);
        } else {
            push_char(out, c);
        }
    }

    /// Reads an escape whose backslash is already consumed.
    fn scan_escape(&mut self, out: &mut Vec<u16>) -> Escape {
        let Some(c) = self.bump() else {
            return Escape::Invalid;
        };
        let unit = match c {
            'b' => 0x08,
            't' => 0x09,
            'n' => 0x0A,
            'v' => 0x0B,
            'f' => 0x0C,
            'r' => 0x0D,
            '\r' => {
                self.eat(b'\n');
                return Escape::Valid;
            }
            '\n' | '\u{2028}' | '\u{2029}' => return Escape::Valid,
            'x' => {
                let start = self.pos;
                let Some(unit) = self.scan_hex_digits(2) else {
                    self.pos = start;
                    return Escape::Invalid;
                };
                unit as u16
            }
            'u' => {
                let start = self.pos;
                let Some(code_point) = self.scan_unicode_escape() else {
                    self.pos = start;
                    return Escape::Invalid;
                };
                push_code_point(out, code_point);
                return Escape::Valid;
            }
            '0' if !self.peek_byte().is_some_and(|b| b.is_ascii_digit()) => 0,
            '0'..='7' => {
                let mut unit = c as u16 - u16::from(b'0');
                // At most three digits, and at most 0o377.
                let more = if c <= '3' { 2 } else { 1 };
                for _ in 0..more {
                    let Some(digit @ b'0'..=b'7') = self.peek_byte() else {
                        break;
                    };
                    unit = unit * 8 + u16::from(digit - b'0');
                    self.pos += 1;
                }
                out.push(unit);
                return Escape::Legacy;
            }
            '8' | '9' => {
                out.push(c as u16);
                return Escape::Legacy;
            }
            _ => {
                self.push_last(out, c);
                return Escape::Valid;
            }
        };
        out.push(unit);
        Escape::Valid
    }

    /// Reads what follows `\u`: four hex digits or a braced code point.
    fn scan_unicode_escape(&mut self) -> Option<u32> {
        if !self.eat(b'{') {
            return self.scan_hex_digits(4);
        }
        let mut code_point = self.scan_hex_digits(1)?;
        while !self.eat(b'}') {
            code_point = code_point * 16 + self.scan_hex_digits(1)?;
            if code_point > 0x10FFFF {
                return None;
            }
        }
        Some(code_point)
    }

    fn scan_hex_digits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = value * 16 + char::from(self.peek_byte()?).to_digit(16)?;
            self.pos += 1;
        }
        Some(value)
    }

    // Regular expressions

    /// Reads a regular expression whose opening `/` is already consumed.
    fn scan_regexp(&mut self) -> Lexed<'a> {
        let start = self.pos;
        let mut in_class = false;
        loop {
            let mut c = self.bump();
            let escaped = c == Some('\\');
            if escaped {
                c = self.bump();
            }
            match c {
                None => return Err(LexErrorKind::UnterminatedRegExp),
                Some(c) if is_line_terminator(c) => return Err(LexErrorKind::UnterminatedRegExp),
                Some(_) if escaped => {}
                Some('[') => in_class = true,
                Some(']') => in_class = false,
                Some('/') if !in_class => break,
                Some(_) => {}
            }
        }
        let pattern = self.original.units(start, self.pos - 1);

        let flags_start = self.pos;
        while self.peek().is_some_and(is_id_continue) {
            self.bump();
        }
        if self.peek_byte() == Some(b'\\') {
            return Err(LexErrorKind::InvalidRegExpFlags);
        }
        let flags = &self.source[flags_start..self.pos];
        Ok((TokenKind::RegExp, TokenValue::RegExp { pattern, flags }))
    }
}

enum Escape {
    Valid,
    /// Allowed only in sloppy-mode strings.
    Legacy,
    Invalid,
}

pub fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Does not include line terminators.
pub fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\u{0B}' | '\u{0C}' | ' ' | '\u{A0}' | '\u{FEFF}'
        // The remaining characters in the Space_Separator category.
        | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

fn is_id_start(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphabetic() || matches!(c, '$' | '_')
    } else {
        unicode_id_start::is_id_start_unicode(c)
    }
}

fn is_id_continue(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || matches!(c, '$' | '_')
    } else {
        // Zero-width non-joiner and joiner.
        matches!(c, '\u{200C}' | '\u{200D}') || unicode_id_start::is_id_continue_unicode(c)
    }
}

fn push_char(out: &mut Vec<u16>, c: char) {
    out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
}

/// Unlike [`push_char`], accepts lone surrogates.
fn push_code_point(out: &mut Vec<u16>, code_point: u32) {
    match char::from_u32(code_point) {
        Some(c) => push_char(out, c),
        None => out.push(code_point as u16),
    }
}

fn without_separators(text: &str) -> Cow<'_, str> {
    if text.contains('_') {
        Cow::Owned(text.replace('_', ""))
    } else {
        Cow::Borrowed(text)
    }
}

/// Converts digits in base 2, 8 or 16 to the nearest double, ties to even.
///
/// Accumulating in an `f64` would round at every digit and can end up one unit
/// off, so this keeps 64 significant bits and folds the rest into the lowest.
///
/// Panics if `digits` has anything but digits of that base.
pub fn parse_power_of_two_radix(digits: &str, radix: u32) -> f64 {
    let bits_per_digit = radix.trailing_zeros();
    let mut mantissa: u64 = 0;
    let mut dropped_bits: u64 = 0;
    let mut dropped_nonzero = false;
    for c in digits.chars() {
        let digit = c.to_digit(radix).expect("the caller checked every digit");
        for shift in (0..bits_per_digit).rev() {
            let bit = u64::from(digit >> shift & 1);
            if mantissa >> 63 == 0 {
                mantissa = mantissa << 1 | bit;
            } else {
                dropped_bits += 1;
                dropped_nonzero |= bit == 1;
            }
        }
    }
    let scale = if dropped_bits <= 1023 {
        f64::from_bits((1023 + dropped_bits) << 52)
    } else {
        f64::INFINITY
    };
    (mantissa | u64::from(dropped_nonzero)) as f64 * scale
}
