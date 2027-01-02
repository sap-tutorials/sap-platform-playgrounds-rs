//! Fuel-Capped Pure-Rust CAP JavaScript Handler Engine (`#![forbid(unsafe_code)]`, zero browser `eval`).
//!
//! Supports idiomatic SAP CAP Node.js handler modules (`cds.service.impl`, `module.exports = async (srv) => ...`,
//! `export default class ... extends cds.ApplicationService`), CQL fluent builders (`SELECT`, `INSERT`,
//! `UPDATE`, `DELETE`), `cds.connect.to(...)` over `VirtualMeshHandler`, and standard JS expressions/control flow.

use crate::cds_parser::{CdsModel, service_slug};
use crate::db::{CapDatabase, CqlSelect, DbError, FilterExpr, OrderBy, UpdateOp, number_value};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    CloudEvent, ConsoleLevel, DiagnosticSeverity, FuelMeter, PlaygroundDiagnostic, RuntimeContext,
    SandboxError, VirtualHttpRequest, VirtualMeshHandler, deterministic_embedding,
    evaluate_content_filter, mask_pii, topic_matches,
};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use thiserror::Error;

const MAX_CALL_DEPTH: usize = 96;

#[derive(Debug, Error, Clone)]
pub enum JsError {
    #[error("{0}")]
    Sandbox(#[from] SandboxError),
    #[error("Request rejected ({status}): {message}")]
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
    #[error("CAP JS runtime error: {0}")]
    Runtime(String),
}

// ---------------------------------------------------------------------------
// AST (Send + Sync so parsed programs can be cached in CapWorkspaceRuntime)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct JsProgram {
    pub file_name: String,
    pub statements: Vec<Stmt>,
    pub exported_class_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Ident(String),
    Object(Vec<(String, Pattern, Option<Expr>)>),
    Array(Vec<(Pattern, Option<Expr>)>),
}

#[derive(Debug, Clone)]
pub struct Param {
    pub pattern: Pattern,
    pub default: Option<Expr>,
    pub rest: bool,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    VarDecl {
        pattern: Pattern,
        init: Option<Expr>,
    },
    FunctionDecl {
        name: String,
        params: Vec<Param>,
        body: Vec<Stmt>,
    },
    ClassDecl {
        name: String,
        methods: Vec<(String, Vec<Param>, Vec<Stmt>)>,
    },
    ExportDefault(Box<Stmt>),
    ExportNamed {
        decl: Option<Box<Stmt>>,
        specifiers: Vec<(String, String)>,
        from_module: Option<String>,
    },
    ImportCds {
        module: String,
        binding: Option<String>,
        is_namespace: bool,
        named: Vec<(String, String)>,
    },
    Block(Vec<Stmt>),
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    While {
        cond: Expr,
        body: Box<Stmt>,
    },
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        update: Option<Expr>,
        body: Box<Stmt>,
    },
    ForOf {
        binding: Pattern,
        iter: Expr,
        body: Box<Stmt>,
        is_in: bool,
    },
    Switch {
        discriminant: Expr,
        cases: Vec<(Option<Expr>, Vec<Stmt>)>,
    },
    Try {
        try_block: Vec<Stmt>,
        catch_param: Option<String>,
        catch_block: Option<Vec<Stmt>>,
        finally_block: Option<Vec<Stmt>>,
    },
    Return(Option<Expr>),
    Throw(Expr),
    Break,
    Continue,
    Expr(Expr),
    Empty,
}

#[derive(Debug, Clone)]
pub enum TemplatePart {
    Literal(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ObjEntry {
    Prop(String, Expr),
    Computed(Expr, Expr),
    Spread(Expr),
}

#[derive(Debug, Clone)]
pub enum ArrayElem {
    Expr(Expr),
    Spread(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Pos,
    Not,
    Typeof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    PowAssign,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Template(Vec<TemplatePart>),
    TaggedTemplate {
        tag: Box<Expr>,
        quasis: Vec<String>,
        exprs: Vec<Expr>,
    },
    Ident(String),
    This,
    Super,
    Array(Vec<ArrayElem>),
    Object(Vec<ObjEntry>),
    Function {
        name: Option<String>,
        params: Vec<Param>,
        body: Vec<Stmt>,
    },
    Unary(UnaryOp, Box<Expr>),
    Await(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    Update {
        target: Box<Expr>,
        increment: bool,
        prefix: bool,
    },
    Member {
        object: Box<Expr>,
        property: String,
        optional: bool,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
        optional: bool,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<ArrayElem>,
        optional: bool,
    },
    New {
        callee: Box<Expr>,
        args: Vec<ArrayElem>,
    },
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum RawTemplateChunk {
    Lit(String),
    ExprSrc(String),
}

#[derive(Debug, Clone, PartialEq)]
enum TokKind {
    Ident(String),
    Number(f64),
    String(String),
    Template(Vec<RawTemplateChunk>),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Dot,
    Spread,
    OptChain,
    Comma,
    Colon,
    Semi,
    Question,
    Arrow,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Bang,
    Eq,
    EqEq,
    EqEqEq,
    BangEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,
    Amp,
    AndAnd,
    Pipe,
    OrOr,
    Nullish,
    PlusEq,
    MinusEq,
    StarEq,
    StarStarEq,
    SlashEq,
    Eof,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    line: usize,
    col: usize,
    had_newline_before: bool,
}

struct JsLexer<'a> {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
    _marker: std::marker::PhantomData<&'a str>,
}

impl<'a> JsLexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            chars: src.chars().collect(),
            pos: 0,
            line: 1,
            col: 1,
            _marker: std::marker::PhantomData,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_n(&self, n: usize) -> Option<char> {
        self.chars.get(self.pos + n).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn skip_ws_and_comments(&mut self) -> bool {
        let mut saw_newline = false;
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    if c == '\n' {
                        saw_newline = true;
                    }
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some('/') && self.peek_n(1) == Some('/') {
                while let Some(c) = self.advance() {
                    if c == '\n' {
                        saw_newline = true;
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some('/') && self.peek_n(1) == Some('*') {
                self.advance();
                self.advance();
                while let Some(c) = self.advance() {
                    if c == '\n' {
                        saw_newline = true;
                    }
                    if c == '*' && self.peek() == Some('/') {
                        self.advance();
                        break;
                    }
                }
                continue;
            }
            break;
        }
        saw_newline
    }

    fn tokenize(mut self) -> Vec<Tok> {
        let mut out = Vec::new();
        loop {
            let had_nl = self.skip_ws_and_comments();
            let line = self.line;
            let col = self.col;
            let Some(c) = self.peek() else {
                out.push(Tok {
                    kind: TokKind::Eof,
                    line,
                    col,
                    had_newline_before: had_nl,
                });
                break;
            };

            let kind = match c {
                '(' => {
                    self.advance();
                    TokKind::LParen
                }
                ')' => {
                    self.advance();
                    TokKind::RParen
                }
                '{' => {
                    self.advance();
                    TokKind::LBrace
                }
                '}' => {
                    self.advance();
                    TokKind::RBrace
                }
                '[' => {
                    self.advance();
                    TokKind::LBracket
                }
                ']' => {
                    self.advance();
                    TokKind::RBracket
                }
                ',' => {
                    self.advance();
                    TokKind::Comma
                }
                ':' => {
                    self.advance();
                    TokKind::Colon
                }
                ';' => {
                    self.advance();
                    TokKind::Semi
                }
                '%' => {
                    self.advance();
                    TokKind::Percent
                }
                '.' => {
                    if self.peek_n(1) == Some('.') && self.peek_n(2) == Some('.') {
                        self.advance();
                        self.advance();
                        self.advance();
                        TokKind::Spread
                    } else {
                        self.advance();
                        TokKind::Dot
                    }
                }
                '?' => {
                    self.advance();
                    if self.peek() == Some('?') {
                        self.advance();
                        TokKind::Nullish
                    } else if self.peek() == Some('.') {
                        self.advance();
                        TokKind::OptChain
                    } else {
                        TokKind::Question
                    }
                }
                '+' => {
                    self.advance();
                    if self.peek() == Some('+') {
                        self.advance();
                        TokKind::PlusPlus
                    } else if self.peek() == Some('=') {
                        self.advance();
                        TokKind::PlusEq
                    } else {
                        TokKind::Plus
                    }
                }
                '-' => {
                    self.advance();
                    if self.peek() == Some('-') {
                        self.advance();
                        TokKind::MinusMinus
                    } else if self.peek() == Some('=') {
                        self.advance();
                        TokKind::MinusEq
                    } else {
                        TokKind::Minus
                    }
                }
                '*' => {
                    self.advance();
                    if self.peek() == Some('*') {
                        self.advance();
                        if self.peek() == Some('=') {
                            self.advance();
                            TokKind::StarStarEq
                        } else {
                            TokKind::StarStar
                        }
                    } else if self.peek() == Some('=') {
                        self.advance();
                        TokKind::StarEq
                    } else {
                        TokKind::Star
                    }
                }
                '/' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        TokKind::SlashEq
                    } else {
                        TokKind::Slash
                    }
                }
                '=' => {
                    self.advance();
                    if self.peek() == Some('>') {
                        self.advance();
                        TokKind::Arrow
                    } else if self.peek() == Some('=') {
                        self.advance();
                        if self.peek() == Some('=') {
                            self.advance();
                            TokKind::EqEqEq
                        } else {
                            TokKind::EqEq
                        }
                    } else {
                        TokKind::Eq
                    }
                }
                '!' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        if self.peek() == Some('=') {
                            self.advance();
                            TokKind::BangEqEq
                        } else {
                            TokKind::BangEq
                        }
                    } else {
                        TokKind::Bang
                    }
                }
                '<' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        TokKind::Le
                    } else {
                        TokKind::Lt
                    }
                }
                '>' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        TokKind::Ge
                    } else {
                        TokKind::Gt
                    }
                }
                '&' => {
                    self.advance();
                    if self.peek() == Some('&') {
                        self.advance();
                        TokKind::AndAnd
                    } else {
                        TokKind::Amp
                    }
                }
                '|' => {
                    self.advance();
                    if self.peek() == Some('|') {
                        self.advance();
                        TokKind::OrOr
                    } else {
                        TokKind::Pipe
                    }
                }
                '\'' | '"' => TokKind::String(self.read_string(c)),
                '`' => TokKind::Template(self.read_template()),
                d if d.is_ascii_digit() => {
                    let mut num = String::new();
                    while let Some(ch) = self.peek() {
                        if ch.is_ascii_digit() || ch == '.' || ch == '_' {
                            let ch = self.advance().unwrap();
                            if ch != '_' {
                                num.push(ch);
                            }
                        } else {
                            break;
                        }
                    }
                    TokKind::Number(num.parse::<f64>().unwrap_or(0.0))
                }
                ch if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' => {
                    let mut id = String::new();
                    while let Some(x) = self.peek() {
                        if x.is_ascii_alphanumeric() || x == '_' || x == '$' {
                            id.push(self.advance().unwrap());
                        } else {
                            break;
                        }
                    }
                    TokKind::Ident(id)
                }
                _ => {
                    self.advance();
                    continue;
                }
            };

            out.push(Tok {
                kind,
                line,
                col,
                had_newline_before: had_nl,
            });
        }
        out
    }

    fn read_string(&mut self, quote: char) -> String {
        self.advance();
        let mut s = String::new();
        while let Some(ch) = self.advance() {
            if ch == quote {
                break;
            }
            if ch == '\\' {
                if let Some(esc) = self.advance() {
                    match esc {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        '\\' => s.push('\\'),
                        '\'' => s.push('\''),
                        '"' => s.push('"'),
                        other => s.push(other),
                    }
                }
            } else {
                s.push(ch);
            }
        }
        s
    }

    fn read_template(&mut self) -> Vec<RawTemplateChunk> {
        self.advance(); // opening `
        let mut chunks = Vec::new();
        let mut lit = String::new();
        while let Some(ch) = self.advance() {
            if ch == '`' {
                break;
            }
            if ch == '\\' {
                if let Some(esc) = self.advance() {
                    match esc {
                        'n' => lit.push('\n'),
                        't' => lit.push('\t'),
                        'r' => lit.push('\r'),
                        other => lit.push(other),
                    }
                }
            } else if ch == '$' && self.peek() == Some('{') {
                self.advance(); // '{'
                if !lit.is_empty() {
                    chunks.push(RawTemplateChunk::Lit(std::mem::take(&mut lit)));
                }
                let mut expr_src = String::new();
                let mut depth = 1usize;
                while let Some(ec) = self.advance() {
                    if ec == '\'' || ec == '"' {
                        expr_src.push(ec);
                        while let Some(sc) = self.advance() {
                            expr_src.push(sc);
                            if sc == '\\'
                                && let Some(nx) = self.advance()
                            {
                                expr_src.push(nx);
                            } else if sc == ec {
                                break;
                            }
                        }
                        continue;
                    }
                    if ec == '{' {
                        depth += 1;
                        expr_src.push(ec);
                    } else if ec == '}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        expr_src.push(ec);
                    } else {
                        expr_src.push(ec);
                    }
                }
                chunks.push(RawTemplateChunk::ExprSrc(expr_src));
            } else {
                lit.push(ch);
            }
        }
        if !lit.is_empty() {
            chunks.push(RawTemplateChunk::Lit(lit));
        }
        chunks
    }
}

// ---------------------------------------------------------------------------
// Recursive-Descent Parser
// ---------------------------------------------------------------------------

struct JsParser {
    file_name: String,
    tokens: Vec<Tok>,
    pos: usize,
}

pub type ParseResult<T> = Result<T, Box<PlaygroundDiagnostic>>;

pub fn parse_js_handler(source: &str, file_name: &str) -> ParseResult<JsProgram> {
    let mut parser = JsParser {
        file_name: file_name.to_owned(),
        tokens: JsLexer::new(source).tokenize(),
        pos: 0,
    };
    let mut statements = Vec::new();
    let mut exported_class_name = None;

    while !parser.is_eof() {
        let stmt = parser.parse_stmt()?;
        match &stmt {
            Stmt::ExportDefault(inner) => {
                if let Stmt::ClassDecl { name, .. } = inner.as_ref() {
                    exported_class_name = Some(name.clone());
                }
            }
            Stmt::ClassDecl { name, .. } if exported_class_name.is_none() => {
                exported_class_name = Some(name.clone());
            }
            _ => {}
        }
        statements.push(stmt);
    }

    Ok(JsProgram {
        file_name: file_name.to_owned(),
        statements,
        exported_class_name,
    })
}

impl JsParser {
    fn peek(&self) -> &Tok {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek_kind(&self) -> &TokKind {
        &self.peek().kind
    }

    fn peek_n_kind(&self, n: usize) -> Option<&TokKind> {
        self.tokens.get(self.pos + n).map(|t| &t.kind)
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek_kind(), TokKind::Eof)
    }

    fn advance(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn check_kw(&self, kw: &str) -> bool {
        matches!(self.peek_kind(), TokKind::Ident(s) if s == kw)
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.check_kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat(&mut self, kind: &TokKind) -> bool {
        if self.peek_kind() == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokKind, label: &str) -> Result<Tok, Box<PlaygroundDiagnostic>> {
        if self.peek_kind() == kind {
            Ok(self.advance())
        } else {
            let t = self.peek();
            Err(self.error(
                t.line,
                t.col,
                format!("Expected {label}, found {:?}", t.kind),
            ))
        }
    }

    fn expect_ident(&mut self) -> Result<String, Box<PlaygroundDiagnostic>> {
        match self.peek_kind().clone() {
            TokKind::Ident(s) => {
                self.advance();
                Ok(s)
            }
            _ => {
                let t = self.peek();
                Err(self.error(
                    t.line,
                    t.col,
                    format!("Expected identifier, found {:?}", t.kind),
                ))
            }
        }
    }

    fn eat_semi(&mut self) {
        self.eat(&TokKind::Semi);
    }

    fn error(&self, line: usize, col: usize, msg: impl Into<String>) -> Box<PlaygroundDiagnostic> {
        Box::new(PlaygroundDiagnostic {
            code: "CAP_JS_SYNTAX".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: msg.into(),
            file: self.file_name.clone(),
            line,
            column: col,
            end_line: None,
            end_column: None,
            quick_fix: None,
        })
    }

    fn parse_stmt(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        if self.eat(&TokKind::Semi) {
            return Ok(Stmt::Empty);
        }
        if self.check_kw("import") && !matches!(self.peek_n_kind(1), Some(TokKind::Dot)) {
            return self.parse_import();
        }
        if self.check_kw("export") {
            return self.parse_export();
        }
        // TypeScript `interface Foo { ... }` declaration
        if self.check_kw("interface") && matches!(self.peek_n_kind(1), Some(TokKind::Ident(_))) {
            self.skip_ts_interface();
            return Ok(Stmt::Empty);
        }
        // TypeScript `type Bar = ...;` / `type Bar<T> = ...;` alias declaration
        if self.check_kw("type")
            && matches!(self.peek_n_kind(1), Some(TokKind::Ident(_)))
            && matches!(self.peek_n_kind(2), Some(TokKind::Eq | TokKind::Lt))
        {
            self.skip_ts_type_alias();
            return Ok(Stmt::Empty);
        }
        if self.check_kw("const") || self.check_kw("let") || self.check_kw("var") {
            return self.parse_var_decl();
        }
        if self.check_kw("class") {
            return self.parse_class_decl();
        }
        if self.check_kw("async")
            && matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s == "function")
        {
            self.advance();
            return self.parse_function_decl();
        }
        if self.check_kw("function") {
            return self.parse_function_decl();
        }
        if self.eat_kw("if") {
            return self.parse_if();
        }
        if self.eat_kw("while") {
            return self.parse_while();
        }
        if self.eat_kw("for") {
            return self.parse_for();
        }
        if self.eat_kw("switch") {
            return self.parse_switch();
        }
        if self.eat_kw("try") {
            return self.parse_try();
        }
        if self.eat_kw("return") {
            if matches!(
                self.peek_kind(),
                TokKind::Semi | TokKind::RBrace | TokKind::Eof
            ) || self.peek().had_newline_before
            {
                self.eat_semi();
                return Ok(Stmt::Return(None));
            }
            let expr = self.parse_expr()?;
            self.eat_semi();
            return Ok(Stmt::Return(Some(expr)));
        }
        if self.eat_kw("throw") {
            let expr = self.parse_expr()?;
            self.eat_semi();
            return Ok(Stmt::Throw(expr));
        }
        if self.eat_kw("break") {
            self.eat_semi();
            return Ok(Stmt::Break);
        }
        if self.eat_kw("continue") {
            self.eat_semi();
            return Ok(Stmt::Continue);
        }
        if matches!(self.peek_kind(), TokKind::LBrace) {
            return Ok(Stmt::Block(self.parse_block()?));
        }

        let expr = self.parse_expr()?;
        self.eat_semi();
        Ok(Stmt::Expr(expr))
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&TokKind::RBrace, "'}'")?;
        Ok(stmts)
    }

    fn parse_import(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.advance(); // 'import'
        // TypeScript `import type ...` — strip completely
        if self.check_kw("type")
            && !matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s == "from" || s == "as")
            && !matches!(self.peek_n_kind(1), Some(TokKind::Comma))
        {
            while !self.is_eof() {
                if self.eat(&TokKind::Semi) {
                    break;
                }
                if matches!(self.peek_kind(), TokKind::String(_)) {
                    self.advance();
                    self.eat_semi();
                    break;
                }
                self.advance();
            }
            return Ok(Stmt::Empty);
        }

        let mut binding = None;
        let mut is_namespace = false;
        let mut named = Vec::new();
        if self.eat(&TokKind::LBrace) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
                // TypeScript inline `import { type Foo, bar } from '...'`
                if self.check_kw("type")
                    && matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s != "as")
                {
                    self.advance(); // 'type'
                    let _ = self.expect_ident();
                    if self.eat_kw("as") {
                        let _ = self.expect_ident();
                    }
                    self.eat(&TokKind::Comma);
                    continue;
                }
                let orig = self.expect_ident()?;
                let local = if self.eat_kw("as") {
                    self.expect_ident()?
                } else {
                    orig.clone()
                };
                named.push((orig, local));
                self.eat(&TokKind::Comma);
            }
            self.expect(&TokKind::RBrace, "'}'")?;
        } else if self.eat(&TokKind::Star) {
            self.eat_kw("as");
            binding = Some(self.expect_ident()?);
            is_namespace = true;
        } else if matches!(self.peek_kind(), TokKind::Ident(_)) {
            binding = Some(self.expect_ident()?);
            if self.eat(&TokKind::Comma) {
                if self.eat(&TokKind::LBrace) {
                    while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
                        if self.check_kw("type")
                            && matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s != "as")
                        {
                            self.advance();
                            let _ = self.expect_ident();
                            if self.eat_kw("as") {
                                let _ = self.expect_ident();
                            }
                            self.eat(&TokKind::Comma);
                            continue;
                        }
                        let orig = self.expect_ident()?;
                        let local = if self.eat_kw("as") {
                            self.expect_ident()?
                        } else {
                            orig.clone()
                        };
                        named.push((orig, local));
                        self.eat(&TokKind::Comma);
                    }
                    self.expect(&TokKind::RBrace, "'}'")?;
                } else if self.eat(&TokKind::Star) {
                    self.eat_kw("as");
                    let _ = self.expect_ident();
                }
            }
        }
        self.eat_kw("from");
        let module = if let TokKind::String(m) = self.peek_kind().clone() {
            self.advance();
            m
        } else {
            "@sap/cds".to_owned()
        };
        self.eat_semi();
        Ok(Stmt::ImportCds {
            module,
            binding,
            is_namespace,
            named,
        })
    }

    fn parse_export(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.advance(); // 'export'
        // TypeScript `export interface ...` / `export type ...`
        if self.check_kw("interface") && matches!(self.peek_n_kind(1), Some(TokKind::Ident(_))) {
            self.skip_ts_interface();
            return Ok(Stmt::Empty);
        }
        if self.check_kw("type")
            && matches!(self.peek_n_kind(1), Some(TokKind::Ident(_)))
            && matches!(self.peek_n_kind(2), Some(TokKind::Eq | TokKind::Lt))
        {
            self.skip_ts_type_alias();
            return Ok(Stmt::Empty);
        }
        if self.check_kw("type") && matches!(self.peek_n_kind(1), Some(TokKind::LBrace)) {
            self.advance(); // 'type'
            self.skip_balanced(&TokKind::LBrace, &TokKind::RBrace);
            if self.eat_kw("from") && matches!(self.peek_kind(), TokKind::String(_)) {
                self.advance();
            }
            self.eat_semi();
            return Ok(Stmt::Empty);
        }
        if self.eat_kw("default") {
            if self.check_kw("class") {
                return Ok(Stmt::ExportDefault(Box::new(self.parse_class_decl()?)));
            }
            if self.check_kw("async")
                && matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s == "function")
            {
                self.advance();
                return Ok(Stmt::ExportDefault(Box::new(self.parse_function_decl()?)));
            }
            if self.check_kw("function") {
                return Ok(Stmt::ExportDefault(Box::new(self.parse_function_decl()?)));
            }
            let expr = self.parse_expr()?;
            self.eat_semi();
            return Ok(Stmt::ExportDefault(Box::new(Stmt::Expr(expr))));
        }
        // `export { a, b as c } [from './mod.js']`
        if self.eat(&TokKind::LBrace) {
            let mut specifiers = Vec::new();
            while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
                if self.check_kw("type")
                    && matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s != "as")
                {
                    self.advance();
                    let _ = self.expect_ident();
                    if self.eat_kw("as") {
                        let _ = self.expect_ident();
                    }
                    self.eat(&TokKind::Comma);
                    continue;
                }
                let local = self.expect_ident()?;
                let exported = if self.eat_kw("as") {
                    self.expect_ident()?
                } else {
                    local.clone()
                };
                specifiers.push((local, exported));
                self.eat(&TokKind::Comma);
            }
            self.expect(&TokKind::RBrace, "'}'")?;
            let from_module = if self.eat_kw("from") {
                if let TokKind::String(m) = self.peek_kind().clone() {
                    self.advance();
                    Some(m)
                } else {
                    None
                }
            } else {
                None
            };
            self.eat_semi();
            return Ok(Stmt::ExportNamed {
                decl: None,
                specifiers,
                from_module,
            });
        }
        // `export * [as ns] from './mod.js'`
        if self.eat(&TokKind::Star) {
            let exported = if self.eat_kw("as") {
                self.expect_ident()?
            } else {
                "*".to_owned()
            };
            self.eat_kw("from");
            let from_module = if let TokKind::String(m) = self.peek_kind().clone() {
                self.advance();
                Some(m)
            } else {
                None
            };
            self.eat_semi();
            return Ok(Stmt::ExportNamed {
                decl: None,
                specifiers: vec![("*".to_owned(), exported)],
                from_module,
            });
        }
        // `export function ...` / `export async function ...` / `export const ...` / `export class ...`
        let inner = self.parse_stmt()?;
        Ok(Stmt::ExportNamed {
            decl: Some(Box::new(inner)),
            specifiers: Vec::new(),
            from_module: None,
        })
    }

    fn parse_var_decl(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.advance(); // const / let / var
        let pattern = self.parse_pattern()?;
        if self.eat(&TokKind::Colon) {
            self.skip_ts_type();
        }
        let init = if self.eat(&TokKind::Eq) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        // Handle multi-declarator `let a = 1, b = 2;`
        if self.eat(&TokKind::Comma) {
            let mut stmts = vec![Stmt::VarDecl { pattern, init }];
            loop {
                let p = self.parse_pattern()?;
                if self.eat(&TokKind::Colon) {
                    self.skip_ts_type();
                }
                let i = if self.eat(&TokKind::Eq) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                stmts.push(Stmt::VarDecl {
                    pattern: p,
                    init: i,
                });
                if !self.eat(&TokKind::Comma) {
                    break;
                }
            }
            self.eat_semi();
            return Ok(Stmt::Block(stmts));
        }
        self.eat_semi();
        Ok(Stmt::VarDecl { pattern, init })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, Box<PlaygroundDiagnostic>> {
        if self.eat(&TokKind::LBrace) {
            let mut props = Vec::new();
            while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
                let key = match self.peek_kind().clone() {
                    TokKind::Ident(s) | TokKind::String(s) => {
                        self.advance();
                        s
                    }
                    _ => break,
                };
                let pat = if self.eat(&TokKind::Colon) {
                    self.parse_pattern()?
                } else {
                    Pattern::Ident(key.clone())
                };
                let default = if self.eat(&TokKind::Eq) {
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                props.push((key, pat, default));
                self.eat(&TokKind::Comma);
            }
            self.expect(&TokKind::RBrace, "'}'")?;
            Ok(Pattern::Object(props))
        } else if self.eat(&TokKind::LBracket) {
            let mut elems = Vec::new();
            while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBracket) {
                let pat = self.parse_pattern()?;
                let default = if self.eat(&TokKind::Eq) {
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                elems.push((pat, default));
                self.eat(&TokKind::Comma);
            }
            self.expect(&TokKind::RBracket, "']'")?;
            Ok(Pattern::Array(elems))
        } else {
            Ok(Pattern::Ident(self.expect_ident()?))
        }
    }

    fn parse_function_decl(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.expect_ident()?; // 'function'
        let name = if matches!(self.peek_kind(), TokKind::Ident(_)) {
            self.expect_ident()?
        } else {
            String::new()
        };
        self.skip_ts_generics();
        let params = self.parse_param_list()?;
        if self.eat(&TokKind::Colon) {
            self.skip_ts_type();
        }
        let body = self.parse_block()?;
        Ok(Stmt::FunctionDecl { name, params, body })
    }

    fn parse_class_decl(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.advance(); // 'class'
        let name = if matches!(self.peek_kind(), TokKind::Ident(_))
            && !self.check_kw("extends")
            && !self.check_kw("implements")
        {
            self.expect_ident()?
        } else {
            "Service".to_owned()
        };
        self.skip_ts_generics();
        if self.eat_kw("extends") {
            // Consume base class expression like `cds.ApplicationService`
            let _ = self.expect_ident();
            while self.eat(&TokKind::Dot) {
                let _ = self.expect_ident();
            }
            self.skip_ts_generics();
        }
        if self.eat_kw("implements") {
            while !self.is_eof() && !matches!(self.peek_kind(), TokKind::LBrace) {
                self.skip_ts_type();
                if !self.eat(&TokKind::Comma) {
                    break;
                }
            }
        }
        self.expect(&TokKind::LBrace, "'{'")?;
        let mut methods = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
            if self.eat(&TokKind::Semi) {
                continue;
            }
            // Skip TS/JS method & field modifiers
            while self.eat_kw("async")
                || self.eat_kw("static")
                || self.eat_kw("public")
                || self.eat_kw("private")
                || self.eat_kw("protected")
                || self.eat_kw("readonly")
                || self.eat_kw("override")
            {}
            if matches!(self.peek_kind(), TokKind::RBrace) {
                break;
            }
            let mname = self.expect_ident()?;
            self.skip_ts_generics();
            if matches!(self.peek_kind(), TokKind::LParen) {
                let params = self.parse_param_list()?;
                if self.eat(&TokKind::Colon) {
                    self.skip_ts_type();
                }
                let body = self.parse_block()?;
                methods.push((mname, params, body));
            } else {
                // Class field declaration (e.g. `private client?: any = null;`)
                self.eat(&TokKind::Question);
                self.eat(&TokKind::Bang);
                if self.eat(&TokKind::Colon) {
                    self.skip_ts_type();
                }
                if self.eat(&TokKind::Eq) {
                    let _ = self.parse_assignment()?;
                }
                self.eat_semi();
            }
        }
        self.expect(&TokKind::RBrace, "'}'")?;
        Ok(Stmt::ClassDecl { name, methods })
    }

    fn parse_param_list(&mut self) -> Result<Vec<Param>, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RParen) {
            while self.eat_kw("public")
                || self.eat_kw("private")
                || self.eat_kw("protected")
                || self.eat_kw("readonly")
            {}
            let rest = self.eat(&TokKind::Spread);
            let pattern = self.parse_pattern()?;
            // Optional TS parameter `?` and type annotation `: Type`
            self.eat(&TokKind::Question);
            if self.eat(&TokKind::Colon) {
                self.skip_ts_type();
            }
            let default = if self.eat(&TokKind::Eq) {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            params.push(Param {
                pattern,
                default,
                rest,
            });
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }
        self.expect(&TokKind::RParen, "')'")?;
        Ok(params)
    }

    fn parse_if(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LParen, "'('")?;
        let cond = self.parse_expr()?;
        self.expect(&TokKind::RParen, "')'")?;
        let then_branch = Box::new(self.parse_stmt()?);
        let else_branch = if self.eat_kw("else") {
            Some(Box::new(self.parse_stmt()?))
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then_branch,
            else_branch,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LParen, "'('")?;
        let cond = self.parse_expr()?;
        self.expect(&TokKind::RParen, "')'")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::While { cond, body })
    }

    fn parse_for(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LParen, "'('")?;
        // Try `for (const/let/var <pat> of/in <expr>)`
        let saved = self.pos;
        let has_decl = self.eat_kw("const") || self.eat_kw("let") || self.eat_kw("var");
        if let Ok(pat) = self.parse_pattern()
            && (self.check_kw("of") || self.check_kw("in"))
        {
            let is_in = self.eat_kw("in");
            if !is_in {
                self.eat_kw("of");
            }
            let iter = self.parse_expr()?;
            self.expect(&TokKind::RParen, "')'")?;
            let body = Box::new(self.parse_stmt()?);
            return Ok(Stmt::ForOf {
                binding: pat,
                iter,
                body,
                is_in,
            });
        }
        // Fallback: C-style `for (init; cond; update) body`
        let _ = has_decl;
        self.pos = saved;
        let init = if self.eat(&TokKind::Semi) {
            None
        } else if self.check_kw("const") || self.check_kw("let") || self.check_kw("var") {
            Some(Box::new(self.parse_var_decl()?))
        } else {
            let e = self.parse_expr()?;
            self.eat_semi();
            Some(Box::new(Stmt::Expr(e)))
        };
        let cond = if matches!(self.peek_kind(), TokKind::Semi) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&TokKind::Semi, "';'")?;
        let update = if matches!(self.peek_kind(), TokKind::RParen) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&TokKind::RParen, "')'")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::For {
            init,
            cond,
            update,
            body,
        })
    }

    fn parse_switch(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LParen, "'('")?;
        let discriminant = self.parse_expr()?;
        self.expect(&TokKind::RParen, "')'")?;
        self.expect(&TokKind::LBrace, "'{'")?;
        let mut cases = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
            let test = if self.eat_kw("case") {
                let e = self.parse_expr()?;
                self.expect(&TokKind::Colon, "':'")?;
                Some(e)
            } else if self.eat_kw("default") {
                self.expect(&TokKind::Colon, "':'")?;
                None
            } else {
                break;
            };
            let mut stmts = Vec::new();
            while !self.is_eof()
                && !matches!(self.peek_kind(), TokKind::RBrace)
                && !self.check_kw("case")
                && !self.check_kw("default")
            {
                stmts.push(self.parse_stmt()?);
            }
            cases.push((test, stmts));
        }
        self.expect(&TokKind::RBrace, "'}'")?;
        Ok(Stmt::Switch {
            discriminant,
            cases,
        })
    }

    fn parse_try(&mut self) -> Result<Stmt, Box<PlaygroundDiagnostic>> {
        let try_block = self.parse_block()?;
        let (catch_param, catch_block) = if self.eat_kw("catch") {
            let param = if self.eat(&TokKind::LParen) {
                let id = self.expect_ident()?;
                self.expect(&TokKind::RParen, "')'")?;
                Some(id)
            } else {
                None
            };
            (param, Some(self.parse_block()?))
        } else {
            (None, None)
        };
        let finally_block = if self.eat_kw("finally") {
            Some(self.parse_block()?)
        } else {
            None
        };
        Ok(Stmt::Try {
            try_block,
            catch_param,
            catch_block,
            finally_block,
        })
    }

    fn parse_expr(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        self.parse_assignment()
    }

    fn parse_assignment(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        // Check arrow function first: `async (p) => ...`, `async x => ...`, `(p) => ...`, `x => ...`
        if let Some(arrow) = self.try_parse_arrow_fn()? {
            return Ok(arrow);
        }

        let left = self.parse_ternary()?;
        let op = match self.peek_kind() {
            TokKind::Eq => Some(AssignOp::Assign),
            TokKind::PlusEq => Some(AssignOp::AddAssign),
            TokKind::MinusEq => Some(AssignOp::SubAssign),
            TokKind::StarEq => Some(AssignOp::MulAssign),
            TokKind::StarStarEq => Some(AssignOp::PowAssign),
            TokKind::SlashEq => Some(AssignOp::DivAssign),
            _ => None,
        };
        if let Some(aop) = op {
            self.advance();
            let right = self.parse_assignment()?;
            return Ok(Expr::Assign(aop, Box::new(left), Box::new(right)));
        }
        Ok(left)
    }

    fn try_parse_arrow_fn(&mut self) -> Result<Option<Expr>, Box<PlaygroundDiagnostic>> {
        let saved = self.pos;
        let _is_async = self.eat_kw("async");
        self.skip_ts_generics();

        // Single-ident arrow: `x => ...`
        if let TokKind::Ident(name) = self.peek_kind().clone()
            && matches!(self.peek_n_kind(1), Some(TokKind::Arrow))
        {
            self.advance(); // ident
            self.advance(); // =>
            let body = self.parse_arrow_body()?;
            return Ok(Some(Expr::Function {
                name: None,
                params: vec![Param {
                    pattern: Pattern::Ident(name),
                    default: None,
                    rest: false,
                }],
                body,
            }));
        }

        // Parenthesized params arrow: `(a, b) => ...` or `(a: string): number => ...`
        if matches!(self.peek_kind(), TokKind::LParen)
            && let Ok(params) = self.parse_param_list()
        {
            if self.eat(&TokKind::Colon) {
                self.skip_ts_type();
            }
            if self.eat(&TokKind::Arrow) {
                let body = self.parse_arrow_body()?;
                return Ok(Some(Expr::Function {
                    name: None,
                    params,
                    body,
                }));
            }
        }

        self.pos = saved;
        Ok(None)
    }

    fn parse_arrow_body(&mut self) -> Result<Vec<Stmt>, Box<PlaygroundDiagnostic>> {
        if matches!(self.peek_kind(), TokKind::LBrace) {
            self.parse_block()
        } else {
            let expr = self.parse_assignment()?;
            Ok(vec![Stmt::Return(Some(expr))])
        }
    }

    fn parse_ternary(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let cond = self.parse_nullish()?;
        if self.eat(&TokKind::Question) {
            let then_e = self.parse_assignment()?;
            self.expect(&TokKind::Colon, "':'")?;
            let else_e = self.parse_assignment()?;
            return Ok(Expr::Ternary(
                Box::new(cond),
                Box::new(then_e),
                Box::new(else_e),
            ));
        }
        Ok(cond)
    }

    fn parse_nullish(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_or()?;
        while self.eat(&TokKind::Nullish) {
            let right = self.parse_or()?;
            left = Expr::Binary(BinOp::Nullish, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_and()?;
        while self.eat(&TokKind::OrOr) {
            let right = self.parse_and()?;
            left = Expr::Binary(BinOp::Or, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_equality()?;
        while self.eat(&TokKind::AndAnd) {
            let right = self.parse_equality()?;
            left = Expr::Binary(BinOp::And, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_relational()?;
        loop {
            let op = match self.peek_kind() {
                TokKind::EqEqEq => Some(BinOp::StrictEq),
                TokKind::BangEqEq => Some(BinOp::StrictNe),
                TokKind::EqEq => Some(BinOp::Eq),
                TokKind::BangEq => Some(BinOp::Ne),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_relational()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_relational(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek_kind() {
                TokKind::Lt => Some(BinOp::Lt),
                TokKind::Le => Some(BinOp::Le),
                TokKind::Gt => Some(BinOp::Gt),
                TokKind::Ge => Some(BinOp::Ge),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_additive()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek_kind() {
                TokKind::Plus => Some(BinOp::Add),
                TokKind::Minus => Some(BinOp::Sub),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_multiplicative()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut left = self.parse_exponentiation()?;
        loop {
            let op = match self.peek_kind() {
                TokKind::Star => Some(BinOp::Mul),
                TokKind::Slash => Some(BinOp::Div),
                TokKind::Percent => Some(BinOp::Mod),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_exponentiation()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_exponentiation(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let base = self.parse_unary()?;
        if self.eat(&TokKind::StarStar) {
            // Right-associative: `2 ** 3 ** 2 === 2 ** (3 ** 2)`
            let exp = self.parse_exponentiation()?;
            return Ok(Expr::Binary(BinOp::Pow, Box::new(base), Box::new(exp)));
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        if self.eat_kw("await") {
            return Ok(Expr::Await(Box::new(self.parse_unary()?)));
        }
        if self.eat_kw("typeof") {
            return Ok(Expr::Unary(UnaryOp::Typeof, Box::new(self.parse_unary()?)));
        }
        if self.eat(&TokKind::Bang) {
            return Ok(Expr::Unary(UnaryOp::Not, Box::new(self.parse_unary()?)));
        }
        if self.eat(&TokKind::Minus) {
            return Ok(Expr::Unary(UnaryOp::Neg, Box::new(self.parse_unary()?)));
        }
        if self.eat(&TokKind::Plus) {
            return Ok(Expr::Unary(UnaryOp::Pos, Box::new(self.parse_unary()?)));
        }
        if self.eat(&TokKind::PlusPlus) {
            return Ok(Expr::Update {
                target: Box::new(self.parse_unary()?),
                increment: true,
                prefix: true,
            });
        }
        if self.eat(&TokKind::MinusMinus) {
            return Ok(Expr::Update {
                target: Box::new(self.parse_unary()?),
                increment: false,
                prefix: true,
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(&TokKind::Dot) {
                let prop = self.expect_ident()?;
                expr = Expr::Member {
                    object: Box::new(expr),
                    property: prop,
                    optional: false,
                };
            } else if self.eat(&TokKind::OptChain) {
                if self.eat(&TokKind::LBracket) {
                    let idx = self.parse_expr()?;
                    self.expect(&TokKind::RBracket, "']'")?;
                    expr = Expr::Index {
                        object: Box::new(expr),
                        index: Box::new(idx),
                        optional: true,
                    };
                } else if matches!(self.peek_kind(), TokKind::LParen) {
                    let args = self.parse_call_args()?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: true,
                    };
                } else {
                    let prop = self.expect_ident()?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: prop,
                        optional: true,
                    };
                }
            } else if self.eat(&TokKind::LBracket) {
                let idx = self.parse_expr()?;
                self.expect(&TokKind::RBracket, "']'")?;
                expr = Expr::Index {
                    object: Box::new(expr),
                    index: Box::new(idx),
                    optional: false,
                };
            } else if matches!(self.peek_kind(), TokKind::LParen) {
                let args = self.parse_call_args()?;
                expr = Expr::Call {
                    callee: Box::new(expr),
                    args,
                    optional: false,
                };
            } else if !self.peek().had_newline_before
                && matches!(self.peek_kind(), TokKind::Template(_))
            {
                let TokKind::Template(chunks) = self.advance().kind else {
                    unreachable!()
                };
                let (quasis, exprs) = self.split_template_chunks(chunks)?;
                expr = Expr::TaggedTemplate {
                    tag: Box::new(expr),
                    quasis,
                    exprs,
                };
            } else if matches!(self.peek_kind(), TokKind::Lt) && self.try_skip_ts_call_generics() {
                let args = self.parse_call_args()?;
                expr = Expr::Call {
                    callee: Box::new(expr),
                    args,
                    optional: false,
                };
            } else if !self.peek().had_newline_before
                && (self.eat_kw("as") || self.eat_kw("satisfies"))
            {
                // TypeScript `expr as Type` / `expr satisfies Type` assertion
                self.skip_ts_type();
            } else if !self.peek().had_newline_before
                && matches!(self.peek_kind(), TokKind::Bang)
                && matches!(
                    self.peek_n_kind(1),
                    Some(
                        TokKind::Dot
                            | TokKind::OptChain
                            | TokKind::LBracket
                            | TokKind::LParen
                            | TokKind::Semi
                            | TokKind::Comma
                            | TokKind::RParen
                            | TokKind::RBracket
                            | TokKind::RBrace
                    )
                )
            {
                // TypeScript non-null postfix assertion `expr!.prop`
                self.advance();
            } else if !self.peek().had_newline_before && self.eat(&TokKind::PlusPlus) {
                expr = Expr::Update {
                    target: Box::new(expr),
                    increment: true,
                    prefix: false,
                };
            } else if !self.peek().had_newline_before && self.eat(&TokKind::MinusMinus) {
                expr = Expr::Update {
                    target: Box::new(expr),
                    increment: false,
                    prefix: false,
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<ArrayElem>, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LParen, "'('")?;
        let mut args = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RParen) {
            if self.eat(&TokKind::Spread) {
                args.push(ArrayElem::Spread(self.parse_assignment()?));
            } else {
                args.push(ArrayElem::Expr(self.parse_assignment()?));
            }
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }
        self.expect(&TokKind::RParen, "')'")?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        if self.check_kw("async")
            && matches!(self.peek_n_kind(1), Some(TokKind::Ident(s)) if s == "function")
        {
            self.advance();
            return self.parse_fn_expr();
        }
        if self.check_kw("function") {
            return self.parse_fn_expr();
        }
        if self.eat_kw("new") {
            let mut callee = self.parse_primary()?;
            while self.eat(&TokKind::Dot) {
                let prop = self.expect_ident()?;
                callee = Expr::Member {
                    object: Box::new(callee),
                    property: prop,
                    optional: false,
                };
            }
            if matches!(self.peek_kind(), TokKind::Lt) {
                let _ = self.try_skip_ts_call_generics();
            }
            let args = if matches!(self.peek_kind(), TokKind::LParen) {
                self.parse_call_args()?
            } else {
                Vec::new()
            };
            return Ok(Expr::New {
                callee: Box::new(callee),
                args,
            });
        }

        // Handle `import.meta` (e.g. `import.meta.dirname`, `import.meta.url`)
        if self.check_kw("import")
            && matches!(self.peek_n_kind(1), Some(TokKind::Dot))
            && matches!(self.peek_n_kind(2), Some(TokKind::Ident(s)) if s == "meta")
        {
            self.advance(); // import
            self.advance(); // .
            self.advance(); // meta
            let dir = self
                .file_name
                .rsplit_once('/')
                .map(|(d, _)| d.to_owned())
                .unwrap_or_else(|| ".".to_owned());
            return Ok(Expr::Object(vec![
                ObjEntry::Prop("dirname".into(), Expr::String(dir)),
                ObjEntry::Prop(
                    "url".into(),
                    Expr::String(format!("file:///{}", self.file_name)),
                ),
            ]));
        }

        let tok = self.peek().clone();
        match tok.kind {
            TokKind::Number(n) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            TokKind::String(s) => {
                self.advance();
                Ok(Expr::String(s))
            }
            TokKind::Template(chunks) => {
                self.advance();
                let mut parts = Vec::new();
                for ch in chunks {
                    match ch {
                        RawTemplateChunk::Lit(l) => parts.push(TemplatePart::Literal(l)),
                        RawTemplateChunk::ExprSrc(src) => {
                            let mut sub = JsParser {
                                file_name: self.file_name.clone(),
                                tokens: JsLexer::new(&src).tokenize(),
                                pos: 0,
                            };
                            parts.push(TemplatePart::Expr(sub.parse_expr()?));
                        }
                    }
                }
                Ok(Expr::Template(parts))
            }
            TokKind::Ident(s) => {
                self.advance();
                match s.as_str() {
                    "true" => Ok(Expr::Bool(true)),
                    "false" => Ok(Expr::Bool(false)),
                    "null" => Ok(Expr::Null),
                    "undefined" => Ok(Expr::Undefined),
                    "this" => Ok(Expr::This),
                    "super" => Ok(Expr::Super),
                    _ => Ok(Expr::Ident(s)),
                }
            }
            TokKind::LParen => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(&TokKind::RParen, "')'")?;
                Ok(e)
            }
            TokKind::LBracket => {
                self.advance();
                let mut elems = Vec::new();
                while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBracket) {
                    if self.eat(&TokKind::Spread) {
                        elems.push(ArrayElem::Spread(self.parse_assignment()?));
                    } else {
                        elems.push(ArrayElem::Expr(self.parse_assignment()?));
                    }
                    if !self.eat(&TokKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokKind::RBracket, "']'")?;
                Ok(Expr::Array(elems))
            }
            TokKind::LBrace => self.parse_object_literal(),
            _ => Err(self.error(
                tok.line,
                tok.col,
                format!("Unexpected token in CAP JS expression: {:?}", tok.kind),
            )),
        }
    }

    fn parse_fn_expr(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        self.advance(); // 'function'
        let name = if matches!(self.peek_kind(), TokKind::Ident(_)) {
            Some(self.expect_ident()?)
        } else {
            None
        };
        self.skip_ts_generics();
        let params = self.parse_param_list()?;
        if self.eat(&TokKind::Colon) {
            self.skip_ts_type();
        }
        let body = self.parse_block()?;
        Ok(Expr::Function { name, params, body })
    }

    fn split_template_chunks(
        &self,
        chunks: Vec<RawTemplateChunk>,
    ) -> Result<(Vec<String>, Vec<Expr>), Box<PlaygroundDiagnostic>> {
        let mut quasis = Vec::new();
        let mut exprs = Vec::new();
        let mut cur = String::new();
        for ch in chunks {
            match ch {
                RawTemplateChunk::Lit(l) => cur.push_str(&l),
                RawTemplateChunk::ExprSrc(src) => {
                    quasis.push(std::mem::take(&mut cur));
                    let mut sub = JsParser {
                        file_name: self.file_name.clone(),
                        tokens: JsLexer::new(&src).tokenize(),
                        pos: 0,
                    };
                    exprs.push(sub.parse_expr()?);
                }
            }
        }
        quasis.push(cur);
        Ok((quasis, exprs))
    }

    // -----------------------------------------------------------------------
    // TypeScript Type-Annotation Stripping Helpers
    // -----------------------------------------------------------------------

    fn skip_balanced(&mut self, open: &TokKind, close: &TokKind) {
        if !self.eat(open) {
            return;
        }
        let mut depth = 1usize;
        while !self.is_eof() && depth > 0 {
            if self.peek_kind() == open {
                depth += 1;
            } else if self.peek_kind() == close {
                depth -= 1;
            }
            self.advance();
        }
    }

    fn skip_ts_generics(&mut self) {
        if !matches!(self.peek_kind(), TokKind::Lt) {
            return;
        }
        self.advance(); // '<'
        let mut depth = 1usize;
        while !self.is_eof() && depth > 0 {
            match self.peek_kind() {
                TokKind::Lt => {
                    depth += 1;
                    self.advance();
                }
                TokKind::Gt => {
                    depth -= 1;
                    self.advance();
                }
                TokKind::LBrace => self.skip_balanced(&TokKind::LBrace, &TokKind::RBrace),
                TokKind::LParen => self.skip_balanced(&TokKind::LParen, &TokKind::RParen),
                TokKind::LBracket => self.skip_balanced(&TokKind::LBracket, &TokKind::RBracket),
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn try_skip_ts_call_generics(&mut self) -> bool {
        if !matches!(self.peek_kind(), TokKind::Lt) {
            return false;
        }
        let saved = self.pos;
        self.advance(); // '<'
        let mut depth = 1usize;
        while !self.is_eof() && depth > 0 {
            match self.peek_kind() {
                TokKind::Lt => {
                    depth += 1;
                    self.advance();
                }
                TokKind::Gt => {
                    depth -= 1;
                    self.advance();
                }
                TokKind::Semi | TokKind::Eof => {
                    self.pos = saved;
                    return false;
                }
                TokKind::LBrace => self.skip_balanced(&TokKind::LBrace, &TokKind::RBrace),
                TokKind::LParen => self.skip_balanced(&TokKind::LParen, &TokKind::RParen),
                TokKind::LBracket => self.skip_balanced(&TokKind::LBracket, &TokKind::RBracket),
                _ => {
                    self.advance();
                }
            }
        }
        if depth == 0 && matches!(self.peek_kind(), TokKind::LParen) {
            true
        } else {
            self.pos = saved;
            false
        }
    }

    fn skip_ts_interface(&mut self) {
        self.advance(); // 'interface'
        if matches!(self.peek_kind(), TokKind::Ident(_)) {
            self.advance();
        }
        self.skip_ts_generics();
        if self.eat_kw("extends") {
            while !self.is_eof() && !matches!(self.peek_kind(), TokKind::LBrace) {
                self.skip_ts_type();
                if !self.eat(&TokKind::Comma) {
                    break;
                }
            }
        }
        self.skip_balanced(&TokKind::LBrace, &TokKind::RBrace);
        self.eat_semi();
    }

    fn skip_ts_type_alias(&mut self) {
        self.advance(); // 'type'
        if matches!(self.peek_kind(), TokKind::Ident(_)) {
            self.advance();
        }
        self.skip_ts_generics();
        if self.eat(&TokKind::Eq) {
            self.skip_ts_type();
        }
        self.eat_semi();
    }

    fn skip_ts_type(&mut self) {
        self.skip_ts_type_atom();
        while self.eat(&TokKind::Pipe) || self.eat(&TokKind::Amp) {
            self.skip_ts_type_atom();
        }
    }

    fn skip_ts_type_atom(&mut self) {
        // Optional leading union/intersection pipe or modifiers
        self.eat(&TokKind::Pipe);
        self.eat(&TokKind::Amp);
        while self.eat_kw("readonly") || self.eat_kw("keyof") || self.eat_kw("typeof") {}

        match self.peek_kind() {
            TokKind::LBrace => self.skip_balanced(&TokKind::LBrace, &TokKind::RBrace),
            TokKind::LBracket => self.skip_balanced(&TokKind::LBracket, &TokKind::RBracket),
            TokKind::LParen => {
                self.skip_balanced(&TokKind::LParen, &TokKind::RParen);
                if self.eat(&TokKind::Arrow) {
                    self.skip_ts_type();
                }
            }
            TokKind::String(_) | TokKind::Number(_) => {
                self.advance();
            }
            TokKind::Minus => {
                self.advance();
                if matches!(self.peek_kind(), TokKind::Number(_)) {
                    self.advance();
                }
            }
            TokKind::Ident(_) => {
                self.advance();
                while self.eat(&TokKind::Dot) {
                    if matches!(self.peek_kind(), TokKind::Ident(_)) {
                        self.advance();
                    }
                }
                self.skip_ts_generics();
            }
            _ => {}
        }

        // Array suffixes `T[]` or indexed access `T['key']`
        while matches!(self.peek_kind(), TokKind::LBracket) {
            self.skip_balanced(&TokKind::LBracket, &TokKind::RBracket);
        }
    }

    fn parse_object_literal(&mut self) -> Result<Expr, Box<PlaygroundDiagnostic>> {
        self.expect(&TokKind::LBrace, "'{'")?;
        let mut entries = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokKind::RBrace) {
            if self.eat(&TokKind::Spread) {
                entries.push(ObjEntry::Spread(self.parse_assignment()?));
            } else if self.eat(&TokKind::LBracket) {
                let k = self.parse_expr()?;
                self.expect(&TokKind::RBracket, "']'")?;
                self.expect(&TokKind::Colon, "':'")?;
                let v = self.parse_assignment()?;
                entries.push(ObjEntry::Computed(k, v));
            } else {
                // Support `{ async foo(a: string): Promise<void> { ... } }`
                if self.check_kw("async") && matches!(self.peek_n_kind(1), Some(TokKind::Ident(_)))
                {
                    self.advance();
                }
                let key = match self.peek_kind().clone() {
                    TokKind::Ident(s) | TokKind::String(s) => {
                        self.advance();
                        s
                    }
                    TokKind::Number(n) => {
                        self.advance();
                        format_js_number(n)
                    }
                    _ => break,
                };
                if self.eat(&TokKind::Colon) {
                    let val = self.parse_assignment()?;
                    entries.push(ObjEntry::Prop(key, val));
                } else if matches!(self.peek_kind(), TokKind::LParen | TokKind::Lt) {
                    self.skip_ts_generics();
                    let params = self.parse_param_list()?;
                    if self.eat(&TokKind::Colon) {
                        self.skip_ts_type();
                    }
                    let body = self.parse_block()?;
                    entries.push(ObjEntry::Prop(
                        key,
                        Expr::Function {
                            name: None,
                            params,
                            body,
                        },
                    ));
                } else {
                    entries.push(ObjEntry::Prop(key.clone(), Expr::Ident(key)));
                }
            }
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }
        self.expect(&TokKind::RBrace, "'}'")?;
        Ok(Expr::Object(entries))
    }
}

// ---------------------------------------------------------------------------
// Runtime values & Environment
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerPhase {
    Before,
    On,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CqlKind {
    Select,
    Insert,
    Update,
    Delete,
}

#[derive(Debug, Clone)]
struct CqlBuilder {
    kind: CqlKind,
    entity: Option<String>,
    one: bool,
    filter: Option<FilterExpr>,
    columns: Vec<String>,
    order_by: Vec<OrderBy>,
    limit: Option<usize>,
    offset: Option<usize>,
    entries: Vec<BTreeMap<String, Value>>,
    patch: BTreeMap<String, UpdateOp>,
}

impl CqlBuilder {
    fn new(kind: CqlKind) -> Self {
        Self {
            kind,
            entity: None,
            one: false,
            filter: None,
            columns: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None,
            entries: Vec::new(),
            patch: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
struct JsClosure {
    params: Vec<Param>,
    body: Vec<Stmt>,
    env: Rc<RefCell<Env>>,
}

#[derive(Debug, Clone)]
enum NativeFn {
    Require,
    CdsServiceImpl,
    CdsConnectTo,
    CdsRun,
    CdsLog,
    CdsTest,
    CdsTestHttp(&'static str),
    SrvRegister(HandlerPhase),
    SrvEmit,
    MessagingOn,
    MessagingEmit,
    SuperInit,
    ReqError,
    ReqReject,
    ReqInfo,
    ReqWarn,
    ReqReply,
    UserIs,
    Console(ConsoleLevel),
    CqlStart(CqlKind),
    CqlMethod,
    CqlColumnProxy,
    RemoteMethod,
    // SAP AI SDK & Cloud SDK & Agentic JS Shims
    OrchestrationClientCtor,
    OrchestrationChatCompletion,
    OrchestrationBuildDpiMasking,
    OrchestrationBuildContentFilter,
    OrchestrationRespMethod(&'static str),
    AzureChatClientCtor,
    AzureChatInvoke,
    AzureEmbeddingClientCtor,
    AzureEmbedQuery,
    AzureEmbedDocuments,
    CloudSdkExecuteHttp,
    StateGraphCtor,
    StateGraphMethod(&'static str),
    StateGraphCompiledInvoke,
    LiteLlmCompletion,
    LiteLlmEmbedding,
    RptClientCtor,
    RptPredict,
    TextSplitterCtor,
    TextSplitterMethod(&'static str),
    TextLoaderCtor,
    TextLoaderLoad,
    PathFn(&'static str),
    DotenvConfig,
    NoOpFn,
    ProcessCwd,
    // Test runner & assertions
    TestDescribe,
    TestIt,
    TestHook(&'static str),
    ExpectStart,
    AssertFn(&'static str),
    // JS standard builtins
    JsonStringify,
    JsonParse,
    ObjectKeys,
    ObjectValues,
    ObjectEntries,
    ObjectAssign,
    ObjectFromEntries,
    ArrayIsArray,
    MathFn(&'static str),
    GlobalNumber,
    GlobalString,
    GlobalBoolean,
    GlobalParseInt,
    GlobalParseFloat,
    GlobalIsNaN,
    GlobalIsFinite,
    GlobalError,
    DateNow,
    DateIso,
}

#[derive(Clone)]
struct ExpectState {
    actual: Box<JsValue>,
    negated: bool,
    deep: bool,
}

#[derive(Clone)]
enum JsValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Rc<RefCell<Vec<JsValue>>>),
    Object(Rc<RefCell<BTreeMap<String, JsValue>>>),
    Closure(JsClosure),
    Class {
        methods: BTreeMap<String, JsClosure>,
    },
    Native(NativeFn),
    Cql(Rc<RefCell<CqlBuilder>>),
    RemoteService(String),
    Expect(ExpectState),
}

struct Env {
    vars: BTreeMap<String, JsValue>,
    parent: Option<Rc<RefCell<Env>>>,
}

impl Env {
    fn new(parent: Option<Rc<RefCell<Env>>>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            vars: BTreeMap::new(),
            parent,
        }))
    }

    fn define(env: &Rc<RefCell<Env>>, name: String, val: JsValue) {
        env.borrow_mut().vars.insert(name, val);
    }

    fn get(env: &Rc<RefCell<Env>>, name: &str) -> Option<JsValue> {
        let borrow = env.borrow();
        if let Some(v) = borrow.vars.get(name) {
            return Some(v.clone());
        }
        if let Some(parent) = &borrow.parent {
            return Self::get(parent, name);
        }
        None
    }

    fn set(env: &Rc<RefCell<Env>>, name: &str, val: JsValue) {
        let has_here = env.borrow().vars.contains_key(name);
        if has_here {
            env.borrow_mut().vars.insert(name.to_owned(), val);
            return;
        }
        let parent = env.borrow().parent.clone();
        if let Some(p) = parent {
            Self::set(&p, name, val);
        } else {
            env.borrow_mut().vars.insert(name.to_owned(), val);
        }
    }
}

enum ControlFlow {
    Normal,
    Return(JsValue),
    Break,
    Continue,
    Throw(JsValue),
}

#[derive(Clone)]
struct RegisteredHandler {
    phase: HandlerPhase,
    events: Vec<String>,
    entities: Vec<String>,
    handler: JsValue,
}

#[derive(Default)]
struct ReqRuntimeState {
    rejected: Option<(u16, String, String)>,
    reply: Option<JsValue>,
}

// ---------------------------------------------------------------------------
// Public Handler Execution Entry Point
// ---------------------------------------------------------------------------

pub struct JsRequestInput {
    pub event: String,
    pub entity: Option<String>,
    pub data: Value,
    pub params: Vec<Value>,
    pub headers: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct TestCaseOutcome {
    pub suite: String,
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

pub struct CapJsSession<'a, 'm> {
    service_name: String,
    db: &'a mut CapDatabase,
    model: &'a CdsModel,
    fuel: &'a mut FuelMeter,
    console: &'a mut ConsoleBuffer,
    ctx: &'a RuntimeContext,
    mesh: Option<&'a mut (dyn VirtualMeshHandler + 'm)>,
    js_bindings: Option<&'a BTreeMap<String, Vec<JsProgram>>>,
    global_env: Rc<RefCell<Env>>,
    service_obj: JsValue,
    handlers: Vec<RegisteredHandler>,
    messaging_handlers: Vec<(String, JsValue)>,
    emitted_events: Vec<CloudEvent>,
    next_event_seq: u64,
    messaging_only_mode: bool,
    req_state: Rc<RefCell<ReqRuntimeState>>,
    call_depth: usize,
    // Multi-file workspace module resolution state
    current_file_stack: Vec<String>,
    module_cache: BTreeMap<String, JsValue>,
    loading_modules: std::collections::BTreeSet<String>,
    current_exports: Option<Rc<RefCell<BTreeMap<String, JsValue>>>>,
    collected_cql_cols: Vec<String>,
    // Test runner state
    suite_stack: Vec<String>,
    test_results: Vec<TestCaseOutcome>,
    before_each_hooks: Vec<JsValue>,
    after_each_hooks: Vec<JsValue>,
}

impl<'a, 'm> CapJsSession<'a, 'm> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        service_name: &str,
        programs: &[&JsProgram],
        db: &'a mut CapDatabase,
        model: &'a CdsModel,
        fuel: &'a mut FuelMeter,
        console: &'a mut ConsoleBuffer,
        ctx: &'a RuntimeContext,
        mesh: Option<&'a mut (dyn VirtualMeshHandler + 'm)>,
    ) -> Result<Self, JsError> {
        Self::new_with_bindings(
            service_name,
            programs,
            None,
            db,
            model,
            fuel,
            console,
            ctx,
            mesh,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_bindings(
        service_name: &str,
        programs: &[&JsProgram],
        js_bindings: Option<&'a BTreeMap<String, Vec<JsProgram>>>,
        db: &'a mut CapDatabase,
        model: &'a CdsModel,
        fuel: &'a mut FuelMeter,
        console: &'a mut ConsoleBuffer,
        ctx: &'a RuntimeContext,
        mesh: Option<&'a mut (dyn VirtualMeshHandler + 'm)>,
    ) -> Result<Self, JsError> {
        let global_env = Env::new(None);
        let service_obj = build_service_object(service_name, model);

        let mut session = Self {
            service_name: service_name.to_owned(),
            db,
            model,
            fuel,
            console,
            ctx,
            mesh,
            js_bindings,
            global_env: Rc::clone(&global_env),
            service_obj,
            handlers: Vec::new(),
            messaging_handlers: Vec::new(),
            emitted_events: Vec::new(),
            next_event_seq: 1,
            messaging_only_mode: false,
            req_state: Rc::new(RefCell::new(ReqRuntimeState::default())),
            call_depth: 0,
            current_file_stack: Vec::new(),
            module_cache: BTreeMap::new(),
            loading_modules: std::collections::BTreeSet::new(),
            current_exports: None,
            collected_cql_cols: Vec::new(),
            suite_stack: Vec::new(),
            test_results: Vec::new(),
            before_each_hooks: Vec::new(),
            after_each_hooks: Vec::new(),
        };

        session.install_globals();

        let mut loaded_files = std::collections::BTreeSet::new();
        for prog in programs {
            loaded_files.insert(prog.file_name.clone());
            session.load_program(prog)?;
        }

        // Also register intra-workspace `messaging.on(...)` subscribers from sibling services
        if let Some(all_bindings) = js_bindings {
            session.messaging_only_mode = true;
            for (svc_key, progs) in all_bindings {
                if svc_key == "__workspace_modules__" {
                    continue;
                }
                for prog in progs {
                    if !loaded_files.contains(&prog.file_name) {
                        loaded_files.insert(prog.file_name.clone());
                        let _ = session.load_program(prog);
                    }
                }
            }
            session.messaging_only_mode = false;
        }

        Ok(session)
    }

    pub fn take_emitted_events(&mut self) -> Vec<CloudEvent> {
        std::mem::take(&mut self.emitted_events)
    }

    fn install_globals(&mut self) {
        let cds = self.build_cds_object();
        Env::define(&self.global_env, "cds".to_owned(), cds);
        Env::define(
            &self.global_env,
            "require".to_owned(),
            JsValue::Native(NativeFn::Require),
        );
        Env::define(
            &self.global_env,
            "SELECT".to_owned(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Select)),
        );
        Env::define(
            &self.global_env,
            "INSERT".to_owned(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Insert)),
        );
        Env::define(
            &self.global_env,
            "UPDATE".to_owned(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Update)),
        );
        Env::define(
            &self.global_env,
            "DELETE".to_owned(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Delete)),
        );

        // console
        let mut cons = BTreeMap::new();
        cons.insert(
            "log".into(),
            JsValue::Native(NativeFn::Console(ConsoleLevel::Info)),
        );
        cons.insert(
            "info".into(),
            JsValue::Native(NativeFn::Console(ConsoleLevel::Info)),
        );
        cons.insert(
            "warn".into(),
            JsValue::Native(NativeFn::Console(ConsoleLevel::Warn)),
        );
        cons.insert(
            "error".into(),
            JsValue::Native(NativeFn::Console(ConsoleLevel::Error)),
        );
        cons.insert(
            "debug".into(),
            JsValue::Native(NativeFn::Console(ConsoleLevel::Debug)),
        );
        Env::define(
            &self.global_env,
            "console".into(),
            JsValue::Object(Rc::new(RefCell::new(cons))),
        );

        // JSON
        let mut json_obj = BTreeMap::new();
        json_obj.insert("stringify".into(), JsValue::Native(NativeFn::JsonStringify));
        json_obj.insert("parse".into(), JsValue::Native(NativeFn::JsonParse));
        Env::define(
            &self.global_env,
            "JSON".into(),
            JsValue::Object(Rc::new(RefCell::new(json_obj))),
        );

        // Object
        let mut obj_ns = BTreeMap::new();
        obj_ns.insert("keys".into(), JsValue::Native(NativeFn::ObjectKeys));
        obj_ns.insert("values".into(), JsValue::Native(NativeFn::ObjectValues));
        obj_ns.insert("entries".into(), JsValue::Native(NativeFn::ObjectEntries));
        obj_ns.insert("assign".into(), JsValue::Native(NativeFn::ObjectAssign));
        obj_ns.insert(
            "fromEntries".into(),
            JsValue::Native(NativeFn::ObjectFromEntries),
        );
        Env::define(
            &self.global_env,
            "Object".into(),
            JsValue::Object(Rc::new(RefCell::new(obj_ns))),
        );

        // Array
        let mut arr_ns = BTreeMap::new();
        arr_ns.insert("isArray".into(), JsValue::Native(NativeFn::ArrayIsArray));
        Env::define(
            &self.global_env,
            "Array".into(),
            JsValue::Object(Rc::new(RefCell::new(arr_ns))),
        );

        // Math
        let mut math_ns = BTreeMap::new();
        for name in [
            "round", "floor", "ceil", "max", "min", "abs", "trunc", "pow", "sqrt", "sin", "cos",
            "tan", "asin", "acos", "atan", "atan2", "log", "log10", "exp", "sign",
        ] {
            math_ns.insert(name.into(), JsValue::Native(NativeFn::MathFn(name)));
        }
        math_ns.insert("PI".into(), JsValue::Number(std::f64::consts::PI));
        math_ns.insert("E".into(), JsValue::Number(std::f64::consts::E));
        Env::define(
            &self.global_env,
            "Math".into(),
            JsValue::Object(Rc::new(RefCell::new(math_ns))),
        );

        // Node-compatible `__dirname`, `__filename`, `process`
        Env::define(
            &self.global_env,
            "__dirname".into(),
            JsValue::String(".".into()),
        );
        Env::define(
            &self.global_env,
            "__filename".into(),
            JsValue::String("index.js".into()),
        );
        let mut proc_map = BTreeMap::new();
        proc_map.insert(
            "env".into(),
            JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))),
        );
        proc_map.insert("cwd".into(), JsValue::Native(NativeFn::ProcessCwd));
        Env::define(
            &self.global_env,
            "process".into(),
            JsValue::Object(Rc::new(RefCell::new(proc_map))),
        );

        // Date
        let mut date_ns = BTreeMap::new();
        date_ns.insert("now".into(), JsValue::Native(NativeFn::DateNow));
        Env::define(
            &self.global_env,
            "Date".into(),
            JsValue::Object(Rc::new(RefCell::new(date_ns))),
        );

        // Standard globals
        Env::define(
            &self.global_env,
            "Number".into(),
            JsValue::Native(NativeFn::GlobalNumber),
        );
        Env::define(
            &self.global_env,
            "String".into(),
            JsValue::Native(NativeFn::GlobalString),
        );
        Env::define(
            &self.global_env,
            "Boolean".into(),
            JsValue::Native(NativeFn::GlobalBoolean),
        );
        Env::define(
            &self.global_env,
            "parseInt".into(),
            JsValue::Native(NativeFn::GlobalParseInt),
        );
        Env::define(
            &self.global_env,
            "parseFloat".into(),
            JsValue::Native(NativeFn::GlobalParseFloat),
        );
        Env::define(
            &self.global_env,
            "isNaN".into(),
            JsValue::Native(NativeFn::GlobalIsNaN),
        );
        Env::define(
            &self.global_env,
            "isFinite".into(),
            JsValue::Native(NativeFn::GlobalIsFinite),
        );
        Env::define(
            &self.global_env,
            "Error".into(),
            JsValue::Native(NativeFn::GlobalError),
        );
        Env::define(&self.global_env, "NaN".into(), JsValue::Number(f64::NAN));
        Env::define(
            &self.global_env,
            "Infinity".into(),
            JsValue::Number(f64::INFINITY),
        );
    }

    fn build_cds_object(&self) -> JsValue {
        let mut cds_map = BTreeMap::new();

        let mut service_ns = BTreeMap::new();
        service_ns.insert("impl".into(), JsValue::Native(NativeFn::CdsServiceImpl));
        cds_map.insert(
            "service".into(),
            JsValue::Object(Rc::new(RefCell::new(service_ns))),
        );

        let mut connect_ns = BTreeMap::new();
        connect_ns.insert("to".into(), JsValue::Native(NativeFn::CdsConnectTo));
        cds_map.insert(
            "connect".into(),
            JsValue::Object(Rc::new(RefCell::new(connect_ns))),
        );

        let mut ql_ns = BTreeMap::new();
        ql_ns.insert(
            "SELECT".into(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Select)),
        );
        ql_ns.insert(
            "INSERT".into(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Insert)),
        );
        ql_ns.insert(
            "UPDATE".into(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Update)),
        );
        ql_ns.insert(
            "DELETE".into(),
            JsValue::Native(NativeFn::CqlStart(CqlKind::Delete)),
        );
        cds_map.insert("ql".into(), JsValue::Object(Rc::new(RefCell::new(ql_ns))));

        cds_map.insert("run".into(), JsValue::Native(NativeFn::CdsRun));
        cds_map.insert("log".into(), JsValue::Native(NativeFn::CdsLog));
        cds_map.insert("test".into(), JsValue::Native(NativeFn::CdsTest));
        cds_map.insert(
            "ApplicationService".into(),
            JsValue::Class {
                methods: BTreeMap::new(),
            },
        );
        cds_map.insert(
            "entities".into(),
            build_entities_map(&self.service_name, self.model),
        );

        let mut services_map = BTreeMap::new();
        for svc in self.model.services.values() {
            let so = build_service_object(&svc.name, self.model);
            services_map.insert(svc.name.clone(), so.clone());
            if svc.short_name != svc.name {
                services_map.insert(svc.short_name.clone(), so);
            }
        }
        cds_map.insert(
            "services".into(),
            JsValue::Object(Rc::new(RefCell::new(services_map))),
        );

        JsValue::Object(Rc::new(RefCell::new(cds_map)))
    }

    fn load_module(&mut self, mod_name: &str) -> Result<JsValue, JsError> {
        // Resolve relative multi-file workspace imports (`./helper/ai-helper.js`, `../utils/db`)
        if mod_name.starts_with("./") || mod_name.starts_with("../") || mod_name == "." {
            return self.load_workspace_module(mod_name);
        }

        let val = match mod_name {
            "@sap/cds" => self.build_cds_object(),
            m if m.starts_with("@sap/cds/") => self.build_cds_object(),
            "@sap-ai-sdk/orchestration" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "OrchestrationClient".into(),
                    JsValue::Native(NativeFn::OrchestrationClientCtor),
                );
                m.insert(
                    "buildDpiMaskingProvider".into(),
                    JsValue::Native(NativeFn::OrchestrationBuildDpiMasking),
                );
                m.insert(
                    "buildAzureContentSafetyFilter".into(),
                    JsValue::Native(NativeFn::OrchestrationBuildContentFilter),
                );
                m.insert(
                    "buildAzureContentFilter".into(),
                    JsValue::Native(NativeFn::OrchestrationBuildContentFilter),
                );
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "@sap-ai-sdk/langchain" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "AzureOpenAiChatClient".into(),
                    JsValue::Native(NativeFn::AzureChatClientCtor),
                );
                m.insert(
                    "AzureOpenAiEmbeddingClient".into(),
                    JsValue::Native(NativeFn::AzureEmbeddingClientCtor),
                );
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "@sap-ai-sdk/rpt" => {
                let mut m = BTreeMap::new();
                m.insert("RptClient".into(), JsValue::Native(NativeFn::RptClientCtor));
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "@langchain/textsplitters" | "langchain/text_splitter" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "RecursiveCharacterTextSplitter".into(),
                    JsValue::Native(NativeFn::TextSplitterCtor),
                );
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "@langchain/classic/document_loaders/fs/text"
            | "langchain/document_loaders/fs/text"
            | "@langchain/community/document_loaders/fs/text" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "TextLoader".into(),
                    JsValue::Native(NativeFn::TextLoaderCtor),
                );
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "@sap-cloud-sdk/http-client" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "executeHttpRequest".into(),
                    JsValue::Native(NativeFn::CloudSdkExecuteHttp),
                );
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "langgraph" | "@langchain/langgraph" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "StateGraph".into(),
                    JsValue::Native(NativeFn::StateGraphCtor),
                );
                m.insert("END".into(), JsValue::String("__end__".into()));
                m.insert("START".into(), JsValue::String("__start__".into()));
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "litellm" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "completion".into(),
                    JsValue::Native(NativeFn::LiteLlmCompletion),
                );
                m.insert(
                    "embedding".into(),
                    JsValue::Native(NativeFn::LiteLlmEmbedding),
                );
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "path" | "node:path" => build_path_module(),
            "dotenv/config" => JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))),
            "dotenv" => {
                let mut m = BTreeMap::new();
                m.insert("config".into(), JsValue::Native(NativeFn::DotenvConfig));
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "node:test" | "test" => {
                let mut m = BTreeMap::new();
                m.insert("describe".into(), JsValue::Native(NativeFn::TestDescribe));
                m.insert("suite".into(), JsValue::Native(NativeFn::TestDescribe));
                m.insert("it".into(), JsValue::Native(NativeFn::TestIt));
                m.insert("test".into(), JsValue::Native(NativeFn::TestIt));
                m.insert(
                    "before".into(),
                    JsValue::Native(NativeFn::TestHook("before")),
                );
                m.insert("after".into(), JsValue::Native(NativeFn::TestHook("after")));
                m.insert(
                    "beforeEach".into(),
                    JsValue::Native(NativeFn::TestHook("beforeEach")),
                );
                m.insert(
                    "afterEach".into(),
                    JsValue::Native(NativeFn::TestHook("afterEach")),
                );
                m.insert("default".into(), JsValue::Native(NativeFn::TestIt));
                JsValue::Object(Rc::new(RefCell::new(m)))
            }
            "assert" | "node:assert" | "node:assert/strict" => build_assert_object(),
            _ => JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))),
        };
        Ok(val)
    }

    fn load_workspace_module(&mut self, specifier: &str) -> Result<JsValue, JsError> {
        self.fuel.consume(1)?;
        let current_file = self
            .current_file_stack
            .last()
            .map(String::as_str)
            .unwrap_or("");
        let candidates = resolve_relative_candidates(current_file, specifier);

        // First look up matching workspace file in CapDatabase
        let mut matched: Option<(String, String)> = None;
        for cand in &candidates {
            if let Some((path, content)) = self.db.find_workspace_file(cand) {
                matched = Some((path.to_owned(), content.to_owned()));
                break;
            }
        }

        // Also check pre-parsed programs in `js_bindings` if not found in db.workspace_files
        let mut pre_parsed: Option<JsProgram> = None;
        if let Some(bindings) = self.js_bindings {
            for cand in &candidates {
                for progs in bindings.values() {
                    if let Some(p) = progs.iter().find(|p| {
                        let norm = p.file_name.replace('\\', "/");
                        let norm_trimmed = norm.trim_start_matches("./");
                        norm_trimmed.eq_ignore_ascii_case(cand)
                    }) {
                        pre_parsed = Some(p.clone());
                        if matched.is_none() {
                            matched = Some((p.file_name.clone(), String::new()));
                        }
                        break;
                    }
                }
                if pre_parsed.is_some() {
                    break;
                }
            }
        }

        let Some((resolved_path, raw_content)) = matched else {
            return Ok(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
        };

        let cache_key = resolved_path.to_ascii_lowercase();
        if let Some(cached) = self.module_cache.get(&cache_key) {
            return Ok(cached.clone());
        }
        if self.loading_modules.contains(&cache_key) {
            return Ok(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
        }

        if cache_key.ends_with(".json") {
            let v: Value = serde_json::from_str(&raw_content).map_err(|e| {
                JsError::Runtime(format!("Invalid JSON module '{resolved_path}': {e}"))
            })?;
            let jsv = json_to_js(&v);
            self.module_cache.insert(cache_key, jsv.clone());
            return Ok(jsv);
        }

        let prog = if let Some(p) = pre_parsed {
            p
        } else {
            parse_js_handler(&raw_content, &resolved_path)
                .map_err(|d| JsError::Runtime(format!("{}: {}", d.file, d.message)))?
        };

        self.loading_modules.insert(cache_key.clone());
        let mod_val = self.eval_workspace_module(&prog);
        self.loading_modules.remove(&cache_key);

        let exported = mod_val?;
        self.module_cache.insert(cache_key, exported.clone());
        Ok(exported)
    }

    fn eval_workspace_module(&mut self, prog: &JsProgram) -> Result<JsValue, JsError> {
        let mod_env = Env::new(Some(Rc::clone(&self.global_env)));
        let exports_map = Rc::new(RefCell::new(BTreeMap::new()));
        let exports_obj = JsValue::Object(Rc::clone(&exports_map));
        let mut module_map = BTreeMap::new();
        module_map.insert("exports".into(), exports_obj.clone());
        let module_obj = JsValue::Object(Rc::new(RefCell::new(module_map)));
        Env::define(&mod_env, "module".into(), module_obj.clone());
        Env::define(&mod_env, "exports".into(), exports_obj);
        let dir = prog
            .file_name
            .replace('\\', "/")
            .rsplit_once('/')
            .map(|(d, _)| d.to_owned())
            .unwrap_or_else(|| ".".to_owned());
        Env::define(&mod_env, "__dirname".into(), JsValue::String(dir));
        Env::define(
            &mod_env,
            "__filename".into(),
            JsValue::String(prog.file_name.clone()),
        );

        let prev_exports = self.current_exports.replace(Rc::clone(&exports_map));
        self.current_file_stack.push(prog.file_name.clone());

        let mut default_export: Option<JsValue> = None;
        let run_res = (|| -> Result<(), JsError> {
            for stmt in &prog.statements {
                if let Stmt::ExportDefault(inner) = stmt {
                    let v = self.eval_export_default_inner(inner, &mod_env)?;
                    exports_map.borrow_mut().insert("default".into(), v.clone());
                    default_export = Some(v);
                } else {
                    let flow = self.exec_stmt(stmt, &mod_env, &self.service_obj.clone())?;
                    if let ControlFlow::Throw(err) = flow {
                        return Err(JsError::Runtime(js_to_string(&err)));
                    }
                }
            }
            Ok(())
        })();

        self.current_file_stack.pop();
        self.current_exports = prev_exports;
        run_res?;

        // Check if CJS `module.exports = ...` replaced the original exports object
        if let JsValue::Object(m) = &module_obj
            && let Some(cjs_exp) = m.borrow().get("exports").cloned()
        {
            let is_same_obj = match &cjs_exp {
                JsValue::Object(rc) => Rc::ptr_eq(rc, &exports_map),
                _ => false,
            };
            if !is_same_obj {
                return Ok(cjs_exp);
            }
        }

        if let Some(def) = default_export
            && exports_map.borrow().len() == 1
            && exports_map.borrow().contains_key("default")
        {
            // Keep namespace object with `default` key so both `import * as X` and `import X` work!
            let _ = def;
        }

        Ok(JsValue::Object(exports_map))
    }

    fn eval_export_default_inner(
        &mut self,
        inner: &Stmt,
        mod_env: &Rc<RefCell<Env>>,
    ) -> Result<JsValue, JsError> {
        match inner {
            Stmt::ClassDecl { name, methods } => {
                let cls = self.make_class(name, methods, mod_env);
                Env::define(mod_env, name.clone(), cls.clone());
                Ok(cls)
            }
            Stmt::FunctionDecl { name, params, body } => {
                let f = JsValue::Closure(JsClosure {
                    params: params.clone(),
                    body: body.clone(),
                    env: Rc::clone(mod_env),
                });
                if !name.is_empty() {
                    Env::define(mod_env, name.clone(), f.clone());
                }
                Ok(f)
            }
            Stmt::Expr(e) => self.eval_expr(e, mod_env, &self.service_obj.clone()),
            other => {
                self.exec_stmt(other, mod_env, &self.service_obj.clone())?;
                Ok(JsValue::Undefined)
            }
        }
    }

    fn load_program(&mut self, prog: &JsProgram) -> Result<(), JsError> {
        let mod_env = Env::new(Some(Rc::clone(&self.global_env)));
        let exports_map = Rc::new(RefCell::new(BTreeMap::new()));
        let exports_obj = JsValue::Object(Rc::clone(&exports_map));
        let mut module_map = BTreeMap::new();
        module_map.insert("exports".into(), exports_obj.clone());
        let module_obj = JsValue::Object(Rc::new(RefCell::new(module_map)));
        Env::define(&mod_env, "module".into(), module_obj.clone());
        Env::define(&mod_env, "exports".into(), exports_obj);
        let dir = prog
            .file_name
            .replace('\\', "/")
            .rsplit_once('/')
            .map(|(d, _)| d.to_owned())
            .unwrap_or_else(|| ".".to_owned());
        Env::define(&mod_env, "__dirname".into(), JsValue::String(dir));
        Env::define(
            &mod_env,
            "__filename".into(),
            JsValue::String(prog.file_name.clone()),
        );

        let prev_exports = self.current_exports.replace(Rc::clone(&exports_map));
        self.current_file_stack.push(prog.file_name.clone());

        let mut default_export: Option<JsValue> = None;

        let run_res = (|| -> Result<(), JsError> {
            for stmt in &prog.statements {
                if let Stmt::ExportDefault(inner) = stmt {
                    let v = self.eval_export_default_inner(inner, &mod_env)?;
                    exports_map.borrow_mut().insert("default".into(), v.clone());
                    default_export = Some(v);
                } else {
                    let flow = self.exec_stmt(stmt, &mod_env, &self.service_obj.clone())?;
                    if let ControlFlow::Throw(err) = flow {
                        return Err(JsError::Runtime(js_to_string(&err)));
                    }
                }
            }
            Ok(())
        })();

        self.current_file_stack.pop();
        self.current_exports = prev_exports;
        run_res?;

        // Check `export default` or `module.exports`
        let exported = default_export.or_else(|| {
            if let JsValue::Object(m) = &module_obj {
                m.borrow().get("exports").cloned()
            } else {
                None
            }
        });

        if let Some(exp) = exported {
            let srv = self.service_obj.clone();
            match exp {
                JsValue::Closure(_) => {
                    self.call_value(&exp, &srv, vec![srv.clone()])?;
                }
                JsValue::Class { methods, .. } => {
                    if let Some(init_fn) = methods.get("init") {
                        self.call_closure(init_fn, &srv, Vec::new())?;
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    pub fn db(&self) -> &CapDatabase {
        self.db
    }

    pub fn db_mut(&mut self) -> &mut CapDatabase {
        self.db
    }

    pub fn has_on_handler(&self, event: &str, entity: Option<&str>) -> bool {
        self.handlers
            .iter()
            .any(|h| h.phase == HandlerPhase::On && handler_matches(h, event, entity))
    }

    pub fn run_before(&mut self, input: &mut JsRequestInput) -> Result<(), JsError> {
        let matched: Vec<JsValue> = self
            .handlers
            .iter()
            .filter(|h| {
                h.phase == HandlerPhase::Before
                    && handler_matches(h, &input.event, input.entity.as_deref())
            })
            .map(|h| h.handler.clone())
            .collect();
        if matched.is_empty() {
            return Ok(());
        }

        let req_obj = self.build_req_object(input);
        let srv = self.service_obj.clone();
        for handler in matched {
            self.call_value(&handler, &srv, vec![req_obj.clone()])?;
            self.check_req_rejected()?;
        }

        // Propagate any mutations to `req.data` back into `input.data`
        if let JsValue::Object(rm) = &req_obj
            && let Some(d) = rm.borrow().get("data")
        {
            input.data = js_to_json(d);
        }
        Ok(())
    }

    pub fn run_on(&mut self, input: &JsRequestInput) -> Result<Option<Value>, JsError> {
        let matched: Vec<JsValue> = self
            .handlers
            .iter()
            .filter(|h| {
                h.phase == HandlerPhase::On
                    && handler_matches(h, &input.event, input.entity.as_deref())
            })
            .map(|h| h.handler.clone())
            .collect();
        if matched.is_empty() {
            return Ok(None);
        }

        let req_obj = self.build_req_object(input);
        let srv = self.service_obj.clone();
        let mut last_result = None;
        for handler in matched {
            let res = self.call_value(&handler, &srv, vec![req_obj.clone()])?;
            self.check_req_rejected()?;
            let replied = self.req_state.borrow_mut().reply.take();
            if let Some(replied) = replied {
                last_result = Some(self.finalize_value(replied)?);
            } else if !matches!(res, JsValue::Undefined) {
                last_result = Some(self.finalize_value(res)?);
            }
        }
        Ok(last_result)
    }

    pub fn run_after(&mut self, input: &JsRequestInput, data: Value) -> Result<Value, JsError> {
        let matched: Vec<JsValue> = self
            .handlers
            .iter()
            .filter(|h| {
                h.phase == HandlerPhase::After
                    && handler_matches(h, &input.event, input.entity.as_deref())
            })
            .map(|h| h.handler.clone())
            .collect();
        if matched.is_empty() {
            return Ok(data);
        }

        let req_obj = self.build_req_object(input);
        let srv = self.service_obj.clone();
        let mut current = json_to_js(&data);

        for handler in matched {
            let per_row = matches!(&current, JsValue::Array(_))
                && should_invoke_after_per_row(&handler, input.entity.as_deref());
            if per_row {
                if let JsValue::Array(arr_rc) = &current {
                    let len = arr_rc.borrow().len();
                    for idx in 0..len {
                        self.fuel.consume(1)?;
                        let row_val = arr_rc.borrow()[idx].clone();
                        let res = self.call_value(
                            &handler,
                            &srv,
                            vec![row_val.clone(), req_obj.clone()],
                        )?;
                        self.check_req_rejected()?;
                        if !matches!(res, JsValue::Undefined) {
                            arr_rc.borrow_mut()[idx] = res;
                        }
                    }
                }
            } else {
                let res =
                    self.call_value(&handler, &srv, vec![current.clone(), req_obj.clone()])?;
                self.check_req_rejected()?;
                if !matches!(res, JsValue::Undefined) {
                    current = res;
                }
            }
        }

        Ok(js_to_json(&current))
    }

    fn finalize_value(&mut self, val: JsValue) -> Result<Value, JsError> {
        if let JsValue::Cql(builder) = val {
            let executed = self.execute_cql(&builder.borrow())?;
            return Ok(js_to_json(&executed));
        }
        Ok(js_to_json(&val))
    }

    fn check_req_rejected(&self) -> Result<(), JsError> {
        if let Some((status, code, message)) = self.req_state.borrow_mut().rejected.take() {
            return Err(JsError::Rejected {
                status,
                code,
                message,
            });
        }
        Ok(())
    }

    fn build_req_object(&self, input: &JsRequestInput) -> JsValue {
        let mut req = BTreeMap::new();
        req.insert("event".into(), JsValue::String(input.event.clone()));
        req.insert("data".into(), json_to_js(&input.data));
        req.insert(
            "params".into(),
            JsValue::Array(Rc::new(RefCell::new(
                input.params.iter().map(json_to_js).collect(),
            ))),
        );
        let mut hdrs = BTreeMap::new();
        for (k, v) in &input.headers {
            hdrs.insert(k.clone(), JsValue::String(v.clone()));
        }
        req.insert(
            "headers".into(),
            JsValue::Object(Rc::new(RefCell::new(hdrs))),
        );

        let mut qry = BTreeMap::new();
        for (k, v) in &input.query {
            qry.insert(k.clone(), JsValue::String(v.clone()));
        }
        req.insert("query".into(), JsValue::Object(Rc::new(RefCell::new(qry))));

        if let Some(ent) = &input.entity {
            let mut tgt = BTreeMap::new();
            tgt.insert("name".into(), JsValue::String(ent.clone()));
            req.insert("target".into(), JsValue::Object(Rc::new(RefCell::new(tgt))));
        }

        // req.user
        let mut user = BTreeMap::new();
        let uid = self
            .ctx
            .user
            .clone()
            .unwrap_or_else(|| "anonymous".to_owned());
        user.insert("id".into(), JsValue::String(uid));
        let roles_js: Vec<JsValue> = self
            .ctx
            .roles
            .iter()
            .chain(self.ctx.scopes.iter())
            .map(|r| JsValue::String(r.clone()))
            .collect();
        user.insert(
            "roles".into(),
            JsValue::Array(Rc::new(RefCell::new(roles_js))),
        );
        user.insert("is".into(), JsValue::Native(NativeFn::UserIs));
        req.insert("user".into(), JsValue::Object(Rc::new(RefCell::new(user))));

        req.insert("error".into(), JsValue::Native(NativeFn::ReqError));
        req.insert("reject".into(), JsValue::Native(NativeFn::ReqReject));
        req.insert("info".into(), JsValue::Native(NativeFn::ReqInfo));
        req.insert("warn".into(), JsValue::Native(NativeFn::ReqWarn));
        req.insert("notify".into(), JsValue::Native(NativeFn::ReqInfo));
        req.insert("reply".into(), JsValue::Native(NativeFn::ReqReply));

        JsValue::Object(Rc::new(RefCell::new(req)))
    }

    // -----------------------------------------------------------------------
    // Statement & Expression Evaluation
    // -----------------------------------------------------------------------

    fn exec_block(
        &mut self,
        stmts: &[Stmt],
        env: &Rc<RefCell<Env>>,
        this_val: &JsValue,
    ) -> Result<ControlFlow, JsError> {
        let block_env = Env::new(Some(Rc::clone(env)));
        for stmt in stmts {
            let flow = self.exec_stmt(stmt, &block_env, this_val)?;
            if !matches!(flow, ControlFlow::Normal) {
                return Ok(flow);
            }
        }
        Ok(ControlFlow::Normal)
    }

    fn exec_stmt(
        &mut self,
        stmt: &Stmt,
        env: &Rc<RefCell<Env>>,
        this_val: &JsValue,
    ) -> Result<ControlFlow, JsError> {
        self.fuel.consume(1)?;
        match stmt {
            Stmt::Empty => Ok(ControlFlow::Normal),
            Stmt::ImportCds {
                module,
                binding,
                is_namespace,
                named,
            } => {
                let mod_obj = self.load_module(module)?;
                if let Some(b) = binding {
                    let bound = if *is_namespace {
                        mod_obj.clone()
                    } else if let JsValue::Object(m) = &mod_obj
                        && let Some(def) = m.borrow().get("default").cloned()
                    {
                        def
                    } else {
                        mod_obj.clone()
                    };
                    Env::define(env, b.clone(), bound);
                }
                for (orig, local) in named {
                    let val = if module == "@sap/cds" || module.starts_with("@sap/cds/") {
                        match orig.as_str() {
                            "SELECT" => JsValue::Native(NativeFn::CqlStart(CqlKind::Select)),
                            "INSERT" => JsValue::Native(NativeFn::CqlStart(CqlKind::Insert)),
                            "UPDATE" => JsValue::Native(NativeFn::CqlStart(CqlKind::Update)),
                            "DELETE" => JsValue::Native(NativeFn::CqlStart(CqlKind::Delete)),
                            other => self.get_property(&mod_obj, other)?,
                        }
                    } else {
                        self.get_property(&mod_obj, orig)?
                    };
                    Env::define(env, local.clone(), val);
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::ExportNamed {
                decl,
                specifiers,
                from_module,
            } => {
                if let Some(src_mod_name) = from_module {
                    let src_mod = self.load_module(src_mod_name)?;
                    if let Some(exp_rc) = self.current_exports.clone() {
                        let mut exp_map = exp_rc.borrow_mut();
                        for (local, exported) in specifiers {
                            if local == "*" {
                                if exported == "*" {
                                    if let JsValue::Object(sm) = &src_mod {
                                        for (k, v) in sm.borrow().iter() {
                                            if k != "default" {
                                                exp_map.insert(k.clone(), v.clone());
                                            }
                                        }
                                    }
                                } else {
                                    exp_map.insert(exported.clone(), src_mod.clone());
                                }
                            } else {
                                let v = self.get_property(&src_mod, local)?;
                                exp_map.insert(exported.clone(), v);
                            }
                        }
                    }
                    return Ok(ControlFlow::Normal);
                }

                if let Some(inner) = decl {
                    let flow = self.exec_stmt(inner, env, this_val)?;
                    if !matches!(flow, ControlFlow::Normal) {
                        return Ok(flow);
                    }
                    if let Some(exp_rc) = self.current_exports.clone() {
                        let mut names = Vec::new();
                        collect_stmt_declared_names(inner, &mut names);
                        let mut exp_map = exp_rc.borrow_mut();
                        for name in names {
                            if let Some(v) = Env::get(env, &name) {
                                exp_map.insert(name, v);
                            }
                        }
                    }
                    return Ok(ControlFlow::Normal);
                }

                if let Some(exp_rc) = self.current_exports.clone() {
                    let mut exp_map = exp_rc.borrow_mut();
                    for (local, exported) in specifiers {
                        let v = Env::get(env, local).unwrap_or(JsValue::Undefined);
                        exp_map.insert(exported.clone(), v);
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::VarDecl { pattern, init } => {
                let val = if let Some(expr) = init {
                    self.eval_expr(expr, env, this_val)?
                } else {
                    JsValue::Undefined
                };
                self.bind_pattern(pattern, val, env, this_val)?;
                Ok(ControlFlow::Normal)
            }
            Stmt::FunctionDecl { name, params, body } => {
                let closure = JsValue::Closure(JsClosure {
                    params: params.clone(),
                    body: body.clone(),
                    env: Rc::clone(env),
                });
                if !name.is_empty() {
                    Env::define(env, name.clone(), closure);
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::ClassDecl { name, methods } => {
                let cls = self.make_class(name, methods, env);
                Env::define(env, name.clone(), cls);
                Ok(ControlFlow::Normal)
            }
            Stmt::ExportDefault(inner) => self.exec_stmt(inner, env, this_val),
            Stmt::Block(stmts) => self.exec_block(stmts, env, this_val),
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.eval_expr(cond, env, this_val)?;
                if is_truthy(&c) {
                    self.exec_stmt(then_branch, env, this_val)
                } else if let Some(eb) = else_branch {
                    self.exec_stmt(eb, env, this_val)
                } else {
                    Ok(ControlFlow::Normal)
                }
            }
            Stmt::While { cond, body } => {
                loop {
                    self.fuel.consume(1)?;
                    let c = self.eval_expr(cond, env, this_val)?;
                    if !is_truthy(&c) {
                        break;
                    }
                    match self.exec_stmt(body, env, this_val)? {
                        ControlFlow::Normal | ControlFlow::Continue => {}
                        ControlFlow::Break => break,
                        other => return Ok(other),
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::For {
                init,
                cond,
                update,
                body,
            } => {
                let loop_env = Env::new(Some(Rc::clone(env)));
                if let Some(i) = init {
                    self.exec_stmt(i, &loop_env, this_val)?;
                }
                loop {
                    self.fuel.consume(1)?;
                    if let Some(c) = cond {
                        let cv = self.eval_expr(c, &loop_env, this_val)?;
                        if !is_truthy(&cv) {
                            break;
                        }
                    }
                    match self.exec_stmt(body, &loop_env, this_val)? {
                        ControlFlow::Normal | ControlFlow::Continue => {}
                        ControlFlow::Break => break,
                        other => return Ok(other),
                    }
                    if let Some(u) = update {
                        self.eval_expr(u, &loop_env, this_val)?;
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::ForOf {
                binding,
                iter,
                body,
                is_in,
            } => {
                let val = self.eval_expr(iter, env, this_val)?;
                let items: Vec<JsValue> = if *is_in {
                    match val {
                        JsValue::Object(o) => o
                            .borrow()
                            .keys()
                            .map(|k| JsValue::String(k.clone()))
                            .collect(),
                        JsValue::Array(a) => (0..a.borrow().len())
                            .map(|i| JsValue::String(i.to_string()))
                            .collect(),
                        _ => Vec::new(),
                    }
                } else {
                    match val {
                        JsValue::Array(a) => a.borrow().clone(),
                        JsValue::String(s) => {
                            s.chars().map(|c| JsValue::String(c.to_string())).collect()
                        }
                        _ => Vec::new(),
                    }
                };
                for item in items {
                    self.fuel.consume(1)?;
                    let iter_env = Env::new(Some(Rc::clone(env)));
                    self.bind_pattern(binding, item, &iter_env, this_val)?;
                    match self.exec_stmt(body, &iter_env, this_val)? {
                        ControlFlow::Normal | ControlFlow::Continue => {}
                        ControlFlow::Break => break,
                        other => return Ok(other),
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Switch {
                discriminant,
                cases,
            } => {
                let disc = self.eval_expr(discriminant, env, this_val)?;
                let mut matched = false;
                let mut default_idx = None;
                for (i, (test, stmts)) in cases.iter().enumerate() {
                    if let Some(te) = test {
                        if !matched {
                            let tv = self.eval_expr(te, env, this_val)?;
                            if strict_eq(&disc, &tv) {
                                matched = true;
                            }
                        }
                        if matched {
                            for s in stmts {
                                match self.exec_stmt(s, env, this_val)? {
                                    ControlFlow::Normal => {}
                                    ControlFlow::Break => return Ok(ControlFlow::Normal),
                                    other => return Ok(other),
                                }
                            }
                        }
                    } else {
                        default_idx = Some(i);
                    }
                }
                if !matched && let Some(di) = default_idx {
                    for s in &cases[di].1 {
                        match self.exec_stmt(s, env, this_val)? {
                            ControlFlow::Normal => {}
                            ControlFlow::Break => break,
                            other => return Ok(other),
                        }
                    }
                }
                Ok(ControlFlow::Normal)
            }
            Stmt::Try {
                try_block,
                catch_param,
                catch_block,
                finally_block,
            } => {
                let mut outcome = match self.exec_block(try_block, env, this_val) {
                    Ok(ControlFlow::Throw(err_val)) => {
                        if let Some(cb) = catch_block {
                            let cenv = Env::new(Some(Rc::clone(env)));
                            if let Some(cp) = catch_param {
                                Env::define(&cenv, cp.clone(), err_val);
                            }
                            self.exec_block(cb, &cenv, this_val)?
                        } else {
                            ControlFlow::Throw(err_val)
                        }
                    }
                    Ok(other) => other,
                    Err(JsError::Runtime(msg)) => {
                        if let Some(cb) = catch_block {
                            let cenv = Env::new(Some(Rc::clone(env)));
                            if let Some(cp) = catch_param {
                                let mut em = BTreeMap::new();
                                em.insert("message".into(), JsValue::String(msg));
                                Env::define(
                                    &cenv,
                                    cp.clone(),
                                    JsValue::Object(Rc::new(RefCell::new(em))),
                                );
                            }
                            self.exec_block(cb, &cenv, this_val)?
                        } else {
                            return Err(JsError::Runtime(msg));
                        }
                    }
                    Err(fatal) => return Err(fatal),
                };
                if let Some(fb) = finally_block {
                    let fflow = self.exec_block(fb, env, this_val)?;
                    if !matches!(fflow, ControlFlow::Normal) {
                        outcome = fflow;
                    }
                }
                Ok(outcome)
            }
            Stmt::Return(expr) => {
                let v = if let Some(e) = expr {
                    self.eval_expr(e, env, this_val)?
                } else {
                    JsValue::Undefined
                };
                Ok(ControlFlow::Return(v))
            }
            Stmt::Throw(expr) => {
                let v = self.eval_expr(expr, env, this_val)?;
                Ok(ControlFlow::Throw(v))
            }
            Stmt::Break => Ok(ControlFlow::Break),
            Stmt::Continue => Ok(ControlFlow::Continue),
            Stmt::Expr(expr) => {
                let _ = self.eval_expr(expr, env, this_val)?;
                Ok(ControlFlow::Normal)
            }
        }
    }

    fn bind_pattern(
        &mut self,
        pat: &Pattern,
        val: JsValue,
        env: &Rc<RefCell<Env>>,
        this_val: &JsValue,
    ) -> Result<(), JsError> {
        match pat {
            Pattern::Ident(name) => {
                Env::define(env, name.clone(), val);
            }
            Pattern::Object(props) => {
                for (key, sub_pat, def) in props {
                    let mut extracted = self.get_property(&val, key)?;
                    if matches!(extracted, JsValue::Undefined)
                        && let Some(d) = def
                    {
                        extracted = self.eval_expr(d, env, this_val)?;
                    }
                    self.bind_pattern(sub_pat, extracted, env, this_val)?;
                }
            }
            Pattern::Array(elems) => {
                let items = match &val {
                    JsValue::Array(a) => a.borrow().clone(),
                    _ => Vec::new(),
                };
                for (i, (sub_pat, def)) in elems.iter().enumerate() {
                    let mut extracted = items.get(i).cloned().unwrap_or(JsValue::Undefined);
                    if matches!(extracted, JsValue::Undefined)
                        && let Some(d) = def
                    {
                        extracted = self.eval_expr(d, env, this_val)?;
                    }
                    self.bind_pattern(sub_pat, extracted, env, this_val)?;
                }
            }
        }
        Ok(())
    }

    fn make_class(
        &self,
        _name: &str,
        methods: &[(String, Vec<Param>, Vec<Stmt>)],
        env: &Rc<RefCell<Env>>,
    ) -> JsValue {
        let mut map = BTreeMap::new();
        for (mname, params, body) in methods {
            map.insert(
                mname.clone(),
                JsClosure {
                    params: params.clone(),
                    body: body.clone(),
                    env: Rc::clone(env),
                },
            );
        }
        JsValue::Class { methods: map }
    }

    fn eval_expr(
        &mut self,
        expr: &Expr,
        env: &Rc<RefCell<Env>>,
        this_val: &JsValue,
    ) -> Result<JsValue, JsError> {
        self.fuel.consume(1)?;
        match expr {
            Expr::Undefined => Ok(JsValue::Undefined),
            Expr::Null => Ok(JsValue::Null),
            Expr::Bool(b) => Ok(JsValue::Bool(*b)),
            Expr::Number(n) => Ok(JsValue::Number(*n)),
            Expr::String(s) => Ok(JsValue::String(s.clone())),
            Expr::Template(parts) => {
                let mut out = String::new();
                for p in parts {
                    match p {
                        TemplatePart::Literal(l) => out.push_str(l),
                        TemplatePart::Expr(e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            out.push_str(&js_to_string(&v));
                        }
                    }
                }
                Ok(JsValue::String(out))
            }
            Expr::TaggedTemplate { tag, quasis, exprs } => {
                let mut eval_vals = Vec::with_capacity(exprs.len());
                for e in exprs {
                    eval_vals.push(self.eval_expr(e, env, this_val)?);
                }
                let mut interp = String::new();
                for (i, q) in quasis.iter().enumerate() {
                    interp.push_str(q);
                    if let Some(v) = eval_vals.get(i) {
                        interp.push_str(&js_to_string(v));
                    }
                }

                // Special handling for CQL tagged templates:
                // `SELECT.one`from Books where ID = ${id}``, `SELECT`from Books``, `SELECT.from(Books).where`ID = ${id}``
                if let Expr::Member {
                    object, property, ..
                } = tag.as_ref()
                {
                    let receiver = self.eval_expr(object, env, this_val)?;
                    match &receiver {
                        JsValue::Native(NativeFn::CqlStart(kind)) => {
                            let mut b = CqlBuilder::new(*kind);
                            apply_cql_tagged_method(&mut b, property, &interp);
                            return Ok(JsValue::Cql(Rc::new(RefCell::new(b))));
                        }
                        JsValue::Cql(b_rc) => {
                            let mut b = b_rc.borrow().clone();
                            apply_cql_tagged_method(&mut b, property, &interp);
                            return Ok(JsValue::Cql(Rc::new(RefCell::new(b))));
                        }
                        JsValue::Object(map) => {
                            if let Some(fn_val) = map.borrow().get(property).cloned() {
                                let strings_arr = JsValue::Array(Rc::new(RefCell::new(
                                    quasis.iter().map(|s| JsValue::String(s.clone())).collect(),
                                )));
                                let mut call_args = Vec::with_capacity(1 + eval_vals.len());
                                call_args.push(strings_arr);
                                call_args.extend(eval_vals);
                                return self.call_value(&fn_val, &receiver, call_args);
                            }
                            return Ok(JsValue::String(interp));
                        }
                        _ => return Ok(JsValue::String(interp)),
                    }
                }

                let tag_val = self.eval_expr(tag, env, this_val)?;
                match &tag_val {
                    JsValue::Native(NativeFn::CqlStart(kind)) => {
                        let mut b = CqlBuilder::new(*kind);
                        parse_tagged_cql_query(&mut b, &interp);
                        Ok(JsValue::Cql(Rc::new(RefCell::new(b))))
                    }
                    JsValue::Cql(b_rc) => {
                        let mut b = b_rc.borrow().clone();
                        parse_tagged_cql_query(&mut b, &interp);
                        Ok(JsValue::Cql(Rc::new(RefCell::new(b))))
                    }
                    JsValue::Native(NativeFn::CqlColumnProxy) => {
                        let col = interp.trim().to_owned();
                        if !col.is_empty() {
                            self.collected_cql_cols.push(col);
                        }
                        Ok(JsValue::String(interp))
                    }
                    JsValue::Closure(_) | JsValue::Native(_) => {
                        let strings_arr = JsValue::Array(Rc::new(RefCell::new(
                            quasis.iter().map(|s| JsValue::String(s.clone())).collect(),
                        )));
                        let mut call_args = Vec::with_capacity(1 + eval_vals.len());
                        call_args.push(strings_arr);
                        call_args.extend(eval_vals);
                        self.call_value(&tag_val, this_val, call_args)
                    }
                    // For CQL column helpers like `c`.*`` when `c` is an unbound helper tag
                    _ => Ok(JsValue::String(interp)),
                }
            }
            Expr::Ident(name) => Ok(Env::get(env, name).unwrap_or(JsValue::Undefined)),
            Expr::This => Ok(this_val.clone()),
            Expr::Super => {
                let mut sup = BTreeMap::new();
                sup.insert("init".into(), JsValue::Native(NativeFn::SuperInit));
                Ok(JsValue::Object(Rc::new(RefCell::new(sup))))
            }
            Expr::Array(elems) => {
                let mut out = Vec::new();
                for elem in elems {
                    match elem {
                        ArrayElem::Expr(e) => out.push(self.eval_expr(e, env, this_val)?),
                        ArrayElem::Spread(e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            if let JsValue::Array(a) = v {
                                out.extend(a.borrow().iter().cloned());
                            }
                        }
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out))))
            }
            Expr::Object(entries) => {
                let mut map = BTreeMap::new();
                for entry in entries {
                    match entry {
                        ObjEntry::Prop(k, e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            map.insert(k.clone(), v);
                        }
                        ObjEntry::Computed(ke, ve) => {
                            let k = js_to_string(&self.eval_expr(ke, env, this_val)?);
                            let v = self.eval_expr(ve, env, this_val)?;
                            map.insert(k, v);
                        }
                        ObjEntry::Spread(e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            if let JsValue::Object(o) = v {
                                for (k, val) in o.borrow().iter() {
                                    map.insert(k.clone(), val.clone());
                                }
                            }
                        }
                    }
                }
                Ok(JsValue::Object(Rc::new(RefCell::new(map))))
            }
            Expr::Function { params, body, .. } => Ok(JsValue::Closure(JsClosure {
                params: params.clone(),
                body: body.clone(),
                env: Rc::clone(env),
            })),
            Expr::Unary(op, inner) => {
                let v = self.eval_expr(inner, env, this_val)?;
                Ok(match op {
                    UnaryOp::Neg => JsValue::Number(-to_number(&v)),
                    UnaryOp::Pos => JsValue::Number(to_number(&v)),
                    UnaryOp::Not => JsValue::Bool(!is_truthy(&v)),
                    UnaryOp::Typeof => JsValue::String(js_typeof(&v).to_owned()),
                })
            }
            Expr::Await(inner) => {
                let v = self.eval_expr(inner, env, this_val)?;
                if let JsValue::Cql(builder) = v {
                    return self.execute_cql(&builder.borrow());
                }
                Ok(v)
            }
            Expr::Binary(op, lhs, rhs) => {
                // Short-circuit logical operators
                match op {
                    BinOp::And => {
                        let l = self.eval_expr(lhs, env, this_val)?;
                        if !is_truthy(&l) {
                            return Ok(l);
                        }
                        return self.eval_expr(rhs, env, this_val);
                    }
                    BinOp::Or => {
                        let l = self.eval_expr(lhs, env, this_val)?;
                        if is_truthy(&l) {
                            return Ok(l);
                        }
                        return self.eval_expr(rhs, env, this_val);
                    }
                    BinOp::Nullish => {
                        let l = self.eval_expr(lhs, env, this_val)?;
                        if !matches!(l, JsValue::Null | JsValue::Undefined) {
                            return Ok(l);
                        }
                        return self.eval_expr(rhs, env, this_val);
                    }
                    _ => {}
                }
                let l = self.eval_expr(lhs, env, this_val)?;
                let r = self.eval_expr(rhs, env, this_val)?;
                Ok(eval_binary(*op, &l, &r))
            }
            Expr::Ternary(cond, t, e) => {
                let cv = self.eval_expr(cond, env, this_val)?;
                if is_truthy(&cv) {
                    self.eval_expr(t, env, this_val)
                } else {
                    self.eval_expr(e, env, this_val)
                }
            }
            Expr::Assign(op, target, value) => {
                let rhs = self.eval_expr(value, env, this_val)?;
                let new_val = if *op == AssignOp::Assign {
                    rhs
                } else {
                    let cur = self.eval_expr(target, env, this_val)?;
                    match op {
                        AssignOp::AddAssign => eval_binary(BinOp::Add, &cur, &rhs),
                        AssignOp::SubAssign => eval_binary(BinOp::Sub, &cur, &rhs),
                        AssignOp::MulAssign => eval_binary(BinOp::Mul, &cur, &rhs),
                        AssignOp::DivAssign => eval_binary(BinOp::Div, &cur, &rhs),
                        AssignOp::PowAssign => eval_binary(BinOp::Pow, &cur, &rhs),
                        AssignOp::Assign => unreachable!(),
                    }
                };
                self.assign_target(target, new_val.clone(), env, this_val)?;
                Ok(new_val)
            }
            Expr::Update {
                target,
                increment,
                prefix,
            } => {
                let cur = self.eval_expr(target, env, this_val)?;
                let n = to_number(&cur);
                let next = JsValue::Number(if *increment { n + 1.0 } else { n - 1.0 });
                self.assign_target(target, next.clone(), env, this_val)?;
                Ok(if *prefix { next } else { JsValue::Number(n) })
            }
            Expr::Member {
                object,
                property,
                optional,
            } => {
                let obj = self.eval_expr(object, env, this_val)?;
                if *optional && matches!(obj, JsValue::Null | JsValue::Undefined) {
                    return Ok(JsValue::Undefined);
                }
                self.get_property(&obj, property)
            }
            Expr::Index {
                object,
                index,
                optional,
            } => {
                let obj = self.eval_expr(object, env, this_val)?;
                if *optional && matches!(obj, JsValue::Null | JsValue::Undefined) {
                    return Ok(JsValue::Undefined);
                }
                let idx = self.eval_expr(index, env, this_val)?;
                self.get_index(&obj, &idx)
            }
            Expr::Call {
                callee,
                args,
                optional,
            } => {
                let mut eval_args = Vec::new();
                for a in args {
                    match a {
                        ArrayElem::Expr(e) => eval_args.push(self.eval_expr(e, env, this_val)?),
                        ArrayElem::Spread(e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            if let JsValue::Array(arr) = v {
                                eval_args.extend(arr.borrow().iter().cloned());
                            }
                        }
                    }
                }
                match callee.as_ref() {
                    Expr::Member {
                        object,
                        property,
                        optional: mem_opt,
                    } => {
                        let receiver = self.eval_expr(object, env, this_val)?;
                        if (*optional || *mem_opt)
                            && matches!(receiver, JsValue::Null | JsValue::Undefined)
                        {
                            return Ok(JsValue::Undefined);
                        }
                        self.call_method(&receiver, property, eval_args)
                    }
                    _ => {
                        let fn_val = self.eval_expr(callee, env, this_val)?;
                        if *optional && matches!(fn_val, JsValue::Null | JsValue::Undefined) {
                            return Ok(JsValue::Undefined);
                        }
                        self.call_value(&fn_val, this_val, eval_args)
                    }
                }
            }
            Expr::New { callee, args } => {
                let mut eval_args = Vec::new();
                for a in args {
                    match a {
                        ArrayElem::Expr(e) => eval_args.push(self.eval_expr(e, env, this_val)?),
                        ArrayElem::Spread(e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            if let JsValue::Array(arr) = v {
                                eval_args.extend(arr.borrow().iter().cloned());
                            }
                        }
                    }
                }
                if let Expr::Ident(name) = callee.as_ref() {
                    if name == "Date" {
                        let mut d = BTreeMap::new();
                        d.insert("toISOString".into(), JsValue::Native(NativeFn::DateIso));
                        d.insert("getTime".into(), JsValue::Native(NativeFn::DateNow));
                        return Ok(JsValue::Object(Rc::new(RefCell::new(d))));
                    }
                    if name == "Error" {
                        let msg = eval_args.first().map(js_to_string).unwrap_or_default();
                        let mut e = BTreeMap::new();
                        e.insert("name".into(), JsValue::String("Error".into()));
                        e.insert("message".into(), JsValue::String(msg));
                        return Ok(JsValue::Object(Rc::new(RefCell::new(e))));
                    }
                }
                let ctor = self.eval_expr(callee, env, this_val)?;
                if let JsValue::Native(nf) = ctor {
                    return self.call_native(&nf, this_val, eval_args);
                }
                if let JsValue::Class { methods, .. } = ctor {
                    let instance = JsValue::Object(Rc::new(RefCell::new(BTreeMap::new())));
                    if let Some(c) = methods.get("constructor") {
                        self.call_closure(c, &instance, eval_args)?;
                    }
                    return Ok(instance);
                }
                Ok(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))))
            }
        }
    }

    fn assign_target(
        &mut self,
        target: &Expr,
        val: JsValue,
        env: &Rc<RefCell<Env>>,
        this_val: &JsValue,
    ) -> Result<(), JsError> {
        match target {
            Expr::Ident(name) => {
                Env::set(env, name, val);
                Ok(())
            }
            Expr::Member {
                object, property, ..
            } => {
                let obj = self.eval_expr(object, env, this_val)?;
                if let JsValue::Object(map) = obj {
                    map.borrow_mut().insert(property.clone(), val);
                }
                Ok(())
            }
            Expr::Index { object, index, .. } => {
                let obj = self.eval_expr(object, env, this_val)?;
                let idx = self.eval_expr(index, env, this_val)?;
                match obj {
                    JsValue::Object(map) => {
                        map.borrow_mut().insert(js_to_string(&idx), val);
                    }
                    JsValue::Array(arr) => {
                        let i = to_number(&idx) as usize;
                        let mut a = arr.borrow_mut();
                        if i >= a.len() {
                            a.resize(i + 1, JsValue::Undefined);
                        }
                        a[i] = val;
                    }
                    _ => {}
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn get_property(&self, obj: &JsValue, prop: &str) -> Result<JsValue, JsError> {
        match obj {
            JsValue::Object(map) => Ok(map
                .borrow()
                .get(prop)
                .cloned()
                .unwrap_or(JsValue::Undefined)),
            JsValue::Array(arr) => {
                if prop == "length" {
                    Ok(JsValue::Number(arr.borrow().len() as f64))
                } else {
                    Ok(JsValue::Undefined)
                }
            }
            JsValue::String(s) => {
                if prop == "length" {
                    Ok(JsValue::Number(s.chars().count() as f64))
                } else {
                    Ok(JsValue::Undefined)
                }
            }
            JsValue::Native(NativeFn::CqlStart(CqlKind::Select)) => {
                if prop == "one" {
                    let mut b = CqlBuilder::new(CqlKind::Select);
                    b.one = true;
                    return Ok(JsValue::Cql(Rc::new(RefCell::new(b))));
                }
                Ok(JsValue::Native(NativeFn::CqlMethod))
            }
            JsValue::Native(NativeFn::CqlStart(_)) | JsValue::Cql(_) => {
                if prop == "one"
                    && let JsValue::Cql(b) = obj
                {
                    let mut cloned = b.borrow().clone();
                    cloned.one = true;
                    return Ok(JsValue::Cql(Rc::new(RefCell::new(cloned))));
                }
                Ok(JsValue::Native(NativeFn::CqlMethod))
            }
            JsValue::Native(NativeFn::CdsTest) => match prop {
                "Test" | "in" => Ok(JsValue::Native(NativeFn::CdsTest)),
                _ => Ok(JsValue::Undefined),
            },
            JsValue::RemoteService(_) => Ok(JsValue::Native(NativeFn::RemoteMethod)),
            JsValue::Expect(st) => eval_expect_property(st, prop),
            _ => Ok(JsValue::Undefined),
        }
    }

    fn get_index(&self, obj: &JsValue, idx: &JsValue) -> Result<JsValue, JsError> {
        match obj {
            JsValue::Array(arr) => {
                let i = to_number(idx);
                if i >= 0.0 && i.fract() == 0.0 {
                    Ok(arr
                        .borrow()
                        .get(i as usize)
                        .cloned()
                        .unwrap_or(JsValue::Undefined))
                } else {
                    Ok(JsValue::Undefined)
                }
            }
            JsValue::Object(map) => {
                let key = js_to_string(idx);
                Ok(map
                    .borrow()
                    .get(&key)
                    .cloned()
                    .unwrap_or(JsValue::Undefined))
            }
            JsValue::String(s) => {
                let i = to_number(idx) as usize;
                Ok(s.chars()
                    .nth(i)
                    .map(|c| JsValue::String(c.to_string()))
                    .unwrap_or(JsValue::Undefined))
            }
            _ => Ok(JsValue::Undefined),
        }
    }

    // -----------------------------------------------------------------------
    // Method & Function Calls
    // -----------------------------------------------------------------------

    fn call_method(
        &mut self,
        receiver: &JsValue,
        method: &str,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        match receiver {
            JsValue::Array(arr) => self.call_array_method(arr, method, args),
            JsValue::String(s) => Ok(call_string_method(s, method, &args)),
            JsValue::Number(n) => Ok(call_number_method(*n, method, &args)),
            JsValue::Native(NativeFn::CqlStart(kind)) => {
                let builder = Rc::new(RefCell::new(CqlBuilder::new(*kind)));
                self.call_cql_method(&builder, method, args)
            }
            JsValue::Cql(builder) => self.call_cql_method(builder, method, args),
            JsValue::RemoteService(dest) => self.call_remote_method(dest, method, args),
            JsValue::Expect(st) => eval_expect_method(st, method, &args),
            JsValue::Object(map) => {
                let prop = map.borrow().get(method).cloned();
                if let Some(fn_val) = prop {
                    self.call_value(&fn_val, receiver, args)
                } else {
                    Err(JsError::Runtime(format!(
                        "Method '{method}' is not a function on object"
                    )))
                }
            }
            _ => Err(JsError::Runtime(format!(
                "Cannot call method '{method}' on {}",
                js_typeof(receiver)
            ))),
        }
    }

    fn call_value(
        &mut self,
        callee: &JsValue,
        this_val: &JsValue,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        match callee {
            JsValue::Closure(cl) => self.call_closure(cl, this_val, args),
            JsValue::Native(nf) => self.call_native(nf, this_val, args),
            JsValue::Cql(builder) => {
                // e.g. `SELECT.one(Books, 201)`
                let mut b = builder.borrow().clone();
                if let Some(ent) = args.first().and_then(extract_entity_name) {
                    b.entity = Some(ent);
                }
                if let Some(k) = args.get(1) {
                    b.filter = Some(FilterExpr::Eq("ID".into(), js_to_json(k)));
                }
                Ok(JsValue::Cql(Rc::new(RefCell::new(b))))
            }
            _ => Err(JsError::Runtime(format!(
                "Value of type '{}' is not callable",
                js_typeof(callee)
            ))),
        }
    }

    fn call_closure(
        &mut self,
        cl: &JsClosure,
        this_val: &JsValue,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(JsError::Runtime(
                "Maximum JS call stack depth exceeded".to_owned(),
            ));
        }
        self.call_depth += 1;
        let fn_env = Env::new(Some(Rc::clone(&cl.env)));
        for (i, param) in cl.params.iter().enumerate() {
            if param.rest {
                let rest_vals = args.get(i..).unwrap_or(&[]).to_vec();
                self.bind_pattern(
                    &param.pattern,
                    JsValue::Array(Rc::new(RefCell::new(rest_vals))),
                    &fn_env,
                    this_val,
                )?;
                break;
            }
            let mut v = args.get(i).cloned().unwrap_or(JsValue::Undefined);
            if matches!(v, JsValue::Undefined)
                && let Some(def) = &param.default
            {
                v = self.eval_expr(def, &fn_env, this_val)?;
            }
            self.bind_pattern(&param.pattern, v, &fn_env, this_val)?;
        }

        let res = (|| {
            for stmt in &cl.body {
                match self.exec_stmt(stmt, &fn_env, this_val)? {
                    ControlFlow::Normal => {}
                    ControlFlow::Return(v) => return Ok(v),
                    ControlFlow::Throw(err) => {
                        return Err(JsError::Runtime(js_to_string(&err)));
                    }
                    ControlFlow::Break | ControlFlow::Continue => break,
                }
            }
            Ok(JsValue::Undefined)
        })();

        self.call_depth -= 1;
        res
    }

    fn call_native(
        &mut self,
        nf: &NativeFn,
        this_val: &JsValue,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        match nf {
            NativeFn::Require => {
                let mod_name = args.first().map(js_to_string).unwrap_or_default();
                self.load_module(&mod_name)
            }
            NativeFn::CdsServiceImpl => Ok(args.into_iter().next().unwrap_or(JsValue::Undefined)),
            NativeFn::CdsConnectTo => {
                let name = args.first().map(js_to_string).unwrap_or_default();
                if name.eq_ignore_ascii_case("db") {
                    let mut db_proxy = BTreeMap::new();
                    db_proxy.insert("run".into(), JsValue::Native(NativeFn::CdsRun));
                    db_proxy.insert(
                        "entities".into(),
                        build_entities_map(&self.service_name, self.model),
                    );
                    return Ok(JsValue::Object(Rc::new(RefCell::new(db_proxy))));
                }
                if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "messaging" | "event-mesh" | "aem" | "events"
                ) {
                    let mut msg_proxy = BTreeMap::new();
                    msg_proxy.insert("name".into(), JsValue::String(name));
                    msg_proxy.insert("on".into(), JsValue::Native(NativeFn::MessagingOn));
                    msg_proxy.insert("emit".into(), JsValue::Native(NativeFn::MessagingEmit));
                    msg_proxy.insert("send".into(), JsValue::Native(NativeFn::MessagingEmit));
                    return Ok(JsValue::Object(Rc::new(RefCell::new(msg_proxy))));
                }
                Ok(JsValue::RemoteService(name))
            }
            NativeFn::CdsRun => {
                if let Some(JsValue::Cql(b)) = args.first() {
                    return self.execute_cql(&b.borrow());
                }
                if let Some(JsValue::String(sql)) = args.first() {
                    let params = args.get(1).map(js_to_json).unwrap_or(Value::Null);
                    match self.db.execute_raw_sql(sql, &params) {
                        Ok((val, logs)) => {
                            for line in logs {
                                self.console.push(ConsoleLevel::Info, line);
                            }
                            return Ok(json_to_js(&val));
                        }
                        Err(err) => return Err(JsError::Runtime(err)),
                    }
                }
                Ok(JsValue::Undefined)
            }
            NativeFn::CdsLog => {
                let mut log_obj = BTreeMap::new();
                log_obj.insert(
                    "info".into(),
                    JsValue::Native(NativeFn::Console(ConsoleLevel::Info)),
                );
                log_obj.insert(
                    "warn".into(),
                    JsValue::Native(NativeFn::Console(ConsoleLevel::Warn)),
                );
                log_obj.insert(
                    "error".into(),
                    JsValue::Native(NativeFn::Console(ConsoleLevel::Error)),
                );
                log_obj.insert(
                    "debug".into(),
                    JsValue::Native(NativeFn::Console(ConsoleLevel::Debug)),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(log_obj))))
            }
            NativeFn::CdsTest => {
                let mut test_obj = BTreeMap::new();
                test_obj.insert("GET".into(), JsValue::Native(NativeFn::CdsTestHttp("GET")));
                test_obj.insert(
                    "POST".into(),
                    JsValue::Native(NativeFn::CdsTestHttp("POST")),
                );
                test_obj.insert(
                    "PATCH".into(),
                    JsValue::Native(NativeFn::CdsTestHttp("PATCH")),
                );
                test_obj.insert("PUT".into(), JsValue::Native(NativeFn::CdsTestHttp("PUT")));
                test_obj.insert(
                    "DELETE".into(),
                    JsValue::Native(NativeFn::CdsTestHttp("DELETE")),
                );
                test_obj.insert("expect".into(), JsValue::Native(NativeFn::ExpectStart));
                test_obj.insert("assert".into(), build_assert_object());
                test_obj.insert("in".into(), JsValue::Native(NativeFn::CdsTest));
                test_obj.insert("Test".into(), JsValue::Native(NativeFn::CdsTest));
                test_obj.insert("start".into(), JsValue::Native(NativeFn::NoOpFn));
                test_obj.insert("stop".into(), JsValue::Native(NativeFn::NoOpFn));
                let mut data_ns = BTreeMap::new();
                data_ns.insert("reset".into(), JsValue::Native(NativeFn::NoOpFn));
                test_obj.insert(
                    "data".into(),
                    JsValue::Object(Rc::new(RefCell::new(data_ns))),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(test_obj))))
            }
            NativeFn::CdsTestHttp(method) => self.call_cds_test_http(method, args),
            NativeFn::SrvRegister(phase) => {
                if !self.messaging_only_mode {
                    self.register_handler(*phase, args);
                }
                Ok(self.service_obj.clone())
            }
            NativeFn::SrvEmit | NativeFn::MessagingEmit => self.handle_emit_event(args),
            NativeFn::MessagingOn => {
                if args.len() >= 2 {
                    let event_pat = js_to_string(&args[0]);
                    let handler = args[1].clone();
                    self.messaging_handlers.push((event_pat, handler));
                }
                Ok(this_val.clone())
            }
            // ----- SAP AI SDK & Cloud SDK & Agentic JS Shims -----
            NativeFn::OrchestrationBuildDpiMasking => {
                let cfg = args.first().map(js_to_json).unwrap_or_else(|| json!({}));
                let method = cfg
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("anonymization");
                let entities = cfg.get("entities").cloned().unwrap_or_else(|| json!([]));
                Ok(json_to_js(&json!({
                    "type": "sap_data_privacy_integration",
                    "method": method,
                    "entities": entities
                })))
            }
            NativeFn::OrchestrationBuildContentFilter => {
                let cfg = args
                    .get(1)
                    .or_else(|| args.first())
                    .map(js_to_json)
                    .unwrap_or_else(|| json!({}));
                Ok(json_to_js(&json!({
                    "type": "azure_content_safety",
                    "config": cfg
                })))
            }
            NativeFn::OrchestrationClientCtor => {
                let cfg = args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                let mut inst = BTreeMap::new();
                inst.insert("__config".into(), cfg);
                inst.insert(
                    "chatCompletion".into(),
                    JsValue::Native(NativeFn::OrchestrationChatCompletion),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(inst))))
            }
            NativeFn::OrchestrationChatCompletion => {
                self.call_orchestration_chat_completion(this_val, args)
            }
            NativeFn::OrchestrationRespMethod(mname) => {
                let JsValue::Object(map) = this_val else {
                    return Ok(JsValue::Undefined);
                };
                let b = map.borrow();
                match *mname {
                    "getContent" => Ok(b
                        .get("__content")
                        .cloned()
                        .unwrap_or(JsValue::String(String::new()))),
                    "getTokenUsage" => Ok(b.get("__usage").cloned().unwrap_or(JsValue::Undefined)),
                    "getFinishReason" => Ok(b
                        .get("__finish_reason")
                        .cloned()
                        .unwrap_or_else(|| JsValue::String("stop".into()))),
                    _ => Ok(JsValue::Undefined),
                }
            }
            NativeFn::AzureChatClientCtor => {
                let cfg = args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                let mut inst = BTreeMap::new();
                inst.insert("__config".into(), cfg);
                inst.insert("invoke".into(), JsValue::Native(NativeFn::AzureChatInvoke));
                Ok(JsValue::Object(Rc::new(RefCell::new(inst))))
            }
            NativeFn::AzureChatInvoke => {
                let model_name = extract_nested_str(this_val, "__config", "modelName")
                    .or_else(|| extract_nested_str(this_val, "__config", "model"))
                    .unwrap_or_else(|| "gpt-4o".to_owned());
                let prompt = args.first().map(extract_prompt_text).unwrap_or_default();
                let content = format!(
                    "[{model_name}] SAP Business AI Platform response for: {}",
                    prompt.trim()
                );
                let in_tok = (prompt.split_whitespace().count().max(1) * 2) as i64;
                let out_tok = (content.split_whitespace().count().max(1) * 2) as i64;
                Ok(json_to_js(&json!({
                    "content": content,
                    "response_metadata": {
                        "finish_reason": "stop",
                        "model_name": model_name
                    },
                    "usage_metadata": {
                        "input_tokens": in_tok,
                        "output_tokens": out_tok,
                        "total_tokens": in_tok + out_tok
                    }
                })))
            }
            NativeFn::AzureEmbeddingClientCtor => {
                let cfg = args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                let mut inst = BTreeMap::new();
                inst.insert("__config".into(), cfg);
                inst.insert(
                    "embedQuery".into(),
                    JsValue::Native(NativeFn::AzureEmbedQuery),
                );
                inst.insert(
                    "embedDocuments".into(),
                    JsValue::Native(NativeFn::AzureEmbedDocuments),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(inst))))
            }
            NativeFn::AzureEmbedQuery => {
                let text = args.first().map(js_to_string).unwrap_or_default();
                let vec = deterministic_embedding(&text);
                Ok(JsValue::Array(Rc::new(RefCell::new(
                    vec.into_iter().map(JsValue::Number).collect(),
                ))))
            }
            NativeFn::AzureEmbedDocuments => {
                let mut out = Vec::new();
                if let Some(JsValue::Array(arr)) = args.first() {
                    for item in arr.borrow().iter() {
                        let vec = deterministic_embedding(&js_to_string(item));
                        out.push(JsValue::Array(Rc::new(RefCell::new(
                            vec.into_iter().map(JsValue::Number).collect(),
                        ))));
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out))))
            }
            NativeFn::CloudSdkExecuteHttp => self.call_cloud_sdk_http_request(args),
            NativeFn::StateGraphCtor => {
                let mut g = BTreeMap::new();
                g.insert(
                    "__nodes".into(),
                    JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))),
                );
                g.insert(
                    "__edges".into(),
                    JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))),
                );
                g.insert(
                    "__condEdges".into(),
                    JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))),
                );
                g.insert("__entry".into(), JsValue::Undefined);
                g.insert(
                    "addNode".into(),
                    JsValue::Native(NativeFn::StateGraphMethod("addNode")),
                );
                g.insert(
                    "addEdge".into(),
                    JsValue::Native(NativeFn::StateGraphMethod("addEdge")),
                );
                g.insert(
                    "addConditionalEdges".into(),
                    JsValue::Native(NativeFn::StateGraphMethod("addConditionalEdges")),
                );
                g.insert(
                    "setEntryPoint".into(),
                    JsValue::Native(NativeFn::StateGraphMethod("setEntryPoint")),
                );
                g.insert(
                    "compile".into(),
                    JsValue::Native(NativeFn::StateGraphMethod("compile")),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(g))))
            }
            NativeFn::StateGraphMethod(mname) => {
                self.call_state_graph_method(this_val, mname, args)
            }
            NativeFn::StateGraphCompiledInvoke => self.call_state_graph_invoke(this_val, args),
            NativeFn::LiteLlmCompletion => call_litellm_completion(args),
            NativeFn::LiteLlmEmbedding => {
                let cfg = args.first().map(js_to_json).unwrap_or_else(|| json!({}));
                let model = cfg
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("text-embedding-3-small");
                let input_str = match cfg.get("input") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(arr)) => {
                        arr.first().and_then(Value::as_str).unwrap_or("").to_owned()
                    }
                    _ => String::new(),
                };
                let emb = deterministic_embedding(&input_str);
                Ok(json_to_js(&json!({
                    "model": model,
                    "data": [{ "index": 0, "embedding": emb }]
                })))
            }
            NativeFn::RptClientCtor => {
                let cfg = args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                let mut inst = BTreeMap::new();
                inst.insert("__config".into(), cfg);
                inst.insert("predict".into(), JsValue::Native(NativeFn::RptPredict));
                inst.insert(
                    "predictWithSchema".into(),
                    JsValue::Native(NativeFn::RptPredict),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(inst))))
            }
            NativeFn::RptPredict => call_rpt_predict(this_val, args),
            NativeFn::TextSplitterCtor => {
                let cfg = args.first().map(js_to_json).unwrap_or_else(|| json!({}));
                let chunk_size = cfg
                    .get("chunkSize")
                    .and_then(Value::as_u64)
                    .unwrap_or(1000)
                    .max(1);
                let chunk_overlap = cfg
                    .get("chunkOverlap")
                    .and_then(Value::as_u64)
                    .unwrap_or(200)
                    .min(chunk_size.saturating_sub(1));
                let mut inst = BTreeMap::new();
                inst.insert("chunkSize".into(), JsValue::Number(chunk_size as f64));
                inst.insert("chunkOverlap".into(), JsValue::Number(chunk_overlap as f64));
                inst.insert(
                    "splitText".into(),
                    JsValue::Native(NativeFn::TextSplitterMethod("splitText")),
                );
                inst.insert(
                    "splitDocuments".into(),
                    JsValue::Native(NativeFn::TextSplitterMethod("splitDocuments")),
                );
                inst.insert(
                    "createDocuments".into(),
                    JsValue::Native(NativeFn::TextSplitterMethod("createDocuments")),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(inst))))
            }
            NativeFn::TextSplitterMethod(mname) => {
                self.call_text_splitter_method(this_val, mname, args)
            }
            NativeFn::TextLoaderCtor => {
                let path = args.first().map(js_to_string).unwrap_or_default();
                let mut inst = BTreeMap::new();
                inst.insert("filePathOrBlob".into(), JsValue::String(path.clone()));
                inst.insert("__path".into(), JsValue::String(path));
                inst.insert("load".into(), JsValue::Native(NativeFn::TextLoaderLoad));
                Ok(JsValue::Object(Rc::new(RefCell::new(inst))))
            }
            NativeFn::TextLoaderLoad => self.call_text_loader_load(this_val),
            NativeFn::PathFn(op) => Ok(eval_path_fn(op, &args)),
            NativeFn::DotenvConfig => Ok(json_to_js(&json!({ "parsed": {} }))),
            NativeFn::NoOpFn => Ok(JsValue::Undefined),
            NativeFn::ProcessCwd => Ok(JsValue::String("/".into())),
            NativeFn::CqlColumnProxy => {
                let col = args.first().map(js_to_string).unwrap_or_default();
                if !col.is_empty() {
                    self.collected_cql_cols.push(col.clone());
                }
                Ok(JsValue::String(col))
            }
            // ----- Test Runner & Assertions -----
            NativeFn::TestDescribe => {
                let name = args.first().map(js_to_string).unwrap_or_default();
                let fn_val = args.get(1).cloned().unwrap_or(JsValue::Undefined);
                self.suite_stack.push(name);
                let prev_before_len = self.before_each_hooks.len();
                let prev_after_len = self.after_each_hooks.len();
                let res = self.call_value(&fn_val, &JsValue::Undefined, Vec::new());
                self.before_each_hooks.truncate(prev_before_len);
                self.after_each_hooks.truncate(prev_after_len);
                self.suite_stack.pop();
                res?;
                Ok(JsValue::Undefined)
            }
            NativeFn::TestIt => {
                let name = args.first().map(js_to_string).unwrap_or_default();
                let fn_val = args.get(1).cloned().unwrap_or(JsValue::Undefined);
                let suite = self.suite_stack.join(" > ");
                let before_hooks = self.before_each_hooks.clone();
                let after_hooks = self.after_each_hooks.clone();

                let outcome = (|| -> Result<(), JsError> {
                    for h in &before_hooks {
                        self.call_value(h, &JsValue::Undefined, Vec::new())?;
                    }
                    self.call_value(&fn_val, &JsValue::Undefined, Vec::new())?;
                    for h in &after_hooks {
                        self.call_value(h, &JsValue::Undefined, Vec::new())?;
                    }
                    Ok(())
                })();

                match outcome {
                    Ok(()) => {
                        self.test_results.push(TestCaseOutcome {
                            suite,
                            name,
                            passed: true,
                            error: None,
                        });
                        Ok(JsValue::Undefined)
                    }
                    Err(JsError::Sandbox(se)) => Err(JsError::Sandbox(se)),
                    Err(other) => {
                        self.test_results.push(TestCaseOutcome {
                            suite,
                            name,
                            passed: false,
                            error: Some(other.to_string()),
                        });
                        Ok(JsValue::Undefined)
                    }
                }
            }
            NativeFn::TestHook(kind) => {
                if let Some(fn_val) = args.first().cloned() {
                    match *kind {
                        "beforeAll" | "before" => {
                            self.call_value(&fn_val, &JsValue::Undefined, Vec::new())?;
                        }
                        "beforeEach" => self.before_each_hooks.push(fn_val),
                        "afterEach" => self.after_each_hooks.push(fn_val),
                        "afterAll" | "after" => {
                            self.call_value(&fn_val, &JsValue::Undefined, Vec::new())?;
                        }
                        _ => {}
                    }
                }
                Ok(JsValue::Undefined)
            }
            NativeFn::ExpectStart => {
                let actual = args.into_iter().next().unwrap_or(JsValue::Undefined);
                Ok(JsValue::Expect(ExpectState {
                    actual: Box::new(actual),
                    negated: false,
                    deep: false,
                }))
            }
            NativeFn::AssertFn(op) => eval_assert_fn(op, &args),
            NativeFn::SuperInit => Ok(JsValue::Undefined),
            NativeFn::ReqError => {
                let (status, msg) = parse_status_and_message(&args);
                self.req_state.borrow_mut().rejected =
                    Some((status, format!("ERR_{status}"), msg.clone()));
                let mut err_obj = BTreeMap::new();
                err_obj.insert("status".into(), JsValue::Number(f64::from(status)));
                err_obj.insert("message".into(), JsValue::String(msg));
                Ok(JsValue::Object(Rc::new(RefCell::new(err_obj))))
            }
            NativeFn::ReqReject => {
                let (status, msg) = parse_status_and_message(&args);
                Err(JsError::Rejected {
                    status,
                    code: format!("ERR_{status}"),
                    message: msg,
                })
            }
            NativeFn::ReqInfo => {
                let msg = args.iter().map(js_to_string).collect::<Vec<_>>().join(" ");
                self.console.push(ConsoleLevel::Info, msg);
                Ok(JsValue::Undefined)
            }
            NativeFn::ReqWarn => {
                let msg = args.iter().map(js_to_string).collect::<Vec<_>>().join(" ");
                self.console.push(ConsoleLevel::Warn, msg);
                Ok(JsValue::Undefined)
            }
            NativeFn::ReqReply => {
                let v = args.into_iter().next().unwrap_or(JsValue::Undefined);
                self.req_state.borrow_mut().reply = Some(v.clone());
                Ok(v)
            }
            NativeFn::UserIs => {
                let role = args.first().map(js_to_string).unwrap_or_default();
                Ok(JsValue::Bool(self.ctx.has_role(&role)))
            }
            NativeFn::Console(level) => {
                let msg = args.iter().map(js_to_string).collect::<Vec<_>>().join(" ");
                self.console.push(*level, msg);
                Ok(JsValue::Undefined)
            }
            NativeFn::CqlStart(kind) => {
                let mut b = CqlBuilder::new(*kind);
                match kind {
                    CqlKind::Select | CqlKind::Update | CqlKind::Delete => {
                        if let Some(ent) = args.first().and_then(extract_entity_name) {
                            b.entity = Some(ent);
                        }
                        if let Some(key) = args.get(1) {
                            b.filter = Some(FilterExpr::Eq("ID".into(), js_to_json(key)));
                        }
                    }
                    CqlKind::Insert => {
                        if let Some(first) = args.first() {
                            b.entries = extract_rows_from_js(first);
                        }
                    }
                }
                Ok(JsValue::Cql(Rc::new(RefCell::new(b))))
            }
            NativeFn::JsonStringify => {
                let v = args.first().map(js_to_json).unwrap_or(Value::Null);
                let pretty = args
                    .get(2)
                    .is_some_and(|s| !matches!(s, JsValue::Undefined | JsValue::Null));
                let s = if pretty {
                    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "null".into())
                } else {
                    serde_json::to_string(&v).unwrap_or_else(|_| "null".into())
                };
                Ok(JsValue::String(s))
            }
            NativeFn::JsonParse => {
                let s = args.first().map(js_to_string).unwrap_or_default();
                let v: Value = serde_json::from_str(&s)
                    .map_err(|e| JsError::Runtime(format!("JSON.parse error: {e}")))?;
                Ok(json_to_js(&v))
            }
            NativeFn::ObjectKeys => {
                let keys = match args.first() {
                    Some(JsValue::Object(m)) => m
                        .borrow()
                        .keys()
                        .map(|k| JsValue::String(k.clone()))
                        .collect(),
                    _ => Vec::new(),
                };
                Ok(JsValue::Array(Rc::new(RefCell::new(keys))))
            }
            NativeFn::ObjectValues => {
                let vals = match args.first() {
                    Some(JsValue::Object(m)) => m.borrow().values().cloned().collect(),
                    _ => Vec::new(),
                };
                Ok(JsValue::Array(Rc::new(RefCell::new(vals))))
            }
            NativeFn::ObjectEntries => {
                let pairs = match args.first() {
                    Some(JsValue::Object(m)) => m
                        .borrow()
                        .iter()
                        .map(|(k, v)| {
                            JsValue::Array(Rc::new(RefCell::new(vec![
                                JsValue::String(k.clone()),
                                v.clone(),
                            ])))
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Ok(JsValue::Array(Rc::new(RefCell::new(pairs))))
            }
            NativeFn::ObjectAssign => {
                let target = args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                if let JsValue::Object(tmap) = &target {
                    for src in args.iter().skip(1) {
                        if let JsValue::Object(smap) = src {
                            for (k, v) in smap.borrow().iter() {
                                tmap.borrow_mut().insert(k.clone(), v.clone());
                            }
                        }
                    }
                }
                Ok(target)
            }
            NativeFn::ObjectFromEntries => {
                let mut map = BTreeMap::new();
                if let Some(JsValue::Array(arr)) = args.first() {
                    for item in arr.borrow().iter() {
                        if let JsValue::Array(pair) = item {
                            let pb = pair.borrow();
                            if pb.len() >= 2 {
                                map.insert(js_to_string(&pb[0]), pb[1].clone());
                            }
                        }
                    }
                }
                Ok(JsValue::Object(Rc::new(RefCell::new(map))))
            }
            NativeFn::ArrayIsArray => Ok(JsValue::Bool(matches!(
                args.first(),
                Some(JsValue::Array(_))
            ))),
            NativeFn::MathFn(name) => {
                let nums: Vec<f64> = args.iter().map(to_number).collect();
                let x = nums.first().copied().unwrap_or(0.0);
                let out = match *name {
                    "round" => x.round(),
                    "floor" => x.floor(),
                    "ceil" => x.ceil(),
                    "abs" => x.abs(),
                    "trunc" => x.trunc(),
                    "sqrt" => x.sqrt(),
                    "pow" => x.powf(nums.get(1).copied().unwrap_or(1.0)),
                    "max" => nums.into_iter().fold(f64::NEG_INFINITY, f64::max),
                    "min" => nums.into_iter().fold(f64::INFINITY, f64::min),
                    "sin" => x.sin(),
                    "cos" => x.cos(),
                    "tan" => x.tan(),
                    "asin" => x.asin(),
                    "acos" => x.acos(),
                    "atan" => x.atan(),
                    "atan2" => x.atan2(nums.get(1).copied().unwrap_or(0.0)),
                    "log" => x.ln(),
                    "log10" => x.log10(),
                    "exp" => x.exp(),
                    "sign" => {
                        if x > 0.0 {
                            1.0
                        } else if x < 0.0 {
                            -1.0
                        } else {
                            0.0
                        }
                    }
                    _ => x,
                };
                Ok(JsValue::Number(out))
            }
            NativeFn::GlobalNumber => {
                Ok(JsValue::Number(args.first().map(to_number).unwrap_or(0.0)))
            }
            NativeFn::GlobalString => Ok(JsValue::String(
                args.first().map(js_to_string).unwrap_or_default(),
            )),
            NativeFn::GlobalBoolean => Ok(JsValue::Bool(args.first().is_some_and(is_truthy))),
            NativeFn::GlobalParseInt => {
                let s = args.first().map(js_to_string).unwrap_or_default();
                let radix = args
                    .get(1)
                    .map(|v| to_number(v) as u32)
                    .filter(|&r| (2..=36).contains(&r))
                    .unwrap_or(10);
                let trimmed = s.trim();
                let parsed = i64::from_str_radix(trimmed, radix)
                    .map(|i| i as f64)
                    .unwrap_or(f64::NAN);
                Ok(JsValue::Number(parsed))
            }
            NativeFn::GlobalParseFloat => {
                let s = args.first().map(js_to_string).unwrap_or_default();
                Ok(JsValue::Number(s.trim().parse::<f64>().unwrap_or(f64::NAN)))
            }
            NativeFn::GlobalIsNaN => Ok(JsValue::Bool(
                args.first().map(to_number).unwrap_or(f64::NAN).is_nan(),
            )),
            NativeFn::GlobalIsFinite => Ok(JsValue::Bool(
                args.first().map(to_number).unwrap_or(f64::NAN).is_finite(),
            )),
            NativeFn::GlobalError => {
                let msg = args.first().map(js_to_string).unwrap_or_default();
                let mut e = BTreeMap::new();
                e.insert("name".into(), JsValue::String("Error".into()));
                e.insert("message".into(), JsValue::String(msg));
                Ok(JsValue::Object(Rc::new(RefCell::new(e))))
            }
            NativeFn::DateNow => Ok(JsValue::Number(1_798_761_600_000.0)), // 2027-01-01T00:00:00Z deterministic
            NativeFn::DateIso => {
                let d = self.ctx.date.as_deref().unwrap_or("2027-01-01");
                Ok(JsValue::String(format!("{d}T00:00:00.000Z")))
            }
            NativeFn::CqlMethod | NativeFn::RemoteMethod => Ok(JsValue::Undefined),
        }
    }

    fn register_handler(&mut self, phase: HandlerPhase, args: Vec<JsValue>) {
        if args.len() < 2 {
            return;
        }
        let events = extract_string_list(&args[0]);
        let (entities, handler) = if args.len() == 2 {
            (Vec::new(), args[1].clone())
        } else {
            (extract_string_list(&args[1]), args[2].clone())
        };
        self.handlers.push(RegisteredHandler {
            phase,
            events,
            entities,
            handler,
        });
    }

    // -----------------------------------------------------------------------
    // CQL Fluent Builder Methods & Execution
    // -----------------------------------------------------------------------

    fn call_cql_method(
        &mut self,
        builder_rc: &Rc<RefCell<CqlBuilder>>,
        method: &str,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        let mut b = builder_rc.borrow().clone();
        match method {
            "from" | "into" | "entity" => {
                if let Some(ent) = args.first().and_then(extract_entity_name) {
                    b.entity = Some(ent);
                }
                if let Some(key) = args.get(1) {
                    b.filter = Some(FilterExpr::Eq("ID".into(), js_to_json(key)));
                }
            }
            "one" => {
                b.one = true;
                if let Some(ent) = args.first().and_then(extract_entity_name) {
                    b.entity = Some(ent);
                }
                if let Some(key) = args.get(1) {
                    b.filter = Some(FilterExpr::Eq("ID".into(), js_to_json(key)));
                }
            }
            "where" => {
                if let Some(first) = args.first() {
                    if let JsValue::Object(map) = first {
                        let mut m = BTreeMap::new();
                        for (k, v) in map.borrow().iter() {
                            m.insert(k.clone(), js_to_json(v));
                        }
                        let new_f = FilterExpr::MapMatch(m);
                        b.filter = Some(match b.filter.take() {
                            Some(prev) => FilterExpr::And(Box::new(prev), Box::new(new_f)),
                            None => new_f,
                        });
                    } else if args.len() >= 2 {
                        let lhs = js_to_string(first);
                        let rhs = js_to_json(&args[1]);
                        let field = lhs.split_whitespace().next().unwrap_or(&lhs).to_owned();
                        let new_f = if lhs.contains(">=") {
                            FilterExpr::Ge(field, rhs)
                        } else if lhs.contains("<=") {
                            FilterExpr::Le(field, rhs)
                        } else if lhs.contains("!=") || lhs.contains("<>") {
                            FilterExpr::Ne(field, rhs)
                        } else if lhs.contains('>') {
                            FilterExpr::Gt(field, rhs)
                        } else if lhs.contains('<') {
                            FilterExpr::Lt(field, rhs)
                        } else {
                            FilterExpr::Eq(field, rhs)
                        };
                        b.filter = Some(match b.filter.take() {
                            Some(prev) => FilterExpr::And(Box::new(prev), Box::new(new_f)),
                            None => new_f,
                        });
                    }
                }
            }
            "columns" => {
                for a in &args {
                    if let JsValue::Closure(_) = a {
                        let prev = std::mem::take(&mut self.collected_cql_cols);
                        let _ = self.call_value(
                            a,
                            &JsValue::Undefined,
                            vec![JsValue::Native(NativeFn::CqlColumnProxy)],
                        )?;
                        let collected = std::mem::replace(&mut self.collected_cql_cols, prev);
                        for col in collected {
                            let clean = if col == ".*" { "*".to_owned() } else { col };
                            b.columns.push(clean);
                        }
                    } else {
                        for col in extract_string_list(a) {
                            let clean = if col == ".*" { "*".to_owned() } else { col };
                            b.columns.push(clean);
                        }
                    }
                }
            }
            "orderBy" => {
                for a in &args {
                    for item in extract_string_list(a) {
                        let trimmed = item.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let lower = trimmed.to_ascii_lowercase();
                        let (field, desc) = if let Some(prefix) = lower.strip_suffix(" desc") {
                            (trimmed[..prefix.len()].trim().to_owned(), true)
                        } else if let Some(prefix) = lower.strip_suffix(" asc") {
                            (trimmed[..prefix.len()].trim().to_owned(), false)
                        } else {
                            (trimmed.to_owned(), false)
                        };
                        b.order_by.push(OrderBy {
                            field,
                            descending: desc,
                        });
                    }
                }
            }
            "limit" => {
                if let Some(n) = args.first() {
                    b.limit = Some(to_number(n).max(0.0) as usize);
                }
                if let Some(off) = args.get(1) {
                    b.offset = Some(to_number(off).max(0.0) as usize);
                }
            }
            "entries" => {
                for a in &args {
                    b.entries.extend(extract_rows_from_js(a));
                }
            }
            "set" | "with" => {
                if let Some(JsValue::Object(map)) = args.first() {
                    for (k, v) in map.borrow().iter() {
                        if let JsValue::Object(op_map) = v {
                            let ob = op_map.borrow();
                            if let Some(sub_v) = ob.get("-=") {
                                b.patch.insert(k.clone(), UpdateOp::Sub(to_number(sub_v)));
                                continue;
                            }
                            if let Some(add_v) = ob.get("+=") {
                                b.patch.insert(k.clone(), UpdateOp::Add(to_number(add_v)));
                                continue;
                            }
                        }
                        b.patch.insert(k.clone(), UpdateOp::Set(js_to_json(v)));
                    }
                }
            }
            "then" => {
                // Allow Promise-style `.then(cb)` on CQL queries
                let res = self.execute_cql(&b)?;
                if let Some(cb) = args.first() {
                    return self.call_value(cb, &JsValue::Undefined, vec![res]);
                }
                return Ok(res);
            }
            _ => {}
        }
        Ok(JsValue::Cql(Rc::new(RefCell::new(b))))
    }

    fn execute_cql(&mut self, b: &CqlBuilder) -> Result<JsValue, JsError> {
        let entity = b
            .entity
            .as_deref()
            .ok_or_else(|| JsError::Runtime("CQL query is missing target entity".to_owned()))?;
        let user = self.ctx.effective_user().to_owned();
        let date = self
            .ctx
            .date
            .clone()
            .unwrap_or_else(|| "2027-01-01".to_owned());

        match b.kind {
            CqlKind::Select => {
                let query = CqlSelect {
                    filter: b.filter.clone(),
                    columns: b.columns.clone(),
                    order_by: b.order_by.clone(),
                    limit: if b.one { Some(1) } else { b.limit },
                    offset: b.offset,
                    expand: Vec::new(),
                    locale: self.ctx.locale.clone(),
                };
                let rows = self
                    .db
                    .select(entity, self.model, &query)
                    .map_err(db_err_to_js)?;
                if b.one {
                    if let Some(first) = rows.into_iter().next() {
                        Ok(json_to_js(&Value::Object(first.into_iter().collect())))
                    } else {
                        Ok(JsValue::Undefined)
                    }
                } else {
                    let arr: Vec<JsValue> = rows
                        .into_iter()
                        .map(|r| json_to_js(&Value::Object(r.into_iter().collect())))
                        .collect();
                    Ok(JsValue::Array(Rc::new(RefCell::new(arr))))
                }
            }
            CqlKind::Insert => {
                let inserted = self
                    .db
                    .insert(entity, self.model, b.entries.clone(), &user, &date)
                    .map_err(db_err_to_js)?;
                if inserted.len() == 1 {
                    Ok(json_to_js(&Value::Object(
                        inserted[0].clone().into_iter().collect(),
                    )))
                } else {
                    let arr = inserted
                        .into_iter()
                        .map(|r| json_to_js(&Value::Object(r.into_iter().collect())))
                        .collect();
                    Ok(JsValue::Array(Rc::new(RefCell::new(arr))))
                }
            }
            CqlKind::Update => {
                let count = self
                    .db
                    .update(entity, b.filter.as_ref(), &b.patch)
                    .map_err(db_err_to_js)?;
                Ok(JsValue::Number(count as f64))
            }
            CqlKind::Delete => {
                let count = self
                    .db
                    .delete(entity, b.filter.as_ref())
                    .map_err(db_err_to_js)?;
                Ok(JsValue::Number(count as f64))
            }
        }
    }

    // -----------------------------------------------------------------------
    // Remote Service (`cds.connect.to(...)`) via `VirtualMeshHandler`
    // -----------------------------------------------------------------------

    fn call_remote_method(
        &mut self,
        destination: &str,
        method: &str,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        let (http_method, path, body_val, extra_headers) = match method {
            "get" => (
                "GET".to_owned(),
                args.first().map(js_to_string).unwrap_or_else(|| "/".into()),
                None,
                BTreeMap::new(),
            ),
            "post" => (
                "POST".to_owned(),
                args.first().map(js_to_string).unwrap_or_else(|| "/".into()),
                args.get(1).map(js_to_json),
                BTreeMap::new(),
            ),
            "patch" => (
                "PATCH".to_owned(),
                args.first().map(js_to_string).unwrap_or_else(|| "/".into()),
                args.get(1).map(js_to_json),
                BTreeMap::new(),
            ),
            "put" => (
                "PUT".to_owned(),
                args.first().map(js_to_string).unwrap_or_else(|| "/".into()),
                args.get(1).map(js_to_json),
                BTreeMap::new(),
            ),
            "delete" => (
                "DELETE".to_owned(),
                args.first().map(js_to_string).unwrap_or_else(|| "/".into()),
                None,
                BTreeMap::new(),
            ),
            "send" | "tx" => {
                if let Some(JsValue::Object(cfg)) = args.first() {
                    let cb = cfg.borrow();
                    let m = cb
                        .get("method")
                        .map(js_to_string)
                        .unwrap_or_else(|| "GET".into())
                        .to_ascii_uppercase();
                    let p = cb
                        .get("path")
                        .or_else(|| cb.get("url"))
                        .map(js_to_string)
                        .unwrap_or_else(|| "/".into());
                    let data = cb.get("data").or_else(|| cb.get("body")).map(js_to_json);
                    let mut hdrs = BTreeMap::new();
                    if let Some(JsValue::Object(h)) = cb.get("headers") {
                        for (k, v) in h.borrow().iter() {
                            hdrs.insert(k.clone(), js_to_string(v));
                        }
                    }
                    (m, p, data, hdrs)
                } else {
                    let m = args
                        .first()
                        .map(js_to_string)
                        .unwrap_or_else(|| "GET".into())
                        .to_ascii_uppercase();
                    let p = args.get(1).map(js_to_string).unwrap_or_else(|| "/".into());
                    let data = args.get(2).map(js_to_json);
                    (m, p, data, BTreeMap::new())
                }
            }
            "run" => {
                if let Some(JsValue::Cql(b)) = args.first() {
                    let ent = b.borrow().entity.clone().unwrap_or_default();
                    ("GET".to_owned(), format!("/{ent}"), None, BTreeMap::new())
                } else {
                    ("GET".to_owned(), "/".to_owned(), None, BTreeMap::new())
                }
            }
            _ => {
                return Err(JsError::Runtime(format!(
                    "Unsupported method '{method}' on remote CAP service '{destination}'"
                )));
            }
        };

        let Some(mesh) = self.mesh.as_deref_mut() else {
            return Err(JsError::Runtime(format!(
                "Remote destination '{destination}' is not connected (no VirtualMeshHandler attached)"
            )));
        };

        let req = VirtualHttpRequest {
            method: http_method,
            path,
            headers: extra_headers,
            query: BTreeMap::new(),
            body: body_val.map(|v| serde_json::to_string(&v).unwrap_or_default()),
            user: self.ctx.user.clone(),
            roles: self.ctx.roles.clone(),
            scopes: self.ctx.scopes.clone(),
        };

        let resp = mesh.dispatch(destination, req);
        if resp.status >= 400 {
            return Err(JsError::Rejected {
                status: resp.status,
                code: "REMOTE_SERVICE_ERROR".to_owned(),
                message: resp.body,
            });
        }
        if let Some(j) = resp.json {
            Ok(json_to_js(&j))
        } else if let Ok(j) = serde_json::from_str::<Value>(&resp.body) {
            Ok(json_to_js(&j))
        } else {
            Ok(JsValue::String(resp.body))
        }
    }

    // -----------------------------------------------------------------------
    // Array Built-in Methods (fuel-metered)
    // -----------------------------------------------------------------------

    fn call_array_method(
        &mut self,
        arr: &Rc<RefCell<Vec<JsValue>>>,
        method: &str,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        match method {
            "push" => {
                let mut a = arr.borrow_mut();
                for v in args {
                    a.push(v);
                }
                Ok(JsValue::Number(a.len() as f64))
            }
            "pop" => Ok(arr.borrow_mut().pop().unwrap_or(JsValue::Undefined)),
            "shift" => {
                let mut a = arr.borrow_mut();
                if a.is_empty() {
                    Ok(JsValue::Undefined)
                } else {
                    Ok(a.remove(0))
                }
            }
            "unshift" => {
                let mut a = arr.borrow_mut();
                for (i, v) in args.into_iter().enumerate() {
                    a.insert(i, v);
                }
                Ok(JsValue::Number(a.len() as f64))
            }
            "includes" => {
                let needle = args.first().cloned().unwrap_or(JsValue::Undefined);
                let found = arr.borrow().iter().any(|x| strict_eq(x, &needle));
                Ok(JsValue::Bool(found))
            }
            "indexOf" => {
                let needle = args.first().cloned().unwrap_or(JsValue::Undefined);
                let pos = arr
                    .borrow()
                    .iter()
                    .position(|x| strict_eq(x, &needle))
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                Ok(JsValue::Number(pos))
            }
            "join" => {
                let sep = args
                    .first()
                    .filter(|v| !matches!(v, JsValue::Undefined))
                    .map(js_to_string)
                    .unwrap_or_else(|| ",".to_owned());
                let joined = arr
                    .borrow()
                    .iter()
                    .map(|v| match v {
                        JsValue::Null | JsValue::Undefined => String::new(),
                        other => js_to_string(other),
                    })
                    .collect::<Vec<_>>()
                    .join(&sep);
                Ok(JsValue::String(joined))
            }
            "slice" => {
                let snapshot = arr.borrow().clone();
                let len = snapshot.len() as isize;
                let start = args
                    .first()
                    .filter(|v| !matches!(v, JsValue::Undefined))
                    .map(|v| normalize_slice_idx(to_number(v) as isize, len))
                    .unwrap_or(0);
                let end = args
                    .get(1)
                    .filter(|v| !matches!(v, JsValue::Undefined))
                    .map(|v| normalize_slice_idx(to_number(v) as isize, len))
                    .unwrap_or(snapshot.len());
                let sliced = if start < end {
                    snapshot[start..end].to_vec()
                } else {
                    Vec::new()
                };
                Ok(JsValue::Array(Rc::new(RefCell::new(sliced))))
            }
            "concat" => {
                let mut out = arr.borrow().clone();
                for a in args {
                    if let JsValue::Array(other) = a {
                        out.extend(other.borrow().iter().cloned());
                    } else {
                        out.push(a);
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out))))
            }
            "reverse" => {
                arr.borrow_mut().reverse();
                Ok(JsValue::Array(Rc::clone(arr)))
            }
            "flat" => {
                let mut out = Vec::new();
                for item in arr.borrow().iter() {
                    if let JsValue::Array(inner) = item {
                        out.extend(inner.borrow().iter().cloned());
                    } else {
                        out.push(item.clone());
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out))))
            }
            "map" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                let mut out = Vec::with_capacity(snapshot.len());
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    let v = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item, JsValue::Number(i as f64)],
                    )?;
                    out.push(v);
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out))))
            }
            "filter" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                let mut out = Vec::new();
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    let keep = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item.clone(), JsValue::Number(i as f64)],
                    )?;
                    if is_truthy(&keep) {
                        out.push(item);
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out))))
            }
            "find" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    let ok = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item.clone(), JsValue::Number(i as f64)],
                    )?;
                    if is_truthy(&ok) {
                        return Ok(item);
                    }
                }
                Ok(JsValue::Undefined)
            }
            "findIndex" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    let ok = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item, JsValue::Number(i as f64)],
                    )?;
                    if is_truthy(&ok) {
                        return Ok(JsValue::Number(i as f64));
                    }
                }
                Ok(JsValue::Number(-1.0))
            }
            "some" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    let ok = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item, JsValue::Number(i as f64)],
                    )?;
                    if is_truthy(&ok) {
                        return Ok(JsValue::Bool(true));
                    }
                }
                Ok(JsValue::Bool(false))
            }
            "every" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    let ok = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item, JsValue::Number(i as f64)],
                    )?;
                    if !is_truthy(&ok) {
                        return Ok(JsValue::Bool(false));
                    }
                }
                Ok(JsValue::Bool(true))
            }
            "forEach" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                for (i, item) in snapshot.into_iter().enumerate() {
                    self.fuel.consume(1)?;
                    self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![item, JsValue::Number(i as f64)],
                    )?;
                }
                Ok(JsValue::Undefined)
            }
            "reduce" => {
                let cb = args.first().cloned().unwrap_or(JsValue::Undefined);
                let snapshot = arr.borrow().clone();
                let mut iter = snapshot.into_iter().enumerate();
                let mut acc = if let Some(init) = args.get(1) {
                    init.clone()
                } else if let Some((_, first)) = iter.next() {
                    first
                } else {
                    return Ok(JsValue::Undefined);
                };
                for (i, item) in iter {
                    self.fuel.consume(1)?;
                    acc = self.call_value(
                        &cb,
                        &JsValue::Undefined,
                        vec![acc, item, JsValue::Number(i as f64)],
                    )?;
                }
                Ok(acc)
            }
            "sort" => {
                let mut items = arr.borrow().clone();
                if let Some(cmp_fn) = args.first().filter(|v| !matches!(v, JsValue::Undefined)) {
                    // Insertion sort so comparator errors/fuel propagate cleanly
                    for i in 1..items.len() {
                        let mut j = i;
                        while j > 0 {
                            self.fuel.consume(1)?;
                            let res = self.call_value(
                                cmp_fn,
                                &JsValue::Undefined,
                                vec![items[j - 1].clone(), items[j].clone()],
                            )?;
                            if to_number(&res) > 0.0 {
                                items.swap(j - 1, j);
                                j -= 1;
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    items.sort_by_key(js_to_string);
                }
                *arr.borrow_mut() = items;
                Ok(JsValue::Array(Rc::clone(arr)))
            }
            _ => Err(JsError::Runtime(format!("Unknown array method '{method}'"))),
        }
    }

    // -----------------------------------------------------------------------
    // CAP Async Messaging (`this.emit`, `messaging.on`, `CloudEvent`)
    // -----------------------------------------------------------------------

    fn handle_emit_event(&mut self, args: Vec<JsValue>) -> Result<JsValue, JsError> {
        let (event_name, payload_val, headers_val) = match args.first() {
            Some(JsValue::Object(obj)) if args.len() == 1 => {
                let b = obj.borrow();
                let ev = b
                    .get("event")
                    .or_else(|| b.get("type"))
                    .map(js_to_string)
                    .unwrap_or_else(|| "event".into());
                let data = b
                    .get("data")
                    .cloned()
                    .unwrap_or(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                let hdrs = b
                    .get("headers")
                    .cloned()
                    .unwrap_or(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                (ev, data, hdrs)
            }
            _ => {
                let ev = args
                    .first()
                    .map(js_to_string)
                    .unwrap_or_else(|| "event".into());
                let data = args
                    .get(1)
                    .cloned()
                    .unwrap_or(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                let hdrs = args
                    .get(2)
                    .cloned()
                    .unwrap_or(JsValue::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                (ev, data, hdrs)
            }
        };

        let seq = self.next_event_seq;
        self.next_event_seq += 1;
        let id = format!("evt-{seq:04}");
        let source = format!("/cap/{}", self.service_name);
        let event_type = if event_name.contains('.') {
            event_name.clone()
        } else {
            format!("sap.cap.{}.{}", self.service_name, event_name)
        };
        let topic = if event_name.contains('/') {
            event_name.clone()
        } else {
            format!("cap/{}/{}", service_slug(&self.service_name), event_name)
        };
        let data_json = js_to_json(&payload_val);
        let mut ce = CloudEvent::new(
            id.clone(),
            source.clone(),
            event_type.clone(),
            topic.clone(),
            data_json,
        );
        if let JsValue::Object(hm) = &headers_val {
            for (k, v) in hm.borrow().iter() {
                ce.extensions.insert(k.clone(), js_to_json(v));
            }
        }
        self.emitted_events.push(ce);

        // Dispatch to matching intra-workspace `messaging.on(...)` handlers
        let matched: Vec<JsValue> = self
            .messaging_handlers
            .iter()
            .filter(|(pat, _)| messaging_pattern_matches(pat, &event_name, &event_type, &topic))
            .map(|(_, h)| h.clone())
            .collect();

        if !matched.is_empty() {
            let mut msg_map = BTreeMap::new();
            msg_map.insert("event".into(), JsValue::String(event_name));
            msg_map.insert("data".into(), payload_val);
            msg_map.insert("headers".into(), headers_val);
            msg_map.insert("id".into(), JsValue::String(id));
            msg_map.insert("source".into(), JsValue::String(source));
            msg_map.insert("type".into(), JsValue::String(event_type));
            msg_map.insert("topic".into(), JsValue::String(topic));
            let msg_obj = JsValue::Object(Rc::new(RefCell::new(msg_map)));
            let srv = self.service_obj.clone();
            for h in matched {
                self.fuel.consume(1)?;
                self.call_value(&h, &srv, vec![msg_obj.clone()])?;
            }
        }

        Ok(JsValue::Undefined)
    }

    // -----------------------------------------------------------------------
    // `@sap-ai-sdk/orchestration` Shim
    // -----------------------------------------------------------------------

    fn call_orchestration_chat_completion(
        &mut self,
        this_val: &JsValue,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        let cfg_json = match this_val {
            JsValue::Object(m) => m
                .borrow()
                .get("__config")
                .map(js_to_json)
                .unwrap_or_else(|| json!({})),
            _ => json!({}),
        };
        let opts_json = args.first().map(js_to_json).unwrap_or_else(|| json!({}));

        let model_name = cfg_json
            .pointer("/llm/model_name")
            .or_else(|| cfg_json.pointer("/llm/name"))
            .or_else(|| cfg_json.pointer("/promptTemplating/model/name"))
            .and_then(Value::as_str)
            .unwrap_or("gpt-4o")
            .to_owned();

        let input_params = opts_json
            .get("inputParams")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        // Build prompt text from template + runtime messages
        let mut rendered_messages: Vec<String> = Vec::new();
        let template_arr = cfg_json
            .pointer("/templating/template")
            .or_else(|| cfg_json.pointer("/promptTemplating/prompt/template"))
            .and_then(Value::as_array);
        if let Some(tarr) = template_arr {
            for msg in tarr {
                if let Some(c) = msg.get("content").and_then(Value::as_str) {
                    rendered_messages.push(substitute_template_params(c, &input_params));
                }
            }
        } else if let Some(tstr) = cfg_json
            .pointer("/templating/template")
            .and_then(Value::as_str)
        {
            rendered_messages.push(substitute_template_params(tstr, &input_params));
        }

        if let Some(msgs) = opts_json.get("messages").and_then(Value::as_array) {
            for msg in msgs {
                if let Some(c) = msg.get("content").and_then(Value::as_str) {
                    rendered_messages.push(substitute_template_params(c, &input_params));
                }
            }
        }

        if rendered_messages.is_empty() && !input_params.is_empty() {
            let joined = input_params
                .iter()
                .map(|(k, v)| format!("{k}={}", json_val_to_str(v)))
                .collect::<Vec<_>>()
                .join(", ");
            rendered_messages.push(joined);
        }

        let raw_prompt = rendered_messages.join("\n");

        // 1. PII Masking via `sap_playground_core::mask_pii`
        let has_masking = cfg_json.get("masking").is_some_and(|v| !v.is_null());
        let masking_result = if has_masking {
            let enabled = extract_masking_entities(&cfg_json["masking"]);
            Some(mask_pii(&raw_prompt, &enabled))
        } else {
            None
        };
        let effective_prompt = masking_result
            .as_ref()
            .map(|r| r.masked_text.clone())
            .unwrap_or_else(|| raw_prompt.clone());

        // 2. Content Filtering via `sap_playground_core::evaluate_content_filter`
        let has_filtering = cfg_json.get("filtering").is_some_and(|v| !v.is_null());
        let (filter_passed, violations) = if has_filtering {
            let threshold = extract_filter_threshold(&cfg_json["filtering"]);
            let (p1, v1) = evaluate_content_filter(&effective_prompt, threshold);
            if !p1 {
                (p1, v1)
            } else {
                evaluate_content_filter(&raw_prompt, threshold)
            }
        } else {
            (true, Vec::new())
        };

        let (finish_reason, content) = if !filter_passed {
            (
                "content_filter".to_owned(),
                format!(
                    "[Blocked by SAP Business AI Platform content filter: {}]",
                    violations.join(", ")
                ),
            )
        } else {
            (
                "stop".to_owned(),
                format!(
                    "[{model_name}] SAP Business AI Platform Orchestration response for: {effective_prompt}"
                ),
            )
        };

        let prompt_tokens = (effective_prompt.split_whitespace().count().max(1) * 2) as i64;
        let completion_tokens = (content.split_whitespace().count().max(1) * 2) as i64;
        let usage_json = json!({
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens
        });

        let mut module_results = Map::new();
        if let Some(mr) = masking_result {
            module_results.insert(
                "input_masking".into(),
                json!({
                    "message": if mr.entities.is_empty() { "No PII detected" } else { "Input masked" },
                    "data": {
                        "masked_template": mr.masked_text,
                        "entities": mr.entities
                    }
                }),
            );
        }
        if has_filtering {
            module_results.insert(
                "input_filtering".into(),
                json!({
                    "message": if filter_passed { "Input passed content filter" } else { "Content filtered" },
                    "passed": filter_passed,
                    "violations": violations
                }),
            );
        }
        module_results.insert(
            "llm".into(),
            json!({
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": content },
                    "finish_reason": finish_reason
                }],
                "usage": usage_json
            }),
        );

        let data_json = json!({
            "module_results": Value::Object(module_results),
            "orchestration_result": {
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": content },
                    "finish_reason": finish_reason
                }],
                "usage": usage_json
            }
        });

        let mut resp_map = BTreeMap::new();
        resp_map.insert("__content".into(), JsValue::String(content));
        resp_map.insert("__usage".into(), json_to_js(&usage_json));
        resp_map.insert("__finish_reason".into(), JsValue::String(finish_reason));
        resp_map.insert("data".into(), json_to_js(&data_json));
        resp_map.insert(
            "getContent".into(),
            JsValue::Native(NativeFn::OrchestrationRespMethod("getContent")),
        );
        resp_map.insert(
            "getTokenUsage".into(),
            JsValue::Native(NativeFn::OrchestrationRespMethod("getTokenUsage")),
        );
        resp_map.insert(
            "getFinishReason".into(),
            JsValue::Native(NativeFn::OrchestrationRespMethod("getFinishReason")),
        );
        Ok(JsValue::Object(Rc::new(RefCell::new(resp_map))))
    }

    // -----------------------------------------------------------------------
    // `@sap-cloud-sdk/http-client` Shim (`executeHttpRequest`)
    // -----------------------------------------------------------------------

    fn call_cloud_sdk_http_request(&mut self, args: Vec<JsValue>) -> Result<JsValue, JsError> {
        let dest_val = args.first().map(js_to_json).unwrap_or(Value::Null);
        let destination = match &dest_val {
            Value::String(s) => s.clone(),
            Value::Object(m) => m
                .get("destinationName")
                .or_else(|| m.get("name"))
                .or_else(|| m.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned(),
            _ => "default".to_owned(),
        };

        let req_cfg = args.get(1).map(js_to_json).unwrap_or_else(|| json!({}));
        let method = req_cfg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let path = req_cfg
            .get("url")
            .or_else(|| req_cfg.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("/")
            .to_owned();
        let mut headers = BTreeMap::new();
        if let Some(Value::Object(hm)) = req_cfg.get("headers") {
            for (k, v) in hm {
                headers.insert(k.clone(), json_val_to_str(v));
            }
        }
        let mut query = BTreeMap::new();
        if let Some(Value::Object(qm)) = req_cfg.get("params") {
            for (k, v) in qm {
                query.insert(k.clone(), json_val_to_str(v));
            }
        }
        let body = req_cfg
            .get("data")
            .or_else(|| req_cfg.get("body"))
            .map(|v| {
                if let Some(s) = v.as_str() {
                    s.to_owned()
                } else {
                    serde_json::to_string(v).unwrap_or_default()
                }
            });

        let Some(mesh) = self.mesh.as_deref_mut() else {
            return Err(JsError::Runtime(format!(
                "SAP Cloud SDK destination '{destination}' is not connected on SAP Business AI Platform (no VirtualMeshHandler attached)"
            )));
        };

        let vreq = VirtualHttpRequest {
            method,
            path,
            headers,
            query,
            body,
            user: self.ctx.user.clone(),
            roles: self.ctx.roles.clone(),
            scopes: self.ctx.scopes.clone(),
        };
        let resp = mesh.dispatch(&destination, vreq);
        let data = if let Some(j) = resp.json {
            json_to_js(&j)
        } else if let Ok(j) = serde_json::from_str::<Value>(&resp.body) {
            json_to_js(&j)
        } else {
            JsValue::String(resp.body)
        };
        let mut hdrs_js = BTreeMap::new();
        for (k, v) in resp.headers {
            hdrs_js.insert(k, JsValue::String(v));
        }
        let mut out = BTreeMap::new();
        out.insert("status".into(), JsValue::Number(f64::from(resp.status)));
        out.insert(
            "headers".into(),
            JsValue::Object(Rc::new(RefCell::new(hdrs_js))),
        );
        out.insert("data".into(), data);
        Ok(JsValue::Object(Rc::new(RefCell::new(out))))
    }

    // -----------------------------------------------------------------------
    // `langgraph` / `@langchain/langgraph` (`StateGraph`) Shim
    // -----------------------------------------------------------------------

    fn call_state_graph_method(
        &mut self,
        this_val: &JsValue,
        method: &str,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        let JsValue::Object(gmap) = this_val else {
            return Ok(JsValue::Undefined);
        };
        match method {
            "addNode" => {
                if args.len() >= 2 {
                    let name = js_to_string(&args[0]);
                    let func = args[1].clone();
                    if let Some(JsValue::Object(nodes)) = gmap.borrow().get("__nodes").cloned() {
                        nodes.borrow_mut().insert(name.clone(), func);
                    }
                    let mut gb = gmap.borrow_mut();
                    if matches!(gb.get("__entry"), Some(JsValue::Undefined) | None) {
                        gb.insert("__entry".into(), JsValue::String(name));
                    }
                }
                Ok(this_val.clone())
            }
            "addEdge" => {
                if args.len() >= 2 {
                    let from = js_to_string(&args[0]);
                    let to = js_to_string(&args[1]);
                    if from == "__start__" {
                        gmap.borrow_mut()
                            .insert("__entry".into(), JsValue::String(to));
                    } else if let Some(JsValue::Object(edges)) =
                        gmap.borrow().get("__edges").cloned()
                    {
                        edges.borrow_mut().insert(from, JsValue::String(to));
                    }
                }
                Ok(this_val.clone())
            }
            "addConditionalEdges" => {
                if args.len() >= 2 {
                    let from = js_to_string(&args[0]);
                    let router = args[1].clone();
                    let path_map = args.get(2).cloned().unwrap_or(JsValue::Undefined);
                    let mut entry = BTreeMap::new();
                    entry.insert("router".into(), router);
                    entry.insert("map".into(), path_map);
                    if let Some(JsValue::Object(cedges)) = gmap.borrow().get("__condEdges").cloned()
                    {
                        cedges
                            .borrow_mut()
                            .insert(from, JsValue::Object(Rc::new(RefCell::new(entry))));
                    }
                }
                Ok(this_val.clone())
            }
            "setEntryPoint" => {
                if let Some(first) = args.first() {
                    gmap.borrow_mut()
                        .insert("__entry".into(), JsValue::String(js_to_string(first)));
                }
                Ok(this_val.clone())
            }
            "compile" => {
                let mut compiled = BTreeMap::new();
                compiled.insert("__graph".into(), this_val.clone());
                compiled.insert(
                    "invoke".into(),
                    JsValue::Native(NativeFn::StateGraphCompiledInvoke),
                );
                Ok(JsValue::Object(Rc::new(RefCell::new(compiled))))
            }
            _ => Ok(this_val.clone()),
        }
    }

    fn call_state_graph_invoke(
        &mut self,
        this_val: &JsValue,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        let JsValue::Object(cmap) = this_val else {
            return Ok(JsValue::Undefined);
        };
        let Some(JsValue::Object(gmap)) = cmap.borrow().get("__graph").cloned() else {
            return Ok(JsValue::Undefined);
        };

        let mut state_map = match args.first() {
            Some(JsValue::Object(m)) => m.borrow().clone(),
            _ => BTreeMap::new(),
        };
        let mut current = match gmap.borrow().get("__entry") {
            Some(JsValue::String(s)) => s.clone(),
            _ => return Ok(JsValue::Object(Rc::new(RefCell::new(state_map)))),
        };

        const MAX_GRAPH_STEPS: usize = 64;
        for _ in 0..MAX_GRAPH_STEPS {
            if current == "__end__" || current.is_empty() {
                break;
            }
            self.fuel.consume(1)?;

            let node_fn = match gmap.borrow().get("__nodes") {
                Some(JsValue::Object(nodes)) => nodes.borrow().get(&current).cloned(),
                _ => None,
            };
            let Some(func) = node_fn else {
                break;
            };
            let state_val = JsValue::Object(Rc::new(RefCell::new(state_map.clone())));
            let delta = self.call_value(&func, &JsValue::Undefined, vec![state_val])?;
            if let JsValue::Object(dm) = delta {
                for (k, v) in dm.borrow().iter() {
                    state_map.insert(k.clone(), v.clone());
                }
            }

            // Follow conditional edge first, then static edge
            let cond_edge = match gmap.borrow().get("__condEdges") {
                Some(JsValue::Object(ce)) => ce.borrow().get(&current).cloned(),
                _ => None,
            };
            if let Some(JsValue::Object(cobj)) = cond_edge {
                let router = cobj
                    .borrow()
                    .get("router")
                    .cloned()
                    .unwrap_or(JsValue::Undefined);
                let pmap = cobj
                    .borrow()
                    .get("map")
                    .cloned()
                    .unwrap_or(JsValue::Undefined);
                let state_val = JsValue::Object(Rc::new(RefCell::new(state_map.clone())));
                let route_key = js_to_string(&self.call_value(
                    &router,
                    &JsValue::Undefined,
                    vec![state_val],
                )?);
                if let JsValue::Object(pm) = pmap
                    && let Some(mapped) = pm.borrow().get(&route_key)
                {
                    current = js_to_string(mapped);
                } else {
                    current = route_key;
                }
                continue;
            }

            let next = match gmap.borrow().get("__edges") {
                Some(JsValue::Object(edges)) => edges.borrow().get(&current).map(js_to_string),
                _ => None,
            };
            match next {
                Some(n) => current = n,
                None => break,
            }
        }

        Ok(JsValue::Object(Rc::new(RefCell::new(state_map))))
    }

    // -----------------------------------------------------------------------
    // `@langchain/textsplitters` & `TextLoader` Shims
    // -----------------------------------------------------------------------

    fn call_text_splitter_method(
        &mut self,
        this_val: &JsValue,
        method: &str,
        args: Vec<JsValue>,
    ) -> Result<JsValue, JsError> {
        let (chunk_size, chunk_overlap) = match this_val {
            JsValue::Object(m) => {
                let b = m.borrow();
                let cs = b
                    .get("chunkSize")
                    .map(|v| (to_number(v) as usize).max(1))
                    .unwrap_or(1000);
                let co = b
                    .get("chunkOverlap")
                    .map(|v| (to_number(v) as usize).min(cs.saturating_sub(1)))
                    .unwrap_or(200.min(cs.saturating_sub(1)));
                (cs, co)
            }
            _ => (1000, 200),
        };

        match method {
            "splitText" => {
                let text = args.first().map(js_to_string).unwrap_or_default();
                let chunks = recursive_split_text(&text, chunk_size, chunk_overlap, self.fuel)?;
                Ok(JsValue::Array(Rc::new(RefCell::new(
                    chunks.into_iter().map(JsValue::String).collect(),
                ))))
            }
            "splitDocuments" => {
                let mut out_docs = Vec::new();
                if let Some(JsValue::Array(docs)) = args.first() {
                    let snapshot = docs.borrow().clone();
                    for doc in snapshot {
                        self.fuel.consume(1)?;
                        let (content, meta) = match &doc {
                            JsValue::Object(dm) => {
                                let b = dm.borrow();
                                let c = b
                                    .get("pageContent")
                                    .or_else(|| b.get("content"))
                                    .map(js_to_string)
                                    .unwrap_or_default();
                                let md = b
                                    .get("metadata")
                                    .map(js_to_json)
                                    .unwrap_or_else(|| json!({}));
                                (c, md)
                            }
                            other => (js_to_string(other), json!({})),
                        };
                        let chunks =
                            recursive_split_text(&content, chunk_size, chunk_overlap, self.fuel)?;
                        for (idx, chunk) in chunks.into_iter().enumerate() {
                            let mut chunk_meta = meta.as_object().cloned().unwrap_or_default();
                            chunk_meta.insert("chunkIndex".into(), json!(idx));
                            out_docs.push(json_to_js(&json!({
                                "pageContent": chunk,
                                "metadata": Value::Object(chunk_meta)
                            })));
                        }
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out_docs))))
            }
            "createDocuments" => {
                let mut out_docs = Vec::new();
                let metas: Vec<Value> = match args.get(1) {
                    Some(JsValue::Array(ma)) => ma.borrow().iter().map(js_to_json).collect(),
                    _ => Vec::new(),
                };
                if let Some(JsValue::Array(texts)) = args.first() {
                    let snapshot = texts.borrow().clone();
                    for (t_idx, t_val) in snapshot.into_iter().enumerate() {
                        self.fuel.consume(1)?;
                        let text = js_to_string(&t_val);
                        let base_meta = metas.get(t_idx).cloned().unwrap_or_else(|| json!({}));
                        let chunks =
                            recursive_split_text(&text, chunk_size, chunk_overlap, self.fuel)?;
                        for (c_idx, chunk) in chunks.into_iter().enumerate() {
                            let mut chunk_meta = base_meta.as_object().cloned().unwrap_or_default();
                            chunk_meta.insert("chunkIndex".into(), json!(c_idx));
                            out_docs.push(json_to_js(&json!({
                                "pageContent": chunk,
                                "metadata": Value::Object(chunk_meta)
                            })));
                        }
                    }
                }
                Ok(JsValue::Array(Rc::new(RefCell::new(out_docs))))
            }
            _ => Ok(JsValue::Array(Rc::new(RefCell::new(Vec::new())))),
        }
    }

    fn call_text_loader_load(&mut self, this_val: &JsValue) -> Result<JsValue, JsError> {
        self.fuel.consume(1)?;
        let raw_path = match this_val {
            JsValue::Object(m) => {
                let b = m.borrow();
                b.get("__path")
                    .or_else(|| b.get("filePathOrBlob"))
                    .map(js_to_string)
                    .unwrap_or_default()
            }
            _ => String::new(),
        };

        let mut candidates = Vec::new();
        let norm = normalize_posix_path(&raw_path);
        let stripped = norm.trim_start_matches('/').to_owned();
        candidates.push(stripped.clone());
        if let Some(cur) = self.current_file_stack.last() {
            let cur_dir = cur
                .replace('\\', "/")
                .rsplit_once('/')
                .map(|(d, _)| d.to_owned())
                .unwrap_or_default();
            if !cur_dir.is_empty() {
                let rel = normalize_posix_path(&format!("{cur_dir}/{raw_path}"));
                candidates.push(rel.trim_start_matches('/').to_owned());
            }
        }

        let mut found: Option<(String, String)> = None;
        for cand in &candidates {
            if let Some((k, v)) = self.db.find_workspace_file(cand) {
                found = Some((k.to_owned(), v.to_owned()));
                break;
            }
        }
        if found.is_none() {
            // Suffix / basename fallback across workspace files
            let needle = stripped.to_ascii_lowercase();
            let base = needle.rsplit('/').next().unwrap_or(&needle);
            if let Some((k, v)) = self.db.workspace_files().iter().find(|(k, _)| {
                let kl = k.to_ascii_lowercase();
                kl.ends_with(&needle) || kl.rsplit('/').next().unwrap_or(&kl) == base
            }) {
                found = Some((k.clone(), v.clone()));
            }
        }

        let Some((source, content)) = found else {
            return Err(JsError::Runtime(format!(
                "TextLoader: workspace file '{raw_path}' not found on SAP Business AI Platform"
            )));
        };

        Ok(json_to_js(&json!([{
            "pageContent": content,
            "metadata": { "source": source }
        }])))
    }

    // -----------------------------------------------------------------------
    // `cds.test()` Live HTTP Dispatcher
    // -----------------------------------------------------------------------

    fn call_cds_test_http(&mut self, method: &str, args: Vec<JsValue>) -> Result<JsValue, JsError> {
        let path = args
            .first()
            .map(js_to_string)
            .unwrap_or_else(|| "/".to_owned());

        let (body_val, cfg_val) = if matches!(method, "POST" | "PATCH" | "PUT") {
            (args.get(1), args.get(2))
        } else {
            (None, args.get(1))
        };

        let mut headers = BTreeMap::new();
        let mut query = BTreeMap::new();
        let mut req_user = self.ctx.user.clone();
        if let Some(JsValue::Object(cfg)) = cfg_val {
            let cb = cfg.borrow();
            if let Some(JsValue::Object(hm)) = cb.get("headers") {
                for (k, v) in hm.borrow().iter() {
                    headers.insert(k.clone(), js_to_string(v));
                }
            }
            if let Some(JsValue::Object(qm)) = cb.get("params") {
                for (k, v) in qm.borrow().iter() {
                    query.insert(k.clone(), js_to_string(v));
                }
            }
            if let Some(JsValue::Object(auth)) = cb.get("auth")
                && let Some(u) = auth.borrow().get("username")
            {
                req_user = Some(js_to_string(u));
            }
        }

        let body = body_val.map(|v| match v {
            JsValue::String(s) => s.clone(),
            other => serde_json::to_string(&js_to_json(other)).unwrap_or_default(),
        });

        let http_req = VirtualHttpRequest {
            method: method.to_owned(),
            path,
            headers,
            query,
            body,
            user: req_user,
            roles: self.ctx.roles.clone(),
            scopes: self.ctx.scopes.clone(),
        };

        let empty_bindings = BTreeMap::new();
        let bindings = self.js_bindings.unwrap_or(&empty_bindings);

        let resp = crate::odata::dispatch_odata_request_with_events(
            self.model,
            bindings,
            self.db,
            &http_req,
            self.ctx,
            self.fuel,
            self.console,
            self.mesh.as_deref_mut(),
            &mut self.emitted_events,
            0,
        );

        let data = if let Some(j) = resp.json {
            json_to_js(&j)
        } else if let Ok(j) = serde_json::from_str::<Value>(&resp.body) {
            json_to_js(&j)
        } else {
            JsValue::String(resp.body)
        };
        let mut hdrs_js = BTreeMap::new();
        for (k, v) in resp.headers {
            hdrs_js.insert(k, JsValue::String(v));
        }

        let mut res_obj = BTreeMap::new();
        res_obj.insert("status".into(), JsValue::Number(f64::from(resp.status)));
        res_obj.insert(
            "headers".into(),
            JsValue::Object(Rc::new(RefCell::new(hdrs_js))),
        );
        res_obj.insert("data".into(), data);
        Ok(JsValue::Object(Rc::new(RefCell::new(res_obj))))
    }

    // -----------------------------------------------------------------------
    // Public `cds.test()` & `cds repl` Execution Modes
    // -----------------------------------------------------------------------

    /// Execute a parsed `test/*.test.js` suite against the live compiled CAP workspace.
    #[allow(clippy::too_many_arguments)]
    pub fn run_test_program(
        test_prog: &JsProgram,
        js_bindings: &'a BTreeMap<String, Vec<JsProgram>>,
        db: &'a mut CapDatabase,
        model: &'a CdsModel,
        fuel: &'a mut FuelMeter,
        console: &'a mut ConsoleBuffer,
        ctx: &'a RuntimeContext,
        mesh: Option<&'a mut (dyn VirtualMeshHandler + 'm)>,
    ) -> Result<Vec<TestCaseOutcome>, JsError> {
        let default_svc = model
            .services
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "Service".to_owned());
        let mut session = Self::new_with_bindings(
            &default_svc,
            &[],
            Some(js_bindings),
            db,
            model,
            fuel,
            console,
            ctx,
            mesh,
        )?;
        // Install Mocha/Jest/CAP test globals
        Env::define(
            &session.global_env,
            "describe".into(),
            JsValue::Native(NativeFn::TestDescribe),
        );
        Env::define(
            &session.global_env,
            "it".into(),
            JsValue::Native(NativeFn::TestIt),
        );
        Env::define(
            &session.global_env,
            "test".into(),
            JsValue::Native(NativeFn::TestIt),
        );
        Env::define(
            &session.global_env,
            "expect".into(),
            JsValue::Native(NativeFn::ExpectStart),
        );
        Env::define(&session.global_env, "assert".into(), build_assert_object());
        for hook in [
            "beforeAll",
            "before",
            "beforeEach",
            "afterAll",
            "after",
            "afterEach",
        ] {
            Env::define(
                &session.global_env,
                hook.into(),
                JsValue::Native(NativeFn::TestHook(hook)),
            );
        }

        let test_env = Env::new(Some(Rc::clone(&session.global_env)));
        session.current_file_stack.push(test_prog.file_name.clone());
        let run_res = (|| -> Result<(), JsError> {
            for stmt in &test_prog.statements {
                let flow = session.exec_stmt(stmt, &test_env, &JsValue::Undefined)?;
                if let ControlFlow::Throw(err) = flow {
                    return Err(JsError::Runtime(js_to_string(&err)));
                }
            }
            Ok(())
        })();
        session.current_file_stack.pop();
        run_res?;
        Ok(session.test_results)
    }

    /// Execute stateful `cds repl` history + current line against the compiled CAP workspace.
    #[allow(clippy::too_many_arguments)]
    pub fn eval_repl(
        history_progs: &[JsProgram],
        line_prog: &JsProgram,
        js_bindings: &'a BTreeMap<String, Vec<JsProgram>>,
        db: &'a mut CapDatabase,
        model: &'a CdsModel,
        fuel: &'a mut FuelMeter,
        console: &'a mut ConsoleBuffer,
        ctx: &'a RuntimeContext,
        mesh: Option<&'a mut (dyn VirtualMeshHandler + 'm)>,
    ) -> Result<(Value, String, Vec<CloudEvent>), JsError> {
        let default_svc = model
            .services
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "Service".to_owned());
        let mut session = Self::new_with_bindings(
            &default_svc,
            &[],
            Some(js_bindings),
            db,
            model,
            fuel,
            console,
            ctx,
            mesh,
        )?;
        let repl_env = Env::new(Some(Rc::clone(&session.global_env)));

        // Pre-bind `db` and all entity names directly in REPL scope for ergonomic interactive queries
        let mut db_proxy = BTreeMap::new();
        db_proxy.insert("run".into(), JsValue::Native(NativeFn::CdsRun));
        db_proxy.insert(
            "entities".into(),
            build_entities_map(&default_svc, session.model),
        );
        Env::define(
            &repl_env,
            "db".into(),
            JsValue::Object(Rc::new(RefCell::new(db_proxy))),
        );
        for ent in session.model.entities.values() {
            Env::define(
                &repl_env,
                ent.short_name.clone(),
                JsValue::String(ent.short_name.clone()),
            );
        }
        for svc in session.model.services.values() {
            for ent in &svc.entities {
                Env::define(
                    &repl_env,
                    ent.short_name.clone(),
                    JsValue::String(ent.short_name.clone()),
                );
            }
        }

        // Replay prior history lines
        for hist in history_progs {
            for stmt in &hist.statements {
                let flow = session.exec_stmt(stmt, &repl_env, &session.service_obj.clone())?;
                if let ControlFlow::Throw(err) = flow {
                    return Err(JsError::Runtime(js_to_string(&err)));
                }
            }
        }

        // Clear console output from history so returned console reflects the current REPL line
        *session.console = ConsoleBuffer::default();
        session.emitted_events.clear();

        let mut last_val = JsValue::Undefined;
        for (idx, stmt) in line_prog.statements.iter().enumerate() {
            let is_last = idx + 1 == line_prog.statements.len();
            if is_last && let Stmt::Expr(expr) = stmt {
                let v = session.eval_expr(expr, &repl_env, &session.service_obj.clone())?;
                last_val = match v {
                    JsValue::Cql(b) => session.execute_cql(&b.borrow())?,
                    other => other,
                };
            } else {
                let flow = session.exec_stmt(stmt, &repl_env, &session.service_obj.clone())?;
                if let ControlFlow::Throw(err) = flow {
                    return Err(JsError::Runtime(js_to_string(&err)));
                }
                if let ControlFlow::Return(v) = flow {
                    last_val = v;
                    break;
                }
            }
        }

        let json_val = js_to_json(&last_val);
        let formatted = match &last_val {
            JsValue::Undefined => "undefined".to_owned(),
            JsValue::String(s) => s.clone(),
            JsValue::Object(_) | JsValue::Array(_) => {
                serde_json::to_string_pretty(&json_val).unwrap_or_else(|_| js_to_string(&last_val))
            }
            _ => js_to_string(&last_val),
        };
        let events = session.take_emitted_events();
        Ok((json_val, formatted, events))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn build_service_object(service_name: &str, model: &CdsModel) -> JsValue {
    let mut map = BTreeMap::new();
    map.insert("name".into(), JsValue::String(service_name.to_owned()));
    map.insert("entities".into(), build_entities_map(service_name, model));
    map.insert(
        "before".into(),
        JsValue::Native(NativeFn::SrvRegister(HandlerPhase::Before)),
    );
    map.insert(
        "on".into(),
        JsValue::Native(NativeFn::SrvRegister(HandlerPhase::On)),
    );
    map.insert(
        "after".into(),
        JsValue::Native(NativeFn::SrvRegister(HandlerPhase::After)),
    );
    map.insert("emit".into(), JsValue::Native(NativeFn::SrvEmit));
    JsValue::Object(Rc::new(RefCell::new(map)))
}

fn build_entities_map(service_name: &str, model: &CdsModel) -> JsValue {
    let mut map = BTreeMap::new();
    for ent in model.entities.values() {
        map.insert(
            ent.short_name.clone(),
            JsValue::String(ent.short_name.clone()),
        );
    }
    if let Some(svc) = model.find_service(service_name) {
        for ent in &svc.entities {
            map.insert(
                ent.short_name.clone(),
                JsValue::String(ent.short_name.clone()),
            );
        }
    }
    JsValue::Object(Rc::new(RefCell::new(map)))
}

fn handler_matches(h: &RegisteredHandler, event: &str, entity: Option<&str>) -> bool {
    let ev_ok = h.events.iter().any(|e| {
        e == "*"
            || e.eq_ignore_ascii_case(event)
            || (e.eq_ignore_ascii_case("WRITE")
                && matches!(
                    event.to_ascii_uppercase().as_str(),
                    "CREATE" | "UPDATE" | "DELETE"
                ))
    });
    if !ev_ok {
        return false;
    }
    if h.entities.is_empty() {
        return true;
    }
    let Some(ent) = entity else {
        return h.entities.iter().any(|e| e == "*");
    };
    let ent_short = ent.rsplit('.').next().unwrap_or(ent);
    h.entities.iter().any(|e| {
        let e_short = e.rsplit('.').next().unwrap_or(e);
        e == "*" || e.eq_ignore_ascii_case(ent) || e_short.eq_ignore_ascii_case(ent_short)
    })
}

fn should_invoke_after_per_row(handler: &JsValue, entity: Option<&str>) -> bool {
    let JsValue::Closure(cl) = handler else {
        return true;
    };
    let Some(first) = cl.params.first() else {
        return false;
    };
    let Pattern::Ident(name) = &first.pattern else {
        // Destructured object param like `({ stock, title }) => ...` is clearly per-row
        return matches!(first.pattern, Pattern::Object(_));
    };
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "each" | "row" | "item" | "entry" | "record" | "entity"
    ) {
        return true;
    }
    if matches!(
        lower.as_str(),
        "rows" | "items" | "results" | "result" | "data" | "res" | "list" | "records"
    ) {
        return false;
    }
    if let Some(ent) = entity {
        let ent_lower = ent.rsplit('.').next().unwrap_or(ent).to_ascii_lowercase();
        if lower == ent_lower {
            return false;
        }
        if let Some(singular) = ent_lower.strip_suffix('s')
            && lower == singular
        {
            return true;
        }
    }
    // Check if body treats param as an array (e.g. `Array.isArray(x)` or `for (... of x)` or `x.forEach`)
    !stmts_treat_ident_as_array(&cl.body, name)
}

fn stmts_treat_ident_as_array(stmts: &[Stmt], ident: &str) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::ForOf {
            iter: Expr::Ident(id),
            ..
        } if id == ident => true,
        Stmt::Block(inner) => stmts_treat_ident_as_array(inner, ident),
        Stmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_treats_ident_as_array(cond, ident)
                || stmts_treat_ident_as_array(&[(**then_branch).clone()], ident)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| stmts_treat_ident_as_array(&[(**e).clone()], ident))
        }
        Stmt::Expr(e) | Stmt::Return(Some(e)) => expr_treats_ident_as_array(e, ident),
        Stmt::VarDecl { init: Some(e), .. } => expr_treats_ident_as_array(e, ident),
        _ => false,
    })
}

fn expr_treats_ident_as_array(expr: &Expr, ident: &str) -> bool {
    match expr {
        Expr::Member {
            object, property, ..
        } => {
            matches!(object.as_ref(), Expr::Ident(id) if id == ident)
                && matches!(
                    property.as_str(),
                    "length" | "forEach" | "map" | "filter" | "reduce" | "push" | "slice"
                )
        }
        Expr::Call { callee, args, .. } => {
            if let Expr::Member {
                object, property, ..
            } = callee.as_ref()
                && matches!(object.as_ref(), Expr::Ident(a) if a == "Array")
                && property == "isArray"
                && args
                    .first()
                    .is_some_and(|a| matches!(a, ArrayElem::Expr(Expr::Ident(id)) if id == ident))
            {
                return true;
            }
            expr_treats_ident_as_array(callee, ident)
        }
        _ => false,
    }
}

fn extract_entity_name(v: &JsValue) -> Option<String> {
    match v {
        JsValue::String(s) if !s.is_empty() => Some(s.clone()),
        JsValue::Object(m) => m
            .borrow()
            .get("name")
            .map(js_to_string)
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn extract_string_list(v: &JsValue) -> Vec<String> {
    match v {
        JsValue::Array(arr) => arr
            .borrow()
            .iter()
            .filter_map(extract_entity_name)
            .collect(),
        other => extract_entity_name(other).into_iter().collect(),
    }
}

fn extract_rows_from_js(v: &JsValue) -> Vec<BTreeMap<String, Value>> {
    match v {
        JsValue::Array(arr) => arr
            .borrow()
            .iter()
            .filter_map(|item| match js_to_json(item) {
                Value::Object(m) => Some(m.into_iter().collect()),
                _ => None,
            })
            .collect(),
        JsValue::Object(_) => match js_to_json(v) {
            Value::Object(m) => vec![m.into_iter().collect()],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn parse_status_and_message(args: &[JsValue]) -> (u16, String) {
    match (args.first(), args.get(1)) {
        (Some(JsValue::Number(code)), Some(msg)) => {
            ((*code as u16).clamp(400, 599), js_to_string(msg))
        }
        (Some(JsValue::Number(code)), None) => {
            let st = (*code as u16).clamp(400, 599);
            (st, format!("Request rejected with status {st}"))
        }
        (Some(JsValue::Object(m)), _) => {
            let mb = m.borrow();
            let st = mb
                .get("status")
                .or_else(|| mb.get("code"))
                .map(|v| (to_number(v) as u16).clamp(400, 599))
                .unwrap_or(400);
            let msg = mb
                .get("message")
                .map(js_to_string)
                .unwrap_or_else(|| "Request rejected".to_owned());
            (st, msg)
        }
        (Some(msg), _) => (400, js_to_string(msg)),
        (None, _) => (400, "Request rejected".to_owned()),
    }
}

fn call_string_method(s: &str, method: &str, args: &[JsValue]) -> JsValue {
    match method {
        "toLowerCase" => JsValue::String(s.to_lowercase()),
        "toUpperCase" => JsValue::String(s.to_uppercase()),
        "trim" => JsValue::String(s.trim().to_owned()),
        "trimStart" => JsValue::String(s.trim_start().to_owned()),
        "trimEnd" => JsValue::String(s.trim_end().to_owned()),
        "includes" => {
            let needle = args.first().map(js_to_string).unwrap_or_default();
            JsValue::Bool(s.contains(&needle))
        }
        "startsWith" => {
            let needle = args.first().map(js_to_string).unwrap_or_default();
            JsValue::Bool(s.starts_with(&needle))
        }
        "endsWith" => {
            let needle = args.first().map(js_to_string).unwrap_or_default();
            JsValue::Bool(s.ends_with(&needle))
        }
        "indexOf" => {
            let needle = args.first().map(js_to_string).unwrap_or_default();
            JsValue::Number(s.find(&needle).map(|i| i as f64).unwrap_or(-1.0))
        }
        "split" => {
            let sep = args.first().map(js_to_string).unwrap_or_default();
            let parts: Vec<JsValue> = if sep.is_empty() {
                s.chars().map(|c| JsValue::String(c.to_string())).collect()
            } else {
                s.split(&sep)
                    .map(|p| JsValue::String(p.to_owned()))
                    .collect()
            };
            JsValue::Array(Rc::new(RefCell::new(parts)))
        }
        "replace" => {
            let from = args.first().map(js_to_string).unwrap_or_default();
            let to = args.get(1).map(js_to_string).unwrap_or_default();
            JsValue::String(s.replacen(&from, &to, 1))
        }
        "replaceAll" => {
            let from = args.first().map(js_to_string).unwrap_or_default();
            let to = args.get(1).map(js_to_string).unwrap_or_default();
            JsValue::String(s.replace(&from, &to))
        }
        "slice" | "substring" => {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as isize;
            let start = args
                .first()
                .filter(|v| !matches!(v, JsValue::Undefined))
                .map(|v| normalize_slice_idx(to_number(v) as isize, len))
                .unwrap_or(0);
            let end = args
                .get(1)
                .filter(|v| !matches!(v, JsValue::Undefined))
                .map(|v| normalize_slice_idx(to_number(v) as isize, len))
                .unwrap_or(chars.len());
            let sub: String = if start < end {
                chars[start..end].iter().collect()
            } else {
                String::new()
            };
            JsValue::String(sub)
        }
        "charAt" => {
            let idx = args.first().map(to_number).unwrap_or(0.0) as usize;
            JsValue::String(
                s.chars()
                    .nth(idx)
                    .map(|c| c.to_string())
                    .unwrap_or_default(),
            )
        }
        "padStart" => {
            let target = args.first().map(to_number).unwrap_or(0.0) as usize;
            let pad = args
                .get(1)
                .map(js_to_string)
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| " ".into());
            let cur = s.chars().count();
            if cur >= target {
                JsValue::String(s.to_owned())
            } else {
                let needed = target - cur;
                let prefix: String = pad.chars().cycle().take(needed).collect();
                JsValue::String(format!("{prefix}{s}"))
            }
        }
        "padEnd" => {
            let target = args.first().map(to_number).unwrap_or(0.0) as usize;
            let pad = args
                .get(1)
                .map(js_to_string)
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| " ".into());
            let cur = s.chars().count();
            if cur >= target {
                JsValue::String(s.to_owned())
            } else {
                let needed = target - cur;
                let suffix: String = pad.chars().cycle().take(needed).collect();
                JsValue::String(format!("{s}{suffix}"))
            }
        }
        "repeat" => {
            let n = (args.first().map(to_number).unwrap_or(0.0) as usize).min(1_000);
            JsValue::String(s.repeat(n))
        }
        "toString" => JsValue::String(s.to_owned()),
        _ => JsValue::Undefined,
    }
}

fn call_number_method(n: f64, method: &str, args: &[JsValue]) -> JsValue {
    match method {
        "toFixed" => {
            let digits = (args.first().map(to_number).unwrap_or(0.0) as usize).min(20);
            JsValue::String(format!("{n:.digits$}"))
        }
        "toString" => JsValue::String(format_js_number(n)),
        _ => JsValue::Undefined,
    }
}

fn normalize_slice_idx(idx: isize, len: isize) -> usize {
    let resolved = if idx < 0 { len + idx } else { idx };
    resolved.clamp(0, len) as usize
}

fn eval_binary(op: BinOp, l: &JsValue, r: &JsValue) -> JsValue {
    match op {
        BinOp::Add => {
            if matches!(l, JsValue::String(_)) || matches!(r, JsValue::String(_)) {
                JsValue::String(format!("{}{}", js_to_string(l), js_to_string(r)))
            } else {
                JsValue::Number(to_number(l) + to_number(r))
            }
        }
        BinOp::Sub => JsValue::Number(to_number(l) - to_number(r)),
        BinOp::Mul => JsValue::Number(to_number(l) * to_number(r)),
        BinOp::Div => JsValue::Number(to_number(l) / to_number(r)),
        BinOp::Mod => JsValue::Number(to_number(l) % to_number(r)),
        BinOp::Pow => JsValue::Number(to_number(l).powf(to_number(r))),
        BinOp::StrictEq => JsValue::Bool(strict_eq(l, r)),
        BinOp::StrictNe => JsValue::Bool(!strict_eq(l, r)),
        BinOp::Eq => JsValue::Bool(loose_eq(l, r)),
        BinOp::Ne => JsValue::Bool(!loose_eq(l, r)),
        BinOp::Lt => JsValue::Bool(compare_js(l, r) < 0),
        BinOp::Le => JsValue::Bool(compare_js(l, r) <= 0),
        BinOp::Gt => JsValue::Bool(compare_js(l, r) > 0),
        BinOp::Ge => JsValue::Bool(compare_js(l, r) >= 0),
        BinOp::And | BinOp::Or | BinOp::Nullish => unreachable!(),
    }
}

fn compare_js(l: &JsValue, r: &JsValue) -> i32 {
    if let (JsValue::String(a), JsValue::String(b)) = (l, r) {
        return match a.cmp(b) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }
    let a = to_number(l);
    let b = to_number(r);
    if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

fn strict_eq(a: &JsValue, b: &JsValue) -> bool {
    match (a, b) {
        (JsValue::Undefined, JsValue::Undefined) | (JsValue::Null, JsValue::Null) => true,
        (JsValue::Bool(x), JsValue::Bool(y)) => x == y,
        (JsValue::Number(x), JsValue::Number(y)) => (x - y).abs() < 1e-12,
        (JsValue::String(x), JsValue::String(y)) => x == y,
        _ => false,
    }
}

fn loose_eq(a: &JsValue, b: &JsValue) -> bool {
    match (a, b) {
        (JsValue::Null, JsValue::Undefined) | (JsValue::Undefined, JsValue::Null) => true,
        (JsValue::Number(n), JsValue::String(s)) | (JsValue::String(s), JsValue::Number(n)) => {
            s.trim().parse::<f64>().is_ok_and(|f| (f - n).abs() < 1e-12)
        }
        _ => strict_eq(a, b),
    }
}

fn is_truthy(v: &JsValue) -> bool {
    match v {
        JsValue::Undefined | JsValue::Null => false,
        JsValue::Bool(b) => *b,
        JsValue::Number(n) => *n != 0.0 && !n.is_nan(),
        JsValue::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn to_number(v: &JsValue) -> f64 {
    match v {
        JsValue::Undefined => f64::NAN,
        JsValue::Null => 0.0,
        JsValue::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        JsValue::Number(n) => *n,
        JsValue::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    }
}

fn js_typeof(v: &JsValue) -> &'static str {
    match v {
        JsValue::Undefined => "undefined",
        JsValue::Null
        | JsValue::Object(_)
        | JsValue::Array(_)
        | JsValue::Cql(_)
        | JsValue::RemoteService(_)
        | JsValue::Expect(_) => "object",
        JsValue::Bool(_) => "boolean",
        JsValue::Number(_) => "number",
        JsValue::String(_) => "string",
        JsValue::Closure(_) | JsValue::Class { .. } | JsValue::Native(_) => "function",
    }
}

fn format_js_number(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n.is_sign_positive() {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else if n.fract().abs() < 1e-12 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        format!("{}", n as i64)
    } else {
        let rounded = (n * 1_000_000.0).round() / 1_000_000.0;
        format!("{rounded}")
    }
}

fn js_to_string(v: &JsValue) -> String {
    match v {
        JsValue::Undefined => "undefined".into(),
        JsValue::Null => "null".into(),
        JsValue::Bool(b) => b.to_string(),
        JsValue::Number(n) => format_js_number(*n),
        JsValue::String(s) => s.clone(),
        JsValue::Array(a) => a
            .borrow()
            .iter()
            .map(js_to_string)
            .collect::<Vec<_>>()
            .join(","),
        JsValue::Object(_) => {
            serde_json::to_string(&js_to_json(v)).unwrap_or_else(|_| "[object Object]".into())
        }
        _ => "[function]".into(),
    }
}

fn js_to_json(v: &JsValue) -> Value {
    match v {
        JsValue::Undefined | JsValue::Null => Value::Null,
        JsValue::Bool(b) => json!(*b),
        JsValue::Number(n) => number_value(*n),
        JsValue::String(s) => Value::String(s.clone()),
        JsValue::Array(a) => Value::Array(a.borrow().iter().map(js_to_json).collect()),
        JsValue::Object(m) => {
            let mut out = Map::new();
            for (k, val) in m.borrow().iter() {
                if !matches!(
                    val,
                    JsValue::Undefined | JsValue::Closure(_) | JsValue::Native(_)
                ) {
                    out.insert(k.clone(), js_to_json(val));
                }
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

fn json_to_js(v: &Value) -> JsValue {
    match v {
        Value::Null => JsValue::Null,
        Value::Bool(b) => JsValue::Bool(*b),
        Value::Number(n) => JsValue::Number(n.as_f64().unwrap_or(0.0)),
        Value::String(s) => JsValue::String(s.clone()),
        Value::Array(arr) => {
            JsValue::Array(Rc::new(RefCell::new(arr.iter().map(json_to_js).collect())))
        }
        Value::Object(map) => {
            let mut out = BTreeMap::new();
            for (k, val) in map {
                out.insert(k.clone(), json_to_js(val));
            }
            JsValue::Object(Rc::new(RefCell::new(out)))
        }
    }
}

fn db_err_to_js(err: DbError) -> JsError {
    match err {
        DbError::Sandbox(s) => JsError::Sandbox(s),
        DbError::TableNotFound(t) => {
            JsError::Runtime(format!("Entity '{t}' not found in CAP database"))
        }
    }
}

// ---------------------------------------------------------------------------
// v0.2.0 Helpers: Messaging, AI SDK Shims, LiteLLM, `expect`, `assert`
// ---------------------------------------------------------------------------

fn messaging_pattern_matches(
    pattern: &str,
    event_name: &str,
    event_type: &str,
    topic: &str,
) -> bool {
    let p = pattern.trim();
    if p == "*" || p == ">" {
        return true;
    }
    if p.eq_ignore_ascii_case(event_name)
        || p.eq_ignore_ascii_case(event_type)
        || p.eq_ignore_ascii_case(topic)
    {
        return true;
    }
    if p.contains('/') && topic_matches(p, topic) {
        return true;
    }
    let event_short = event_name.rsplit(['.', '/']).next().unwrap_or(event_name);
    let pat_short = p.rsplit(['.', '/']).next().unwrap_or(p);
    pat_short.eq_ignore_ascii_case(event_short)
}

fn substitute_template_params(template: &str, params: &Map<String, Value>) -> String {
    let mut out = template.to_owned();
    for (k, v) in params {
        let rep = json_val_to_str(v);
        out = out.replace(&format!("{{{{?{k}}}}}"), &rep);
        out = out.replace(&format!("{{{{{k}}}}}"), &rep);
    }
    out
}

fn extract_masking_entities(masking_cfg: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let collect_from_arr = |arr: &[Value], dst: &mut Vec<String>| {
        for item in arr {
            if let Some(s) = item.as_str() {
                dst.push(s.to_owned());
            } else if let Some(t) = item.get("type").and_then(Value::as_str) {
                dst.push(t.to_owned());
            }
        }
    };

    if let Some(providers) = masking_cfg
        .get("masking_providers")
        .and_then(Value::as_array)
    {
        for p in providers {
            if let Some(ents) = p.get("entities").and_then(Value::as_array) {
                collect_from_arr(ents, &mut out);
            }
        }
    }
    if let Some(ents) = masking_cfg.get("entities").and_then(Value::as_array) {
        collect_from_arr(ents, &mut out);
    }
    out
}

fn extract_filter_threshold(filtering_cfg: &Value) -> u8 {
    if let Some(t) = filtering_cfg.get("threshold").and_then(Value::as_u64) {
        return t.min(6) as u8;
    }
    // Check nested Azure Content Safety filter configs (`input.filters[0].config.*`)
    if let Some(filters) = filtering_cfg
        .pointer("/input/filters")
        .and_then(Value::as_array)
    {
        let mut min_t: Option<u8> = None;
        for f in filters {
            if let Some(Value::Object(cfg)) = f.get("config") {
                for v in cfg.values() {
                    if let Some(n) = v.as_u64() {
                        let clamped = n.min(6) as u8;
                        min_t = Some(min_t.map_or(clamped, |cur| cur.min(clamped)));
                    }
                }
            }
        }
        if let Some(t) = min_t {
            return t;
        }
    }
    2
}

fn extract_nested_str(val: &JsValue, field: &str, key: &str) -> Option<String> {
    let JsValue::Object(m) = val else {
        return None;
    };
    let sub = m.borrow().get(field)?.clone();
    let JsValue::Object(sm) = sub else {
        return None;
    };
    sm.borrow().get(key).map(js_to_string)
}

fn extract_prompt_text(val: &JsValue) -> String {
    match val {
        JsValue::String(s) => s.clone(),
        JsValue::Array(arr) => arr
            .borrow()
            .iter()
            .map(extract_prompt_text)
            .collect::<Vec<_>>()
            .join("\n"),
        JsValue::Object(m) => {
            let b = m.borrow();
            if let Some(c) = b.get("content") {
                js_to_string(c)
            } else {
                js_to_string(val)
            }
        }
        other => js_to_string(other),
    }
}

fn json_val_to_str(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn call_litellm_completion(args: Vec<JsValue>) -> Result<JsValue, JsError> {
    let cfg = args.first().map(js_to_json).unwrap_or_else(|| json!({}));
    let model = cfg
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("gpt-4o")
        .to_owned();
    let messages = cfg
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tools = cfg
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let last_role = messages
        .last()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        .unwrap_or("user");
    let user_text = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    if !tools.is_empty() && last_role != "tool" {
        let lower_user = user_text.to_ascii_lowercase();
        let chosen = tools
            .iter()
            .max_by_key(|t| {
                let fn_obj = t.get("function").unwrap_or(t);
                let name = fn_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let desc = fn_obj
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let mut score = 0usize;
                for tok in name.split('_').chain(desc.split_whitespace()) {
                    if tok.len() >= 3 && lower_user.contains(tok) {
                        score += 1;
                    }
                }
                score
            })
            .unwrap_or(&tools[0]);

        let fn_obj = chosen.get("function").unwrap_or(chosen);
        let fn_name = fn_obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_owned();
        let mut tool_args = Map::new();
        if let Some(Value::Object(props)) = fn_obj.pointer("/parameters/properties") {
            for (pname, pdef) in props {
                let ptype = pdef.get("type").and_then(Value::as_str).unwrap_or("string");
                let val = match ptype {
                    "integer" | "number" => {
                        let num = user_text
                            .split(|c: char| !c.is_ascii_digit())
                            .find(|s| !s.is_empty())
                            .and_then(|s| s.parse::<i64>().ok())
                            .unwrap_or(1);
                        json!(num)
                    }
                    "boolean" => json!(true),
                    _ => json!(user_text.clone()),
                };
                tool_args.insert(pname.clone(), val);
            }
        }
        let args_str =
            serde_json::to_string(&Value::Object(tool_args)).unwrap_or_else(|_| "{}".into());

        return Ok(json_to_js(&json!({
            "id": "chatcmpl-litellm-0001",
            "model": model,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": Value::Null,
                    "tool_calls": [{
                        "id": "call_0001",
                        "type": "function",
                        "function": {
                            "name": fn_name,
                            "arguments": args_str
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 16, "completion_tokens": 12, "total_tokens": 28 }
        })));
    }

    let tool_output = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let reply = if tool_output.is_empty() {
        format!("[{model}] SAP Business AI Platform completion for: {user_text}")
    } else {
        format!("[{model}] Tool-grounded answer on SAP Business AI Platform: {tool_output}")
    };

    Ok(json_to_js(&json!({
        "id": "chatcmpl-litellm-0002",
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": reply },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 20, "completion_tokens": 18, "total_tokens": 38 }
    })))
}

fn build_assert_object() -> JsValue {
    let mut m = BTreeMap::new();
    for op in [
        "strictEqual",
        "equal",
        "notStrictEqual",
        "deepStrictEqual",
        "deepEqual",
        "ok",
        "fail",
        "match",
    ] {
        m.insert(op.into(), JsValue::Native(NativeFn::AssertFn(op)));
    }
    JsValue::Object(Rc::new(RefCell::new(m)))
}

fn eval_assert_fn(op: &str, args: &[JsValue]) -> Result<JsValue, JsError> {
    let custom_msg = |idx: usize| -> Option<String> { args.get(idx).map(js_to_string) };
    match op {
        "strictEqual" => {
            let a = args.first().unwrap_or(&JsValue::Undefined);
            let b = args.get(1).unwrap_or(&JsValue::Undefined);
            if !strict_eq(a, b) {
                return Err(JsError::Runtime(custom_msg(2).unwrap_or_else(|| {
                    format!(
                        "AssertionError: expected {} to strictly equal {}",
                        js_to_string(a),
                        js_to_string(b)
                    )
                })));
            }
        }
        "equal" => {
            let a = args.first().unwrap_or(&JsValue::Undefined);
            let b = args.get(1).unwrap_or(&JsValue::Undefined);
            if !loose_eq(a, b) {
                return Err(JsError::Runtime(custom_msg(2).unwrap_or_else(|| {
                    format!(
                        "AssertionError: expected {} to equal {}",
                        js_to_string(a),
                        js_to_string(b)
                    )
                })));
            }
        }
        "notStrictEqual" => {
            let a = args.first().unwrap_or(&JsValue::Undefined);
            let b = args.get(1).unwrap_or(&JsValue::Undefined);
            if strict_eq(a, b) {
                return Err(JsError::Runtime(custom_msg(2).unwrap_or_else(|| {
                    format!(
                        "AssertionError: expected {} not to strictly equal {}",
                        js_to_string(a),
                        js_to_string(b)
                    )
                })));
            }
        }
        "deepStrictEqual" | "deepEqual" => {
            let a = args.first().map(js_to_json).unwrap_or(Value::Null);
            let b = args.get(1).map(js_to_json).unwrap_or(Value::Null);
            if a != b {
                return Err(JsError::Runtime(custom_msg(2).unwrap_or_else(|| {
                    format!("AssertionError: expected {a} to deeply equal {b}")
                })));
            }
        }
        "ok" => {
            let a = args.first().unwrap_or(&JsValue::Undefined);
            if !is_truthy(a) {
                return Err(JsError::Runtime(custom_msg(1).unwrap_or_else(|| {
                    format!("AssertionError: expected {} to be truthy", js_to_string(a))
                })));
            }
        }
        "match" => {
            let hay = args.first().map(js_to_string).unwrap_or_default();
            let needle = args.get(1).map(js_to_string).unwrap_or_default();
            if !hay.contains(&needle) {
                return Err(JsError::Runtime(custom_msg(2).unwrap_or_else(|| {
                    format!("AssertionError: expected '{hay}' to match '{needle}'")
                })));
            }
        }
        "fail" => {
            return Err(JsError::Runtime(
                custom_msg(0).unwrap_or_else(|| "AssertionError: assert.fail()".into()),
            ));
        }
        _ => {}
    }
    Ok(JsValue::Undefined)
}

fn eval_expect_property(st: &ExpectState, prop: &str) -> Result<JsValue, JsError> {
    match prop {
        "to" | "be" | "been" | "is" | "that" | "which" | "and" | "has" | "have" | "with" | "at"
        | "of" | "same" | "but" | "does" | "still" => Ok(JsValue::Expect(st.clone())),
        "not" => {
            let mut next = st.clone();
            next.negated = !next.negated;
            Ok(JsValue::Expect(next))
        }
        "deep" => {
            let mut next = st.clone();
            next.deep = true;
            Ok(JsValue::Expect(next))
        }
        "ok" => {
            check_expect(
                is_truthy(&st.actual),
                st.negated,
                format!("expected {} to be truthy", js_to_string(&st.actual)),
            )?;
            Ok(JsValue::Expect(st.clone()))
        }
        "true" => {
            check_expect(
                matches!(*st.actual, JsValue::Bool(true)),
                st.negated,
                format!("expected {} to be true", js_to_string(&st.actual)),
            )?;
            Ok(JsValue::Expect(st.clone()))
        }
        "false" => {
            check_expect(
                matches!(*st.actual, JsValue::Bool(false)),
                st.negated,
                format!("expected {} to be false", js_to_string(&st.actual)),
            )?;
            Ok(JsValue::Expect(st.clone()))
        }
        "null" => {
            check_expect(
                matches!(*st.actual, JsValue::Null),
                st.negated,
                format!("expected {} to be null", js_to_string(&st.actual)),
            )?;
            Ok(JsValue::Expect(st.clone()))
        }
        "undefined" => {
            check_expect(
                matches!(*st.actual, JsValue::Undefined),
                st.negated,
                format!("expected {} to be undefined", js_to_string(&st.actual)),
            )?;
            Ok(JsValue::Expect(st.clone()))
        }
        "empty" => {
            let is_empty = match st.actual.as_ref() {
                JsValue::String(s) => s.is_empty(),
                JsValue::Array(a) => a.borrow().is_empty(),
                JsValue::Object(m) => m.borrow().is_empty(),
                _ => false,
            };
            check_expect(
                is_empty,
                st.negated,
                format!("expected {} to be empty", js_to_string(&st.actual)),
            )?;
            Ok(JsValue::Expect(st.clone()))
        }
        _ => Ok(JsValue::Expect(st.clone())),
    }
}

fn eval_expect_method(
    st: &ExpectState,
    method: &str,
    args: &[JsValue],
) -> Result<JsValue, JsError> {
    let expected = args.first().unwrap_or(&JsValue::Undefined);
    match method {
        "equal" | "equals" | "eq" | "toBe" => {
            let ok = if st.deep {
                js_to_json(&st.actual) == js_to_json(expected)
            } else {
                strict_eq(&st.actual, expected)
            };
            check_expect(
                ok,
                st.negated,
                format!(
                    "expected {} to equal {}",
                    js_to_string(&st.actual),
                    js_to_string(expected)
                ),
            )?;
        }
        "eql" | "deepEqual" | "toEqual" => {
            let a = js_to_json(&st.actual);
            let b = js_to_json(expected);
            check_expect(
                a == b,
                st.negated,
                format!("expected {a} to deeply equal {b}"),
            )?;
        }
        "include" | "includes" | "contain" | "contains" | "toContain" => {
            let ok = match st.actual.as_ref() {
                JsValue::String(s) => s.contains(&js_to_string(expected)),
                JsValue::Array(arr) => {
                    let ej = js_to_json(expected);
                    arr.borrow()
                        .iter()
                        .any(|item| strict_eq(item, expected) || js_to_json(item) == ej)
                }
                JsValue::Object(map) => {
                    if let JsValue::Object(sub) = expected {
                        sub.borrow().iter().all(|(k, v)| {
                            map.borrow()
                                .get(k)
                                .is_some_and(|av| js_to_json(av) == js_to_json(v))
                        })
                    } else {
                        map.borrow().contains_key(&js_to_string(expected))
                    }
                }
                _ => false,
            };
            check_expect(
                ok,
                st.negated,
                format!(
                    "expected {} to include {}",
                    js_to_string(&st.actual),
                    js_to_string(expected)
                ),
            )?;
        }
        "lengthOf" | "length" | "toHaveLength" => {
            let want = to_number(expected) as usize;
            let got = match st.actual.as_ref() {
                JsValue::Array(a) => a.borrow().len(),
                JsValue::String(s) => s.chars().count(),
                _ => 0,
            };
            check_expect(
                got == want,
                st.negated,
                format!("expected length {got} to equal {want}"),
            )?;
        }
        "greaterThan" | "above" | "gt" | "toBeGreaterThan" => {
            let a = to_number(&st.actual);
            let b = to_number(expected);
            check_expect(
                a > b,
                st.negated,
                format!("expected {a} to be greater than {b}"),
            )?;
        }
        "greaterThanOrEqual" | "least" | "gte" => {
            let a = to_number(&st.actual);
            let b = to_number(expected);
            check_expect(
                a >= b,
                st.negated,
                format!("expected {a} to be at least {b}"),
            )?;
        }
        "lessThan" | "below" | "lt" | "toBeLessThan" => {
            let a = to_number(&st.actual);
            let b = to_number(expected);
            check_expect(
                a < b,
                st.negated,
                format!("expected {a} to be less than {b}"),
            )?;
        }
        "lessThanOrEqual" | "most" | "lte" => {
            let a = to_number(&st.actual);
            let b = to_number(expected);
            check_expect(
                a <= b,
                st.negated,
                format!("expected {a} to be at most {b}"),
            )?;
        }
        "property" => {
            let key = js_to_string(expected);
            let ok = match st.actual.as_ref() {
                JsValue::Object(m) => {
                    let b = m.borrow();
                    if let Some(val) = b.get(&key) {
                        if let Some(want_val) = args.get(1) {
                            js_to_json(val) == js_to_json(want_val)
                        } else {
                            true
                        }
                    } else {
                        false
                    }
                }
                _ => false,
            };
            check_expect(
                ok,
                st.negated,
                format!("expected object to have property '{key}'"),
            )?;
        }
        "a" | "an" => {
            let want = js_to_string(expected).to_ascii_lowercase();
            let got = match st.actual.as_ref() {
                JsValue::Array(_) => "array",
                JsValue::Null => "null",
                other => js_typeof(other),
            };
            check_expect(
                got == want,
                st.negated,
                format!("expected type '{got}' to be '{want}'"),
            )?;
        }
        "toBeTruthy" => {
            check_expect(
                is_truthy(&st.actual),
                st.negated,
                format!("expected {} to be truthy", js_to_string(&st.actual)),
            )?;
        }
        "toBeFalsy" => {
            check_expect(
                !is_truthy(&st.actual),
                st.negated,
                format!("expected {} to be falsy", js_to_string(&st.actual)),
            )?;
        }
        "toBeDefined" => {
            check_expect(
                !matches!(*st.actual, JsValue::Undefined),
                st.negated,
                "expected value to be defined".to_owned(),
            )?;
        }
        "toBeUndefined" => {
            check_expect(
                matches!(*st.actual, JsValue::Undefined),
                st.negated,
                format!("expected {} to be undefined", js_to_string(&st.actual)),
            )?;
        }
        "toBeNull" => {
            check_expect(
                matches!(*st.actual, JsValue::Null),
                st.negated,
                format!("expected {} to be null", js_to_string(&st.actual)),
            )?;
        }
        other => {
            return Err(JsError::Runtime(format!(
                "Unsupported expect() matcher '{other}'"
            )));
        }
    }
    Ok(JsValue::Expect(st.clone()))
}

fn check_expect(cond: bool, negated: bool, msg: String) -> Result<(), JsError> {
    let passed = if negated { !cond } else { cond };
    if passed {
        Ok(())
    } else if negated {
        Err(JsError::Runtime(format!("AssertionError: (negated) {msg}")))
    } else {
        Err(JsError::Runtime(format!("AssertionError: {msg}")))
    }
}

// ---------------------------------------------------------------------------
// v0.2.1 Helpers: Multi-file Modules, Tagged CQL, RPT, TextSplitter, `path`
// ---------------------------------------------------------------------------

fn collect_stmt_declared_names(stmt: &Stmt, out: &mut Vec<String>) {
    match stmt {
        Stmt::FunctionDecl { name, .. } | Stmt::ClassDecl { name, .. } => {
            if !name.is_empty() {
                out.push(name.clone());
            }
        }
        Stmt::VarDecl { pattern, .. } => collect_pattern_names(pattern, out),
        Stmt::Block(stmts) => {
            for s in stmts {
                collect_stmt_declared_names(s, out);
            }
        }
        _ => {}
    }
}

fn collect_pattern_names(pat: &Pattern, out: &mut Vec<String>) {
    match pat {
        Pattern::Ident(name) => out.push(name.clone()),
        Pattern::Object(props) => {
            for (_, p, _) in props {
                collect_pattern_names(p, out);
            }
        }
        Pattern::Array(elems) => {
            for (p, _) in elems {
                collect_pattern_names(p, out);
            }
        }
    }
}

fn normalize_posix_path(raw: &str) -> String {
    let slash = raw.replace('\\', "/");
    let rooted = slash.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in slash.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !stack.is_empty() && stack.last() != Some(&"..") {
                    stack.pop();
                } else if !rooted {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    let joined = stack.join("/");
    if rooted {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

fn resolve_relative_candidates(current_file: &str, specifier: &str) -> Vec<String> {
    let cur_norm = current_file.replace('\\', "/");
    let base_dir = cur_norm.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let raw_joined = if base_dir.is_empty() {
        specifier.to_owned()
    } else {
        format!("{base_dir}/{specifier}")
    };
    let normalized = normalize_posix_path(&raw_joined);
    let clean = normalized
        .trim_start_matches('/')
        .trim_start_matches("./")
        .to_owned();

    let mut cands = Vec::new();
    cands.push(clean.clone());
    // TypeScript ESM often imports `./helper.js` when the workspace file is `./helper.ts`
    if let Some(stem) = clean.strip_suffix(".js") {
        cands.push(format!("{stem}.ts"));
        cands.push(format!("{stem}.mjs"));
    } else if let Some(stem) = clean.strip_suffix(".mjs") {
        cands.push(format!("{stem}.ts"));
        cands.push(format!("{stem}.js"));
    } else {
        cands.push(format!("{clean}.js"));
        cands.push(format!("{clean}.mjs"));
        cands.push(format!("{clean}.ts"));
        cands.push(format!("{clean}.json"));
    }
    cands.push(format!("{clean}/index.js"));
    cands.push(format!("{clean}/index.mjs"));
    cands.push(format!("{clean}/index.ts"));
    cands
}

fn apply_cql_tagged_method(b: &mut CqlBuilder, property: &str, interp: &str) {
    match property {
        "one" => {
            b.one = true;
            parse_tagged_cql_query(b, interp);
        }
        "from" | "into" => {
            let trimmed = interp.trim();
            if let Some(ent) = trimmed.split_whitespace().next() {
                b.entity = Some(ent.to_owned());
            }
            if trimmed.to_ascii_lowercase().contains(" where ") {
                parse_tagged_cql_query(b, &format!("from {trimmed}"));
            }
        }
        "where" => {
            if let Some(f) = parse_simple_cql_where(interp.trim()) {
                b.filter = Some(match b.filter.take() {
                    Some(prev) => FilterExpr::And(Box::new(prev), Box::new(f)),
                    None => f,
                });
            }
        }
        "columns" => {
            for part in interp.split(',') {
                let col = part.trim();
                if !col.is_empty() {
                    b.columns.push(if col == ".*" {
                        "*".to_owned()
                    } else {
                        col.to_owned()
                    });
                }
            }
        }
        _ => parse_tagged_cql_query(b, interp),
    }
}

fn parse_tagged_cql_query(b: &mut CqlBuilder, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    let work = if let Some(rest) = lower.strip_prefix("one ") {
        b.one = true;
        trimmed[trimmed.len() - rest.len()..].trim()
    } else {
        trimmed
    };
    let work_lower = work.to_ascii_lowercase();

    let (cols_part, after_from) = if let Some(rest) = work_lower.strip_prefix("from ") {
        ("", work[work.len() - rest.len()..].trim())
    } else if let Some(idx) = work_lower.find(" from ") {
        (work[..idx].trim(), work[idx + 6..].trim())
    } else {
        ("", work)
    };

    if !cols_part.is_empty() && cols_part != "*" && cols_part != ".*" {
        for c in cols_part.split(',') {
            let ct = c.trim();
            if !ct.is_empty() {
                b.columns.push(ct.to_owned());
            }
        }
    }

    // Split `after_from` into entity + optional `where ...` / `order by ...` / `limit ...`
    let af_lower = after_from.to_ascii_lowercase();
    let entity_end = [
        af_lower.find(" where "),
        af_lower.find(" order by "),
        af_lower.find(" limit "),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(after_from.len());

    let ent_token = after_from[..entity_end].trim();
    if let Some(ent) = ent_token.split_whitespace().next()
        && !ent.is_empty()
    {
        b.entity = Some(ent.trim_matches(['"', '\'', '`']).to_owned());
    }

    if let Some(w_idx) = af_lower.find(" where ") {
        let w_start = w_idx + 7;
        let w_end = [
            af_lower[w_start..].find(" order by ").map(|i| w_start + i),
            af_lower[w_start..].find(" limit ").map(|i| w_start + i),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(after_from.len());
        if let Some(f) = parse_simple_cql_where(after_from[w_start..w_end].trim()) {
            b.filter = Some(match b.filter.take() {
                Some(prev) => FilterExpr::And(Box::new(prev), Box::new(f)),
                None => f,
            });
        }
    }

    if let Some(o_idx) = af_lower.find(" order by ") {
        let o_start = o_idx + 10;
        let o_end = af_lower[o_start..]
            .find(" limit ")
            .map(|i| o_start + i)
            .unwrap_or(after_from.len());
        for part in after_from[o_start..o_end].split(',') {
            let mut ws = part.split_whitespace();
            if let Some(field) = ws.next() {
                let desc = ws.next().is_some_and(|d| d.eq_ignore_ascii_case("desc"));
                b.order_by.push(OrderBy {
                    field: field.to_owned(),
                    descending: desc,
                });
            }
        }
    }

    if let Some(l_idx) = af_lower.find(" limit ") {
        let l_str = after_from[l_idx + 7..].trim();
        if let Some(n_str) = l_str.split_whitespace().next()
            && let Ok(n) = n_str.parse::<usize>()
        {
            b.limit = Some(n);
        }
    }
}

fn parse_simple_cql_where(clause: &str) -> Option<FilterExpr> {
    let trimmed = clause.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split on top-level ` and ` (case-insensitive)
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(" and ") {
        let left = parse_simple_cql_where(&trimmed[..idx])?;
        let right = parse_simple_cql_where(&trimmed[idx + 5..])?;
        return Some(FilterExpr::And(Box::new(left), Box::new(right)));
    }
    for (op_str, kind) in [
        (">=", "ge"),
        ("<=", "le"),
        ("!=", "ne"),
        ("<>", "ne"),
        ("=", "eq"),
        (">", "gt"),
        ("<", "lt"),
    ] {
        if let Some((lhs, rhs)) = trimmed.split_once(op_str) {
            let field = lhs.trim().trim_matches(['"', '`']).to_owned();
            let raw_val = rhs.trim();
            let val = if (raw_val.starts_with('\'') && raw_val.ends_with('\''))
                || (raw_val.starts_with('"') && raw_val.ends_with('"'))
            {
                Value::String(raw_val[1..raw_val.len().saturating_sub(1)].to_owned())
            } else if let Ok(i) = raw_val.parse::<i64>() {
                json!(i)
            } else if let Ok(f) = raw_val.parse::<f64>() {
                json!(f)
            } else if raw_val.eq_ignore_ascii_case("true") {
                Value::Bool(true)
            } else if raw_val.eq_ignore_ascii_case("false") {
                Value::Bool(false)
            } else {
                Value::String(raw_val.to_owned())
            };
            return Some(match kind {
                "ge" => FilterExpr::Ge(field, val),
                "le" => FilterExpr::Le(field, val),
                "ne" => FilterExpr::Ne(field, val),
                "gt" => FilterExpr::Gt(field, val),
                "lt" => FilterExpr::Lt(field, val),
                _ => FilterExpr::Eq(field, val),
            });
        }
    }
    None
}

fn call_rpt_predict(this_val: &JsValue, args: Vec<JsValue>) -> Result<JsValue, JsError> {
    let model = extract_nested_str(this_val, "__config", "model")
        .or_else(|| extract_nested_str(this_val, "__config", "modelName"))
        .unwrap_or_else(|| "sap-rpt-1-small".to_owned());

    // Support both `client.predict({ rows, prediction_config })` and `client.predict(schema, data)`
    let payload = if args.len() >= 2 {
        js_to_json(&args[1])
    } else {
        args.first().map(js_to_json).unwrap_or_else(|| json!({}))
    };

    let rows: Vec<Value> = payload
        .get("rows")
        .or_else(|| payload.get("data"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| {
            if let Value::Array(arr) = &payload {
                arr.clone()
            } else {
                Vec::new()
            }
        });

    let target_cols: Vec<String> = payload
        .pointer("/prediction_config/target_columns")
        .or_else(|| payload.get("target_columns"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .or_else(|| v.get("name").and_then(Value::as_str))
                        .map(ToOwned::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();

    let placeholder = payload
        .pointer("/prediction_config/prediction_placeholder")
        .and_then(Value::as_str)
        .unwrap_or("[PREDICT]");

    // Collect observed non-placeholder values per column from context rows for deterministic inference
    let mut column_samples: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for row in &rows {
        if let Value::Object(map) = row {
            for (k, v) in map {
                if v.as_str() != Some(placeholder) && !v.is_null() {
                    column_samples.entry(k.clone()).or_default().push(v.clone());
                }
            }
        }
    }

    let mut predictions = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        let Some(map) = row.as_object() else {
            continue;
        };
        let mut pred_row = Map::new();
        let mut had_prediction = false;
        for (k, v) in map {
            let is_placeholder = v.as_str() == Some(placeholder);
            let is_target_null = v.is_null() && target_cols.iter().any(|tc| tc == k);
            if is_placeholder || is_target_null {
                had_prediction = true;
                let predicted_val = if let Some(samples) = column_samples.get(k)
                    && !samples.is_empty()
                {
                    if samples.iter().all(Value::is_number) {
                        let sum: f64 = samples.iter().filter_map(Value::as_f64).sum();
                        let avg = ((sum / samples.len() as f64) * 100.0).round() / 100.0;
                        json!(avg)
                    } else {
                        samples[idx % samples.len()].clone()
                    }
                } else {
                    json!("PREDICTED")
                };
                pred_row.insert(
                    k.clone(),
                    json!([{ "prediction": predicted_val, "confidence": 0.92 }]),
                );
            }
        }
        if had_prediction {
            predictions.push(Value::Object(pred_row));
        }
    }

    if predictions.is_empty() && !target_cols.is_empty() {
        let mut pred_row = Map::new();
        for tc in &target_cols {
            let val = column_samples
                .get(tc)
                .and_then(|s| s.first())
                .cloned()
                .unwrap_or_else(|| json!("PREDICTED"));
            pred_row.insert(
                tc.clone(),
                json!([{ "prediction": val, "confidence": 0.90 }]),
            );
        }
        predictions.push(Value::Object(pred_row));
    }

    let rows_predicted = predictions.len();
    Ok(json_to_js(&json!({
        "predictions": predictions,
        "data": { "predictions": predictions },
        "metadata": {
            "model": model,
            "platform": "SAP Business AI Platform",
            "rows_predicted": rows_predicted
        },
        "status": "success"
    })))
}

fn recursive_split_text(
    text: &str,
    chunk_size: usize,
    chunk_overlap: usize,
    fuel: &mut FuelMeter,
) -> Result<Vec<String>, JsError> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Ok(Vec::new());
    }
    if chars.len() <= chunk_size {
        return Ok(vec![text.to_owned()]);
    }

    let mut chunks = Vec::new();
    let step = chunk_size.saturating_sub(chunk_overlap).max(1);
    let mut start = 0usize;
    while start < chars.len() {
        fuel.consume(1)?;
        let raw_end = (start + chunk_size).min(chars.len());
        let mut end = raw_end;
        // Prefer splitting on paragraph, newline, or space boundary within the second half of the chunk
        if raw_end < chars.len() {
            let min_break = start + (chunk_size / 2);
            if let Some(pos) = (min_break..raw_end)
                .rev()
                .find(|&i| chars[i] == '\n' || chars[i] == ' ')
            {
                end = pos;
            }
        }
        let chunk: String = chars[start..end].iter().collect();
        let trimmed = chunk.trim().to_owned();
        if !trimmed.is_empty() {
            chunks.push(trimmed);
        }
        if raw_end >= chars.len() {
            break;
        }
        let next_start = end.saturating_sub(chunk_overlap);
        start = if next_start <= start {
            start + step
        } else {
            next_start
        };
    }
    Ok(chunks)
}

fn build_path_module() -> JsValue {
    let mut m = BTreeMap::new();
    for op in ["join", "resolve", "basename", "dirname", "extname"] {
        m.insert(op.into(), JsValue::Native(NativeFn::PathFn(op)));
    }
    m.insert("sep".into(), JsValue::String("/".into()));
    JsValue::Object(Rc::new(RefCell::new(m)))
}

fn eval_path_fn(op: &str, args: &[JsValue]) -> JsValue {
    match op {
        "join" => {
            let parts: Vec<String> = args
                .iter()
                .map(js_to_string)
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                return JsValue::String(".".into());
            }
            JsValue::String(normalize_posix_path(&parts.join("/")))
        }
        "resolve" => {
            let mut acc = String::from("/");
            for a in args {
                let s = js_to_string(a).replace('\\', "/");
                if s.is_empty() {
                    continue;
                }
                if s.starts_with('/') {
                    acc = s;
                } else {
                    acc.push('/');
                    acc.push_str(&s);
                }
            }
            JsValue::String(normalize_posix_path(&acc))
        }
        "basename" => {
            let raw = args.first().map(js_to_string).unwrap_or_default();
            let norm = raw.replace('\\', "/");
            let trimmed = norm.trim_end_matches('/');
            let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
            let out = if let Some(ext_val) = args.get(1) {
                let ext = js_to_string(ext_val);
                if !ext.is_empty() && base.ends_with(&ext) {
                    &base[..base.len() - ext.len()]
                } else {
                    base
                }
            } else {
                base
            };
            JsValue::String(out.to_owned())
        }
        "dirname" => {
            let raw = args.first().map(js_to_string).unwrap_or_default();
            let norm = raw.replace('\\', "/");
            let trimmed = norm.trim_end_matches('/');
            if trimmed.is_empty() {
                return JsValue::String(if norm.starts_with('/') { "/" } else { "." }.into());
            }
            match trimmed.rsplit_once('/') {
                Some(("", _)) => JsValue::String("/".into()),
                Some((dir, _)) => JsValue::String(dir.to_owned()),
                None => JsValue::String(".".into()),
            }
        }
        "extname" => {
            let raw = args.first().map(js_to_string).unwrap_or_default();
            let norm = raw.replace('\\', "/");
            let base = norm.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            if let Some(dot) = base.rfind('.')
                && dot > 0
            {
                return JsValue::String(base[dot..].to_owned());
            }
            JsValue::String(String::new())
        }
        _ => JsValue::String(String::new()),
    }
}
