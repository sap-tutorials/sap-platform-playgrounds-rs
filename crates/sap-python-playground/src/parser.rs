//! Pure-Rust Python 3 recursive-descent AST parser.

use crate::lexer::{Span, SyntaxError, Token, TokenKind, tokenize};

#[derive(Debug, Clone)]
pub struct Program {
    pub stmts: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Expr(Expr),
    Assign {
        targets: Vec<Target>,
        value: Expr,
    },
    AugAssign {
        target: Target,
        op: BinOp,
        value: Expr,
    },
    If {
        cond: Expr,
        body: Vec<Stmt>,
        elifs: Vec<(Expr, Vec<Stmt>)>,
        else_body: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    For {
        target: Target,
        iter: Expr,
        body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    Break,
    Continue,
    Pass,
    Return(Option<Expr>),
    FunctionDef {
        name: String,
        params: Vec<Param>,
        body: Vec<Stmt>,
        decorators: Vec<Expr>,
    },
    ClassDef {
        name: String,
        bases: Vec<Expr>,
        body: Vec<Stmt>,
        decorators: Vec<Expr>,
    },
    With {
        items: Vec<(Expr, Option<Target>)>,
        body: Vec<Stmt>,
    },
    Try {
        body: Vec<Stmt>,
        handlers: Vec<ExceptHandler>,
        else_body: Vec<Stmt>,
        finally_body: Vec<Stmt>,
    },
    Raise {
        exc: Option<Expr>,
    },
    Import {
        names: Vec<(String, Option<String>)>,
    },
    ImportFrom {
        module: String,
        names: Vec<(String, Option<String>)>,
    },
    Assert {
        test: Expr,
        msg: Option<Expr>,
    },
    Del(Vec<Target>),
    Global(Vec<String>),
    Nonlocal(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct ExceptHandler {
    pub exc_type: Option<Expr>,
    pub name: Option<String>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamKind {
    Normal,
    VarArgs,
    KwArgs,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub default: Option<Expr>,
    pub kind: ParamKind,
}

#[derive(Debug, Clone)]
pub enum Target {
    Name(String),
    Attr(Box<Expr>, String),
    Subscript(Box<Expr>, Box<Expr>),
    Tuple(Vec<Target>),
    Starred(Box<Target>),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    FString(Vec<FStringPart>),
    Name(String),
    UnaryOp {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Await(Box<Expr>),
    BinOp {
        left: Box<Expr>,
        op: BinOp,
        right: Box<Expr>,
    },
    BoolOp {
        op: BoolOp,
        values: Vec<Expr>,
    },
    Compare {
        left: Box<Expr>,
        ops: Vec<CmpOp>,
        comparators: Vec<Expr>,
    },
    IfExp {
        body: Box<Expr>,
        cond: Box<Expr>,
        orelse: Box<Expr>,
    },
    Lambda {
        params: Vec<Param>,
        body: Box<Expr>,
    },
    Call {
        func: Box<Expr>,
        args: Vec<CallArg>,
    },
    Attribute {
        value: Box<Expr>,
        attr: String,
    },
    Subscript {
        value: Box<Expr>,
        index: SubscriptIndex,
    },
    List(Vec<ListItem>),
    Tuple(Vec<ListItem>),
    Set(Vec<ListItem>),
    Dict(Vec<DictEntry>),
    ListComp {
        elt: Box<Expr>,
        generators: Vec<Comprehension>,
    },
    DictComp {
        key: Box<Expr>,
        value: Box<Expr>,
        generators: Vec<Comprehension>,
    },
    SetComp {
        elt: Box<Expr>,
        generators: Vec<Comprehension>,
    },
    GeneratorExp {
        elt: Box<Expr>,
        generators: Vec<Comprehension>,
    },
}

#[derive(Debug, Clone)]
pub enum FStringPart {
    Literal(String),
    Formatted {
        expr: Box<Expr>,
        format_spec: Option<String>,
        conversion: Option<char>,
    },
}

#[derive(Debug, Clone)]
pub enum CallArg {
    Positional(Expr),
    Starred(Expr),
    Keyword(String, Expr),
    DoubleStarred(Expr),
}

#[derive(Debug, Clone)]
pub enum ListItem {
    Normal(Expr),
    Starred(Expr),
}

#[derive(Debug, Clone)]
pub enum DictEntry {
    Pair(Expr, Expr),
    Unpack(Expr),
}

#[derive(Debug, Clone)]
pub enum SubscriptIndex {
    Index(Box<Expr>),
    Slice {
        lower: Option<Box<Expr>>,
        upper: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
}

#[derive(Debug, Clone)]
pub struct Comprehension {
    pub target: Target,
    pub iter: Expr,
    pub ifs: Vec<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Pos,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolOp {
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    NotIn,
    Is,
    IsNot,
}

pub fn parse(source: &str) -> Result<Program, SyntaxError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(tokens);
    parser.parse_program()
}

pub fn parse_expression(
    source: &str,
    base_line: usize,
    base_col: usize,
) -> Result<Expr, SyntaxError> {
    let tokens = tokenize(source).map_err(|mut e| {
        e.line = base_line;
        e.col = base_col;
        e
    })?;
    let mut parser = Parser::new(tokens);
    let expr = parser.parse_expr().map_err(|mut e| {
        e.line = base_line;
        e.col = base_col;
        e
    })?;
    parser.skip_newlines();
    if !parser.check(&TokenKind::Eof) {
        return Err(SyntaxError::new(
            "Unexpected trailing tokens in expression",
            base_line,
            base_col,
        ));
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("tokens always end with Eof"))
    }

    fn peek_offset(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("tokens always end with Eof"))
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn check(&self, kind: &TokenKind) -> bool {
        &self.peek().kind == kind
    }

    fn match_tok(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind, msg: &str) -> Result<Token, SyntaxError> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            let sp = self.peek().span;
            Err(SyntaxError::new(
                format!("{msg} (found {:?})", self.peek().kind),
                sp.line,
                sp.col,
            ))
        }
    }

    fn expect_ident(&mut self, msg: &str) -> Result<String, SyntaxError> {
        let tok = self.peek().clone();
        if let TokenKind::Ident(name) = tok.kind {
            self.advance();
            Ok(name)
        } else {
            Err(SyntaxError::new(
                format!("{msg} (found {:?})", tok.kind),
                tok.span.line,
                tok.span.col,
            ))
        }
    }

    fn skip_newlines(&mut self) {
        while self.check(&TokenKind::Newline) {
            self.advance();
        }
    }

    fn parse_program(&mut self) -> Result<Program, SyntaxError> {
        let mut stmts = Vec::new();
        self.skip_newlines();
        while !self.check(&TokenKind::Eof) {
            self.parse_stmt_into(&mut stmts)?;
            self.skip_newlines();
        }
        Ok(Program { stmts })
    }

    fn parse_stmt_into(&mut self, out: &mut Vec<Stmt>) -> Result<(), SyntaxError> {
        match self.peek().kind {
            TokenKind::If => out.push(self.parse_if()?),
            TokenKind::While => out.push(self.parse_while()?),
            TokenKind::For => out.push(self.parse_for()?),
            TokenKind::Def => out.push(self.parse_funcdef(Vec::new())?),
            TokenKind::Class => out.push(self.parse_classdef(Vec::new())?),
            TokenKind::At => out.push(self.parse_decorated()?),
            TokenKind::With => out.push(self.parse_with()?),
            TokenKind::Try => out.push(self.parse_try()?),
            TokenKind::Async => out.push(self.parse_async_stmt(Vec::new())?),
            _ => {
                self.parse_simple_stmt_line(out)?;
            }
        }
        Ok(())
    }

    fn parse_simple_stmt_line(&mut self, out: &mut Vec<Stmt>) -> Result<(), SyntaxError> {
        loop {
            out.push(self.parse_simple_stmt()?);
            if self.match_tok(&TokenKind::Semi) {
                if self.check(&TokenKind::Newline)
                    || self.check(&TokenKind::Eof)
                    || self.check(&TokenKind::Dedent)
                {
                    break;
                }
            } else {
                break;
            }
        }
        if !self.check(&TokenKind::Eof) && !self.check(&TokenKind::Dedent) {
            self.expect(&TokenKind::Newline, "Expected newline after statement")?;
        }
        Ok(())
    }

    fn parse_simple_stmt(&mut self) -> Result<Stmt, SyntaxError> {
        let sp = self.peek().span;
        let kind = match self.peek().kind {
            TokenKind::Pass => {
                self.advance();
                StmtKind::Pass
            }
            TokenKind::Break => {
                self.advance();
                StmtKind::Break
            }
            TokenKind::Continue => {
                self.advance();
                StmtKind::Continue
            }
            TokenKind::Return => {
                self.advance();
                if self.check(&TokenKind::Newline)
                    || self.check(&TokenKind::Semi)
                    || self.check(&TokenKind::Eof)
                    || self.check(&TokenKind::Dedent)
                {
                    StmtKind::Return(None)
                } else {
                    StmtKind::Return(Some(self.parse_tuple_or_expr()?))
                }
            }
            TokenKind::Raise => {
                self.advance();
                if self.check(&TokenKind::Newline)
                    || self.check(&TokenKind::Semi)
                    || self.check(&TokenKind::Eof)
                    || self.check(&TokenKind::Dedent)
                {
                    StmtKind::Raise { exc: None }
                } else {
                    let exc = self.parse_expr()?;
                    if self.match_tok(&TokenKind::From) {
                        let _cause = self.parse_expr()?;
                    }
                    StmtKind::Raise { exc: Some(exc) }
                }
            }
            TokenKind::Import => self.parse_import()?,
            TokenKind::From => self.parse_import_from()?,
            TokenKind::Assert => {
                self.advance();
                let test = self.parse_expr()?;
                let msg = if self.match_tok(&TokenKind::Comma) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                StmtKind::Assert { test, msg }
            }
            TokenKind::Del => {
                self.advance();
                let expr = self.parse_tuple_or_expr()?;
                let target = expr_to_target(&expr)?;
                let targets = match target {
                    Target::Tuple(ts) => ts,
                    other => vec![other],
                };
                StmtKind::Del(targets)
            }
            TokenKind::Global => {
                self.advance();
                let mut names = vec![self.expect_ident("Expected identifier after global")?];
                while self.match_tok(&TokenKind::Comma) {
                    names.push(self.expect_ident("Expected identifier")?);
                }
                StmtKind::Global(names)
            }
            TokenKind::Nonlocal => {
                self.advance();
                let mut names = vec![self.expect_ident("Expected identifier after nonlocal")?];
                while self.match_tok(&TokenKind::Comma) {
                    names.push(self.expect_ident("Expected identifier")?);
                }
                StmtKind::Nonlocal(names)
            }
            _ => {
                let first = self.parse_starred_tuple_or_expr()?;

                // Type-annotated assignment: `x: int = 5` or `x: int`
                if self.match_tok(&TokenKind::Colon) {
                    let _annotation = self.parse_expr()?;
                    if self.match_tok(&TokenKind::Eq) {
                        let value = self.parse_tuple_or_expr()?;
                        let target = expr_to_target(&first)?;
                        return Ok(Stmt {
                            kind: StmtKind::Assign {
                                targets: vec![target],
                                value,
                            },
                            line: sp.line,
                            col: sp.col,
                        });
                    }
                    return Ok(Stmt {
                        kind: StmtKind::Pass,
                        line: sp.line,
                        col: sp.col,
                    });
                }

                // Augmented assignment
                if let Some(op) = self.match_aug_op() {
                    let target = expr_to_target(&first)?;
                    let value = self.parse_tuple_or_expr()?;
                    return Ok(Stmt {
                        kind: StmtKind::AugAssign { target, op, value },
                        line: sp.line,
                        col: sp.col,
                    });
                }

                // Standard / chained assignment
                if self.check(&TokenKind::Eq) {
                    let mut exprs = vec![first];
                    while self.match_tok(&TokenKind::Eq) {
                        exprs.push(self.parse_starred_tuple_or_expr()?);
                    }
                    let value = exprs.pop().expect("at least 2 exprs");
                    let mut targets = Vec::with_capacity(exprs.len());
                    for e in exprs {
                        targets.push(expr_to_target(&e)?);
                    }
                    StmtKind::Assign { targets, value }
                } else {
                    StmtKind::Expr(first)
                }
            }
        };

        Ok(Stmt {
            kind,
            line: sp.line,
            col: sp.col,
        })
    }

    fn match_aug_op(&mut self) -> Option<BinOp> {
        let op = match self.peek().kind {
            TokenKind::PlusEq => BinOp::Add,
            TokenKind::MinusEq => BinOp::Sub,
            TokenKind::StarEq => BinOp::Mul,
            TokenKind::SlashEq => BinOp::Div,
            TokenKind::DoubleSlashEq => BinOp::FloorDiv,
            TokenKind::PercentEq => BinOp::Mod,
            TokenKind::DoubleStarEq => BinOp::Pow,
            _ => return None,
        };
        self.advance();
        Some(op)
    }

    fn parse_dotted_name(&mut self) -> Result<String, SyntaxError> {
        let mut name = self.expect_ident("Expected module name")?;
        while self.match_tok(&TokenKind::Dot) {
            name.push('.');
            name.push_str(&self.expect_ident("Expected identifier after '.'")?);
        }
        Ok(name)
    }

    fn parse_import(&mut self) -> Result<StmtKind, SyntaxError> {
        self.advance(); // import
        let mut names = Vec::new();
        loop {
            let mod_name = self.parse_dotted_name()?;
            let alias = if self.match_tok(&TokenKind::As) {
                Some(self.expect_ident("Expected alias after 'as'")?)
            } else {
                None
            };
            names.push((mod_name, alias));
            if !self.match_tok(&TokenKind::Comma) {
                break;
            }
        }
        Ok(StmtKind::Import { names })
    }

    fn parse_import_from(&mut self) -> Result<StmtKind, SyntaxError> {
        self.advance(); // from
        let mut leading_dots = String::new();
        while self.match_tok(&TokenKind::Dot) {
            leading_dots.push('.');
        }
        let module = if matches!(self.peek().kind, TokenKind::Ident(_)) {
            format!("{leading_dots}{}", self.parse_dotted_name()?)
        } else {
            leading_dots
        };
        self.expect(&TokenKind::Import, "Expected 'import'")?;

        let mut names = Vec::new();
        if self.match_tok(&TokenKind::Star) {
            names.push(("*".to_owned(), None));
        } else {
            let paren = self.match_tok(&TokenKind::LParen);
            loop {
                if paren && self.check(&TokenKind::RParen) {
                    break;
                }
                let item = self.expect_ident("Expected imported symbol name")?;
                let alias = if self.match_tok(&TokenKind::As) {
                    Some(self.expect_ident("Expected alias after 'as'")?)
                } else {
                    None
                };
                names.push((item, alias));
                if !self.match_tok(&TokenKind::Comma) {
                    break;
                }
            }
            if paren {
                self.expect(&TokenKind::RParen, "Expected ')' after import list")?;
            }
        }

        Ok(StmtKind::ImportFrom { module, names })
    }

    fn parse_suite(&mut self) -> Result<Vec<Stmt>, SyntaxError> {
        if self.match_tok(&TokenKind::Newline) {
            self.skip_newlines();
            self.expect(&TokenKind::Indent, "Expected an indented block")?;
            let mut stmts = Vec::new();
            self.skip_newlines();
            while !self.check(&TokenKind::Dedent) && !self.check(&TokenKind::Eof) {
                self.parse_stmt_into(&mut stmts)?;
                self.skip_newlines();
            }
            self.expect(&TokenKind::Dedent, "Expected dedent after block")?;
            Ok(stmts)
        } else {
            let mut stmts = Vec::new();
            self.parse_simple_stmt_line(&mut stmts)?;
            Ok(stmts)
        }
    }

    fn parse_if(&mut self) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // if
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "Expected ':' after if condition")?;
        let body = self.parse_suite()?;
        self.skip_newlines();

        let mut elifs = Vec::new();
        while self.match_tok(&TokenKind::Elif) {
            let econd = self.parse_expr()?;
            self.expect(&TokenKind::Colon, "Expected ':' after elif condition")?;
            let ebody = self.parse_suite()?;
            elifs.push((econd, ebody));
            self.skip_newlines();
        }

        let else_body = if self.match_tok(&TokenKind::Else) {
            self.expect(&TokenKind::Colon, "Expected ':' after else")?;
            self.parse_suite()?
        } else {
            Vec::new()
        };

        Ok(Stmt {
            kind: StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // while
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "Expected ':' after while condition")?;
        let body = self.parse_suite()?;
        self.skip_newlines();
        let else_body = if self.match_tok(&TokenKind::Else) {
            self.expect(&TokenKind::Colon, "Expected ':' after else")?;
            self.parse_suite()?
        } else {
            Vec::new()
        };
        Ok(Stmt {
            kind: StmtKind::While {
                cond,
                body,
                else_body,
            },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_for(&mut self) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // for
        let target = self.parse_for_target()?;
        self.expect(&TokenKind::In, "Expected 'in' in for statement")?;
        let iter = self.parse_tuple_or_expr()?;
        self.expect(&TokenKind::Colon, "Expected ':' after for iterable")?;
        let body = self.parse_suite()?;
        self.skip_newlines();
        let else_body = if self.match_tok(&TokenKind::Else) {
            self.expect(&TokenKind::Colon, "Expected ':' after else")?;
            self.parse_suite()?
        } else {
            Vec::new()
        };
        Ok(Stmt {
            kind: StmtKind::For {
                target,
                iter,
                body,
                else_body,
            },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_for_target(&mut self) -> Result<Target, SyntaxError> {
        let mut items = vec![self.parse_single_target()?];
        let mut is_tuple = false;
        while self.match_tok(&TokenKind::Comma) {
            is_tuple = true;
            if self.check(&TokenKind::In) {
                break;
            }
            items.push(self.parse_single_target()?);
        }
        if is_tuple {
            Ok(Target::Tuple(items))
        } else {
            Ok(items.pop().expect("at least one target"))
        }
    }

    fn parse_single_target(&mut self) -> Result<Target, SyntaxError> {
        if self.match_tok(&TokenKind::Star) {
            let inner = self.parse_single_target()?;
            return Ok(Target::Starred(Box::new(inner)));
        }
        if self.match_tok(&TokenKind::LParen) {
            let mut items = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                items.push(self.parse_single_target()?);
                if !self.match_tok(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "Expected ')' in target")?;
            return if items.len() == 1 {
                Ok(items.pop().expect("len 1"))
            } else {
                Ok(Target::Tuple(items))
            };
        }
        let expr = self.parse_postfix()?;
        expr_to_target(&expr)
    }

    fn parse_decorated(&mut self) -> Result<Stmt, SyntaxError> {
        let mut decorators = Vec::new();
        while self.match_tok(&TokenKind::At) {
            decorators.push(self.parse_expr()?);
            self.expect(&TokenKind::Newline, "Expected newline after decorator")?;
            self.skip_newlines();
        }
        match self.peek().kind {
            TokenKind::Def => self.parse_funcdef(decorators),
            TokenKind::Async => self.parse_async_stmt(decorators),
            TokenKind::Class => self.parse_classdef(decorators),
            _ => {
                let sp = self.peek().span;
                Err(SyntaxError::new(
                    "Expected 'def', 'async def', or 'class' after decorator",
                    sp.line,
                    sp.col,
                ))
            }
        }
    }

    fn parse_async_stmt(&mut self, decorators: Vec<Expr>) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // async
        match self.peek().kind {
            TokenKind::Def => self.parse_funcdef(decorators),
            TokenKind::For if decorators.is_empty() => self.parse_for(),
            TokenKind::With if decorators.is_empty() => self.parse_with(),
            _ => Err(SyntaxError::new(
                "Expected 'def', 'for', or 'with' after 'async'",
                sp.line,
                sp.col,
            )),
        }
    }

    fn parse_funcdef(&mut self, decorators: Vec<Expr>) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // def
        let name = self.expect_ident("Expected function name")?;
        self.expect(&TokenKind::LParen, "Expected '(' after function name")?;
        let params = self.parse_params(&TokenKind::RParen)?;
        self.expect(&TokenKind::RParen, "Expected ')' after parameters")?;
        if self.match_tok(&TokenKind::Arrow) {
            let _ret_type = self.parse_expr()?;
        }
        self.expect(&TokenKind::Colon, "Expected ':' after function signature")?;
        let body = self.parse_suite()?;
        Ok(Stmt {
            kind: StmtKind::FunctionDef {
                name,
                params,
                body,
                decorators,
            },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_params(&mut self, stop: &TokenKind) -> Result<Vec<Param>, SyntaxError> {
        let mut params = Vec::new();
        while !self.check(stop) && !self.check(&TokenKind::Eof) {
            let kind = if self.match_tok(&TokenKind::DoubleStar) {
                ParamKind::KwArgs
            } else if self.match_tok(&TokenKind::Star) {
                if self.check(&TokenKind::Comma) || self.check(stop) {
                    // Bare `*` keyword-only separator
                    self.match_tok(&TokenKind::Comma);
                    continue;
                }
                ParamKind::VarArgs
            } else {
                ParamKind::Normal
            };

            // Support `/` positional-only separator
            if self.match_tok(&TokenKind::Slash) {
                self.match_tok(&TokenKind::Comma);
                continue;
            }

            let name = self.expect_ident("Expected parameter name")?;
            if stop == &TokenKind::RParen && self.match_tok(&TokenKind::Colon) {
                let _ann = self.parse_expr()?;
            }
            let default = if kind == ParamKind::Normal && self.match_tok(&TokenKind::Eq) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            params.push(Param {
                name,
                default,
                kind,
            });
            if !self.match_tok(&TokenKind::Comma) {
                break;
            }
        }
        Ok(params)
    }

    fn parse_classdef(&mut self, decorators: Vec<Expr>) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // class
        let name = self.expect_ident("Expected class name")?;
        let mut bases = Vec::new();
        if self.match_tok(&TokenKind::LParen) {
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                bases.push(self.parse_expr()?);
                if !self.match_tok(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "Expected ')' after class bases")?;
        }
        self.expect(&TokenKind::Colon, "Expected ':' after class header")?;
        let body = self.parse_suite()?;
        Ok(Stmt {
            kind: StmtKind::ClassDef {
                name,
                bases,
                body,
                decorators,
            },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_with(&mut self) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // with
        let mut items = Vec::new();
        loop {
            let ctx = self.parse_expr()?;
            let as_target = if self.match_tok(&TokenKind::As) {
                Some(self.parse_single_target()?)
            } else {
                None
            };
            items.push((ctx, as_target));
            if !self.match_tok(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::Colon, "Expected ':' after with item")?;
        let body = self.parse_suite()?;
        Ok(Stmt {
            kind: StmtKind::With { items, body },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_try(&mut self) -> Result<Stmt, SyntaxError> {
        let sp = self.advance().span; // try
        self.expect(&TokenKind::Colon, "Expected ':' after try")?;
        let body = self.parse_suite()?;
        self.skip_newlines();

        let mut handlers = Vec::new();
        while self.match_tok(&TokenKind::Except) {
            let (exc_type, name) = if self.check(&TokenKind::Colon) {
                (None, None)
            } else {
                let ty = self.parse_expr()?;
                let n = if self.match_tok(&TokenKind::As) {
                    Some(self.expect_ident("Expected exception variable name")?)
                } else {
                    None
                };
                (Some(ty), n)
            };
            self.expect(&TokenKind::Colon, "Expected ':' after except")?;
            let hbody = self.parse_suite()?;
            handlers.push(ExceptHandler {
                exc_type,
                name,
                body: hbody,
            });
            self.skip_newlines();
        }

        let else_body = if self.match_tok(&TokenKind::Else) {
            self.expect(&TokenKind::Colon, "Expected ':' after else")?;
            let b = self.parse_suite()?;
            self.skip_newlines();
            b
        } else {
            Vec::new()
        };

        let finally_body = if self.match_tok(&TokenKind::Finally) {
            self.expect(&TokenKind::Colon, "Expected ':' after finally")?;
            self.parse_suite()?
        } else {
            Vec::new()
        };

        if handlers.is_empty() && finally_body.is_empty() {
            return Err(SyntaxError::new(
                "Expected 'except' or 'finally' after 'try' block",
                sp.line,
                sp.col,
            ));
        }

        Ok(Stmt {
            kind: StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            },
            line: sp.line,
            col: sp.col,
        })
    }

    // ---------------- Expressions ----------------

    fn parse_tuple_or_expr(&mut self) -> Result<Expr, SyntaxError> {
        let first = self.parse_expr()?;
        if !self.check(&TokenKind::Comma) {
            return Ok(first);
        }
        let line = first.line;
        let col = first.col;
        let mut items = vec![ListItem::Normal(first)];
        while self.match_tok(&TokenKind::Comma) {
            if matches!(
                self.peek().kind,
                TokenKind::Newline
                    | TokenKind::Semi
                    | TokenKind::Eof
                    | TokenKind::Dedent
                    | TokenKind::Colon
                    | TokenKind::Eq
            ) {
                break;
            }
            items.push(ListItem::Normal(self.parse_expr()?));
        }
        Ok(Expr {
            kind: ExprKind::Tuple(items),
            line,
            col,
        })
    }

    fn parse_starred_tuple_or_expr(&mut self) -> Result<Expr, SyntaxError> {
        let sp = self.peek().span;
        let first = if self.match_tok(&TokenKind::Star) {
            ListItem::Starred(self.parse_expr()?)
        } else {
            ListItem::Normal(self.parse_expr()?)
        };
        if !self.check(&TokenKind::Comma) {
            return match first {
                ListItem::Normal(e) => Ok(e),
                ListItem::Starred(e) => Ok(Expr {
                    kind: ExprKind::Tuple(vec![ListItem::Starred(e)]),
                    line: sp.line,
                    col: sp.col,
                }),
            };
        }
        let mut items = vec![first];
        while self.match_tok(&TokenKind::Comma) {
            if matches!(
                self.peek().kind,
                TokenKind::Newline
                    | TokenKind::Semi
                    | TokenKind::Eof
                    | TokenKind::Dedent
                    | TokenKind::Eq
                    | TokenKind::Colon
            ) {
                break;
            }
            if self.match_tok(&TokenKind::Star) {
                items.push(ListItem::Starred(self.parse_expr()?));
            } else {
                items.push(ListItem::Normal(self.parse_expr()?));
            }
        }
        Ok(Expr {
            kind: ExprKind::Tuple(items),
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_expr(&mut self) -> Result<Expr, SyntaxError> {
        if self.check(&TokenKind::Lambda) {
            return self.parse_lambda();
        }
        let expr = self.parse_or()?;
        if self.match_tok(&TokenKind::If) {
            let line = expr.line;
            let col = expr.col;
            let cond = self.parse_or()?;
            self.expect(
                &TokenKind::Else,
                "Expected 'else' in conditional expression",
            )?;
            let orelse = self.parse_expr()?;
            return Ok(Expr {
                kind: ExprKind::IfExp {
                    body: Box::new(expr),
                    cond: Box::new(cond),
                    orelse: Box::new(orelse),
                },
                line,
                col,
            });
        }
        Ok(expr)
    }

    fn parse_lambda(&mut self) -> Result<Expr, SyntaxError> {
        let sp = self.advance().span; // lambda
        let params = self.parse_params(&TokenKind::Colon)?;
        self.expect(&TokenKind::Colon, "Expected ':' in lambda expression")?;
        let body = self.parse_expr()?;
        Ok(Expr {
            kind: ExprKind::Lambda {
                params,
                body: Box::new(body),
            },
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_or(&mut self) -> Result<Expr, SyntaxError> {
        let first = self.parse_and()?;
        if !self.check(&TokenKind::Or) {
            return Ok(first);
        }
        let line = first.line;
        let col = first.col;
        let mut values = vec![first];
        while self.match_tok(&TokenKind::Or) {
            values.push(self.parse_and()?);
        }
        Ok(Expr {
            kind: ExprKind::BoolOp {
                op: BoolOp::Or,
                values,
            },
            line,
            col,
        })
    }

    fn parse_and(&mut self) -> Result<Expr, SyntaxError> {
        let first = self.parse_not()?;
        if !self.check(&TokenKind::And) {
            return Ok(first);
        }
        let line = first.line;
        let col = first.col;
        let mut values = vec![first];
        while self.match_tok(&TokenKind::And) {
            values.push(self.parse_not()?);
        }
        Ok(Expr {
            kind: ExprKind::BoolOp {
                op: BoolOp::And,
                values,
            },
            line,
            col,
        })
    }

    fn parse_not(&mut self) -> Result<Expr, SyntaxError> {
        if self.check(&TokenKind::Not) {
            let sp = self.advance().span;
            let operand = self.parse_not()?;
            return Ok(Expr {
                kind: ExprKind::UnaryOp {
                    op: UnaryOp::Not,
                    operand: Box::new(operand),
                },
                line: sp.line,
                col: sp.col,
            });
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<Expr, SyntaxError> {
        let left = self.parse_bitor()?;
        let mut ops = Vec::new();
        let mut comparators = Vec::new();

        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => {
                    self.advance();
                    CmpOp::Eq
                }
                TokenKind::NotEq => {
                    self.advance();
                    CmpOp::NotEq
                }
                TokenKind::Lt => {
                    self.advance();
                    CmpOp::Lt
                }
                TokenKind::LtEq => {
                    self.advance();
                    CmpOp::LtEq
                }
                TokenKind::Gt => {
                    self.advance();
                    CmpOp::Gt
                }
                TokenKind::GtEq => {
                    self.advance();
                    CmpOp::GtEq
                }
                TokenKind::In => {
                    self.advance();
                    CmpOp::In
                }
                TokenKind::Not if self.peek_offset(1).kind == TokenKind::In => {
                    self.advance();
                    self.advance();
                    CmpOp::NotIn
                }
                TokenKind::Is => {
                    self.advance();
                    if self.match_tok(&TokenKind::Not) {
                        CmpOp::IsNot
                    } else {
                        CmpOp::Is
                    }
                }
                _ => break,
            };
            ops.push(op);
            comparators.push(self.parse_bitor()?);
        }

        if ops.is_empty() {
            Ok(left)
        } else {
            let line = left.line;
            let col = left.col;
            Ok(Expr {
                kind: ExprKind::Compare {
                    left: Box::new(left),
                    ops,
                    comparators,
                },
                line,
                col,
            })
        }
    }

    fn parse_bitor(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_bitxor()?;
        while self.match_tok(&TokenKind::BitOr) {
            let line = left.line;
            let col = left.col;
            let right = self.parse_bitxor()?;
            left = Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op: BinOp::BitOr,
                    right: Box::new(right),
                },
                line,
                col,
            };
        }
        Ok(left)
    }

    fn parse_bitxor(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_bitand()?;
        while self.match_tok(&TokenKind::BitXor) {
            let line = left.line;
            let col = left.col;
            let right = self.parse_bitand()?;
            left = Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op: BinOp::BitXor,
                    right: Box::new(right),
                },
                line,
                col,
            };
        }
        Ok(left)
    }

    fn parse_bitand(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_shift()?;
        while self.match_tok(&TokenKind::BitAnd) {
            let line = left.line;
            let col = left.col;
            let right = self.parse_shift()?;
            left = Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op: BinOp::BitAnd,
                    right: Box::new(right),
                },
                line,
                col,
            };
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_arith()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Shl => BinOp::Shl,
                TokenKind::Shr => BinOp::Shr,
                _ => break,
            };
            self.advance();
            let line = left.line;
            let col = left.col;
            let right = self.parse_arith()?;
            left = Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                },
                line,
                col,
            };
        }
        Ok(left)
    }

    fn parse_arith(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_term()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let line = left.line;
            let col = left.col;
            let right = self.parse_term()?;
            left = Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                },
                line,
                col,
            };
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr, SyntaxError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::DoubleSlash => BinOp::FloorDiv,
                TokenKind::Percent => BinOp::Mod,
                _ => break,
            };
            self.advance();
            let line = left.line;
            let col = left.col;
            let right = self.parse_unary()?;
            left = Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op,
                    right: Box::new(right),
                },
                line,
                col,
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, SyntaxError> {
        let op = match self.peek().kind {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Plus => Some(UnaryOp::Pos),
            TokenKind::BitNot => Some(UnaryOp::BitNot),
            _ => None,
        };
        if let Some(op) = op {
            let sp = self.advance().span;
            let operand = self.parse_unary()?;
            return Ok(Expr {
                kind: ExprKind::UnaryOp {
                    op,
                    operand: Box::new(operand),
                },
                line: sp.line,
                col: sp.col,
            });
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<Expr, SyntaxError> {
        let left = self.parse_postfix()?;
        if self.match_tok(&TokenKind::DoubleStar) {
            let line = left.line;
            let col = left.col;
            let right = self.parse_unary()?; // right-associative, higher precedence than unary on right
            return Ok(Expr {
                kind: ExprKind::BinOp {
                    left: Box::new(left),
                    op: BinOp::Pow,
                    right: Box::new(right),
                },
                line,
                col,
            });
        }
        Ok(left)
    }

    fn parse_postfix(&mut self) -> Result<Expr, SyntaxError> {
        if self.check(&TokenKind::Await) {
            let sp = self.advance().span;
            let inner = self.parse_postfix()?;
            return Ok(Expr {
                kind: ExprKind::Await(Box::new(inner)),
                line: sp.line,
                col: sp.col,
            });
        }
        let mut expr = self.parse_atom()?;
        loop {
            let line = expr.line;
            let col = expr.col;
            if self.match_tok(&TokenKind::Dot) {
                let attr = self.expect_ident("Expected attribute name after '.'")?;
                expr = Expr {
                    kind: ExprKind::Attribute {
                        value: Box::new(expr),
                        attr,
                    },
                    line,
                    col,
                };
            } else if self.match_tok(&TokenKind::LParen) {
                let args = self.parse_call_args()?;
                self.expect(&TokenKind::RParen, "Expected ')' after arguments")?;
                expr = Expr {
                    kind: ExprKind::Call {
                        func: Box::new(expr),
                        args,
                    },
                    line,
                    col,
                };
            } else if self.match_tok(&TokenKind::LBracket) {
                let index = self.parse_subscript_index()?;
                self.expect(&TokenKind::RBracket, "Expected ']' after subscript")?;
                expr = Expr {
                    kind: ExprKind::Subscript {
                        value: Box::new(expr),
                        index,
                    },
                    line,
                    col,
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, SyntaxError> {
        let mut args = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            if self.match_tok(&TokenKind::DoubleStar) {
                args.push(CallArg::DoubleStarred(self.parse_expr()?));
            } else if self.match_tok(&TokenKind::Star) {
                args.push(CallArg::Starred(self.parse_expr()?));
            } else if matches!(self.peek().kind, TokenKind::Ident(_))
                && self.peek_offset(1).kind == TokenKind::Eq
            {
                let name = self.expect_ident("Expected keyword name")?;
                self.advance(); // =
                let val = self.parse_expr()?;
                args.push(CallArg::Keyword(name, val));
            } else {
                let first = self.parse_expr()?;
                if self.is_comprehension_start() {
                    let generators = self.parse_comprehensions()?;
                    let gen_expr = Expr {
                        line: first.line,
                        col: first.col,
                        kind: ExprKind::GeneratorExp {
                            elt: Box::new(first),
                            generators,
                        },
                    };
                    args.push(CallArg::Positional(gen_expr));
                } else {
                    args.push(CallArg::Positional(first));
                }
            }
            if !self.match_tok(&TokenKind::Comma) {
                break;
            }
        }
        Ok(args)
    }

    fn parse_subscript_index(&mut self) -> Result<SubscriptIndex, SyntaxError> {
        let sp = self.peek().span;
        let first = self.parse_single_subscript_item()?;
        if !self.check(&TokenKind::Comma) {
            return Ok(first);
        }
        let mut tuple_items = vec![ListItem::Normal(subscript_item_to_expr(first, sp))];
        while self.match_tok(&TokenKind::Comma) {
            if self.check(&TokenKind::RBracket) {
                break;
            }
            let item_sp = self.peek().span;
            let item = self.parse_single_subscript_item()?;
            tuple_items.push(ListItem::Normal(subscript_item_to_expr(item, item_sp)));
        }
        Ok(SubscriptIndex::Index(Box::new(Expr {
            kind: ExprKind::Tuple(tuple_items),
            line: sp.line,
            col: sp.col,
        })))
    }

    fn parse_single_subscript_item(&mut self) -> Result<SubscriptIndex, SyntaxError> {
        let lower = if !self.check(&TokenKind::Colon) {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };

        if !self.match_tok(&TokenKind::Colon) {
            let idx = lower.ok_or_else(|| {
                let sp = self.peek().span;
                SyntaxError::new("Expected subscript expression", sp.line, sp.col)
            })?;
            return Ok(SubscriptIndex::Index(idx));
        }

        let upper = if !self.check(&TokenKind::Colon)
            && !self.check(&TokenKind::RBracket)
            && !self.check(&TokenKind::Comma)
        {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };

        let step = if self.match_tok(&TokenKind::Colon) {
            if !self.check(&TokenKind::RBracket) && !self.check(&TokenKind::Comma) {
                Some(Box::new(self.parse_expr()?))
            } else {
                None
            }
        } else {
            None
        };

        Ok(SubscriptIndex::Slice { lower, upper, step })
    }

    fn parse_atom(&mut self) -> Result<Expr, SyntaxError> {
        let tok = self.peek().clone();
        let line = tok.span.line;
        let col = tok.span.col;

        match tok.kind {
            TokenKind::None => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::None,
                    line,
                    col,
                })
            }
            TokenKind::Bool(b) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Bool(b),
                    line,
                    col,
                })
            }
            TokenKind::Int(n) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Int(n),
                    line,
                    col,
                })
            }
            TokenKind::Float(f) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Float(f),
                    line,
                    col,
                })
            }
            TokenKind::Str(_) | TokenKind::FStr(_) => self.parse_string_concat(),
            TokenKind::Ident(name) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Name(name),
                    line,
                    col,
                })
            }
            TokenKind::LParen => self.parse_paren(),
            TokenKind::LBracket => self.parse_list(),
            TokenKind::LBrace => self.parse_dict_or_set(),
            _ => Err(SyntaxError::new(
                format!("Unexpected token {:?} in expression", tok.kind),
                line,
                col,
            )),
        }
    }

    fn parse_string_concat(&mut self) -> Result<Expr, SyntaxError> {
        let sp = self.peek().span;
        let mut parts: Vec<FStringPart> = Vec::new();
        let mut has_fstring = false;

        loop {
            match self.peek().kind.clone() {
                TokenKind::Str(s) => {
                    self.advance();
                    parts.push(FStringPart::Literal(s));
                }
                TokenKind::FStr(raw) => {
                    let fsp = self.advance().span;
                    has_fstring = true;
                    let mut parsed = parse_fstring_parts(&raw, fsp)?;
                    parts.append(&mut parsed);
                }
                _ => break,
            }
        }

        if !has_fstring {
            let mut combined = String::new();
            for p in parts {
                if let FStringPart::Literal(s) = p {
                    combined.push_str(&s);
                }
            }
            Ok(Expr {
                kind: ExprKind::Str(combined),
                line: sp.line,
                col: sp.col,
            })
        } else {
            Ok(Expr {
                kind: ExprKind::FString(parts),
                line: sp.line,
                col: sp.col,
            })
        }
    }

    fn parse_paren(&mut self) -> Result<Expr, SyntaxError> {
        let sp = self.advance().span; // (
        if self.match_tok(&TokenKind::RParen) {
            return Ok(Expr {
                kind: ExprKind::Tuple(Vec::new()),
                line: sp.line,
                col: sp.col,
            });
        }

        let first = if self.match_tok(&TokenKind::Star) {
            ListItem::Starred(self.parse_expr()?)
        } else {
            ListItem::Normal(self.parse_expr()?)
        };

        if let ListItem::Normal(elt) = &first
            && self.is_comprehension_start()
        {
            let elt = elt.clone();
            let generators = self.parse_comprehensions()?;
            self.expect(
                &TokenKind::RParen,
                "Expected ')' after generator expression",
            )?;
            return Ok(Expr {
                kind: ExprKind::GeneratorExp {
                    elt: Box::new(elt),
                    generators,
                },
                line: sp.line,
                col: sp.col,
            });
        }

        if self.match_tok(&TokenKind::Comma) {
            let mut items = vec![first];
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                if self.match_tok(&TokenKind::Star) {
                    items.push(ListItem::Starred(self.parse_expr()?));
                } else {
                    items.push(ListItem::Normal(self.parse_expr()?));
                }
                if !self.match_tok(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "Expected ')' after tuple")?;
            return Ok(Expr {
                kind: ExprKind::Tuple(items),
                line: sp.line,
                col: sp.col,
            });
        }

        self.expect(&TokenKind::RParen, "Expected ')'")?;
        match first {
            ListItem::Normal(e) => Ok(e),
            ListItem::Starred(_) => Err(SyntaxError::new(
                "Cannot use starred expression here",
                sp.line,
                sp.col,
            )),
        }
    }

    fn parse_list(&mut self) -> Result<Expr, SyntaxError> {
        let sp = self.advance().span; // [
        if self.match_tok(&TokenKind::RBracket) {
            return Ok(Expr {
                kind: ExprKind::List(Vec::new()),
                line: sp.line,
                col: sp.col,
            });
        }

        let first = if self.match_tok(&TokenKind::Star) {
            ListItem::Starred(self.parse_expr()?)
        } else {
            ListItem::Normal(self.parse_expr()?)
        };

        if let ListItem::Normal(elt) = &first
            && self.is_comprehension_start()
        {
            let elt = elt.clone();
            let generators = self.parse_comprehensions()?;
            self.expect(
                &TokenKind::RBracket,
                "Expected ']' after list comprehension",
            )?;
            return Ok(Expr {
                kind: ExprKind::ListComp {
                    elt: Box::new(elt),
                    generators,
                },
                line: sp.line,
                col: sp.col,
            });
        }

        let mut items = vec![first];
        while self.match_tok(&TokenKind::Comma) {
            if self.check(&TokenKind::RBracket) {
                break;
            }
            if self.match_tok(&TokenKind::Star) {
                items.push(ListItem::Starred(self.parse_expr()?));
            } else {
                items.push(ListItem::Normal(self.parse_expr()?));
            }
        }
        self.expect(&TokenKind::RBracket, "Expected ']' after list")?;
        Ok(Expr {
            kind: ExprKind::List(items),
            line: sp.line,
            col: sp.col,
        })
    }

    fn parse_dict_or_set(&mut self) -> Result<Expr, SyntaxError> {
        let sp = self.advance().span; // {
        if self.match_tok(&TokenKind::RBrace) {
            return Ok(Expr {
                kind: ExprKind::Dict(Vec::new()),
                line: sp.line,
                col: sp.col,
            });
        }

        if self.match_tok(&TokenKind::DoubleStar) {
            let first = DictEntry::Unpack(self.parse_expr()?);
            return self.finish_dict(sp, vec![first]);
        }

        if self.match_tok(&TokenKind::Star) {
            let first = ListItem::Starred(self.parse_expr()?);
            return self.finish_set(sp, vec![first]);
        }

        let first_expr = self.parse_expr()?;
        if self.match_tok(&TokenKind::Colon) {
            let val_expr = self.parse_expr()?;
            if self.is_comprehension_start() {
                let generators = self.parse_comprehensions()?;
                self.expect(&TokenKind::RBrace, "Expected '}' after dict comprehension")?;
                return Ok(Expr {
                    kind: ExprKind::DictComp {
                        key: Box::new(first_expr),
                        value: Box::new(val_expr),
                        generators,
                    },
                    line: sp.line,
                    col: sp.col,
                });
            }
            return self.finish_dict(sp, vec![DictEntry::Pair(first_expr, val_expr)]);
        }

        if self.is_comprehension_start() {
            let generators = self.parse_comprehensions()?;
            self.expect(&TokenKind::RBrace, "Expected '}' after set comprehension")?;
            return Ok(Expr {
                kind: ExprKind::SetComp {
                    elt: Box::new(first_expr),
                    generators,
                },
                line: sp.line,
                col: sp.col,
            });
        }

        self.finish_set(sp, vec![ListItem::Normal(first_expr)])
    }

    fn finish_dict(&mut self, sp: Span, mut entries: Vec<DictEntry>) -> Result<Expr, SyntaxError> {
        while self.match_tok(&TokenKind::Comma) {
            if self.check(&TokenKind::RBrace) {
                break;
            }
            if self.match_tok(&TokenKind::DoubleStar) {
                entries.push(DictEntry::Unpack(self.parse_expr()?));
            } else {
                let k = self.parse_expr()?;
                self.expect(&TokenKind::Colon, "Expected ':' in dictionary literal")?;
                let v = self.parse_expr()?;
                entries.push(DictEntry::Pair(k, v));
            }
        }
        self.expect(&TokenKind::RBrace, "Expected '}' after dictionary")?;
        Ok(Expr {
            kind: ExprKind::Dict(entries),
            line: sp.line,
            col: sp.col,
        })
    }

    fn finish_set(&mut self, sp: Span, mut items: Vec<ListItem>) -> Result<Expr, SyntaxError> {
        while self.match_tok(&TokenKind::Comma) {
            if self.check(&TokenKind::RBrace) {
                break;
            }
            if self.match_tok(&TokenKind::Star) {
                items.push(ListItem::Starred(self.parse_expr()?));
            } else {
                items.push(ListItem::Normal(self.parse_expr()?));
            }
        }
        self.expect(&TokenKind::RBrace, "Expected '}' after set")?;
        Ok(Expr {
            kind: ExprKind::Set(items),
            line: sp.line,
            col: sp.col,
        })
    }

    fn is_comprehension_start(&self) -> bool {
        self.check(&TokenKind::For)
            || (self.check(&TokenKind::Async) && self.peek_offset(1).kind == TokenKind::For)
    }

    fn parse_comprehensions(&mut self) -> Result<Vec<Comprehension>, SyntaxError> {
        let mut gens = Vec::new();
        while self.is_comprehension_start() {
            self.match_tok(&TokenKind::Async);
            self.expect(&TokenKind::For, "Expected 'for' in comprehension")?;
            let target = self.parse_for_target()?;
            self.expect(&TokenKind::In, "Expected 'in' in comprehension")?;
            let iter = self.parse_or()?;
            let mut ifs = Vec::new();
            while self.match_tok(&TokenKind::If) {
                ifs.push(self.parse_or()?);
            }
            gens.push(Comprehension { target, iter, ifs });
        }
        Ok(gens)
    }
}

fn subscript_item_to_expr(item: SubscriptIndex, sp: Span) -> Expr {
    match item {
        SubscriptIndex::Index(e) => *e,
        SubscriptIndex::Slice { lower, upper, step } => {
            let none_expr = || Expr {
                kind: ExprKind::None,
                line: sp.line,
                col: sp.col,
            };
            Expr {
                kind: ExprKind::Call {
                    func: Box::new(Expr {
                        kind: ExprKind::Name("slice".to_owned()),
                        line: sp.line,
                        col: sp.col,
                    }),
                    args: vec![
                        CallArg::Positional(lower.map(|b| *b).unwrap_or_else(none_expr)),
                        CallArg::Positional(upper.map(|b| *b).unwrap_or_else(none_expr)),
                        CallArg::Positional(step.map(|b| *b).unwrap_or_else(none_expr)),
                    ],
                },
                line: sp.line,
                col: sp.col,
            }
        }
    }
}

fn expr_to_target(expr: &Expr) -> Result<Target, SyntaxError> {
    match &expr.kind {
        ExprKind::Name(n) => Ok(Target::Name(n.clone())),
        ExprKind::Attribute { value, attr } => Ok(Target::Attr(value.clone(), attr.clone())),
        ExprKind::Subscript {
            value,
            index: SubscriptIndex::Index(idx),
        } => Ok(Target::Subscript(value.clone(), idx.clone())),
        ExprKind::Tuple(items) | ExprKind::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    ListItem::Normal(e) => out.push(expr_to_target(e)?),
                    ListItem::Starred(e) => out.push(Target::Starred(Box::new(expr_to_target(e)?))),
                }
            }
            Ok(Target::Tuple(out))
        }
        _ => Err(SyntaxError::new(
            "Cannot assign to expression",
            expr.line,
            expr.col,
        )),
    }
}

fn parse_fstring_parts(raw: &str, span: Span) -> Result<Vec<FStringPart>, SyntaxError> {
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let mut parts = Vec::new();
    let mut literal = String::new();

    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            if chars.get(i + 1) == Some(&'{') {
                literal.push('{');
                i += 2;
                continue;
            }
            if !literal.is_empty() {
                parts.push(FStringPart::Literal(std::mem::take(&mut literal)));
            }
            i += 1; // skip '{'
            let mut depth = 1usize;
            let mut in_quote: Option<char> = None;
            let mut expr_buf = String::new();
            let mut format_spec: Option<String> = None;
            let mut conversion: Option<char> = None;
            let mut reading_spec = false;
            let mut spec_buf = String::new();

            while i < chars.len() && depth > 0 {
                let ch = chars[i];
                if let Some(q) = in_quote {
                    if ch == '\\' && i + 1 < chars.len() {
                        if reading_spec {
                            spec_buf.push(ch);
                            spec_buf.push(chars[i + 1]);
                        } else {
                            expr_buf.push(ch);
                            expr_buf.push(chars[i + 1]);
                        }
                        i += 2;
                        continue;
                    }
                    if ch == q {
                        in_quote = None;
                    }
                    if reading_spec {
                        spec_buf.push(ch);
                    } else {
                        expr_buf.push(ch);
                    }
                    i += 1;
                    continue;
                }

                match ch {
                    '\'' | '"' => {
                        in_quote = Some(ch);
                        if reading_spec {
                            spec_buf.push(ch);
                        } else {
                            expr_buf.push(ch);
                        }
                        i += 1;
                    }
                    '{' | '(' | '[' => {
                        depth += 1;
                        if reading_spec {
                            spec_buf.push(ch);
                        } else {
                            expr_buf.push(ch);
                        }
                        i += 1;
                    }
                    '}' | ')' | ']' => {
                        depth -= 1;
                        if depth == 0 {
                            if ch != '}' {
                                return Err(SyntaxError::new(
                                    "Mismatched delimiter in f-string expression",
                                    span.line,
                                    span.col,
                                ));
                            }
                            i += 1;
                            break;
                        }
                        if reading_spec {
                            spec_buf.push(ch);
                        } else {
                            expr_buf.push(ch);
                        }
                        i += 1;
                    }
                    ':' if depth == 1 && !reading_spec => {
                        reading_spec = true;
                        i += 1;
                    }
                    '!' if depth == 1
                        && !reading_spec
                        && matches!(chars.get(i + 1), Some('r' | 's' | 'a'))
                        && matches!(chars.get(i + 2), Some('}' | ':')) =>
                    {
                        conversion = chars.get(i + 1).copied();
                        i += 2;
                    }
                    _ => {
                        if reading_spec {
                            spec_buf.push(ch);
                        } else {
                            expr_buf.push(ch);
                        }
                        i += 1;
                    }
                }
            }

            if depth != 0 {
                return Err(SyntaxError::new(
                    "f-string: expecting '}'",
                    span.line,
                    span.col,
                ));
            }
            if reading_spec {
                format_spec = Some(spec_buf);
            }

            let trimmed = expr_buf.trim();
            if trimmed.is_empty() {
                return Err(SyntaxError::new(
                    "f-string: empty expression not allowed",
                    span.line,
                    span.col,
                ));
            }

            // Support Python 3.8+ debug syntax `f"{x=}"`
            let (expr_src, debug_prefix) = if let Some(stripped) = trimmed.strip_suffix('=')
                && !stripped.ends_with('=')
                && !stripped.ends_with('!')
                && !stripped.ends_with('<')
                && !stripped.ends_with('>')
            {
                (stripped.trim(), Some(trimmed.to_owned()))
            } else {
                (trimmed, None)
            };

            if let Some(prefix) = debug_prefix {
                parts.push(FStringPart::Literal(prefix));
            }

            let expr = parse_expression(expr_src, span.line, span.col)?;
            parts.push(FStringPart::Formatted {
                expr: Box::new(expr),
                format_spec,
                conversion,
            });
        } else if c == '}' {
            if chars.get(i + 1) == Some(&'}') {
                literal.push('}');
                i += 2;
            } else {
                return Err(SyntaxError::new(
                    "f-string: single '}' is not allowed",
                    span.line,
                    span.col,
                ));
            }
        } else {
            literal.push(c);
            i += 1;
        }
    }

    if !literal.is_empty() {
        parts.push(FStringPart::Literal(literal));
    }

    Ok(parts)
}
