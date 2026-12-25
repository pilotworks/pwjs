use pwjs_syntax::{LexErrorKind, Lexer, Token, TokenKind, TokenValue};

use LexErrorKind::*;
use TokenKind as T;

fn lex(source: &str) -> Result<Vec<Token<'_>>, LexErrorKind> {
    let mut lexer = Lexer::new(source).unwrap();
    let mut tokens = Vec::new();
    loop {
        let token = lexer.next_token().map_err(|err| err.kind)?;
        if token.kind == T::Eof {
            return Ok(tokens);
        }
        tokens.push(token);
    }
}

fn kinds(source: &str) -> Vec<TokenKind> {
    let tokens = lex(source).unwrap_or_else(|err| panic!("{source:?}: {err:?}"));
    tokens.into_iter().map(|token| token.kind).collect()
}

#[track_caller]
fn single(source: &str) -> Token<'_> {
    let mut tokens = lex(source).unwrap_or_else(|err| panic!("{source:?}: {err:?}"));
    assert_eq!(tokens.len(), 1, "{source:?}: {tokens:?}");
    tokens.remove(0)
}

#[track_caller]
fn assert_error(source: &str, expected: LexErrorKind) {
    assert_eq!(lex(source), Err(expected), "{source:?}");
}

#[track_caller]
fn assert_number(source: &str, expected: f64) {
    match single(source).value {
        TokenValue::Number { value, .. } => {
            assert_eq!(value.to_bits(), expected.to_bits(), "{source}: {value}");
        }
        other => panic!("{source:?}: {other:?}"),
    }
}

/// Returns the string value and its legacy flag.
#[track_caller]
fn string(source: &str) -> (Vec<u16>, bool) {
    match single(source).value {
        TokenValue::String { value, legacy } => (value, legacy),
        other => panic!("{source:?}: {other:?}"),
    }
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

#[test]
fn eof_repeats() {
    let mut lexer = Lexer::new("  ").unwrap();
    for _ in 0..2 {
        let token = lexer.next_token().unwrap();
        assert_eq!((token.kind, token.span.start), (T::Eof, 2));
    }
}

#[test]
fn punctuators() {
    let all = [
        ("{", T::LBrace),
        ("}", T::RBrace),
        ("(", T::LParen),
        (")", T::RParen),
        ("[", T::LBracket),
        ("]", T::RBracket),
        (".", T::Dot),
        ("...", T::Ellipsis),
        (";", T::Semicolon),
        (",", T::Comma),
        (":", T::Colon),
        ("?", T::Question),
        ("?.", T::QuestionDot),
        ("??", T::QuestionQuestion),
        ("=>", T::Arrow),
        ("~", T::Tilde),
        ("!", T::Bang),
        ("<", T::Lt),
        (">", T::Gt),
        ("<=", T::LtEq),
        (">=", T::GtEq),
        ("==", T::EqEq),
        ("!=", T::BangEq),
        ("===", T::EqEqEq),
        ("!==", T::BangEqEq),
        ("+", T::Plus),
        ("-", T::Minus),
        ("*", T::Star),
        ("/", T::Slash),
        ("%", T::Percent),
        ("**", T::StarStar),
        ("++", T::PlusPlus),
        ("--", T::MinusMinus),
        ("<<", T::Shl),
        (">>", T::Shr),
        (">>>", T::UShr),
        ("&", T::Amp),
        ("|", T::Pipe),
        ("^", T::Caret),
        ("&&", T::AmpAmp),
        ("||", T::PipePipe),
        ("=", T::Eq),
        ("+=", T::PlusEq),
        ("-=", T::MinusEq),
        ("*=", T::StarEq),
        ("/=", T::SlashEq),
        ("%=", T::PercentEq),
        ("**=", T::StarStarEq),
        ("<<=", T::ShlEq),
        (">>=", T::ShrEq),
        (">>>=", T::UShrEq),
        ("&=", T::AmpEq),
        ("|=", T::PipeEq),
        ("^=", T::CaretEq),
        ("&&=", T::AmpAmpEq),
        ("||=", T::PipePipeEq),
        ("??=", T::QuestionQuestionEq),
    ];
    for (source, kind) in all {
        let token = single(source);
        assert_eq!(token.kind, kind, "{source}");
        assert_eq!(token.span.end as usize, source.len(), "{source}");
    }
}

#[test]
fn punctuators_take_the_longest_match() {
    assert_eq!(
        kinds("a+++b"),
        [T::Identifier, T::PlusPlus, T::Plus, T::Identifier]
    );
    assert_eq!(kinds(".."), [T::Dot, T::Dot]);
    assert_eq!(kinds("===="), [T::EqEqEq, T::Eq]);
    assert_eq!(
        kinds("a?.b"),
        [T::Identifier, T::QuestionDot, T::Identifier]
    );
    assert_eq!(
        kinds("a?.5:b"),
        [
            T::Identifier,
            T::Question,
            T::Number,
            T::Colon,
            T::Identifier
        ]
    );
}

#[test]
fn keywords_and_identifiers() {
    assert_eq!(kinds("if instanceof null"), [T::If, T::Instanceof, T::Null]);
    // Contextual words are left to the parser.
    for word in [
        "let",
        "async",
        "await",
        "yield",
        "static",
        "of",
        "undefined",
    ] {
        assert_eq!(single(word).kind, T::Identifier, "{word}");
    }
    for name in ["$", "_a1", "iff", "tiếng", "変数", "𠮷", "a\u{200D}b"] {
        let token = single(name);
        let value = TokenValue::Name {
            name: name.into(),
            escaped: false,
        };
        assert_eq!((token.kind, token.value), (T::Identifier, value));
    }
}

#[test]
fn escaped_names() {
    for (source, expected, kind) in [
        (r"\u0061bc", "abc", T::Identifier),
        (r"a\u{62}c", "abc", T::Identifier),
        (r"\u{20BB7}", "𠮷", T::Identifier),
        (r"l\u0065t", "let", T::Identifier),
        (r"\u0069f", "if", T::EscapedKeyword),
        (r"#\u0061", "a", T::PrivateIdentifier),
    ] {
        let token = single(source);
        let value = TokenValue::Name {
            name: expected.into(),
            escaped: true,
        };
        assert_eq!((token.kind, token.value), (kind, value), "{source}");
    }
    for source in [
        r"\u0031a",
        r"a\u002D",
        r"\x61",
        r"\u{110000}",
        r"\u{}",
        r"\u{61",
        r"\u006",
        // A surrogate pair does not combine in a name.
        r"\uD842\uDFB7",
    ] {
        assert_error(source, InvalidEscape);
    }
}

#[test]
fn private_identifiers() {
    assert_eq!(kinds("this.#x"), [T::This, T::Dot, T::PrivateIdentifier]);
    assert_error("# x", UnexpectedCharacter);
    assert_error("#1", UnexpectedCharacter);
}

#[test]
fn numbers() {
    for (source, expected) in [
        ("0", 0.0),
        ("42", 42.0),
        ("5.", 5.0),
        (".5", 0.5),
        ("1.5e3", 1500.0),
        ("1.e+2", 100.0),
        ("1E-2", 0.01),
        ("1_000.2_5e1_0", 1000.25e10),
        ("0xFf", 255.0),
        ("0O17", 15.0),
        ("0b1_01", 5.0),
        ("1e999", f64::INFINITY),
        ("5e-324", f64::from_bits(1)),
        ("9007199254740993", 9007199254740992.0),
    ] {
        assert_number(source, expected);
    }
}

#[test]
fn radix_numbers_round_once_to_even() {
    // 2^53 + 1 is a tie and rounds down to even; one more bit breaks the tie.
    assert_number("0x20000000000001", 9007199254740992.0);
    assert_number("0x20000000000003", 9007199254740996.0);
    assert_number("0x200000000000010000000000000000", 2f64.powi(117));
    assert_number(
        "0x200000000000010000000000000001",
        2f64.powi(117) + 2f64.powi(65),
    );
    assert_number(&format!("0x1{}", "0".repeat(255)), 2f64.powi(1020));
    assert_number(&format!("0x1{}", "0".repeat(256)), f64::INFINITY);
    assert_number(&format!("0x{}1", "0".repeat(400)), 1.0);
}

#[test]
fn legacy_numbers() {
    for (source, expected) in [("010", 8.0), ("00", 0.0), ("089", 89.0), ("08.5", 8.5)] {
        let value = TokenValue::Number {
            value: expected,
            legacy: true,
        };
        assert_eq!(single(source).value, value, "{source}");
    }
    // Legacy octals have no fraction, so the dot is a member access.
    assert_eq!(kinds("010.a"), [T::Number, T::Dot, T::Identifier]);
}

#[test]
fn bigints() {
    for (source, expected) in [("0n", "0"), ("1_0n", "10"), ("0xF_Fn", "0xFF")] {
        let token = single(source);
        assert_eq!(token.kind, T::BigInt);
        assert_eq!(token.value, TokenValue::BigInt(expected.into()));
    }
    for source in ["01n", "08n", "1.5n", "1e3n", ".5n"] {
        assert_error(source, UnexpectedAfterNumber);
    }
}

#[test]
fn malformed_numbers() {
    for source in [
        "1_", "1__0", "0_1", "1_.5", "1._5", "1e_5", "1e5_", "0x_1", "0x1_",
    ] {
        assert_error(source, MisplacedNumericSeparator);
    }
    for source in ["0x", "0b", "0xg", "0b2", "0o8", "1e", "1e+"] {
        assert_error(source, MissingDigits);
    }
    for source in ["3in", "0b12", "0o18", "1a", "08_1", "01_1", r"1\u0061"] {
        assert_error(source, UnexpectedAfterNumber);
    }
}

#[test]
fn strings() {
    for (source, expected) in [
        ("''", ""),
        ("'a\"b'", "a\"b"),
        (r#""\b\t\n\v\f\r\0""#, "\u{8}\t\n\u{B}\u{C}\r\0"),
        (r"'\x41\u0042\u{43}\q\''", "ABCq'"),
        ("'a\\\nb\\\r\nc\\\u{2028}d'", "abcd"),
        ("'\u{2028}\u{2029}'", "\u{2028}\u{2029}"),
        ("'xin chào 😀'", "xin chào 😀"),
        (r"'\uD83D\uDE00'", "😀"),
    ] {
        assert_eq!(string(source), (utf16(expected), false), "{source:?}");
    }
    assert_eq!(string(r"'\uD83D'"), (vec![0xD83D], false));
    assert_eq!(string(r"'\u{DE00}'"), (vec![0xDE00], false));
}

#[test]
fn legacy_string_escapes() {
    for (source, expected) in [
        (r"'\1'", "\u{1}"),
        (r"'\101'", "A"),
        (r"'\377'", "\u{FF}"),
        (r"'\400'", "\u{20}0"),
        (r"'\00'", "\0"),
        (r"'\08'", "\08"),
        (r"'\8\9'", "89"),
    ] {
        assert_eq!(string(source), (utf16(expected), true), "{source}");
    }
}

#[test]
fn malformed_strings() {
    for source in ["'", "'a", "'a\nb'", "'a\rb'", "'a\"", "'\\"] {
        assert_error(source, UnterminatedString);
    }
    for source in [r"'\x4'", r"'\u12'", r"'\u{110000}'", r"'\u{FFFFFFFFFF}'"] {
        assert_error(source, InvalidEscape);
    }
}

fn template(cooked: Option<&str>, raw: &str) -> TokenValue<'static> {
    TokenValue::Template {
        cooked: cooked.map(utf16),
        raw: utf16(raw),
    }
}

#[test]
fn templates_without_substitution() {
    for (source, cooked, raw) in [
        ("``", Some(""), ""),
        ("`a$b`", Some("a$b"), "a$b"),
        (r"`\n\``", Some("\n`"), r"\n\`"),
        ("`a\r\nb\rc\\\r\nd`", Some("a\nb\ncd"), "a\nb\nc\\\nd"),
        (r"`\1`", None, r"\1"),
        (r"`\01`", None, r"\01"),
        (r"`\u`", None, r"\u"),
        (r"`\u{12`", None, r"\u{12"),
        (r"`\xg`", None, r"\xg"),
    ] {
        let token = single(source);
        assert_eq!(token.kind, T::TemplateNoSubstitution);
        assert_eq!(token.value, template(cooked, raw), "{source:?}");
    }
    assert_error("`a", UnterminatedTemplate);
    assert_error("`a\\", UnterminatedTemplate);
}

#[test]
fn templates_with_substitutions() {
    let mut lexer = Lexer::new("`a${x}b${y}c`;").unwrap();
    let head = lexer.next_token().unwrap();
    assert_eq!(head.kind, T::TemplateHead);
    assert_eq!(head.value, template(Some("a"), "a"));

    for (kind, text) in [(T::TemplateMiddle, "b"), (T::TemplateTail, "c")] {
        assert_eq!(lexer.next_token().unwrap().kind, T::Identifier);
        let brace = lexer.next_token().unwrap();
        let part = lexer.relex_template_continuation(&brace).unwrap();
        assert_eq!(part.kind, kind);
        assert_eq!(part.value, template(Some(text), text));
        assert_eq!(part.span.start, brace.span.start);
    }
    assert_eq!(lexer.next_token().unwrap().kind, T::Semicolon);
}

fn regexp(source: &str) -> Result<Token<'_>, LexErrorKind> {
    let mut lexer = Lexer::new(source).unwrap();
    let slash = lexer.next_token().unwrap();
    lexer.relex_regexp(&slash).map_err(|err| err.kind)
}

#[test]
fn regular_expressions() {
    for (source, pattern, flags) in [
        ("/a/", "a", ""),
        ("/=b/gi", "=b", "gi"),
        (r"/\/[/\]]/u;", r"\/[/\]]", "u"),
    ] {
        let token = regexp(source).unwrap();
        assert_eq!(token.kind, T::RegExp);
        let pattern = pattern.encode_utf16().collect();
        assert_eq!(token.value, TokenValue::RegExp { pattern, flags });
    }
    for source in ["/a", "/a\n/", "/[/", "/a\\\n/", "/a\u{2028}/", "/a\\"] {
        assert_eq!(regexp(source), Err(UnterminatedRegExp), "{source:?}");
    }
    assert_eq!(regexp(r"/a/\u0067"), Err(InvalidRegExpFlags));
}

#[test]
fn comments_and_newlines() {
    for (source, newline_before) in [
        ("a b", false),
        ("a /* x */ b", false),
        ("a /* \n */ b", true),
        ("a // x\nb", true),
        ("a\rb", true),
        ("a\u{2028}b", true),
        ("a\u{FEFF}\u{A0}\u{3000}\tb", false),
        ("a /***/ b", false),
    ] {
        let tokens = lex(source).unwrap();
        assert_eq!(tokens.len(), 2, "{source:?}");
        assert_eq!(tokens[1].newline_before, newline_before, "{source:?}");
    }
    assert_error("/* a", UnterminatedComment);
    assert_error("/*/", UnterminatedComment);
}

#[test]
fn hashbang_only_at_the_start() {
    assert_eq!(kinds("#!/usr/bin/env pwjs\na"), [T::Identifier]);
    assert_error(" #!x", UnexpectedCharacter);
}

#[test]
fn spans_are_byte_offsets() {
    let source = "é = 'ü'";
    let texts: Vec<_> = lex(source)
        .unwrap()
        .iter()
        .map(|token| &source[token.span.start as usize..token.span.end as usize])
        .collect();
    assert_eq!(texts, ["é", "=", "'ü'"]);
}

#[test]
fn errors_carry_a_span() {
    let err = Lexer::new("  'ab").unwrap().next_token().unwrap_err();
    assert_eq!((err.span.start, err.span.end), (2, 5));
    assert_eq!(err.to_string(), "unterminated string literal");
}

/// Joins fragments in a fixed pseudo-random order. The lexer must not panic or
/// stall, and token spans must move forward.
#[test]
fn arbitrary_input_terminates() {
    const PARTS: &[&str] = &[
        "\\", "u", "{", "}", "`", "$", "${", "'", "\"", "/", "*", "0", "9", "_", ".", "e", "x",
        "n", "#", "!", "?", "\n", "\r", "\u{2028}", "é", "😀", "\0", " ", "[", "]", "=", ">",
    ];
    let mut state: u32 = 1;
    for _ in 0..20_000 {
        let mut source = String::new();
        for _ in 0..12 {
            // xorshift32
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            source.push_str(PARTS[state as usize % PARTS.len()]);
        }
        let mut lexer = Lexer::new(&source).unwrap();
        let mut end = 0;
        while let Ok(token) = lexer.next_token() {
            if token.kind == T::Eof {
                break;
            }
            assert!(token.span.start >= end && token.span.end > token.span.start);
            assert!(source.is_char_boundary(token.span.end as usize));
            end = token.span.end;
            match token.kind {
                T::Slash | T::SlashEq => drop(lexer.clone().relex_regexp(&token)),
                T::RBrace => drop(lexer.clone().relex_template_continuation(&token)),
                _ => {}
            }
        }
    }
}
