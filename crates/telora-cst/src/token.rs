//! Shared lexical vocabulary consumed by the semantic CST and HIR lowering.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub enum Token {
    EOF,
    Let,
    Decl,
    Def,
    Do,
    Native,
    For,
    Type,
    Trait,
    Impl,
    Fn,
    FunctionType,
    Interpreter,
    If,
    Else,
    Match,
    Return,
    Mod,
    Pub,
    Use,
    Data,
    Static,
    Import,
    As,
    SectionLParen,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Semicolon,
    Ellipsis,
    Dot,
    DoubleColon,
    At,
    Dollar,
    Bang,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    EqualEqual,
    BangEqual,
    Equal,
    BitAnd,
    StructUpdate,
    BitOr,
    BitXor,
    AndAnd,
    OrOr,
    Arrow,
    FatArrow,
    Pipe,
    Int,
    Float,
    StringStart,
    StringEnd,
    ConcatStart,
    ConcatEnd,
    RawStringStart,
    RawStringEnd,
    BytesStart,
    BytesEnd,
    StringText,
    EscChar,
    EscAscii,
    EscUnicode,
    EscWhitespace,
    EscUnknown,
    EscUnterminated,
    InterpolationStart,
    MultiStringStart,
    MultiStringEnd,
    MultiConcatStart,
    MultiConcatEnd,
    MultiRawStringStart,
    MultiRawStringEnd,
    MultiBytesStart,
    MultiBytesEnd,
    LinePrefix,
    Placeholder,
    IndexedPlaceholder,
    Identifier,
    StructInitializer,
    EnumInitializer,
    Json,
    Yaml,
    Toml,
    Spaces,
    Tabs,
    Crlf,
    Cr,
    Lf,
    VTab,
    FormFeed,
    Comment,
    BlockComment,
    LegacyComment,
    Error,
}

impl Token {
    #[inline]
    pub const fn is_whitespace(self) -> bool {
        matches!(
            self,
            Token::Spaces
                | Token::Tabs
                | Token::Crlf
                | Token::Cr
                | Token::Lf
                | Token::VTab
                | Token::FormFeed
        )
    }

    #[inline]
    pub const fn is_newline(self) -> bool {
        matches!(self, Token::Crlf | Token::Cr | Token::Lf)
    }

    #[inline]
    pub const fn is_trivia(self) -> bool {
        self.is_whitespace()
            || matches!(
                self,
                Token::Comment | Token::BlockComment | Token::LegacyComment
            )
    }

    /// Reconstruct the exact source text for fixed and repeatable tokens using only `(self, len)`.
    /// Returns `false` for payload tokens whose bytes must be read from the source text.
    pub fn write_from_len(self, len: usize, out: &mut String) -> bool {
        match self {
            Token::Spaces => out.extend(core::iter::repeat_n(' ', len)),
            Token::Tabs => out.extend(core::iter::repeat_n('\t', len)),
            Token::Crlf => out.extend(core::iter::repeat_n("\r\n", len / 2)),
            Token::Cr => out.extend(core::iter::repeat_n('\r', len)),
            Token::Lf => out.extend(core::iter::repeat_n('\n', len)),
            Token::VTab => out.extend(core::iter::repeat_n('\x0B', len)),
            Token::FormFeed => out.extend(core::iter::repeat_n('\x0C', len)),
            Token::Let => out.push_str("let"),
            Token::Decl => out.push_str("decl"),
            Token::Def => out.push_str("def"),
            Token::Do => out.push_str("do"),
            Token::Native => out.push_str("native"),
            Token::For => out.push_str("for"),
            Token::Type => out.push_str("type"),
            Token::Trait => out.push_str("trait"),
            Token::Impl => out.push_str("impl"),
            Token::Fn => out.push_str("fn"),
            Token::FunctionType => out.push_str("Fn"),
            Token::Interpreter => out.push_str("interpreter"),
            Token::If => out.push_str("if"),
            Token::Else => out.push_str("else"),
            Token::Match => out.push_str("match"),
            Token::Return => out.push_str("return"),
            Token::Mod => out.push_str("mod"),
            Token::Pub => out.push_str("pub"),
            Token::Use => out.push_str("use"),
            Token::Data => out.push_str("data"),
            Token::Static => out.push_str("static"),
            Token::Import => out.push_str("import"),
            Token::As => out.push_str("as"),
            Token::StructInitializer => out.push_str("struct"),
            Token::EnumInitializer => out.push_str("enum"),
            Token::Json => out.push_str("json"),
            Token::Yaml => out.push_str("yaml"),
            Token::Toml => out.push_str("toml"),
            Token::Placeholder => out.push('_'),
            Token::SectionLParen => out.push_str("\\("),
            Token::LParen => out.push('('),
            Token::RParen => out.push(')'),
            Token::LBrace => out.push('{'),
            Token::RBrace => out.push('}'),
            Token::LBracket => out.push('['),
            Token::RBracket => out.push(']'),
            Token::Comma => out.push(','),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Ellipsis => out.push_str("..."),
            Token::Dot => out.push('.'),
            Token::DoubleColon => out.push_str("::"),
            Token::At => out.push('@'),
            Token::Dollar => out.push('$'),
            Token::Bang => out.push('!'),
            Token::Question => out.push('?'),
            Token::Plus => out.push('+'),
            Token::Minus => out.push('-'),
            Token::Star => out.push('*'),
            Token::Slash => out.push('/'),
            Token::Percent => out.push('%'),
            Token::Less => out.push('<'),
            Token::LessEqual => out.push_str("<="),
            Token::Greater => out.push('>'),
            Token::GreaterEqual => out.push_str(">="),
            Token::EqualEqual => out.push_str("=="),
            Token::BangEqual => out.push_str("!="),
            Token::Equal => out.push('='),
            Token::BitAnd => out.push('&'),
            Token::StructUpdate => out.push_str("<~"),
            Token::BitOr => out.push('|'),
            Token::BitXor => out.push('^'),
            Token::AndAnd => out.push_str("&&"),
            Token::OrOr => out.push_str("||"),
            Token::Arrow => out.push_str("->"),
            Token::FatArrow => out.push_str("=>"),
            Token::Pipe => out.push_str("|>"),
            Token::StringStart => out.push('"'),
            Token::StringEnd | Token::BytesEnd => {
                if len > 0 {
                    out.push('"');
                }
            }
            Token::ConcatStart => out.push('`'),
            Token::ConcatEnd => {
                if len > 0 {
                    out.push('`');
                }
            }
            Token::BytesStart => out.push_str("b\""),
            Token::InterpolationStart => out.push_str("\\{"),
            Token::RawStringStart => {
                out.push('r');
                out.extend(core::iter::repeat_n('#', len.saturating_sub(2)));
                out.push('"');
            }
            Token::RawStringEnd => {
                if len > 0 {
                    out.push('"');
                    out.extend(core::iter::repeat_n('#', len.saturating_sub(1)));
                }
            }
            Token::MultiStringStart => out.push_str("\"\"\""),
            Token::MultiStringEnd | Token::MultiRawStringEnd | Token::MultiBytesEnd => {
                if len > 0 {
                    out.push_str("\"\"\"");
                }
            }
            Token::MultiConcatStart => out.push_str("```"),
            Token::MultiConcatEnd => {
                if len > 0 {
                    out.push_str("```");
                }
            }
            Token::MultiRawStringStart => out.push_str("r\"\"\""),
            Token::MultiBytesStart => out.push_str("b\"\"\""),
            Token::LinePrefix => out.push_str(if len >= 2 { "| " } else { "|" }),
            Token::EscUnknown | Token::EscUnterminated => out.push('\\'),
            Token::EOF
            | Token::Int
            | Token::Float
            | Token::StringText
            | Token::EscChar
            | Token::EscAscii
            | Token::EscUnicode
            | Token::EscWhitespace
            | Token::IndexedPlaceholder
            | Token::Identifier
            | Token::Comment
            | Token::BlockComment
            | Token::LegacyComment
            | Token::Error => return false,
        }
        true
    }
}
