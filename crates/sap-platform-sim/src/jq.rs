//! Pure-Rust, zero-OS `jq` expression lexer, parser, and evaluator for the
//! SAP Business AI Platform CLI sandbox (WASM-compatible).

use sap_playground_core::WorkspaceFile;
use serde_json::{Map, Number, Value};

/// Maximum nesting / recursion depth permitted during `jq` parsing and evaluation.
pub const MAX_JQ_DEPTH: usize = 32;

/// Maximum serialized output size in bytes permitted from `jq` formatting.
pub const MAX_JQ_OUTPUT_BYTES: usize = 128 * 1024;

/// Maximum number of intermediate values emitted by a single `jq` expression node.
const MAX_JQ_VALUES: usize = 8_192;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Dot,
    Pipe,
    Comma,
    Colon,
    Question,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Ident(String),
    Str(String),
    Int(i64),
    Float(f64),
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '.' => {
                tokens.push(Token::Dot);
                i += 1;
            }
            '|' => {
                tokens.push(Token::Pipe);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            ':' => {
                tokens.push(Token::Colon);
                i += 1;
            }
            '?' => {
                tokens.push(Token::Question);
                i += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            '{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            '}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            '+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            '-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::EqEq);
                i += 2;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::NotEq);
                i += 2;
            }
            '<' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::Le);
                i += 2;
            }
            '<' => {
                tokens.push(Token::Lt);
                i += 1;
            }
            '>' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::Ge);
                i += 2;
            }
            '>' => {
                tokens.push(Token::Gt);
                i += 1;
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let c = chars[i];
                    if c == '\\' {
                        i += 1;
                        if i >= chars.len() {
                            return Err("Unterminated escape in jq string literal".to_owned());
                        }
                        match chars[i] {
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            other => s.push(other),
                        }
                        i += 1;
                    } else if c == '"' {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        s.push(c);
                        i += 1;
                    }
                }
                if !closed {
                    return Err("Unterminated jq string literal".to_owned());
                }
                tokens.push(Token::Str(s));
            }
            c if c.is_ascii_digit() => {
                let start = i;
                let mut is_float = false;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                    is_float = true;
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let raw: String = chars[start..i].iter().collect();
                if is_float {
                    let v = raw
                        .parse::<f64>()
                        .map_err(|e| format!("Invalid jq number '{raw}': {e}"))?;
                    tokens.push(Token::Float(v));
                } else {
                    let v = raw
                        .parse::<i64>()
                        .map_err(|e| format!("Invalid jq integer '{raw}': {e}"))?;
                    tokens.push(Token::Int(v));
                }
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '-')
                {
                    // Stop at '-' unless it's part of a field name directly after '.'
                    if chars[i] == '-' && tokens.last() != Some(&Token::Dot) {
                        break;
                    }
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                tokens.push(Token::Ident(ident));
            }
            other => {
                return Err(format!("Unexpected character '{other}' in jq filter"));
            }
        }
    }

    Ok(tokens)
}

#[derive(Debug, Clone)]
enum BinOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Add,
    Sub,
}

#[derive(Debug, Clone)]
enum ObjKey {
    Static(String),
    Dynamic(Box<Expr>),
}

#[derive(Debug, Clone)]
enum Expr {
    Identity,
    Literal(Value),
    Field(Box<Expr>, String),
    Iter(Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    Optional(Box<Expr>),
    Pipe(Box<Expr>, Box<Expr>),
    Comma(Vec<Expr>),
    Array(Option<Box<Expr>>),
    Object(Vec<(ObjKey, Expr)>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    UnaryNeg(Box<Expr>),
    Call(String, Vec<Expr>),
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn enter_depth(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_JQ_DEPTH {
            return Err(format!(
                "jq filter nesting depth exceeded (max {MAX_JQ_DEPTH})"
            ));
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn expect(&mut self, expected: &Token) -> Result<(), String> {
        match self.next() {
            Some(ref t) if t == expected => Ok(()),
            Some(other) => Err(format!("Expected {expected:?}, found {other:?}")),
            None => Err(format!("Expected {expected:?}, found end of filter")),
        }
    }

    fn parse_pipe(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_comma()?;
        while self.peek() == Some(&Token::Pipe) {
            self.next();
            let right = self.parse_comma()?;
            left = Expr::Pipe(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_pipe_no_comma(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_or()?;
        while self.peek() == Some(&Token::Pipe) {
            self.next();
            let right = self.parse_or()?;
            left = Expr::Pipe(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_comma(&mut self) -> Result<Expr, String> {
        let first = self.parse_or()?;
        if self.peek() != Some(&Token::Comma) {
            return Ok(first);
        }
        let mut items = vec![first];
        while self.peek() == Some(&Token::Comma) {
            self.next();
            items.push(self.parse_or()?);
        }
        Ok(Expr::Comma(items))
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Ident(s)) if s == "or") {
            self.next();
            let right = self.parse_and()?;
            left = Expr::Binary(BinOp::Or, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_cmp()?;
        while matches!(self.peek(), Some(Token::Ident(s)) if s == "and") {
            self.next();
            let right = self.parse_cmp()?;
            left = Expr::Binary(BinOp::And, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let left = self.parse_add()?;
        let op = match self.peek() {
            Some(Token::EqEq) => BinOp::Eq,
            Some(Token::NotEq) => BinOp::Ne,
            Some(Token::Lt) => BinOp::Lt,
            Some(Token::Le) => BinOp::Le,
            Some(Token::Gt) => BinOp::Gt,
            Some(Token::Ge) => BinOp::Ge,
            _ => return Ok(left),
        };
        self.next();
        let right = self.parse_add()?;
        Ok(Expr::Binary(op, Box::new(left), Box::new(right)))
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinOp::Add,
                Some(Token::Minus) => BinOp::Sub,
                _ => break,
            };
            self.next();
            let right = self.parse_unary()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.peek() == Some(&Token::Minus) {
            self.next();
            let inner = self.parse_postfix()?;
            return Ok(Expr::UnaryNeg(Box::new(inner)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Token::Dot) => {
                    self.next();
                    match self.next() {
                        Some(Token::Ident(name)) | Some(Token::Str(name)) => {
                            expr = Expr::Field(Box::new(expr), name);
                        }
                        other => {
                            return Err(format!("Expected field name after '.', found {other:?}"));
                        }
                    }
                }
                Some(Token::LBracket) => {
                    self.next();
                    if self.peek() == Some(&Token::RBracket) {
                        self.next();
                        expr = Expr::Iter(Box::new(expr));
                    } else if self.peek() == Some(&Token::Colon) {
                        self.next();
                        self.enter_depth()?;
                        let end = if self.peek() == Some(&Token::RBracket) {
                            None
                        } else {
                            Some(Box::new(self.parse_pipe()?))
                        };
                        self.leave_depth();
                        self.expect(&Token::RBracket)?;
                        expr = Expr::Slice(Box::new(expr), None, end);
                    } else {
                        self.enter_depth()?;
                        let first = self.parse_pipe()?;
                        if self.peek() == Some(&Token::Colon) {
                            self.next();
                            let end = if self.peek() == Some(&Token::RBracket) {
                                None
                            } else {
                                Some(Box::new(self.parse_pipe()?))
                            };
                            self.leave_depth();
                            self.expect(&Token::RBracket)?;
                            expr = Expr::Slice(Box::new(expr), Some(Box::new(first)), end);
                        } else {
                            self.leave_depth();
                            self.expect(&Token::RBracket)?;
                            expr = Expr::Index(Box::new(expr), Box::new(first));
                        }
                    }
                }
                Some(Token::Question) => {
                    self.next();
                    expr = Expr::Optional(Box::new(expr));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::Dot) => match self.peek().cloned() {
                Some(Token::Ident(name)) | Some(Token::Str(name)) => {
                    self.next();
                    Ok(Expr::Field(Box::new(Expr::Identity), name))
                }
                _ => Ok(Expr::Identity),
            },
            Some(Token::Str(s)) => Ok(Expr::Literal(Value::String(s))),
            Some(Token::Int(n)) => Ok(Expr::Literal(Value::Number(Number::from(n)))),
            Some(Token::Float(f)) => {
                let num = Number::from_f64(f)
                    .ok_or_else(|| format!("Invalid floating-point number {f}"))?;
                Ok(Expr::Literal(Value::Number(num)))
            }
            Some(Token::LParen) => {
                self.enter_depth()?;
                let inner = self.parse_pipe()?;
                self.leave_depth();
                self.expect(&Token::RParen)?;
                Ok(inner)
            }
            Some(Token::LBracket) => {
                if self.peek() == Some(&Token::RBracket) {
                    self.next();
                    Ok(Expr::Array(None))
                } else {
                    self.enter_depth()?;
                    let inner = self.parse_pipe()?;
                    self.leave_depth();
                    self.expect(&Token::RBracket)?;
                    Ok(Expr::Array(Some(Box::new(inner))))
                }
            }
            Some(Token::LBrace) => {
                self.enter_depth()?;
                let obj = self.parse_object()?;
                self.leave_depth();
                Ok(obj)
            }
            Some(Token::Ident(name)) => match name.as_str() {
                "true" => Ok(Expr::Literal(Value::Bool(true))),
                "false" => Ok(Expr::Literal(Value::Bool(false))),
                "null" => Ok(Expr::Literal(Value::Null)),
                _ => {
                    let mut args = Vec::new();
                    if self.peek() == Some(&Token::LParen) {
                        self.next();
                        self.enter_depth()?;
                        if self.peek() != Some(&Token::RParen) {
                            args.push(self.parse_pipe()?);
                            while self.peek() == Some(&Token::Comma) {
                                self.next();
                                args.push(self.parse_pipe()?);
                            }
                        }
                        self.leave_depth();
                        self.expect(&Token::RParen)?;
                    }
                    Ok(Expr::Call(name, args))
                }
            },
            Some(other) => Err(format!("Unexpected token {other:?} in jq filter")),
            None => Err("Unexpected end of jq filter".to_owned()),
        }
    }

    fn parse_object(&mut self) -> Result<Expr, String> {
        let mut entries = Vec::new();
        if self.peek() == Some(&Token::RBrace) {
            self.next();
            return Ok(Expr::Object(entries));
        }

        loop {
            let (key, val) = match self.next() {
                Some(Token::Ident(name)) => {
                    if self.peek() == Some(&Token::Colon) {
                        self.next();
                        let v = self.parse_pipe_no_comma()?;
                        (ObjKey::Static(name), v)
                    } else {
                        // Shorthand `{guid, displayName}` -> `{guid: .guid, displayName: .displayName}`
                        let v = Expr::Field(Box::new(Expr::Identity), name.clone());
                        (ObjKey::Static(name), v)
                    }
                }
                Some(Token::Str(name)) => {
                    self.expect(&Token::Colon)?;
                    let v = self.parse_pipe_no_comma()?;
                    (ObjKey::Static(name), v)
                }
                Some(Token::LParen) => {
                    let key_expr = self.parse_pipe()?;
                    self.expect(&Token::RParen)?;
                    self.expect(&Token::Colon)?;
                    let v = self.parse_pipe_no_comma()?;
                    (ObjKey::Dynamic(Box::new(key_expr)), v)
                }
                other => {
                    return Err(format!("Expected object key in jq filter, found {other:?}"));
                }
            };
            entries.push((key, val));
            if self.peek() == Some(&Token::Comma) {
                self.next();
                if self.peek() == Some(&Token::RBrace) {
                    self.next();
                    break;
                }
            } else {
                self.expect(&Token::RBrace)?;
                break;
            }
        }
        Ok(Expr::Object(entries))
    }
}

fn is_truthy(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false))
}

fn check_jq_values_limit(len: usize) -> Result<(), String> {
    if len > MAX_JQ_VALUES {
        return Err(format!(
            "jq evaluation exceeded maximum value count ({MAX_JQ_VALUES})"
        ));
    }
    Ok(())
}

fn eval_expr(expr: &Expr, input: &Value, depth: usize) -> Result<Vec<Value>, String> {
    if depth > MAX_JQ_DEPTH {
        return Err(format!(
            "jq evaluation recursion depth exceeded (max {MAX_JQ_DEPTH})"
        ));
    }
    let next_depth = depth + 1;
    match expr {
        Expr::Identity => Ok(vec![input.clone()]),
        Expr::Literal(v) => Ok(vec![v.clone()]),
        Expr::Field(base, key) => {
            let bases = eval_expr(base, input, next_depth)?;
            let mut out = Vec::with_capacity(bases.len());
            for b in bases {
                match b {
                    Value::Object(ref map) => {
                        out.push(map.get(key).cloned().unwrap_or(Value::Null));
                    }
                    Value::Null => out.push(Value::Null),
                    other => {
                        return Err(format!(
                            "Cannot index {} with string \"{key}\"",
                            value_type_name(&other)
                        ));
                    }
                }
            }
            Ok(out)
        }
        Expr::Iter(base) => {
            let bases = eval_expr(base, input, next_depth)?;
            let mut out = Vec::new();
            for b in bases {
                match b {
                    Value::Array(arr) => {
                        check_jq_values_limit(out.len().saturating_add(arr.len()))?;
                        out.extend(arr);
                    }
                    Value::Object(map) => {
                        check_jq_values_limit(out.len().saturating_add(map.len()))?;
                        out.extend(map.into_values());
                    }
                    other => {
                        return Err(format!(
                            "Cannot iterate over {} ({})",
                            value_type_name(&other),
                            other
                        ));
                    }
                }
            }
            Ok(out)
        }
        Expr::Index(base, idx_expr) => {
            let bases = eval_expr(base, input, next_depth)?;
            let indices = eval_expr(idx_expr, input, next_depth)?;
            let mut out = Vec::new();
            for b in &bases {
                for idx in &indices {
                    check_jq_values_limit(out.len() + 1)?;
                    match (b, idx) {
                        (Value::Array(arr), Value::Number(n)) => {
                            let Some(i) = n.as_i64() else {
                                return Err(format!("Array index must be an integer, got {n}"));
                            };
                            let len = arr.len() as i64;
                            let resolved = if i < 0 { len + i } else { i };
                            if resolved >= 0 && (resolved as usize) < arr.len() {
                                out.push(arr[resolved as usize].clone());
                            } else {
                                out.push(Value::Null);
                            }
                        }
                        (Value::Object(map), Value::String(k)) => {
                            out.push(map.get(k).cloned().unwrap_or(Value::Null));
                        }
                        (Value::Null, _) => out.push(Value::Null),
                        (other, key) => {
                            return Err(format!(
                                "Cannot index {} with {}",
                                value_type_name(other),
                                value_type_name(key)
                            ));
                        }
                    }
                }
            }
            Ok(out)
        }
        Expr::Slice(base, start_expr, end_expr) => {
            let bases = eval_expr(base, input, next_depth)?;
            let start = match start_expr {
                Some(e) => eval_expr(e, input, next_depth)?
                    .first()
                    .and_then(Value::as_i64),
                None => None,
            };
            let end = match end_expr {
                Some(e) => eval_expr(e, input, next_depth)?
                    .first()
                    .and_then(Value::as_i64),
                None => None,
            };
            let mut out = Vec::new();
            for b in bases {
                match b {
                    Value::Array(arr) => {
                        let len = arr.len() as i64;
                        let s = resolve_slice_bound(start.unwrap_or(0), len);
                        let e = resolve_slice_bound(end.unwrap_or(len), len);
                        if s <= e {
                            out.push(Value::Array(arr[s..e].to_vec()));
                        } else {
                            out.push(Value::Array(Vec::new()));
                        }
                    }
                    Value::String(st) => {
                        let chars: Vec<char> = st.chars().collect();
                        let len = chars.len() as i64;
                        let s = resolve_slice_bound(start.unwrap_or(0), len);
                        let e = resolve_slice_bound(end.unwrap_or(len), len);
                        let sliced: String = if s <= e {
                            chars[s..e].iter().collect()
                        } else {
                            String::new()
                        };
                        out.push(Value::String(sliced));
                    }
                    Value::Null => out.push(Value::Null),
                    other => {
                        return Err(format!("Cannot slice {}", value_type_name(&other)));
                    }
                }
            }
            Ok(out)
        }
        Expr::Optional(inner) => Ok(eval_expr(inner, input, next_depth).unwrap_or_default()),
        Expr::Pipe(left, right) => {
            let intermediates = eval_expr(left, input, next_depth)?;
            let mut out = Vec::new();
            for item in intermediates {
                let produced = eval_expr(right, &item, next_depth)?;
                check_jq_values_limit(out.len().saturating_add(produced.len()))?;
                out.extend(produced);
            }
            Ok(out)
        }
        Expr::Comma(items) => {
            let mut out = Vec::new();
            for item in items {
                let produced = eval_expr(item, input, next_depth)?;
                check_jq_values_limit(out.len().saturating_add(produced.len()))?;
                out.extend(produced);
            }
            Ok(out)
        }
        Expr::Array(None) => Ok(vec![Value::Array(Vec::new())]),
        Expr::Array(Some(inner)) => {
            let vals = eval_expr(inner, input, next_depth)?;
            Ok(vec![Value::Array(vals)])
        }
        Expr::Object(entries) => {
            let mut objects: Vec<Map<String, Value>> = vec![Map::new()];
            for (k_spec, v_expr) in entries {
                let keys: Vec<String> = match k_spec {
                    ObjKey::Static(s) => vec![s.clone()],
                    ObjKey::Dynamic(ke) => eval_expr(ke, input, next_depth)?
                        .into_iter()
                        .map(|kv| match kv {
                            Value::String(s) => Ok(s),
                            other => Err(format!(
                                "Object key must evaluate to string, got {}",
                                value_type_name(&other)
                            )),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                };
                let vals = eval_expr(v_expr, input, next_depth)?;
                let mut next_objects = Vec::new();
                for obj in &objects {
                    for k in &keys {
                        for v in &vals {
                            check_jq_values_limit(next_objects.len() + 1)?;
                            let mut cloned = obj.clone();
                            cloned.insert(k.clone(), v.clone());
                            next_objects.push(cloned);
                        }
                    }
                }
                objects = next_objects;
            }
            Ok(objects.into_iter().map(Value::Object).collect())
        }
        Expr::UnaryNeg(inner) => {
            let vals = eval_expr(inner, input, next_depth)?;
            let mut out = Vec::with_capacity(vals.len());
            for v in vals {
                match v {
                    Value::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            out.push(Value::Number(Number::from(-i)));
                        } else if let Some(f) = n.as_f64() {
                            let neg =
                                Number::from_f64(-f).ok_or_else(|| "Invalid float".to_owned())?;
                            out.push(Value::Number(neg));
                        } else {
                            return Err("Cannot negate number".to_owned());
                        }
                    }
                    other => {
                        return Err(format!("Cannot negate {}", value_type_name(&other)));
                    }
                }
            }
            Ok(out)
        }
        Expr::Binary(op, left, right) => {
            let lvals = eval_expr(left, input, next_depth)?;
            let rvals = eval_expr(right, input, next_depth)?;
            let mut out = Vec::new();
            for lv in &lvals {
                for rv in &rvals {
                    check_jq_values_limit(out.len() + 1)?;
                    let res = eval_binop(op, lv, rv)?;
                    out.push(res);
                }
            }
            Ok(out)
        }
        Expr::Call(name, args) => eval_builtin(name, args, input, next_depth),
    }
}

fn resolve_slice_bound(bound: i64, len: i64) -> usize {
    let adjusted = if bound < 0 { len + bound } else { bound };
    adjusted.clamp(0, len) as usize
}

fn eval_binop(op: &BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    match op {
        BinOp::Eq => Ok(Value::Bool(values_equal(l, r))),
        BinOp::Ne => Ok(Value::Bool(!values_equal(l, r))),
        BinOp::And => Ok(Value::Bool(is_truthy(l) && is_truthy(r))),
        BinOp::Or => Ok(Value::Bool(is_truthy(l) || is_truthy(r))),
        BinOp::Lt => Ok(Value::Bool(
            compare_values(l, r) == std::cmp::Ordering::Less,
        )),
        BinOp::Le => Ok(Value::Bool(
            compare_values(l, r) != std::cmp::Ordering::Greater,
        )),
        BinOp::Gt => Ok(Value::Bool(
            compare_values(l, r) == std::cmp::Ordering::Greater,
        )),
        BinOp::Ge => Ok(Value::Bool(
            compare_values(l, r) != std::cmp::Ordering::Less,
        )),
        BinOp::Add => match (l, r) {
            (Value::Null, v) | (v, Value::Null) => Ok(v.clone()),
            (Value::Number(a), Value::Number(b)) => {
                if let (Some(ai), Some(bi)) = (a.as_i64(), b.as_i64()) {
                    Ok(Value::Number(Number::from(ai.saturating_add(bi))))
                } else {
                    let f = a.as_f64().unwrap_or(0.0) + b.as_f64().unwrap_or(0.0);
                    Ok(Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or(Value::Null))
                }
            }
            (Value::String(a), Value::String(b)) => Ok(Value::String(format!("{a}{b}"))),
            (Value::Array(a), Value::Array(b)) => {
                let mut merged = a.clone();
                merged.extend(b.iter().cloned());
                Ok(Value::Array(merged))
            }
            (Value::Object(a), Value::Object(b)) => {
                let mut merged = a.clone();
                for (k, v) in b {
                    merged.insert(k.clone(), v.clone());
                }
                Ok(Value::Object(merged))
            }
            _ => Err(format!(
                "Cannot add {} and {}",
                value_type_name(l),
                value_type_name(r)
            )),
        },
        BinOp::Sub => match (l, r) {
            (Value::Number(a), Value::Number(b)) => {
                if let (Some(ai), Some(bi)) = (a.as_i64(), b.as_i64()) {
                    Ok(Value::Number(Number::from(ai.saturating_sub(bi))))
                } else {
                    let f = a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(0.0);
                    Ok(Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or(Value::Null))
                }
            }
            _ => Err(format!(
                "Cannot subtract {} and {}",
                value_type_name(l),
                value_type_name(r)
            )),
        },
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(xi), Some(yi)) = (x.as_i64(), y.as_i64()) {
                xi == yi
            } else {
                (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs() <= 1e-12
            }
        }
        _ => a == b,
    }
}

fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(false) => 1,
        Value::Bool(true) => 2,
        Value::Number(_) => 3,
        Value::String(_) => 4,
        Value::Array(_) => 5,
        Value::Object(_) => 6,
    }
}

fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    let ra = type_rank(a);
    let rb = type_rank(b);
    if ra != rb {
        return ra.cmp(&rb);
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&y.as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Array(x), Value::Array(y)) => {
            for (xi, yi) in x.iter().zip(y.iter()) {
                let c = compare_values(xi, yi);
                if c != std::cmp::Ordering::Equal {
                    return c;
                }
            }
            x.len().cmp(&y.len())
        }
        _ => std::cmp::Ordering::Equal,
    }
}

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn eval_builtin(
    name: &str,
    args: &[Expr],
    input: &Value,
    depth: usize,
) -> Result<Vec<Value>, String> {
    if depth > MAX_JQ_DEPTH {
        return Err(format!(
            "jq evaluation recursion depth exceeded (max {MAX_JQ_DEPTH})"
        ));
    }
    match name {
        "select" => {
            let cond = args
                .first()
                .ok_or_else(|| "select/1 requires a condition expression".to_owned())?;
            let results = eval_expr(cond, input, depth)?;
            let mut out = Vec::new();
            for r in results {
                if is_truthy(&r) {
                    out.push(input.clone());
                }
            }
            Ok(out)
        }
        "map" => {
            let inner = args
                .first()
                .ok_or_else(|| "map/1 requires a filter expression".to_owned())?;
            match input {
                Value::Array(arr) => {
                    let mut mapped = Vec::new();
                    for elem in arr {
                        let produced = eval_expr(inner, elem, depth)?;
                        check_jq_values_limit(mapped.len().saturating_add(produced.len()))?;
                        mapped.extend(produced);
                    }
                    Ok(vec![Value::Array(mapped)])
                }
                Value::Object(map) => {
                    let mut mapped = Vec::new();
                    for val in map.values() {
                        let produced = eval_expr(inner, val, depth)?;
                        check_jq_values_limit(mapped.len().saturating_add(produced.len()))?;
                        mapped.extend(produced);
                    }
                    Ok(vec![Value::Array(mapped)])
                }
                other => Err(format!("Cannot map over {}", value_type_name(other))),
            }
        }
        "length" => {
            let v = match input {
                Value::Null => Value::Number(Number::from(0)),
                Value::String(s) => Value::Number(Number::from(s.chars().count())),
                Value::Array(a) => Value::Number(Number::from(a.len())),
                Value::Object(m) => Value::Number(Number::from(m.len())),
                Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        Value::Number(Number::from(i.abs()))
                    } else {
                        Number::from_f64(n.as_f64().unwrap_or(0.0).abs())
                            .map(Value::Number)
                            .unwrap_or(Value::Null)
                    }
                }
                Value::Bool(_) => {
                    return Err("boolean has no length".to_owned());
                }
            };
            Ok(vec![v])
        }
        "keys" | "keys_unsorted" => match input {
            Value::Object(m) => {
                let mut ks: Vec<String> = m.keys().cloned().collect();
                if name == "keys" {
                    ks.sort();
                }
                Ok(vec![Value::Array(
                    ks.into_iter().map(Value::String).collect(),
                )])
            }
            Value::Array(a) => Ok(vec![Value::Array(
                (0..a.len())
                    .map(|i| Value::Number(Number::from(i)))
                    .collect(),
            )]),
            other => Err(format!("{} has no keys", value_type_name(other))),
        },
        "values" => match input {
            Value::Object(m) => Ok(vec![Value::Array(m.values().cloned().collect())]),
            Value::Array(a) => Ok(vec![Value::Array(
                a.iter().filter(|v| !v.is_null()).cloned().collect(),
            )]),
            Value::Null => Ok(Vec::new()),
            other => Ok(vec![other.clone()]),
        },
        "type" => Ok(vec![Value::String(value_type_name(input).to_owned())]),
        "first" => {
            if let Some(arg) = args.first() {
                let vals = eval_expr(arg, input, depth)?;
                Ok(vals.into_iter().take(1).collect())
            } else {
                match input {
                    Value::Array(a) => Ok(vec![a.first().cloned().unwrap_or(Value::Null)]),
                    other => Err(format!("Cannot get first of {}", value_type_name(other))),
                }
            }
        }
        "last" => {
            if let Some(arg) = args.first() {
                let vals = eval_expr(arg, input, depth)?;
                Ok(vals.into_iter().last().into_iter().collect())
            } else {
                match input {
                    Value::Array(a) => Ok(vec![a.last().cloned().unwrap_or(Value::Null)]),
                    other => Err(format!("Cannot get last of {}", value_type_name(other))),
                }
            }
        }
        "not" => Ok(vec![Value::Bool(!is_truthy(input))]),
        "empty" => Ok(Vec::new()),
        "reverse" => match input {
            Value::Array(a) => {
                let mut rev = a.clone();
                rev.reverse();
                Ok(vec![Value::Array(rev)])
            }
            other => Err(format!("Cannot reverse {}", value_type_name(other))),
        },
        "sort" => match input {
            Value::Array(a) => {
                let mut sorted = a.clone();
                sorted.sort_by(compare_values);
                Ok(vec![Value::Array(sorted)])
            }
            other => Err(format!("Cannot sort {}", value_type_name(other))),
        },
        "unique" => match input {
            Value::Array(a) => {
                let mut sorted = a.clone();
                sorted.sort_by(compare_values);
                let mut deduped: Vec<Value> = Vec::new();
                for item in sorted {
                    if deduped.last().is_none_or(|prev| !values_equal(prev, &item)) {
                        deduped.push(item);
                    }
                }
                Ok(vec![Value::Array(deduped)])
            }
            other => Err(format!("Cannot unique {}", value_type_name(other))),
        },
        "tostring" => match input {
            Value::String(s) => Ok(vec![Value::String(s.clone())]),
            other => Ok(vec![Value::String(other.to_string())]),
        },
        "tonumber" => match input {
            Value::Number(_) => Ok(vec![input.clone()]),
            Value::String(s) => {
                if let Ok(i) = s.trim().parse::<i64>() {
                    Ok(vec![Value::Number(Number::from(i))])
                } else if let Ok(f) = s.trim().parse::<f64>() {
                    Ok(vec![
                        Number::from_f64(f)
                            .map(Value::Number)
                            .unwrap_or(Value::Null),
                    ])
                } else {
                    Err(format!("Cannot convert string '{s}' to number"))
                }
            }
            other => Err(format!(
                "Cannot convert {} to number",
                value_type_name(other)
            )),
        },
        "contains" => {
            let arg = args
                .first()
                .ok_or_else(|| "contains/1 requires an argument".to_owned())?;
            let needles = eval_expr(arg, input, depth)?;
            let mut out = Vec::new();
            for needle in needles {
                let found = match (input, &needle) {
                    (Value::String(h), Value::String(n)) => h.contains(n.as_str()),
                    (Value::Array(h), Value::Array(n)) => {
                        n.iter().all(|ni| h.iter().any(|hi| values_equal(hi, ni)))
                    }
                    _ => values_equal(input, &needle),
                };
                out.push(Value::Bool(found));
            }
            Ok(out)
        }
        "startswith" => {
            let arg = args
                .first()
                .ok_or_else(|| "startswith/1 requires a string prefix".to_owned())?;
            let prefixes = eval_expr(arg, input, depth)?;
            let mut out = Vec::new();
            for p in prefixes {
                match (input, p) {
                    (Value::String(s), Value::String(pref)) => {
                        out.push(Value::Bool(s.starts_with(&pref)));
                    }
                    _ => {
                        return Err("startswith/1 requires string input and prefix".to_owned());
                    }
                }
            }
            Ok(out)
        }
        "endswith" => {
            let arg = args
                .first()
                .ok_or_else(|| "endswith/1 requires a string suffix".to_owned())?;
            let suffixes = eval_expr(arg, input, depth)?;
            let mut out = Vec::new();
            for p in suffixes {
                match (input, p) {
                    (Value::String(s), Value::String(suf)) => {
                        out.push(Value::Bool(s.ends_with(&suf)));
                    }
                    _ => {
                        return Err("endswith/1 requires string input and suffix".to_owned());
                    }
                }
            }
            Ok(out)
        }
        "has" => {
            let arg = args
                .first()
                .ok_or_else(|| "has/1 requires a key argument".to_owned())?;
            let keys = eval_expr(arg, input, depth)?;
            let mut out = Vec::new();
            for k in keys {
                let present = match (input, k) {
                    (Value::Object(m), Value::String(key)) => m.contains_key(&key),
                    (Value::Array(a), Value::Number(n)) => {
                        n.as_u64().is_some_and(|idx| (idx as usize) < a.len())
                    }
                    _ => false,
                };
                out.push(Value::Bool(present));
            }
            Ok(out)
        }
        other => Err(format!("Unknown jq builtin '{other}'")),
    }
}

/// Evaluates a `jq` filter expression against a `serde_json::Value`.
pub fn eval_jq(filter: &str, input: &Value) -> Result<Vec<Value>, String> {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return Ok(vec![input.clone()]);
    }
    let tokens = tokenize(trimmed)?;
    let mut parser = Parser::new(tokens);
    let ast = parser.parse_pipe()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!(
            "Unexpected trailing token {:?} in jq filter",
            parser.tokens[parser.pos]
        ));
    }
    eval_expr(&ast, input, 0)
}

fn format_jq_output_bounded(
    values: &[Value],
    raw: bool,
    compact: bool,
    max_bytes: usize,
) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    let mut total_bytes: usize = 0;

    let mut push_checked = |line: String| -> Result<(), String> {
        total_bytes = total_bytes.saturating_add(line.len() + 1);
        if total_bytes > max_bytes {
            return Err(format!(
                "jq output size limit exceeded (max {max_bytes} bytes)"
            ));
        }
        lines.push(line);
        Ok(())
    };

    for val in values {
        if raw && let Value::String(s) = val {
            if s.is_empty() {
                push_checked(String::new())?;
            } else {
                for l in s.lines() {
                    push_checked(l.to_owned())?;
                }
            }
            continue;
        }
        let rendered = if compact {
            serde_json::to_string(val).unwrap_or_else(|_| "null".to_owned())
        } else {
            serde_json::to_string_pretty(val).unwrap_or_else(|_| "null".to_owned())
        };
        for l in rendered.lines() {
            push_checked(l.to_owned())?;
        }
    }
    Ok(lines)
}

/// Formats evaluated `jq` values into terminal output lines (capped at [`MAX_JQ_OUTPUT_BYTES`]).
pub fn format_jq_output(values: &[Value], raw: bool, compact: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut total_bytes: usize = 0;
    for val in values {
        if raw && let Value::String(s) = val {
            if s.is_empty() {
                total_bytes = total_bytes.saturating_add(1);
                if total_bytes > MAX_JQ_OUTPUT_BYTES {
                    break;
                }
                lines.push(String::new());
            } else {
                for l in s.lines() {
                    total_bytes = total_bytes.saturating_add(l.len() + 1);
                    if total_bytes > MAX_JQ_OUTPUT_BYTES {
                        return lines;
                    }
                    lines.push(l.to_owned());
                }
            }
            continue;
        }
        let rendered = if compact {
            serde_json::to_string(val).unwrap_or_else(|_| "null".to_owned())
        } else {
            serde_json::to_string_pretty(val).unwrap_or_else(|_| "null".to_owned())
        };
        for l in rendered.lines() {
            total_bytes = total_bytes.saturating_add(l.len() + 1);
            if total_bytes > MAX_JQ_OUTPUT_BYTES {
                return lines;
            }
            lines.push(l.to_owned());
        }
    }
    lines
}

fn find_jq_file<'a>(files: &'a [WorkspaceFile], target: &str) -> Option<&'a WorkspaceFile> {
    let norm = target
        .trim_start_matches("/workspace/")
        .trim_start_matches("./")
        .to_ascii_lowercase();
    let slash_target = format!("/{norm}");
    files.iter().find(|f| {
        let lower = f.name.to_ascii_lowercase();
        lower == norm || lower.ends_with(&slash_target)
    })
}

/// Executes a `jq` CLI invocation (`jq [-r] [-c] '<filter>'`) against piped JSON `stdin_text`.
pub fn run_jq_cli(args: &[String], stdin_text: &str) -> Result<Vec<String>, String> {
    run_jq_cli_with_files(args, stdin_text, &[])
}

/// Executes a `jq` CLI invocation (`jq [-r] [-c] [-n] '<filter>' [file ...]`) against piped
/// JSON `stdin_text` or virtual workspace `files`.
pub fn run_jq_cli_with_files(
    args: &[String],
    stdin_text: &str,
    files: &[WorkspaceFile],
) -> Result<Vec<String>, String> {
    let mut raw = false;
    let mut compact = false;
    let mut null_input = false;
    let mut filter: Option<String> = None;
    let mut file_args: Vec<String> = Vec::new();

    for arg in args {
        match arg.as_str() {
            "-r" | "--raw-output" => raw = true,
            "-c" | "--compact-output" => compact = true,
            "-n" | "--null-input" => null_input = true,
            "-e" | "--exit-status" | "-S" | "--sort-keys" => {}
            "-rc" | "-cr" => {
                raw = true;
                compact = true;
            }
            "-rn" | "-nr" => {
                raw = true;
                null_input = true;
            }
            "-h" | "--help" => {
                return Ok(vec![
                    "jq (pure-Rust sandbox evaluator for SAP Business AI Platform CLI)".to_owned(),
                    "Usage: <cmd> | jq [-r] [-c] [-n] '<filter>' [file ...]".to_owned(),
                    "Examples:".to_owned(),
                    "  btp --format json list accounts/subaccount | jq -r '.subaccounts[] | .displayName'".to_owned(),
                    "  jq -r '.datacenters[0].region' regions.json".to_owned(),
                    "  curl -s .../accounts/v1/subaccounts | jq '[.value[] | {id: .guid, name: .displayName}]'".to_owned(),
                ]);
            }
            other if other.starts_with('-') && filter.is_none() => {
                return Err(format!(
                    "Unsupported jq flag '{other}'. Supported: -r, -c, -n."
                ));
            }
            other => {
                if filter.is_none() {
                    filter = Some(other.to_owned());
                } else {
                    file_args.push(other.to_owned());
                }
            }
        }
    }

    let filter = filter.unwrap_or_else(|| ".".to_owned());

    if null_input {
        let outputs = eval_jq(&filter, &Value::Null)?;
        return format_jq_output_bounded(&outputs, raw, compact, MAX_JQ_OUTPUT_BYTES);
    }

    let mut inputs: Vec<String> = Vec::new();
    if !file_args.is_empty() {
        for path in &file_args {
            let Some(ws) = find_jq_file(files, path) else {
                return Err(format!(
                    "jq: Could not open file {path}: No such workspace file"
                ));
            };
            inputs.push(ws.content.clone());
        }
    } else {
        inputs.push(stdin_text.to_owned());
    }

    let mut all_outputs = Vec::new();
    let mut parsed_any = false;
    for raw_input in &inputs {
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Parse either a single JSON value or a stream of JSON values (e.g. from previous jq stage).
        let stream = serde_json::Deserializer::from_str(trimmed).into_iter::<Value>();
        for item in stream {
            let val = item.map_err(|e| format!("jq parse error: invalid JSON input ({e})"))?;
            parsed_any = true;
            let produced = eval_jq(&filter, &val)?;
            check_jq_values_limit(all_outputs.len().saturating_add(produced.len()))?;
            all_outputs.extend(produced);
        }
    }

    if !parsed_any {
        return Err(
            "jq received empty input (pipe JSON from btp --format json, curl, cf service-key, or pass a workspace JSON file)."
                .to_owned(),
        );
    }

    format_jq_output_bounded(&all_outputs, raw, compact, MAX_JQ_OUTPUT_BYTES)
}
