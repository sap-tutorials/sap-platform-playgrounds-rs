//! Pure-Rust indentation-sensitive Python 3 lexer.

use sap_playground_core::{DiagnosticSeverity, PlaygroundDiagnostic};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
}

impl Span {
    pub fn new(line: usize, col: usize, end_line: usize, end_col: usize) -> Self {
        Self {
            line,
            col,
            end_line,
            end_col,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

impl SyntaxError {
    pub fn new(message: impl Into<String>, line: usize, col: usize) -> Self {
        Self {
            message: message.into(),
            line,
            col,
        }
    }

    pub fn into_diagnostic(self, file: &str) -> PlaygroundDiagnostic {
        PlaygroundDiagnostic {
            code: "PY_SYNTAX_ERROR".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: self.message,
            file: file.to_owned(),
            line: self.line.max(1),
            column: self.col.max(1),
            end_line: None,
            end_column: None,
            quick_fix: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Structural
    Newline,
    Indent,
    Dedent,
    Eof,

    // Literals
    Int(i64),
    Float(f64),
    Str(String),
    FStr(String),
    Bool(bool),
    None,

    // Identifier
    Ident(String),

    // Keywords
    And,
    As,
    Assert,
    Async,
    Await,
    Break,
    Class,
    Continue,
    Def,
    Del,
    Elif,
    Else,
    Except,
    Finally,
    For,
    From,
    Global,
    If,
    Import,
    In,
    Is,
    Lambda,
    Nonlocal,
    Not,
    Or,
    Pass,
    Raise,
    Return,
    Try,
    While,
    With,

    // Operators
    Plus,
    Minus,
    Star,
    DoubleStar,
    Slash,
    DoubleSlash,
    Percent,
    At,
    Eq,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    DoubleSlashEq,
    PercentEq,
    DoubleStarEq,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Shl,
    Shr,
    Arrow,

    // Delimiters
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Dot,
    Semi,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn tokenize(source: &str) -> Result<Vec<Token>, SyntaxError> {
    let mut lexer = Lexer::new(source);
    lexer.lex_all()
}

struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
    indent_stack: Vec<usize>,
    bracket_depth: usize,
    at_line_start: bool,
    has_tokens_on_line: bool,
}

impl Lexer {
    fn new(source: &str) -> Self {
        Self {
            chars: source.chars().collect(),
            pos: 0,
            line: 1,
            col: 1,
            indent_stack: vec![0],
            bracket_depth: 0,
            at_line_start: true,
            has_tokens_on_line: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_offset(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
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

    fn lex_all(&mut self) -> Result<Vec<Token>, SyntaxError> {
        let mut tokens = Vec::new();

        while self.pos < self.chars.len() {
            if self.at_line_start && self.bracket_depth == 0 {
                if !self.handle_indentation(&mut tokens)? {
                    continue;
                }
                self.at_line_start = false;
            }

            let Some(ch) = self.peek() else {
                break;
            };

            // Horizontal whitespace
            if ch == ' ' || ch == '\t' || ch == '\r' {
                self.advance();
                continue;
            }

            // Comment
            if ch == '#' {
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        break;
                    }
                    self.advance();
                }
                continue;
            }

            // Explicit line continuation
            if ch == '\\' {
                let start_line = self.line;
                let start_col = self.col;
                self.advance();
                if self.peek() == Some('\r') {
                    self.advance();
                }
                if self.peek() == Some('\n') {
                    self.advance();
                    continue;
                }
                return Err(SyntaxError::new(
                    "Unexpected character after line continuation character '\\'",
                    start_line,
                    start_col,
                ));
            }

            // Newline
            if ch == '\n' {
                let line = self.line;
                let col = self.col;
                self.advance();
                if self.bracket_depth == 0 {
                    if self.has_tokens_on_line {
                        tokens.push(Token {
                            kind: TokenKind::Newline,
                            span: Span::new(line, col, line, col),
                        });
                    }
                    self.at_line_start = true;
                    self.has_tokens_on_line = false;
                }
                continue;
            }

            let start_line = self.line;
            let start_col = self.col;

            // String literals with optional prefix (r, f, u, b, rf, fr)
            if self.is_string_start() {
                let tok = self.lex_string()?;
                tokens.push(tok);
                self.has_tokens_on_line = true;
                continue;
            }

            // Number literals
            if ch.is_ascii_digit()
                || (ch == '.' && self.peek_offset(1).is_some_and(|c| c.is_ascii_digit()))
            {
                let tok = self.lex_number()?;
                tokens.push(tok);
                self.has_tokens_on_line = true;
                continue;
            }

            // Identifiers & keywords
            if ch == '_' || ch.is_alphabetic() {
                let tok = self.lex_ident();
                tokens.push(tok);
                self.has_tokens_on_line = true;
                continue;
            }

            // Operators and delimiters
            let kind = self.lex_punct()?;
            match kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                    self.bracket_depth += 1;
                }
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    self.bracket_depth = self.bracket_depth.saturating_sub(1);
                }
                _ => {}
            }
            tokens.push(Token {
                kind,
                span: Span::new(start_line, start_col, self.line, self.col),
            });
            self.has_tokens_on_line = true;
        }

        if self.has_tokens_on_line {
            tokens.push(Token {
                kind: TokenKind::Newline,
                span: Span::new(self.line, self.col, self.line, self.col),
            });
        }

        while self.indent_stack.len() > 1 {
            self.indent_stack.pop();
            tokens.push(Token {
                kind: TokenKind::Dedent,
                span: Span::new(self.line, self.col, self.line, self.col),
            });
        }

        tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::new(self.line, self.col, self.line, self.col),
        });

        Ok(tokens)
    }

    /// Returns `true` if the line has real code tokens, or `false` if it was blank/comment-only.
    fn handle_indentation(&mut self, tokens: &mut Vec<Token>) -> Result<bool, SyntaxError> {
        let mut indent = 0usize;
        let start_line = self.line;
        while let Some(ch) = self.peek() {
            match ch {
                ' ' => {
                    indent += 1;
                    self.advance();
                }
                '\t' => {
                    indent += 4 - (indent % 4);
                    self.advance();
                }
                '\r' => {
                    self.advance();
                }
                _ => break,
            }
        }

        match self.peek() {
            None => return Ok(false),
            Some('\n') => {
                self.advance();
                return Ok(false);
            }
            Some('#') => {
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        self.advance();
                        break;
                    }
                    self.advance();
                }
                return Ok(false);
            }
            _ => {}
        }

        let current = *self.indent_stack.last().unwrap_or(&0);
        if indent > current {
            self.indent_stack.push(indent);
            tokens.push(Token {
                kind: TokenKind::Indent,
                span: Span::new(start_line, 1, start_line, indent + 1),
            });
        } else if indent < current {
            while let Some(&top) = self.indent_stack.last() {
                if top > indent {
                    self.indent_stack.pop();
                    tokens.push(Token {
                        kind: TokenKind::Dedent,
                        span: Span::new(start_line, 1, start_line, indent + 1),
                    });
                } else {
                    break;
                }
            }
            if *self.indent_stack.last().unwrap_or(&0) != indent {
                return Err(SyntaxError::new(
                    "IndentationError: unindent does not match any outer indentation level",
                    start_line,
                    indent + 1,
                ));
            }
        }
        Ok(true)
    }

    fn is_string_start(&self) -> bool {
        let Some(c0) = self.peek() else {
            return false;
        };
        if c0 == '\'' || c0 == '"' {
            return true;
        }
        let is_prefix = |c: char| matches!(c.to_ascii_lowercase(), 'r' | 'f' | 'u' | 'b');
        if is_prefix(c0)
            && let Some(c1) = self.peek_offset(1)
        {
            if c1 == '\'' || c1 == '"' {
                return true;
            }
            if is_prefix(c1)
                && matches!(self.peek_offset(2), Some('\'') | Some('"'))
                && !c0.eq_ignore_ascii_case(&c1)
            {
                return true;
            }
        }
        false
    }

    fn lex_string(&mut self) -> Result<Token, SyntaxError> {
        let start_line = self.line;
        let start_col = self.col;
        let mut is_raw = false;
        let mut is_fstr = false;

        while let Some(c) = self.peek() {
            if c == '\'' || c == '"' {
                break;
            }
            match c.to_ascii_lowercase() {
                'r' => is_raw = true,
                'f' => is_fstr = true,
                'u' | 'b' => {}
                _ => break,
            }
            self.advance();
        }

        let quote = self
            .advance()
            .ok_or_else(|| SyntaxError::new("Expected string quote", start_line, start_col))?;
        let triple = if self.peek() == Some(quote) && self.peek_offset(1) == Some(quote) {
            self.advance();
            self.advance();
            true
        } else {
            false
        };

        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(SyntaxError::new(
                    "Unterminated string literal",
                    start_line,
                    start_col,
                ));
            };

            if triple {
                if c == quote
                    && self.peek_offset(1) == Some(quote)
                    && self.peek_offset(2) == Some(quote)
                {
                    self.advance();
                    self.advance();
                    self.advance();
                    break;
                }
            } else if c == quote {
                self.advance();
                break;
            } else if c == '\n' {
                return Err(SyntaxError::new(
                    "Unterminated string literal (unexpected newline)",
                    start_line,
                    start_col,
                ));
            }

            if c == '\\' {
                self.advance();
                let Some(esc) = self.advance() else {
                    return Err(SyntaxError::new(
                        "Unterminated escape sequence in string literal",
                        start_line,
                        start_col,
                    ));
                };
                if is_raw {
                    out.push('\\');
                    out.push(esc);
                } else {
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '\\' => out.push('\\'),
                        '\'' => out.push('\''),
                        '"' => out.push('"'),
                        '0' => out.push('\0'),
                        '\n' => {}
                        'x' => {
                            let hex = self.take_hex(2);
                            if let Ok(v) = u32::from_str_radix(&hex, 16)
                                && let Some(ch) = char::from_u32(v)
                            {
                                out.push(ch);
                            }
                        }
                        'u' => {
                            let hex = self.take_hex(4);
                            if let Ok(v) = u32::from_str_radix(&hex, 16)
                                && let Some(ch) = char::from_u32(v)
                            {
                                out.push(ch);
                            }
                        }
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
            } else {
                self.advance();
                out.push(c);
            }
        }

        let kind = if is_fstr {
            TokenKind::FStr(out)
        } else {
            TokenKind::Str(out)
        };
        Ok(Token {
            kind,
            span: Span::new(start_line, start_col, self.line, self.col),
        })
    }

    fn take_hex(&mut self, count: usize) -> String {
        let mut s = String::with_capacity(count);
        for _ in 0..count {
            if let Some(c) = self.peek()
                && c.is_ascii_hexdigit()
            {
                s.push(c);
                self.advance();
            } else {
                break;
            }
        }
        s
    }

    fn lex_number(&mut self) -> Result<Token, SyntaxError> {
        let start_line = self.line;
        let start_col = self.col;

        // Hex / Bin / Oct
        if self.peek() == Some('0')
            && let Some(base_ch) = self.peek_offset(1)
            && matches!(base_ch, 'x' | 'X' | 'b' | 'B' | 'o' | 'O')
        {
            self.advance();
            self.advance();
            let radix = match base_ch {
                'x' | 'X' => 16,
                'b' | 'B' => 2,
                _ => 8,
            };
            let mut digits = String::new();
            while let Some(c) = self.peek() {
                if c == '_' {
                    self.advance();
                    continue;
                }
                if c.is_digit(radix) {
                    digits.push(c);
                    self.advance();
                } else {
                    break;
                }
            }
            let val = i64::from_str_radix(&digits, radix)
                .map_err(|_| SyntaxError::new("Invalid integer literal", start_line, start_col))?;
            return Ok(Token {
                kind: TokenKind::Int(val),
                span: Span::new(start_line, start_col, self.line, self.col),
            });
        }

        let mut text = String::new();
        let mut is_float = false;

        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                text.push(c);
                self.advance();
            } else if c == '_' {
                self.advance();
            } else {
                break;
            }
        }

        if self.peek() == Some('.')
            && self
                .peek_offset(1)
                .is_none_or(|c| c.is_ascii_digit() || !c.is_alphabetic() && c != '_')
        {
            // Careful: `1.0` or `.5` or `1.` is float, while `1.__str__()` is int + dot
            if self.peek_offset(1) != Some('.') {
                is_float = true;
                text.push('.');
                self.advance();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        text.push(c);
                        self.advance();
                    } else if c == '_' {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
        }

        if matches!(self.peek(), Some('e') | Some('E')) {
            is_float = true;
            text.push('e');
            self.advance();
            if matches!(self.peek(), Some('+') | Some('-'))
                && let Some(sign) = self.advance()
            {
                text.push(sign);
            }
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    text.push(c);
                    self.advance();
                } else if c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        let kind = if is_float {
            let val: f64 = text
                .parse()
                .map_err(|_| SyntaxError::new("Invalid float literal", start_line, start_col))?;
            TokenKind::Float(val)
        } else {
            let val: i64 = text
                .parse()
                .map_err(|_| SyntaxError::new("Invalid integer literal", start_line, start_col))?;
            TokenKind::Int(val)
        };

        Ok(Token {
            kind,
            span: Span::new(start_line, start_col, self.line, self.col),
        })
    }

    fn lex_ident(&mut self) -> Token {
        let start_line = self.line;
        let start_col = self.col;
        let mut ident = String::new();
        while let Some(c) = self.peek() {
            if c == '_' || c.is_alphanumeric() {
                ident.push(c);
                self.advance();
            } else {
                break;
            }
        }

        let kind = match ident.as_str() {
            "True" => TokenKind::Bool(true),
            "False" => TokenKind::Bool(false),
            "None" => TokenKind::None,
            "and" => TokenKind::And,
            "as" => TokenKind::As,
            "assert" => TokenKind::Assert,
            "async" => TokenKind::Async,
            "await" => TokenKind::Await,
            "break" => TokenKind::Break,
            "class" => TokenKind::Class,
            "continue" => TokenKind::Continue,
            "def" => TokenKind::Def,
            "del" => TokenKind::Del,
            "elif" => TokenKind::Elif,
            "else" => TokenKind::Else,
            "except" => TokenKind::Except,
            "finally" => TokenKind::Finally,
            "for" => TokenKind::For,
            "from" => TokenKind::From,
            "global" => TokenKind::Global,
            "if" => TokenKind::If,
            "import" => TokenKind::Import,
            "in" => TokenKind::In,
            "is" => TokenKind::Is,
            "lambda" => TokenKind::Lambda,
            "nonlocal" => TokenKind::Nonlocal,
            "not" => TokenKind::Not,
            "or" => TokenKind::Or,
            "pass" => TokenKind::Pass,
            "raise" => TokenKind::Raise,
            "return" => TokenKind::Return,
            "try" => TokenKind::Try,
            "while" => TokenKind::While,
            "with" => TokenKind::With,
            _ => TokenKind::Ident(ident),
        };

        Token {
            kind,
            span: Span::new(start_line, start_col, self.line, self.col),
        }
    }

    fn lex_punct(&mut self) -> Result<TokenKind, SyntaxError> {
        let start_line = self.line;
        let start_col = self.col;
        let c = self
            .advance()
            .ok_or_else(|| SyntaxError::new("Unexpected EOF", start_line, start_col))?;
        let next = self.peek();

        let kind = match (c, next) {
            ('*', Some('*')) => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::DoubleStarEq
                } else {
                    TokenKind::DoubleStar
                }
            }
            ('/', Some('/')) => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::DoubleSlashEq
                } else {
                    TokenKind::DoubleSlash
                }
            }
            ('<', Some('<')) => {
                self.advance();
                TokenKind::Shl
            }
            ('>', Some('>')) => {
                self.advance();
                TokenKind::Shr
            }
            ('=', Some('=')) => {
                self.advance();
                TokenKind::EqEq
            }
            ('!', Some('=')) => {
                self.advance();
                TokenKind::NotEq
            }
            ('<', Some('=')) => {
                self.advance();
                TokenKind::LtEq
            }
            ('>', Some('=')) => {
                self.advance();
                TokenKind::GtEq
            }
            ('+', Some('=')) => {
                self.advance();
                TokenKind::PlusEq
            }
            ('-', Some('=')) => {
                self.advance();
                TokenKind::MinusEq
            }
            ('-', Some('>')) => {
                self.advance();
                TokenKind::Arrow
            }
            ('*', Some('=')) => {
                self.advance();
                TokenKind::StarEq
            }
            ('/', Some('=')) => {
                self.advance();
                TokenKind::SlashEq
            }
            ('%', Some('=')) => {
                self.advance();
                TokenKind::PercentEq
            }
            ('+', _) => TokenKind::Plus,
            ('-', _) => TokenKind::Minus,
            ('*', _) => TokenKind::Star,
            ('/', _) => TokenKind::Slash,
            ('%', _) => TokenKind::Percent,
            ('@', _) => TokenKind::At,
            ('=', _) => TokenKind::Eq,
            ('<', _) => TokenKind::Lt,
            ('>', _) => TokenKind::Gt,
            ('&', _) => TokenKind::BitAnd,
            ('|', _) => TokenKind::BitOr,
            ('^', _) => TokenKind::BitXor,
            ('~', _) => TokenKind::BitNot,
            ('(', _) => TokenKind::LParen,
            (')', _) => TokenKind::RParen,
            ('[', _) => TokenKind::LBracket,
            (']', _) => TokenKind::RBracket,
            ('{', _) => TokenKind::LBrace,
            ('}', _) => TokenKind::RBrace,
            (',', _) => TokenKind::Comma,
            (':', _) => TokenKind::Colon,
            ('.', _) => TokenKind::Dot,
            (';', _) => TokenKind::Semi,
            _ => {
                return Err(SyntaxError::new(
                    format!("Unexpected character '{c}'"),
                    start_line,
                    start_col,
                ));
            }
        };

        Ok(kind)
    }
}
