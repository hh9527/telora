//! Stateful, lossless, copy-free pure-Rust lexer matching `tree-sitter-telora/grammar.js` & `scanner.c`.
use crate::{ParseError, Span, Token};

#[derive(Debug)]
pub struct Lexed {
    pub tokens: Vec<Token>,
    pub spans: Vec<Span>,
    pub errors: Vec<ParseError>,
    pub source_len: usize,
    pub contextual_words: Vec<(usize, Token)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultiKind {
    String,
    RawString,
    Concat,
    Bytes,
}

impl MultiKind {
    #[inline]
    const fn close_byte(self) -> u8 {
        match self {
            MultiKind::Concat => b'`',
            MultiKind::String | MultiKind::RawString | MultiKind::Bytes => b'"',
        }
    }

    #[inline]
    const fn end_token(self) -> Token {
        match self {
            MultiKind::String => Token::MultiStringEnd,
            MultiKind::RawString => Token::MultiRawStringEnd,
            MultiKind::Concat => Token::MultiConcatEnd,
            MultiKind::Bytes => Token::MultiBytesEnd,
        }
    }

    #[inline]
    const fn open_error(self) -> &'static str {
        match self {
            MultiKind::String => "expected newline after \"\"\"",
            MultiKind::RawString => "expected newline after r\"\"\"",
            MultiKind::Concat => "expected newline after ```",
            MultiKind::Bytes => "expected newline after b\"\"\"",
        }
    }

    #[inline]
    const fn unclosed_error(self) -> &'static str {
        match self {
            MultiKind::String => "unclosed multiline string, expected \"\"\"",
            MultiKind::RawString => "unclosed raw multiline string, expected \"\"\"",
            MultiKind::Concat => "unclosed multiline concat string, expected ```",
            MultiKind::Bytes => "unclosed multiline bytes literal, expected \"\"\"",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultiState {
    AfterOpen,
    LineStart,
    LineBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexMode {
    Normal,
    DoubleQuoted,
    ConcatString,
    RawString { hashes: u8 },
    Bytes,
    Multi { kind: MultiKind, state: MultiState },
    Interpolation { brace_depth: usize },
}

#[derive(Clone, Copy)]
struct CursorPos {
    chunk_idx: usize,
    in_chunk: usize,
    pos: usize,
}

/// Zero-copy cursor over one or more UTF-8 source chunks.
struct ChunkCursor<'a> {
    chunks: Vec<&'a str>,
    chunk_idx: usize,
    in_chunk: usize,
    pos: usize,
    total_len: usize,
}

impl<'a> ChunkCursor<'a> {
    fn from_str(source: &'a str) -> Self {
        let total_len = source.len();
        let chunks = if source.is_empty() {
            Vec::new()
        } else {
            vec![source]
        };
        Self {
            chunks,
            chunk_idx: 0,
            in_chunk: 0,
            pos: 0,
            total_len,
        }
    }

    fn from_chunks(
        chunks: impl Iterator<Item = &'a str>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Self> {
        let mut list = Vec::new();
        let mut total_len = 0usize;
        for (idx, chunk) in chunks.enumerate() {
            if idx % 256 == 0 && cancelled() {
                return None;
            }
            if !chunk.is_empty() {
                total_len += chunk.len();
                list.push(chunk);
            }
        }
        Some(Self {
            chunks: list,
            chunk_idx: 0,
            in_chunk: 0,
            pos: 0,
            total_len,
        })
    }

    #[inline]
    fn save(&self) -> CursorPos {
        CursorPos {
            chunk_idx: self.chunk_idx,
            in_chunk: self.in_chunk,
            pos: self.pos,
        }
    }

    #[inline]
    fn restore(&mut self, saved: CursorPos) {
        self.chunk_idx = saved.chunk_idx;
        self.in_chunk = saved.in_chunk;
        self.pos = saved.pos;
    }

    #[inline]
    fn eof(&self) -> bool {
        self.pos >= self.total_len
    }

    #[inline]
    fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    fn total_len(&self) -> usize {
        self.total_len
    }

    #[inline]
    fn current_slice(&self) -> &'a str {
        &self.chunks[self.chunk_idx][self.in_chunk..]
    }

    #[inline]
    fn peek_byte(&self) -> Option<u8> {
        if self.chunk_idx < self.chunks.len() {
            Some(self.chunks[self.chunk_idx].as_bytes()[self.in_chunk])
        } else {
            None
        }
    }

    fn peek_byte_at(&self, mut delta: usize) -> Option<u8> {
        let mut ci = self.chunk_idx;
        let mut off = self.in_chunk;
        while ci < self.chunks.len() {
            let bytes = self.chunks[ci].as_bytes();
            let rem = bytes.len() - off;
            if delta < rem {
                return Some(bytes[off + delta]);
            }
            delta -= rem;
            ci += 1;
            off = 0;
        }
        None
    }

    #[inline]
    fn peek_char(&self) -> Option<char> {
        if self.chunk_idx < self.chunks.len() {
            self.current_slice().chars().next()
        } else {
            None
        }
    }

    fn advance_bytes(&mut self, mut n: usize) {
        while n > 0 && self.chunk_idx < self.chunks.len() {
            let rem = self.chunks[self.chunk_idx].len() - self.in_chunk;
            if n < rem {
                self.in_chunk += n;
                self.pos += n;
                return;
            }
            n -= rem;
            self.pos += rem;
            self.chunk_idx += 1;
            self.in_chunk = 0;
        }
    }

    #[inline]
    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.advance_bytes(ch.len_utf8());
        Some(ch)
    }
}

pub fn lex(source: &str) -> Lexed {
    lex_cancellable(source, &mut || false).expect("uncancelled lex")
}

pub fn lex_cancellable(source: &str, cancelled: &mut dyn FnMut() -> bool) -> Option<Lexed> {
    lex_cursor(ChunkCursor::from_str(source), cancelled)
}

pub fn lex_chunks_cancellable<'a>(
    chunks: impl Iterator<Item = &'a str>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Lexed> {
    let cursor = ChunkCursor::from_chunks(chunks, cancelled)?;
    lex_cursor(cursor, cancelled)
}

fn lex_cursor(mut cur: ChunkCursor<'_>, cancelled: &mut dyn FnMut() -> bool) -> Option<Lexed> {
    let mut tokens = Vec::new();
    let mut spans = Vec::new();
    let mut errors = Vec::new();
    let mut contextual_words = Vec::new();
    let mut modes = vec![LexMode::Normal];
    let mut prev_non_trivia: Option<Token> = None;
    let mut steps = 0usize;

    if cur.pos() == 0 && cur.peek_byte() == Some(b'#') && cur.peek_byte_at(1) == Some(b'!') {
        let start = cur.pos();
        scan_line_comment(&mut cur, 2, cancelled)?;
        push_trivia(&mut tokens, &mut spans, Token::Comment, start..cur.pos());
    }

    while let Some(b) = cur.peek_byte() {
        if steps % 256 == 0 && cancelled() {
            return None;
        }
        steps += 1;

        let start = cur.pos();
        let mode = *modes.last().expect("mode stack non-empty");
        match mode {
            LexMode::DoubleQuoted => {
                if b == b'"' {
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringEnd, start..cur.pos());
                    modes.pop();
                } else if b == b'\\' {
                    let (tok, err) = scan_escape(&mut cur, false, false, cancelled)?;
                    let end = cur.pos();
                    if let Some(msg) = err {
                        errors.push(ParseError::new(start..end, msg));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..end);
                } else {
                    scan_string_text(&mut cur, b'"', cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringText, start..cur.pos());
                }
            }
            LexMode::ConcatString => {
                if b == b'`' {
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::ConcatEnd, start..cur.pos());
                    modes.pop();
                } else if b == b'\\' && cur.peek_byte_at(1) == Some(b'{') {
                    cur.advance_bytes(2);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::InterpolationStart,
                        start..cur.pos(),
                    );
                    modes.push(LexMode::Interpolation { brace_depth: 0 });
                } else if b == b'\\' {
                    let (tok, err) = scan_escape(&mut cur, true, false, cancelled)?;
                    let end = cur.pos();
                    if let Some(msg) = err {
                        errors.push(ParseError::new(start..end, msg));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..end);
                } else {
                    scan_string_text(&mut cur, b'`', cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringText, start..cur.pos());
                }
            }
            LexMode::RawString { hashes } => {
                if let Some(len) = raw_close_len(&cur, hashes) {
                    cur.advance_bytes(len);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::RawStringEnd, start..cur.pos());
                    modes.pop();
                } else {
                    scan_raw_text(&mut cur, hashes, cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringText, start..cur.pos());
                }
            }
            LexMode::Bytes => {
                if b == b'"' {
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::BytesEnd, start..cur.pos());
                    modes.pop();
                } else if b == b'\\' {
                    let (tok, err) = scan_bytes_escape(&mut cur);
                    let end = cur.pos();
                    if let Some(msg) = err {
                        errors.push(ParseError::new(start..end, msg));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..end);
                } else {
                    scan_string_text(&mut cur, b'"', cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringText, start..cur.pos());
                }
            }
            LexMode::Multi { kind, state } => match state {
                MultiState::AfterOpen => {
                    if b == b' ' {
                        scan_byte_run(&mut cur, b' ', cancelled)?;
                        push_trivia(&mut tokens, &mut spans, Token::Spaces, start..cur.pos());
                    } else if b == b'\t' {
                        scan_byte_run(&mut cur, b'\t', cancelled)?;
                        push_trivia(&mut tokens, &mut spans, Token::Tabs, start..cur.pos());
                    } else if b == b'\r' {
                        if cur.peek_byte_at(1) == Some(b'\n') {
                            cur.advance_bytes(2);
                            push_trivia(&mut tokens, &mut spans, Token::Crlf, start..cur.pos());
                        } else {
                            cur.advance_bytes(1);
                            push_trivia(&mut tokens, &mut spans, Token::Cr, start..cur.pos());
                        }
                        *modes.last_mut().expect("mode stack non-empty") = LexMode::Multi {
                            kind,
                            state: MultiState::LineStart,
                        };
                    } else if b == b'\n' {
                        cur.advance_bytes(1);
                        push_trivia(&mut tokens, &mut spans, Token::Lf, start..cur.pos());
                        *modes.last_mut().expect("mode stack non-empty") = LexMode::Multi {
                            kind,
                            state: MultiState::LineStart,
                        };
                    } else {
                        scan_until_newline(&mut cur, cancelled)?;
                        let end = cur.pos();
                        errors.push(ParseError::new(start..end, kind.open_error()));
                        push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::Error, start..end);
                    }
                }
                MultiState::LineStart => {
                    let close = kind.close_byte();
                    if b == b' ' {
                        scan_byte_run(&mut cur, b' ', cancelled)?;
                        push_trivia(&mut tokens, &mut spans, Token::Spaces, start..cur.pos());
                    } else if b == b'\t' {
                        scan_byte_run(&mut cur, b'\t', cancelled)?;
                        push_trivia(&mut tokens, &mut spans, Token::Tabs, start..cur.pos());
                    } else if b == close
                        && cur.peek_byte_at(1) == Some(close)
                        && cur.peek_byte_at(2) == Some(close)
                    {
                        cur.advance_bytes(3);
                        push(
                            &mut tokens,
                            &mut spans,
                            &mut prev_non_trivia,
                            kind.end_token(),
                            start..cur.pos(),
                        );
                        modes.pop();
                    } else if b == b'|' {
                        if cur.peek_byte_at(1) == Some(b' ') {
                            cur.advance_bytes(2);
                        } else if matches!(cur.peek_byte_at(1), Some(b'\r' | b'\n') | None) {
                            cur.advance_bytes(1);
                        } else {
                            cur.advance_bytes(1);
                            let err_pos = cur.pos();
                            errors.push(ParseError::new(
                                err_pos..err_pos,
                                "expected space or newline after '|' line prefix",
                            ));
                        }
                        push(
                            &mut tokens,
                            &mut spans,
                            &mut prev_non_trivia,
                            Token::LinePrefix,
                            start..cur.pos(),
                        );
                        *modes.last_mut().expect("mode stack non-empty") = LexMode::Multi {
                            kind,
                            state: MultiState::LineBody,
                        };
                    } else {
                        errors.push(ParseError::new(start..start, kind.unclosed_error()));
                        push(
                            &mut tokens,
                            &mut spans,
                            &mut prev_non_trivia,
                            kind.end_token(),
                            start..start,
                        );
                        modes.pop();
                    }
                }
                MultiState::LineBody => {
                    if b == b'\r' {
                        if cur.peek_byte_at(1) == Some(b'\n') {
                            cur.advance_bytes(2);
                            push_trivia(&mut tokens, &mut spans, Token::Crlf, start..cur.pos());
                        } else {
                            cur.advance_bytes(1);
                            push_trivia(&mut tokens, &mut spans, Token::Cr, start..cur.pos());
                        }
                        *modes.last_mut().expect("mode stack non-empty") = LexMode::Multi {
                            kind,
                            state: MultiState::LineStart,
                        };
                    } else if b == b'\n' {
                        cur.advance_bytes(1);
                        push_trivia(&mut tokens, &mut spans, Token::Lf, start..cur.pos());
                        *modes.last_mut().expect("mode stack non-empty") = LexMode::Multi {
                            kind,
                            state: MultiState::LineStart,
                        };
                    } else if kind == MultiKind::RawString {
                        scan_until_newline(&mut cur, cancelled)?;
                        push(
                            &mut tokens,
                            &mut spans,
                            &mut prev_non_trivia,
                            Token::StringText,
                            start..cur.pos(),
                        );
                    } else if kind == MultiKind::Concat
                        && b == b'\\'
                        && cur.peek_byte_at(1) == Some(b'{')
                    {
                        cur.advance_bytes(2);
                        push(
                            &mut tokens,
                            &mut spans,
                            &mut prev_non_trivia,
                            Token::InterpolationStart,
                            start..cur.pos(),
                        );
                        modes.push(LexMode::Interpolation { brace_depth: 0 });
                    } else if b == b'\\' {
                        if matches!(cur.peek_byte_at(1), Some(b'\r' | b'\n')) {
                            cur.advance_bytes(1);
                            push(
                                &mut tokens,
                                &mut spans,
                                &mut prev_non_trivia,
                                Token::EscWhitespace,
                                start..cur.pos(),
                            );
                        } else if kind == MultiKind::Bytes {
                            let (tok, err) = scan_bytes_escape(&mut cur);
                            let end = cur.pos();
                            if let Some(msg) = err {
                                errors.push(ParseError::new(start..end, msg));
                            }
                            push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..end);
                        } else {
                            let (tok, err) =
                                scan_escape(&mut cur, kind == MultiKind::Concat, true, cancelled)?;
                            let end = cur.pos();
                            if let Some(msg) = err {
                                errors.push(ParseError::new(start..end, msg));
                            }
                            push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..end);
                        }
                    } else {
                        scan_multi_line_text(&mut cur, cancelled)?;
                        push(
                            &mut tokens,
                            &mut spans,
                            &mut prev_non_trivia,
                            Token::StringText,
                            start..cur.pos(),
                        );
                    }
                }
            },
            LexMode::Normal | LexMode::Interpolation { .. } => {
                // Fine-grained length-reconstructible whitespace runs
                if b == b' ' {
                    scan_byte_run(&mut cur, b' ', cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::Spaces, start..cur.pos());
                    continue;
                }
                if b == b'\t' {
                    scan_byte_run(&mut cur, b'\t', cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::Tabs, start..cur.pos());
                    continue;
                }
                if b == b'\r' {
                    if cur.peek_byte_at(1) == Some(b'\n') {
                        scan_crlf_run(&mut cur, cancelled)?;
                        push_trivia(&mut tokens, &mut spans, Token::Crlf, start..cur.pos());
                    } else {
                        scan_cr_run(&mut cur, cancelled)?;
                        push_trivia(&mut tokens, &mut spans, Token::Cr, start..cur.pos());
                    }
                    continue;
                }
                if b == b'\n' {
                    scan_byte_run(&mut cur, b'\n', cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::Lf, start..cur.pos());
                    continue;
                }
                if b == 0x0B {
                    scan_byte_run(&mut cur, 0x0B, cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::VTab, start..cur.pos());
                    continue;
                }
                if b == 0x0C {
                    scan_byte_run(&mut cur, 0x0C, cancelled)?;
                    push_trivia(&mut tokens, &mut spans, Token::FormFeed, start..cur.pos());
                    continue;
                }
                // Line comment (`// ...`) and nestable block comment (`/* ... */`)
                if b == b'/' {
                    match cur.peek_byte_at(1) {
                        Some(b'/') => {
                            scan_line_comment(&mut cur, 2, cancelled)?;
                            push_trivia(&mut tokens, &mut spans, Token::Comment, start..cur.pos());
                            continue;
                        }
                        Some(b'*') => {
                            let nested_unclosed = scan_block_comment(&mut cur, cancelled)?;
                            let end = cur.pos();
                            if let Some(has_nested) = nested_unclosed {
                                let msg = if has_nested {
                                    "unterminated block comment (nested '/*' was not closed)"
                                } else {
                                    "unterminated block comment"
                                };
                                errors.push(ParseError::new(start..end, msg));
                            }
                            push_trivia(
                                &mut tokens,
                                &mut spans,
                                Token::BlockComment,
                                start..end,
                            );
                            continue;
                        }
                        _ => {}
                    }
                }
                // Deprecated `# ...` line comment (migrated to `//` via `telora fix`)
                if b == b'#' {
                    scan_line_comment(&mut cur, 1, cancelled)?;
                    push_trivia(
                        &mut tokens,
                        &mut spans,
                        Token::LegacyComment,
                        start..cur.pos(),
                    );
                    continue;
                }

                // Braces with interpolation tracking
                if b == b'{' {
                    if let Some(LexMode::Interpolation { brace_depth }) = modes.last_mut() {
                        *brace_depth += 1;
                    }
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::LBrace, start..cur.pos());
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
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::RBrace, start..cur.pos());
                    continue;
                }

                // Multiline block strings (`"""`, ```` ``` ````, `r"""`, `b"""`) must precede single-line checks.
                if b == b'"'
                    && cur.peek_byte_at(1) == Some(b'"')
                    && cur.peek_byte_at(2) == Some(b'"')
                {
                    cur.advance_bytes(3);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::MultiStringStart,
                        start..cur.pos(),
                    );
                    modes.push(LexMode::Multi {
                        kind: MultiKind::String,
                        state: MultiState::AfterOpen,
                    });
                    continue;
                }
                if b == b'`'
                    && cur.peek_byte_at(1) == Some(b'`')
                    && cur.peek_byte_at(2) == Some(b'`')
                {
                    cur.advance_bytes(3);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::MultiConcatStart,
                        start..cur.pos(),
                    );
                    modes.push(LexMode::Multi {
                        kind: MultiKind::Concat,
                        state: MultiState::AfterOpen,
                    });
                    continue;
                }
                if b == b'r'
                    && cur.peek_byte_at(1) == Some(b'"')
                    && cur.peek_byte_at(2) == Some(b'"')
                    && cur.peek_byte_at(3) == Some(b'"')
                {
                    cur.advance_bytes(4);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::MultiRawStringStart,
                        start..cur.pos(),
                    );
                    modes.push(LexMode::Multi {
                        kind: MultiKind::RawString,
                        state: MultiState::AfterOpen,
                    });
                    continue;
                }
                if b == b'b'
                    && cur.peek_byte_at(1) == Some(b'"')
                    && cur.peek_byte_at(2) == Some(b'"')
                    && cur.peek_byte_at(3) == Some(b'"')
                {
                    cur.advance_bytes(4);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::MultiBytesStart,
                        start..cur.pos(),
                    );
                    modes.push(LexMode::Multi {
                        kind: MultiKind::Bytes,
                        state: MultiState::AfterOpen,
                    });
                    continue;
                }

                // Strings
                if b == b'"' {
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::StringStart, start..cur.pos());
                    modes.push(LexMode::DoubleQuoted);
                    continue;
                }
                if b == b'`' {
                    cur.advance_bytes(1);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::ConcatStart, start..cur.pos());
                    modes.push(LexMode::ConcatString);
                    continue;
                }

                // Raw string `r"..."`, `r#"..."#`, ... (up to 255 hashes)
                if b == b'r'
                    && let Some(hashes) = probe_raw_start(&cur)
                {
                    let opener_len = 1 + usize::from(hashes) + 1;
                    cur.advance_bytes(opener_len);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::RawStringStart,
                        start..cur.pos(),
                    );
                    modes.push(LexMode::RawString { hashes });
                    continue;
                }

                // Bytes literal `b"..."`
                if b == b'b' && cur.peek_byte_at(1) == Some(b'"') {
                    cur.advance_bytes(2);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::BytesStart, start..cur.pos());
                    modes.push(LexMode::Bytes);
                    continue;
                }

                // Section LParen `\(`
                if b == b'\\' && cur.peek_byte_at(1) == Some(b'(') {
                    cur.advance_bytes(2);
                    push(
                        &mut tokens,
                        &mut spans,
                        &mut prev_non_trivia,
                        Token::SectionLParen,
                        start..cur.pos(),
                    );
                    continue;
                }

                // Numbers
                if b.is_ascii_digit() {
                    let allow_float = prev_non_trivia != Some(Token::Dot);
                    let tok = scan_number(&mut cur, allow_float, cancelled)?;
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..cur.pos());
                    continue;
                }

                // Identifiers, placeholders, keywords
                if b.is_ascii_alphabetic() || b == b'_' {
                    let (tok, contextual) = scan_ident_and_classify(&mut cur, cancelled)?;
                    if let Some(ctx_tok) = contextual {
                        contextual_words.push((tokens.len(), ctx_tok));
                    }
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..cur.pos());
                    continue;
                }

                // Multi-char & single-char operators/punctuation
                if let Some((tok, len)) = scan_operator(&cur) {
                    cur.advance_bytes(len);
                    push(&mut tokens, &mut spans, &mut prev_non_trivia, tok, start..cur.pos());
                    continue;
                }

                // Invalid character: consume one UTF-8 scalar
                let _ = cur.advance_char();
                let end = cur.pos();
                errors.push(ParseError::new(start..end, "invalid token"));
                push(&mut tokens, &mut spans, &mut prev_non_trivia, Token::Error, start..end);
            }
        }
    }

    let eof = cur.total_len();
    while let Some(mode) = modes.pop() {
        match mode {
            LexMode::DoubleQuoted => {
                errors.push(ParseError::new(eof..eof, "unclosed string, expected '\"'"));
                push(
                    &mut tokens,
                    &mut spans,
                    &mut prev_non_trivia,
                    Token::StringEnd,
                    eof..eof,
                );
            }
            LexMode::ConcatString => {
                errors.push(ParseError::new(
                    eof..eof,
                    "unclosed concat string, expected '`'",
                ));
                push(
                    &mut tokens,
                    &mut spans,
                    &mut prev_non_trivia,
                    Token::ConcatEnd,
                    eof..eof,
                );
            }
            LexMode::RawString { .. } => {
                errors.push(ParseError::new(eof..eof, "unclosed raw string"));
                push(
                    &mut tokens,
                    &mut spans,
                    &mut prev_non_trivia,
                    Token::RawStringEnd,
                    eof..eof,
                );
            }
            LexMode::Bytes => {
                errors.push(ParseError::new(eof..eof, "unclosed bytes literal"));
                push(
                    &mut tokens,
                    &mut spans,
                    &mut prev_non_trivia,
                    Token::BytesEnd,
                    eof..eof,
                );
            }
            LexMode::Multi { kind, .. } => {
                errors.push(ParseError::new(eof..eof, kind.unclosed_error()));
                push(
                    &mut tokens,
                    &mut spans,
                    &mut prev_non_trivia,
                    kind.end_token(),
                    eof..eof,
                );
            }
            LexMode::Normal | LexMode::Interpolation { .. } => {}
        }
    }

    Some(Lexed {
        tokens,
        spans,
        errors,
        source_len: eof,
        contextual_words,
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
    cur: &mut ChunkCursor<'_>,
    needle: u8,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    let mut n = 0usize;
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() && slice[i] == needle {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }
    Some(())
}

fn scan_crlf_run(cur: &mut ChunkCursor<'_>, cancelled: &mut dyn FnMut() -> bool) -> Option<()> {
    let mut n = 0usize;
    while cur.peek_byte() == Some(b'\r') && cur.peek_byte_at(1) == Some(b'\n') {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        cur.advance_bytes(2);
    }
    Some(())
}

fn scan_cr_run(cur: &mut ChunkCursor<'_>, cancelled: &mut dyn FnMut() -> bool) -> Option<()> {
    let mut n = 0usize;
    while cur.peek_byte() == Some(b'\r') && cur.peek_byte_at(1) != Some(b'\n') {
        if n == 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        n += 1;
        cur.advance_bytes(1);
    }
    Some(())
}

fn scan_line_comment(
    cur: &mut ChunkCursor<'_>,
    prefix_len: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    cur.advance_bytes(prefix_len);
    let mut n = 0usize;
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() && slice[i] != b'\r' && slice[i] != b'\n' {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }
    Some(())
}

/// Scans a nestable `/* ... */` block comment.
/// Returns `None` on cancellation, `Some(None)` when closed, or `Some(Some(saw_nested))` at EOF.
fn scan_block_comment(
    cur: &mut ChunkCursor<'_>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Option<bool>> {
    cur.advance_bytes(2); // "/*"
    let mut depth = 1usize;
    let mut saw_nested = false;
    let mut n = 0usize;
    while depth > 0 {
        n += 1;
        if n >= 1024 {
            if cancelled() {
                return None;
            }
            n = 0;
        }
        let Some(b) = cur.peek_byte() else {
            return Some(Some(saw_nested));
        };
        if b == b'/' && cur.peek_byte_at(1) == Some(b'*') {
            cur.advance_bytes(2);
            depth += 1;
            saw_nested = true;
            continue;
        }
        if b == b'*' && cur.peek_byte_at(1) == Some(b'/') {
            cur.advance_bytes(2);
            depth -= 1;
            continue;
        }
        let slice = cur.current_slice().as_bytes();
        let mut i = 1usize;
        while i < slice.len() && slice[i] != b'/' && slice[i] != b'*' {
            n += 1;
            if n >= 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            i += 1;
        }
        cur.advance_bytes(i);
    }
    Some(None)
}

fn scan_until_newline(
    cur: &mut ChunkCursor<'_>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    let mut n = 0usize;
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() && slice[i] != b'\r' && slice[i] != b'\n' {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }
    Some(())
}

fn scan_multi_line_text(
    cur: &mut ChunkCursor<'_>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    let mut n = 0usize;
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() && slice[i] != b'\\' && slice[i] != b'\r' && slice[i] != b'\n' {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }
    Some(())
}

fn scan_string_text(
    cur: &mut ChunkCursor<'_>,
    delim: u8,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    let mut n = 0usize;
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() && slice[i] != delim && slice[i] != b'\\' {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }
    Some(())
}

fn probe_raw_start(cur: &ChunkCursor<'_>) -> Option<u8> {
    let mut delta = 1usize;
    let mut hashes = 0u8;
    while cur.peek_byte_at(delta) == Some(b'#') {
        if hashes == 255 {
            return None;
        }
        hashes += 1;
        delta += 1;
    }
    (cur.peek_byte_at(delta) == Some(b'"')).then_some(hashes)
}

fn raw_close_len(cur: &ChunkCursor<'_>, hashes: u8) -> Option<usize> {
    if cur.peek_byte() != Some(b'"') {
        return None;
    }
    let hashes_len = usize::from(hashes);
    for k in 1..=hashes_len {
        if cur.peek_byte_at(k) != Some(b'#') {
            return None;
        }
    }
    Some(1 + hashes_len)
}

fn scan_raw_text(
    cur: &mut ChunkCursor<'_>,
    hashes: u8,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    let mut n = 0usize;
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            if slice[i] == b'"' {
                cur.advance_bytes(i);
                if raw_close_len(cur, hashes).is_some() {
                    return Some(());
                }
                cur.advance_bytes(1);
                i = 0;
                break;
            }
            i += 1;
        }
        if i > 0 {
            cur.advance_bytes(i);
        }
    }
    Some(())
}

fn scan_bytes_escape(cur: &mut ChunkCursor<'_>) -> (Token, Option<&'static str>) {
    cur.advance_bytes(1); // '\\'
    let after_slash = cur.save();
    let Some(first) = cur.peek_char() else {
        return (Token::EscUnterminated, Some("unterminated bytes escape"));
    };
    if matches!(first, '0' | 'n' | 'r' | 't' | '"' | '\\') {
        cur.advance_bytes(1);
        (Token::EscChar, None)
    } else if first == 'x' {
        cur.advance_bytes(1); // 'x'
        if cur.peek_byte_at(0).is_some_and(|b| b.is_ascii_hexdigit())
            && cur.peek_byte_at(1).is_some_and(|b| b.is_ascii_hexdigit())
        {
            cur.advance_bytes(2);
            (Token::EscAscii, None)
        } else {
            cur.restore(after_slash);
            (Token::EscUnknown, Some("unsupported bytes escape"))
        }
    } else {
        (Token::EscUnknown, Some("unsupported bytes escape"))
    }
}

fn scan_escape(
    cur: &mut ChunkCursor<'_>,
    concat: bool,
    inline_only: bool,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(Token, Option<&'static str>)> {
    cur.advance_bytes(1); // '\\'
    let after_slash = cur.save();
    let Some(first) = cur.advance_char() else {
        return Some((Token::EscUnterminated, Some("unterminated string escape")));
    };
    let delim = if concat { '`' } else { '"' };
    if first == 'u' && cur.peek_byte() == Some(b'{') {
        cur.advance_bytes(1); // '{'
        let mut count = 0usize;
        while count < 6 && cur.peek_byte().is_some_and(|b| b.is_ascii_hexdigit()) {
            cur.advance_bytes(1);
            count += 1;
        }
        if count >= 1 && cur.peek_byte() == Some(b'}') {
            cur.advance_bytes(1);
            return Some((Token::EscUnicode, None));
        }
        cur.restore(after_slash);
        return Some((Token::EscUnknown, Some("unsupported string escape")));
    }
    if first == 'x' {
        let mut count = 0usize;
        while count < 2 && cur.peek_byte().is_some_and(|b| b.is_ascii_hexdigit()) {
            cur.advance_bytes(1);
            count += 1;
        }
        if count == 2 {
            return Some((Token::EscAscii, None));
        }
        cur.restore(after_slash);
        return Some((Token::EscUnknown, Some("unsupported string escape")));
    }
    if is_allowed_escape_ws(first, inline_only) {
        let mut n = 0usize;
        while let Some(ch) = cur.peek_char() {
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            if !is_allowed_escape_ws(ch, inline_only) {
                break;
            }
            cur.advance_bytes(ch.len_utf8());
        }
        return Some((Token::EscWhitespace, None));
    }
    if matches!(first, '0' | 'n' | 'r' | 't' | '\\') || first == delim {
        Some((Token::EscChar, None))
    } else {
        cur.restore(after_slash);
        Some((Token::EscUnknown, Some("unsupported string escape")))
    }
}

#[inline]
fn is_allowed_escape_ws(ch: char, inline_only: bool) -> bool {
    is_escape_whitespace(ch) && (!inline_only || !matches!(ch, '\r' | '\n'))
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

fn scan_digits(
    cur: &mut ChunkCursor<'_>,
    n: &mut usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<()> {
    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() && slice[i].is_ascii_digit() {
            if *n == 1024 {
                if cancelled() {
                    return None;
                }
                *n = 0;
            }
            *n += 1;
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }
    Some(())
}

fn scan_number(
    cur: &mut ChunkCursor<'_>,
    allow_float: bool,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Token> {
    let mut n = 0usize;
    scan_digits(cur, &mut n, cancelled)?;
    if !allow_float {
        return Some(Token::Int);
    }
    let mut is_float = false;
    if cur.peek_byte() == Some(b'.') && cur.peek_byte_at(1).is_some_and(|b| b.is_ascii_digit()) {
        is_float = true;
        cur.advance_bytes(1); // '.'
        scan_digits(cur, &mut n, cancelled)?;
    }
    if matches!(cur.peek_byte(), Some(b'e' | b'E')) {
        let sign = matches!(cur.peek_byte_at(1), Some(b'+' | b'-'));
        let digit_delta = if sign { 2 } else { 1 };
        if cur
            .peek_byte_at(digit_delta)
            .is_some_and(|b| b.is_ascii_digit())
        {
            is_float = true;
            cur.advance_bytes(digit_delta);
            scan_digits(cur, &mut n, cancelled)?;
        }
    }
    Some(if is_float { Token::Float } else { Token::Int })
}

fn scan_ident_and_classify(
    cur: &mut ChunkCursor<'_>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(Token, Option<Token>)> {
    let mut buf = [0u8; 12];
    let mut buf_len = 0usize;
    let mut overflow = false;
    let mut seen_first = false;
    let mut starts_underscore = false;
    let mut all_digits_after_first = true;
    let mut n = 0usize;

    while !cur.eof() {
        let slice = cur.current_slice().as_bytes();
        let mut i = 0usize;
        while i < slice.len() {
            let b = slice[i];
            if !(b.is_ascii_alphanumeric() || b == b'_') {
                break;
            }
            if n == 1024 {
                if cancelled() {
                    return None;
                }
                n = 0;
            }
            n += 1;
            if !seen_first {
                seen_first = true;
                starts_underscore = b == b'_';
            } else if !b.is_ascii_digit() {
                all_digits_after_first = false;
            }
            if buf_len < buf.len() {
                buf[buf_len] = b;
                buf_len += 1;
            } else {
                overflow = true;
            }
            i += 1;
        }
        cur.advance_bytes(i);
        if i < slice.len() {
            break;
        }
    }

    if starts_underscore {
        if !overflow && buf_len == 1 {
            return Some((Token::Placeholder, None));
        }
        if buf_len >= 2 && all_digits_after_first {
            return Some((Token::IndexedPlaceholder, None));
        }
    }
    if overflow {
        return Some((Token::Identifier, None));
    }
    let word = core::str::from_utf8(&buf[..buf_len]).expect("ASCII identifier");
    Some(classify_word(word))
}

fn classify_word(word: &str) -> (Token, Option<Token>) {
    match word {
        "let" => (Token::Let, None),
        "def" => (Token::Def, None),
        "do" => (Token::Do, None),
        "native" => (Token::Native, None),
        "for" => (Token::For, None),
        "type" => (Token::Type, None),
        "trait" => (Token::Trait, None),
        "impl" => (Token::Impl, None),
        "fn" => (Token::Fn, None),
        "Fn" => (Token::FunctionType, None),
        "interpreter" => (Token::Interpreter, None),
        "if" => (Token::If, None),
        "else" => (Token::Else, None),
        "match" => (Token::Match, None),
        "return" => (Token::Return, None),
        "mod" => (Token::Mod, None),
        "pub" => (Token::Pub, None),
        "import" => (Token::Import, None),
        "as" => (Token::As, None),
        "struct" => (Token::StructInitializer, None),
        "enum" => (Token::EnumInitializer, None),
        "decl" => (Token::Identifier, Some(Token::Decl)),
        "use" => (Token::Identifier, Some(Token::Use)),
        "data" => (Token::Identifier, Some(Token::Data)),
        "static" => (Token::Identifier, Some(Token::Static)),
        "json" => (Token::Identifier, Some(Token::Json)),
        "yaml" => (Token::Identifier, Some(Token::Yaml)),
        "toml" => (Token::Identifier, Some(Token::Toml)),
        _ => (Token::Identifier, None),
    }
}

fn scan_operator(cur: &ChunkCursor<'_>) -> Option<(Token, usize)> {
    let b = cur.peek_byte()?;
    let next = cur.peek_byte_at(1);
    let next2 = cur.peek_byte_at(2);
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
