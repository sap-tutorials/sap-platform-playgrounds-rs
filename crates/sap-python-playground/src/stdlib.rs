//! Pure-Rust Python 3 standard library modules for the WASM sandbox.

use crate::value::{PyClass, PyException, PyInstance, PyModule, PyValue, dict_get, dict_set};
use crate::vm::Vm;
use regex::Regex;
use sap_playground_core::ConsoleLevel;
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
        "os" => Some(build_os_module(Rc::clone(&vm.env_vars))),
        "os.path" => Some(build_os_path_module()),
        "collections" => Some(build_collections_module()),
        "statistics" => Some(build_statistics_module()),
        "sys" => Some(build_sys_module()),
        "io" => Some(build_io_module()),
        "logging" => Some(build_logging_module()),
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

fn build_os_path_module() -> PyValue {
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
    }
    PyValue::Module(m)
}

fn build_os_module(env_vars: Rc<RefCell<Vec<(PyValue, PyValue)>>>) -> PyValue {
    let m = PyModule::new("os");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("environ".to_owned(), PyValue::Dict(Rc::clone(&env_vars)));
        attrs
            .attrs
            .insert("path".to_owned(), build_os_path_module());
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
