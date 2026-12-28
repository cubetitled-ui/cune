#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Literals & identifiers
    Ident(String),
    IntLit(i64),
    IntMin, // 9223372036854775808 (only valid after unary '-')
    FloatLit(f64),
    StrLit(String),
    // Interpolated string pieces: "head{expr}mid{expr=}tail"
    InterpStart(String),
    InterpMid(String),
    InterpEnd(String),

    // Keywords
    KwImport,
    KwPub,
    KwEnum,
    KwClass,
    KwTrait,
    KwImpl,
    KwExtern,
    KwFun,
    KwLet,
    KwConst,
    KwVar,
    KwNew,
    KwOr,
    KwErr,
    KwReturn,
    KwFail,
    KwBreak,
    KwContinue,
    KwDefer,
    KwSwitch,
    KwFor,
    KwIn,
    KwIf,
    KwElse,
    KwAs,
    KwTrue,
    KwFalse,
    KwNull,

    // Punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Semi,
    Dot,
    DotDot,
    DotDotEq,
    Arrow,    // ->
    FatArrow, // =>
    Eq,    // =
    EqEq,  // ==
    NotEq, // !=
    Lt,
    LtEq,
    Gt,
    GtEq,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Question,
    AndAnd,
    OrOr,
    PipeGt, // |>
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    Amp,
    AmpEq,
    Pipe,
    PipeEq,
    Caret,
    CaretEq,
    Shl,
    ShlEq,
    Shr,
    ShrEq,
    UShr,
    UShrEq,
    Tilde,

    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for LexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: lex error: {}", self.span.line, self.span.col, self.message)
    }
}

pub struct Lexer<'a> {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
    /// Stack of open brace depths for active interpolated string expressions.
    interp_stack: Vec<usize>,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            chars: src.chars().collect(),
            pos: 0,
            line: 1,
            col: 1,
            interp_stack: Vec::new(),
            _marker: std::marker::PhantomData,
        }
    }

    pub fn tokenize(mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token()?;
            let is_eof = tok.kind == TokenKind::Eof;
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        Ok(tokens)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn span(&self) -> Span {
        Span { line: self.line, col: self.col }
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), LexError> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.advance();
                }
                Some('/') if self.peek_next() == Some('/') => {
                    while let Some(c) = self.advance() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                Some('/') if self.peek_next() == Some('*') => {
                    let start = self.span();
                    self.advance();
                    self.advance();
                    let mut closed = false;
                    while let Some(c) = self.advance() {
                        if c == '*' && self.peek() == Some('/') {
                            self.advance();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return Err(LexError {
                            message: "unterminated block comment".into(),
                            span: start,
                        });
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn read_escape(&mut self, span: Span) -> Result<char, LexError> {
        match self.advance() {
            Some('n') => Ok('\n'),
            Some('r') => Ok('\r'),
            Some('t') => Ok('\t'),
            Some('b') => Ok('\u{0008}'),
            Some('f') => Ok('\u{000C}'),
            Some('\\') => Ok('\\'),
            Some('"') => Ok('"'),
            Some('{') => Ok('{'),
            Some('}') => Ok('}'),
            Some('0') => Ok('\0'),
            Some(other) => Err(LexError {
                message: format!("unknown escape sequence: \\{other}"),
                span,
            }),
            None => Err(LexError {
                message: "unterminated escape sequence".into(),
                span,
            }),
        }
    }

    fn lex_string(&mut self, is_continuation: bool, start: Span) -> Result<Token, LexError> {
        let mut buf = String::new();
        loop {
            match self.advance() {
                Some('"') => {
                    let kind = if is_continuation {
                        TokenKind::InterpEnd(buf)
                    } else {
                        TokenKind::StrLit(buf)
                    };
                    return Ok(Token { kind, span: start });
                }
                Some('\\') => {
                    let esc = self.read_escape(start)?;
                    buf.push(esc);
                }
                Some('{') => {
                    self.interp_stack.push(0);
                    let kind = if is_continuation {
                        TokenKind::InterpMid(buf)
                    } else {
                        TokenKind::InterpStart(buf)
                    };
                    return Ok(Token { kind, span: start });
                }
                Some(c) => buf.push(c),
                None => {
                    return Err(LexError {
                        message: "unterminated string literal".into(),
                        span: start,
                    });
                }
            }
        }
    }

    fn lex_number(&mut self, first: char, start: Span) -> Result<Token, LexError> {
        // Support 0x/0X (hex), 0b/0B (binary), 0o/0O (octal) integer literals with `_` separators.
        if first == '0' {
            if let Some(prefix @ ('x' | 'X' | 'b' | 'B' | 'o' | 'O')) = self.peek() {
                self.advance();
                let (radix, label) = match prefix {
                    'x' | 'X' => (16u32, "hex"),
                    'b' | 'B' => (2u32, "binary"),
                    _ => (8u32, "octal"),
                };
                let mut digits = String::new();
                while let Some(c) = self.peek() {
                    if c == '_' {
                        self.advance();
                    } else if c.is_digit(radix) {
                        digits.push(c);
                        self.advance();
                    } else if c.is_ascii_alphanumeric() {
                        return Err(LexError {
                            message: format!("invalid digit '{c}' in {label} literal"),
                            span: start,
                        });
                    } else {
                        break;
                    }
                }
                if digits.is_empty() {
                    return Err(LexError {
                        message: format!("expected digits after '0{prefix}' in {label} literal"),
                        span: start,
                    });
                }
                let v = u64::from_str_radix(&digits, radix).map_err(|_| LexError {
                    message: format!("invalid {label} literal: 0{prefix}{digits}"),
                    span: start,
                })?;
                return Ok(Token { kind: TokenKind::IntLit(v as i64), span: start });
            }
        }
        let mut s = String::new();
        s.push(first);
        let mut is_float = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '_' {
                if c != '_' {
                    s.push(c);
                }
                self.advance();
            } else if c == '.' && !is_float && self.peek_next() != Some('.') {
                is_float = true;
                s.push('.');
                self.advance();
            } else {
                break;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            let e = self.advance().unwrap();
            s.push(e);
            if matches!(self.peek(), Some('+' | '-')) {
                s.push(self.advance().unwrap());
            }
            let mut exp_digits = 0usize;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    if c != '_' {
                        s.push(c);
                        exp_digits += 1;
                    }
                    self.advance();
                } else {
                    break;
                }
            }
            if exp_digits == 0 {
                return Err(LexError {
                    message: format!("expected exponent digits in float literal: {s}"),
                    span: start,
                });
            }
        }
        if is_float {
            let v = s.parse::<f64>().map_err(|_| LexError {
                message: format!("invalid float literal: {s}"),
                span: start,
            })?;
            Ok(Token { kind: TokenKind::FloatLit(v), span: start })
        } else if s == "9223372036854775808" {
            Ok(Token { kind: TokenKind::IntMin, span: start })
        } else {
            let v = s.parse::<i64>().map_err(|_| LexError {
                message: format!("invalid int literal: {s}"),
                span: start,
            })?;
            Ok(Token { kind: TokenKind::IntLit(v), span: start })
        }
    }

    fn lex_ident(&mut self, first: char, start: Span) -> Token {
        let mut s = String::new();
        s.push(first);
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' {
                s.push(c);
                self.advance();
            } else {
                break;
            }
        }
        let kind = match s.as_str() {
            "import" => TokenKind::KwImport,
            "pub" => TokenKind::KwPub,
            "enum" => TokenKind::KwEnum,
            "class" => TokenKind::KwClass,
            "trait" => TokenKind::KwTrait,
            "impl" => TokenKind::KwImpl,
            "extern" => TokenKind::KwExtern,
            "fun" => TokenKind::KwFun,
            "let" => TokenKind::KwLet,
            "const" => TokenKind::KwConst,
            "var" => TokenKind::KwVar,
            "new" => TokenKind::KwNew,
            "or" => TokenKind::KwOr,
            "err" => TokenKind::KwErr,
            "return" => TokenKind::KwReturn,
            "fail" => TokenKind::KwFail,
            "break" => TokenKind::KwBreak,
            "continue" => TokenKind::KwContinue,
            "defer" => TokenKind::KwDefer,
            "switch" => TokenKind::KwSwitch,
            "for" => TokenKind::KwFor,
            "in" => TokenKind::KwIn,
            "if" => TokenKind::KwIf,
            "else" => TokenKind::KwElse,
            "as" => TokenKind::KwAs,
            "true" => TokenKind::KwTrue,
            "false" => TokenKind::KwFalse,
            "null" => TokenKind::KwNull,
            _ => TokenKind::Ident(s),
        };
        Token { kind, span: start }
    }

    fn next_token(&mut self) -> Result<Token, LexError> {
        self.skip_ws_and_comments()?;
        let start = self.span();
        let Some(ch) = self.advance() else {
            return Ok(Token { kind: TokenKind::Eof, span: start });
        };

        let tok = match ch {
            '"' => return self.lex_string(false, start),
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '{' => {
                if let Some(depth) = self.interp_stack.last_mut() {
                    *depth += 1;
                }
                TokenKind::LBrace
            }
            '}' => {
                if let Some(depth) = self.interp_stack.last_mut() {
                    if *depth == 0 {
                        self.interp_stack.pop();
                        return self.lex_string(true, start);
                    }
                    *depth -= 1;
                }
                TokenKind::RBrace
            }
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semi,
            '?' => TokenKind::Question,
            '*' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::StarEq
                } else {
                    TokenKind::Star
                }
            }
            '/' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::SlashEq
                } else {
                    TokenKind::Slash
                }
            }
            '%' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::PercentEq
                } else {
                    TokenKind::Percent
                }
            }
            '.' => {
                if self.peek() == Some('.') {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        TokenKind::DotDotEq
                    } else {
                        TokenKind::DotDot
                    }
                } else {
                    TokenKind::Dot
                }
            }
            '-' => {
                if self.peek() == Some('>') {
                    self.advance();
                    TokenKind::Arrow
                } else if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::MinusEq
                } else {
                    TokenKind::Minus
                }
            }
            '+' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::PlusEq
                } else {
                    TokenKind::Plus
                }
            }
            '=' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::EqEq
                } else if self.peek() == Some('>') {
                    self.advance();
                    TokenKind::FatArrow
                } else {
                    TokenKind::Eq
                }
            }
            '!' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::NotEq
                } else {
                    TokenKind::Bang
                }
            }
            '<' => {
                if self.peek() == Some('<') {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        TokenKind::ShlEq
                    } else {
                        TokenKind::Shl
                    }
                } else if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::LtEq
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.peek() == Some('>') {
                    self.advance();
                    if self.peek() == Some('>') {
                        self.advance();
                        if self.peek() == Some('=') {
                            self.advance();
                            TokenKind::UShrEq
                        } else {
                            TokenKind::UShr
                        }
                    } else if self.peek() == Some('=') {
                        self.advance();
                        TokenKind::ShrEq
                    } else {
                        TokenKind::Shr
                    }
                } else if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::GtEq
                } else {
                    TokenKind::Gt
                }
            }
            '&' => {
                if self.peek() == Some('&') {
                    self.advance();
                    TokenKind::AndAnd
                } else if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::AmpEq
                } else {
                    TokenKind::Amp
                }
            }
            '|' => {
                if self.peek() == Some('|') {
                    self.advance();
                    TokenKind::OrOr
                } else if self.peek() == Some('>') {
                    self.advance();
                    TokenKind::PipeGt
                } else if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::PipeEq
                } else {
                    TokenKind::Pipe
                }
            }
            '^' => {
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::CaretEq
                } else {
                    TokenKind::Caret
                }
            }
            '~' => TokenKind::Tilde,
            c if c.is_ascii_digit() => return self.lex_number(c, start),
            c if c.is_ascii_alphabetic() || c == '_' => return Ok(self.lex_ident(c, start)),
            other => {
                return Err(LexError {
                    message: format!("unexpected character: '{other}'"),
                    span: start,
                });
            }
        };

        Ok(Token { kind: tok, span: start })
    }
}
