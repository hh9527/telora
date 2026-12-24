//! Stateful, lossless, pure-Rust lexer matching `tree-sitter-telora/grammar.js` & `scanner.c`.
use crate::{ParseError, Span, Token};

#[derive(Debug)]
pub struct Lexed {
    pub tokens: Vec<Token>,
    pub spans: Vec<Span>,
    pub errors: Vec<ParseError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexMode {
    Normal,
    DoubleQuoted,
    ConcatString,
    Interpolation { brace_depth: usize },
}

pub fn lex(source: &str) -> Lexed {
    lex_cancellable(source, &mut || false).expect("uncancelled lex")
}

pub fn lex_cancellable(source: &str, cancelled: &mut dyn FnMut() -> bool) -> Option<Lexed> {
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();
    let mut spans = Vec::new();
    let mut errors = Vec::new();
    let mut modes = vec![LexMode::Normal];
    let mut prev_non_trivia: Option<Token> = None;
    let mut steps = 0usize;

    while pos < bytes.len() {
        if steps % 256 == 0 && cancelled() {
            return None;
        }
        steps += 1;

        let mode = *modes.last().expect("mode stack non-empty");
        match mode {
            LexMode::DoubleQuoted => {
                if bytes[pos] == b'"' {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::DoubleQuote, pos..pos + 1);
                    pos += 1;
                    modes.pop();
                } else if bytes[pos] == b'\\' {
                    let (tok, end, err) = scan_escape(source, pos, false, cancelled)?;
                    if let Some(msg) = err {
                        errors.push(ParseError::new(pos..end, msg));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, pos..end);
                    pos = end;
                } else {
                    let end = scan_string_text(bytes, pos, b'"', cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringText, pos..end);
                    pos = end;
                }
            }
            LexMode::ConcatString => {
                if bytes[pos] == b'`' {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::Backtick, pos..pos + 1);
                    pos += 1;
                    modes.pop();
                } else if bytes[pos] == b'\\' && pos + 1 < bytes.len() && bytes[pos + 1] == b'{' {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::InterpolationStart, pos..pos + 2);
                    pos += 2;
                    modes.push(LexMode::Interpolation { brace_depth: 0 });
                } else if bytes[pos] == b'\\' {
                    let (tok, end, err) = scan_escape(source, pos, true, cancelled)?;
                    if let Some(msg) = err {
                        errors.push(ParseError::new(pos..end, msg));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, pos..end);
                    pos = end;
                } else {
                    let end = scan_string_text(bytes, pos, b'`', cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringText, pos..end);
                    pos = end;
                }
            }
            LexMode::Normal | LexMode::Interpolation { .. } => {
                let b = bytes[pos];

                // Whitespace extras
                if b == b' ' {
                    let end = scan_byte_run(bytes, pos, b' ', cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::Whitespace, pos..end);
                    pos = end;
                    continue;
                }
                if b == b'\t' {
                    let end = scan_byte_run(bytes, pos, b'\t', cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::Whitespace, pos..end);
                    pos = end;
                    continue;
                }
                if b == b'\r' {
                    let end = if pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
                        pos + 2
                    } else {
                        pos + 1
                    };
                    push_trivia(&mut tokens, &mut spans, Token::Whitespace, pos..end);
                    pos = end;
                    continue;
                }
                if b == b'\n' || b == 0x0B || b == 0x0C {
                    push_trivia(&mut tokens, &mut spans, Token::Whitespace, pos..pos + 1);
                    pos += 1;
                    continue;
                }
                // Line comment
                if b == b'#' {
                    let end = scan_comment(bytes, pos, cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::Comment, pos..end);
                    pos = end;
                    continue;
                }

                // Braces with interpolation tracking
                if b == b'{' {
                    if let Some(LexMode::Interpolation { brace_depth }) = modes.last_mut() {
                        *brace_depth += 1;
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::LBrace, pos..pos + 1);
                    pos += 1;
                    continue;
                }
                if b == b'}' {
                    if let Some(LexMode::Interpolation { brace_depth }) = modes.last_mut() {
                        if *brace_depth == 0 {
                            modes.pop();
                        } else {
                            *brace_depth -= 1;
                        }
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::RBrace, pos..pos + 1);
                    pos += 1;
                    continue;
                }

                // Strings
                if b == b'"' {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::DoubleQuote, pos..pos + 1);
                    pos += 1;
                    modes.push(LexMode::DoubleQuoted);
                    continue;
                }
                if b == b'`' {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::Backtick, pos..pos + 1);
                    pos += 1;
                    modes.push(LexMode::ConcatString);
                    continue;
                }

                // Raw string `r"..."`, `r#"..."#`, ... (up to 255 hashes)
                if b == b'r'
                    && let Some(hashes) = probe_raw_start(bytes, pos)
                {
                    let (end, closed) = scan_raw_string(bytes, pos, hashes, cancelled)?;
                    if !closed {
                        errors.push(ParseError::new(end..end, "unclosed raw string"));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::RawString, pos..end);
                    pos = end;
                    continue;
                }

                // Bytes literal `b"..."`
                if b == b'b' && pos + 1 < bytes.len() && bytes[pos + 1] == b'"' {
                    let (end, closed) = scan_bytes_literal(bytes, pos, cancelled)?;
                    if !closed {
                        errors.push(ParseError::new(end..end, "unclosed bytes literal"));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::Bytes, pos..end);
                    pos = end;
                    continue;
                }

                // Section LParen `\(`
                if b == b'\\' && pos + 1 < bytes.len() && bytes[pos + 1] == b'(' {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::SectionLParen, pos..pos + 2);
                    pos += 2;
                    continue;
                }

                // Numbers
                if b.is_ascii_digit() {
                    let allow_float = prev_non_trivia != Some(Token::Dot);
                    let (tok, end) = scan_number(bytes, pos, allow_float, cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, pos..end);
                    pos = end;
                    continue;
                }

                // Identifiers, placeholders, keywords
                if b.is_ascii_alphabetic() || b == b'_' {
                    let end = scan_ident_run(bytes, pos, cancelled)?;
                    let word = &source[pos..end];
                    let tok = classify_word(word);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, pos..end);
                    pos = end;
                    continue;
                }

                // Multi-char & single-char operators/punctuation
                if let Some((tok, len)) = scan_operator(bytes, pos) {
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, pos..pos + len);
                    pos += len;
                    continue;
                }

                // Invalid character: consume one UTF-8 scalar
                let ch_len = source[pos..].chars().next().map_or(1, char::len_utf8);
                let end = pos + ch_len;
                errors.push(ParseError::new(pos..end, "invalid token"));
                push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::Error, pos..end);
                pos = end;
            }
        }
    }

    Some(Lexed {
        tokens,
        spans,
        errors,
    })
}

#[inline]
fn push_trivia(tokens: &mut Vec<Token>, spans: &mut Vec<Span>, tok: Token, span: Span) {
    tokens.push(tok);
    spans.push(span);
}

#[inline]
fn push(
    tokens: &mut Vec<Token>,
    spans: &mut Vec<Span>,
    prev_non_trivia: &mut Option<Token>,
    tok: Token,
    span: Span,
) {
    *prev_non_trivia = Some(tok);
    tokens.push(tok);
    spans.push(span);
}

fn scan_byte_run(
    bytes: &[u8],
    mut pos: usize,
    needle: u8,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<usize> {
    let mut n = 0usize;
    while pos < bytes.len() && bytes[pos] == needle {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        pos += 1;
    }
    Some(pos)
}

fn scan_comment(
    bytes: &[u8],
    mut pos: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<usize> {
    pos += 1; // '#'
    let mut n = 0usize;
    while pos < bytes.len() && bytes[pos] != b'\r' && bytes[pos] != b'\n' {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        pos += 1;
    }
    Some(pos)
}

fn scan_string_text(
    bytes: &[u8],
    mut pos: usize,
    delim: u8,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<usize> {
    let mut n = 0usize;
    while pos < bytes.len() && bytes[pos] != delim && bytes[pos] != b'\\' {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        pos += 1;
    }
    Some(pos)
}

fn probe_raw_start(bytes: &[u8], pos: usize) -> Option<u8> {
    let mut i = pos + 1;
    let mut hashes = 0u8;
    while i < bytes.len() && bytes[i] == b'#' {
        if hashes == 255 {
            return None;
        }
        hashes += 1;
        i += 1;
    }
    (i < bytes.len() && bytes[i] == b'"').then_some(hashes)
}

fn scan_raw_string(
    bytes: &[u8],
    pos: usize,
    hashes: u8,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(usize, bool)> {
    let mut i = pos + 1 + usize::from(hashes) + 1; // r + hashes + '"'
    let mut n = 0usize;
    while i < bytes.len() {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        if bytes[i] == b'"' {
            let mut seen = 0u8;
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] == b'#' && seen < hashes {
                seen += 1;
                j += 1;
            }
            if seen == hashes {
                return Some((j, true));
            }
            // Advance past the '"' only; re-check any '#' if needed (though '#' != '"').
            i += 1;
            continue;
        }
        i += 1;
    }
    Some((bytes.len(), false))
}

fn scan_bytes_literal(
    bytes: &[u8],
    pos: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(usize, bool)> {
    let mut i = pos + 2; // b"
    let mut n = 0usize;
    while i < bytes.len() {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        match bytes[i] {
            b'"' => return Some((i + 1, true)),
            b'\\' => {
                if i + 1 >= bytes.len() {
                    return Some((bytes.len(), false));
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    Some((bytes.len(), false))
}

fn scan_escape(
    source: &str,
    pos: usize,
    concat: bool,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(Token, usize, Option<&'static str>)> {
    let rest = &source[pos + 1..];
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return Some((
            Token::UnterminatedEscapeSequence,
            source.len(),
            Some("unterminated string escape"),
        ));
    };
    let delim = if concat { '`' } else { '"' };
    let end = if first == 'u' && chars.as_str().starts_with('{') {
        let mut cursor = pos + 1 + 1 + 1; // \u{
        let mut n = 0usize;
        for ch in source[cursor..].chars() {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            if ch == '}' {
                cursor += 1;
                break;
            }
            if ch == delim || ch == '\r' || ch == '\n' {
                break;
            }
            cursor += ch.len_utf8();
        }
        cursor
    } else if first == 'x' {
        let mut cursor = pos + 2; // \x
        let mut count = 0;
        while count < 2 && cursor < source.len() && source.as_bytes()[cursor].is_ascii_hexdigit() {
            cursor += 1;
            count += 1;
        }
        cursor
    } else if is_escape_whitespace(first) {
        let mut cursor = pos + 1 + first.len_utf8();
        let mut n = 0usize;
        for ch in source[cursor..].chars() {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            if !is_escape_whitespace(ch) {
                break;
            }
            cursor += ch.len_utf8();
        }
        cursor
    } else {
        pos + 1 + first.len_utf8()
    };

    let value = &source[pos + 1..end];
    let valid = matches!(value, "0" | "n" | "r" | "t" | "\\")
        || value == if concat { "`" } else { "\"" }
        || (!value.is_empty() && value.chars().all(is_escape_whitespace))
        || value
            .strip_prefix('x')
            .is_some_and(|digits| digits.len() == 2 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        || value
            .strip_prefix("u{")
            .and_then(|v| v.strip_suffix('}'))
            .is_some_and(|digits| {
                (1..=6).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit())
            });
    Some(if valid {
        (Token::EscapeSequence, end, None)
    } else {
        (
            Token::UnknownEscapeSequence,
            end,
            Some("unsupported string escape"),
        )
    })
}

#[inline]
fn is_escape_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{0085}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
    )
}

fn scan_number(
    bytes: &[u8],
    pos: usize,
    allow_float: bool,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(Token, usize)> {
    let mut i = pos;
    let mut n = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        i += 1;
    }
    if !allow_float {
        return Some((Token::Int, i));
    }
    let mut is_float = false;
    if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
        is_float = true;
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            i += 1;
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        if j < bytes.len() && bytes[j].is_ascii_digit() {
            is_float = true;
            i = j;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                if n == 1024 {
                    if cancelled() {
                        return None;
                    }
                    n = 0;
                }
                n += 1;
                i += 1;
            }
        }
    }
    Some((if is_float { Token::Float } else { Token::Int }, i))
}

fn scan_ident_run(
    bytes: &[u8],
    mut pos: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<usize> {
    let mut n = 0usize;
    while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        pos += 1;
    }
    Some(pos)
}

fn classify_word(word: &str) -> Token {
    if word == "_" {
        return Token::Placeholder;
    }
    if let Some(rest) = word.strip_prefix('_')
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return Token::IndexedPlaceholder;
    }
    match word {
        "let" => Token::Let,
        "def" => Token::Def,
        "do" => Token::Do,
        "native" => Token::Native,
        "for" => Token::For,
        "type" => Token::Type,
        "trait" => Token::Trait,
        "impl" => Token::Impl,
        "fn" => Token::Fn,
        "Fn" => Token::FunctionType,
        "interpreter" => Token::Interpreter,
        "if" => Token::If,
        "else" => Token::Else,
        "match" => Token::Match,
        "return" => Token::Return,
        "mod" => Token::Mod,
        "pub" => Token::Pub,
        "import" => Token::Import,
        "as" => Token::As,
        "struct" => Token::StructInitializer,
        "enum" => Token::EnumInitializer,
        _ => Token::Identifier,
    }
}

fn scan_operator(bytes: &[u8], pos: usize) -> Option<(Token, usize)> {
    let b = bytes[pos];
    let next = bytes.get(pos + 1).copied();
    let next2 = bytes.get(pos + 2).copied();
    Some(match (b, next, next2) {
        (b'.', Some(b'.'), Some(b'.')) => (Token::Ellipsis, 3),
        (b':', Some(b':'), _) => (Token::DoubleColon, 2),
        (b'<', Some(b'='), _) => (Token::LessEqual, 2),
        (b'>', Some(b'='), _) => (Token::GreaterEqual, 2),
        (b'=', Some(b'='), _) => (Token::EqualEqual, 2),
        (b'!', Some(b'='), _) => (Token::BangEqual, 2),
        (b'<', Some(b'~'), _) => (Token::StructUpdate, 2),
        (b'&', Some(b'&'), _) => (Token::AndAnd, 2),
        (b'|', Some(b'|'), _) => (Token::OrOr, 2),
        (b'-', Some(b'>'), _) => (Token::Arrow, 2),
        (b'=', Some(b'>'), _) => (Token::FatArrow, 2),
        (b'|', Some(b'>'), _) => (Token::Pipe, 2),
        (b'(', _, _) => (Token::LParen, 1),
        (b')', _, _) => (Token::RParen, 1),
        (b'[', _, _) => (Token::LBracket, 1),
        (b']', _, _) => (Token::RBracket, 1),
        (b',', _, _) => (Token::Comma, 1),
        (b':', _, _) => (Token::Colon, 1),
        (b';', _, _) => (Token::Semicolon, 1),
        (b'.', _, _) => (Token::Dot, 1),
        (b'@', _, _) => (Token::At, 1),
        (b'$', _, _) => (Token::Dollar, 1),
        (b'!', _, _) => (Token::Bang, 1),
        (b'?', _, _) => (Token::Question, 1),
        (b'+', _, _) => (Token::Plus, 1),
        (b'-', _, _) => (Token::Minus, 1),
        (b'*', _, _) => (Token::Star, 1),
        (b'/', _, _) => (Token::Slash, 1),
        (b'%', _, _) => (Token::Percent, 1),
        (b'<', _, _) => (Token::Less, 1),
        (b'>', _, _) => (Token::Greater, 1),
        (b'=', _, _) => (Token::Equal, 1),
        (b'&', _, _) => (Token::BitAnd, 1),
        (b'|', _, _) => (Token::BitOr, 1),
        (b'^', _, _) => (Token::BitXor, 1),
        _ => return None,
    })
}
