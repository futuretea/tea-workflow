use crate::errors::{Issue, Result, Span, WfError};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident(String),
    String(String),
    Int(i64),
    Float(f64),
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Eq,
    EqEq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    AndAnd,
    OrOr,
    Bang,
    Arrow,
    Comma,
    Colon,
    Dot,
    Question,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn tokenize(file: &str, src: &str) -> Result<Vec<Token>> {
    Lexer::new(file, src).run()
}

struct Lexer<'a> {
    file: &'a str,
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(file: &'a str, src: &'a str) -> Self {
        Self { file, chars: src.chars().collect(), pos: 0, line: 1, col: 1 }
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
        Span::new(self.file, self.line, self.col)
    }

    fn err(&self, span: Span, msg: impl Into<String>) -> WfError {
        let detail = msg.into();
        WfError::validation(
            format!("TWL lex error at {span}: {detail}"),
            vec![Issue::with_span("lex-error", span.to_string(), detail, span)],
        )
    }

    fn run(mut self) -> Result<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let span = self.span();
            let Some(ch) = self.peek() else {
                tokens.push(Token { kind: TokenKind::Eof, span });
                return Ok(tokens);
            };
            let kind = if ch == '"' {
                self.lex_string(span.clone())?
            } else if ch.is_ascii_digit() || (ch == '-' && self.peek_next().is_some_and(|c| c.is_ascii_digit())) {
                self.lex_number(span.clone())?
            } else if is_ident_start(ch) {
                self.lex_ident()
            } else {
                self.lex_punct(span.clone())?
            };
            tokens.push(Token { kind, span });
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some('#') || (self.peek() == Some('/') && self.peek_next() == Some('/')) {
                while let Some(c) = self.advance() {
                    if c == '\n' {
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn lex_string(&mut self, start: Span) -> Result<TokenKind> {
        self.advance(); // opening '"'
        let mut out = String::new();
        while let Some(ch) = self.advance() {
            match ch {
                '"' => return Ok(TokenKind::String(out)),
                '\n' => return Err(self.err(start, "unterminated string literal")),
                '\\' => {
                    let esc = self.advance().ok_or_else(|| self.err(start.clone(), "unterminated escape sequence"))?;
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        other => return Err(self.err(self.span(), format!("unsupported escape '\\{other}'"))),
                    }
                }
                other => out.push(other),
            }
        }
        Err(self.err(start, "unterminated string literal"))
    }

    fn lex_number(&mut self, start: Span) -> Result<TokenKind> {
        let mut raw = String::new();
        if self.peek() == Some('-') {
            raw.push(self.advance().expect("checked"));
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                raw.push(self.advance().expect("checked"));
            } else {
                break;
            }
        }
        let mut is_float = false;
        if self.peek() == Some('.') && self.peek_next().is_some_and(|c| c.is_ascii_digit()) {
            is_float = true;
            raw.push(self.advance().expect("checked"));
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    raw.push(self.advance().expect("checked"));
                } else {
                    break;
                }
            }
        }
        if is_float {
            let v: f64 = raw.parse().map_err(|_| self.err(start, format!("invalid float literal '{raw}'")))?;
            Ok(TokenKind::Float(v))
        } else {
            let v: i64 = raw.parse().map_err(|_| self.err(start, format!("invalid integer literal '{raw}'")))?;
            Ok(TokenKind::Int(v))
        }
    }

    fn lex_ident(&mut self) -> TokenKind {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                out.push(self.advance().expect("checked"));
            } else {
                break;
            }
        }
        TokenKind::Ident(out)
    }

    fn lex_punct(&mut self, start: Span) -> Result<TokenKind> {
        let ch = self.advance().expect("checked");
        if let Some(tok) = single_char_token(ch) {
            return Ok(tok);
        }
        self.lex_operator(ch, start)
    }

    fn lex_operator(&mut self, ch: char, start: Span) -> Result<TokenKind> {
        let next = self.peek();
        if let Some(tok) = two_char_operator(ch, next) {
            self.advance();
            return Ok(tok);
        }
        match ch {
            '=' => Ok(TokenKind::Eq),
            '!' => Ok(TokenKind::Bang),
            '>' => Ok(TokenKind::Gt),
            '<' => Ok(TokenKind::Lt),
            _ => Err(self.err(start, format!("unexpected character '{ch}'"))),
        }
    }
}

fn single_char_token(ch: char) -> Option<TokenKind> {
    match ch {
        '{' => Some(TokenKind::LBrace),
        '}' => Some(TokenKind::RBrace),
        '[' => Some(TokenKind::LBracket),
        ']' => Some(TokenKind::RBracket),
        '(' => Some(TokenKind::LParen),
        ')' => Some(TokenKind::RParen),
        ',' => Some(TokenKind::Comma),
        ':' => Some(TokenKind::Colon),
        '.' => Some(TokenKind::Dot),
        '?' => Some(TokenKind::Question),
        _ => None,
    }
}

fn two_char_operator(ch: char, next: Option<char>) -> Option<TokenKind> {
    match (ch, next) {
        ('=', Some('=')) => Some(TokenKind::EqEq),
        ('!', Some('=')) => Some(TokenKind::Ne),
        ('>', Some('=')) => Some(TokenKind::Ge),
        ('<', Some('=')) => Some(TokenKind::Le),
        ('-', Some('>')) => Some(TokenKind::Arrow),
        ('&', Some('&')) => Some(TokenKind::AndAnd),
        ('|', Some('|')) => Some(TokenKind::OrOr),
        _ => None,
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}
