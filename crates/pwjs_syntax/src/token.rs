use std::borrow::Cow;

/// A half-open range of byte offsets into the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    /// Returns the 1-based line and column of the start of the span. Columns
    /// count characters.
    pub fn line_column(self, source: &str) -> (usize, usize) {
        let before = &source[..self.start as usize];
        let mut line = 1;
        let mut line_start = 0;
        for (i, c) in before.char_indices() {
            let ends_line = match c {
                // A CRLF pair ends the line once, at the LF.
                '\r' => !source[i + 1..].starts_with('\n'),
                '\n' | '\u{2028}' | '\u{2029}' => true,
                _ => false,
            };
            if ends_line {
                line += 1;
                line_start = i + c.len_utf8();
            }
        }
        (line, before[line_start..].chars().count() + 1)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token<'a> {
    pub kind: TokenKind,
    pub span: Span,
    /// Whether a line terminator separates this token from the previous one.
    /// Drives automatic semicolon insertion.
    pub newline_before: bool,
    pub value: TokenValue<'a>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenValue<'a> {
    None,
    /// Identifiers, private identifiers (without `#`) and escaped keywords.
    Name {
        name: Cow<'a, str>,
        /// Contextual keywords such as `async` lose their meaning when escaped.
        escaped: bool,
    },
    Number {
        value: f64,
        /// `010` or `08`: an early error in strict mode.
        legacy: bool,
    },
    /// Digits with any radix prefix, without separators or the `n` suffix.
    BigInt(Cow<'a, str>),
    /// UTF-16 code units, because JS strings may hold lone surrogates.
    String {
        value: Vec<u16>,
        /// Contains `\1`, `\08`, `\8` or similar: an early error in strict mode.
        legacy: bool,
    },
    Template {
        /// `None` if an escape is invalid, which only tagged templates allow.
        cooked: Option<Vec<u16>>,
        raw: Vec<u16>,
    },
    /// The pattern and flags are not validated here.
    RegExp {
        pattern: Vec<u16>,
        flags: &'a str,
    },
}

macro_rules! token_kinds {
    (
        keywords { $($keyword:ident = $text:literal,)* }
        others { $($(#[$meta:meta])* $other:ident,)* }
    ) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum TokenKind {
            $($(#[$meta])* $other,)*
            $($keyword,)*
        }

        impl TokenKind {
            /// Looks up a word that is reserved in every context.
            pub(crate) fn from_reserved_word(word: &str) -> Option<Self> {
                match word {
                    $($text => Some(Self::$keyword),)*
                    _ => None,
                }
            }
        }
    };
}

token_kinds! {
    keywords {
        Break = "break",
        Case = "case",
        Catch = "catch",
        Class = "class",
        Const = "const",
        Continue = "continue",
        Debugger = "debugger",
        Default = "default",
        Delete = "delete",
        Do = "do",
        Else = "else",
        Enum = "enum",
        Export = "export",
        Extends = "extends",
        False = "false",
        Finally = "finally",
        For = "for",
        Function = "function",
        If = "if",
        Import = "import",
        In = "in",
        Instanceof = "instanceof",
        New = "new",
        Null = "null",
        Return = "return",
        Super = "super",
        Switch = "switch",
        This = "this",
        Throw = "throw",
        True = "true",
        Try = "try",
        Typeof = "typeof",
        Var = "var",
        Void = "void",
        While = "while",
        With = "with",
    }
    others {
        Eof,
        /// Includes contextual words such as `let`, `await`, `yield` and `async`.
        Identifier,
        /// A reserved word spelled with a Unicode escape. Valid only where any
        /// identifier name is, such as after a dot.
        EscapedKeyword,
        PrivateIdentifier,
        Number,
        BigInt,
        String,
        RegExp,
        /// `` `text` ``
        TemplateNoSubstitution,
        /// `` `text${ ``
        TemplateHead,
        /// `}text${`
        TemplateMiddle,
        /// `` }text` ``
        TemplateTail,

        LBrace,
        RBrace,
        LParen,
        RParen,
        LBracket,
        RBracket,
        Dot,
        Ellipsis,
        Semicolon,
        Comma,
        Colon,
        Question,
        QuestionDot,
        QuestionQuestion,
        Arrow,
        Tilde,
        At,
        Bang,

        Lt,
        Gt,
        LtEq,
        GtEq,
        EqEq,
        BangEq,
        EqEqEq,
        BangEqEq,

        Plus,
        Minus,
        Star,
        Slash,
        Percent,
        StarStar,
        PlusPlus,
        MinusMinus,
        Shl,
        Shr,
        UShr,
        Amp,
        Pipe,
        Caret,
        AmpAmp,
        PipePipe,

        Eq,
        PlusEq,
        MinusEq,
        StarEq,
        SlashEq,
        PercentEq,
        StarStarEq,
        ShlEq,
        ShrEq,
        UShrEq,
        AmpEq,
        PipeEq,
        CaretEq,
        AmpAmpEq,
        PipePipeEq,
        QuestionQuestionEq,
    }
}
