//! Deterministic, fuel-capped pure-Rust Python 3 AST interpreter.

use crate::hana_sql::HanaDatabase;
use crate::ml_algorithms;
use crate::parser::{
    BinOp, BoolOp, CallArg, CmpOp, Comprehension, DictEntry, Expr, ExprKind, FStringPart, ListItem,
    ParamKind, Program, Stmt, StmtKind, SubscriptIndex, Target, UnaryOp, parse,
};
use crate::sap_shims;
use crate::stdlib;
use crate::value::{
    EnvFrame, PyClass, PyException, PyFunction, PyInstance, PyModule, PyValue, dict_get,
    dict_remove, dict_set, format_value_with_spec, set_contains, set_insert,
};
use sap_playground_core::{
    ConsoleLevel, FuelMeter, HARD_MAX_HEAP_OBJECTS, MAX_WORKSPACE_SOURCE_BYTES,
    NotebookChartOutput, RuntimeContext, VirtualMeshHandler, WorkspaceFile,
    diagnostics::ConsoleBuffer,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

pub const MAX_CALL_DEPTH: usize = 128;

type CallParts = (PyValue, Vec<PyValue>, BTreeMap<String, PyValue>);

enum Flow {
    None,
    Return(PyValue),
    Break,
    Continue,
}

pub struct Vm<'a> {
    pub fuel: FuelMeter,
    pub heap_allocs: usize,
    pub call_depth: usize,
    pub console: ConsoleBuffer,
    pub ctx: RuntimeContext,
    pub env_vars: Rc<RefCell<Vec<(PyValue, PyValue)>>>,
    pub hana: Rc<RefCell<HanaDatabase>>,
    pub mesh: Option<&'a mut dyn VirtualMeshHandler>,
    pub workspace_files: BTreeMap<String, String>,
    pub vfs_files: Rc<RefCell<BTreeMap<String, String>>>,
    pub model_registry: BTreeMap<(String, i64), (PyValue, String)>,
    pub modules: BTreeMap<String, PyValue>,
    pub builtins: BTreeMap<String, PyValue>,
    pub exception_classes: BTreeMap<String, Rc<PyClass>>,
    pub current_exception: Option<PyException>,
    pub current_class_context: Vec<(Rc<PyClass>, PyValue)>,
    pub pending_charts: Vec<NotebookChartOutput>,
}

impl<'a> Vm<'a> {
    pub fn new(
        files: &[WorkspaceFile],
        ctx: RuntimeContext,
        vcap_services: Option<&serde_json::Value>,
        mesh: Option<&'a mut dyn VirtualMeshHandler>,
    ) -> Self {
        let fuel = FuelMeter::new(ctx.effective_fuel());
        let mut workspace_files = BTreeMap::new();
        let mut vfs_map = seeded_vfs_files();
        for f in files {
            workspace_files.insert(f.name.clone(), f.content.clone());
            let norm = normalize_vfs_path(&f.name);
            vfs_map.insert(norm, f.content.clone());
        }

        // Prepare os.environ with ctx.env + VCAP_SERVICES + VCAP_APPLICATION
        let mut env_entries: Vec<(PyValue, PyValue)> = Vec::new();
        for (k, v) in &ctx.env {
            dict_set(
                &mut env_entries,
                PyValue::Str(k.clone()),
                PyValue::Str(v.clone()),
            );
        }
        if let Some(vcap) = vcap_services {
            let serialized = serde_json::to_string(vcap).unwrap_or_else(|_| "{}".to_owned());
            dict_set(
                &mut env_entries,
                PyValue::Str("VCAP_SERVICES".to_owned()),
                PyValue::Str(serialized),
            );
        } else if dict_get(&env_entries, &PyValue::Str("VCAP_SERVICES".to_owned())).is_none() {
            dict_set(
                &mut env_entries,
                PyValue::Str("VCAP_SERVICES".to_owned()),
                PyValue::Str(default_vcap_services_json()),
            );
        }
        if dict_get(&env_entries, &PyValue::Str("VCAP_APPLICATION".to_owned())).is_none() {
            dict_set(
                &mut env_entries,
                PyValue::Str("VCAP_APPLICATION".to_owned()),
                PyValue::Str(default_vcap_application_json(&ctx)),
            );
        }

        let mut vm = Self {
            fuel,
            heap_allocs: 0,
            call_depth: 0,
            console: ConsoleBuffer::default(),
            ctx,
            env_vars: Rc::new(RefCell::new(env_entries)),
            hana: Rc::new(RefCell::new(HanaDatabase::new_seeded())),
            mesh,
            workspace_files,
            vfs_files: Rc::new(RefCell::new(vfs_map)),
            model_registry: BTreeMap::new(),
            modules: BTreeMap::new(),
            builtins: BTreeMap::new(),
            exception_classes: BTreeMap::new(),
            current_exception: None,
            current_class_context: Vec::new(),
            pending_charts: Vec::new(),
        };
        vm.init_builtins();
        vm
    }

    pub fn consume_fuel(&mut self, amount: u64) -> Result<(), PyException> {
        self.fuel
            .consume(amount)
            .map_err(|e| PyException::sandbox(e.to_string()))
    }

    pub fn track_alloc(&mut self) -> Result<(), PyException> {
        self.heap_allocs += 1;
        if self.heap_allocs > HARD_MAX_HEAP_OBJECTS {
            return Err(PyException::sandbox(format!(
                "SANDBOX_HEAP_LIMIT: heap allocation limit ({HARD_MAX_HEAP_OBJECTS}) exceeded"
            )));
        }
        Ok(())
    }

    pub fn vfs_resolve_key(&self, path: &str) -> Option<String> {
        let norm = normalize_vfs_path(path);
        let vfs = self.vfs_files.borrow();
        if vfs.contains_key(&norm) {
            return Some(norm);
        }
        let base = norm.rsplit('/').next().unwrap_or(&norm);
        if !base.is_empty() && vfs.contains_key(base) {
            return Some(base.to_owned());
        }
        let suffix = format!("/{norm}");
        if let Some(k) = vfs.keys().find(|k| k.ends_with(&suffix)) {
            return Some(k.clone());
        }
        if !base.is_empty() {
            let base_suffix = format!("/{base}");
            if let Some(k) = vfs.keys().find(|k| k.ends_with(&base_suffix)) {
                return Some(k.clone());
            }
        }
        None
    }

    pub fn vfs_read(&self, path: &str) -> Option<String> {
        let key = self.vfs_resolve_key(path)?;
        self.vfs_files.borrow().get(&key).cloned()
    }

    pub fn vfs_write(
        &self,
        path: &str,
        content: String,
        append: bool,
    ) -> Result<usize, PyException> {
        let key = normalize_vfs_path(path);
        let written = content.chars().count();
        let mut vfs = self.vfs_files.borrow_mut();
        let new_content = if append {
            let existing = vfs.get(&key).cloned().unwrap_or_default();
            format!("{existing}{content}")
        } else {
            content
        };
        let mut total_bytes: usize = vfs
            .iter()
            .filter(|(k, _)| k.as_str() != key.as_str())
            .map(|(k, v)| k.len() + v.len())
            .sum();
        total_bytes = total_bytes.saturating_add(key.len() + new_content.len());
        if total_bytes > MAX_WORKSPACE_SOURCE_BYTES {
            return Err(PyException::sandbox(format!(
                "SANDBOX_LIMIT_SIZE: virtual filesystem has {total_bytes} bytes (max {MAX_WORKSPACE_SOURCE_BYTES})"
            )));
        }
        vfs.insert(key, new_content);
        Ok(written)
    }

    pub fn vfs_open(&self, path: &str, mode: &str) -> Result<PyValue, PyException> {
        vfs_open_file(Rc::clone(&self.vfs_files), path, mode)
    }

    pub fn exec_program(
        &mut self,
        program: &Program,
        module_name: &str,
    ) -> Result<Rc<RefCell<EnvFrame>>, PyException> {
        let globals = EnvFrame::new(None);
        globals
            .borrow_mut()
            .vars
            .insert("__name__".to_owned(), PyValue::Str(module_name.to_owned()));
        let flow = self.exec_block(&program.stmts, &globals, &globals)?;
        match flow {
            Flow::Return(_) => Err(PyException::new("SyntaxError", "'return' outside function")),
            Flow::Break => Err(PyException::new("SyntaxError", "'break' outside loop")),
            Flow::Continue => Err(PyException::new("SyntaxError", "'continue' outside loop")),
            Flow::None => Ok(globals),
        }
    }

    /// Executes a Jupyter notebook cell inside a persistent `globals` frame, returning
    /// the evaluated value of the trailing expression statement (if any).
    pub fn exec_cell(
        &mut self,
        program: &Program,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Option<PyValue>, PyException> {
        if program.stmts.is_empty() {
            return Ok(None);
        }
        let last_idx = program.stmts.len() - 1;
        if last_idx > 0 {
            let flow = self.exec_block(&program.stmts[..last_idx], globals, globals)?;
            match flow {
                Flow::Return(_) => {
                    return Err(PyException::new("SyntaxError", "'return' outside function"));
                }
                Flow::Break => return Err(PyException::new("SyntaxError", "'break' outside loop")),
                Flow::Continue => {
                    return Err(PyException::new("SyntaxError", "'continue' outside loop"));
                }
                Flow::None => {}
            }
        }
        let last_stmt = &program.stmts[last_idx];
        if let StmtKind::Expr(expr) = &last_stmt.kind {
            let val = self
                .eval_expr(expr, globals, globals)
                .map_err(|e| e.with_loc(last_stmt.line, last_stmt.col))?;
            Ok(Some(val))
        } else {
            let flow = self
                .exec_stmt(last_stmt, globals, globals)
                .map_err(|e| e.with_loc(last_stmt.line, last_stmt.col))?;
            match flow {
                Flow::Return(_) => {
                    Err(PyException::new("SyntaxError", "'return' outside function"))
                }
                Flow::Break => Err(PyException::new("SyntaxError", "'break' outside loop")),
                Flow::Continue => Err(PyException::new("SyntaxError", "'continue' outside loop")),
                Flow::None => Ok(None),
            }
        }
    }

    fn exec_block(
        &mut self,
        stmts: &[Stmt],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        for stmt in stmts {
            let flow = self
                .exec_stmt(stmt, env, globals)
                .map_err(|e| e.with_loc(stmt.line, stmt.col))?;
            if !matches!(flow, Flow::None) {
                return Ok(flow);
            }
        }
        Ok(Flow::None)
    }

    fn exec_stmt(
        &mut self,
        stmt: &Stmt,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        self.consume_fuel(1)?;
        match &stmt.kind {
            StmtKind::Pass => Ok(Flow::None),
            StmtKind::Break => Ok(Flow::Break),
            StmtKind::Continue => Ok(Flow::Continue),
            StmtKind::Return(expr) => {
                let val = match expr {
                    Some(e) => self.eval_expr(e, env, globals)?,
                    None => PyValue::None,
                };
                Ok(Flow::Return(val))
            }
            StmtKind::Expr(e) => {
                let _ = self.eval_expr(e, env, globals)?;
                Ok(Flow::None)
            }
            StmtKind::Assign { targets, value } => {
                let val = self.eval_expr(value, env, globals)?;
                for target in targets {
                    self.assign_target(target, val.clone(), env, globals)?;
                }
                Ok(Flow::None)
            }
            StmtKind::AugAssign { target, op, value } => {
                let rhs = self.eval_expr(value, env, globals)?;
                let lhs = self.read_target(target, env, globals)?;
                let res = self.eval_binop(lhs, *op, rhs)?;
                self.assign_target(target, res, env, globals)?;
                Ok(Flow::None)
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => self.exec_if(cond, body, elifs, else_body, env, globals),
            StmtKind::While {
                cond,
                body,
                else_body,
            } => self.exec_while(cond, body, else_body, env, globals),
            StmtKind::For {
                target,
                iter,
                body,
                else_body,
            } => self.exec_for(target, iter, body, else_body, env, globals),
            StmtKind::FunctionDef {
                name,
                params,
                body,
                decorators,
            } => self.exec_funcdef(name, params, body, decorators, env, globals),
            StmtKind::ClassDef {
                name,
                bases,
                body,
                decorators,
            } => self.exec_classdef(name, bases, body, decorators, env, globals),
            StmtKind::With { items, body } => self.exec_with(items, body, env, globals),
            StmtKind::Try {
                body,
                handlers,
                else_body,
                finally_body,
            } => self.exec_try(body, handlers, else_body, finally_body, env, globals),
            StmtKind::Raise { exc } => match exc {
                None => {
                    if let Some(cur) = self.current_exception.clone() {
                        Err(cur)
                    } else {
                        Err(PyException::new(
                            "RuntimeError",
                            "No active exception to reraise",
                        ))
                    }
                }
                Some(e) => {
                    let val = self.eval_expr(e, env, globals)?;
                    Err(self.py_value_to_exception(val))
                }
            },
            StmtKind::Import { names } => self.exec_import(names, env, globals),
            StmtKind::ImportFrom { module, names } => {
                self.exec_import_from(module, names, env, globals)
            }
            StmtKind::Assert { test, msg } => {
                if !self.eval_expr(test, env, globals)?.is_truthy() {
                    let message = match msg {
                        Some(m) => self.eval_expr(m, env, globals)?.to_str_basic(),
                        None => "Assertion failed".to_owned(),
                    };
                    return Err(PyException::new("AssertionError", message));
                }
                Ok(Flow::None)
            }
            StmtKind::Del(targets) => {
                for t in targets {
                    self.del_target(t, env, globals)?;
                }
                Ok(Flow::None)
            }
            StmtKind::Global(names) => {
                env.borrow_mut().globals.extend(names.iter().cloned());
                Ok(Flow::None)
            }
            StmtKind::Nonlocal(names) => {
                env.borrow_mut().nonlocals.extend(names.iter().cloned());
                Ok(Flow::None)
            }
        }
    }

    #[inline(never)]
    fn exec_if(
        &mut self,
        cond: &Expr,
        body: &[Stmt],
        elifs: &[(Expr, Vec<Stmt>)],
        else_body: &[Stmt],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        if self.eval_expr(cond, env, globals)?.is_truthy() {
            return self.exec_block(body, env, globals);
        }
        for (econd, ebody) in elifs {
            if self.eval_expr(econd, env, globals)?.is_truthy() {
                return self.exec_block(ebody, env, globals);
            }
        }
        if !else_body.is_empty() {
            return self.exec_block(else_body, env, globals);
        }
        Ok(Flow::None)
    }

    #[inline(never)]
    fn exec_while(
        &mut self,
        cond: &Expr,
        body: &[Stmt],
        else_body: &[Stmt],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        let mut broke = false;
        loop {
            self.consume_fuel(1)?;
            if !self.eval_expr(cond, env, globals)?.is_truthy() {
                break;
            }
            match self.exec_block(body, env, globals)? {
                Flow::None | Flow::Continue => {}
                Flow::Break => {
                    broke = true;
                    break;
                }
                Flow::Return(v) => return Ok(Flow::Return(v)),
            }
        }
        if !broke && !else_body.is_empty() {
            return self.exec_block(else_body, env, globals);
        }
        Ok(Flow::None)
    }

    #[inline(never)]
    fn exec_for(
        &mut self,
        target: &Target,
        iter: &Expr,
        body: &[Stmt],
        else_body: &[Stmt],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        let iter_val = self.eval_expr(iter, env, globals)?;
        let items = self.to_iterable_vec(&iter_val)?;
        let mut broke = false;
        for item in items {
            self.consume_fuel(1)?;
            self.assign_target(target, item, env, globals)?;
            match self.exec_block(body, env, globals)? {
                Flow::None | Flow::Continue => {}
                Flow::Break => {
                    broke = true;
                    break;
                }
                Flow::Return(v) => return Ok(Flow::Return(v)),
            }
        }
        if !broke && !else_body.is_empty() {
            return self.exec_block(else_body, env, globals);
        }
        Ok(Flow::None)
    }

    #[inline(never)]
    fn exec_funcdef(
        &mut self,
        name: &str,
        params: &[crate::parser::Param],
        body: &[Stmt],
        decorators: &[Expr],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        let mut defaults = Vec::with_capacity(params.len());
        for p in params {
            match &p.default {
                Some(d) => defaults.push(Some(self.eval_expr(d, env, globals)?)),
                None => defaults.push(None),
            }
        }
        self.track_alloc()?;
        let mut func_val = PyValue::Function(Rc::new(PyFunction {
            name: name.to_owned(),
            params: params.to_vec(),
            defaults,
            body: body.to_vec(),
            closure: Rc::clone(env),
            globals: Rc::clone(globals),
            is_lambda: false,
        }));
        for dec in decorators.iter().rev() {
            let dec_fn = self.eval_expr(dec, env, globals)?;
            func_val = self.call_value(dec_fn, vec![func_val], BTreeMap::new())?;
        }
        self.set_var(name, func_val, env, globals);
        Ok(Flow::None)
    }

    #[inline(never)]
    fn exec_classdef(
        &mut self,
        name: &str,
        bases: &[Expr],
        body: &[Stmt],
        decorators: &[Expr],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        let mut base_classes = Vec::new();
        for b in bases {
            let bv = self.eval_expr(b, env, globals)?;
            match bv {
                PyValue::Class(c) => base_classes.push(c),
                PyValue::Instance(ref inst) => {
                    if let Some(PyValue::Class(c)) = inst.borrow().attrs.get("__origin__").cloned()
                    {
                        base_classes.push(c);
                    } else {
                        return Err(PyException::new(
                            "TypeError",
                            format!("Base class must be a class, got '{}'", bv.type_name()),
                        ));
                    }
                }
                _ => {
                    return Err(PyException::new(
                        "TypeError",
                        format!("Base class must be a class, got '{}'", bv.type_name()),
                    ));
                }
            }
        }
        self.track_alloc()?;
        let class_env = EnvFrame::new(Some(Rc::clone(env)));
        self.exec_block(body, &class_env, globals)?;
        let cls = PyClass::new(name.to_owned(), base_classes);
        {
            let mut cls_attrs = cls.attrs.borrow_mut();
            for (k, v) in &class_env.borrow().vars {
                cls_attrs.insert(k.clone(), v.clone());
            }
        }
        let mut class_val = PyValue::Class(cls);
        for dec in decorators.iter().rev() {
            let dec_fn = self.eval_expr(dec, env, globals)?;
            class_val = self.call_value(dec_fn, vec![class_val], BTreeMap::new())?;
        }
        self.set_var(name, class_val, env, globals);
        Ok(Flow::None)
    }

    #[inline(never)]
    fn exec_try(
        &mut self,
        body: &[Stmt],
        handlers: &[crate::parser::ExceptHandler],
        else_body: &[Stmt],
        finally_body: &[Stmt],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        let mut result = self.exec_block(body, env, globals);
        if let Err(exc) = result {
            if exc.is_sandbox_error {
                return Err(exc);
            }
            let mut handled = false;
            let mut handler_result: Result<Flow, PyException> = Err(exc.clone());
            for handler in handlers {
                let matches = match &handler.exc_type {
                    None => true,
                    Some(ty_expr) => {
                        let ty_val = self.eval_expr(ty_expr, env, globals)?;
                        self.exception_matches(&exc, &ty_val)
                    }
                };
                if matches {
                    handled = true;
                    let prev_exc = self.current_exception.replace(exc.clone());
                    if let Some(var_name) = &handler.name {
                        let exc_obj = self.exception_to_py_value(&exc);
                        self.set_var(var_name, exc_obj, env, globals);
                    }
                    handler_result = self.exec_block(&handler.body, env, globals);
                    self.current_exception = prev_exc;
                    break;
                }
            }
            result = if handled { handler_result } else { Err(exc) };
        } else if !else_body.is_empty() && matches!(result, Ok(Flow::None)) {
            result = self.exec_block(else_body, env, globals);
        }

        if !finally_body.is_empty() {
            let fin_res = self.exec_block(finally_body, env, globals);
            if let Err(fin_err) = fin_res {
                return Err(fin_err);
            }
            if let Ok(flow) = fin_res
                && !matches!(flow, Flow::None)
            {
                return Ok(flow);
            }
        }
        result
    }

    #[inline(never)]
    fn exec_import(
        &mut self,
        names: &[(String, Option<String>)],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        for (mod_name, alias) in names {
            let mod_val = self.import_module(mod_name)?;
            if let Some(a) = alias {
                self.set_var(a, mod_val, env, globals);
            } else if let Some(top) = mod_name.split('.').next() {
                let top_mod = self.import_module(top)?;
                self.set_var(top, top_mod, env, globals);
            }
        }
        Ok(Flow::None)
    }

    #[inline(never)]
    fn exec_import_from(
        &mut self,
        module: &str,
        names: &[(String, Option<String>)],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        let clean_mod = module.trim_start_matches('.');
        let mod_val = self.import_module(clean_mod)?;
        for (item, alias) in names {
            if item == "*" {
                if let PyValue::Module(m) = &mod_val {
                    let explicit_all: Option<Vec<String>> = {
                        let mb = m.borrow();
                        mb.attrs.get("__all__").and_then(|v| match v {
                            PyValue::List(l) => {
                                Some(l.borrow().iter().map(|x| x.to_str_basic()).collect())
                            }
                            PyValue::Tuple(t) => Some(t.iter().map(|x| x.to_str_basic()).collect()),
                            _ => None,
                        })
                    };
                    let entries: Vec<(String, PyValue)> = match explicit_all {
                        Some(names_list) => {
                            let mb = m.borrow();
                            names_list
                                .into_iter()
                                .filter_map(|k| mb.attrs.get(&k).cloned().map(|v| (k, v)))
                                .collect()
                        }
                        None => m
                            .borrow()
                            .attrs
                            .iter()
                            .filter(|(k, _)| !k.starts_with('_'))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                    };
                    for (k, v) in entries {
                        self.set_var(&k, v, env, globals);
                    }
                }
            } else {
                let imported = match self.get_attr(&mod_val, item) {
                    Ok(v) => v,
                    Err(_) => {
                        let sub = format!("{clean_mod}.{item}");
                        self.import_module(&sub).map_err(|_| {
                            PyException::new(
                                "ImportError",
                                format!("cannot import name '{item}' from '{clean_mod}'"),
                            )
                        })?
                    }
                };
                let bind_name = alias.as_deref().unwrap_or(item);
                self.set_var(bind_name, imported, env, globals);
            }
        }
        Ok(Flow::None)
    }

    fn exec_with(
        &mut self,
        items: &[(Expr, Option<Target>)],
        body: &[Stmt],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<Flow, PyException> {
        if items.is_empty() {
            return self.exec_block(body, env, globals);
        }
        let (ctx_expr, target) = &items[0];
        let mgr = self.eval_expr(ctx_expr, env, globals)?;
        let enter_fn = self
            .get_attr(&mgr, "__enter__")
            .or_else(|_| self.get_attr(&mgr, "__aenter__"))?;
        let entered = self.call_value(enter_fn, Vec::new(), BTreeMap::new())?;
        if let Some(t) = target {
            self.assign_target(t, entered, env, globals)?;
        }
        let exit_fn = self
            .get_attr(&mgr, "__exit__")
            .or_else(|_| self.get_attr(&mgr, "__aexit__"))?;

        let res = self.exec_with(&items[1..], body, env, globals);
        match res {
            Ok(flow) => {
                let _ = self.call_value(
                    exit_fn,
                    vec![PyValue::None, PyValue::None, PyValue::None],
                    BTreeMap::new(),
                )?;
                Ok(flow)
            }
            Err(exc) => {
                if exc.is_sandbox_error {
                    return Err(exc);
                }
                let exc_val = self.exception_to_py_value(&exc);
                let exc_cls = self
                    .exception_classes
                    .get(&exc.exc_type)
                    .cloned()
                    .map(PyValue::Class)
                    .unwrap_or(PyValue::Str(exc.exc_type.clone()));
                let suppressed = self.call_value(
                    exit_fn,
                    vec![exc_cls, exc_val, PyValue::None],
                    BTreeMap::new(),
                )?;
                if suppressed.is_truthy() {
                    Ok(Flow::None)
                } else {
                    Err(exc)
                }
            }
        }
    }

    fn set_var(
        &self,
        name: &str,
        val: PyValue,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) {
        let is_global = env.borrow().globals.iter().any(|g| g == name);
        if is_global {
            globals.borrow_mut().vars.insert(name.to_owned(), val);
            return;
        }
        let is_nonlocal = env.borrow().nonlocals.iter().any(|n| n == name);
        if is_nonlocal
            && let Some(parent) = env.borrow().parent.clone()
            && parent.borrow_mut().set_nonlocal(name, val.clone())
        {
            return;
        }
        env.borrow_mut().vars.insert(name.to_owned(), val);
    }

    fn lookup_var(
        &self,
        name: &str,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        if let Some(v) = env.borrow().lookup(name) {
            return Ok(v);
        }
        if let Some(v) = globals.borrow().vars.get(name) {
            return Ok(v.clone());
        }
        if let Some(v) = self.builtins.get(name) {
            return Ok(v.clone());
        }
        Err(PyException::new(
            "NameError",
            format!("name '{name}' is not defined"),
        ))
    }

    fn read_target(
        &mut self,
        target: &Target,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        match target {
            Target::Name(n) => self.lookup_var(n, env, globals),
            Target::Attr(obj, attr) => {
                let ov = self.eval_expr(obj, env, globals)?;
                self.get_attr(&ov, attr)
            }
            Target::Subscript(obj, idx) => {
                let ov = self.eval_expr(obj, env, globals)?;
                let iv = self.eval_expr(idx, env, globals)?;
                self.get_item(&ov, &iv)
            }
            Target::Tuple(_) | Target::Starred(_) => Err(PyException::new(
                "SyntaxError",
                "Invalid augmented assignment target",
            )),
        }
    }

    fn assign_target(
        &mut self,
        target: &Target,
        val: PyValue,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<(), PyException> {
        match target {
            Target::Name(n) => {
                self.set_var(n, val, env, globals);
                Ok(())
            }
            Target::Attr(obj, attr) => {
                let ov = self.eval_expr(obj, env, globals)?;
                self.set_attr(&ov, attr, val)
            }
            Target::Subscript(obj, idx) => {
                let ov = self.eval_expr(obj, env, globals)?;
                let iv = self.eval_expr(idx, env, globals)?;
                self.set_item(&ov, iv, val)
            }
            Target::Tuple(targets) => {
                let items = self.to_iterable_vec(&val)?;
                if let Some(star_pos) = targets.iter().position(|t| matches!(t, Target::Starred(_)))
                {
                    let min_len = targets.len() - 1;
                    if items.len() < min_len {
                        return Err(PyException::new(
                            "ValueError",
                            format!(
                                "not enough values to unpack (expected at least {min_len}, got {})",
                                items.len()
                            ),
                        ));
                    }
                    let after_count = targets.len() - 1 - star_pos;
                    let star_end = items.len() - after_count;
                    for (i, t) in targets[..star_pos].iter().enumerate() {
                        self.assign_target(t, items[i].clone(), env, globals)?;
                    }
                    if let Target::Starred(inner) = &targets[star_pos] {
                        let star_slice = items[star_pos..star_end].to_vec();
                        self.assign_target(inner, PyValue::list(star_slice), env, globals)?;
                    }
                    for (offset, t) in targets[star_pos + 1..].iter().enumerate() {
                        self.assign_target(t, items[star_end + offset].clone(), env, globals)?;
                    }
                } else {
                    if items.len() != targets.len() {
                        return Err(PyException::new(
                            "ValueError",
                            format!(
                                "cannot unpack {} values into {} targets",
                                items.len(),
                                targets.len()
                            ),
                        ));
                    }
                    for (t, v) in targets.iter().zip(items) {
                        self.assign_target(t, v, env, globals)?;
                    }
                }
                Ok(())
            }
            Target::Starred(inner) => self.assign_target(inner, val, env, globals),
        }
    }

    fn del_target(
        &mut self,
        target: &Target,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<(), PyException> {
        match target {
            Target::Name(n) => {
                if env.borrow_mut().vars.remove(n).is_none()
                    && globals.borrow_mut().vars.remove(n).is_none()
                {
                    return Err(PyException::new(
                        "NameError",
                        format!("name '{n}' is not defined"),
                    ));
                }
                Ok(())
            }
            Target::Attr(obj, attr) => {
                let ov = self.eval_expr(obj, env, globals)?;
                if let PyValue::Instance(inst) = ov {
                    if inst.borrow_mut().attrs.remove(attr).is_none() {
                        return Err(PyException::new(
                            "AttributeError",
                            format!("Cannot delete attribute '{attr}'"),
                        ));
                    }
                    Ok(())
                } else {
                    Err(PyException::new(
                        "AttributeError",
                        "Cannot delete attribute",
                    ))
                }
            }
            Target::Subscript(obj, idx) => {
                let ov = self.eval_expr(obj, env, globals)?;
                let iv = self.eval_expr(idx, env, globals)?;
                match ov {
                    PyValue::List(l) => {
                        let mut items = l.borrow_mut();
                        let pos = normalize_index(
                            iv.as_int().ok_or_else(|| {
                                PyException::new("TypeError", "list indices must be integers")
                            })?,
                            items.len(),
                        )?;
                        items.remove(pos);
                        Ok(())
                    }
                    PyValue::Dict(d) => {
                        if dict_remove(&mut d.borrow_mut(), &iv).is_none() {
                            return Err(PyException::new("KeyError", iv.to_repr_basic()));
                        }
                        Ok(())
                    }
                    _ => Err(PyException::new(
                        "TypeError",
                        "object does not support item deletion",
                    )),
                }
            }
            Target::Tuple(ts) => {
                for t in ts {
                    self.del_target(t, env, globals)?;
                }
                Ok(())
            }
            Target::Starred(_) => Err(PyException::new("SyntaxError", "cannot delete starred")),
        }
    }

    // ==================== Expressions ====================

    pub fn eval_expr(
        &mut self,
        expr: &Expr,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        self.consume_fuel(1)?;
        match &expr.kind {
            ExprKind::None => Ok(PyValue::None),
            ExprKind::Bool(b) => Ok(PyValue::Bool(*b)),
            ExprKind::Int(n) => Ok(PyValue::Int(*n)),
            ExprKind::Float(f) => Ok(PyValue::Float(*f)),
            ExprKind::Str(s) => Ok(PyValue::Str(s.clone())),
            ExprKind::FString(parts) => self.eval_fstring(parts, env, globals),
            ExprKind::Name(n) => self.lookup_var(n, env, globals),
            ExprKind::UnaryOp { op, operand } => {
                let v = self.eval_expr(operand, env, globals)?;
                eval_unary(*op, v)
            }
            ExprKind::Await(inner) => self.eval_expr(inner, env, globals),
            ExprKind::BinOp { left, op, right } => {
                let l = self.eval_expr(left, env, globals)?;
                let r = self.eval_expr(right, env, globals)?;
                self.eval_binop(l, *op, r)
            }
            ExprKind::BoolOp { op, values } => self.eval_boolop(*op, values, env, globals),
            ExprKind::Compare {
                left,
                ops,
                comparators,
            } => self.eval_compare_expr(left, ops, comparators, env, globals),
            ExprKind::IfExp { body, cond, orelse } => {
                if self.eval_expr(cond, env, globals)?.is_truthy() {
                    self.eval_expr(body, env, globals)
                } else {
                    self.eval_expr(orelse, env, globals)
                }
            }
            ExprKind::Lambda { params, body } => {
                self.eval_lambda(params, body, expr.line, expr.col, env, globals)
            }
            ExprKind::Call { func, args } => {
                let (callee, pos_args, kw_args) = self.eval_call_parts(func, args, env, globals)?;
                self.call_value(callee, pos_args, kw_args)
            }
            ExprKind::Attribute { value, attr } => {
                let ov = self.eval_expr(value, env, globals)?;
                self.get_attr(&ov, attr)
            }
            ExprKind::Subscript { value, index } => {
                self.eval_subscript_expr(value, index, env, globals)
            }
            ExprKind::List(items) => self.eval_seq_literal(items, false, false, env, globals),
            ExprKind::Tuple(items) => self.eval_seq_literal(items, true, false, env, globals),
            ExprKind::Set(items) => self.eval_seq_literal(items, false, true, env, globals),
            ExprKind::Dict(entries) => self.eval_dict_literal(entries, env, globals),
            ExprKind::ListComp { elt, generators } | ExprKind::GeneratorExp { elt, generators } => {
                self.eval_list_or_set_comp(elt, generators, false, env, globals)
            }
            ExprKind::SetComp { elt, generators } => {
                self.eval_list_or_set_comp(elt, generators, true, env, globals)
            }
            ExprKind::DictComp {
                key,
                value,
                generators,
            } => self.eval_dict_comp(key, value, generators, env, globals),
        }
    }

    #[inline(never)]
    fn eval_boolop(
        &mut self,
        op: BoolOp,
        values: &[Expr],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let mut last = PyValue::None;
        for vexpr in values {
            last = self.eval_expr(vexpr, env, globals)?;
            match op {
                BoolOp::And if !last.is_truthy() => return Ok(last),
                BoolOp::Or if last.is_truthy() => return Ok(last),
                _ => {}
            }
        }
        Ok(last)
    }

    #[inline(never)]
    fn eval_compare_expr(
        &mut self,
        left: &Expr,
        ops: &[CmpOp],
        comparators: &[Expr],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let mut lhs = self.eval_expr(left, env, globals)?;
        if ops.len() == 1 && matches!(lhs, PyValue::Instance(_)) {
            let dunder = match ops[0] {
                CmpOp::Eq => Some("__eq__"),
                CmpOp::NotEq => Some("__ne__"),
                CmpOp::Lt => Some("__lt__"),
                CmpOp::LtEq => Some("__le__"),
                CmpOp::Gt => Some("__gt__"),
                CmpOp::GtEq => Some("__ge__"),
                _ => None,
            };
            if let Some(mname) = dunder
                && let Ok(method) = self.get_attr(&lhs, mname)
            {
                let rhs = self.eval_expr(&comparators[0], env, globals)?;
                return self.call_value(method, vec![rhs], BTreeMap::new());
            }
        }
        for (op, rhs_expr) in ops.iter().zip(comparators.iter()) {
            let rhs = self.eval_expr(rhs_expr, env, globals)?;
            let ok = self.eval_cmp(&lhs, *op, &rhs)?;
            if !ok {
                return Ok(PyValue::Bool(false));
            }
            lhs = rhs;
        }
        Ok(PyValue::Bool(true))
    }

    #[inline(never)]
    fn eval_fstring(
        &mut self,
        parts: &[FStringPart],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let mut out = String::new();
        for part in parts {
            match part {
                FStringPart::Literal(s) => out.push_str(s),
                FStringPart::Formatted {
                    expr,
                    format_spec,
                    conversion,
                } => {
                    let val = self.eval_expr(expr, env, globals)?;
                    let converted = match conversion {
                        Some('r') => PyValue::Str(self.py_repr(&val)?),
                        Some('s') => PyValue::Str(self.py_str(&val)?),
                        _ => val,
                    };
                    let rendered = match format_spec {
                        Some(spec) if !spec.is_empty() => format_value_with_spec(&converted, spec)?,
                        _ => self.py_str(&converted)?,
                    };
                    out.push_str(&rendered);
                }
            }
        }
        Ok(PyValue::Str(out))
    }

    #[inline(never)]
    fn eval_lambda(
        &mut self,
        params: &[crate::parser::Param],
        body: &Expr,
        line: usize,
        col: usize,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let mut defaults = Vec::with_capacity(params.len());
        for p in params {
            match &p.default {
                Some(d) => defaults.push(Some(self.eval_expr(d, env, globals)?)),
                None => defaults.push(None),
            }
        }
        self.track_alloc()?;
        Ok(PyValue::Function(Rc::new(PyFunction {
            name: "<lambda>".to_owned(),
            params: params.to_vec(),
            defaults,
            body: vec![Stmt {
                kind: StmtKind::Return(Some(body.clone())),
                line,
                col,
            }],
            closure: Rc::clone(env),
            globals: Rc::clone(globals),
            is_lambda: true,
        })))
    }

    #[inline(never)]
    fn eval_call_parts(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<CallParts, PyException> {
        let callee = self.eval_expr(func, env, globals)?;
        let mut pos_args = Vec::new();
        let mut kw_args = BTreeMap::new();
        for arg in args {
            match arg {
                CallArg::Positional(e) => {
                    pos_args.push(self.eval_expr(e, env, globals)?);
                }
                CallArg::Starred(e) => {
                    let val = self.eval_expr(e, env, globals)?;
                    pos_args.extend(self.to_iterable_vec(&val)?);
                }
                CallArg::Keyword(k, e) => {
                    let v = self.eval_expr(e, env, globals)?;
                    kw_args.insert(k.clone(), v);
                }
                CallArg::DoubleStarred(e) => {
                    let val = self.eval_expr(e, env, globals)?;
                    if let PyValue::Dict(d) = val {
                        for (k, v) in d.borrow().iter() {
                            if let PyValue::Str(ks) = k {
                                kw_args.insert(ks.clone(), v.clone());
                            } else {
                                return Err(PyException::new(
                                    "TypeError",
                                    "keywords must be strings",
                                ));
                            }
                        }
                    } else {
                        return Err(PyException::new(
                            "TypeError",
                            "argument after ** must be a mapping",
                        ));
                    }
                }
            }
        }
        Ok((callee, pos_args, kw_args))
    }

    #[inline(never)]
    fn eval_subscript_expr(
        &mut self,
        value: &Expr,
        index: &SubscriptIndex,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let ov = self.eval_expr(value, env, globals)?;
        match index {
            SubscriptIndex::Index(idx_expr) => {
                let iv = self.eval_expr(idx_expr, env, globals)?;
                self.get_item(&ov, &iv)
            }
            SubscriptIndex::Slice { lower, upper, step } => {
                let lo = match lower {
                    Some(e) => Some(self.eval_expr(e, env, globals)?),
                    None => None,
                };
                let hi = match upper {
                    Some(e) => Some(self.eval_expr(e, env, globals)?),
                    None => None,
                };
                let st = match step {
                    Some(e) => Some(self.eval_expr(e, env, globals)?),
                    None => None,
                };
                self.eval_slice(&ov, lo, hi, st)
            }
        }
    }

    #[inline(never)]
    fn eval_seq_literal(
        &mut self,
        items: &[ListItem],
        is_tuple: bool,
        is_set: bool,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let mut out = Vec::new();
        for item in items {
            match item {
                ListItem::Normal(e) => {
                    let v = self.eval_expr(e, env, globals)?;
                    if is_set {
                        set_insert(&mut out, v);
                    } else {
                        out.push(v);
                    }
                }
                ListItem::Starred(e) => {
                    let v = self.eval_expr(e, env, globals)?;
                    for x in self.to_iterable_vec(&v)? {
                        if is_set {
                            set_insert(&mut out, x);
                        } else {
                            out.push(x);
                        }
                    }
                }
            }
        }
        self.track_alloc()?;
        if is_tuple {
            Ok(PyValue::Tuple(out))
        } else if is_set {
            Ok(PyValue::Set(Rc::new(RefCell::new(out))))
        } else {
            Ok(PyValue::list(out))
        }
    }

    #[inline(never)]
    fn eval_dict_literal(
        &mut self,
        entries: &[DictEntry],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let mut out = Vec::new();
        for entry in entries {
            match entry {
                DictEntry::Pair(k, v) => {
                    let kv = self.eval_expr(k, env, globals)?;
                    let vv = self.eval_expr(v, env, globals)?;
                    dict_set(&mut out, kv, vv);
                }
                DictEntry::Unpack(e) => {
                    let v = self.eval_expr(e, env, globals)?;
                    if let PyValue::Dict(d) = v {
                        for (dk, dv) in d.borrow().iter() {
                            dict_set(&mut out, dk.clone(), dv.clone());
                        }
                    } else {
                        return Err(PyException::new(
                            "TypeError",
                            "cannot unpack non-dict in dictionary literal",
                        ));
                    }
                }
            }
        }
        self.track_alloc()?;
        Ok(PyValue::dict(out))
    }

    #[inline(never)]
    fn eval_list_or_set_comp(
        &mut self,
        elt: &Expr,
        generators: &[Comprehension],
        is_set: bool,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let comp_env = EnvFrame::new(Some(Rc::clone(env)));
        let mut out = Vec::new();
        self.eval_comprehension(generators, 0, &comp_env, globals, &mut |vm, ce| {
            let v = vm.eval_expr(elt, ce, globals)?;
            if is_set {
                set_insert(&mut out, v);
            } else {
                out.push(v);
            }
            Ok(())
        })?;
        self.track_alloc()?;
        if is_set {
            Ok(PyValue::Set(Rc::new(RefCell::new(out))))
        } else {
            Ok(PyValue::list(out))
        }
    }

    #[inline(never)]
    fn eval_dict_comp(
        &mut self,
        key: &Expr,
        value: &Expr,
        generators: &[Comprehension],
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
    ) -> Result<PyValue, PyException> {
        let comp_env = EnvFrame::new(Some(Rc::clone(env)));
        let mut out = Vec::new();
        self.eval_comprehension(generators, 0, &comp_env, globals, &mut |vm, ce| {
            let k = vm.eval_expr(key, ce, globals)?;
            let v = vm.eval_expr(value, ce, globals)?;
            dict_set(&mut out, k, v);
            Ok(())
        })?;
        self.track_alloc()?;
        Ok(PyValue::dict(out))
    }

    fn eval_comprehension<F>(
        &mut self,
        gens: &[Comprehension],
        idx: usize,
        env: &Rc<RefCell<EnvFrame>>,
        globals: &Rc<RefCell<EnvFrame>>,
        emit: &mut F,
    ) -> Result<(), PyException>
    where
        F: FnMut(&mut Self, &Rc<RefCell<EnvFrame>>) -> Result<(), PyException>,
    {
        if idx >= gens.len() {
            return emit(self, env);
        }
        let comp = &gens[idx];
        let iter_val = self.eval_expr(&comp.iter, env, globals)?;
        let items = self.to_iterable_vec(&iter_val)?;
        for item in items {
            self.consume_fuel(1)?;
            self.assign_target(&comp.target, item, env, globals)?;
            let mut keep = true;
            for cond in &comp.ifs {
                if !self.eval_expr(cond, env, globals)?.is_truthy() {
                    keep = false;
                    break;
                }
            }
            if keep {
                self.eval_comprehension(gens, idx + 1, env, globals, emit)?;
            }
        }
        Ok(())
    }

    fn eval_binop(&mut self, l: PyValue, op: BinOp, r: PyValue) -> Result<PyValue, PyException> {
        // Custom dunder overload for instances
        if let PyValue::Instance(_) = &l {
            let dunder = match op {
                BinOp::Add => Some("__add__"),
                BinOp::Sub => Some("__sub__"),
                BinOp::Mul => Some("__mul__"),
                BinOp::Div => Some("__truediv__"),
                _ => None,
            };
            if let Some(mname) = dunder
                && let Ok(method) = self.get_attr(&l, mname)
            {
                return self.call_value(method, vec![r], BTreeMap::new());
            }
        }

        match op {
            BinOp::Add => match (l, r) {
                (PyValue::Int(a), PyValue::Int(b)) => Ok(PyValue::Int(a.wrapping_add(b))),
                (PyValue::Bool(a), PyValue::Int(b)) => Ok(PyValue::Int((a as i64) + b)),
                (PyValue::Int(a), PyValue::Bool(b)) => Ok(PyValue::Int(a + (b as i64))),
                (PyValue::Bool(a), PyValue::Bool(b)) => Ok(PyValue::Int((a as i64) + (b as i64))),
                (
                    a @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_)),
                    b @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_)),
                ) => Ok(PyValue::Float(
                    a.as_float().unwrap_or(0.0) + b.as_float().unwrap_or(0.0),
                )),
                (PyValue::Str(a), PyValue::Str(b)) => Ok(PyValue::Str(format!("{a}{b}"))),
                (PyValue::List(a), PyValue::List(b)) => {
                    let mut out = a.borrow().clone();
                    out.extend(b.borrow().iter().cloned());
                    Ok(PyValue::list(out))
                }
                (PyValue::Tuple(a), PyValue::Tuple(b)) => {
                    let mut out = a;
                    out.extend(b);
                    Ok(PyValue::Tuple(out))
                }
                (a, b) => Err(PyException::new(
                    "TypeError",
                    format!(
                        "unsupported operand type(s) for +: '{}' and '{}'",
                        a.type_name(),
                        b.type_name()
                    ),
                )),
            },
            BinOp::Sub => match (l, r) {
                (PyValue::Int(a), PyValue::Int(b)) => Ok(PyValue::Int(a.wrapping_sub(b))),
                (
                    a @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_)),
                    b @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_)),
                ) => Ok(PyValue::Float(
                    a.as_float().unwrap_or(0.0) - b.as_float().unwrap_or(0.0),
                )),
                (PyValue::Set(a), PyValue::Set(b)) => {
                    let b_ref = b.borrow();
                    let diff: Vec<PyValue> = a
                        .borrow()
                        .iter()
                        .filter(|x| !set_contains(&b_ref, x))
                        .cloned()
                        .collect();
                    Ok(PyValue::set(diff))
                }
                (a, b) => Err(PyException::new(
                    "TypeError",
                    format!(
                        "unsupported operand type(s) for -: '{}' and '{}'",
                        a.type_name(),
                        b.type_name()
                    ),
                )),
            },
            BinOp::Mul => match (l, r) {
                (PyValue::Int(a), PyValue::Int(b)) => Ok(PyValue::Int(a.wrapping_mul(b))),
                (PyValue::Str(s), PyValue::Int(n)) | (PyValue::Int(n), PyValue::Str(s)) => {
                    let count = n.clamp(0, 10_000) as usize;
                    Ok(PyValue::Str(s.repeat(count)))
                }
                (PyValue::List(lst), PyValue::Int(n)) | (PyValue::Int(n), PyValue::List(lst)) => {
                    let count = n.clamp(0, 10_000) as usize;
                    let items = lst.borrow();
                    let mut out = Vec::with_capacity(items.len() * count);
                    for _ in 0..count {
                        out.extend(items.iter().cloned());
                    }
                    Ok(PyValue::list(out))
                }
                (
                    a @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_)),
                    b @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_)),
                ) => Ok(PyValue::Float(
                    a.as_float().unwrap_or(0.0) * b.as_float().unwrap_or(0.0),
                )),
                (a, b) => Err(PyException::new(
                    "TypeError",
                    format!(
                        "unsupported operand type(s) for *: '{}' and '{}'",
                        a.type_name(),
                        b.type_name()
                    ),
                )),
            },
            BinOp::Div => {
                let fa = l.as_float().ok_or_else(|| {
                    PyException::new("TypeError", "division requires numeric operands")
                })?;
                let fb = r.as_float().ok_or_else(|| {
                    PyException::new("TypeError", "division requires numeric operands")
                })?;
                if fb == 0.0 {
                    return Err(PyException::new("ZeroDivisionError", "division by zero"));
                }
                Ok(PyValue::Float(fa / fb))
            }
            BinOp::FloorDiv => match (l, r) {
                (PyValue::Int(a), PyValue::Int(b)) => {
                    if b == 0 {
                        return Err(PyException::new(
                            "ZeroDivisionError",
                            "integer division by zero",
                        ));
                    }
                    Ok(PyValue::Int(a.div_euclid(b)))
                }
                (a, b) => {
                    let fa = a.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "floor division requires numeric operands")
                    })?;
                    let fb = b.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "floor division requires numeric operands")
                    })?;
                    if fb == 0.0 {
                        return Err(PyException::new(
                            "ZeroDivisionError",
                            "float floor division by zero",
                        ));
                    }
                    Ok(PyValue::Float((fa / fb).floor()))
                }
            },
            BinOp::Mod => match (l, r) {
                (PyValue::Int(a), PyValue::Int(b)) => {
                    if b == 0 {
                        return Err(PyException::new(
                            "ZeroDivisionError",
                            "integer modulo by zero",
                        ));
                    }
                    // Python floor-modulo
                    let rem = ((a % b) + b) % b;
                    Ok(PyValue::Int(rem))
                }
                (PyValue::Str(fmt), arg) => Ok(PyValue::Str(percent_format(&fmt, &arg))),
                (a, b) => {
                    let fa = a.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "modulo requires numeric operands")
                    })?;
                    let fb = b.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "modulo requires numeric operands")
                    })?;
                    if fb == 0.0 {
                        return Err(PyException::new(
                            "ZeroDivisionError",
                            "float modulo by zero",
                        ));
                    }
                    Ok(PyValue::Float(((fa % fb) + fb) % fb))
                }
            },
            BinOp::Pow => match (l, r) {
                (PyValue::Int(a), PyValue::Int(b)) if b >= 0 => {
                    if let Some(p) = a.checked_pow(b as u32) {
                        Ok(PyValue::Int(p))
                    } else {
                        Ok(PyValue::Float((a as f64).powf(b as f64)))
                    }
                }
                (a, b) => {
                    let fa = a.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "power requires numeric operands")
                    })?;
                    let fb = b.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "power requires numeric operands")
                    })?;
                    Ok(PyValue::Float(fa.powf(fb)))
                }
            },
            BinOp::BitAnd => match (l, r) {
                (PyValue::Set(a), PyValue::Set(b)) => {
                    let b_ref = b.borrow();
                    let inter: Vec<PyValue> = a
                        .borrow()
                        .iter()
                        .filter(|x| set_contains(&b_ref, x))
                        .cloned()
                        .collect();
                    Ok(PyValue::set(inter))
                }
                (a, b) => Ok(PyValue::Int(
                    a.as_int()
                        .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                        & b.as_int()
                            .ok_or_else(|| PyException::new("TypeError", "expected int"))?,
                )),
            },
            BinOp::BitOr => match (l, r) {
                (PyValue::Set(a), PyValue::Set(b)) => {
                    let mut out = a.borrow().clone();
                    for x in b.borrow().iter() {
                        set_insert(&mut out, x.clone());
                    }
                    Ok(PyValue::set(out))
                }
                (PyValue::Dict(a), PyValue::Dict(b)) => {
                    let mut out = a.borrow().clone();
                    for (k, v) in b.borrow().iter() {
                        dict_set(&mut out, k.clone(), v.clone());
                    }
                    Ok(PyValue::dict(out))
                }
                (
                    a @ (PyValue::Class(_) | PyValue::NativeFn(_) | PyValue::None),
                    b @ (PyValue::Class(_) | PyValue::NativeFn(_) | PyValue::None),
                ) => Ok(make_generic_alias(
                    PyValue::Str("Union".to_owned()),
                    PyValue::Tuple(vec![a, b]),
                )),
                (PyValue::Instance(ref inst), b) if inst.borrow().class.name == "GenericAlias" => {
                    Ok(make_generic_alias(
                        PyValue::Str("Union".to_owned()),
                        PyValue::Tuple(vec![PyValue::Instance(Rc::clone(inst)), b]),
                    ))
                }
                (a, PyValue::Instance(ref inst)) if inst.borrow().class.name == "GenericAlias" => {
                    Ok(make_generic_alias(
                        PyValue::Str("Union".to_owned()),
                        PyValue::Tuple(vec![a, PyValue::Instance(Rc::clone(inst))]),
                    ))
                }
                (a, b) => Ok(PyValue::Int(
                    a.as_int()
                        .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                        | b.as_int()
                            .ok_or_else(|| PyException::new("TypeError", "expected int"))?,
                )),
            },
            BinOp::BitXor => Ok(PyValue::Int(
                l.as_int()
                    .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                    ^ r.as_int()
                        .ok_or_else(|| PyException::new("TypeError", "expected int"))?,
            )),
            BinOp::Shl => Ok(PyValue::Int(
                l.as_int()
                    .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                    << (r
                        .as_int()
                        .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                        as u32),
            )),
            BinOp::Shr => Ok(PyValue::Int(
                l.as_int()
                    .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                    >> (r
                        .as_int()
                        .ok_or_else(|| PyException::new("TypeError", "expected int"))?
                        as u32),
            )),
        }
    }

    fn eval_cmp(&mut self, lhs: &PyValue, op: CmpOp, rhs: &PyValue) -> Result<bool, PyException> {
        match op {
            CmpOp::Eq => {
                if let PyValue::Instance(_) = lhs
                    && let Ok(method) = self.get_attr(lhs, "__eq__")
                {
                    return Ok(self
                        .call_value(method, vec![rhs.clone()], BTreeMap::new())?
                        .is_truthy());
                }
                Ok(lhs.py_eq(rhs))
            }
            CmpOp::NotEq => Ok(!self.eval_cmp(lhs, CmpOp::Eq, rhs)?),
            CmpOp::Lt => Ok(lhs.py_cmp(rhs)? == Ordering::Less),
            CmpOp::LtEq => Ok(lhs.py_cmp(rhs)? != Ordering::Greater),
            CmpOp::Gt => Ok(lhs.py_cmp(rhs)? == Ordering::Greater),
            CmpOp::GtEq => Ok(lhs.py_cmp(rhs)? != Ordering::Less),
            CmpOp::Is => Ok(lhs.py_is(rhs)),
            CmpOp::IsNot => Ok(!lhs.py_is(rhs)),
            CmpOp::In => self.eval_contains(rhs, lhs),
            CmpOp::NotIn => Ok(!self.eval_contains(rhs, lhs)?),
        }
    }

    fn eval_contains(&mut self, container: &PyValue, item: &PyValue) -> Result<bool, PyException> {
        match container {
            PyValue::Str(s) => {
                let needle = match item {
                    PyValue::Str(n) => n,
                    _ => {
                        return Err(PyException::new(
                            "TypeError",
                            "'in <string>' requires string as left operand",
                        ));
                    }
                };
                Ok(s.contains(needle.as_str()))
            }
            PyValue::List(l) => Ok(l.borrow().iter().any(|x| x.py_eq(item))),
            PyValue::Tuple(t) => Ok(t.iter().any(|x| x.py_eq(item))),
            PyValue::Set(s) => Ok(set_contains(&s.borrow(), item)),
            PyValue::Dict(d) => Ok(dict_get(&d.borrow(), item).is_some()),
            PyValue::Instance(_) => {
                if let Ok(m) = self.get_attr(container, "__contains__") {
                    Ok(self
                        .call_value(m, vec![item.clone()], BTreeMap::new())?
                        .is_truthy())
                } else {
                    let items = self.to_iterable_vec(container)?;
                    Ok(items.iter().any(|x| x.py_eq(item)))
                }
            }
            _ => Err(PyException::new(
                "TypeError",
                format!(
                    "argument of type '{}' is not iterable",
                    container.type_name()
                ),
            )),
        }
    }

    // ==================== Calls, Attributes, Indexing ====================

    pub fn call_value(
        &mut self,
        callee: PyValue,
        pos_args: Vec<PyValue>,
        kw_args: BTreeMap<String, PyValue>,
    ) -> Result<PyValue, PyException> {
        self.consume_fuel(1)?;
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(PyException::new(
                "RecursionError",
                format!("maximum recursion depth ({MAX_CALL_DEPTH}) exceeded"),
            ));
        }

        match callee {
            PyValue::NativeFn(nf) => {
                self.call_depth += 1;
                let res = (nf.func)(self, pos_args, kw_args);
                self.call_depth -= 1;
                res
            }
            PyValue::BoundMethod { self_val, func } => {
                let mut all_args = Vec::with_capacity(pos_args.len() + 1);
                all_args.push(*self_val);
                all_args.extend(pos_args);
                self.call_value(*func, all_args, kw_args)
            }
            PyValue::Function(func) => {
                self.call_depth += 1;
                let res = self.call_py_function(&func, pos_args, kw_args);
                self.call_depth -= 1;
                res
            }
            PyValue::Class(cls) => self.call_class(cls, pos_args, kw_args),
            PyValue::Instance(_) => {
                if let Ok(call_fn) = self.get_attr(&callee, "__call__") {
                    self.call_value(call_fn, pos_args, kw_args)
                } else {
                    Err(PyException::new(
                        "TypeError",
                        format!("'{}' object is not callable", callee.type_name()),
                    ))
                }
            }
            other => Err(PyException::new(
                "TypeError",
                format!("'{}' object is not callable", other.type_name()),
            )),
        }
    }

    #[inline(never)]
    fn call_class(
        &mut self,
        cls: Rc<PyClass>,
        pos_args: Vec<PyValue>,
        kw_args: BTreeMap<String, PyValue>,
    ) -> Result<PyValue, PyException> {
        self.track_alloc()?;
        if let Some(new_fn) = cls.lookup_attr("__new__") {
            let mut all = Vec::with_capacity(pos_args.len() + 1);
            all.push(PyValue::Class(Rc::clone(&cls)));
            all.extend(pos_args);
            return self.call_value(new_fn, all, kw_args);
        }

        let inst = PyInstance::instantiate(Rc::clone(&cls));
        if let Some(init_fn) = cls.lookup_attr("__init__") {
            let bound = PyValue::BoundMethod {
                self_val: Box::new(inst.clone()),
                func: Box::new(init_fn),
            };
            self.current_class_context
                .push((Rc::clone(&cls), inst.clone()));
            let init_res = self.call_value(bound, pos_args, kw_args);
            self.current_class_context.pop();
            init_res?;
        } else if !pos_args.is_empty()
            && cls.is_subclass_of("BaseException")
            && let PyValue::Instance(i) = &inst
        {
            let msg = pos_args
                .iter()
                .map(|a| a.to_str_basic())
                .collect::<Vec<_>>()
                .join(" ");
            i.borrow_mut()
                .attrs
                .insert("__message__".to_owned(), PyValue::Str(msg));
            i.borrow_mut()
                .attrs
                .insert("args".to_owned(), PyValue::Tuple(pos_args));
        }
        Ok(inst)
    }

    #[inline(never)]
    fn bind_function_args(
        &self,
        func: &PyFunction,
        pos_args: Vec<PyValue>,
        mut kw_args: BTreeMap<String, PyValue>,
    ) -> Result<Rc<RefCell<EnvFrame>>, PyException> {
        let local_env = EnvFrame::new(Some(Rc::clone(&func.closure)));

        let mut pos_idx = 0usize;
        let mut varargs_name: Option<String> = None;
        let mut kwargs_name: Option<String> = None;

        for (i, param) in func.params.iter().enumerate() {
            match param.kind {
                ParamKind::Normal => {
                    if pos_idx < pos_args.len() {
                        local_env
                            .borrow_mut()
                            .vars
                            .insert(param.name.clone(), pos_args[pos_idx].clone());
                        pos_idx += 1;
                    } else if let Some(v) = kw_args.remove(&param.name) {
                        local_env.borrow_mut().vars.insert(param.name.clone(), v);
                    } else if let Some(Some(def)) = func.defaults.get(i) {
                        local_env
                            .borrow_mut()
                            .vars
                            .insert(param.name.clone(), def.clone());
                    } else {
                        return Err(PyException::new(
                            "TypeError",
                            format!(
                                "{}() missing required argument: '{}'",
                                func.name, param.name
                            ),
                        ));
                    }
                }
                ParamKind::VarArgs => {
                    varargs_name = Some(param.name.clone());
                }
                ParamKind::KwArgs => {
                    kwargs_name = Some(param.name.clone());
                }
            }
        }

        let remaining_pos = if pos_idx < pos_args.len() {
            pos_args[pos_idx..].to_vec()
        } else {
            Vec::new()
        };

        if let Some(vn) = varargs_name {
            local_env
                .borrow_mut()
                .vars
                .insert(vn, PyValue::Tuple(remaining_pos));
        } else if !remaining_pos.is_empty() {
            return Err(PyException::new(
                "TypeError",
                format!("{}() takes fewer positional arguments", func.name),
            ));
        }

        if let Some(kn) = kwargs_name {
            let entries: Vec<(PyValue, PyValue)> = kw_args
                .into_iter()
                .map(|(k, v)| (PyValue::Str(k), v))
                .collect();
            local_env
                .borrow_mut()
                .vars
                .insert(kn, PyValue::dict(entries));
        } else if let Some((unexpected, _)) = kw_args.into_iter().next() {
            return Err(PyException::new(
                "TypeError",
                format!(
                    "{}() got an unexpected keyword argument '{unexpected}'",
                    func.name
                ),
            ));
        }

        Ok(local_env)
    }

    fn call_py_function(
        &mut self,
        func: &PyFunction,
        pos_args: Vec<PyValue>,
        kw_args: BTreeMap<String, PyValue>,
    ) -> Result<PyValue, PyException> {
        let local_env = self.bind_function_args(func, pos_args, kw_args)?;
        match self.exec_block(&func.body, &local_env, &func.globals)? {
            Flow::Return(v) => Ok(v),
            Flow::None => Ok(PyValue::None),
            Flow::Break => Err(PyException::new("SyntaxError", "'break' outside loop")),
            Flow::Continue => Err(PyException::new("SyntaxError", "'continue' outside loop")),
        }
    }

    pub fn get_attr(&mut self, obj: &PyValue, attr: &str) -> Result<PyValue, PyException> {
        match obj {
            PyValue::Module(m) => m.borrow().attrs.get(attr).cloned().ok_or_else(|| {
                PyException::new(
                    "AttributeError",
                    format!("module '{}' has no attribute '{attr}'", m.borrow().name),
                )
            }),
            PyValue::Class(c) => {
                if attr == "__name__" {
                    return Ok(PyValue::Str(c.name.clone()));
                }
                c.lookup_attr(attr).ok_or_else(|| {
                    PyException::new(
                        "AttributeError",
                        format!("type object '{}' has no attribute '{attr}'", c.name),
                    )
                })
            }
            PyValue::Instance(inst) => {
                if attr == "__class__" {
                    return Ok(PyValue::Class(Rc::clone(&inst.borrow().class)));
                }
                if let Some(v) = inst.borrow().attrs.get(attr).cloned() {
                    return Ok(v);
                }
                let cls = Rc::clone(&inst.borrow().class);
                // Support dynamic property getters stored under `__prop_<attr>`
                if let Some(prop_fn) = cls.lookup_attr(&format!("__prop_{attr}")) {
                    return self.call_value(prop_fn, vec![obj.clone()], BTreeMap::new());
                }
                if let Some(v) = cls.lookup_attr(attr) {
                    return match v {
                        PyValue::Function(_) | PyValue::NativeFn(_) => Ok(PyValue::BoundMethod {
                            self_val: Box::new(obj.clone()),
                            func: Box::new(v),
                        }),
                        other => Ok(other),
                    };
                }
                Err(PyException::new(
                    "AttributeError",
                    format!("'{}' object has no attribute '{attr}'", cls.name),
                ))
            }
            PyValue::Str(_) => self.str_method(obj.clone(), attr),
            PyValue::List(_) => self.list_method(obj.clone(), attr),
            PyValue::Dict(_) => self.dict_method(obj.clone(), attr),
            PyValue::Set(_) => self.set_method(obj.clone(), attr),
            PyValue::Tuple(_) => self.tuple_method(obj.clone(), attr),
            _ => Err(PyException::new(
                "AttributeError",
                format!("'{}' object has no attribute '{attr}'", obj.type_name()),
            )),
        }
    }

    pub fn set_attr(&mut self, obj: &PyValue, attr: &str, val: PyValue) -> Result<(), PyException> {
        match obj {
            PyValue::Instance(inst) => {
                inst.borrow_mut().attrs.insert(attr.to_owned(), val);
                Ok(())
            }
            PyValue::Class(cls) => {
                cls.attrs.borrow_mut().insert(attr.to_owned(), val);
                Ok(())
            }
            PyValue::Module(m) => {
                m.borrow_mut().attrs.insert(attr.to_owned(), val);
                Ok(())
            }
            _ => Err(PyException::new(
                "AttributeError",
                format!(
                    "'{}' object attribute '{attr}' is read-only",
                    obj.type_name()
                ),
            )),
        }
    }

    pub fn get_item(&mut self, obj: &PyValue, idx: &PyValue) -> Result<PyValue, PyException> {
        match obj {
            PyValue::List(l) => {
                let items = l.borrow();
                let i = idx.as_int().ok_or_else(|| {
                    PyException::new("TypeError", "list indices must be integers")
                })?;
                let pos = normalize_index(i, items.len())?;
                Ok(items[pos].clone())
            }
            PyValue::Tuple(t) => {
                let i = idx.as_int().ok_or_else(|| {
                    PyException::new("TypeError", "tuple indices must be integers")
                })?;
                let pos = normalize_index(i, t.len())?;
                Ok(t[pos].clone())
            }
            PyValue::Str(s) => {
                let chars: Vec<char> = s.chars().collect();
                let i = idx.as_int().ok_or_else(|| {
                    PyException::new("TypeError", "string indices must be integers")
                })?;
                let pos = normalize_index(i, chars.len())?;
                Ok(PyValue::Str(chars[pos].to_string()))
            }
            PyValue::Dict(d) => dict_get(&d.borrow(), idx)
                .ok_or_else(|| PyException::new("KeyError", idx.to_repr_basic())),
            PyValue::Instance(_) => {
                let m = self.get_attr(obj, "__getitem__")?;
                self.call_value(m, vec![idx.clone()], BTreeMap::new())
            }
            PyValue::Class(c) => {
                if let Some(m) = c.lookup_attr("__class_getitem__") {
                    self.call_value(m, vec![obj.clone(), idx.clone()], BTreeMap::new())
                } else {
                    Ok(make_generic_alias(obj.clone(), idx.clone()))
                }
            }
            PyValue::NativeFn(nf)
                if matches!(
                    nf.name.as_str(),
                    "dict" | "list" | "tuple" | "set" | "type" | "callable" | "frozenset"
                ) =>
            {
                Ok(make_generic_alias(obj.clone(), idx.clone()))
            }
            _ => Err(PyException::new(
                "TypeError",
                format!("'{}' object is not subscriptable", obj.type_name()),
            )),
        }
    }

    pub fn set_item(
        &mut self,
        obj: &PyValue,
        idx: PyValue,
        val: PyValue,
    ) -> Result<(), PyException> {
        match obj {
            PyValue::List(l) => {
                let mut items = l.borrow_mut();
                let i = idx.as_int().ok_or_else(|| {
                    PyException::new("TypeError", "list indices must be integers")
                })?;
                let pos = normalize_index(i, items.len())?;
                items[pos] = val;
                Ok(())
            }
            PyValue::Dict(d) => {
                dict_set(&mut d.borrow_mut(), idx, val);
                Ok(())
            }
            PyValue::Instance(_) => {
                let m = self.get_attr(obj, "__setitem__")?;
                self.call_value(m, vec![idx, val], BTreeMap::new())?;
                Ok(())
            }
            _ => Err(PyException::new(
                "TypeError",
                format!(
                    "'{}' object does not support item assignment",
                    obj.type_name()
                ),
            )),
        }
    }

    fn eval_slice(
        &mut self,
        obj: &PyValue,
        lower: Option<PyValue>,
        upper: Option<PyValue>,
        step: Option<PyValue>,
    ) -> Result<PyValue, PyException> {
        let step_val = match step {
            None | Some(PyValue::None) => 1i64,
            Some(v) => v
                .as_int()
                .ok_or_else(|| PyException::new("TypeError", "slice step must be an integer"))?,
        };
        if step_val == 0 {
            return Err(PyException::new("ValueError", "slice step cannot be zero"));
        }
        let lo_opt =
            match lower {
                None | Some(PyValue::None) => None,
                Some(v) => Some(v.as_int().ok_or_else(|| {
                    PyException::new("TypeError", "slice indices must be integers")
                })?),
            };
        let hi_opt =
            match upper {
                None | Some(PyValue::None) => None,
                Some(v) => Some(v.as_int().ok_or_else(|| {
                    PyException::new("TypeError", "slice indices must be integers")
                })?),
            };

        match obj {
            PyValue::Str(s) => {
                let chars: Vec<char> = s.chars().collect();
                let indices = compute_slice_indices(chars.len(), lo_opt, hi_opt, step_val);
                let out: String = indices.into_iter().map(|i| chars[i]).collect();
                Ok(PyValue::Str(out))
            }
            PyValue::List(l) => {
                let items = l.borrow();
                let indices = compute_slice_indices(items.len(), lo_opt, hi_opt, step_val);
                let out: Vec<PyValue> = indices.into_iter().map(|i| items[i].clone()).collect();
                Ok(PyValue::list(out))
            }
            PyValue::Tuple(t) => {
                let indices = compute_slice_indices(t.len(), lo_opt, hi_opt, step_val);
                let out: Vec<PyValue> = indices.into_iter().map(|i| t[i].clone()).collect();
                Ok(PyValue::Tuple(out))
            }
            PyValue::Instance(_) => {
                // Pass a slice dict/tuple to __getitem__ if supported, or slice iterable
                let items = self.to_iterable_vec(obj)?;
                let indices = compute_slice_indices(items.len(), lo_opt, hi_opt, step_val);
                let out: Vec<PyValue> = indices.into_iter().map(|i| items[i].clone()).collect();
                Ok(PyValue::list(out))
            }
            _ => Err(PyException::new(
                "TypeError",
                format!("'{}' object is not subscriptable", obj.type_name()),
            )),
        }
    }

    pub fn to_iterable_vec(&mut self, val: &PyValue) -> Result<Vec<PyValue>, PyException> {
        match val {
            PyValue::List(l) => Ok(l.borrow().clone()),
            PyValue::Tuple(t) => Ok(t.clone()),
            PyValue::Set(s) => Ok(s.borrow().clone()),
            PyValue::Dict(d) => Ok(d.borrow().iter().map(|(k, _)| k.clone()).collect()),
            PyValue::Str(s) => Ok(s.chars().map(|c| PyValue::Str(c.to_string())).collect()),
            PyValue::Instance(_) => {
                let iter_fn = self
                    .get_attr(val, "__iter__")
                    .or_else(|_| self.get_attr(val, "__aiter__"))
                    .map_err(|_| {
                        PyException::new(
                            "TypeError",
                            format!("'{}' object is not iterable", val.type_name()),
                        )
                    })?;
                let iter_res = self.call_value(iter_fn, Vec::new(), BTreeMap::new())?;
                match iter_res {
                    PyValue::List(l) => Ok(l.borrow().clone()),
                    PyValue::Tuple(t) => Ok(t),
                    other => Err(PyException::new(
                        "TypeError",
                        format!("__iter__() returned non-iterable '{}'", other.type_name()),
                    )),
                }
            }
            _ => Err(PyException::new(
                "TypeError",
                format!("'{}' object is not iterable", val.type_name()),
            )),
        }
    }

    pub fn py_str(&mut self, val: &PyValue) -> Result<String, PyException> {
        if let PyValue::Instance(_) = val {
            if let Ok(m) = self.get_attr(val, "__str__") {
                return Ok(self
                    .call_value(m, Vec::new(), BTreeMap::new())?
                    .to_str_basic());
            }
            if let Ok(m) = self.get_attr(val, "__repr__") {
                return Ok(self
                    .call_value(m, Vec::new(), BTreeMap::new())?
                    .to_str_basic());
            }
        }
        Ok(val.to_str_basic())
    }

    pub fn py_repr(&mut self, val: &PyValue) -> Result<String, PyException> {
        if let PyValue::Instance(_) = val
            && let Ok(m) = self.get_attr(val, "__repr__")
        {
            return Ok(self
                .call_value(m, Vec::new(), BTreeMap::new())?
                .to_str_basic());
        }
        Ok(val.to_repr_basic())
    }

    pub fn py_len(&mut self, val: &PyValue) -> Result<usize, PyException> {
        match val {
            PyValue::Str(s) => Ok(s.chars().count()),
            PyValue::List(l) => Ok(l.borrow().len()),
            PyValue::Tuple(t) => Ok(t.len()),
            PyValue::Dict(d) => Ok(d.borrow().len()),
            PyValue::Set(s) => Ok(s.borrow().len()),
            PyValue::Instance(_) => {
                let m = self.get_attr(val, "__len__").map_err(|_| {
                    PyException::new(
                        "TypeError",
                        format!("object of type '{}' has no len()", val.type_name()),
                    )
                })?;
                let r = self.call_value(m, Vec::new(), BTreeMap::new())?;
                r.as_int()
                    .map(|n| n.max(0) as usize)
                    .ok_or_else(|| PyException::new("TypeError", "__len__() must return int"))
            }
            _ => Err(PyException::new(
                "TypeError",
                format!("object of type '{}' has no len()", val.type_name()),
            )),
        }
    }

    // ==================== Module Imports ====================

    pub fn import_module(&mut self, name: &str) -> Result<PyValue, PyException> {
        if let Some(existing) = self.modules.get(name) {
            return Ok(existing.clone());
        }

        // 1. Standard library modules
        if let Some(m) = stdlib::load_stdlib_module(self, name) {
            self.modules.insert(name.to_owned(), m.clone());
            return Ok(m);
        }

        // 2. Built-in SAP educational mock shims
        if let Some(m) = sap_shims::load_sap_shim_module(self, name) {
            self.modules.insert(name.to_owned(), m.clone());
            return Ok(m);
        }

        // 3. Multi-file workspace `.py` imports
        let candidates = [
            format!("{}.py", name.replace('.', "/")),
            format!("{}/__init__.py", name.replace('.', "/")),
            format!("./{}.py", name.replace('.', "/")),
        ];
        let found = {
            let vfs = self.vfs_files.borrow();
            candidates.iter().find_map(|cand| {
                let norm_cand = normalize_vfs_path(cand);
                vfs.iter()
                    .find(|(k, _)| {
                        let norm = normalize_vfs_path(k);
                        norm == norm_cand || norm.ends_with(&format!("/{norm_cand}"))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
            })
        };

        if let Some((filename, source)) = found {
            let program = parse(&source).map_err(|e| {
                PyException::new(
                    "SyntaxError",
                    format!("in '{filename}' line {}: {}", e.line, e.message),
                )
            })?;
            // Insert placeholder module first to break circular imports cleanly
            let mod_rc = PyModule::new(name);
            let mod_val = PyValue::Module(Rc::clone(&mod_rc));
            self.modules.insert(name.to_owned(), mod_val.clone());

            let mod_globals = self.exec_program(&program, name)?;
            {
                let mut m = mod_rc.borrow_mut();
                for (k, v) in &mod_globals.borrow().vars {
                    m.attrs.insert(k.clone(), v.clone());
                }
            }
            return Ok(mod_val);
        }

        Err(PyException::new(
            "ModuleNotFoundError",
            format!("No module named '{name}'"),
        ))
    }

    // ==================== Exceptions ====================

    fn exception_matches(&self, exc: &PyException, target: &PyValue) -> bool {
        match target {
            PyValue::Tuple(items) => items.iter().any(|t| self.exception_matches(exc, t)),
            PyValue::Class(target_cls) => {
                if let Some(PyValue::Instance(inst)) = &exc.value {
                    return inst.borrow().class.is_subclass_of(&target_cls.name);
                }
                if let Some(exc_cls) = self.exception_classes.get(&exc.exc_type) {
                    exc_cls.is_subclass_of(&target_cls.name)
                } else {
                    exc.exc_type == target_cls.name
                        || target_cls.name == "Exception"
                        || target_cls.name == "BaseException"
                }
            }
            _ => false,
        }
    }

    fn exception_to_py_value(&self, exc: &PyException) -> PyValue {
        if let Some(v) = &exc.value {
            return v.clone();
        }
        let cls = self
            .exception_classes
            .get(&exc.exc_type)
            .cloned()
            .unwrap_or_else(|| {
                self.exception_classes
                    .get("Exception")
                    .cloned()
                    .unwrap_or_else(|| PyClass::new(&exc.exc_type, Vec::new()))
            });
        let inst = PyInstance::instantiate(cls);
        if let PyValue::Instance(i) = &inst {
            i.borrow_mut()
                .attrs
                .insert("__message__".to_owned(), PyValue::Str(exc.message.clone()));
            i.borrow_mut().attrs.insert(
                "args".to_owned(),
                PyValue::Tuple(vec![PyValue::Str(exc.message.clone())]),
            );
        }
        inst
    }

    fn py_value_to_exception(&self, val: PyValue) -> PyException {
        match val {
            PyValue::Instance(ref inst) => {
                let borrow = inst.borrow();
                let exc_type = borrow.class.name.clone();
                let msg = borrow
                    .attrs
                    .get("__message__")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_default();
                PyException::with_value(exc_type, msg, val.clone())
            }
            PyValue::Class(cls) => PyException::new(cls.name.clone(), ""),
            other => PyException::new("Exception", other.to_str_basic()),
        }
    }

    // ==================== Built-in Functions & Methods ====================

    fn init_builtins(&mut self) {
        // Exception hierarchy
        let base_exc = PyClass::new("BaseException", Vec::new());
        let exc = PyClass::new("Exception", vec![Rc::clone(&base_exc)]);
        let lookup = PyClass::new("LookupError", vec![Rc::clone(&exc)]);
        let arith = PyClass::new("ArithmeticError", vec![Rc::clone(&exc)]);
        let os_err = PyClass::new("OSError", vec![Rc::clone(&exc)]);

        let pairs: Vec<(&str, Rc<PyClass>)> = vec![
            ("BaseException", Rc::clone(&base_exc)),
            ("Exception", Rc::clone(&exc)),
            ("LookupError", Rc::clone(&lookup)),
            ("ArithmeticError", Rc::clone(&arith)),
            ("OSError", Rc::clone(&os_err)),
            ("IOError", Rc::clone(&os_err)),
            (
                "FileNotFoundError",
                PyClass::new("FileNotFoundError", vec![Rc::clone(&os_err)]),
            ),
            (
                "PermissionError",
                PyClass::new("PermissionError", vec![Rc::clone(&os_err)]),
            ),
            (
                "ValueError",
                PyClass::new("ValueError", vec![Rc::clone(&exc)]),
            ),
            (
                "KeyError",
                PyClass::new("KeyError", vec![Rc::clone(&lookup)]),
            ),
            (
                "IndexError",
                PyClass::new("IndexError", vec![Rc::clone(&lookup)]),
            ),
            (
                "TypeError",
                PyClass::new("TypeError", vec![Rc::clone(&exc)]),
            ),
            (
                "RuntimeError",
                PyClass::new("RuntimeError", vec![Rc::clone(&exc)]),
            ),
            (
                "AttributeError",
                PyClass::new("AttributeError", vec![Rc::clone(&exc)]),
            ),
            (
                "NameError",
                PyClass::new("NameError", vec![Rc::clone(&exc)]),
            ),
            (
                "ZeroDivisionError",
                PyClass::new("ZeroDivisionError", vec![Rc::clone(&arith)]),
            ),
            (
                "ImportError",
                PyClass::new("ImportError", vec![Rc::clone(&exc)]),
            ),
            (
                "ModuleNotFoundError",
                PyClass::new("ModuleNotFoundError", vec![Rc::clone(&exc)]),
            ),
            (
                "AssertionError",
                PyClass::new("AssertionError", vec![Rc::clone(&exc)]),
            ),
            (
                "StopIteration",
                PyClass::new("StopIteration", vec![Rc::clone(&exc)]),
            ),
            (
                "NotImplementedError",
                PyClass::new("NotImplementedError", vec![Rc::clone(&exc)]),
            ),
            (
                "RecursionError",
                PyClass::new("RecursionError", vec![Rc::clone(&exc)]),
            ),
        ];
        for (name, cls) in pairs {
            self.exception_classes
                .insert(name.to_owned(), Rc::clone(&cls));
            self.builtins.insert(name.to_owned(), PyValue::Class(cls));
        }

        // Core built-in functions
        self.builtins.insert(
            "print".to_owned(),
            PyValue::native_fn("print", |vm, args, kwargs| {
                let sep = kwargs
                    .get("sep")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| " ".to_owned());
                let end = kwargs
                    .get("end")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "\n".to_owned());
                let mut parts = Vec::with_capacity(args.len());
                for a in &args {
                    parts.push(vm.py_str(a)?);
                }
                let mut text = parts.join(&sep);
                if end != "\n" {
                    text.push_str(&end);
                }
                vm.console.push(ConsoleLevel::Info, text);
                Ok(PyValue::None)
            }),
        );

        self.builtins.insert(
            "len".to_owned(),
            PyValue::native_fn("len", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "len() takes 1 argument"))?;
                Ok(PyValue::Int(vm.py_len(arg)? as i64))
            }),
        );

        self.builtins.insert(
            "range".to_owned(),
            PyValue::native_fn("range", |vm, args, _| {
                let (start, stop, step) = match args.len() {
                    1 => (0, require_int(&args[0], "range")?, 1),
                    2 => (
                        require_int(&args[0], "range")?,
                        require_int(&args[1], "range")?,
                        1,
                    ),
                    3 => (
                        require_int(&args[0], "range")?,
                        require_int(&args[1], "range")?,
                        require_int(&args[2], "range")?,
                    ),
                    _ => {
                        return Err(PyException::new(
                            "TypeError",
                            "range() expects 1 to 3 arguments",
                        ));
                    }
                };
                if step == 0 {
                    return Err(PyException::new(
                        "ValueError",
                        "range() arg 3 must not be zero",
                    ));
                }
                let mut out = Vec::new();
                let mut cur = start;
                while (step > 0 && cur < stop) || (step < 0 && cur > stop) {
                    vm.consume_fuel(1)?;
                    out.push(PyValue::Int(cur));
                    cur += step;
                }
                Ok(PyValue::list(out))
            }),
        );

        self.builtins.insert(
            "enumerate".to_owned(),
            PyValue::native_fn("enumerate", |vm, args, kwargs| {
                let iter_arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "enumerate() missing iterable"))?;
                let start = if let Some(s) = args.get(1).or_else(|| kwargs.get("start")) {
                    require_int(s, "enumerate")?
                } else {
                    0
                };
                let items = vm.to_iterable_vec(iter_arg)?;
                let out: Vec<PyValue> = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| PyValue::Tuple(vec![PyValue::Int(start + i as i64), v]))
                    .collect();
                Ok(PyValue::list(out))
            }),
        );

        self.builtins.insert(
            "zip".to_owned(),
            PyValue::native_fn("zip", |vm, args, _| {
                if args.is_empty() {
                    return Ok(PyValue::list(Vec::new()));
                }
                let mut vecs = Vec::with_capacity(args.len());
                for a in &args {
                    vecs.push(vm.to_iterable_vec(a)?);
                }
                let min_len = vecs.iter().map(|v| v.len()).min().unwrap_or(0);
                let mut out = Vec::with_capacity(min_len);
                for i in 0..min_len {
                    let tuple: Vec<PyValue> = vecs.iter().map(|v| v[i].clone()).collect();
                    out.push(PyValue::Tuple(tuple));
                }
                Ok(PyValue::list(out))
            }),
        );

        self.builtins.insert(
            "map".to_owned(),
            PyValue::native_fn("map", |vm, args, _| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "map() requires at least 2 arguments",
                    ));
                }
                let func = args[0].clone();
                let mut iters = Vec::new();
                for a in &args[1..] {
                    iters.push(vm.to_iterable_vec(a)?);
                }
                let min_len = iters.iter().map(|v| v.len()).min().unwrap_or(0);
                let mut out = Vec::with_capacity(min_len);
                for i in 0..min_len {
                    let call_args: Vec<PyValue> = iters.iter().map(|v| v[i].clone()).collect();
                    out.push(vm.call_value(func.clone(), call_args, BTreeMap::new())?);
                }
                Ok(PyValue::list(out))
            }),
        );

        self.builtins.insert(
            "filter".to_owned(),
            PyValue::native_fn("filter", |vm, args, _| {
                if args.len() != 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "filter() requires 2 arguments",
                    ));
                }
                let func = args[0].clone();
                let items = vm.to_iterable_vec(&args[1])?;
                let mut out = Vec::new();
                for item in items {
                    let keep = if matches!(func, PyValue::None) {
                        item.is_truthy()
                    } else {
                        vm.call_value(func.clone(), vec![item.clone()], BTreeMap::new())?
                            .is_truthy()
                    };
                    if keep {
                        out.push(item);
                    }
                }
                Ok(PyValue::list(out))
            }),
        );

        self.builtins.insert(
            "sorted".to_owned(),
            PyValue::native_fn("sorted", |vm, args, kwargs| {
                let iter_arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "sorted() missing iterable"))?;
                let items = vm.to_iterable_vec(iter_arg)?;
                let key_fn = kwargs
                    .get("key")
                    .cloned()
                    .filter(|v| !matches!(v, PyValue::None));
                let reverse = kwargs.get("reverse").is_some_and(|v| v.is_truthy());
                let sorted = sort_py_values(vm, items, key_fn, reverse)?;
                Ok(PyValue::list(sorted))
            }),
        );

        self.builtins.insert(
            "reversed".to_owned(),
            PyValue::native_fn("reversed", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "reversed() takes 1 argument"))?;
                let mut items = vm.to_iterable_vec(arg)?;
                items.reverse();
                Ok(PyValue::list(items))
            }),
        );

        self.builtins.insert(
            "sum".to_owned(),
            PyValue::native_fn("sum", |vm, args, kwargs| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "sum() missing iterable"))?;
                let start = args
                    .get(1)
                    .or_else(|| kwargs.get("start"))
                    .cloned()
                    .unwrap_or(PyValue::Int(0));
                let items = vm.to_iterable_vec(arg)?;
                let mut acc = start;
                for item in items {
                    acc = vm.eval_binop(acc, BinOp::Add, item)?;
                }
                Ok(acc)
            }),
        );

        self.builtins.insert(
            "min".to_owned(),
            PyValue::native_fn("min", |vm, args, kwargs| {
                min_max_builtin(vm, args, kwargs, false)
            }),
        );

        self.builtins.insert(
            "max".to_owned(),
            PyValue::native_fn("max", |vm, args, kwargs| {
                min_max_builtin(vm, args, kwargs, true)
            }),
        );

        self.builtins.insert(
            "abs".to_owned(),
            PyValue::native_fn("abs", |_, args, _| match args.first() {
                Some(PyValue::Int(i)) => Ok(PyValue::Int(i.abs())),
                Some(PyValue::Float(f)) => Ok(PyValue::Float(f.abs())),
                Some(PyValue::Bool(b)) => Ok(PyValue::Int(if *b { 1 } else { 0 })),
                _ => Err(PyException::new("TypeError", "abs() expects a number")),
            }),
        );

        self.builtins.insert(
            "round".to_owned(),
            PyValue::native_fn("round", |_, args, _| {
                let val = args
                    .first()
                    .and_then(|v| v.as_float())
                    .ok_or_else(|| PyException::new("TypeError", "round() expects a number"))?;
                if let Some(nd) = args.get(1).filter(|v| !matches!(v, PyValue::None)) {
                    let digits = require_int(nd, "round")? as i32;
                    let factor = 10_f64.powi(digits);
                    Ok(PyValue::Float((val * factor).round() / factor))
                } else {
                    Ok(PyValue::Int(val.round() as i64))
                }
            }),
        );

        self.builtins.insert(
            "int".to_owned(),
            PyValue::native_fn("int", |_, args, _| {
                let Some(arg) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let base = args.get(1).and_then(|v| v.as_int());
                match arg {
                    PyValue::Int(i) => Ok(PyValue::Int(*i)),
                    PyValue::Float(f) => Ok(PyValue::Int(*f as i64)),
                    PyValue::Bool(b) => Ok(PyValue::Int(if *b { 1 } else { 0 })),
                    PyValue::Str(s) => {
                        let t = s.trim();
                        let res = if let Some(radix) = base {
                            i64::from_str_radix(t, radix as u32)
                        } else {
                            t.parse::<i64>()
                        };
                        res.map(PyValue::Int).map_err(|_| {
                            PyException::new(
                                "ValueError",
                                format!("invalid literal for int(): '{s}'"),
                            )
                        })
                    }
                    _ => Err(PyException::new(
                        "TypeError",
                        format!("int() argument cannot be '{}'", arg.type_name()),
                    )),
                }
            }),
        );

        self.builtins.insert(
            "float".to_owned(),
            PyValue::native_fn("float", |_, args, _| {
                let Some(arg) = args.first() else {
                    return Ok(PyValue::Float(0.0));
                };
                match arg {
                    PyValue::Int(i) => Ok(PyValue::Float(*i as f64)),
                    PyValue::Float(f) => Ok(PyValue::Float(*f)),
                    PyValue::Bool(b) => Ok(PyValue::Float(if *b { 1.0 } else { 0.0 })),
                    PyValue::Str(s) => s.trim().parse::<f64>().map(PyValue::Float).map_err(|_| {
                        PyException::new(
                            "ValueError",
                            format!("could not convert string to float: '{s}'"),
                        )
                    }),
                    _ => Err(PyException::new(
                        "TypeError",
                        "float() argument must be string or number",
                    )),
                }
            }),
        );

        self.builtins.insert(
            "str".to_owned(),
            PyValue::native_fn("str", |vm, args, _| {
                if let Some(arg) = args.first() {
                    Ok(PyValue::Str(vm.py_str(arg)?))
                } else {
                    Ok(PyValue::Str(String::new()))
                }
            }),
        );

        self.builtins.insert(
            "repr".to_owned(),
            PyValue::native_fn("repr", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "repr() takes 1 argument"))?;
                Ok(PyValue::Str(vm.py_repr(arg)?))
            }),
        );

        self.builtins.insert(
            "bool".to_owned(),
            PyValue::native_fn("bool", |_, args, _| {
                Ok(PyValue::Bool(args.first().is_some_and(|v| v.is_truthy())))
            }),
        );

        self.builtins.insert(
            "list".to_owned(),
            PyValue::native_fn("list", |vm, args, _| {
                if let Some(arg) = args.first() {
                    Ok(PyValue::list(vm.to_iterable_vec(arg)?))
                } else {
                    Ok(PyValue::list(Vec::new()))
                }
            }),
        );

        self.builtins.insert(
            "tuple".to_owned(),
            PyValue::native_fn("tuple", |vm, args, _| {
                if let Some(arg) = args.first() {
                    Ok(PyValue::Tuple(vm.to_iterable_vec(arg)?))
                } else {
                    Ok(PyValue::Tuple(Vec::new()))
                }
            }),
        );

        self.builtins.insert(
            "set".to_owned(),
            PyValue::native_fn("set", |vm, args, _| {
                if let Some(arg) = args.first() {
                    Ok(PyValue::set(vm.to_iterable_vec(arg)?))
                } else {
                    Ok(PyValue::set(Vec::new()))
                }
            }),
        );

        self.builtins.insert(
            "dict".to_owned(),
            PyValue::native_fn("dict", |vm, args, kwargs| {
                let mut out = Vec::new();
                if let Some(first) = args.first() {
                    match first {
                        PyValue::Dict(d) => {
                            out = d.borrow().clone();
                        }
                        other => {
                            for item in vm.to_iterable_vec(other)? {
                                let pair = vm.to_iterable_vec(&item)?;
                                if pair.len() != 2 {
                                    return Err(PyException::new(
                                        "ValueError",
                                        "dictionary update sequence element must have length 2",
                                    ));
                                }
                                dict_set(&mut out, pair[0].clone(), pair[1].clone());
                            }
                        }
                    }
                }
                for (k, v) in kwargs {
                    dict_set(&mut out, PyValue::Str(k), v);
                }
                Ok(PyValue::dict(out))
            }),
        );

        self.builtins.insert(
            "isinstance".to_owned(),
            PyValue::native_fn("isinstance", |_, args, _| {
                if args.len() != 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "isinstance() expects 2 arguments",
                    ));
                }
                Ok(PyValue::Bool(check_isinstance(&args[0], &args[1])))
            }),
        );

        self.builtins.insert(
            "type".to_owned(),
            PyValue::native_fn("type", |_, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "type() expects 1 argument"))?;
                if let PyValue::Instance(inst) = arg {
                    return Ok(PyValue::Class(Rc::clone(&inst.borrow().class)));
                }
                Ok(PyValue::Class(PyClass::new(arg.type_name(), Vec::new())))
            }),
        );

        self.builtins.insert(
            "any".to_owned(),
            PyValue::native_fn("any", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "any() takes 1 argument"))?;
                for item in vm.to_iterable_vec(arg)? {
                    if item.is_truthy() {
                        return Ok(PyValue::Bool(true));
                    }
                }
                Ok(PyValue::Bool(false))
            }),
        );

        self.builtins.insert(
            "all".to_owned(),
            PyValue::native_fn("all", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "all() takes 1 argument"))?;
                for item in vm.to_iterable_vec(arg)? {
                    if !item.is_truthy() {
                        return Ok(PyValue::Bool(false));
                    }
                }
                Ok(PyValue::Bool(true))
            }),
        );

        self.builtins.insert(
            "hasattr".to_owned(),
            PyValue::native_fn("hasattr", |vm, args, _| {
                if args.len() != 2 {
                    return Err(PyException::new("TypeError", "hasattr() takes 2 arguments"));
                }
                let PyValue::Str(attr) = &args[1] else {
                    return Err(PyException::new(
                        "TypeError",
                        "attribute name must be string",
                    ));
                };
                Ok(PyValue::Bool(vm.get_attr(&args[0], attr).is_ok()))
            }),
        );

        self.builtins.insert(
            "getattr".to_owned(),
            PyValue::native_fn("getattr", |vm, args, _| {
                if args.len() < 2 || args.len() > 3 {
                    return Err(PyException::new(
                        "TypeError",
                        "getattr() takes 2 or 3 arguments",
                    ));
                }
                let PyValue::Str(attr) = &args[1] else {
                    return Err(PyException::new(
                        "TypeError",
                        "attribute name must be string",
                    ));
                };
                match vm.get_attr(&args[0], attr) {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        if let Some(default) = args.get(2) {
                            Ok(default.clone())
                        } else {
                            Err(e)
                        }
                    }
                }
            }),
        );

        self.builtins.insert(
            "setattr".to_owned(),
            PyValue::native_fn("setattr", |vm, args, _| {
                if args.len() != 3 {
                    return Err(PyException::new("TypeError", "setattr() takes 3 arguments"));
                }
                let PyValue::Str(attr) = &args[1] else {
                    return Err(PyException::new(
                        "TypeError",
                        "attribute name must be string",
                    ));
                };
                vm.set_attr(&args[0], attr, args[2].clone())?;
                Ok(PyValue::None)
            }),
        );

        self.builtins.insert(
            "callable".to_owned(),
            PyValue::native_fn("callable", |vm, args, _| {
                let Some(a) = args.first() else {
                    return Ok(PyValue::Bool(false));
                };
                let is_call = matches!(
                    a,
                    PyValue::Function(_)
                        | PyValue::NativeFn(_)
                        | PyValue::BoundMethod { .. }
                        | PyValue::Class(_)
                ) || vm.get_attr(a, "__call__").is_ok();
                Ok(PyValue::Bool(is_call))
            }),
        );

        self.builtins.insert(
            "chr".to_owned(),
            PyValue::native_fn("chr", |_, args, _| {
                let n = require_int(
                    args.first()
                        .ok_or_else(|| PyException::new("TypeError", "chr() takes 1 argument"))?,
                    "chr",
                )?;
                let ch = char::from_u32(n as u32)
                    .ok_or_else(|| PyException::new("ValueError", "chr() arg not in range"))?;
                Ok(PyValue::Str(ch.to_string()))
            }),
        );

        self.builtins.insert(
            "ord".to_owned(),
            PyValue::native_fn("ord", |_, args, _| {
                let Some(PyValue::Str(s)) = args.first() else {
                    return Err(PyException::new("TypeError", "ord() expected a character"));
                };
                let mut chars = s.chars();
                let ch = chars
                    .next()
                    .ok_or_else(|| PyException::new("TypeError", "ord() expected a character"))?;
                if chars.next().is_some() {
                    return Err(PyException::new(
                        "TypeError",
                        "ord() expected a character of length 1",
                    ));
                }
                Ok(PyValue::Int(ch as i64))
            }),
        );

        self.builtins.insert(
            "pow".to_owned(),
            PyValue::native_fn("pow", |vm, args, _| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "pow() requires at least 2 arguments",
                    ));
                }
                let res = vm.eval_binop(args[0].clone(), BinOp::Pow, args[1].clone())?;
                if let Some(m) = args.get(2) {
                    vm.eval_binop(res, BinOp::Mod, m.clone())
                } else {
                    Ok(res)
                }
            }),
        );

        self.builtins.insert(
            "divmod".to_owned(),
            PyValue::native_fn("divmod", |vm, args, _| {
                if args.len() != 2 {
                    return Err(PyException::new("TypeError", "divmod() takes 2 arguments"));
                }
                let q = vm.eval_binop(args[0].clone(), BinOp::FloorDiv, args[1].clone())?;
                let r = vm.eval_binop(args[0].clone(), BinOp::Mod, args[1].clone())?;
                Ok(PyValue::Tuple(vec![q, r]))
            }),
        );

        self.builtins.insert(
            "format".to_owned(),
            PyValue::native_fn("format", |_, args, _| {
                let val = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "format() missing value"))?;
                let spec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                Ok(PyValue::Str(format_value_with_spec(val, &spec)?))
            }),
        );

        self.builtins.insert(
            "plot_bar".to_owned(),
            PyValue::native_fn("plot_bar", |vm, args, kwargs| {
                ml_algorithms::builtin_plot(vm, "bar", args, kwargs)
            }),
        );

        self.builtins.insert(
            "plot_line".to_owned(),
            PyValue::native_fn("plot_line", |vm, args, kwargs| {
                ml_algorithms::builtin_plot(vm, "line", args, kwargs)
            }),
        );

        self.builtins.insert(
            "object".to_owned(),
            PyValue::Class(PyClass::new("object", Vec::new())),
        );

        self.builtins.insert(
            "slice".to_owned(),
            PyValue::native_fn("slice", |_, args, _| {
                let (start, stop, step) = match args.len() {
                    1 => (PyValue::None, args[0].clone(), PyValue::None),
                    2 => (args[0].clone(), args[1].clone(), PyValue::None),
                    3 => (args[0].clone(), args[1].clone(), args[2].clone()),
                    _ => {
                        return Err(PyException::new(
                            "TypeError",
                            "slice() takes 1 to 3 arguments",
                        ));
                    }
                };
                let cls = PyClass::new("slice", Vec::new());
                let inst = PyInstance::instantiate(cls);
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("start".to_owned(), start);
                    b.attrs.insert("stop".to_owned(), stop);
                    b.attrs.insert("step".to_owned(), step);
                }
                Ok(inst)
            }),
        );

        self.builtins.insert(
            "__import__".to_owned(),
            PyValue::native_fn("__import__", |vm, args, kwargs| {
                let name = args
                    .first()
                    .or_else(|| kwargs.get("name"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "__import__() missing module name")
                    })?;
                let fromlist = args.get(3).or_else(|| kwargs.get("fromlist"));
                let has_fromlist = fromlist.is_some_and(|v| v.is_truthy());
                let full_mod = vm.import_module(&name)?;
                if !has_fromlist
                    && let Some(top) = name.split('.').next()
                    && top != name
                {
                    vm.import_module(top)
                } else {
                    Ok(full_mod)
                }
            }),
        );

        self.builtins.insert(
            "open".to_owned(),
            PyValue::native_fn("open", |vm, args, kwargs| {
                let path_val = args.first().or_else(|| kwargs.get("file")).ok_or_else(|| {
                    PyException::new("TypeError", "open() missing required 'file'")
                })?;
                let path = vm.py_str(path_val)?;
                let mode = args
                    .get(1)
                    .or_else(|| kwargs.get("mode"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "r".to_owned());
                vm.vfs_open(&path, &mode)
            }),
        );

        self.builtins.insert(
            "super".to_owned(),
            PyValue::native_fn("super", |vm, args, _| {
                let (cur_cls, self_inst) = if args.len() == 2 {
                    let PyValue::Class(c) = args[0].clone() else {
                        return Err(PyException::new(
                            "TypeError",
                            "super() first arg must be a class",
                        ));
                    };
                    (c, args[1].clone())
                } else if let Some((c, inst)) = vm.current_class_context.last().cloned() {
                    (c, inst)
                } else {
                    return Err(PyException::new(
                        "RuntimeError",
                        "super(): no active class context",
                    ));
                };
                // Build a lightweight proxy object delegating attributes to base classes
                let proxy_cls = PyClass::new("super", cur_cls.bases.clone());
                // Bind methods from base classes to `self_inst`
                let proxy_inst = PyInstance::instantiate(Rc::clone(&proxy_cls));
                if let PyValue::Instance(pi) = &proxy_inst {
                    for base in &cur_cls.bases {
                        for (k, v) in base.attrs.borrow().iter() {
                            let bound = match v {
                                PyValue::Function(_) | PyValue::NativeFn(_) => {
                                    PyValue::BoundMethod {
                                        self_val: Box::new(self_inst.clone()),
                                        func: Box::new(v.clone()),
                                    }
                                }
                                other => other.clone(),
                            };
                            pi.borrow_mut().attrs.insert(k.clone(), bound);
                        }
                    }
                }
                Ok(proxy_inst)
            }),
        );
    }

    // ==================== Built-in Type Methods ====================

    fn str_method(&self, self_val: PyValue, attr: &str) -> Result<PyValue, PyException> {
        let PyValue::Str(s) = self_val else {
            unreachable!()
        };
        let f: PyValue = match attr {
            "split" => PyValue::native_fn("str.split", move |_, args, _| {
                let sep = args.first().filter(|v| !matches!(v, PyValue::None));
                let maxsplit = args.get(1).and_then(|v| v.as_int());
                let parts: Vec<PyValue> = match sep {
                    None => match maxsplit {
                        Some(m) if m >= 0 => {
                            let mut res = Vec::new();
                            let mut rest = s.trim_start();
                            for _ in 0..m {
                                if let Some(idx) = rest.find(char::is_whitespace) {
                                    res.push(PyValue::Str(rest[..idx].to_owned()));
                                    rest = rest[idx..].trim_start();
                                } else {
                                    break;
                                }
                            }
                            if !rest.is_empty() {
                                res.push(PyValue::Str(rest.to_owned()));
                            }
                            res
                        }
                        _ => s
                            .split_whitespace()
                            .map(|p| PyValue::Str(p.to_owned()))
                            .collect(),
                    },
                    Some(PyValue::Str(sep_s)) => {
                        if sep_s.is_empty() {
                            return Err(PyException::new("ValueError", "empty separator"));
                        }
                        match maxsplit {
                            Some(m) if m >= 0 => s
                                .splitn((m + 1) as usize, sep_s.as_str())
                                .map(|p| PyValue::Str(p.to_owned()))
                                .collect(),
                            _ => s
                                .split(sep_s.as_str())
                                .map(|p| PyValue::Str(p.to_owned()))
                                .collect(),
                        }
                    }
                    _ => return Err(PyException::new("TypeError", "sep must be str or None")),
                };
                Ok(PyValue::list(parts))
            }),
            "rsplit" => PyValue::native_fn("str.rsplit", move |_, args, _| {
                let sep = args.first().filter(|v| !matches!(v, PyValue::None));
                let maxsplit = args.get(1).and_then(|v| v.as_int());
                let mut parts: Vec<PyValue> = match sep {
                    None => s
                        .split_whitespace()
                        .map(|p| PyValue::Str(p.to_owned()))
                        .collect(),
                    Some(PyValue::Str(sep_s)) => match maxsplit {
                        Some(m) if m >= 0 => {
                            let mut p: Vec<PyValue> = s
                                .rsplitn((m + 1) as usize, sep_s.as_str())
                                .map(|x| PyValue::Str(x.to_owned()))
                                .collect();
                            p.reverse();
                            p
                        }
                        _ => s
                            .split(sep_s.as_str())
                            .map(|x| PyValue::Str(x.to_owned()))
                            .collect(),
                    },
                    _ => return Err(PyException::new("TypeError", "sep must be str or None")),
                };
                if sep.is_none()
                    && let Some(m) = maxsplit
                    && m >= 0
                    && parts.len() > (m as usize) + 1
                {
                    let keep_tail = m as usize;
                    let head_len = parts.len() - keep_tail;
                    let head: Vec<String> =
                        parts[..head_len].iter().map(|v| v.to_str_basic()).collect();
                    let tail = parts[head_len..].to_vec();
                    parts = vec![PyValue::Str(head.join(" "))];
                    parts.extend(tail);
                }
                Ok(PyValue::list(parts))
            }),
            "splitlines" => PyValue::native_fn("str.splitlines", move |_, _, _| {
                Ok(PyValue::list(
                    s.lines().map(|l| PyValue::Str(l.to_owned())).collect(),
                ))
            }),
            "join" => PyValue::native_fn("str.join", move |vm, args, _| {
                let iter_arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "join() takes 1 argument"))?;
                let items = vm.to_iterable_vec(iter_arg)?;
                let mut strs = Vec::with_capacity(items.len());
                for item in items {
                    if let PyValue::Str(st) = item {
                        strs.push(st);
                    } else {
                        return Err(PyException::new(
                            "TypeError",
                            format!(
                                "sequence item: expected str instance, {} found",
                                item.type_name()
                            ),
                        ));
                    }
                }
                Ok(PyValue::Str(strs.join(&s)))
            }),
            "strip" => PyValue::native_fn("str.strip", move |_, args, _| {
                let res = match args.first() {
                    Some(PyValue::Str(chars)) => {
                        let cs: Vec<char> = chars.chars().collect();
                        s.trim_matches(|c| cs.contains(&c)).to_owned()
                    }
                    _ => s.trim().to_owned(),
                };
                Ok(PyValue::Str(res))
            }),
            "lstrip" => PyValue::native_fn("str.lstrip", move |_, args, _| {
                let res = match args.first() {
                    Some(PyValue::Str(chars)) => {
                        let cs: Vec<char> = chars.chars().collect();
                        s.trim_start_matches(|c| cs.contains(&c)).to_owned()
                    }
                    _ => s.trim_start().to_owned(),
                };
                Ok(PyValue::Str(res))
            }),
            "rstrip" => PyValue::native_fn("str.rstrip", move |_, args, _| {
                let res = match args.first() {
                    Some(PyValue::Str(chars)) => {
                        let cs: Vec<char> = chars.chars().collect();
                        s.trim_end_matches(|c| cs.contains(&c)).to_owned()
                    }
                    _ => s.trim_end().to_owned(),
                };
                Ok(PyValue::Str(res))
            }),
            "lower" => PyValue::native_fn("str.lower", move |_, _, _| {
                Ok(PyValue::Str(s.to_lowercase()))
            }),
            "upper" => PyValue::native_fn("str.upper", move |_, _, _| {
                Ok(PyValue::Str(s.to_uppercase()))
            }),
            "capitalize" => PyValue::native_fn("str.capitalize", move |_, _, _| {
                let mut chars = s.chars();
                let res = match chars.next() {
                    None => String::new(),
                    Some(first) => {
                        format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase())
                    }
                };
                Ok(PyValue::Str(res))
            }),
            "title" => PyValue::native_fn("str.title", move |_, _, _| {
                let mut out = String::new();
                let mut cap_next = true;
                for c in s.chars() {
                    if c.is_alphabetic() {
                        if cap_next {
                            out.extend(c.to_uppercase());
                            cap_next = false;
                        } else {
                            out.extend(c.to_lowercase());
                        }
                    } else {
                        out.push(c);
                        cap_next = true;
                    }
                }
                Ok(PyValue::Str(out))
            }),
            "replace" => PyValue::native_fn("str.replace", move |_, args, _| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "replace() requires at least 2 arguments",
                    ));
                }
                let (PyValue::Str(old), PyValue::Str(new)) = (&args[0], &args[1]) else {
                    return Err(PyException::new(
                        "TypeError",
                        "replace() arguments must be str",
                    ));
                };
                let res = if let Some(count) = args.get(2).and_then(|v| v.as_int()) {
                    if count < 0 {
                        s.replace(old.as_str(), new.as_str())
                    } else {
                        s.replacen(old.as_str(), new.as_str(), count as usize)
                    }
                } else {
                    s.replace(old.as_str(), new.as_str())
                };
                Ok(PyValue::Str(res))
            }),
            "startswith" => PyValue::native_fn("str.startswith", move |_, args, _| {
                let Some(arg) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "startswith() takes 1 argument",
                    ));
                };
                let ok = match arg {
                    PyValue::Str(p) => s.starts_with(p.as_str()),
                    PyValue::Tuple(ps) => ps
                        .iter()
                        .any(|p| matches!(p, PyValue::Str(st) if s.starts_with(st.as_str()))),
                    _ => {
                        return Err(PyException::new(
                            "TypeError",
                            "startswith() expects str or tuple of str",
                        ));
                    }
                };
                Ok(PyValue::Bool(ok))
            }),
            "endswith" => PyValue::native_fn("str.endswith", move |_, args, _| {
                let Some(arg) = args.first() else {
                    return Err(PyException::new("TypeError", "endswith() takes 1 argument"));
                };
                let ok = match arg {
                    PyValue::Str(p) => s.ends_with(p.as_str()),
                    PyValue::Tuple(ps) => ps
                        .iter()
                        .any(|p| matches!(p, PyValue::Str(st) if s.ends_with(st.as_str()))),
                    _ => {
                        return Err(PyException::new(
                            "TypeError",
                            "endswith() expects str or tuple of str",
                        ));
                    }
                };
                Ok(PyValue::Bool(ok))
            }),
            "find" => PyValue::native_fn("str.find", move |_, args, _| {
                let Some(PyValue::Str(sub)) = args.first() else {
                    return Err(PyException::new("TypeError", "find() expects str"));
                };
                let start = args.get(1).and_then(|v| v.as_int()).unwrap_or(0).max(0) as usize;
                let chars: Vec<char> = s.chars().collect();
                if start > chars.len() {
                    return Ok(PyValue::Int(-1));
                }
                let slice: String = chars[start..].iter().collect();
                match slice.find(sub.as_str()) {
                    Some(byte_pos) => {
                        let char_pos = slice[..byte_pos].chars().count();
                        Ok(PyValue::Int((start + char_pos) as i64))
                    }
                    None => Ok(PyValue::Int(-1)),
                }
            }),
            "rfind" => PyValue::native_fn("str.rfind", move |_, args, _| {
                let Some(PyValue::Str(sub)) = args.first() else {
                    return Err(PyException::new("TypeError", "rfind() expects str"));
                };
                match s.rfind(sub.as_str()) {
                    Some(byte_pos) => Ok(PyValue::Int(s[..byte_pos].chars().count() as i64)),
                    None => Ok(PyValue::Int(-1)),
                }
            }),
            "index" => PyValue::native_fn("str.index", move |_, args, _| {
                let Some(PyValue::Str(sub)) = args.first() else {
                    return Err(PyException::new("TypeError", "index() expects str"));
                };
                match s.find(sub.as_str()) {
                    Some(byte_pos) => Ok(PyValue::Int(s[..byte_pos].chars().count() as i64)),
                    None => Err(PyException::new("ValueError", "substring not found")),
                }
            }),
            "count" => PyValue::native_fn("str.count", move |_, args, _| {
                let Some(PyValue::Str(sub)) = args.first() else {
                    return Err(PyException::new("TypeError", "count() expects str"));
                };
                Ok(PyValue::Int(s.matches(sub.as_str()).count() as i64))
            }),
            "format" => PyValue::native_fn("str.format", move |_, args, kwargs| {
                Ok(PyValue::Str(str_format(&s, &args, &kwargs)?))
            }),
            "isdigit" => PyValue::native_fn("str.isdigit", move |_, _, _| {
                Ok(PyValue::Bool(
                    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()),
                ))
            }),
            "isalpha" => PyValue::native_fn("str.isalpha", move |_, _, _| {
                Ok(PyValue::Bool(
                    !s.is_empty() && s.chars().all(|c| c.is_alphabetic()),
                ))
            }),
            "isalnum" => PyValue::native_fn("str.isalnum", move |_, _, _| {
                Ok(PyValue::Bool(
                    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric()),
                ))
            }),
            "isspace" => PyValue::native_fn("str.isspace", move |_, _, _| {
                Ok(PyValue::Bool(
                    !s.is_empty() && s.chars().all(|c| c.is_whitespace()),
                ))
            }),
            "zfill" => PyValue::native_fn("str.zfill", move |_, args, _| {
                let w = args.first().and_then(|v| v.as_int()).unwrap_or(0).max(0) as usize;
                if s.len() >= w {
                    Ok(PyValue::Str(s.clone()))
                } else {
                    let pad = "0".repeat(w - s.len());
                    Ok(PyValue::Str(format!("{pad}{s}")))
                }
            }),
            "encode" => {
                PyValue::native_fn("str.encode", move |_, _, _| Ok(PyValue::Str(s.clone())))
            }
            "decode" => {
                PyValue::native_fn("str.decode", move |_, _, _| Ok(PyValue::Str(s.clone())))
            }
            _ => {
                return Err(PyException::new(
                    "AttributeError",
                    format!("'str' object has no attribute '{attr}'"),
                ));
            }
        };
        Ok(f)
    }

    fn list_method(&self, self_val: PyValue, attr: &str) -> Result<PyValue, PyException> {
        let PyValue::List(lst) = self_val else {
            unreachable!()
        };
        let f = match attr {
            "append" => PyValue::native_fn("list.append", move |_, args, _| {
                let item = args
                    .into_iter()
                    .next()
                    .ok_or_else(|| PyException::new("TypeError", "append() takes 1 argument"))?;
                lst.borrow_mut().push(item);
                Ok(PyValue::None)
            }),
            "extend" => PyValue::native_fn("list.extend", move |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "extend() takes 1 argument"))?;
                let items = vm.to_iterable_vec(arg)?;
                lst.borrow_mut().extend(items);
                Ok(PyValue::None)
            }),
            "insert" => PyValue::native_fn("list.insert", move |_, args, _| {
                if args.len() != 2 {
                    return Err(PyException::new("TypeError", "insert() takes 2 arguments"));
                }
                let mut idx = require_int(&args[0], "insert")?;
                let mut items = lst.borrow_mut();
                let len = items.len() as i64;
                if idx < 0 {
                    idx = (len + idx).max(0);
                }
                let pos = (idx as usize).min(items.len());
                items.insert(pos, args[1].clone());
                Ok(PyValue::None)
            }),
            "pop" => PyValue::native_fn("list.pop", move |_, args, _| {
                let mut items = lst.borrow_mut();
                if items.is_empty() {
                    return Err(PyException::new("IndexError", "pop from empty list"));
                }
                if let Some(i) = args.first() {
                    let pos = normalize_index(require_int(i, "pop")?, items.len())?;
                    Ok(items.remove(pos))
                } else {
                    Ok(items.pop().expect("non-empty"))
                }
            }),
            "remove" => PyValue::native_fn("list.remove", move |_, args, _| {
                let target = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "remove() takes 1 argument"))?;
                let mut items = lst.borrow_mut();
                if let Some(pos) = items.iter().position(|x| x.py_eq(target)) {
                    items.remove(pos);
                    Ok(PyValue::None)
                } else {
                    Err(PyException::new(
                        "ValueError",
                        "list.remove(x): x not in list",
                    ))
                }
            }),
            "clear" => PyValue::native_fn("list.clear", move |_, _, _| {
                lst.borrow_mut().clear();
                Ok(PyValue::None)
            }),
            "index" => PyValue::native_fn("list.index", move |_, args, _| {
                let target = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "index() takes 1 argument"))?;
                if let Some(pos) = lst.borrow().iter().position(|x| x.py_eq(target)) {
                    Ok(PyValue::Int(pos as i64))
                } else {
                    Err(PyException::new("ValueError", "x is not in list"))
                }
            }),
            "count" => PyValue::native_fn("list.count", move |_, args, _| {
                let target = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "count() takes 1 argument"))?;
                let c = lst.borrow().iter().filter(|x| x.py_eq(target)).count();
                Ok(PyValue::Int(c as i64))
            }),
            "reverse" => PyValue::native_fn("list.reverse", move |_, _, _| {
                lst.borrow_mut().reverse();
                Ok(PyValue::None)
            }),
            "copy" => PyValue::native_fn("list.copy", move |_, _, _| {
                Ok(PyValue::list(lst.borrow().clone()))
            }),
            "sort" => PyValue::native_fn("list.sort", move |vm, _, kwargs| {
                let key_fn = kwargs
                    .get("key")
                    .cloned()
                    .filter(|v| !matches!(v, PyValue::None));
                let reverse = kwargs.get("reverse").is_some_and(|v| v.is_truthy());
                let items = lst.borrow().clone();
                let sorted = sort_py_values(vm, items, key_fn, reverse)?;
                *lst.borrow_mut() = sorted;
                Ok(PyValue::None)
            }),
            _ => {
                return Err(PyException::new(
                    "AttributeError",
                    format!("'list' object has no attribute '{attr}'"),
                ));
            }
        };
        Ok(f)
    }

    fn dict_method(&self, self_val: PyValue, attr: &str) -> Result<PyValue, PyException> {
        let PyValue::Dict(d) = self_val else {
            unreachable!()
        };
        let f = match attr {
            "keys" => PyValue::native_fn("dict.keys", move |_, _, _| {
                Ok(PyValue::list(
                    d.borrow().iter().map(|(k, _)| k.clone()).collect(),
                ))
            }),
            "values" => PyValue::native_fn("dict.values", move |_, _, _| {
                Ok(PyValue::list(
                    d.borrow().iter().map(|(_, v)| v.clone()).collect(),
                ))
            }),
            "items" => PyValue::native_fn("dict.items", move |_, _, _| {
                Ok(PyValue::list(
                    d.borrow()
                        .iter()
                        .map(|(k, v)| PyValue::Tuple(vec![k.clone(), v.clone()]))
                        .collect(),
                ))
            }),
            "get" => PyValue::native_fn("dict.get", move |_, args, _| {
                let key = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "get() takes 1 or 2 arguments"))?;
                let default = args.get(1).cloned().unwrap_or(PyValue::None);
                Ok(dict_get(&d.borrow(), key).unwrap_or(default))
            }),
            "pop" => PyValue::native_fn("dict.pop", move |_, args, _| {
                let key = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "pop() takes 1 or 2 arguments"))?;
                if let Some(v) = dict_remove(&mut d.borrow_mut(), key) {
                    Ok(v)
                } else if let Some(default) = args.get(1) {
                    Ok(default.clone())
                } else {
                    Err(PyException::new("KeyError", key.to_repr_basic()))
                }
            }),
            "setdefault" => PyValue::native_fn("dict.setdefault", move |_, args, _| {
                let key = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "setdefault() requires key"))?;
                let default = args.get(1).cloned().unwrap_or(PyValue::None);
                let mut entries = d.borrow_mut();
                if let Some(v) = dict_get(&entries, key) {
                    Ok(v)
                } else {
                    dict_set(&mut entries, key.clone(), default.clone());
                    Ok(default)
                }
            }),
            "update" => PyValue::native_fn("dict.update", move |vm, args, kwargs| {
                if let Some(first) = args.first() {
                    match first {
                        PyValue::Dict(other) => {
                            let pairs = other.borrow().clone();
                            let mut entries = d.borrow_mut();
                            for (k, v) in pairs {
                                dict_set(&mut entries, k, v);
                            }
                        }
                        other => {
                            for item in vm.to_iterable_vec(other)? {
                                let pair = vm.to_iterable_vec(&item)?;
                                if pair.len() != 2 {
                                    return Err(PyException::new(
                                        "ValueError",
                                        "dict.update() sequence element must have length 2",
                                    ));
                                }
                                dict_set(&mut d.borrow_mut(), pair[0].clone(), pair[1].clone());
                            }
                        }
                    }
                }
                let mut entries = d.borrow_mut();
                for (k, v) in kwargs {
                    dict_set(&mut entries, PyValue::Str(k), v);
                }
                Ok(PyValue::None)
            }),
            "clear" => PyValue::native_fn("dict.clear", move |_, _, _| {
                d.borrow_mut().clear();
                Ok(PyValue::None)
            }),
            "copy" => PyValue::native_fn("dict.copy", move |_, _, _| {
                Ok(PyValue::dict(d.borrow().clone()))
            }),
            _ => {
                return Err(PyException::new(
                    "AttributeError",
                    format!("'dict' object has no attribute '{attr}'"),
                ));
            }
        };
        Ok(f)
    }

    fn set_method(&self, self_val: PyValue, attr: &str) -> Result<PyValue, PyException> {
        let PyValue::Set(s) = self_val else {
            unreachable!()
        };
        let f = match attr {
            "add" => PyValue::native_fn("set.add", move |_, args, _| {
                let v = args
                    .into_iter()
                    .next()
                    .ok_or_else(|| PyException::new("TypeError", "add() takes 1 argument"))?;
                set_insert(&mut s.borrow_mut(), v);
                Ok(PyValue::None)
            }),
            "remove" => PyValue::native_fn("set.remove", move |_, args, _| {
                let v = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "remove() takes 1 argument"))?;
                let mut items = s.borrow_mut();
                if let Some(pos) = items.iter().position(|x| x.py_eq(v)) {
                    items.remove(pos);
                    Ok(PyValue::None)
                } else {
                    Err(PyException::new("KeyError", v.to_repr_basic()))
                }
            }),
            "discard" => PyValue::native_fn("set.discard", move |_, args, _| {
                if let Some(v) = args.first() {
                    let mut items = s.borrow_mut();
                    if let Some(pos) = items.iter().position(|x| x.py_eq(v)) {
                        items.remove(pos);
                    }
                }
                Ok(PyValue::None)
            }),
            "clear" => PyValue::native_fn("set.clear", move |_, _, _| {
                s.borrow_mut().clear();
                Ok(PyValue::None)
            }),
            "copy" => PyValue::native_fn("set.copy", move |_, _, _| {
                Ok(PyValue::set(s.borrow().clone()))
            }),
            "union" => PyValue::native_fn("set.union", move |vm, args, _| {
                let mut out = s.borrow().clone();
                for a in &args {
                    for x in vm.to_iterable_vec(a)? {
                        set_insert(&mut out, x);
                    }
                }
                Ok(PyValue::set(out))
            }),
            "intersection" => PyValue::native_fn("set.intersection", move |vm, args, _| {
                let mut out = s.borrow().clone();
                for a in &args {
                    let other = vm.to_iterable_vec(a)?;
                    out.retain(|x| other.iter().any(|y| x.py_eq(y)));
                }
                Ok(PyValue::set(out))
            }),
            "difference" => PyValue::native_fn("set.difference", move |vm, args, _| {
                let mut out = s.borrow().clone();
                for a in &args {
                    let other = vm.to_iterable_vec(a)?;
                    out.retain(|x| !other.iter().any(|y| x.py_eq(y)));
                }
                Ok(PyValue::set(out))
            }),
            "update" => PyValue::native_fn("set.update", move |vm, args, _| {
                for a in &args {
                    for x in vm.to_iterable_vec(a)? {
                        set_insert(&mut s.borrow_mut(), x);
                    }
                }
                Ok(PyValue::None)
            }),
            _ => {
                return Err(PyException::new(
                    "AttributeError",
                    format!("'set' object has no attribute '{attr}'"),
                ));
            }
        };
        Ok(f)
    }

    fn tuple_method(&self, self_val: PyValue, attr: &str) -> Result<PyValue, PyException> {
        let PyValue::Tuple(t) = self_val else {
            unreachable!()
        };
        let f = match attr {
            "count" => PyValue::native_fn("tuple.count", move |_, args, _| {
                let target = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "count() takes 1 argument"))?;
                Ok(PyValue::Int(
                    t.iter().filter(|x| x.py_eq(target)).count() as i64
                ))
            }),
            "index" => PyValue::native_fn("tuple.index", move |_, args, _| {
                let target = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "index() takes 1 argument"))?;
                t.iter()
                    .position(|x| x.py_eq(target))
                    .map(|p| PyValue::Int(p as i64))
                    .ok_or_else(|| PyException::new("ValueError", "tuple.index(x): x not in tuple"))
            }),
            _ => {
                return Err(PyException::new(
                    "AttributeError",
                    format!("'tuple' object has no attribute '{attr}'"),
                ));
            }
        };
        Ok(f)
    }
}

// ==================== Helpers ====================

#[inline(never)]
fn eval_unary(op: UnaryOp, v: PyValue) -> Result<PyValue, PyException> {
    match op {
        UnaryOp::Not => Ok(PyValue::Bool(!v.is_truthy())),
        UnaryOp::Neg => match v {
            PyValue::Int(i) => Ok(PyValue::Int(i.wrapping_neg())),
            PyValue::Float(f) => Ok(PyValue::Float(-f)),
            PyValue::Bool(b) => Ok(PyValue::Int(if b { -1 } else { 0 })),
            _ => Err(PyException::new(
                "TypeError",
                format!("bad operand type for unary -: '{}'", v.type_name()),
            )),
        },
        UnaryOp::Pos => match v {
            PyValue::Int(i) => Ok(PyValue::Int(i)),
            PyValue::Float(f) => Ok(PyValue::Float(f)),
            PyValue::Bool(b) => Ok(PyValue::Int(if b { 1 } else { 0 })),
            _ => Err(PyException::new(
                "TypeError",
                format!("bad operand type for unary +: '{}'", v.type_name()),
            )),
        },
        UnaryOp::BitNot => match v.as_int() {
            Some(i) => Ok(PyValue::Int(!i)),
            None => Err(PyException::new(
                "TypeError",
                format!("bad operand type for unary ~: '{}'", v.type_name()),
            )),
        },
    }
}

fn require_int(v: &PyValue, fn_name: &str) -> Result<i64, PyException> {
    v.as_int().ok_or_else(|| {
        PyException::new(
            "TypeError",
            format!("{fn_name}() expected int, got '{}'", v.type_name()),
        )
    })
}

fn normalize_index(idx: i64, len: usize) -> Result<usize, PyException> {
    let n = len as i64;
    let adjusted = if idx < 0 { n + idx } else { idx };
    if adjusted < 0 || adjusted >= n {
        Err(PyException::new(
            "IndexError",
            "sequence index out of range",
        ))
    } else {
        Ok(adjusted as usize)
    }
}

fn compute_slice_indices(
    len: usize,
    lower: Option<i64>,
    upper: Option<i64>,
    step: i64,
) -> Vec<usize> {
    let n = len as i64;
    let mut out = Vec::new();
    if step > 0 {
        let mut start = lower.unwrap_or(0);
        let mut stop = upper.unwrap_or(n);
        if start < 0 {
            start = (start + n).max(0);
        }
        if start > n {
            start = n;
        }
        if stop < 0 {
            stop = (stop + n).max(0);
        }
        if stop > n {
            stop = n;
        }
        let mut i = start;
        while i < stop {
            out.push(i as usize);
            i += step;
        }
    } else {
        let mut start = lower.unwrap_or(n - 1);
        let mut stop = upper.unwrap_or(-n - 1);
        if start < 0 {
            start += n;
        }
        if start >= n {
            start = n - 1;
        }
        if upper.is_some() && stop < 0 {
            stop += n;
        }
        let mut i = start;
        while i > stop && i >= 0 {
            if i < n {
                out.push(i as usize);
            }
            i += step;
        }
    }
    out
}

fn sort_py_values(
    vm: &mut Vm<'_>,
    items: Vec<PyValue>,
    key_fn: Option<PyValue>,
    reverse: bool,
) -> Result<Vec<PyValue>, PyException> {
    let mut keyed: Vec<(PyValue, PyValue)> = Vec::with_capacity(items.len());
    for item in items {
        let key = match &key_fn {
            Some(f) => vm.call_value(f.clone(), vec![item.clone()], BTreeMap::new())?,
            None => item.clone(),
        };
        keyed.push((key, item));
    }
    let mut err: Option<PyException> = None;
    keyed.sort_by(|(ka, _), (kb, _)| {
        if err.is_some() {
            return Ordering::Equal;
        }
        match ka.py_cmp(kb) {
            Ok(ord) => {
                if reverse {
                    ord.reverse()
                } else {
                    ord
                }
            }
            Err(e) => {
                err = Some(e);
                Ordering::Equal
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    Ok(keyed.into_iter().map(|(_, v)| v).collect())
}

fn min_max_builtin(
    vm: &mut Vm<'_>,
    args: Vec<PyValue>,
    kwargs: BTreeMap<String, PyValue>,
    is_max: bool,
) -> Result<PyValue, PyException> {
    let items = if args.len() == 1 {
        vm.to_iterable_vec(&args[0])?
    } else {
        args
    };
    if items.is_empty() {
        if let Some(def) = kwargs.get("default") {
            return Ok(def.clone());
        }
        return Err(PyException::new(
            "ValueError",
            if is_max {
                "max() arg is an empty sequence"
            } else {
                "min() arg is an empty sequence"
            },
        ));
    }
    let key_fn = kwargs
        .get("key")
        .cloned()
        .filter(|v| !matches!(v, PyValue::None));
    let mut best_item = items[0].clone();
    let mut best_key = match &key_fn {
        Some(f) => vm.call_value(f.clone(), vec![best_item.clone()], BTreeMap::new())?,
        None => best_item.clone(),
    };
    for item in items.into_iter().skip(1) {
        let key = match &key_fn {
            Some(f) => vm.call_value(f.clone(), vec![item.clone()], BTreeMap::new())?,
            None => item.clone(),
        };
        let ord = key.py_cmp(&best_key)?;
        if (is_max && ord == Ordering::Greater) || (!is_max && ord == Ordering::Less) {
            best_item = item;
            best_key = key;
        }
    }
    Ok(best_item)
}

fn check_isinstance(obj: &PyValue, ty: &PyValue) -> bool {
    match ty {
        PyValue::Tuple(tys) => tys.iter().any(|t| check_isinstance(obj, t)),
        PyValue::Class(cls) => match obj {
            PyValue::Instance(inst) => inst.borrow().class.is_subclass_of(&cls.name),
            _ => {
                obj.type_name() == cls.name
                    || (cls.name == "int" && matches!(obj, PyValue::Bool(_)))
            }
        },
        PyValue::NativeFn(nf) => match nf.name.as_str() {
            "int" => matches!(obj, PyValue::Int(_) | PyValue::Bool(_)),
            "float" => matches!(obj, PyValue::Float(_)),
            "str" => matches!(obj, PyValue::Str(_)),
            "bool" => matches!(obj, PyValue::Bool(_)),
            "list" => matches!(obj, PyValue::List(_)),
            "dict" => matches!(obj, PyValue::Dict(_)),
            "tuple" => matches!(obj, PyValue::Tuple(_)),
            "set" => matches!(obj, PyValue::Set(_)),
            _ => false,
        },
        _ => false,
    }
}

fn str_format(
    template: &str,
    args: &[PyValue],
    kwargs: &BTreeMap<String, PyValue>,
) -> Result<String, PyException> {
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    let mut auto_idx = 0usize;
    let mut out = String::new();
    while i < chars.len() {
        if chars[i] == '{' {
            if chars.get(i + 1) == Some(&'{') {
                out.push('{');
                i += 2;
                continue;
            }
            i += 1;
            let mut field = String::new();
            while i < chars.len() && chars[i] != '}' {
                field.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err(PyException::new(
                    "ValueError",
                    "Single '{' encountered in format string",
                ));
            }
            i += 1; // skip '}'
            let (name_part, spec_part) = match field.split_once(':') {
                Some((n, s)) => (n.trim(), Some(s)),
                None => (field.trim(), None),
            };
            let val = if name_part.is_empty() {
                let v = args.get(auto_idx).ok_or_else(|| {
                    PyException::new("IndexError", "Replacement index out of range")
                })?;
                auto_idx += 1;
                v
            } else if let Ok(pos) = name_part.parse::<usize>() {
                args.get(pos).ok_or_else(|| {
                    PyException::new("IndexError", "Replacement index out of range")
                })?
            } else {
                kwargs
                    .get(name_part)
                    .ok_or_else(|| PyException::new("KeyError", format!("'{name_part}'")))?
            };
            if let Some(spec) = spec_part {
                out.push_str(&format_value_with_spec(val, spec)?);
            } else {
                out.push_str(&val.to_str_basic());
            }
        } else if chars[i] == '}' {
            if chars.get(i + 1) == Some(&'}') {
                out.push('}');
                i += 2;
            } else {
                return Err(PyException::new(
                    "ValueError",
                    "Single '}' encountered in format string",
                ));
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn percent_format(template: &str, arg: &PyValue) -> String {
    let vals: Vec<PyValue> = match arg {
        PyValue::Tuple(t) => t.clone(),
        other => vec![other.clone()],
    };
    let mut out = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    let mut arg_i = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            if chars[i + 1] == '%' {
                out.push('%');
                i += 2;
                continue;
            }
            i += 1;
            let mut spec = String::new();
            while i < chars.len() && !chars[i].is_alphabetic() {
                spec.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                spec.push(chars[i]);
                i += 1;
            }
            if let Some(v) = vals.get(arg_i) {
                arg_i += 1;
                if let Ok(s) = format_value_with_spec(v, &spec) {
                    out.push_str(&s);
                } else {
                    out.push_str(&v.to_str_basic());
                }
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn default_vcap_services_json() -> String {
    serde_json::json!({
        "hana": [
            {
                "name": "sap-hana-cloud-sandbox",
                "label": "hana",
                "plan": "hdi-shared",
                "tags": ["hana", "database", "relational", "vector-engine"],
                "credentials": {
                    "host": "sandbox.hana.cloud.sap.internal",
                    "port": "443",
                    "user": "DBADMIN",
                    "password": "sandbox-demo-password",
                    "schema": "SAP_PLAYGROUND",
                    "encrypt": true
                }
            }
        ],
        "aicore": [
            {
                "name": "sap-ai-core-sandbox",
                "label": "aicore",
                "plan": "extended",
                "tags": ["aicore", "genai-hub", "ai"],
                "credentials": {
                    "serviceurls": {
                        "AI_API_URL": "https://api.ai.sandbox.sap.internal/v2"
                    },
                    "clientid": "sb-aicore-sandbox",
                    "clientsecret": "sandbox-demo-secret",
                    "url": "https://auth.sandbox.sap.internal/oauth/token",
                    "appname": "sap-ai-core-sandbox"
                }
            }
        ],
        "xsuaa": [
            {
                "name": "sap-xsuaa-sandbox",
                "label": "xsuaa",
                "plan": "application",
                "tags": ["xsuaa", "oauth2", "security"],
                "credentials": {
                    "xsappname": "sap-python-playground",
                    "clientid": "sb-python-sandbox",
                    "url": "https://auth.sandbox.sap.internal"
                }
            }
        ]
    })
    .to_string()
}

fn default_vcap_application_json(ctx: &RuntimeContext) -> String {
    serde_json::json!({
        "application_name": "sap-python-playground-app",
        "space_name": "dev",
        "organization_name": ctx.tenant.as_deref().unwrap_or("sap-business-ai-platform-sandbox"),
        "uris": ["sap-python-playground.cfapps.sandbox.sap.internal"],
        "port": 8080,
        "runtime": "Cloud Foundry runtime on SAP platform"
    })
    .to_string()
}

// ==================== Virtual Filesystem & GenericAlias ====================

pub(crate) fn normalize_vfs_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg);
        }
    }
    parts.join("/")
}

fn seeded_vfs_files() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert(
        ".aicore-config.json".to_owned(),
        serde_json::json!({
            "AICORE_AUTH_URL": "https://auth.ai.sandbox.sap.internal",
            "AICORE_CLIENT_ID": "sandbox-client-id",
            "AICORE_CLIENT_SECRET": "sandbox-client-secret",
            "AICORE_RESOURCE_GROUP": "default",
            "AICORE_BASE_URL": "https://api.ai.sandbox.sap.internal/v2"
        })
        .to_string(),
    );
    m.insert(
        ".user.ini".to_owned(),
        "[hana]\n\
         url = sandbox.hana.cloud.sap.internal\n\
         port = 443\n\
         user = DBADMIN\n\
         passwd = sandbox-password\n\
         schema = TITANIC\n\n\
         [aicore]\n\
         resource_group = default\n\
         base_url = https://api.ai.sandbox.sap.internal/v2\n"
            .to_owned(),
    );
    m.insert(
        "docs/sap_hana_cloud_vector_engine.txt".to_owned(),
        "SAP HANA Cloud Vector Engine stores high-dimensional embeddings in REAL_VECTOR columns \
         and evaluates COSINE_SIMILARITY and L2DISTANCE natively inside SQL database queries via hdbcli."
            .to_owned(),
    );
    m.insert(
        "docs/sap_genai_hub_orchestration.txt".to_owned(),
        "SAP Generative AI Hub Orchestration v2 on SAP AI Core unifies prompt templating, \
         SAP Data Privacy Integration PII masking, content safety filtering, and RAG grounding \
         for enterprise LLM workloads on SAP Business AI Platform."
            .to_owned(),
    );
    m.insert(
        "docs/sap_hana_ml_pal.txt".to_owned(),
        "SAP HANA Cloud Predictive Analysis Library (PAL) exposes hana_ml UnifiedClassification, \
         RandomDecisionTree, HybridGradientBoostingTree, Imputer, and UnifiedReport for governed \
         enterprise AI workflows on SAP Business AI Platform."
            .to_owned(),
    );
    m
}

struct VfsFileState {
    vfs: Rc<RefCell<BTreeMap<String, String>>>,
    key: String,
    readable: bool,
    writable: bool,
    pos: usize,
    closed: bool,
}

pub(crate) fn vfs_open_file(
    vfs: Rc<RefCell<BTreeMap<String, String>>>,
    path: &str,
    mode: &str,
) -> Result<PyValue, PyException> {
    let base_mode = mode.replace(['t', 'b', 'U'], "");
    let (readable, writable, truncate, append) = match base_mode.as_str() {
        "" | "r" => (true, false, false, false),
        "r+" => (true, true, false, false),
        "w" => (false, true, true, false),
        "w+" => (true, true, true, false),
        "a" => (false, true, false, true),
        "a+" => (true, true, false, true),
        "x" => (false, true, true, false),
        other => {
            return Err(PyException::new(
                "ValueError",
                format!("invalid mode: '{other}'"),
            ));
        }
    };

    let norm = normalize_vfs_path(path);
    let resolved_key = {
        let map = vfs.borrow();
        if map.contains_key(&norm) {
            Some(norm.clone())
        } else {
            let base = norm.rsplit('/').next().unwrap_or(&norm);
            if !base.is_empty() && map.contains_key(base) {
                Some(base.to_owned())
            } else {
                let suffix = format!("/{norm}");
                map.keys()
                    .find(|k| k.ends_with(&suffix))
                    .cloned()
                    .or_else(|| {
                        let base_suf = format!("/{base}");
                        map.keys().find(|k| k.ends_with(&base_suf)).cloned()
                    })
            }
        }
    };

    let key = if writable {
        let k = if truncate {
            norm.clone()
        } else {
            resolved_key.unwrap_or_else(|| norm.clone())
        };
        if truncate {
            vfs.borrow_mut().insert(k.clone(), String::new());
        } else {
            vfs.borrow_mut().entry(k.clone()).or_default();
        }
        k
    } else {
        resolved_key.ok_or_else(|| {
            PyException::new(
                "FileNotFoundError",
                format!("[Errno 2] No such file in virtual filesystem: '{path}'"),
            )
        })?
    };

    let initial_pos = if append {
        vfs.borrow()
            .get(&key)
            .map(|s| s.chars().count())
            .unwrap_or(0)
    } else {
        0
    };

    let cls = PyClass::new("TextIOWrapper", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "read".to_owned(),
            PyValue::native_fn("TextIOWrapper.read", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected file object"));
                };
                let size = args
                    .get(1)
                    .and_then(PyValue::as_int)
                    .filter(|&n| n >= 0)
                    .map(|n| n as usize);
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<VfsFileState>().unwrap();
                if st.closed {
                    return Err(PyException::new(
                        "ValueError",
                        "I/O operation on closed file.",
                    ));
                }
                if !st.readable {
                    return Err(PyException::new("OSError", "not readable"));
                }
                let content = st.vfs.borrow().get(&st.key).cloned().unwrap_or_default();
                let chars: Vec<char> = content.chars().collect();
                if st.pos >= chars.len() {
                    return Ok(PyValue::Str(String::new()));
                }
                let end = size
                    .map(|n| (st.pos + n).min(chars.len()))
                    .unwrap_or(chars.len());
                let slice: String = chars[st.pos..end].iter().collect();
                st.pos = end;
                Ok(PyValue::Str(slice))
            }),
        );

        attrs.insert(
            "readline".to_owned(),
            PyValue::native_fn("TextIOWrapper.readline", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected file object"));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<VfsFileState>().unwrap();
                if st.closed {
                    return Err(PyException::new(
                        "ValueError",
                        "I/O operation on closed file.",
                    ));
                }
                if !st.readable {
                    return Err(PyException::new("OSError", "not readable"));
                }
                let content = st.vfs.borrow().get(&st.key).cloned().unwrap_or_default();
                let chars: Vec<char> = content.chars().collect();
                if st.pos >= chars.len() {
                    return Ok(PyValue::Str(String::new()));
                }
                let mut end = st.pos;
                while end < chars.len() {
                    let ch = chars[end];
                    end += 1;
                    if ch == '\n' {
                        break;
                    }
                }
                let line: String = chars[st.pos..end].iter().collect();
                st.pos = end;
                Ok(PyValue::Str(line))
            }),
        );

        attrs.insert(
            "readlines".to_owned(),
            PyValue::native_fn("TextIOWrapper.readlines", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected file object"));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<VfsFileState>().unwrap();
                if st.closed {
                    return Err(PyException::new(
                        "ValueError",
                        "I/O operation on closed file.",
                    ));
                }
                if !st.readable {
                    return Err(PyException::new("OSError", "not readable"));
                }
                let content = st.vfs.borrow().get(&st.key).cloned().unwrap_or_default();
                let chars: Vec<char> = content.chars().collect();
                if st.pos >= chars.len() {
                    return Ok(PyValue::list(Vec::new()));
                }
                let rem: String = chars[st.pos..].iter().collect();
                st.pos = chars.len();
                let lines: Vec<PyValue> = rem
                    .split_inclusive('\n')
                    .map(|l| PyValue::Str(l.to_owned()))
                    .collect();
                Ok(PyValue::list(lines))
            }),
        );

        attrs.insert(
            "write".to_owned(),
            PyValue::native_fn("TextIOWrapper.write", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected file object"));
                };
                let text = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "write() requires string"))?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<VfsFileState>().unwrap();
                if st.closed {
                    return Err(PyException::new("ValueError", "I/O operation on closed file."));
                }
                if !st.writable {
                    return Err(PyException::new("OSError", "not writable"));
                }
                let written = text.chars().count();
                let mut map = st.vfs.borrow_mut();
                let cur = map.get(&st.key).cloned().unwrap_or_default();
                let new_content = format!("{cur}{text}");
                let mut total_bytes: usize = map
                    .iter()
                    .filter(|(k, _)| k.as_str() != st.key.as_str())
                    .map(|(k, v)| k.len() + v.len())
                    .sum();
                total_bytes = total_bytes.saturating_add(st.key.len() + new_content.len());
                if total_bytes > MAX_WORKSPACE_SOURCE_BYTES {
                    return Err(PyException::sandbox(format!(
                        "SANDBOX_LIMIT_SIZE: virtual filesystem has {total_bytes} bytes (max {MAX_WORKSPACE_SOURCE_BYTES})"
                    )));
                }
                st.pos = new_content.chars().count();
                map.insert(st.key.clone(), new_content);
                Ok(PyValue::Int(written as i64))
            }),
        );

        attrs.insert(
            "writelines".to_owned(),
            PyValue::native_fn("TextIOWrapper.writelines", |vm, args, _| {
                let Some(file_obj) = args.first().cloned() else {
                    return Err(PyException::new("TypeError", "expected file object"));
                };
                let lines_val = args.get(1).ok_or_else(|| {
                    PyException::new("TypeError", "writelines() requires iterable")
                })?;
                let write_fn = vm.get_attr(&file_obj, "write")?;
                for line in vm.to_iterable_vec(lines_val)? {
                    vm.call_value(write_fn.clone(), vec![line], BTreeMap::new())?;
                }
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "seek".to_owned(),
            PyValue::native_fn("TextIOWrapper.seek", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected file object"));
                };
                let pos = args.get(1).and_then(PyValue::as_int).unwrap_or(0).max(0) as usize;
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<VfsFileState>().unwrap();
                st.pos = pos;
                Ok(PyValue::Int(pos as i64))
            }),
        );

        attrs.insert(
            "flush".to_owned(),
            PyValue::native_fn("TextIOWrapper.flush", |_, _, _| Ok(PyValue::None)),
        );

        attrs.insert(
            "close".to_owned(),
            PyValue::native_fn("TextIOWrapper.close", |_, args, _| {
                if let Some(PyValue::Instance(inst)) = args.first() {
                    if let Some(drc) = inst.borrow().native_data.clone()
                        && let Some(st) = drc.borrow_mut().downcast_mut::<VfsFileState>()
                    {
                        st.closed = true;
                    }
                    inst.borrow_mut()
                        .attrs
                        .insert("closed".to_owned(), PyValue::Bool(true));
                }
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("TextIOWrapper.__iter__", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<VfsFileState>().unwrap();
                if st.closed {
                    return Err(PyException::new(
                        "ValueError",
                        "I/O operation on closed file.",
                    ));
                }
                let content = st.vfs.borrow().get(&st.key).cloned().unwrap_or_default();
                let chars: Vec<char> = content.chars().collect();
                if st.pos >= chars.len() {
                    return Ok(PyValue::list(Vec::new()));
                }
                let rem: String = chars[st.pos..].iter().collect();
                st.pos = chars.len();
                let lines: Vec<PyValue> = rem
                    .split_inclusive('\n')
                    .map(|l| PyValue::Str(l.to_owned()))
                    .collect();
                Ok(PyValue::list(lines))
            }),
        );

        attrs.insert(
            "__enter__".to_owned(),
            PyValue::native_fn("TextIOWrapper.__enter__", |_, args, _| {
                Ok(args.into_iter().next().unwrap_or(PyValue::None))
            }),
        );

        attrs.insert(
            "__exit__".to_owned(),
            PyValue::native_fn("TextIOWrapper.__exit__", |_, args, _| {
                if let Some(PyValue::Instance(inst)) = args.first() {
                    if let Some(drc) = inst.borrow().native_data.clone()
                        && let Some(st) = drc.borrow_mut().downcast_mut::<VfsFileState>()
                    {
                        st.closed = true;
                    }
                    inst.borrow_mut()
                        .attrs
                        .insert("closed".to_owned(), PyValue::Bool(true));
                }
                Ok(PyValue::Bool(false))
            }),
        );
    }

    let name_py = PyValue::Str(key.clone());
    let mode_py = PyValue::Str(mode.to_owned());
    let inst = PyInstance::with_native(
        cls,
        Rc::new(RefCell::new(VfsFileState {
            vfs,
            key,
            readable,
            writable,
            pos: initial_pos,
            closed: false,
        })),
    );
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("name".to_owned(), name_py);
        b.attrs.insert("mode".to_owned(), mode_py);
        b.attrs.insert("closed".to_owned(), PyValue::Bool(false));
    }
    Ok(inst)
}

pub(crate) fn make_generic_alias(origin: PyValue, arg: PyValue) -> PyValue {
    let args_tuple = match arg {
        PyValue::Tuple(t) => PyValue::Tuple(t),
        other => PyValue::Tuple(vec![other]),
    };
    let origin_label = match &origin {
        PyValue::Class(c) => c.name.clone(),
        PyValue::NativeFn(nf) => nf.name.clone(),
        PyValue::Str(s) => s.clone(),
        other => other.to_str_basic(),
    };
    let args_rendered = match &args_tuple {
        PyValue::Tuple(items) => items
            .iter()
            .map(|a| match a {
                PyValue::Class(c) => c.name.clone(),
                PyValue::NativeFn(nf) => nf.name.clone(),
                other => other.to_repr_basic(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    };
    let repr_str = format!("{origin_label}[{args_rendered}]");

    let cls = PyClass::new("GenericAlias", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("GenericAlias.__getitem__", |_, args, _| {
                let origin = args.first().cloned().unwrap_or(PyValue::None);
                let idx = args.get(1).cloned().unwrap_or(PyValue::None);
                Ok(make_generic_alias(origin, idx))
            }),
        );
        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("GenericAlias.__str__", move |_, _, _| {
                Ok(PyValue::Str(repr_str.clone()))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);
    }
    let inst = PyInstance::instantiate(cls);
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("__origin__".to_owned(), origin);
        b.attrs.insert("__args__".to_owned(), args_tuple);
    }
    inst
}
