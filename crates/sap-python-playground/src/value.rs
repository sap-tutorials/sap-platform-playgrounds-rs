//! Runtime value representation, exception types, scopes, and formatting helpers.

use crate::hana_sql::SqlValue;
use crate::parser::{Param, Stmt};
use crate::vm::Vm;
use serde_json::Value as JsonValue;
use std::any::Any;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

pub type NativeCallback = dyn for<'a> Fn(
    &mut Vm<'a>,
    Vec<PyValue>,
    BTreeMap<String, PyValue>,
) -> Result<PyValue, PyException>;

pub struct PyNativeFn {
    pub name: String,
    pub func: Box<NativeCallback>,
}

impl fmt::Debug for PyNativeFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<built-in function {}>", self.name)
    }
}

#[derive(Debug, Clone)]
pub struct EnvFrame {
    pub vars: BTreeMap<String, PyValue>,
    pub parent: Option<Rc<RefCell<EnvFrame>>>,
    pub globals: Vec<String>,
    pub nonlocals: Vec<String>,
}

impl EnvFrame {
    pub fn new(parent: Option<Rc<RefCell<EnvFrame>>>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            vars: BTreeMap::new(),
            parent,
            globals: Vec::new(),
            nonlocals: Vec::new(),
        }))
    }

    pub fn lookup(&self, name: &str) -> Option<PyValue> {
        if let Some(v) = self.vars.get(name) {
            return Some(v.clone());
        }
        if let Some(parent) = &self.parent {
            return parent.borrow().lookup(name);
        }
        None
    }

    pub fn set_nonlocal(&mut self, name: &str, val: PyValue) -> bool {
        if self.vars.contains_key(name) {
            self.vars.insert(name.to_owned(), val);
            return true;
        }
        if let Some(parent) = &self.parent {
            return parent.borrow_mut().set_nonlocal(name, val);
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct PyFunction {
    pub name: String,
    pub params: Vec<Param>,
    pub defaults: Vec<Option<PyValue>>,
    pub body: Vec<Stmt>,
    pub closure: Rc<RefCell<EnvFrame>>,
    pub globals: Rc<RefCell<EnvFrame>>,
    pub is_lambda: bool,
}

#[derive(Debug, Clone)]
pub struct PyClass {
    pub name: String,
    pub bases: Vec<Rc<PyClass>>,
    pub attrs: RefCell<BTreeMap<String, PyValue>>,
}

impl PyClass {
    pub fn new(name: impl Into<String>, bases: Vec<Rc<PyClass>>) -> Rc<Self> {
        Rc::new(Self {
            name: name.into(),
            bases,
            attrs: RefCell::new(BTreeMap::new()),
        })
    }

    pub fn lookup_attr(&self, attr: &str) -> Option<PyValue> {
        if let Some(v) = self.attrs.borrow().get(attr) {
            return Some(v.clone());
        }
        for base in &self.bases {
            if let Some(v) = base.lookup_attr(attr) {
                return Some(v);
            }
        }
        None
    }

    pub fn is_subclass_of(&self, target_name: &str) -> bool {
        if self.name == target_name {
            return true;
        }
        self.bases.iter().any(|b| b.is_subclass_of(target_name))
    }
}

pub struct PyInstance {
    pub class: Rc<PyClass>,
    pub attrs: BTreeMap<String, PyValue>,
    pub native_data: Option<Rc<RefCell<dyn Any>>>,
}

impl fmt::Debug for PyInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} object>", self.class.name)
    }
}

impl PyInstance {
    pub fn instantiate(class: Rc<PyClass>) -> PyValue {
        PyValue::Instance(Rc::new(RefCell::new(Self {
            class,
            attrs: BTreeMap::new(),
            native_data: None,
        })))
    }

    pub fn with_native(class: Rc<PyClass>, data: Rc<RefCell<dyn Any>>) -> PyValue {
        PyValue::Instance(Rc::new(RefCell::new(Self {
            class,
            attrs: BTreeMap::new(),
            native_data: Some(data),
        })))
    }
}

#[derive(Debug)]
pub struct PyModule {
    pub name: String,
    pub attrs: BTreeMap<String, PyValue>,
}

impl PyModule {
    pub fn new(name: impl Into<String>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            name: name.into(),
            attrs: BTreeMap::new(),
        }))
    }
}

#[derive(Clone)]
pub enum PyValue {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Rc<RefCell<Vec<PyValue>>>),
    Tuple(Vec<PyValue>),
    Dict(Rc<RefCell<Vec<(PyValue, PyValue)>>>),
    Set(Rc<RefCell<Vec<PyValue>>>),
    Function(Rc<PyFunction>),
    NativeFn(Rc<PyNativeFn>),
    BoundMethod {
        self_val: Box<PyValue>,
        func: Box<PyValue>,
    },
    Class(Rc<PyClass>),
    Instance(Rc<RefCell<PyInstance>>),
    Module(Rc<RefCell<PyModule>>),
}

impl fmt::Debug for PyValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_repr_basic())
    }
}

#[derive(Debug, Clone)]
pub struct PyExceptionInner {
    pub exc_type: String,
    pub message: String,
    pub value: Option<PyValue>,
    pub line: Option<usize>,
    pub col: Option<usize>,
    pub is_sandbox_error: bool,
}

#[derive(Debug, Clone)]
pub struct PyException(Box<PyExceptionInner>);

impl std::ops::Deref for PyException {
    type Target = PyExceptionInner;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PyException {
    pub fn new(exc_type: impl Into<String>, message: impl Into<String>) -> Self {
        Self(Box::new(PyExceptionInner {
            exc_type: exc_type.into(),
            message: message.into(),
            value: None,
            line: None,
            col: None,
            is_sandbox_error: false,
        }))
    }

    pub fn with_value(
        exc_type: impl Into<String>,
        message: impl Into<String>,
        value: PyValue,
    ) -> Self {
        Self(Box::new(PyExceptionInner {
            exc_type: exc_type.into(),
            message: message.into(),
            value: Some(value),
            line: None,
            col: None,
            is_sandbox_error: false,
        }))
    }

    pub fn sandbox(message: impl Into<String>) -> Self {
        Self(Box::new(PyExceptionInner {
            exc_type: "SandboxError".to_owned(),
            message: message.into(),
            value: None,
            line: None,
            col: None,
            is_sandbox_error: true,
        }))
    }

    pub fn with_loc(mut self, line: usize, col: usize) -> Self {
        if self.0.line.is_none() {
            self.0.line = Some(line);
            self.0.col = Some(col);
        }
        self
    }

    pub fn format_display(&self) -> String {
        if let Some(line) = self.0.line {
            format!("{} (line {}): {}", self.0.exc_type, line, self.0.message)
        } else {
            format!("{}: {}", self.0.exc_type, self.0.message)
        }
    }
}

impl PyValue {
    pub fn native_fn<F>(name: impl Into<String>, f: F) -> Self
    where
        F: for<'a> Fn(
                &mut Vm<'a>,
                Vec<PyValue>,
                BTreeMap<String, PyValue>,
            ) -> Result<PyValue, PyException>
            + 'static,
    {
        PyValue::NativeFn(Rc::new(PyNativeFn {
            name: name.into(),
            func: Box::new(f),
        }))
    }

    pub fn list(items: Vec<PyValue>) -> Self {
        PyValue::List(Rc::new(RefCell::new(items)))
    }

    pub fn dict(entries: Vec<(PyValue, PyValue)>) -> Self {
        PyValue::Dict(Rc::new(RefCell::new(entries)))
    }

    pub fn set(items: Vec<PyValue>) -> Self {
        let mut deduped = Vec::new();
        for item in items {
            set_insert(&mut deduped, item);
        }
        PyValue::Set(Rc::new(RefCell::new(deduped)))
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            PyValue::None => false,
            PyValue::Bool(b) => *b,
            PyValue::Int(i) => *i != 0,
            PyValue::Float(f) => *f != 0.0 && !f.is_nan(),
            PyValue::Str(s) => !s.is_empty(),
            PyValue::List(l) => !l.borrow().is_empty(),
            PyValue::Tuple(t) => !t.is_empty(),
            PyValue::Dict(d) => !d.borrow().is_empty(),
            PyValue::Set(s) => !s.borrow().is_empty(),
            _ => true,
        }
    }

    pub fn type_name(&self) -> String {
        match self {
            PyValue::None => "NoneType".to_owned(),
            PyValue::Bool(_) => "bool".to_owned(),
            PyValue::Int(_) => "int".to_owned(),
            PyValue::Float(_) => "float".to_owned(),
            PyValue::Str(_) => "str".to_owned(),
            PyValue::List(_) => "list".to_owned(),
            PyValue::Tuple(_) => "tuple".to_owned(),
            PyValue::Dict(_) => "dict".to_owned(),
            PyValue::Set(_) => "set".to_owned(),
            PyValue::Function(_) => "function".to_owned(),
            PyValue::NativeFn(_) => "builtin_function_or_method".to_owned(),
            PyValue::BoundMethod { .. } => "method".to_owned(),
            PyValue::Class(_) => "type".to_owned(),
            PyValue::Instance(inst) => inst.borrow().class.name.clone(),
            PyValue::Module(_) => "module".to_owned(),
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            PyValue::Int(i) => Some(*i),
            PyValue::Bool(b) => Some(if *b { 1 } else { 0 }),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            PyValue::Int(i) => Some(*i as f64),
            PyValue::Float(f) => Some(*f),
            PyValue::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    pub fn py_eq(&self, other: &PyValue) -> bool {
        match (self, other) {
            (PyValue::None, PyValue::None) => true,
            (PyValue::Bool(a), PyValue::Bool(b)) => a == b,
            (PyValue::Int(a), PyValue::Int(b)) => a == b,
            (PyValue::Bool(a), PyValue::Int(b)) => (if *a { 1 } else { 0 }) == *b,
            (PyValue::Int(a), PyValue::Bool(b)) => *a == (if *b { 1 } else { 0 }),
            (PyValue::Float(a), PyValue::Float(b)) => a == b,
            (PyValue::Int(a), PyValue::Float(b)) => (*a as f64) == *b,
            (PyValue::Float(a), PyValue::Int(b)) => *a == (*b as f64),
            (PyValue::Bool(a), PyValue::Float(b)) => (if *a { 1.0 } else { 0.0 }) == *b,
            (PyValue::Float(a), PyValue::Bool(b)) => *a == (if *b { 1.0 } else { 0.0 }),
            (PyValue::Str(a), PyValue::Str(b)) => a == b,
            (PyValue::Tuple(a), PyValue::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.py_eq(y))
            }
            (PyValue::List(a), PyValue::List(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let a = a.borrow();
                let b = b.borrow();
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.py_eq(y))
            }
            (PyValue::Dict(a), PyValue::Dict(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let a = a.borrow();
                let b = b.borrow();
                if a.len() != b.len() {
                    return false;
                }
                a.iter()
                    .all(|(k, v)| dict_get(&b, k).is_some_and(|bv| v.py_eq(&bv)))
            }
            (PyValue::Set(a), PyValue::Set(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let a = a.borrow();
                let b = b.borrow();
                a.len() == b.len() && a.iter().all(|x| set_contains(&b, x))
            }
            (PyValue::Instance(a), PyValue::Instance(b)) => Rc::ptr_eq(a, b),
            (PyValue::Class(a), PyValue::Class(b)) => Rc::ptr_eq(a, b),
            (PyValue::Module(a), PyValue::Module(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn py_is(&self, other: &PyValue) -> bool {
        match (self, other) {
            (PyValue::None, PyValue::None) => true,
            (PyValue::Bool(a), PyValue::Bool(b)) => a == b,
            (PyValue::Int(a), PyValue::Int(b)) => a == b,
            (PyValue::List(a), PyValue::List(b)) => Rc::ptr_eq(a, b),
            (PyValue::Dict(a), PyValue::Dict(b)) => Rc::ptr_eq(a, b),
            (PyValue::Set(a), PyValue::Set(b)) => Rc::ptr_eq(a, b),
            (PyValue::Instance(a), PyValue::Instance(b)) => Rc::ptr_eq(a, b),
            (PyValue::Class(a), PyValue::Class(b)) => Rc::ptr_eq(a, b),
            (PyValue::Module(a), PyValue::Module(b)) => Rc::ptr_eq(a, b),
            (PyValue::Function(a), PyValue::Function(b)) => Rc::ptr_eq(a, b),
            (PyValue::NativeFn(a), PyValue::NativeFn(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn py_cmp(&self, other: &PyValue) -> Result<Ordering, PyException> {
        match (self, other) {
            (PyValue::Int(a), PyValue::Int(b)) => Ok(a.cmp(b)),
            (PyValue::Bool(a), PyValue::Bool(b)) => Ok(a.cmp(b)),
            (
                PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_),
                PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_),
            ) => {
                let fa = self.as_float().unwrap_or(0.0);
                let fb = other.as_float().unwrap_or(0.0);
                Ok(fa.partial_cmp(&fb).unwrap_or(Ordering::Equal))
            }
            (PyValue::Str(a), PyValue::Str(b)) => Ok(a.cmp(b)),
            (PyValue::Tuple(a), PyValue::Tuple(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    let ord = x.py_cmp(y)?;
                    if ord != Ordering::Equal {
                        return Ok(ord);
                    }
                }
                Ok(a.len().cmp(&b.len()))
            }
            (PyValue::List(a), PyValue::List(b)) => {
                let a = a.borrow();
                let b = b.borrow();
                for (x, y) in a.iter().zip(b.iter()) {
                    let ord = x.py_cmp(y)?;
                    if ord != Ordering::Equal {
                        return Ok(ord);
                    }
                }
                Ok(a.len().cmp(&b.len()))
            }
            _ => Err(PyException::new(
                "TypeError",
                format!(
                    "Comparison not supported between instances of '{}' and '{}'",
                    self.type_name(),
                    other.type_name()
                ),
            )),
        }
    }

    pub fn to_str_basic(&self) -> String {
        match self {
            PyValue::None => "None".to_owned(),
            PyValue::Bool(true) => "True".to_owned(),
            PyValue::Bool(false) => "False".to_owned(),
            PyValue::Int(i) => i.to_string(),
            PyValue::Float(f) => format_py_float(*f),
            PyValue::Str(s) => s.clone(),
            PyValue::List(l) => {
                let parts: Vec<String> = l.borrow().iter().map(|v| v.to_repr_basic()).collect();
                format!("[{}]", parts.join(", "))
            }
            PyValue::Tuple(t) => {
                if t.len() == 1 {
                    format!("({},)", t[0].to_repr_basic())
                } else {
                    let parts: Vec<String> = t.iter().map(|v| v.to_repr_basic()).collect();
                    format!("({})", parts.join(", "))
                }
            }
            PyValue::Dict(d) => {
                let parts: Vec<String> = d
                    .borrow()
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k.to_repr_basic(), v.to_repr_basic()))
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
            PyValue::Set(s) => {
                let items = s.borrow();
                if items.is_empty() {
                    "set()".to_owned()
                } else {
                    let parts: Vec<String> = items.iter().map(|v| v.to_repr_basic()).collect();
                    format!("{{{}}}", parts.join(", "))
                }
            }
            PyValue::Function(f) => format!("<function {}>", f.name),
            PyValue::NativeFn(f) => format!("<built-in function {}>", f.name),
            PyValue::BoundMethod { .. } => "<bound method>".to_owned(),
            PyValue::Class(c) => format!("<class '{}'>", c.name),
            PyValue::Instance(i) => {
                let inst = i.borrow();
                if let Some(PyValue::Str(msg)) = inst.attrs.get("__message__") {
                    msg.clone()
                } else {
                    format!("<{} object>", inst.class.name)
                }
            }
            PyValue::Module(m) => format!("<module '{}'>", m.borrow().name),
        }
    }

    pub fn to_repr_basic(&self) -> String {
        match self {
            PyValue::Str(s) => {
                let escaped = s
                    .replace('\\', "\\\\")
                    .replace('\'', "\\'")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t");
                format!("'{escaped}'")
            }
            _ => self.to_str_basic(),
        }
    }

    pub fn to_json(&self) -> Result<JsonValue, PyException> {
        match self {
            PyValue::None => Ok(JsonValue::Null),
            PyValue::Bool(b) => Ok(JsonValue::Bool(*b)),
            PyValue::Int(i) => Ok(serde_json::json!(i)),
            PyValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(JsonValue::Number)
                .ok_or_else(|| {
                    PyException::new(
                        "ValueError",
                        "Out of range float values are not JSON compliant",
                    )
                }),
            PyValue::Str(s) => Ok(JsonValue::String(s.clone())),
            PyValue::List(l) => {
                let mut arr = Vec::new();
                for item in l.borrow().iter() {
                    arr.push(item.to_json()?);
                }
                Ok(JsonValue::Array(arr))
            }
            PyValue::Tuple(t) => {
                let mut arr = Vec::new();
                for item in t {
                    arr.push(item.to_json()?);
                }
                Ok(JsonValue::Array(arr))
            }
            PyValue::Dict(d) => {
                let mut map = serde_json::Map::new();
                for (k, v) in d.borrow().iter() {
                    map.insert(k.to_str_basic(), v.to_json()?);
                }
                Ok(JsonValue::Object(map))
            }
            _ => Err(PyException::new(
                "TypeError",
                format!(
                    "Object of type '{}' is not JSON serializable",
                    self.type_name()
                ),
            )),
        }
    }

    pub fn from_json(v: &JsonValue) -> Self {
        match v {
            JsonValue::Null => PyValue::None,
            JsonValue::Bool(b) => PyValue::Bool(*b),
            JsonValue::Number(n) => {
                if let Some(i) = n.as_i64() {
                    PyValue::Int(i)
                } else {
                    PyValue::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            JsonValue::String(s) => PyValue::Str(s.clone()),
            JsonValue::Array(arr) => PyValue::list(arr.iter().map(PyValue::from_json).collect()),
            JsonValue::Object(map) => {
                let entries = map
                    .iter()
                    .map(|(k, val)| (PyValue::Str(k.clone()), PyValue::from_json(val)))
                    .collect();
                PyValue::dict(entries)
            }
        }
    }

    pub fn from_sql(v: &SqlValue) -> Self {
        match v {
            SqlValue::Null => PyValue::None,
            SqlValue::Bool(b) => PyValue::Bool(*b),
            SqlValue::Int(i) => PyValue::Int(*i),
            SqlValue::Float(f) => PyValue::Float(*f),
            SqlValue::Str(s) => PyValue::Str(s.clone()),
            SqlValue::Vector(vec) => {
                PyValue::list(vec.iter().map(|f| PyValue::Float(*f)).collect())
            }
        }
    }

    pub fn to_sql(&self) -> SqlValue {
        match self {
            PyValue::None => SqlValue::Null,
            PyValue::Bool(b) => SqlValue::Bool(*b),
            PyValue::Int(i) => SqlValue::Int(*i),
            PyValue::Float(f) => SqlValue::Float(*f),
            PyValue::Str(s) => SqlValue::Str(s.clone()),
            PyValue::List(l) => {
                let items = l.borrow();
                if items.iter().all(|v| v.as_float().is_some()) {
                    SqlValue::Vector(items.iter().filter_map(|v| v.as_float()).collect())
                } else {
                    SqlValue::Str(self.to_str_basic())
                }
            }
            PyValue::Tuple(t) => {
                if t.iter().all(|v| v.as_float().is_some()) {
                    SqlValue::Vector(t.iter().filter_map(|v| v.as_float()).collect())
                } else {
                    SqlValue::Str(self.to_str_basic())
                }
            }
            _ => SqlValue::Str(self.to_str_basic()),
        }
    }
}

pub fn format_py_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_owned();
    }
    if f.is_infinite() {
        return if f.is_sign_negative() { "-inf" } else { "inf" }.to_owned();
    }
    let s = format!("{f}");
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        format!("{s}.0")
    } else {
        s
    }
}

pub fn dict_get(entries: &[(PyValue, PyValue)], key: &PyValue) -> Option<PyValue> {
    entries
        .iter()
        .find(|(k, _)| k.py_eq(key))
        .map(|(_, v)| v.clone())
}

pub fn dict_set(entries: &mut Vec<(PyValue, PyValue)>, key: PyValue, val: PyValue) {
    if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k.py_eq(&key)) {
        *existing = val;
    } else {
        entries.push((key, val));
    }
}

pub fn dict_remove(entries: &mut Vec<(PyValue, PyValue)>, key: &PyValue) -> Option<PyValue> {
    entries
        .iter()
        .position(|(k, _)| k.py_eq(key))
        .map(|pos| entries.remove(pos).1)
}

pub fn set_contains(items: &[PyValue], val: &PyValue) -> bool {
    items.iter().any(|x| x.py_eq(val))
}

pub fn set_insert(items: &mut Vec<PyValue>, val: PyValue) {
    if !set_contains(items, &val) {
        items.push(val);
    }
}

/// Formats a Python value using a standard Python format specification mini-language
/// (supports fill/align `<`/`>`/`^`, sign `+`, zero-pad `0`, width, `,` grouping, `.precision`,
/// and types `f`, `d`, `s`, `x`, `X`, `b`, `o`, `%`, `e`).
pub fn format_value_with_spec(val: &PyValue, spec: &str) -> Result<String, PyException> {
    if spec.is_empty() {
        return Ok(val.to_str_basic());
    }
    let chars: Vec<char> = spec.chars().collect();
    let mut idx = 0usize;

    // Optional fill & align
    let mut fill = ' ';
    let mut align: Option<char> = None;
    if chars.len() >= 2 && matches!(chars[1], '<' | '>' | '^') {
        fill = chars[0];
        align = Some(chars[1]);
        idx = 2;
    } else if !chars.is_empty() && matches!(chars[0], '<' | '>' | '^') {
        align = Some(chars[0]);
        idx = 1;
    }

    // Optional sign
    let mut plus_sign = false;
    if idx < chars.len() && matches!(chars[idx], '+' | '-' | ' ') {
        if chars[idx] == '+' {
            plus_sign = true;
        }
        idx += 1;
    }

    // Optional zero-pad
    let mut zero_pad = false;
    if idx < chars.len() && chars[idx] == '0' {
        zero_pad = true;
        idx += 1;
    }

    // Optional width
    let mut width_str = String::new();
    while idx < chars.len() && chars[idx].is_ascii_digit() {
        width_str.push(chars[idx]);
        idx += 1;
    }
    let width: Option<usize> = if width_str.is_empty() {
        None
    } else {
        width_str.parse().ok()
    };

    // Optional comma grouping
    let mut thousands = false;
    if idx < chars.len() && chars[idx] == ',' {
        thousands = true;
        idx += 1;
    }

    // Optional precision
    let mut precision: Option<usize> = None;
    if idx < chars.len() && chars[idx] == '.' {
        idx += 1;
        let mut pstr = String::new();
        while idx < chars.len() && chars[idx].is_ascii_digit() {
            pstr.push(chars[idx]);
            idx += 1;
        }
        precision = pstr.parse().ok();
    }

    // Optional type char
    let ty = chars.get(idx).copied();

    let mut formatted = match ty {
        Some('f' | 'F') => {
            let f = val.as_float().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code 'f' for non-numeric value",
                )
            })?;
            let prec = precision.unwrap_or(6);
            let mut s = format!("{f:.prec$}");
            if thousands {
                s = add_thousands_sep(&s);
            }
            if plus_sign && f >= 0.0 {
                s.insert(0, '+');
            }
            s
        }
        Some('%') => {
            let f = val.as_float().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code '%' for non-numeric value",
                )
            })? * 100.0;
            let prec = precision.unwrap_or(6);
            format!("{f:.prec$}%")
        }
        Some('e' | 'E') => {
            let f = val.as_float().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code 'e' for non-numeric value",
                )
            })?;
            let prec = precision.unwrap_or(6);
            let s = format!("{f:.prec$e}");
            if ty == Some('E') { s.to_uppercase() } else { s }
        }
        Some('d') => {
            let n = val
                .as_int()
                .or_else(|| val.as_float().map(|f| f as i64))
                .ok_or_else(|| {
                    PyException::new(
                        "ValueError",
                        "Unknown format code 'd' for non-integer value",
                    )
                })?;
            let mut s = n.to_string();
            if thousands {
                s = add_thousands_sep(&s);
            }
            if plus_sign && n >= 0 {
                s.insert(0, '+');
            }
            s
        }
        Some('x') => {
            let n = val.as_int().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code 'x' for non-integer value",
                )
            })?;
            format!("{n:x}")
        }
        Some('X') => {
            let n = val.as_int().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code 'X' for non-integer value",
                )
            })?;
            format!("{n:X}")
        }
        Some('b') => {
            let n = val.as_int().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code 'b' for non-integer value",
                )
            })?;
            format!("{n:b}")
        }
        Some('o') => {
            let n = val.as_int().ok_or_else(|| {
                PyException::new(
                    "ValueError",
                    "Unknown format code 'o' for non-integer value",
                )
            })?;
            format!("{n:o}")
        }
        Some('s') | None => {
            let mut s = val.to_str_basic();
            if thousands && let Some(n) = val.as_int() {
                s = add_thousands_sep(&n.to_string());
            } else if let Some(prec) = precision {
                if let Some(f) = val.as_float()
                    && !matches!(val, PyValue::Str(_))
                {
                    s = format!("{f:.prec$}");
                } else {
                    s = s.chars().take(prec).collect();
                }
            }
            s
        }
        Some(other) => {
            return Err(PyException::new(
                "ValueError",
                format!("Unknown format code '{other}'"),
            ));
        }
    };

    if let Some(w) = width {
        let len = formatted.chars().count();
        if len < w {
            let pad = w - len;
            if zero_pad && align.is_none() {
                if formatted.starts_with('-') || formatted.starts_with('+') {
                    let sign = formatted.remove(0);
                    formatted = format!("{sign}{}{formatted}", "0".repeat(pad));
                } else {
                    formatted = format!("{}{formatted}", "0".repeat(pad));
                }
            } else {
                let effective_align = align.unwrap_or_else(|| {
                    if val.as_float().is_some() && !matches!(val, PyValue::Str(_)) {
                        '>'
                    } else {
                        '<'
                    }
                });
                let pad_str: String = std::iter::repeat_n(fill, pad).collect();
                match effective_align {
                    '<' => formatted = format!("{formatted}{pad_str}"),
                    '>' => formatted = format!("{pad_str}{formatted}"),
                    '^' => {
                        let left = pad / 2;
                        let right = pad - left;
                        let lp: String = std::iter::repeat_n(fill, left).collect();
                        let rp: String = std::iter::repeat_n(fill, right).collect();
                        formatted = format!("{lp}{formatted}{rp}");
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(formatted)
}

fn add_thousands_sep(num_str: &str) -> String {
    let (sign, rest) = if let Some(r) = num_str.strip_prefix('-') {
        ("-", r)
    } else if let Some(r) = num_str.strip_prefix('+') {
        ("+", r)
    } else {
        ("", num_str)
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    let mut grouped = String::new();
    for (idx, ch) in int_part.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let int_grouped: String = grouped.chars().rev().collect();
    match frac_part {
        Some(f) => format!("{sign}{int_grouped}.{f}"),
        None => format!("{sign}{int_grouped}"),
    }
}
