//! Pure-Rust Python 3 standard library modules for the WASM sandbox.

use crate::ml_algorithms::{ChartSpecData, UnifiedReportData};
use crate::value::{PyClass, PyException, PyInstance, PyModule, PyValue, dict_get, dict_set};
use crate::vm::{Vm, make_generic_alias, normalize_vfs_path, vfs_open_file};
use regex::Regex;
use sap_playground_core::{ConsoleLevel, cosine_similarity, l2_distance};
use serde_json::Value as JsonValue;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

pub fn load_stdlib_module(vm: &Vm<'_>, name: &str) -> Option<PyValue> {
    match name {
        "json" => Some(build_json_module()),
        "math" => Some(build_math_module()),
        "re" => Some(build_re_module()),
        "datetime" => Some(build_datetime_module(&vm.ctx.date)),
        "csv" => Some(build_csv_module()),
        "os" => Some(build_os_module(
            Rc::clone(&vm.env_vars),
            Rc::clone(&vm.vfs_files),
        )),
        "os.path" => Some(build_os_path_module(Rc::clone(&vm.vfs_files))),
        "collections" => Some(build_collections_module()),
        "statistics" => Some(build_statistics_module()),
        "sys" => Some(build_sys_module()),
        "io" => Some(build_io_module()),
        "logging" => Some(build_logging_module()),
        "typing" => Some(build_typing_module()),
        "asyncio" => Some(build_asyncio_module()),
        "configparser" => Some(build_configparser_module()),
        "pathlib" => Some(build_pathlib_module(Rc::clone(&vm.vfs_files))),
        "warnings" => Some(build_warnings_module()),
        "importlib" => Some(build_importlib_module()),
        "base64" => Some(build_base64_module()),
        "yaml" => Some(build_yaml_module()),
        "IPython" => Some(build_ipython_root()),
        "IPython.display" => Some(build_ipython_display_module()),
        "scipy" => Some(build_scipy_root()),
        "scipy.spatial" => Some(build_scipy_spatial_pkg()),
        "scipy.spatial.distance" => Some(build_scipy_spatial_distance_module()),
        _ => None,
    }
}

// ==================== json ====================

fn build_json_module() -> PyValue {
    let m = PyModule::new("json");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "loads".to_owned(),
            PyValue::native_fn("json.loads", |_, args, _| {
                let Some(PyValue::Str(s)) = args.first() else {
                    return Err(PyException::new("TypeError", "json.loads() expects a str"));
                };
                let v: serde_json::Value = serde_json::from_str(s)
                    .map_err(|e| PyException::new("ValueError", format!("JSONDecodeError: {e}")))?;
                Ok(PyValue::from_json(&v))
            }),
        );
        attrs.attrs.insert(
            "dumps".to_owned(),
            PyValue::native_fn("json.dumps", |_, args, kwargs| {
                let obj = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "json.dumps() missing object"))?;
                let json_val = obj.to_json()?;
                let indent = kwargs.get("indent").and_then(|v| v.as_int());
                let out = match indent {
                    Some(n) if n > 0 => {
                        let indent_bytes = " ".repeat((n as usize).min(16)).into_bytes();
                        let formatter =
                            serde_json::ser::PrettyFormatter::with_indent(&indent_bytes);
                        let mut buf = Vec::new();
                        let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
                        serde::Serialize::serialize(&json_val, &mut ser).map_err(|e| {
                            PyException::new("ValueError", format!("JSON serialization error: {e}"))
                        })?;
                        String::from_utf8(buf).unwrap_or_default()
                    }
                    _ => serde_json::to_string(&json_val).map_err(|e| {
                        PyException::new("ValueError", format!("JSON serialization error: {e}"))
                    })?,
                };
                Ok(PyValue::Str(out))
            }),
        );
        attrs.attrs.insert(
            "load".to_owned(),
            PyValue::native_fn("json.load", |vm, args, _| {
                let fp = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "json.load() missing file"))?;
                let read_fn = vm.get_attr(fp, "read")?;
                let content = vm
                    .call_value(read_fn, Vec::new(), BTreeMap::new())?
                    .to_str_basic();
                let v: serde_json::Value = serde_json::from_str(&content)
                    .map_err(|e| PyException::new("ValueError", format!("JSONDecodeError: {e}")))?;
                Ok(PyValue::from_json(&v))
            }),
        );
        attrs.attrs.insert(
            "dump".to_owned(),
            PyValue::native_fn("json.dump", |vm, args, kwargs| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "json.dump() requires (obj, fp)",
                    ));
                }
                let json_val = args[0].to_json()?;
                let indent = kwargs.get("indent").and_then(|v| v.as_int());
                let out = match indent {
                    Some(n) if n > 0 => {
                        let indent_bytes = " ".repeat((n as usize).min(16)).into_bytes();
                        let formatter =
                            serde_json::ser::PrettyFormatter::with_indent(&indent_bytes);
                        let mut buf = Vec::new();
                        let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
                        serde::Serialize::serialize(&json_val, &mut ser).map_err(|e| {
                            PyException::new("ValueError", format!("JSON serialization error: {e}"))
                        })?;
                        String::from_utf8(buf).unwrap_or_default()
                    }
                    _ => serde_json::to_string(&json_val).map_err(|e| {
                        PyException::new("ValueError", format!("JSON serialization error: {e}"))
                    })?,
                };
                let write_fn = vm.get_attr(&args[1], "write")?;
                vm.call_value(write_fn, vec![PyValue::Str(out)], BTreeMap::new())?;
                Ok(PyValue::None)
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== math ====================

fn build_math_module() -> PyValue {
    let m = PyModule::new("math");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("pi".to_owned(), PyValue::Float(std::f64::consts::PI));
        attrs
            .attrs
            .insert("e".to_owned(), PyValue::Float(std::f64::consts::E));
        attrs
            .attrs
            .insert("inf".to_owned(), PyValue::Float(f64::INFINITY));
        attrs
            .attrs
            .insert("nan".to_owned(), PyValue::Float(f64::NAN));

        attrs.attrs.insert(
            "sqrt".to_owned(),
            PyValue::native_fn("math.sqrt", |_, args, _| {
                let x = req_float(&args, 0, "math.sqrt")?;
                if x < 0.0 {
                    return Err(PyException::new("ValueError", "math domain error"));
                }
                Ok(PyValue::Float(x.sqrt()))
            }),
        );
        attrs.attrs.insert(
            "pow".to_owned(),
            PyValue::native_fn("math.pow", |_, args, _| {
                let x = req_float(&args, 0, "math.pow")?;
                let y = req_float(&args, 1, "math.pow")?;
                Ok(PyValue::Float(x.powf(y)))
            }),
        );
        attrs.attrs.insert(
            "floor".to_owned(),
            PyValue::native_fn("math.floor", |_, args, _| {
                let x = req_float(&args, 0, "math.floor")?;
                Ok(PyValue::Int(x.floor() as i64))
            }),
        );
        attrs.attrs.insert(
            "ceil".to_owned(),
            PyValue::native_fn("math.ceil", |_, args, _| {
                let x = req_float(&args, 0, "math.ceil")?;
                Ok(PyValue::Int(x.ceil() as i64))
            }),
        );
        attrs.attrs.insert(
            "fabs".to_owned(),
            PyValue::native_fn("math.fabs", |_, args, _| {
                let x = req_float(&args, 0, "math.fabs")?;
                Ok(PyValue::Float(x.abs()))
            }),
        );
        attrs.attrs.insert(
            "log".to_owned(),
            PyValue::native_fn("math.log", |_, args, _| {
                let x = req_float(&args, 0, "math.log")?;
                if x <= 0.0 {
                    return Err(PyException::new("ValueError", "math domain error"));
                }
                if let Some(base_val) = args.get(1) {
                    let base = base_val.as_float().ok_or_else(|| {
                        PyException::new("TypeError", "math.log() base must be numeric")
                    })?;
                    Ok(PyValue::Float(x.log(base)))
                } else {
                    Ok(PyValue::Float(x.ln()))
                }
            }),
        );
        attrs.attrs.insert(
            "log10".to_owned(),
            PyValue::native_fn("math.log10", |_, args, _| {
                let x = req_float(&args, 0, "math.log10")?;
                Ok(PyValue::Float(x.log10()))
            }),
        );
        attrs.attrs.insert(
            "log2".to_owned(),
            PyValue::native_fn("math.log2", |_, args, _| {
                let x = req_float(&args, 0, "math.log2")?;
                Ok(PyValue::Float(x.log2()))
            }),
        );
        attrs.attrs.insert(
            "exp".to_owned(),
            PyValue::native_fn("math.exp", |_, args, _| {
                let x = req_float(&args, 0, "math.exp")?;
                Ok(PyValue::Float(x.exp()))
            }),
        );
        attrs.attrs.insert(
            "sin".to_owned(),
            PyValue::native_fn("math.sin", |_, args, _| {
                Ok(PyValue::Float(req_float(&args, 0, "math.sin")?.sin()))
            }),
        );
        attrs.attrs.insert(
            "cos".to_owned(),
            PyValue::native_fn("math.cos", |_, args, _| {
                Ok(PyValue::Float(req_float(&args, 0, "math.cos")?.cos()))
            }),
        );
        attrs.attrs.insert(
            "tan".to_owned(),
            PyValue::native_fn("math.tan", |_, args, _| {
                Ok(PyValue::Float(req_float(&args, 0, "math.tan")?.tan()))
            }),
        );
        attrs.attrs.insert(
            "isnan".to_owned(),
            PyValue::native_fn("math.isnan", |_, args, _| {
                Ok(PyValue::Bool(req_float(&args, 0, "math.isnan")?.is_nan()))
            }),
        );
        attrs.attrs.insert(
            "isinf".to_owned(),
            PyValue::native_fn("math.isinf", |_, args, _| {
                Ok(PyValue::Bool(
                    req_float(&args, 0, "math.isinf")?.is_infinite(),
                ))
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== re ====================

struct MatchData {
    groups: Vec<Option<String>>,
    start: usize,
    end: usize,
}

fn make_match_class() -> Rc<PyClass> {
    let cls = PyClass::new("Match", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "group".to_owned(),
            PyValue::native_fn("Match.group", |_, args, _| {
                let inst = match args.first() {
                    Some(PyValue::Instance(i)) => i,
                    _ => return Err(PyException::new("TypeError", "expected Match instance")),
                };
                let idx = args.get(1).and_then(|v| v.as_int()).unwrap_or(0) as usize;
                let data_rc = inst
                    .borrow()
                    .native_data
                    .clone()
                    .ok_or_else(|| PyException::new("RuntimeError", "Missing Match data"))?;
                let guard = data_rc.borrow();
                let data = guard
                    .downcast_ref::<MatchData>()
                    .ok_or_else(|| PyException::new("RuntimeError", "Invalid Match data"))?;
                let grp = data
                    .groups
                    .get(idx)
                    .ok_or_else(|| PyException::new("IndexError", "no such group"))?;
                Ok(match grp {
                    Some(s) => PyValue::Str(s.clone()),
                    None => PyValue::None,
                })
            }),
        );
        attrs.insert(
            "groups".to_owned(),
            PyValue::native_fn("Match.groups", |_, args, _| {
                let inst = match args.first() {
                    Some(PyValue::Instance(i)) => i,
                    _ => return Err(PyException::new("TypeError", "expected Match instance")),
                };
                let data_rc = inst
                    .borrow()
                    .native_data
                    .clone()
                    .ok_or_else(|| PyException::new("RuntimeError", "Missing Match data"))?;
                let guard = data_rc.borrow();
                let data = guard
                    .downcast_ref::<MatchData>()
                    .ok_or_else(|| PyException::new("RuntimeError", "Invalid Match data"))?;
                let rest: Vec<PyValue> = data
                    .groups
                    .iter()
                    .skip(1)
                    .map(|g| match g {
                        Some(s) => PyValue::Str(s.clone()),
                        None => PyValue::None,
                    })
                    .collect();
                Ok(PyValue::Tuple(rest))
            }),
        );
        attrs.insert(
            "start".to_owned(),
            PyValue::native_fn("Match.start", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Match instance"));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let guard = data_rc.borrow();
                let data = guard.downcast_ref::<MatchData>().unwrap();
                Ok(PyValue::Int(data.start as i64))
            }),
        );
        attrs.insert(
            "end".to_owned(),
            PyValue::native_fn("Match.end", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Match instance"));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let guard = data_rc.borrow();
                let data = guard.downcast_ref::<MatchData>().unwrap();
                Ok(PyValue::Int(data.end as i64))
            }),
        );
        attrs.insert(
            "span".to_owned(),
            PyValue::native_fn("Match.span", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Match instance"));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let guard = data_rc.borrow();
                let data = guard.downcast_ref::<MatchData>().unwrap();
                Ok(PyValue::Tuple(vec![
                    PyValue::Int(data.start as i64),
                    PyValue::Int(data.end as i64),
                ]))
            }),
        );
    }
    cls
}

fn compile_regex(pattern: &str) -> Result<Regex, PyException> {
    Regex::new(pattern).map_err(|e| PyException::new("ValueError", format!("re.error: {e}")))
}

fn caps_to_match(cls: Rc<PyClass>, text: &str, caps: regex::Captures<'_>) -> PyValue {
    let m0 = caps.get(0).expect("group 0 always exists");
    let start = text[..m0.start()].chars().count();
    let end = text[..m0.end()].chars().count();
    let mut groups = Vec::with_capacity(caps.len());
    for i in 0..caps.len() {
        groups.push(caps.get(i).map(|m| m.as_str().to_owned()));
    }
    PyInstance::with_native(cls, Rc::new(RefCell::new(MatchData { groups, start, end })))
}

fn build_re_module() -> PyValue {
    let match_cls = make_match_class();
    let m = PyModule::new("re");
    {
        let mut attrs = m.borrow_mut();

        let mc1 = Rc::clone(&match_cls);
        attrs.attrs.insert(
            "search".to_owned(),
            PyValue::native_fn("re.search", move |_, args, _| {
                let (pat, text) = req_two_strs(&args, "re.search")?;
                let re = compile_regex(&pat)?;
                match re.captures(&text) {
                    Some(caps) => Ok(caps_to_match(Rc::clone(&mc1), &text, caps)),
                    None => Ok(PyValue::None),
                }
            }),
        );

        let mc2 = Rc::clone(&match_cls);
        attrs.attrs.insert(
            "match".to_owned(),
            PyValue::native_fn("re.match", move |_, args, _| {
                let (pat, text) = req_two_strs(&args, "re.match")?;
                let anchored = format!("^(?:{pat})");
                let re = compile_regex(&anchored)?;
                match re.captures(&text) {
                    Some(caps) => Ok(caps_to_match(Rc::clone(&mc2), &text, caps)),
                    None => Ok(PyValue::None),
                }
            }),
        );

        attrs.attrs.insert(
            "findall".to_owned(),
            PyValue::native_fn("re.findall", |_, args, _| {
                let (pat, text) = req_two_strs(&args, "re.findall")?;
                let re = compile_regex(&pat)?;
                let mut out = Vec::new();
                let n_groups = re.captures_len();
                for caps in re.captures_iter(&text) {
                    if n_groups == 1 {
                        if let Some(m0) = caps.get(0) {
                            out.push(PyValue::Str(m0.as_str().to_owned()));
                        }
                    } else if n_groups == 2 {
                        let s = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                        out.push(PyValue::Str(s.to_owned()));
                    } else {
                        let mut tup = Vec::new();
                        for i in 1..n_groups {
                            let s = caps.get(i).map(|m| m.as_str()).unwrap_or("");
                            tup.push(PyValue::Str(s.to_owned()));
                        }
                        out.push(PyValue::Tuple(tup));
                    }
                }
                Ok(PyValue::list(out))
            }),
        );

        attrs.attrs.insert(
            "sub".to_owned(),
            PyValue::native_fn("re.sub", |_, args, _| {
                if args.len() < 3 {
                    return Err(PyException::new(
                        "TypeError",
                        "re.sub() requires 3 arguments",
                    ));
                }
                let (PyValue::Str(pat), PyValue::Str(repl), PyValue::Str(text)) =
                    (&args[0], &args[1], &args[2])
                else {
                    return Err(PyException::new(
                        "TypeError",
                        "re.sub() arguments must be str",
                    ));
                };
                let re = compile_regex(pat)?;
                Ok(PyValue::Str(
                    re.replace_all(text, repl.as_str()).into_owned(),
                ))
            }),
        );

        attrs.attrs.insert(
            "split".to_owned(),
            PyValue::native_fn("re.split", |_, args, _| {
                let (pat, text) = req_two_strs(&args, "re.split")?;
                let re = compile_regex(&pat)?;
                let parts: Vec<PyValue> = re
                    .split(&text)
                    .map(|p| PyValue::Str(p.to_owned()))
                    .collect();
                Ok(PyValue::list(parts))
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== datetime ====================

#[derive(Debug, Clone, Copy)]
struct DateTimeData {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    is_date_only: bool,
}

#[derive(Debug, Clone, Copy)]
struct TimeDeltaData {
    total_seconds: i64,
}

impl DateTimeData {
    fn from_seed_date(seed: &Option<String>, is_date_only: bool) -> Self {
        let s = seed.as_deref().unwrap_or("2027-01-01");
        let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
        let (y, m, d) = if digits.len() >= 8 {
            (
                digits[0..4].parse().unwrap_or(2027),
                digits[4..6].parse().unwrap_or(1),
                digits[6..8].parse().unwrap_or(1),
            )
        } else {
            (2027, 1, 1)
        };
        Self {
            year: y,
            month: m.clamp(1, 12),
            day: d.clamp(1, 28),
            hour: if is_date_only { 0 } else { 12 },
            minute: 0,
            second: 0,
            is_date_only,
        }
    }

    fn isoformat(&self) -> String {
        if self.is_date_only {
            format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
        } else {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                self.year, self.month, self.day, self.hour, self.minute, self.second
            )
        }
    }

    fn strftime(&self, fmt: &str) -> String {
        fmt.replace("%Y", &format!("{:04}", self.year))
            .replace("%m", &format!("{:02}", self.month))
            .replace("%d", &format!("{:02}", self.day))
            .replace("%H", &format!("{:02}", self.hour))
            .replace("%M", &format!("{:02}", self.minute))
            .replace("%S", &format!("{:02}", self.second))
    }

    fn to_epoch_seconds(self) -> i64 {
        let days = civil_to_days(self.year, self.month, self.day);
        days * 86_400 + (self.hour as i64) * 3600 + (self.minute as i64) * 60 + (self.second as i64)
    }

    fn from_epoch_seconds(secs: i64, is_date_only: bool) -> Self {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (year, month, day) = days_to_civil(days);
        let hour = (rem / 3600) as u32;
        let minute = ((rem % 3600) / 60) as u32;
        let second = (rem % 60) as u32;
        Self {
            year,
            month,
            day,
            hour: if is_date_only { 0 } else { hour },
            minute: if is_date_only { 0 } else { minute },
            second: if is_date_only { 0 } else { second },
            is_date_only,
        }
    }
}

/// Howard Hinnant's civil calendar algorithms (pure arithmetic, zero OS deps).
fn civil_to_days(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_to_civil(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

fn make_datetime_instance(cls: Rc<PyClass>, data: DateTimeData) -> PyValue {
    let inst = PyInstance::with_native(cls, Rc::new(RefCell::new(data)));
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs
            .insert("year".to_owned(), PyValue::Int(i64::from(data.year)));
        b.attrs
            .insert("month".to_owned(), PyValue::Int(i64::from(data.month)));
        b.attrs
            .insert("day".to_owned(), PyValue::Int(i64::from(data.day)));
        b.attrs
            .insert("hour".to_owned(), PyValue::Int(i64::from(data.hour)));
        b.attrs
            .insert("minute".to_owned(), PyValue::Int(i64::from(data.minute)));
        b.attrs
            .insert("second".to_owned(), PyValue::Int(i64::from(data.second)));
    }
    inst
}

fn build_datetime_module(seed_date: &Option<String>) -> PyValue {
    let td_cls = PyClass::new("timedelta", Vec::new());
    {
        let td_c = Rc::clone(&td_cls);
        let mut attrs = td_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("timedelta.__new__", move |_, args, kwargs| {
                let days = args
                    .get(1)
                    .or_else(|| kwargs.get("days"))
                    .and_then(|v| v.as_int())
                    .unwrap_or(0);
                let seconds = args
                    .get(2)
                    .or_else(|| kwargs.get("seconds"))
                    .and_then(|v| v.as_int())
                    .unwrap_or(0);
                let minutes = kwargs.get("minutes").and_then(|v| v.as_int()).unwrap_or(0);
                let hours = kwargs.get("hours").and_then(|v| v.as_int()).unwrap_or(0);
                let weeks = kwargs.get("weeks").and_then(|v| v.as_int()).unwrap_or(0);
                let total = ((weeks * 7 + days) * 86_400) + hours * 3600 + minutes * 60 + seconds;
                let inst = PyInstance::with_native(
                    Rc::clone(&td_c),
                    Rc::new(RefCell::new(TimeDeltaData {
                        total_seconds: total,
                    })),
                );
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("days".to_owned(), PyValue::Int(total.div_euclid(86_400)));
                    i.borrow_mut()
                        .attrs
                        .insert("seconds".to_owned(), PyValue::Int(total.rem_euclid(86_400)));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "total_seconds".to_owned(),
            PyValue::native_fn("timedelta.total_seconds", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected timedelta"));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let td = g.downcast_ref::<TimeDeltaData>().unwrap();
                Ok(PyValue::Float(td.total_seconds as f64))
            }),
        );
        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("timedelta.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("timedelta(0)".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let td = g.downcast_ref::<TimeDeltaData>().unwrap();
                let days = td.total_seconds.div_euclid(86_400);
                let rem = td.total_seconds.rem_euclid(86_400);
                let h = rem / 3600;
                let m = (rem % 3600) / 60;
                let s = rem % 60;
                let text = if days != 0 {
                    format!("{days} days, {h}:{m:02}:{s:02}")
                } else {
                    format!("{h}:{m:02}:{s:02}")
                };
                Ok(PyValue::Str(text))
            }),
        );
    }

    let dt_cls = PyClass::new("datetime", Vec::new());
    let date_cls = PyClass::new("date", Vec::new());

    for (cls, is_date_only) in [(Rc::clone(&dt_cls), false), (Rc::clone(&date_cls), true)] {
        let seed_clone = seed_date.clone();
        let cls_new = Rc::clone(&cls);
        let cls_now = Rc::clone(&cls);
        let cls_add = Rc::clone(&cls);
        let cls_sub = Rc::clone(&cls);
        let td_for_sub = Rc::clone(&td_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("datetime.__new__", move |_, args, _| {
                let year = args.get(1).and_then(|v| v.as_int()).unwrap_or(2027) as i32;
                let month = args.get(2).and_then(|v| v.as_int()).unwrap_or(1) as u32;
                let day = args.get(3).and_then(|v| v.as_int()).unwrap_or(1) as u32;
                let hour = args.get(4).and_then(|v| v.as_int()).unwrap_or(0) as u32;
                let minute = args.get(5).and_then(|v| v.as_int()).unwrap_or(0) as u32;
                let second = args.get(6).and_then(|v| v.as_int()).unwrap_or(0) as u32;
                let data = DateTimeData {
                    year,
                    month,
                    day,
                    hour,
                    minute,
                    second,
                    is_date_only,
                };
                Ok(make_datetime_instance(Rc::clone(&cls_new), data))
            }),
        );

        let seed_now = seed_clone.clone();
        let cls_utc = Rc::clone(&cls_now);
        let now_fn = PyValue::native_fn("datetime.now", move |_, _, _| {
            let data = DateTimeData::from_seed_date(&seed_now, is_date_only);
            Ok(make_datetime_instance(Rc::clone(&cls_now), data))
        });
        attrs.insert("now".to_owned(), now_fn.clone());
        attrs.insert("today".to_owned(), now_fn);
        attrs.insert(
            "utcnow".to_owned(),
            PyValue::native_fn("datetime.utcnow", move |_, _, _| {
                let data = DateTimeData::from_seed_date(&seed_clone, is_date_only);
                Ok(make_datetime_instance(Rc::clone(&cls_utc), data))
            }),
        );

        attrs.insert(
            "isoformat".to_owned(),
            PyValue::native_fn("datetime.isoformat", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected datetime"));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let dt = g.downcast_ref::<DateTimeData>().unwrap();
                Ok(PyValue::Str(dt.isoformat()))
            }),
        );

        attrs.insert(
            "strftime".to_owned(),
            PyValue::native_fn("datetime.strftime", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected datetime"));
                };
                let Some(PyValue::Str(fmt)) = args.get(1) else {
                    return Err(PyException::new(
                        "TypeError",
                        "strftime() expects format str",
                    ));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let dt = g.downcast_ref::<DateTimeData>().unwrap();
                Ok(PyValue::Str(dt.strftime(fmt)))
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("datetime.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("datetime".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let dt = g.downcast_ref::<DateTimeData>().unwrap();
                Ok(PyValue::Str(dt.isoformat().replace('T', " ")))
            }),
        );

        attrs.insert(
            "__add__".to_owned(),
            PyValue::native_fn("datetime.__add__", move |_, args, _| {
                let (Some(PyValue::Instance(a)), Some(PyValue::Instance(b))) =
                    (args.first(), args.get(1))
                else {
                    return Err(PyException::new(
                        "TypeError",
                        "unsupported operand for datetime +",
                    ));
                };
                let dt = *a
                    .borrow()
                    .native_data
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .downcast_ref::<DateTimeData>()
                    .unwrap();
                let td = *b
                    .borrow()
                    .native_data
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .downcast_ref::<TimeDeltaData>()
                    .ok_or_else(|| {
                        PyException::new("TypeError", "can only add timedelta to datetime")
                    })?;
                let next = DateTimeData::from_epoch_seconds(
                    dt.to_epoch_seconds() + td.total_seconds,
                    is_date_only,
                );
                Ok(make_datetime_instance(Rc::clone(&cls_add), next))
            }),
        );

        attrs.insert(
            "__sub__".to_owned(),
            PyValue::native_fn("datetime.__sub__", move |_, args, _| {
                let (Some(PyValue::Instance(a)), Some(PyValue::Instance(b))) =
                    (args.first(), args.get(1))
                else {
                    return Err(PyException::new(
                        "TypeError",
                        "unsupported operand for datetime -",
                    ));
                };
                let dt = *a
                    .borrow()
                    .native_data
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .downcast_ref::<DateTimeData>()
                    .unwrap();
                let b_ref = b.borrow();
                let b_data = b_ref.native_data.as_ref().unwrap().borrow();
                if let Some(td) = b_data.downcast_ref::<TimeDeltaData>() {
                    let next = DateTimeData::from_epoch_seconds(
                        dt.to_epoch_seconds() - td.total_seconds,
                        is_date_only,
                    );
                    Ok(make_datetime_instance(Rc::clone(&cls_sub), next))
                } else if let Some(other_dt) = b_data.downcast_ref::<DateTimeData>() {
                    let diff = dt.to_epoch_seconds() - other_dt.to_epoch_seconds();
                    let inst = PyInstance::with_native(
                        Rc::clone(&td_for_sub),
                        Rc::new(RefCell::new(TimeDeltaData {
                            total_seconds: diff,
                        })),
                    );
                    if let PyValue::Instance(i) = &inst {
                        i.borrow_mut()
                            .attrs
                            .insert("days".to_owned(), PyValue::Int(diff.div_euclid(86_400)));
                        i.borrow_mut()
                            .attrs
                            .insert("seconds".to_owned(), PyValue::Int(diff.rem_euclid(86_400)));
                    }
                    Ok(inst)
                } else {
                    Err(PyException::new(
                        "TypeError",
                        "unsupported operand for datetime -",
                    ))
                }
            }),
        );
    }

    let m = PyModule::new("datetime");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("datetime".to_owned(), PyValue::Class(dt_cls));
        attrs
            .attrs
            .insert("date".to_owned(), PyValue::Class(date_cls));
        attrs
            .attrs
            .insert("timedelta".to_owned(), PyValue::Class(td_cls));
    }
    PyValue::Module(m)
}

// ==================== csv ====================

fn parse_csv_line(line: &str, delimiter: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut in_quotes = false;
    while i < chars.len() {
        let c = chars[i];
        if in_quotes {
            if c == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    cur.push('"');
                    i += 2;
                } else {
                    in_quotes = false;
                    i += 1;
                }
            } else {
                cur.push(c);
                i += 1;
            }
        } else if c == '"' && cur.is_empty() {
            in_quotes = true;
            i += 1;
        } else if c == delimiter {
            fields.push(std::mem::take(&mut cur));
            i += 1;
        } else if c == '\r' || c == '\n' {
            i += 1;
        } else {
            cur.push(c);
            i += 1;
        }
    }
    fields.push(cur);
    fields
}

fn extract_csv_lines(vm: &mut Vm<'_>, val: &PyValue) -> Result<Vec<String>, PyException> {
    match val {
        PyValue::Str(s) => Ok(s.lines().map(|l| l.to_owned()).collect()),
        PyValue::Instance(inst) => {
            if let Some(PyValue::Str(s)) = inst.borrow().attrs.get("_buf") {
                return Ok(s.lines().map(|l| l.to_owned()).collect());
            }
            let items = vm.to_iterable_vec(val)?;
            Ok(items.into_iter().map(|v| v.to_str_basic()).collect())
        }
        other => {
            let items = vm.to_iterable_vec(other)?;
            Ok(items.into_iter().map(|v| v.to_str_basic()).collect())
        }
    }
}

fn build_csv_module() -> PyValue {
    let m = PyModule::new("csv");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "reader".to_owned(),
            PyValue::native_fn("csv.reader", |vm, args, kwargs| {
                let src = args.first().ok_or_else(|| {
                    PyException::new("TypeError", "csv.reader() missing iterable")
                })?;
                let delim = kwargs
                    .get("delimiter")
                    .and_then(|v| match v {
                        PyValue::Str(s) => s.chars().next(),
                        _ => None,
                    })
                    .unwrap_or(',');
                let lines = extract_csv_lines(vm, src)?;
                let mut rows = Vec::new();
                for line in lines {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let cols: Vec<PyValue> = parse_csv_line(&line, delim)
                        .into_iter()
                        .map(PyValue::Str)
                        .collect();
                    rows.push(PyValue::list(cols));
                }
                Ok(PyValue::list(rows))
            }),
        );

        attrs.attrs.insert(
            "DictReader".to_owned(),
            PyValue::native_fn("csv.DictReader", |vm, args, kwargs| {
                let src = args.first().ok_or_else(|| {
                    PyException::new("TypeError", "csv.DictReader() missing iterable")
                })?;
                let delim = kwargs
                    .get("delimiter")
                    .and_then(|v| match v {
                        PyValue::Str(s) => s.chars().next(),
                        _ => None,
                    })
                    .unwrap_or(',');
                let lines = extract_csv_lines(vm, src)?;
                let mut iter = lines.into_iter().filter(|l| !l.trim().is_empty());
                let headers: Vec<String> = if let Some(fnames) = kwargs.get("fieldnames") {
                    vm.to_iterable_vec(fnames)?
                        .into_iter()
                        .map(|v| v.to_str_basic())
                        .collect()
                } else if let Some(first_line) = iter.next() {
                    parse_csv_line(&first_line, delim)
                } else {
                    Vec::new()
                };
                let mut out = Vec::new();
                for line in iter {
                    let vals = parse_csv_line(&line, delim);
                    let mut entries = Vec::new();
                    for (idx, h) in headers.iter().enumerate() {
                        let v = vals.get(idx).cloned().unwrap_or_default();
                        entries.push((PyValue::Str(h.clone()), PyValue::Str(v)));
                    }
                    out.push(PyValue::dict(entries));
                }
                Ok(PyValue::list(out))
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== os & os.path ====================

fn build_os_path_module(vfs: Rc<RefCell<BTreeMap<String, String>>>) -> PyValue {
    let m = PyModule::new("os.path");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "join".to_owned(),
            PyValue::native_fn("os.path.join", |_, args, _| {
                let parts: Vec<String> = args
                    .iter()
                    .map(|a| a.to_str_basic().trim_end_matches('/').to_owned())
                    .filter(|p| !p.is_empty())
                    .collect();
                Ok(PyValue::Str(parts.join("/")))
            }),
        );
        attrs.attrs.insert(
            "basename".to_owned(),
            PyValue::native_fn("os.path.basename", |_, args, _| {
                let p = args.first().map(|v| v.to_str_basic()).unwrap_or_default();
                let base = p.rsplit('/').next().unwrap_or(&p);
                Ok(PyValue::Str(base.to_owned()))
            }),
        );
        attrs.attrs.insert(
            "dirname".to_owned(),
            PyValue::native_fn("os.path.dirname", |_, args, _| {
                let p = args.first().map(|v| v.to_str_basic()).unwrap_or_default();
                let dir = match p.rsplit_once('/') {
                    Some((d, _)) => d,
                    None => "",
                };
                Ok(PyValue::Str(dir.to_owned()))
            }),
        );
        let vfs_ex = Rc::clone(&vfs);
        attrs.attrs.insert(
            "exists".to_owned(),
            PyValue::native_fn("os.path.exists", move |vm, args, _| {
                let p = match args.first() {
                    Some(v) => vm.py_str(v)?,
                    None => String::new(),
                };
                Ok(PyValue::Bool(vfs_path_exists(&vfs_ex, &p)))
            }),
        );
        let vfs_file = Rc::clone(&vfs);
        attrs.attrs.insert(
            "isfile".to_owned(),
            PyValue::native_fn("os.path.isfile", move |vm, args, _| {
                let p = match args.first() {
                    Some(v) => vm.py_str(v)?,
                    None => String::new(),
                };
                Ok(PyValue::Bool(vfs_is_file(&vfs_file, &p)))
            }),
        );
        attrs.attrs.insert(
            "isdir".to_owned(),
            PyValue::native_fn("os.path.isdir", move |vm, args, _| {
                let p = match args.first() {
                    Some(v) => vm.py_str(v)?,
                    None => String::new(),
                };
                Ok(PyValue::Bool(vfs_is_dir(&vfs, &p)))
            }),
        );
        attrs.attrs.insert(
            "abspath".to_owned(),
            PyValue::native_fn("os.path.abspath", |vm, args, _| {
                let p = match args.first() {
                    Some(v) => vm.py_str(v)?,
                    None => String::new(),
                };
                let norm = normalize_vfs_path(&p);
                Ok(PyValue::Str(format!("/{norm}")))
            }),
        );
        attrs.attrs.insert(
            "splitext".to_owned(),
            PyValue::native_fn("os.path.splitext", |vm, args, _| {
                let p = match args.first() {
                    Some(v) => vm.py_str(v)?,
                    None => String::new(),
                };
                let (root, ext) = split_ext(&p);
                Ok(PyValue::Tuple(vec![PyValue::Str(root), PyValue::Str(ext)]))
            }),
        );
    }
    PyValue::Module(m)
}

fn build_os_module(
    env_vars: Rc<RefCell<Vec<(PyValue, PyValue)>>>,
    vfs: Rc<RefCell<BTreeMap<String, String>>>,
) -> PyValue {
    let m = PyModule::new("os");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("environ".to_owned(), PyValue::Dict(Rc::clone(&env_vars)));
        attrs
            .attrs
            .insert("path".to_owned(), build_os_path_module(Rc::clone(&vfs)));
        attrs.attrs.insert(
            "getenv".to_owned(),
            PyValue::native_fn("os.getenv", move |_, args, _| {
                let key = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "os.getenv() missing key"))?;
                let default = args.get(1).cloned().unwrap_or(PyValue::None);
                Ok(dict_get(&env_vars.borrow(), key).unwrap_or(default))
            }),
        );
        attrs.attrs.insert(
            "getcwd".to_owned(),
            PyValue::native_fn("os.getcwd", |_, _, _| {
                Ok(PyValue::Str("/workspace".to_owned()))
            }),
        );
        attrs.attrs.insert(
            "makedirs".to_owned(),
            PyValue::native_fn("os.makedirs", |_, _, _| Ok(PyValue::None)),
        );
        attrs.attrs.insert(
            "listdir".to_owned(),
            PyValue::native_fn("os.listdir", move |vm, args, _| {
                let dir = match args.first() {
                    Some(v) => normalize_vfs_path(&vm.py_str(v)?),
                    None => String::new(),
                };
                let prefix = if dir.is_empty() {
                    String::new()
                } else {
                    format!("{dir}/")
                };
                let mut entries: Vec<String> = Vec::new();
                for key in vfs.borrow().keys() {
                    if let Some(rest) = key.strip_prefix(&prefix) {
                        let first = rest.split('/').next().unwrap_or("");
                        if !first.is_empty() && !entries.iter().any(|e| e == first) {
                            entries.push(first.to_owned());
                        }
                    }
                }
                Ok(PyValue::list(
                    entries.into_iter().map(PyValue::Str).collect(),
                ))
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== collections ====================

fn build_collections_module() -> PyValue {
    let counter_cls = PyClass::new("Counter", Vec::new());
    {
        let cc = Rc::clone(&counter_cls);
        let mut attrs = counter_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("Counter.__new__", move |vm, args, _| {
                let counts: Rc<RefCell<Vec<(PyValue, PyValue)>>> =
                    Rc::new(RefCell::new(Vec::new()));
                if let Some(arg) = args.get(1) {
                    match arg {
                        PyValue::Dict(d) => {
                            *counts.borrow_mut() = d.borrow().clone();
                        }
                        other => {
                            for item in vm.to_iterable_vec(other)? {
                                let mut c = counts.borrow_mut();
                                let cur = dict_get(&c, &item).and_then(|v| v.as_int()).unwrap_or(0);
                                dict_set(&mut c, item, PyValue::Int(cur + 1));
                            }
                        }
                    }
                }
                let inst = PyInstance::instantiate(Rc::clone(&cc));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("_data".to_owned(), PyValue::Dict(counts));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("Counter.__getitem__", |_, args, _| {
                let (Some(PyValue::Instance(i)), Some(key)) = (args.first(), args.get(1)) else {
                    return Err(PyException::new("TypeError", "Counter.__getitem__"));
                };
                if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    Ok(dict_get(&d.borrow(), key).unwrap_or(PyValue::Int(0)))
                } else {
                    Ok(PyValue::Int(0))
                }
            }),
        );
        attrs.insert(
            "__setitem__".to_owned(),
            PyValue::native_fn("Counter.__setitem__", |_, args, _| {
                let (Some(PyValue::Instance(i)), Some(key), Some(val)) =
                    (args.first(), args.get(1), args.get(2))
                else {
                    return Err(PyException::new("TypeError", "Counter.__setitem__"));
                };
                if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    dict_set(&mut d.borrow_mut(), key.clone(), val.clone());
                }
                Ok(PyValue::None)
            }),
        );
        attrs.insert(
            "most_common".to_owned(),
            PyValue::native_fn("Counter.most_common", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Counter"));
                };
                let n = args
                    .get(1)
                    .and_then(|v| v.as_int())
                    .map(|x| x.max(0) as usize);
                let mut pairs = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow().clone()
                } else {
                    Vec::new()
                };
                pairs.sort_by(|(_, va), (_, vb)| {
                    vb.as_int().unwrap_or(0).cmp(&va.as_int().unwrap_or(0))
                });
                if let Some(limit) = n {
                    pairs.truncate(limit);
                }
                let out: Vec<PyValue> = pairs
                    .into_iter()
                    .map(|(k, v)| PyValue::Tuple(vec![k, v]))
                    .collect();
                Ok(PyValue::list(out))
            }),
        );
        attrs.insert(
            "items".to_owned(),
            PyValue::native_fn("Counter.items", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Counter"));
                };
                let out = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow()
                        .iter()
                        .map(|(k, v)| PyValue::Tuple(vec![k.clone(), v.clone()]))
                        .collect()
                } else {
                    Vec::new()
                };
                Ok(PyValue::list(out))
            }),
        );
        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("Counter.__len__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let len = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow().len()
                } else {
                    0
                };
                Ok(PyValue::Int(len as i64))
            }),
        );
        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("Counter.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("Counter()".to_owned()));
                };
                let inner = i
                    .borrow()
                    .attrs
                    .get("_data")
                    .map(|d| d.to_str_basic())
                    .unwrap_or_else(|| "{}".to_owned());
                Ok(PyValue::Str(format!("Counter({inner})")))
            }),
        );
    }

    let dd_cls = PyClass::new("defaultdict", Vec::new());
    {
        let dc = Rc::clone(&dd_cls);
        let mut attrs = dd_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("defaultdict.__new__", move |_, args, _| {
                let factory = args.get(1).cloned().unwrap_or(PyValue::None);
                let inst = PyInstance::instantiate(Rc::clone(&dc));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("default_factory".to_owned(), factory);
                    b.attrs
                        .insert("_data".to_owned(), PyValue::dict(Vec::new()));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("defaultdict.__getitem__", |vm, args, _| {
                let (Some(PyValue::Instance(i)), Some(key)) = (args.first(), args.get(1)) else {
                    return Err(PyException::new("TypeError", "defaultdict.__getitem__"));
                };
                let (data_val, factory) = {
                    let b = i.borrow();
                    (
                        b.attrs.get("_data").cloned(),
                        b.attrs
                            .get("default_factory")
                            .cloned()
                            .unwrap_or(PyValue::None),
                    )
                };
                let Some(PyValue::Dict(d)) = data_val else {
                    return Err(PyException::new("KeyError", key.to_repr_basic()));
                };
                if let Some(existing) = dict_get(&d.borrow(), key) {
                    return Ok(existing);
                }
                if matches!(factory, PyValue::None) {
                    return Err(PyException::new("KeyError", key.to_repr_basic()));
                }
                let created = vm.call_value(factory, Vec::new(), BTreeMap::new())?;
                dict_set(&mut d.borrow_mut(), key.clone(), created.clone());
                Ok(created)
            }),
        );
        attrs.insert(
            "__setitem__".to_owned(),
            PyValue::native_fn("defaultdict.__setitem__", |_, args, _| {
                let (Some(PyValue::Instance(i)), Some(key), Some(val)) =
                    (args.first(), args.get(1), args.get(2))
                else {
                    return Err(PyException::new("TypeError", "defaultdict.__setitem__"));
                };
                if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    dict_set(&mut d.borrow_mut(), key.clone(), val.clone());
                }
                Ok(PyValue::None)
            }),
        );
        attrs.insert(
            "items".to_owned(),
            PyValue::native_fn("defaultdict.items", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let out = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow()
                        .iter()
                        .map(|(k, v)| PyValue::Tuple(vec![k.clone(), v.clone()]))
                        .collect()
                } else {
                    Vec::new()
                };
                Ok(PyValue::list(out))
            }),
        );
        attrs.insert(
            "keys".to_owned(),
            PyValue::native_fn("defaultdict.keys", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let out = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow().iter().map(|(k, _)| k.clone()).collect()
                } else {
                    Vec::new()
                };
                Ok(PyValue::list(out))
            }),
        );
        attrs.insert(
            "values".to_owned(),
            PyValue::native_fn("defaultdict.values", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let out = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow().iter().map(|(_, v)| v.clone()).collect()
                } else {
                    Vec::new()
                };
                Ok(PyValue::list(out))
            }),
        );
        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("defaultdict.__iter__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let out = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow().iter().map(|(k, _)| k.clone()).collect()
                } else {
                    Vec::new()
                };
                Ok(PyValue::list(out))
            }),
        );
        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("defaultdict.__len__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let len = if let Some(PyValue::Dict(d)) = i.borrow().attrs.get("_data") {
                    d.borrow().len()
                } else {
                    0
                };
                Ok(PyValue::Int(len as i64))
            }),
        );
    }

    let m = PyModule::new("collections");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("Counter".to_owned(), PyValue::Class(counter_cls));
        attrs
            .attrs
            .insert("defaultdict".to_owned(), PyValue::Class(dd_cls));
    }
    PyValue::Module(m)
}

// ==================== statistics ====================

fn extract_floats(vm: &mut Vm<'_>, val: &PyValue, fn_name: &str) -> Result<Vec<f64>, PyException> {
    let items = vm.to_iterable_vec(val)?;
    if items.is_empty() {
        return Err(PyException::new(
            "ValueError",
            format!("{fn_name}() requires at least one data point"),
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let f = item.as_float().ok_or_else(|| {
            PyException::new("TypeError", format!("{fn_name}() requires numeric values"))
        })?;
        out.push(f);
    }
    Ok(out)
}

fn build_statistics_module() -> PyValue {
    let m = PyModule::new("statistics");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "mean".to_owned(),
            PyValue::native_fn("statistics.mean", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "mean() missing data"))?;
                let xs = extract_floats(vm, arg, "mean")?;
                let sum: f64 = xs.iter().sum();
                Ok(PyValue::Float(sum / xs.len() as f64))
            }),
        );
        attrs.attrs.insert(
            "median".to_owned(),
            PyValue::native_fn("statistics.median", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "median() missing data"))?;
                let mut xs = extract_floats(vm, arg, "median")?;
                xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mid = xs.len() / 2;
                let med = if xs.len() % 2 == 1 {
                    xs[mid]
                } else {
                    (xs[mid - 1] + xs[mid]) / 2.0
                };
                Ok(PyValue::Float(med))
            }),
        );
        attrs.attrs.insert(
            "stdev".to_owned(),
            PyValue::native_fn("statistics.stdev", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "stdev() missing data"))?;
                let xs = extract_floats(vm, arg, "stdev")?;
                if xs.len() < 2 {
                    return Err(PyException::new(
                        "ValueError",
                        "stdev() requires at least two data points",
                    ));
                }
                let mean = xs.iter().sum::<f64>() / xs.len() as f64;
                let var =
                    xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (xs.len() - 1) as f64;
                Ok(PyValue::Float(var.sqrt()))
            }),
        );
        attrs.attrs.insert(
            "pstdev".to_owned(),
            PyValue::native_fn("statistics.pstdev", |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "pstdev() missing data"))?;
                let xs = extract_floats(vm, arg, "pstdev")?;
                let mean = xs.iter().sum::<f64>() / xs.len() as f64;
                let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / xs.len() as f64;
                Ok(PyValue::Float(var.sqrt()))
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== sys, io, logging ====================

fn build_sys_module() -> PyValue {
    let m = PyModule::new("sys");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "version".to_owned(),
            PyValue::Str("3.12.0 (SAP Business AI Platform Python WASM Sandbox)".to_owned()),
        );
        attrs
            .attrs
            .insert("platform".to_owned(), PyValue::Str("wasm32".to_owned()));
        attrs.attrs.insert(
            "argv".to_owned(),
            PyValue::list(vec![PyValue::Str("main.py".to_owned())]),
        );
    }
    PyValue::Module(m)
}

fn build_io_module() -> PyValue {
    let sio_cls = PyClass::new("StringIO", Vec::new());
    {
        let sc = Rc::clone(&sio_cls);
        let mut attrs = sio_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("StringIO.__new__", move |_, args, _| {
                let init = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let inst = PyInstance::instantiate(Rc::clone(&sc));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("_buf".to_owned(), PyValue::Str(init));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "getvalue".to_owned(),
            PyValue::native_fn("StringIO.getvalue", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str(String::new()));
                };
                Ok(i.borrow()
                    .attrs
                    .get("_buf")
                    .cloned()
                    .unwrap_or_else(|| PyValue::Str(String::new())))
            }),
        );
        attrs.insert(
            "write".to_owned(),
            PyValue::native_fn("StringIO.write", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let text = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let len = text.chars().count() as i64;
                let mut b = i.borrow_mut();
                let cur = b
                    .attrs
                    .get("_buf")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_default();
                b.attrs
                    .insert("_buf".to_owned(), PyValue::Str(format!("{cur}{text}")));
                Ok(PyValue::Int(len))
            }),
        );
        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("StringIO.__iter__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let s = i
                    .borrow()
                    .attrs
                    .get("_buf")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_default();
                Ok(PyValue::list(
                    s.lines().map(|l| PyValue::Str(l.to_owned())).collect(),
                ))
            }),
        );
    }

    let m = PyModule::new("io");
    m.borrow_mut()
        .attrs
        .insert("StringIO".to_owned(), PyValue::Class(sio_cls));
    PyValue::Module(m)
}

fn build_logging_module() -> PyValue {
    let logger_cls = PyClass::new("Logger", Vec::new());
    {
        let mut attrs = logger_cls.attrs.borrow_mut();
        for (method, level, label) in [
            ("info", ConsoleLevel::Info, "INFO"),
            ("warning", ConsoleLevel::Warn, "WARNING"),
            ("warn", ConsoleLevel::Warn, "WARNING"),
            ("error", ConsoleLevel::Error, "ERROR"),
            ("debug", ConsoleLevel::Debug, "DEBUG"),
        ] {
            attrs.insert(
                method.to_owned(),
                PyValue::native_fn(format!("Logger.{method}"), move |vm, args, _| {
                    let logger_name = match args.first() {
                        Some(PyValue::Instance(i)) => i
                            .borrow()
                            .attrs
                            .get("name")
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "root".to_owned()),
                        _ => "root".to_owned(),
                    };
                    let msg = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                    vm.console
                        .push(level, format!("[{label}] {logger_name}: {msg}"));
                    Ok(PyValue::None)
                }),
            );
        }
    }

    let m = PyModule::new("logging");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert("DEBUG".to_owned(), PyValue::Int(10));
        attrs.attrs.insert("INFO".to_owned(), PyValue::Int(20));
        attrs.attrs.insert("WARNING".to_owned(), PyValue::Int(30));
        attrs.attrs.insert("ERROR".to_owned(), PyValue::Int(40));
        attrs.attrs.insert(
            "basicConfig".to_owned(),
            PyValue::native_fn("logging.basicConfig", |_, _, _| Ok(PyValue::None)),
        );
        attrs.attrs.insert(
            "getLogger".to_owned(),
            PyValue::native_fn("logging.getLogger", move |_, args, _| {
                let name = args
                    .first()
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "root".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&logger_cls));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("name".to_owned(), PyValue::Str(name));
                }
                Ok(inst)
            }),
        );
    }
    PyValue::Module(m)
}

fn req_float(args: &[PyValue], idx: usize, fn_name: &str) -> Result<f64, PyException> {
    args.get(idx).and_then(|v| v.as_float()).ok_or_else(|| {
        PyException::new(
            "TypeError",
            format!("{fn_name}() requires a numeric argument"),
        )
    })
}

fn req_two_strs(args: &[PyValue], fn_name: &str) -> Result<(String, String), PyException> {
    if args.len() < 2 {
        return Err(PyException::new(
            "TypeError",
            format!("{fn_name}() requires 2 string arguments"),
        ));
    }
    match (&args[0], &args[1]) {
        (PyValue::Str(a), PyValue::Str(b)) => Ok((a.clone(), b.clone())),
        _ => Err(PyException::new(
            "TypeError",
            format!("{fn_name}() arguments must be str"),
        )),
    }
}

fn vfs_is_file(vfs: &Rc<RefCell<BTreeMap<String, String>>>, path: &str) -> bool {
    let norm = normalize_vfs_path(path);
    let map = vfs.borrow();
    if map.contains_key(&norm) {
        return true;
    }
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    if !base.is_empty() && map.contains_key(base) {
        return true;
    }
    let suf = format!("/{norm}");
    map.keys().any(|k| k.ends_with(&suf))
}

fn vfs_is_dir(vfs: &Rc<RefCell<BTreeMap<String, String>>>, path: &str) -> bool {
    let norm = normalize_vfs_path(path);
    if norm.is_empty() {
        return true;
    }
    let prefix = format!("{norm}/");
    vfs.borrow().keys().any(|k| k.starts_with(&prefix))
}

fn vfs_path_exists(vfs: &Rc<RefCell<BTreeMap<String, String>>>, path: &str) -> bool {
    vfs_is_file(vfs, path) || vfs_is_dir(vfs, path)
}

fn split_ext(path: &str) -> (String, String) {
    let norm = path.replace('\\', "/");
    let (dir, name) = match norm.rsplit_once('/') {
        Some((d, n)) => (Some(d), n),
        None => (None, norm.as_str()),
    };
    if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        let stem = &name[..dot];
        let ext = &name[dot..];
        let root = match dir {
            Some(d) => format!("{d}/{stem}"),
            None => stem.to_owned(),
        };
        return (root, ext.to_owned());
    }
    (path.to_owned(), String::new())
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; p.len() + 1]; t.len() + 1];
    dp[0][0] = true;
    for j in 1..=p.len() {
        if p[j - 1] == '*' {
            dp[0][j] = dp[0][j - 1];
        }
    }
    for i in 1..=t.len() {
        for j in 1..=p.len() {
            if p[j - 1] == '*' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if p[j - 1] == '?' || p[j - 1] == t[i - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[t.len()][p.len()]
}

// ==================== typing ====================

fn build_typing_module() -> PyValue {
    let m = PyModule::new("typing");
    {
        let mut attrs = m.borrow_mut();
        for name in [
            "Any",
            "Dict",
            "List",
            "Optional",
            "Tuple",
            "Union",
            "Literal",
            "Annotated",
            "Callable",
            "Sequence",
            "Set",
            "FrozenSet",
            "Mapping",
            "MutableMapping",
            "Iterable",
            "Iterator",
            "Generator",
            "AsyncIterator",
            "AsyncGenerator",
            "Generic",
            "Protocol",
            "Final",
            "ClassVar",
        ] {
            let cls = PyClass::new(name, Vec::new());
            cls.attrs.borrow_mut().insert(
                "__class_getitem__".to_owned(),
                PyValue::native_fn(format!("typing.{name}.__class_getitem__"), |_, args, _| {
                    let origin = args.first().cloned().unwrap_or(PyValue::None);
                    let idx = args.get(1).cloned().unwrap_or(PyValue::None);
                    Ok(make_generic_alias(origin, idx))
                }),
            );
            attrs.attrs.insert(name.to_owned(), PyValue::Class(cls));
        }

        // TypedDict can be subclassed (`class State(TypedDict): ...`) and instantiated as a dict
        let td_cls = PyClass::new("TypedDict", Vec::new());
        td_cls.attrs.borrow_mut().insert(
            "__new__".to_owned(),
            PyValue::native_fn("TypedDict.__new__", |_, args, kwargs| {
                let mut entries = Vec::new();
                if let Some(PyValue::Dict(d)) = args.get(1) {
                    entries = d.borrow().clone();
                } else if args.len() >= 3
                    && matches!(args[1], PyValue::Str(_))
                    && matches!(args[2], PyValue::Dict(_))
                {
                    let name = args[1].to_str_basic();
                    let sub = PyClass::new(name, Vec::new());
                    return Ok(PyValue::Class(sub));
                }
                for (k, v) in kwargs {
                    dict_set(&mut entries, PyValue::Str(k), v);
                }
                Ok(PyValue::dict(entries))
            }),
        );
        attrs
            .attrs
            .insert("TypedDict".to_owned(), PyValue::Class(td_cls));

        attrs.attrs.insert(
            "TypeVar".to_owned(),
            PyValue::native_fn("typing.TypeVar", |_, args, _| {
                let name = args
                    .first()
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "T".to_owned());
                Ok(PyValue::Class(PyClass::new(name, Vec::new())))
            }),
        );
        attrs.attrs.insert(
            "cast".to_owned(),
            PyValue::native_fn("typing.cast", |_, args, _| {
                Ok(args.get(1).cloned().unwrap_or(PyValue::None))
            }),
        );
        attrs.attrs.insert(
            "overload".to_owned(),
            PyValue::native_fn("typing.overload", |_, args, _| {
                Ok(args.into_iter().next().unwrap_or(PyValue::None))
            }),
        );
        attrs.attrs.insert(
            "get_args".to_owned(),
            PyValue::native_fn("typing.get_args", |_, args, _| {
                if let Some(PyValue::Instance(i)) = args.first()
                    && let Some(a) = i.borrow().attrs.get("__args__").cloned()
                {
                    return Ok(a);
                }
                Ok(PyValue::Tuple(Vec::new()))
            }),
        );
        attrs.attrs.insert(
            "get_origin".to_owned(),
            PyValue::native_fn("typing.get_origin", |_, args, _| {
                if let Some(PyValue::Instance(i)) = args.first()
                    && let Some(o) = i.borrow().attrs.get("__origin__").cloned()
                {
                    return Ok(o);
                }
                Ok(PyValue::None)
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== asyncio ====================

fn build_asyncio_module() -> PyValue {
    let m = PyModule::new("asyncio");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "run".to_owned(),
            PyValue::native_fn("asyncio.run", |vm, args, _| {
                let Some(arg) = args.into_iter().next() else {
                    return Ok(PyValue::None);
                };
                if matches!(arg, PyValue::Function(_) | PyValue::NativeFn(_)) {
                    vm.call_value(arg, Vec::new(), BTreeMap::new())
                } else {
                    Ok(arg)
                }
            }),
        );
        attrs.attrs.insert(
            "sleep".to_owned(),
            PyValue::native_fn("asyncio.sleep", |_, args, _| {
                Ok(args.get(1).cloned().unwrap_or(PyValue::None))
            }),
        );
        attrs.attrs.insert(
            "gather".to_owned(),
            PyValue::native_fn("asyncio.gather", |_, args, _| Ok(PyValue::list(args))),
        );
    }
    PyValue::Module(m)
}

// ==================== configparser ====================

#[derive(Default)]
struct IniData {
    defaults: BTreeMap<String, String>,
    sections: Vec<(String, BTreeMap<String, String>)>,
}

impl IniData {
    fn parse_str(&mut self, text: &str) {
        let mut current_section: Option<String> = None;
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let sec = line[1..line.len() - 1].trim().to_owned();
                if sec.eq_ignore_ascii_case("DEFAULT") {
                    current_section = None;
                } else {
                    if !self.sections.iter().any(|(s, _)| s == &sec) {
                        self.sections.push((sec.clone(), BTreeMap::new()));
                    }
                    current_section = Some(sec);
                }
                continue;
            }
            let split_pos = line.find('=').into_iter().chain(line.find(':')).min();
            if let Some(pos) = split_pos {
                let key = line[..pos].trim().to_ascii_lowercase();
                let mut val = line[pos + 1..].trim();
                if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                    || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
                {
                    val = &val[1..val.len() - 1];
                }
                if let Some(sec_name) = &current_section {
                    if let Some((_, map)) = self.sections.iter_mut().find(|(s, _)| s == sec_name) {
                        map.insert(key, val.to_owned());
                    }
                } else {
                    self.defaults.insert(key, val.to_owned());
                }
            }
        }
    }

    fn section_map(&self, sec: &str) -> Option<BTreeMap<String, String>> {
        if sec.eq_ignore_ascii_case("DEFAULT") {
            return Some(self.defaults.clone());
        }
        let (_, map) = self.sections.iter().find(|(s, _)| s == sec)?;
        let mut combined = self.defaults.clone();
        for (k, v) in map {
            combined.insert(k.clone(), v.clone());
        }
        Some(combined)
    }

    fn get(&self, sec: &str, key: &str) -> Option<String> {
        let lk = key.to_ascii_lowercase();
        let map = self.section_map(sec)?;
        map.get(&lk).cloned()
    }
}

fn parse_ini_bool(s: &str) -> Result<bool, PyException> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "yes" | "true" | "on" => Ok(true),
        "0" | "no" | "false" | "off" => Ok(false),
        _ => Err(PyException::new(
            "ValueError",
            format!("Not a boolean: {s}"),
        )),
    }
}

fn make_section_proxy(data: Rc<RefCell<IniData>>, section_name: String) -> PyValue {
    let cls = PyClass::new("SectionProxy", Vec::new());
    {
        let d_get = Rc::clone(&data);
        let s_get = section_name.clone();
        let d_gi = Rc::clone(&data);
        let s_gi = section_name.clone();
        let d_contains = Rc::clone(&data);
        let s_contains = section_name.clone();
        let d_keys = Rc::clone(&data);
        let s_keys = section_name.clone();
        let d_vals = Rc::clone(&data);
        let s_vals = section_name.clone();
        let d_items = Rc::clone(&data);
        let s_items = section_name.clone();
        let d_len = Rc::clone(&data);
        let s_len = section_name.clone();
        let d_gint = Rc::clone(&data);
        let s_gint = section_name.clone();
        let d_gflt = Rc::clone(&data);
        let s_gflt = section_name.clone();
        let d_gbool = Rc::clone(&data);
        let s_gbool = section_name.clone();
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("SectionProxy.__getitem__", move |_, args, _| {
                let key = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("KeyError", "missing key"))?;
                d_gi.borrow()
                    .get(&s_gi, &key)
                    .map(PyValue::Str)
                    .ok_or_else(|| PyException::new("KeyError", format!("'{key}'")))
            }),
        );
        attrs.insert(
            "get".to_owned(),
            PyValue::native_fn("SectionProxy.get", move |_, args, kwargs| {
                let key = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "get() missing key"))?;
                let fallback = args
                    .get(2)
                    .or_else(|| kwargs.get("fallback"))
                    .cloned()
                    .unwrap_or(PyValue::None);
                Ok(d_get
                    .borrow()
                    .get(&s_get, &key)
                    .map(PyValue::Str)
                    .unwrap_or(fallback))
            }),
        );
        attrs.insert(
            "getint".to_owned(),
            PyValue::native_fn("SectionProxy.getint", move |_, args, kwargs| {
                let key = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                if let Some(s) = d_gint.borrow().get(&s_gint, &key) {
                    s.trim()
                        .parse::<i64>()
                        .map(PyValue::Int)
                        .map_err(|_| PyException::new("ValueError", format!("invalid int: '{s}'")))
                } else if let Some(fb) = args.get(2).or_else(|| kwargs.get("fallback")) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new("KeyError", format!("'{key}'")))
                }
            }),
        );
        attrs.insert(
            "getfloat".to_owned(),
            PyValue::native_fn("SectionProxy.getfloat", move |_, args, kwargs| {
                let key = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                if let Some(s) = d_gflt.borrow().get(&s_gflt, &key) {
                    s.trim().parse::<f64>().map(PyValue::Float).map_err(|_| {
                        PyException::new("ValueError", format!("invalid float: '{s}'"))
                    })
                } else if let Some(fb) = args.get(2).or_else(|| kwargs.get("fallback")) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new("KeyError", format!("'{key}'")))
                }
            }),
        );
        attrs.insert(
            "getboolean".to_owned(),
            PyValue::native_fn("SectionProxy.getboolean", move |_, args, kwargs| {
                let key = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                if let Some(s) = d_gbool.borrow().get(&s_gbool, &key) {
                    Ok(PyValue::Bool(parse_ini_bool(&s)?))
                } else if let Some(fb) = args.get(2).or_else(|| kwargs.get("fallback")) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new("KeyError", format!("'{key}'")))
                }
            }),
        );
        attrs.insert(
            "__contains__".to_owned(),
            PyValue::native_fn("SectionProxy.__contains__", move |_, args, _| {
                let key = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                Ok(PyValue::Bool(
                    d_contains.borrow().get(&s_contains, &key).is_some(),
                ))
            }),
        );
        attrs.insert(
            "keys".to_owned(),
            PyValue::native_fn("SectionProxy.keys", move |_, _, _| {
                let keys: Vec<PyValue> = d_keys
                    .borrow()
                    .section_map(&s_keys)
                    .unwrap_or_default()
                    .into_keys()
                    .map(PyValue::Str)
                    .collect();
                Ok(PyValue::list(keys))
            }),
        );
        let keys_fn = attrs.get("keys").cloned().unwrap();
        attrs.insert("__iter__".to_owned(), keys_fn);
        attrs.insert(
            "values".to_owned(),
            PyValue::native_fn("SectionProxy.values", move |_, _, _| {
                let vals: Vec<PyValue> = d_vals
                    .borrow()
                    .section_map(&s_vals)
                    .unwrap_or_default()
                    .into_values()
                    .map(PyValue::Str)
                    .collect();
                Ok(PyValue::list(vals))
            }),
        );
        attrs.insert(
            "items".to_owned(),
            PyValue::native_fn("SectionProxy.items", move |_, _, _| {
                let items: Vec<PyValue> = d_items
                    .borrow()
                    .section_map(&s_items)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(k, v)| PyValue::Tuple(vec![PyValue::Str(k), PyValue::Str(v)]))
                    .collect();
                Ok(PyValue::list(items))
            }),
        );
        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("SectionProxy.__len__", move |_, _, _| {
                let len = d_len
                    .borrow()
                    .section_map(&s_len)
                    .map(|m| m.len())
                    .unwrap_or(0);
                Ok(PyValue::Int(len as i64))
            }),
        );
    }
    PyInstance::instantiate(cls)
}

fn build_configparser_module() -> PyValue {
    let cp_cls = PyClass::new("ConfigParser", Vec::new());
    {
        let cpc = Rc::clone(&cp_cls);
        let mut attrs = cp_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("ConfigParser.__new__", move |_, _, _| {
                Ok(PyInstance::with_native(
                    Rc::clone(&cpc),
                    Rc::new(RefCell::new(Rc::new(RefCell::new(IniData::default())))),
                ))
            }),
        );

        let extract_ini = |args: &[PyValue]| -> Result<Rc<RefCell<IniData>>, PyException> {
            let Some(PyValue::Instance(i)) = args.first() else {
                return Err(PyException::new("TypeError", "expected ConfigParser"));
            };
            let drc = i.borrow().native_data.clone().unwrap();
            let g = drc.borrow();
            Ok(g.downcast_ref::<Rc<RefCell<IniData>>>().unwrap().clone())
        };

        attrs.insert(
            "read".to_owned(),
            PyValue::native_fn("ConfigParser.read", move |vm, args, _| {
                let ini = extract_ini(&args)?;
                let target = args
                    .get(1)
                    .ok_or_else(|| PyException::new("TypeError", "read() requires filename(s)"))?;
                let paths: Vec<String> = match target {
                    PyValue::Str(s) => vec![s.clone()],
                    PyValue::Instance(_) => vec![vm.py_str(target)?],
                    other => {
                        let mut ps = Vec::new();
                        for it in vm.to_iterable_vec(other)? {
                            ps.push(vm.py_str(&it)?);
                        }
                        ps
                    }
                };
                let mut read_ok = Vec::new();
                for p in paths {
                    if let Some(content) = vm.vfs_read(&p) {
                        ini.borrow_mut().parse_str(&content);
                        read_ok.push(PyValue::Str(p));
                    }
                }
                Ok(PyValue::list(read_ok))
            }),
        );

        attrs.insert(
            "read_string".to_owned(),
            PyValue::native_fn("ConfigParser.read_string", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let s = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "read_string() requires string")
                })?;
                ini.borrow_mut().parse_str(&s);
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "read_file".to_owned(),
            PyValue::native_fn("ConfigParser.read_file", move |vm, args, _| {
                let ini = extract_ini(&args)?;
                let fp = args
                    .get(1)
                    .ok_or_else(|| PyException::new("TypeError", "read_file() requires file"))?;
                let read_fn = vm.get_attr(fp, "read")?;
                let s = vm
                    .call_value(read_fn, Vec::new(), BTreeMap::new())?
                    .to_str_basic();
                ini.borrow_mut().parse_str(&s);
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "sections".to_owned(),
            PyValue::native_fn("ConfigParser.sections", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let secs: Vec<PyValue> = ini
                    .borrow()
                    .sections
                    .iter()
                    .map(|(s, _)| PyValue::Str(s.clone()))
                    .collect();
                Ok(PyValue::list(secs))
            }),
        );

        attrs.insert(
            "has_section".to_owned(),
            PyValue::native_fn("ConfigParser.has_section", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                Ok(PyValue::Bool(
                    ini.borrow().sections.iter().any(|(s, _)| s == &sec),
                ))
            }),
        );

        attrs.insert(
            "has_option".to_owned(),
            PyValue::native_fn("ConfigParser.has_option", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let opt = args.get(2).map(|v| v.to_str_basic()).unwrap_or_default();
                Ok(PyValue::Bool(ini.borrow().get(&sec, &opt).is_some()))
            }),
        );

        attrs.insert(
            "options".to_owned(),
            PyValue::native_fn("ConfigParser.options", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let map = ini
                    .borrow()
                    .section_map(&sec)
                    .ok_or_else(|| PyException::new("KeyError", format!("No section: '{sec}'")))?;
                Ok(PyValue::list(map.into_keys().map(PyValue::Str).collect()))
            }),
        );

        attrs.insert(
            "items".to_owned(),
            PyValue::native_fn("ConfigParser.items", move |_, args, _| {
                let ini = extract_ini(&args)?;
                if let Some(sec_v) = args.get(1) {
                    let sec = sec_v.to_str_basic();
                    let map = ini.borrow().section_map(&sec).ok_or_else(|| {
                        PyException::new("KeyError", format!("No section: '{sec}'"))
                    })?;
                    Ok(PyValue::list(
                        map.into_iter()
                            .map(|(k, v)| PyValue::Tuple(vec![PyValue::Str(k), PyValue::Str(v)]))
                            .collect(),
                    ))
                } else {
                    let secs: Vec<String> = ini
                        .borrow()
                        .sections
                        .iter()
                        .map(|(s, _)| s.clone())
                        .collect();
                    let out: Vec<PyValue> = secs
                        .into_iter()
                        .map(|s| {
                            let proxy = make_section_proxy(Rc::clone(&ini), s.clone());
                            PyValue::Tuple(vec![PyValue::Str(s), proxy])
                        })
                        .collect();
                    Ok(PyValue::list(out))
                }
            }),
        );

        attrs.insert(
            "get".to_owned(),
            PyValue::native_fn("ConfigParser.get", move |_, args, kwargs| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "get() requires (section, option)")
                })?;
                let opt = args.get(2).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "get() requires (section, option)")
                })?;
                if let Some(val) = ini.borrow().get(&sec, &opt) {
                    Ok(PyValue::Str(val))
                } else if let Some(fb) = kwargs.get("fallback").or_else(|| args.get(3)) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new(
                        "KeyError",
                        format!("No option '{opt}' in section '{sec}'"),
                    ))
                }
            }),
        );

        attrs.insert(
            "getint".to_owned(),
            PyValue::native_fn("ConfigParser.getint", move |_, args, kwargs| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let opt = args.get(2).map(|v| v.to_str_basic()).unwrap_or_default();
                if let Some(val) = ini.borrow().get(&sec, &opt) {
                    val.trim().parse::<i64>().map(PyValue::Int).map_err(|_| {
                        PyException::new("ValueError", format!("invalid int: '{val}'"))
                    })
                } else if let Some(fb) = kwargs.get("fallback").or_else(|| args.get(3)) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new(
                        "KeyError",
                        format!("No option '{opt}' in section '{sec}'"),
                    ))
                }
            }),
        );

        attrs.insert(
            "getfloat".to_owned(),
            PyValue::native_fn("ConfigParser.getfloat", move |_, args, kwargs| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let opt = args.get(2).map(|v| v.to_str_basic()).unwrap_or_default();
                if let Some(val) = ini.borrow().get(&sec, &opt) {
                    val.trim().parse::<f64>().map(PyValue::Float).map_err(|_| {
                        PyException::new("ValueError", format!("invalid float: '{val}'"))
                    })
                } else if let Some(fb) = kwargs.get("fallback").or_else(|| args.get(3)) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new(
                        "KeyError",
                        format!("No option '{opt}' in section '{sec}'"),
                    ))
                }
            }),
        );

        attrs.insert(
            "getboolean".to_owned(),
            PyValue::native_fn("ConfigParser.getboolean", move |_, args, kwargs| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let opt = args.get(2).map(|v| v.to_str_basic()).unwrap_or_default();
                if let Some(val) = ini.borrow().get(&sec, &opt) {
                    Ok(PyValue::Bool(parse_ini_bool(&val)?))
                } else if let Some(fb) = kwargs.get("fallback").or_else(|| args.get(3)) {
                    Ok(fb.clone())
                } else {
                    Err(PyException::new(
                        "KeyError",
                        format!("No option '{opt}' in section '{sec}'"),
                    ))
                }
            }),
        );

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("ConfigParser.__getitem__", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let sec = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("KeyError", "missing section"))?;
                if ini.borrow().section_map(&sec).is_none() {
                    return Err(PyException::new("KeyError", format!("'{sec}'")));
                }
                Ok(make_section_proxy(ini, sec))
            }),
        );

        attrs.insert(
            "__contains__".to_owned(),
            PyValue::native_fn("ConfigParser.__contains__", move |_, args, _| {
                let ini = extract_ini(&args)?;
                let sec = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                Ok(PyValue::Bool(ini.borrow().section_map(&sec).is_some()))
            }),
        );
    }

    let m = PyModule::new("configparser");
    {
        let mut a = m.borrow_mut();
        a.attrs.insert(
            "ConfigParser".to_owned(),
            PyValue::Class(Rc::clone(&cp_cls)),
        );
        a.attrs.insert(
            "SafeConfigParser".to_owned(),
            PyValue::Class(Rc::clone(&cp_cls)),
        );
        a.attrs
            .insert("RawConfigParser".to_owned(), PyValue::Class(cp_cls));
    }
    PyValue::Module(m)
}

// ==================== pathlib ====================

#[derive(Clone)]
struct PathData {
    raw: String,
}

fn make_path_instance(cls: Rc<PyClass>, raw: String) -> PyValue {
    let cleaned = if raw.is_empty() { ".".to_owned() } else { raw };
    let norm_slashes = cleaned.replace('\\', "/");
    let trimmed = norm_slashes.trim_end_matches('/');
    let display = if trimmed.is_empty() {
        if norm_slashes.starts_with('/') {
            "/".to_owned()
        } else {
            ".".to_owned()
        }
    } else {
        trimmed.to_owned()
    };

    let name = if display == "." || display == "/" {
        String::new()
    } else {
        display.rsplit('/').next().unwrap_or(&display).to_owned()
    };
    let (stem, suffix) = if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        (name[..dot].to_owned(), name[dot..].to_owned())
    } else {
        (name.clone(), String::new())
    };
    let parts: Vec<PyValue> = display
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| PyValue::Str(s.to_owned()))
        .collect();

    let inst = PyInstance::with_native(
        cls,
        Rc::new(RefCell::new(PathData {
            raw: display.clone(),
        })),
    );
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("name".to_owned(), PyValue::Str(name));
        b.attrs.insert("stem".to_owned(), PyValue::Str(stem));
        b.attrs.insert("suffix".to_owned(), PyValue::Str(suffix));
        b.attrs.insert("parts".to_owned(), PyValue::Tuple(parts));
    }
    inst
}

fn extract_path_str(val: &PyValue) -> String {
    if let PyValue::Instance(i) = val
        && let Some(rc) = i.borrow().native_data.clone()
        && let Some(pd) = rc.borrow().downcast_ref::<PathData>()
    {
        return pd.raw.clone();
    }
    val.to_str_basic()
}

fn join_path_strs(base: &str, child: &str) -> String {
    if child.starts_with('/') {
        return child.to_owned();
    }
    if base.is_empty() || base == "." {
        child.to_owned()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            child.trim_start_matches('/')
        )
    }
}

fn build_pathlib_module(vfs: Rc<RefCell<BTreeMap<String, String>>>) -> PyValue {
    let cls = PyClass::new("Path", Vec::new());
    {
        let c_new = Rc::clone(&cls);
        let c_div = Rc::clone(&cls);
        let c_parent = Rc::clone(&cls);
        let c_resolve = Rc::clone(&cls);
        let c_glob = Rc::clone(&cls);
        let c_rglob = Rc::clone(&cls);
        let vfs_ex = Rc::clone(&vfs);
        let vfs_file = Rc::clone(&vfs);
        let vfs_dir = Rc::clone(&vfs);
        let vfs_glob = Rc::clone(&vfs);
        let vfs_rglob = Rc::clone(&vfs);
        let vfs_open = Rc::clone(&vfs);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("Path.__new__", move |_, args, _| {
                let mut joined = String::new();
                for seg in args.iter().skip(1) {
                    let s = extract_path_str(seg);
                    if joined.is_empty() {
                        joined = s;
                    } else {
                        joined = join_path_strs(&joined, &s);
                    }
                }
                Ok(make_path_instance(Rc::clone(&c_new), joined))
            }),
        );

        attrs.insert(
            "__truediv__".to_owned(),
            PyValue::native_fn("Path.__truediv__", move |_, args, _| {
                let base = args.first().map(extract_path_str).unwrap_or_default();
                let rhs = args.get(1).map(extract_path_str).unwrap_or_default();
                Ok(make_path_instance(
                    Rc::clone(&c_div),
                    join_path_strs(&base, &rhs),
                ))
            }),
        );

        attrs.insert(
            "__prop_parent".to_owned(),
            PyValue::native_fn("Path.parent", move |_, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                let parent = match p.rsplit_once('/') {
                    Some(("", _)) => "/".to_owned(),
                    Some((d, _)) => d.to_owned(),
                    None => ".".to_owned(),
                };
                Ok(make_path_instance(Rc::clone(&c_parent), parent))
            }),
        );

        attrs.insert(
            "resolve".to_owned(),
            PyValue::native_fn("Path.resolve", move |_, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                let norm = normalize_vfs_path(&p);
                let resolved = if norm.is_empty() {
                    "/workspace".to_owned()
                } else {
                    format!("/workspace/{norm}")
                };
                Ok(make_path_instance(Rc::clone(&c_resolve), resolved))
            }),
        );

        attrs.insert(
            "exists".to_owned(),
            PyValue::native_fn("Path.exists", move |_, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                Ok(PyValue::Bool(vfs_path_exists(&vfs_ex, &p)))
            }),
        );

        attrs.insert(
            "is_file".to_owned(),
            PyValue::native_fn("Path.is_file", move |_, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                Ok(PyValue::Bool(vfs_is_file(&vfs_file, &p)))
            }),
        );

        attrs.insert(
            "is_dir".to_owned(),
            PyValue::native_fn("Path.is_dir", move |_, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                Ok(PyValue::Bool(vfs_is_dir(&vfs_dir, &p)))
            }),
        );

        attrs.insert(
            "read_text".to_owned(),
            PyValue::native_fn("Path.read_text", |vm, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                vm.vfs_read(&p).map(PyValue::Str).ok_or_else(|| {
                    PyException::new(
                        "FileNotFoundError",
                        format!("[Errno 2] No such file in virtual filesystem: '{p}'"),
                    )
                })
            }),
        );

        attrs.insert(
            "write_text".to_owned(),
            PyValue::native_fn("Path.write_text", |vm, args, _| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                let data = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "write_text() requires str"))?;
                let n = vm.vfs_write(&p, data, false)?;
                Ok(PyValue::Int(n as i64))
            }),
        );

        attrs.insert(
            "open".to_owned(),
            PyValue::native_fn("Path.open", move |_, args, kwargs| {
                let p = args.first().map(extract_path_str).unwrap_or_default();
                let mode = args
                    .get(1)
                    .or_else(|| kwargs.get("mode"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "r".to_owned());
                vfs_open_file(Rc::clone(&vfs_open), &p, &mode)
            }),
        );

        attrs.insert(
            "glob".to_owned(),
            PyValue::native_fn("Path.glob", move |_, args, _| {
                let base =
                    normalize_vfs_path(&args.first().map(extract_path_str).unwrap_or_default());
                let pat = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "*".to_owned());
                let prefix = if base.is_empty() {
                    String::new()
                } else {
                    format!("{base}/")
                };
                let mut matches = Vec::new();
                for k in vfs_glob.borrow().keys() {
                    if let Some(rel) = k.strip_prefix(&prefix) {
                        let matched = if pat.contains("**") {
                            glob_matches(&pat.replace("**/", "*"), rel)
                                || glob_matches(&pat.replace("**", "*"), rel)
                        } else if pat.contains('/') {
                            glob_matches(&pat, rel)
                        } else {
                            !rel.contains('/') && glob_matches(&pat, rel)
                        };
                        if matched {
                            matches.push(make_path_instance(Rc::clone(&c_glob), k.clone()));
                        }
                    }
                }
                Ok(PyValue::list(matches))
            }),
        );

        attrs.insert(
            "rglob".to_owned(),
            PyValue::native_fn("Path.rglob", move |_, args, _| {
                let base =
                    normalize_vfs_path(&args.first().map(extract_path_str).unwrap_or_default());
                let pat = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "*".to_owned());
                let prefix = if base.is_empty() {
                    String::new()
                } else {
                    format!("{base}/")
                };
                let mut matches = Vec::new();
                for k in vfs_rglob.borrow().keys() {
                    if let Some(rel) = k.strip_prefix(&prefix) {
                        let fname = rel.rsplit('/').next().unwrap_or(rel);
                        if glob_matches(&pat, rel) || glob_matches(&pat, fname) {
                            matches.push(make_path_instance(Rc::clone(&c_rglob), k.clone()));
                        }
                    }
                }
                Ok(PyValue::list(matches))
            }),
        );

        attrs.insert(
            "mkdir".to_owned(),
            PyValue::native_fn("Path.mkdir", |_, _, _| Ok(PyValue::None)),
        );

        attrs.insert(
            "as_posix".to_owned(),
            PyValue::native_fn("Path.as_posix", |_, args, _| {
                Ok(PyValue::Str(
                    args.first().map(extract_path_str).unwrap_or_default(),
                ))
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("Path.__str__", |_, args, _| {
                Ok(PyValue::Str(
                    args.first().map(extract_path_str).unwrap_or_default(),
                ))
            }),
        );

        attrs.insert(
            "__repr__".to_owned(),
            PyValue::native_fn("Path.__repr__", |_, args, _| {
                let s = args.first().map(extract_path_str).unwrap_or_default();
                Ok(PyValue::Str(format!("PosixPath('{s}')")))
            }),
        );

        attrs.insert(
            "__eq__".to_owned(),
            PyValue::native_fn("Path.__eq__", |_, args, _| {
                let a = normalize_vfs_path(&args.first().map(extract_path_str).unwrap_or_default());
                let b = normalize_vfs_path(&args.get(1).map(extract_path_str).unwrap_or_default());
                Ok(PyValue::Bool(a == b))
            }),
        );
    }

    let m = PyModule::new("pathlib");
    {
        let mut a = m.borrow_mut();
        a.attrs
            .insert("Path".to_owned(), PyValue::Class(Rc::clone(&cls)));
        a.attrs
            .insert("PurePath".to_owned(), PyValue::Class(Rc::clone(&cls)));
        a.attrs.insert("PosixPath".to_owned(), PyValue::Class(cls));
    }
    PyValue::Module(m)
}

// ==================== warnings ====================

fn build_warnings_module() -> PyValue {
    let ignore_all = Rc::new(RefCell::new(false));
    let catch_cls = PyClass::new("catch_warnings", Vec::new());
    {
        let mut attrs = catch_cls.attrs.borrow_mut();
        attrs.insert(
            "__enter__".to_owned(),
            PyValue::native_fn("catch_warnings.__enter__", |_, _, _| {
                Ok(PyValue::list(Vec::new()))
            }),
        );
        attrs.insert(
            "__exit__".to_owned(),
            PyValue::native_fn("catch_warnings.__exit__", |_, _, _| {
                Ok(PyValue::Bool(false))
            }),
        );
    }

    let m = PyModule::new("warnings");
    {
        let ig1 = Rc::clone(&ignore_all);
        let ig2 = Rc::clone(&ignore_all);
        let ig3 = Rc::clone(&ignore_all);
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "filterwarnings".to_owned(),
            PyValue::native_fn("warnings.filterwarnings", move |_, args, kwargs| {
                let action = args
                    .first()
                    .or_else(|| kwargs.get("action"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_default();
                if action.eq_ignore_ascii_case("ignore") {
                    *ig1.borrow_mut() = true;
                } else if action.eq_ignore_ascii_case("default")
                    || action.eq_ignore_ascii_case("always")
                {
                    *ig1.borrow_mut() = false;
                }
                Ok(PyValue::None)
            }),
        );
        attrs.attrs.insert(
            "simplefilter".to_owned(),
            PyValue::native_fn("warnings.simplefilter", move |_, args, kwargs| {
                let action = args
                    .first()
                    .or_else(|| kwargs.get("action"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_default();
                if action.eq_ignore_ascii_case("ignore") {
                    *ig2.borrow_mut() = true;
                } else if action.eq_ignore_ascii_case("default")
                    || action.eq_ignore_ascii_case("always")
                {
                    *ig2.borrow_mut() = false;
                }
                Ok(PyValue::None)
            }),
        );
        attrs.attrs.insert(
            "warn".to_owned(),
            PyValue::native_fn("warnings.warn", move |vm, args, _| {
                if !*ig3.borrow() {
                    let msg = args.first().map(|v| v.to_str_basic()).unwrap_or_default();
                    vm.console
                        .push(ConsoleLevel::Warn, format!("Warning: {msg}"));
                }
                Ok(PyValue::None)
            }),
        );
        attrs
            .attrs
            .insert("catch_warnings".to_owned(), PyValue::Class(catch_cls));
    }
    PyValue::Module(m)
}

// ==================== importlib ====================

fn build_importlib_module() -> PyValue {
    let m = PyModule::new("importlib");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "import_module".to_owned(),
            PyValue::native_fn("importlib.import_module", |vm, args, kwargs| {
                let name = args
                    .first()
                    .or_else(|| kwargs.get("name"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "import_module() missing 'name'")
                    })?;
                let package = args
                    .get(1)
                    .or_else(|| kwargs.get("package"))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| v.to_str_basic());
                let resolved = if let Some(rel) = name.strip_prefix('.') {
                    match package {
                        Some(pkg) => format!("{pkg}.{}", rel.trim_start_matches('.')),
                        None => rel.trim_start_matches('.').to_owned(),
                    }
                } else {
                    name
                };
                vm.import_module(&resolved)
            }),
        );
        attrs.attrs.insert(
            "reload".to_owned(),
            PyValue::native_fn("importlib.reload", |vm, args, _| {
                let Some(PyValue::Module(m)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "reload() argument must be a module",
                    ));
                };
                let name = m.borrow().name.clone();
                vm.modules.remove(&name);
                vm.import_module(&name)
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== base64 ====================

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_encode_bytes(input: &[u8], alphabet: &[u8; 64]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(alphabet[((triple >> 18) & 0x3F) as usize] as char);
        out.push(alphabet[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(alphabet[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_decode_bytes(input: &str, urlsafe: bool) -> Result<String, PyException> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let decode_char = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' if !urlsafe => Some(62),
            b'/' if !urlsafe => Some(63),
            b'-' if urlsafe => Some(62),
            b'_' if urlsafe => Some(63),
            _ => None,
        }
    };
    let mut bytes = Vec::with_capacity(clean.len() * 3 / 4);
    let mut i = 0;
    while i < clean.len() {
        let c0 = clean[i];
        let c1 = *clean.get(i + 1).unwrap_or(&b'=');
        let c2 = *clean.get(i + 2).unwrap_or(&b'=');
        let c3 = *clean.get(i + 3).unwrap_or(&b'=');
        i += 4;
        if c0 == b'=' || c1 == b'=' {
            break;
        }
        let v0 = decode_char(c0)
            .ok_or_else(|| PyException::new("ValueError", "Invalid base64 character"))?;
        let v1 = decode_char(c1)
            .ok_or_else(|| PyException::new("ValueError", "Invalid base64 character"))?;
        bytes.push(((v0 << 2) | (v1 >> 4)) as u8);
        if c2 != b'=' {
            let v2 = decode_char(c2)
                .ok_or_else(|| PyException::new("ValueError", "Invalid base64 character"))?;
            bytes.push((((v1 & 0x0F) << 4) | (v2 >> 2)) as u8);
            if c3 != b'=' {
                let v3 = decode_char(c3)
                    .ok_or_else(|| PyException::new("ValueError", "Invalid base64 character"))?;
                bytes.push((((v2 & 0x03) << 6) | v3) as u8);
            }
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn build_base64_module() -> PyValue {
    let m = PyModule::new("base64");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "b64encode".to_owned(),
            PyValue::native_fn("base64.b64encode", |_, args, _| {
                let s = args
                    .first()
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "b64encode() missing argument"))?;
                Ok(PyValue::Str(b64_encode_bytes(s.as_bytes(), B64_STD)))
            }),
        );
        attrs.attrs.insert(
            "b64decode".to_owned(),
            PyValue::native_fn("base64.b64decode", |_, args, _| {
                let s = args
                    .first()
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "b64decode() missing argument"))?;
                Ok(PyValue::Str(b64_decode_bytes(&s, false)?))
            }),
        );
        attrs.attrs.insert(
            "urlsafe_b64encode".to_owned(),
            PyValue::native_fn("base64.urlsafe_b64encode", |_, args, _| {
                let s = args.first().map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "urlsafe_b64encode() missing argument")
                })?;
                Ok(PyValue::Str(b64_encode_bytes(s.as_bytes(), B64_URL)))
            }),
        );
        attrs.attrs.insert(
            "urlsafe_b64decode".to_owned(),
            PyValue::native_fn("base64.urlsafe_b64decode", |_, args, _| {
                let s = args.first().map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "urlsafe_b64decode() missing argument")
                })?;
                Ok(PyValue::Str(b64_decode_bytes(&s, true)?))
            }),
        );
    }
    PyValue::Module(m)
}

// ==================== yaml (lightweight pure-Rust YAML parser & serializer) ====================

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double && b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b'#'
            && !in_single
            && !in_double
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            return line[..i].trim_end();
        }
        i += 1;
    }
    line.trim_end()
}

fn find_yaml_colon(s: &str) -> Option<usize> {
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double && b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            match b {
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth = depth.saturating_sub(1),
                b':' if depth == 0
                    && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()) =>
                {
                    return Some(i);
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn split_yaml_flow(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0usize;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_double && c == '\\' && i + 1 < chars.len() {
            cur.push(c);
            cur.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
        } else if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
        } else if !in_single && !in_double {
            match c {
                '[' | '{' => {
                    depth += 1;
                    cur.push(c);
                }
                ']' | '}' => {
                    depth = depth.saturating_sub(1);
                    cur.push(c);
                }
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut cur).trim().to_owned());
                }
                _ => cur.push(c),
            }
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_owned());
    }
    parts
}

fn parse_yaml_scalar(raw: &str) -> PyValue {
    let s = raw.trim();
    if s.is_empty() || matches!(s, "null" | "Null" | "NULL" | "~") {
        return PyValue::None;
    }
    if matches!(s, "true" | "True" | "TRUE") {
        return PyValue::Bool(true);
    }
    if matches!(s, "false" | "False" | "FALSE") {
        return PyValue::Bool(false);
    }
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        if let Ok(JsonValue::String(unesc)) = serde_json::from_str::<JsonValue>(s) {
            return PyValue::Str(unesc);
        }
        return PyValue::Str(s[1..s.len() - 1].to_owned());
    }
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return PyValue::Str(s[1..s.len() - 1].replace("''", "'"));
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return PyValue::list(Vec::new());
        }
        let items: Vec<PyValue> = split_yaml_flow(inner)
            .into_iter()
            .map(|it| parse_yaml_scalar(&it))
            .collect();
        return PyValue::list(items);
    }
    if s.starts_with('{') && s.ends_with('}') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return PyValue::dict(Vec::new());
        }
        let mut entries = Vec::new();
        for pair in split_yaml_flow(inner) {
            if let Some(pos) = find_yaml_colon(&pair) {
                let k = parse_yaml_scalar(&pair[..pos]);
                let v = parse_yaml_scalar(&pair[pos + 1..]);
                dict_set(&mut entries, k, v);
            }
        }
        return PyValue::dict(entries);
    }
    if let Ok(i) = s.parse::<i64>() {
        return PyValue::Int(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return PyValue::Float(f);
    }
    PyValue::Str(s.to_owned())
}

fn parse_yaml_block_scalar(
    lines: &[&str],
    pos: &mut usize,
    parent_indent: usize,
    style: &str,
) -> PyValue {
    let folded = style.starts_with('>');
    let chomp_strip = style.ends_with('-');
    let mut block_indent: Option<usize> = None;
    let mut collected: Vec<String> = Vec::new();

    while *pos < lines.len() {
        let line = lines[*pos];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            collected.push(String::new());
            *pos += 1;
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent <= parent_indent {
            break;
        }
        let bi = *block_indent.get_or_insert(indent);
        let content = if line.len() >= bi {
            &line[bi..]
        } else {
            line.trim_start()
        };
        collected.push(content.to_owned());
        *pos += 1;
    }

    while collected.last().is_some_and(|l| l.is_empty()) {
        collected.pop();
    }

    let mut out = if folded {
        let mut buf = String::new();
        for (idx, line) in collected.iter().enumerate() {
            if idx > 0 {
                if line.is_empty() || collected[idx - 1].is_empty() {
                    buf.push('\n');
                } else {
                    buf.push(' ');
                }
            }
            buf.push_str(line);
        }
        buf
    } else {
        collected.join("\n")
    };
    if !chomp_strip && !out.is_empty() {
        out.push('\n');
    }
    PyValue::Str(out)
}

fn skip_yaml_blank_and_comments(lines: &[&str], pos: &mut usize) {
    while *pos < lines.len() {
        let trimmed = lines[*pos].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" || trimmed == "..." {
            *pos += 1;
        } else {
            break;
        }
    }
}

fn parse_yaml_node(lines: &[&str], pos: &mut usize, min_indent: usize) -> PyValue {
    skip_yaml_blank_and_comments(lines, pos);
    if *pos >= lines.len() {
        return PyValue::None;
    }
    let line = lines[*pos];
    let indent = line.len() - line.trim_start().len();
    if indent < min_indent {
        return PyValue::None;
    }
    let clean = strip_yaml_comment(line.trim_start());
    if clean == "-" || clean.starts_with("- ") {
        parse_yaml_sequence(lines, pos, indent)
    } else if find_yaml_colon(clean).is_some() {
        parse_yaml_mapping(lines, pos, indent)
    } else {
        *pos += 1;
        parse_yaml_scalar(clean)
    }
}

fn parse_yaml_sequence(lines: &[&str], pos: &mut usize, seq_indent: usize) -> PyValue {
    let mut items = Vec::new();
    while *pos < lines.len() {
        skip_yaml_blank_and_comments(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        let line = lines[*pos];
        let indent = line.len() - line.trim_start().len();
        if indent < seq_indent {
            break;
        }
        if indent > seq_indent {
            break;
        }
        let clean = strip_yaml_comment(line.trim_start());
        let Some(rest) = clean.strip_prefix('-').map(str::trim_start) else {
            break;
        };
        *pos += 1;
        if rest.is_empty() {
            items.push(parse_yaml_node(lines, pos, seq_indent + 1));
        } else if let Some(cpos) = find_yaml_colon(rest) {
            // Inline mapping item starting on the `- key: val` line
            let key = parse_yaml_scalar(&rest[..cpos]);
            let val_str = rest[cpos + 1..].trim();
            let item_indent = seq_indent + 2;
            let val = if matches!(val_str, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                parse_yaml_block_scalar(lines, pos, item_indent, val_str)
            } else if val_str.is_empty() {
                parse_yaml_node(lines, pos, item_indent + 1)
            } else {
                parse_yaml_scalar(val_str)
            };
            let mut entries = vec![(key, val)];
            // Read additional keys indented under this sequence item
            loop {
                skip_yaml_blank_and_comments(lines, pos);
                if *pos >= lines.len() {
                    break;
                }
                let next_line = lines[*pos];
                let ni = next_line.len() - next_line.trim_start().len();
                if ni < item_indent {
                    break;
                }
                let nclean = strip_yaml_comment(next_line.trim_start());
                if nclean.starts_with("- ") || nclean == "-" {
                    break;
                }
                let Some(ncpos) = find_yaml_colon(nclean) else {
                    break;
                };
                *pos += 1;
                let nk = parse_yaml_scalar(&nclean[..ncpos]);
                let nv_str = nclean[ncpos + 1..].trim();
                let nv = if matches!(nv_str, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                    parse_yaml_block_scalar(lines, pos, ni, nv_str)
                } else if nv_str.is_empty() {
                    parse_yaml_node(lines, pos, ni + 1)
                } else {
                    parse_yaml_scalar(nv_str)
                };
                dict_set(&mut entries, nk, nv);
            }
            items.push(PyValue::dict(entries));
        } else {
            items.push(parse_yaml_scalar(rest));
        }
    }
    PyValue::list(items)
}

fn parse_yaml_mapping(lines: &[&str], pos: &mut usize, map_indent: usize) -> PyValue {
    let mut entries = Vec::new();
    while *pos < lines.len() {
        skip_yaml_blank_and_comments(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        let line = lines[*pos];
        let indent = line.len() - line.trim_start().len();
        if indent != map_indent {
            break;
        }
        let clean = strip_yaml_comment(line.trim_start());
        if clean == "-" || clean.starts_with("- ") {
            break;
        }
        let Some(cpos) = find_yaml_colon(clean) else {
            break;
        };
        *pos += 1;
        let key = parse_yaml_scalar(&clean[..cpos]);
        let val_str = clean[cpos + 1..].trim();
        let val = if matches!(val_str, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
            parse_yaml_block_scalar(lines, pos, map_indent, val_str)
        } else if val_str.is_empty() {
            skip_yaml_blank_and_comments(lines, pos);
            if *pos < lines.len() {
                let next_indent = lines[*pos].len() - lines[*pos].trim_start().len();
                let next_clean = strip_yaml_comment(lines[*pos].trim_start());
                if next_indent > map_indent
                    || (next_indent == map_indent
                        && (next_clean == "-" || next_clean.starts_with("- ")))
                {
                    parse_yaml_node(lines, pos, next_indent)
                } else {
                    PyValue::None
                }
            } else {
                PyValue::None
            }
        } else {
            parse_yaml_scalar(val_str)
        };
        dict_set(&mut entries, key, val);
    }
    PyValue::dict(entries)
}

fn parse_yaml_document(text: &str) -> PyValue {
    let lines: Vec<&str> = text.lines().collect();
    let mut pos = 0usize;
    parse_yaml_node(&lines, &mut pos, 0)
}

fn dump_yaml_value(val: &PyValue, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match val {
        PyValue::None => out.push_str("null"),
        PyValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PyValue::Int(i) => out.push_str(&i.to_string()),
        PyValue::Float(f) => out.push_str(&format!("{f}")),
        PyValue::Str(s) => {
            if s.is_empty()
                || s.contains('\n')
                || s.contains(':')
                || s.contains('#')
                || s.starts_with(['-', '[', '{', '"', '\''])
            {
                let escaped = serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""));
                out.push_str(&escaped);
            } else {
                out.push_str(s);
            }
        }
        PyValue::List(l) => {
            let items = l.borrow();
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                    out.push_str(&pad);
                }
                out.push_str("- ");
                match item {
                    PyValue::Dict(_) | PyValue::List(_) => {
                        out.push('\n');
                        out.push_str(&" ".repeat(indent + 2));
                        dump_yaml_value(item, indent + 2, out);
                    }
                    _ => dump_yaml_value(item, indent + 2, out),
                }
            }
        }
        PyValue::Tuple(t) => {
            dump_yaml_value(&PyValue::list(t.clone()), indent, out);
        }
        PyValue::Dict(d) => {
            let entries = d.borrow();
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            for (idx, (k, v)) in entries.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                    out.push_str(&pad);
                }
                out.push_str(&k.to_str_basic());
                out.push(':');
                match v {
                    PyValue::Dict(inner) if !inner.borrow().is_empty() => {
                        out.push('\n');
                        out.push_str(&" ".repeat(indent + 2));
                        dump_yaml_value(v, indent + 2, out);
                    }
                    PyValue::List(inner) if !inner.borrow().is_empty() => {
                        out.push('\n');
                        out.push_str(&" ".repeat(indent + 2));
                        dump_yaml_value(v, indent + 2, out);
                    }
                    _ => {
                        out.push(' ');
                        dump_yaml_value(v, indent + 2, out);
                    }
                }
            }
        }
        other => out.push_str(&other.to_str_basic()),
    }
}

fn build_yaml_module() -> PyValue {
    let m = PyModule::new("yaml");
    {
        let mut attrs = m.borrow_mut();
        let load_fn = PyValue::native_fn("yaml.safe_load", |vm, args, _| {
            let src = args
                .first()
                .ok_or_else(|| PyException::new("TypeError", "yaml.safe_load() missing stream"))?;
            let text = match src {
                PyValue::Str(s) => s.clone(),
                other => {
                    let read_fn = vm.get_attr(other, "read")?;
                    vm.call_value(read_fn, Vec::new(), BTreeMap::new())?
                        .to_str_basic()
                }
            };
            Ok(parse_yaml_document(&text))
        });
        attrs.attrs.insert("safe_load".to_owned(), load_fn.clone());
        attrs.attrs.insert("load".to_owned(), load_fn);

        let dump_fn = PyValue::native_fn("yaml.dump", |vm, args, _| {
            let data = args
                .first()
                .ok_or_else(|| PyException::new("TypeError", "yaml.dump() missing data"))?;
            let mut out = String::new();
            dump_yaml_value(data, 0, &mut out);
            out.push('\n');
            if let Some(stream) = args.get(1)
                && !matches!(stream, PyValue::None)
            {
                let write_fn = vm.get_attr(stream, "write")?;
                vm.call_value(write_fn, vec![PyValue::Str(out)], BTreeMap::new())?;
                return Ok(PyValue::None);
            }
            Ok(PyValue::Str(out))
        });
        attrs.attrs.insert("dump".to_owned(), dump_fn.clone());
        attrs.attrs.insert("safe_dump".to_owned(), dump_fn);
        attrs.attrs.insert(
            "SafeLoader".to_owned(),
            PyValue::Class(PyClass::new("SafeLoader", Vec::new())),
        );
        attrs.attrs.insert(
            "FullLoader".to_owned(),
            PyValue::Class(PyClass::new("FullLoader", Vec::new())),
        );
    }
    PyValue::Module(m)
}

// ==================== IPython & IPython.display ====================

fn make_display_wrapper_class(name: &'static str, is_json: bool) -> Rc<PyClass> {
    let cls = PyClass::new(name, Vec::new());
    {
        let c = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn(format!("{name}.__new__"), move |_, args, kwargs| {
                let data = args
                    .get(1)
                    .or_else(|| kwargs.get("data"))
                    .cloned()
                    .unwrap_or_else(|| PyValue::Str(String::new()));
                let inst = PyInstance::instantiate(Rc::clone(&c));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut().attrs.insert("data".to_owned(), data);
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn(format!("{name}.__str__"), move |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str(String::new()));
                };
                let data = i
                    .borrow()
                    .attrs
                    .get("data")
                    .cloned()
                    .unwrap_or_else(|| PyValue::Str(String::new()));
                if is_json {
                    let s = match data.to_json() {
                        Ok(jv) => serde_json::to_string_pretty(&jv)
                            .unwrap_or_else(|_| data.to_str_basic()),
                        Err(_) => data.to_str_basic(),
                    };
                    Ok(PyValue::Str(s))
                } else {
                    Ok(PyValue::Str(data.to_str_basic()))
                }
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);
    }
    cls
}

fn build_ipython_display_module() -> PyValue {
    let md_cls = make_display_wrapper_class("Markdown", false);
    let html_cls = make_display_wrapper_class("HTML", false);
    let json_cls = make_display_wrapper_class("JSON", true);

    let m = PyModule::new("IPython.display");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("Markdown".to_owned(), PyValue::Class(md_cls));
        attrs
            .attrs
            .insert("HTML".to_owned(), PyValue::Class(html_cls));
        attrs
            .attrs
            .insert("JSON".to_owned(), PyValue::Class(json_cls));
        attrs.attrs.insert(
            "display".to_owned(),
            PyValue::native_fn("IPython.display.display", |vm, args, _| {
                for obj in args {
                    if let PyValue::Instance(inst) = &obj
                        && let Some(rc) = inst.borrow().native_data.clone()
                    {
                        let g = rc.borrow();
                        if let Some(cs) = g.downcast_ref::<ChartSpecData>() {
                            vm.pending_charts.push(cs.chart.clone());
                        } else if let Some(ur) = g.downcast_ref::<UnifiedReportData>()
                            && let Some(ch) = &ur.chart
                        {
                            vm.pending_charts.push(ch.clone());
                        }
                    }
                    let rendered = vm.py_str(&obj)?;
                    vm.console.push(ConsoleLevel::Info, rendered);
                }
                Ok(PyValue::None)
            }),
        );
    }
    PyValue::Module(m)
}

fn build_ipython_root() -> PyValue {
    let m = PyModule::new("IPython");
    m.borrow_mut()
        .attrs
        .insert("display".to_owned(), build_ipython_display_module());
    PyValue::Module(m)
}

// ==================== scipy.spatial.distance ====================

fn build_scipy_spatial_distance_module() -> PyValue {
    let m = PyModule::new("scipy.spatial.distance");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "cosine".to_owned(),
            PyValue::native_fn("scipy.spatial.distance.cosine", |vm, args, _| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "cosine() requires 2 vector arguments",
                    ));
                }
                let u = extract_floats(vm, &args[0], "cosine")?;
                let v = extract_floats(vm, &args[1], "cosine")?;
                let dist = 1.0 - cosine_similarity(&u, &v);
                Ok(PyValue::Float(dist))
            }),
        );
        attrs.attrs.insert(
            "euclidean".to_owned(),
            PyValue::native_fn("scipy.spatial.distance.euclidean", |vm, args, _| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "euclidean() requires 2 vector arguments",
                    ));
                }
                let u = extract_floats(vm, &args[0], "euclidean")?;
                let v = extract_floats(vm, &args[1], "euclidean")?;
                Ok(PyValue::Float(l2_distance(&u, &v)))
            }),
        );
    }
    PyValue::Module(m)
}

fn build_scipy_spatial_pkg() -> PyValue {
    let m = PyModule::new("scipy.spatial");
    m.borrow_mut()
        .attrs
        .insert("distance".to_owned(), build_scipy_spatial_distance_module());
    PyValue::Module(m)
}

fn build_scipy_root() -> PyValue {
    let m = PyModule::new("scipy");
    m.borrow_mut()
        .attrs
        .insert("spatial".to_owned(), build_scipy_spatial_pkg());
    PyValue::Module(m)
}
