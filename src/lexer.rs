use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub file: String,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub fn new(file: impl Into<String>, line: usize, col: usize) -> Self {
        Self {
            file: file.into(),
            line,
            col,
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

#[derive(Clone, Debug)]
pub struct CompileError {
    pub span: Span,
    pub message: String,
    pub source_line: Option<String>,
}

impl CompileError {
    pub fn new(span: Span, message: impl Into<String>, source_line: Option<String>) -> Self {
        Self {
            span,
            message: message.into(),
            source_line,
        }
    }

    pub fn format_pretty(&self) -> String {
        let mut out = format!("{}: error: {}\n", self.span, self.message);
        if let Some(ref line) = self.source_line {
            let lno = self.span.line.to_string();
            let pad = " ".repeat(lno.len());
            out.push_str(&format!(" {pad} |\n {lno} | {line}\n {pad} | "));
            let spaces = self.span.col.saturating_sub(1);
            out.push_str(&" ".repeat(spaces));
            out.push_str("^\n");
        }
        out
    }
}

pub fn get_source_line(source: &str, line: usize) -> Option<String> {
    if line == 0 {
        return None;
    }
    source.lines().nth(line - 1).map(|s| s.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub enum IntSuffix {
    None,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FloatSuffix {
    None,
    F32,
    F64,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    // Literals & identifiers
    Ident(String),
    IntLit(i128, IntSuffix),
    FloatLit(f64, FloatSuffix),
    StrLit(String),
    BoolLit(bool),

    // Keywords
    Fn,
    Let,
    Mut,
    Const,
    Struct,
    Impl,
    Soa,
    Arena,
    Simd,
    Parallel,
    Each,
    In,
    If,
    Else,
    While,
    For,
    Match,
    Return,
    Break,
    Continue,
    Import,
    Extern,
    As,
    SelfKw,
    Pub,
    Null,
    True,
    False,
    Underscore,

    // Punctuation & delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonColon,
    Semicolon,
    Dot,
    DotDot,
    Arrow,
    FatArrow,

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,
    Bang,
    Amp,
    Pipe,
    Caret,
    Shl,
    Shr,

    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn tokenize(file: &str, source: &str) -> Result<Vec<Token>, CompileError> {
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut tokens = Vec::new();

    let make_err = |ln: usize, cl: usize, msg: &str| {
        CompileError::new(Span::new(file, ln, cl), msg, get_source_line(source, ln))
    };

    while i < chars.len() {
        let c = chars[i];

        // Whitespace
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            col += 1;
            continue;
        }
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }

        // Comments
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            col += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
                col += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            let (sl, sc) = (line, col);
            i += 2;
            col += 2;
            let mut depth = 1usize;
            while i < chars.len() && depth > 0 {
                if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                    depth += 1;
                    i += 2;
                    col += 2;
                } else if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    depth -= 1;
                    i += 2;
                    col += 2;
                } else if chars[i] == '\n' {
                    i += 1;
                    line += 1;
                    col = 1;
                } else {
                    i += 1;
                    col += 1;
                }
            }
            if depth != 0 {
                return Err(make_err(sl, sc, "unterminated block comment"));
            }
            continue;
        }

        let span = Span::new(file, line, col);

        // String literal
        if c == '"' {
            i += 1;
            col += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '"' {
                    i += 1;
                    col += 1;
                    closed = true;
                    break;
                }
                if ch == '\\' {
                    i += 1;
                    col += 1;
                    if i >= chars.len() {
                        break;
                    }
                    let esc = chars[i];
                    i += 1;
                    col += 1;
                    match esc {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        '0' => s.push('\0'),
                        other => {
                            return Err(make_err(
                                span.line,
                                col - 1,
                                &format!("unknown escape sequence `\\{other}`"),
                            ))
                        }
                    }
                    continue;
                }
                if ch == '\n' {
                    line += 1;
                    col = 1;
                    i += 1;
                    s.push('\n');
                } else {
                    s.push(ch);
                    i += 1;
                    col += 1;
                }
            }
            if !closed {
                return Err(make_err(span.line, span.col, "unterminated string literal"));
            }
            tokens.push(Token {
                kind: TokenKind::StrLit(s),
                span,
            });
            continue;
        }

        // Numbers (hex / int / float with optional suffix)
        if c.is_ascii_digit() {
            let start = i;
            let mut is_float = false;
            if c == '0' && i + 1 < chars.len() && (chars[i + 1] == 'x' || chars[i + 1] == 'X') {
                i += 2;
                col += 2;
                let hex_start = i;
                while i < chars.len() && (chars[i].is_ascii_hexdigit() || chars[i] == '_') {
                    i += 1;
                    col += 1;
                }
                let raw: String = chars[hex_start..i].iter().filter(|&&x| x != '_').collect();
                if raw.is_empty() {
                    return Err(make_err(span.line, span.col, "empty hex integer literal"));
                }
                let val = i128::from_str_radix(&raw, 16)
                    .map_err(|_| make_err(span.line, span.col, "invalid hex integer literal"))?;
                let suffix = read_int_suffix(&chars, &mut i, &mut col);
                tokens.push(Token {
                    kind: TokenKind::IntLit(val, suffix),
                    span,
                });
                continue;
            }

            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                i += 1;
                col += 1;
            }
            if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                is_float = true;
                i += 1;
                col += 1;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    i += 1;
                    col += 1;
                }
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                is_float = true;
                i += 1;
                col += 1;
                if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                    i += 1;
                    col += 1;
                }
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                    col += 1;
                }
            }

            let raw: String = chars[start..i].iter().filter(|&&x| x != '_').collect();
            if is_float {
                let val = raw
                    .parse::<f64>()
                    .map_err(|_| make_err(span.line, span.col, "invalid float literal"))?;
                let suffix = read_float_suffix(&chars, &mut i, &mut col);
                tokens.push(Token {
                    kind: TokenKind::FloatLit(val, suffix),
                    span,
                });
            } else {
                // Check explicit f32/f64 suffix on integer like `1f32`
                let fs = peek_float_suffix(&chars, i);
                if let Some((suf, step)) = fs {
                    let val = raw
                        .parse::<f64>()
                        .map_err(|_| make_err(span.line, span.col, "invalid float literal"))?;
                    i += step;
                    col += step;
                    tokens.push(Token {
                        kind: TokenKind::FloatLit(val, suf),
                        span,
                    });
                } else {
                    let val = raw
                        .parse::<i128>()
                        .map_err(|_| make_err(span.line, span.col, "invalid integer literal"))?;
                    let suffix = read_int_suffix(&chars, &mut i, &mut col);
                    tokens.push(Token {
                        kind: TokenKind::IntLit(val, suffix),
                        span,
                    });
                }
            }
            continue;
        }

        // Identifiers & keywords
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
                col += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let kind = match word.as_str() {
                "fn" => TokenKind::Fn,
                "let" => TokenKind::Let,
                "mut" => TokenKind::Mut,
                "const" => TokenKind::Const,
                "struct" => TokenKind::Struct,
                "impl" => TokenKind::Impl,
                "soa" => TokenKind::Soa,
                "arena" => TokenKind::Arena,
                "simd" => TokenKind::Simd,
                "parallel" => TokenKind::Parallel,
                "each" => TokenKind::Each,
                "in" => TokenKind::In,
                "if" => TokenKind::If,
                "else" => TokenKind::Else,
                "while" => TokenKind::While,
                "for" => TokenKind::For,
                "match" => TokenKind::Match,
                "return" => TokenKind::Return,
                "break" => TokenKind::Break,
                "continue" => TokenKind::Continue,
                "import" => TokenKind::Import,
                "extern" => TokenKind::Extern,
                "as" => TokenKind::As,
                "self" => TokenKind::SelfKw,
                "pub" => TokenKind::Pub,
                "null" => TokenKind::Null,
                "true" => TokenKind::BoolLit(true),
                "false" => TokenKind::BoolLit(false),
                "_" => TokenKind::Underscore,
                _ => TokenKind::Ident(word),
            };
            tokens.push(Token { kind, span });
            continue;
        }

        // Two-character operators
        let next = chars.get(i + 1).copied();
        let two = match (c, next) {
            ('-', Some('>')) => Some(TokenKind::Arrow),
            ('=', Some('>')) => Some(TokenKind::FatArrow),
            ('=', Some('=')) => Some(TokenKind::EqEq),
            ('!', Some('=')) => Some(TokenKind::BangEq),
            ('<', Some('=')) => Some(TokenKind::LtEq),
            ('>', Some('=')) => Some(TokenKind::GtEq),
            ('&', Some('&')) => Some(TokenKind::AndAnd),
            ('|', Some('|')) => Some(TokenKind::OrOr),
            ('+', Some('=')) => Some(TokenKind::PlusEq),
            ('-', Some('=')) => Some(TokenKind::MinusEq),
            ('*', Some('=')) => Some(TokenKind::StarEq),
            ('/', Some('=')) => Some(TokenKind::SlashEq),
            (':', Some(':')) => Some(TokenKind::ColonColon),
            ('.', Some('.')) => Some(TokenKind::DotDot),
            ('<', Some('<')) => Some(TokenKind::Shl),
            ('>', Some('>')) => Some(TokenKind::Shr),
            _ => None,
        };
        if let Some(kind) = two {
            tokens.push(Token { kind, span });
            i += 2;
            col += 2;
            continue;
        }

        // Single-character punctuation / operators
        let one = match c {
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semicolon,
            '.' => TokenKind::Dot,
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '=' => TokenKind::Eq,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            '!' => TokenKind::Bang,
            '&' => TokenKind::Amp,
            '|' => TokenKind::Pipe,
            '^' => TokenKind::Caret,
            other => {
                return Err(make_err(
                    span.line,
                    span.col,
                    &format!("unexpected character `{other}`"),
                ))
            }
        };
        tokens.push(Token { kind: one, span });
        i += 1;
        col += 1;
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span::new(file, line, col),
    });
    Ok(tokens)
}

fn read_ident_at(chars: &[char], idx: usize) -> String {
    let mut j = idx;
    while j < chars.len() && chars[j].is_ascii_alphanumeric() {
        j += 1;
    }
    chars[idx..j].iter().collect()
}

fn read_int_suffix(chars: &[char], i: &mut usize, col: &mut usize) -> IntSuffix {
    let s = read_ident_at(chars, *i);
    let suf = match s.as_str() {
        "i8" => IntSuffix::I8,
        "i16" => IntSuffix::I16,
        "i32" => IntSuffix::I32,
        "i64" => IntSuffix::I64,
        "u8" => IntSuffix::U8,
        "u16" => IntSuffix::U16,
        "u32" => IntSuffix::U32,
        "u64" => IntSuffix::U64,
        _ => return IntSuffix::None,
    };
    *i += s.len();
    *col += s.len();
    suf
}

fn peek_float_suffix(chars: &[char], idx: usize) -> Option<(FloatSuffix, usize)> {
    let s = read_ident_at(chars, idx);
    match s.as_str() {
        "f32" => Some((FloatSuffix::F32, 3)),
        "f64" => Some((FloatSuffix::F64, 3)),
        _ => None,
    }
}

fn read_float_suffix(chars: &[char], i: &mut usize, col: &mut usize) -> FloatSuffix {
    if let Some((suf, step)) = peek_float_suffix(chars, *i) {
        *i += step;
        *col += step;
        suf
    } else {
        FloatSuffix::None
    }
}
