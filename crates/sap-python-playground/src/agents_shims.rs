//! Pure-Rust SAP Generative AI Hub Orchestration & Code-Based AI Agent educational shims:
//! - `gen_ai_hub.orchestration` (+ `gen_ai_hub.orchestration.models.*`, `.service`)
//! - `langchain.text_splitter` / `langchain_text_splitters`
//! - `crewai` / `crewai.tools` (`Agent`, `Task`, `Crew`, `@tool`)
//! - `langgraph.graph` (`StateGraph`, `START`, `END`)
//! - `litellm` (`completion`)
//! - `sap_rpt_1` / `sap.ai.rpt1` (`RPT1Client`)
//! - `a2a` (`AgentCard`, `AgentSkill`)

use crate::hana_sql::SqlValue;
use crate::ml_algorithms::{
    DfData, extract_df_data, make_dataframe_class, make_dataframe_instance,
};
use crate::value::{PyClass, PyException, PyInstance, PyModule, PyValue, dict_get, dict_set};
use crate::vm::Vm;
use sap_playground_core::{
    ConsoleLevel, deterministic_embedding, evaluate_content_filter, mask_pii,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

const MAX_LANGGRAPH_STEPS: usize = 64;

fn make_obj(cls_name: &str, fields: Vec<(&str, PyValue)>) -> PyValue {
    let cls = PyClass::new(cls_name, Vec::new());
    let inst = PyInstance::instantiate(cls);
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        for (k, v) in fields {
            b.attrs.insert(k.to_owned(), v);
        }
    }
    inst
}

fn get_inst_attr(val: &PyValue, attr: &str) -> Option<PyValue> {
    if let PyValue::Instance(i) = val {
        i.borrow().attrs.get(attr).cloned()
    } else {
        None
    }
}

fn get_inst_str(val: &PyValue, attr: &str) -> Option<String> {
    get_inst_attr(val, attr)
        .filter(|v| !matches!(v, PyValue::None))
        .map(|v| v.to_str_basic())
}

// ==================== gen_ai_hub.orchestration ====================

fn make_simple_model_class(
    name: &'static str,
    pos_fields: &'static [&'static str],
    defaults: &'static [(&'static str, &'static str)],
) -> Rc<PyClass> {
    let cls = PyClass::new(name, Vec::new());
    {
        let c = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn(format!("{name}.__new__"), move |_, args, kwargs| {
                let inst = PyInstance::instantiate(Rc::clone(&c));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    for (dk, dv) in defaults {
                        b.attrs
                            .insert((*dk).to_owned(), PyValue::Str((*dv).to_owned()));
                    }
                    for (idx, field) in pos_fields.iter().enumerate() {
                        if let Some(v) = args.get(idx + 1) {
                            b.attrs.insert((*field).to_owned(), v.clone());
                        }
                    }
                    for (k, v) in kwargs {
                        b.attrs.insert(k, v);
                    }
                }
                Ok(inst)
            }),
        );
    }
    cls
}

fn render_template_text(text: &str, values: &BTreeMap<String, String>) -> String {
    let mut out = text.to_owned();
    for (k, v) in values {
        out = out.replace(&format!("{{{{?{k}}}}}"), v);
        out = out.replace(&format!("{{{{{k}}}}}"), v);
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

fn collect_template_values(
    vm: &mut Vm<'_>,
    val: Option<&PyValue>,
) -> Result<BTreeMap<String, String>, PyException> {
    let mut map = BTreeMap::new();
    let Some(v) = val else {
        return Ok(map);
    };
    match v {
        PyValue::None => {}
        PyValue::Dict(d) => {
            for (k, val) in d.borrow().iter() {
                map.insert(k.to_str_basic(), val.to_str_basic());
            }
        }
        other => {
            for item in vm.to_iterable_vec(other)? {
                if let Some(name) = get_inst_str(&item, "name") {
                    let val_s = get_inst_str(&item, "value").unwrap_or_default();
                    map.insert(name, val_s);
                } else if let PyValue::Dict(d) = item {
                    let entries = d.borrow();
                    if let Some(n) = dict_get(&entries, &PyValue::Str("name".to_owned())) {
                        let val_s = dict_get(&entries, &PyValue::Str("value".to_owned()))
                            .map(|x| x.to_str_basic())
                            .unwrap_or_default();
                        map.insert(n.to_str_basic(), val_s);
                    }
                }
            }
        }
    }
    Ok(map)
}

fn extract_masking_entities(vm: &mut Vm<'_>, masking: &PyValue) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ents) = get_inst_attr(masking, "entities")
        && let Ok(items) = vm.to_iterable_vec(&ents)
    {
        for it in items {
            if let Some(s) = get_inst_str(&it, "type").or_else(|| get_inst_str(&it, "value")) {
                out.push(s);
            } else {
                out.push(it.to_str_basic());
            }
        }
    }
    for prov_attr in ["providers", "masking_providers"] {
        if let Some(providers) = get_inst_attr(masking, prov_attr)
            && let Ok(plist) = vm.to_iterable_vec(&providers)
        {
            for p in plist {
                out.extend(extract_masking_entities(vm, &p));
            }
        }
    }
    out
}

fn extract_filter_threshold(vm: &mut Vm<'_>, cf: &PyValue) -> u8 {
    if let Some(t) = get_inst_attr(cf, "threshold")
        .or_else(|| get_inst_attr(cf, "violence"))
        .or_else(|| get_inst_attr(cf, "hate"))
        .or_else(|| get_inst_attr(cf, "self_harm"))
        .and_then(|v| v.as_int())
    {
        return t.clamp(0, 6) as u8;
    }
    if let Some(inp) = get_inst_attr(cf, "input").filter(|v| !matches!(v, PyValue::None)) {
        return extract_filter_threshold(vm, &inp);
    }
    if let Some(flist_v) = get_inst_attr(cf, "filters")
        && let Ok(flist) = vm.to_iterable_vec(&flist_v)
        && let Some(first) = flist.first()
    {
        return extract_filter_threshold(vm, first);
    }
    2
}

fn run_orchestration_pipeline(
    vm: &mut Vm<'_>,
    args: Vec<PyValue>,
    kwargs: BTreeMap<String, PyValue>,
) -> Result<PyValue, PyException> {
    let self_val = args.first().cloned().unwrap_or(PyValue::None);
    let config = kwargs
        .get("config")
        .or_else(|| args.get(1))
        .cloned()
        .or_else(|| get_inst_attr(&self_val, "config"))
        .ok_or_else(|| {
            PyException::new("TypeError", "OrchestrationService.run() requires 'config'")
        })?;

    let tpl_vals = collect_template_values(
        vm,
        kwargs
            .get("template_values")
            .or_else(|| kwargs.get("placeholder_values"))
            .or_else(|| args.get(2)),
    )?;

    // Support both flat v1 OrchestrationConfig and nested v2 OrchestrationConfig(modules=ModuleConfig(...))
    let modules_cfg = get_inst_attr(&config, "modules").filter(|v| !matches!(v, PyValue::None));
    let prompt_tpl_mod = modules_cfg
        .as_ref()
        .and_then(|m| get_inst_attr(m, "prompt_templating"))
        .or_else(|| get_inst_attr(&config, "prompt_templating"))
        .filter(|v| !matches!(v, PyValue::None));

    let template_obj = get_inst_attr(&config, "template")
        .or_else(|| {
            prompt_tpl_mod
                .as_ref()
                .and_then(|pt| get_inst_attr(pt, "prompt"))
        })
        .or_else(|| {
            modules_cfg
                .as_ref()
                .and_then(|m| get_inst_attr(m, "prompt_template"))
        })
        .or_else(|| prompt_tpl_mod.clone())
        .filter(|v| !matches!(v, PyValue::None));

    // 1. Render template messages
    let mut messages: Vec<(String, String)> = Vec::new();
    if let Some(tpl) = &template_obj {
        let msgs_opt = get_inst_attr(tpl, "messages").or_else(|| get_inst_attr(tpl, "template"));
        if let Some(msgs_v) = msgs_opt {
            for m in vm.to_iterable_vec(&msgs_v)? {
                let (role, raw_content) = match &m {
                    PyValue::Dict(d) => {
                        let e = d.borrow();
                        let r = dict_get(&e, &PyValue::Str("role".to_owned()))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "user".to_owned());
                        let c = dict_get(&e, &PyValue::Str("content".to_owned()))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_default();
                        (r, c)
                    }
                    _ => (
                        get_inst_str(&m, "role").unwrap_or_else(|| "user".to_owned()),
                        get_inst_str(&m, "content").unwrap_or_else(|| m.to_str_basic()),
                    ),
                };
                messages.push((role, render_template_text(&raw_content, &tpl_vals)));
            }
        }
    }
    if messages.is_empty() {
        let fallback = tpl_vals
            .values()
            .next()
            .cloned()
            .unwrap_or_else(|| "SAP Business AI Platform orchestration query".to_owned());
        messages.push(("user".to_owned(), fallback));
    }

    // 2. Data Masking (via sap_playground_core::mask_pii)
    let mut all_masked_entities: Vec<PyValue> = Vec::new();
    let mut masked_user_text = messages
        .iter()
        .rev()
        .find(|(r, _)| r == "user")
        .map(|(_, c)| c.clone())
        .unwrap_or_default();

    let masking_cfg = get_inst_attr(&config, "data_masking")
        .or_else(|| get_inst_attr(&config, "masking"))
        .or_else(|| {
            modules_cfg
                .as_ref()
                .and_then(|m| get_inst_attr(m, "masking"))
        })
        .filter(|v| !matches!(v, PyValue::None));

    let input_masking_obj = if let Some(masking) = masking_cfg {
        let enabled = extract_masking_entities(vm, &masking);
        for (role, content) in &mut messages {
            let res = mask_pii(content, &enabled);
            *content = res.masked_text.clone();
            if role == "user" {
                masked_user_text = res.masked_text.clone();
            }
            for ent in res.entities {
                all_masked_entities.push(PyValue::dict(vec![
                    (PyValue::Str("kind".to_owned()), PyValue::Str(ent.kind)),
                    (
                        PyValue::Str("placeholder".to_owned()),
                        PyValue::Str(ent.placeholder),
                    ),
                    (
                        PyValue::Str("original_len".to_owned()),
                        PyValue::Int(ent.original_len as i64),
                    ),
                ]));
            }
        }
        let msg_summary = if all_masked_entities.is_empty() {
            "No PII detected".to_owned()
        } else {
            format!(
                "Masked {} PII entit{} via SAP Data Privacy Integration",
                all_masked_entities.len(),
                if all_masked_entities.len() == 1 {
                    "y"
                } else {
                    "ies"
                }
            )
        };
        let masked_tpl: Vec<PyValue> = messages
            .iter()
            .map(|(r, c)| {
                PyValue::dict(vec![
                    (PyValue::Str("role".to_owned()), PyValue::Str(r.clone())),
                    (PyValue::Str("content".to_owned()), PyValue::Str(c.clone())),
                ])
            })
            .collect();
        make_obj(
            "InputMaskingResult",
            vec![
                ("message", PyValue::Str(msg_summary)),
                ("masked_text", PyValue::Str(masked_user_text.clone())),
                ("entities", PyValue::list(all_masked_entities.clone())),
                (
                    "data",
                    PyValue::dict(vec![
                        (
                            PyValue::Str("masked_template".to_owned()),
                            PyValue::list(masked_tpl),
                        ),
                        (
                            PyValue::Str("masked_text".to_owned()),
                            PyValue::Str(masked_user_text.clone()),
                        ),
                        (
                            PyValue::Str("entities".to_owned()),
                            PyValue::list(all_masked_entities),
                        ),
                    ]),
                ),
            ],
        )
    } else {
        PyValue::None
    };

    // 3. Content Filter (via sap_playground_core::evaluate_content_filter)
    let mut blocked_violations: Vec<String> = Vec::new();
    let filtering_cfg = get_inst_attr(&config, "content_filter")
        .or_else(|| get_inst_attr(&config, "input_filters"))
        .or_else(|| get_inst_attr(&config, "filtering"))
        .or_else(|| {
            modules_cfg
                .as_ref()
                .and_then(|m| get_inst_attr(m, "filtering"))
        })
        .filter(|v| !matches!(v, PyValue::None));

    let input_filtering_obj = if let Some(cf) = filtering_cfg {
        let threshold = extract_filter_threshold(vm, &cf);
        let combined: String = messages
            .iter()
            .map(|(_, c)| c.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let (passed, violations) = evaluate_content_filter(&combined, threshold);
        blocked_violations = violations.clone();
        let viol_py = PyValue::list(violations.into_iter().map(PyValue::Str).collect());
        make_obj(
            "ContentFilterResult",
            vec![
                ("passed", PyValue::Bool(passed)),
                ("violations", viol_py.clone()),
                (
                    "data",
                    PyValue::dict(vec![
                        (PyValue::Str("passed".to_owned()), PyValue::Bool(passed)),
                        (PyValue::Str("violations".to_owned()), viol_py),
                    ]),
                ),
            ],
        )
    } else {
        PyValue::None
    };

    // 4. Grounding Module (queries SAP_DOCS_VECTORS in vm.hana)
    let mut grounded_docs: Vec<(String, String, f64)> = Vec::new();
    let grounding_cfg = get_inst_attr(&config, "grounding")
        .or_else(|| {
            modules_cfg
                .as_ref()
                .and_then(|m| get_inst_attr(m, "grounding"))
        })
        .filter(|v| !matches!(v, PyValue::None));

    let grounding_obj = if let Some(gm) = grounding_cfg {
        let top_k = get_inst_attr(&gm, "top_k")
            .and_then(|v| v.as_int())
            .unwrap_or(2)
            .clamp(1, 10) as usize;
        let query_vec = deterministic_embedding(&masked_user_text);
        let sql = format!(
            "SELECT TITLE, CONTENT, COSINE_SIMILARITY(EMBEDDING, TO_REAL_VECTOR(?)) AS SCORE \
             FROM SAP_DOCS_VECTORS ORDER BY SCORE DESC LIMIT {top_k}"
        );
        if let Ok(res) = vm
            .hana
            .borrow_mut()
            .execute(&sql, &[SqlValue::Vector(query_vec)])
        {
            for row in res.rows {
                let title = row.first().map(SqlValue::display_str).unwrap_or_default();
                let content = row.get(1).map(SqlValue::display_str).unwrap_or_default();
                let score = row.get(2).and_then(SqlValue::as_f64).unwrap_or(0.0);
                grounded_docs.push((title, content, score));
            }
        }
        let docs_py: Vec<PyValue> = grounded_docs
            .iter()
            .map(|(t, c, s)| {
                PyValue::dict(vec![
                    (PyValue::Str("title".to_owned()), PyValue::Str(t.clone())),
                    (PyValue::Str("content".to_owned()), PyValue::Str(c.clone())),
                    (
                        PyValue::Str("score".to_owned()),
                        PyValue::Float((*s * 1000.0).round() / 1000.0),
                    ),
                ])
            })
            .collect();
        let context_str = grounded_docs
            .iter()
            .map(|(t, c, s)| format!("{t}: {c} (score={s:.3})"))
            .collect::<Vec<_>>()
            .join(" | ");
        make_obj(
            "GroundingResult",
            vec![
                ("documents", PyValue::list(docs_py.clone())),
                (
                    "data",
                    PyValue::dict(vec![
                        (
                            PyValue::Str("grounding_result".to_owned()),
                            PyValue::Str(context_str),
                        ),
                        (PyValue::Str("documents".to_owned()), PyValue::list(docs_py)),
                    ]),
                ),
            ],
        )
    } else {
        PyValue::None
    };

    // 5. Generate Orchestration response
    let llm_obj = get_inst_attr(&config, "llm")
        .or_else(|| modules_cfg.as_ref().and_then(|m| get_inst_attr(m, "llm")))
        .or_else(|| {
            prompt_tpl_mod
                .as_ref()
                .and_then(|pt| get_inst_attr(pt, "model"))
        });
    let model_name = llm_obj
        .and_then(|l| get_inst_str(&l, "name"))
        .unwrap_or_else(|| "gpt-4o".to_owned());

    let (content, finish_reason) = if !blocked_violations.is_empty() {
        (
            format!(
                "[Blocked by SAP Generative AI Hub ContentFilter: {}]",
                blocked_violations.join(", ")
            ),
            "content_filter".to_owned(),
        )
    } else if !grounded_docs.is_empty() {
        let cites = grounded_docs
            .iter()
            .map(|(t, c, _)| format!("{t} ({c})"))
            .collect::<Vec<_>>()
            .join("; ");
        (
            format!(
                "[SAP Generative AI Hub Orchestration ({model_name})] Grounded response for \"{masked_user_text}\": Using SAP HANA Cloud Vector Engine grounding ({cites}) on SAP AI Core."
            ),
            "stop".to_owned(),
        )
    } else {
        (
            format!(
                "[SAP Generative AI Hub Orchestration ({model_name})] Processed prompt: \"{masked_user_text}\" safely via SAP Business AI Platform orchestration."
            ),
            "stop".to_owned(),
        )
    };

    let msg_obj = make_obj(
        "OrchestrationMessage",
        vec![
            ("role", PyValue::Str("assistant".to_owned())),
            ("content", PyValue::Str(content.clone())),
        ],
    );
    let choice_obj = make_obj(
        "OrchestrationChoice",
        vec![
            ("index", PyValue::Int(0)),
            ("message", msg_obj),
            ("finish_reason", PyValue::Str(finish_reason)),
        ],
    );
    let prompt_tokens = masked_user_text.split_whitespace().count().max(1) as i64;
    let comp_tokens = content.split_whitespace().count().max(1) as i64;
    let orch_result = make_obj(
        "LLMResult",
        vec![
            ("id", PyValue::Str("orch-sap-genai-hub-001".to_owned())),
            ("model", PyValue::Str(model_name)),
            ("choices", PyValue::list(vec![choice_obj])),
            (
                "usage",
                make_obj(
                    "TokenUsage",
                    vec![
                        ("prompt_tokens", PyValue::Int(prompt_tokens)),
                        ("completion_tokens", PyValue::Int(comp_tokens)),
                        ("total_tokens", PyValue::Int(prompt_tokens + comp_tokens)),
                    ],
                ),
            ),
        ],
    );

    let module_results = make_obj(
        "ModuleResults",
        vec![
            ("input_masking", input_masking_obj),
            ("input_filtering", input_filtering_obj),
            ("grounding", grounding_obj),
            ("llm", orch_result.clone()),
            (
                "templating",
                PyValue::list(
                    messages
                        .into_iter()
                        .map(|(r, c)| {
                            PyValue::dict(vec![
                                (PyValue::Str("role".to_owned()), PyValue::Str(r)),
                                (PyValue::Str("content".to_owned()), PyValue::Str(c)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ],
    );

    let resp_cls = PyClass::new("OrchestrationResponse", Vec::new());
    let content_for_get = content;
    resp_cls.attrs.borrow_mut().insert(
        "get_content".to_owned(),
        PyValue::native_fn("OrchestrationResponse.get_content", move |_, _, _| {
            Ok(PyValue::Str(content_for_get.clone()))
        }),
    );
    let resp_inst = PyInstance::instantiate(resp_cls);
    if let PyValue::Instance(i) = &resp_inst {
        let mut b = i.borrow_mut();
        b.attrs
            .insert("orchestration_result".to_owned(), orch_result.clone());
        b.attrs.insert("final_result".to_owned(), orch_result);
        b.attrs.insert("module_results".to_owned(), module_results);
    }
    Ok(resp_inst)
}

fn make_orchestration_service_class() -> Rc<PyClass> {
    let service_cls = PyClass::new("OrchestrationService", Vec::new());
    {
        let sc = Rc::clone(&service_cls);
        let mut attrs = service_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("OrchestrationService.__new__", move |_, args, kwargs| {
                let inst = PyInstance::instantiate(Rc::clone(&sc));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    if let Some(url) = args.get(1).or_else(|| kwargs.get("api_url")) {
                        b.attrs.insert("api_url".to_owned(), url.clone());
                    }
                    if let Some(cfg) = args.get(2).or_else(|| kwargs.get("config")) {
                        b.attrs.insert("config".to_owned(), cfg.clone());
                    }
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "run".to_owned(),
            PyValue::native_fn("OrchestrationService.run", run_orchestration_pipeline),
        );
        attrs.insert(
            "stream".to_owned(),
            PyValue::native_fn("OrchestrationService.stream", |vm, args, kwargs| {
                let resp = run_orchestration_pipeline(vm, args, kwargs)?;
                Ok(PyValue::list(vec![resp]))
            }),
        );
    }
    service_cls
}

pub(crate) fn build_gen_ai_hub_orchestration_modules() -> BTreeMap<String, PyValue> {
    let sys_msg_cls = make_simple_model_class("SystemMessage", &["content"], &[("role", "system")]);
    let user_msg_cls = make_simple_model_class("UserMessage", &["content"], &[("role", "user")]);
    let tpl_val_cls = make_simple_model_class("TemplateValue", &["name", "value"], &[]);
    let template_cls = make_simple_model_class("Template", &["messages", "defaults"], &[]);
    let llm_cls = make_simple_model_class(
        "LLM",
        &["name", "version", "parameters"],
        &[("name", "gpt-4o"), ("version", "latest")],
    );
    let data_masking_cls = make_simple_model_class("DataMasking", &["providers", "entities"], &[]);
    let dpi_cls = make_simple_model_class(
        "SAPDataPrivacyIntegration",
        &["method", "entities"],
        &[("method", "anonymization")],
    );
    let profile_entity_cls = make_simple_model_class("ProfileEntity", &["type"], &[]);
    let content_filter_cls = make_simple_model_class(
        "ContentFilter",
        &["threshold", "type"],
        &[("type", "azure")],
    );
    let azure_filter_cls = make_simple_model_class(
        "AzureContentFilter",
        &["hate", "violence", "self_harm"],
        &[],
    );
    let grounding_cls = make_simple_model_class(
        "GroundingModule",
        &["type", "config", "top_k"],
        &[("type", "document_grounding_service")],
    );
    let grounding_cfg_cls = make_simple_model_class(
        "DocumentGroundingServiceConfig",
        &["filters", "placeholders"],
        &[],
    );
    let config_cls = make_simple_model_class(
        "OrchestrationConfig",
        &[
            "template",
            "llm",
            "data_masking",
            "content_filter",
            "grounding",
        ],
        &[],
    );

    let service_cls = make_orchestration_service_class();

    // Build all submodule hierarchy variants
    let m_service = PyModule::new("gen_ai_hub.orchestration.service");
    m_service.borrow_mut().attrs.insert(
        "OrchestrationService".to_owned(),
        PyValue::Class(Rc::clone(&service_cls)),
    );

    let m_config = PyModule::new("gen_ai_hub.orchestration.models.config");
    m_config.borrow_mut().attrs.insert(
        "OrchestrationConfig".to_owned(),
        PyValue::Class(Rc::clone(&config_cls)),
    );

    let m_template = PyModule::new("gen_ai_hub.orchestration.models.template");
    {
        let mut a = m_template.borrow_mut();
        a.attrs.insert(
            "Template".to_owned(),
            PyValue::Class(Rc::clone(&template_cls)),
        );
        a.attrs.insert(
            "TemplateValue".to_owned(),
            PyValue::Class(Rc::clone(&tpl_val_cls)),
        );
    }

    let m_message = PyModule::new("gen_ai_hub.orchestration.models.message");
    {
        let mut a = m_message.borrow_mut();
        a.attrs.insert(
            "SystemMessage".to_owned(),
            PyValue::Class(Rc::clone(&sys_msg_cls)),
        );
        a.attrs.insert(
            "UserMessage".to_owned(),
            PyValue::Class(Rc::clone(&user_msg_cls)),
        );
    }

    let m_llm = PyModule::new("gen_ai_hub.orchestration.models.llm");
    m_llm
        .borrow_mut()
        .attrs
        .insert("LLM".to_owned(), PyValue::Class(Rc::clone(&llm_cls)));

    let m_masking = PyModule::new("gen_ai_hub.orchestration.models.data_masking");
    {
        let mut a = m_masking.borrow_mut();
        a.attrs.insert(
            "DataMasking".to_owned(),
            PyValue::Class(Rc::clone(&data_masking_cls)),
        );
        a.attrs.insert(
            "SAPDataPrivacyIntegration".to_owned(),
            PyValue::Class(Rc::clone(&dpi_cls)),
        );
        a.attrs.insert(
            "ProfileEntity".to_owned(),
            PyValue::Class(Rc::clone(&profile_entity_cls)),
        );
    }

    let m_filtering = PyModule::new("gen_ai_hub.orchestration.models.content_filtering");
    {
        let mut a = m_filtering.borrow_mut();
        a.attrs.insert(
            "ContentFilter".to_owned(),
            PyValue::Class(Rc::clone(&content_filter_cls)),
        );
        a.attrs.insert(
            "AzureContentFilter".to_owned(),
            PyValue::Class(Rc::clone(&azure_filter_cls)),
        );
    }

    let m_grounding = PyModule::new("gen_ai_hub.orchestration.models.grounding");
    {
        let mut a = m_grounding.borrow_mut();
        a.attrs.insert(
            "GroundingModule".to_owned(),
            PyValue::Class(Rc::clone(&grounding_cls)),
        );
        a.attrs.insert(
            "DocumentGroundingServiceConfig".to_owned(),
            PyValue::Class(Rc::clone(&grounding_cfg_cls)),
        );
    }

    let m_models = PyModule::new("gen_ai_hub.orchestration.models");
    {
        let mut a = m_models.borrow_mut();
        a.attrs
            .insert("config".to_owned(), PyValue::Module(Rc::clone(&m_config)));
        a.attrs.insert(
            "template".to_owned(),
            PyValue::Module(Rc::clone(&m_template)),
        );
        a.attrs
            .insert("message".to_owned(), PyValue::Module(Rc::clone(&m_message)));
        a.attrs
            .insert("llm".to_owned(), PyValue::Module(Rc::clone(&m_llm)));
        a.attrs.insert(
            "data_masking".to_owned(),
            PyValue::Module(Rc::clone(&m_masking)),
        );
        a.attrs.insert(
            "content_filtering".to_owned(),
            PyValue::Module(Rc::clone(&m_filtering)),
        );
        a.attrs.insert(
            "grounding".to_owned(),
            PyValue::Module(Rc::clone(&m_grounding)),
        );
        // Re-export classes directly on models too
        a.attrs.insert(
            "OrchestrationConfig".to_owned(),
            PyValue::Class(Rc::clone(&config_cls)),
        );
        a.attrs.insert(
            "Template".to_owned(),
            PyValue::Class(Rc::clone(&template_cls)),
        );
        a.attrs.insert(
            "TemplateValue".to_owned(),
            PyValue::Class(Rc::clone(&tpl_val_cls)),
        );
        a.attrs.insert(
            "SystemMessage".to_owned(),
            PyValue::Class(Rc::clone(&sys_msg_cls)),
        );
        a.attrs.insert(
            "UserMessage".to_owned(),
            PyValue::Class(Rc::clone(&user_msg_cls)),
        );
        a.attrs
            .insert("LLM".to_owned(), PyValue::Class(Rc::clone(&llm_cls)));
        a.attrs.insert(
            "DataMasking".to_owned(),
            PyValue::Class(Rc::clone(&data_masking_cls)),
        );
        a.attrs.insert(
            "SAPDataPrivacyIntegration".to_owned(),
            PyValue::Class(Rc::clone(&dpi_cls)),
        );
        a.attrs.insert(
            "ContentFilter".to_owned(),
            PyValue::Class(Rc::clone(&content_filter_cls)),
        );
        a.attrs.insert(
            "GroundingModule".to_owned(),
            PyValue::Class(Rc::clone(&grounding_cls)),
        );
    }

    let m_root = PyModule::new("gen_ai_hub.orchestration");
    {
        let mut a = m_root.borrow_mut();
        a.attrs
            .insert("service".to_owned(), PyValue::Module(Rc::clone(&m_service)));
        a.attrs
            .insert("models".to_owned(), PyValue::Module(Rc::clone(&m_models)));
        a.attrs.insert(
            "OrchestrationService".to_owned(),
            PyValue::Class(service_cls),
        );
        a.attrs
            .insert("OrchestrationConfig".to_owned(), PyValue::Class(config_cls));
        a.attrs
            .insert("Template".to_owned(), PyValue::Class(template_cls));
        a.attrs
            .insert("TemplateValue".to_owned(), PyValue::Class(tpl_val_cls));
        a.attrs
            .insert("SystemMessage".to_owned(), PyValue::Class(sys_msg_cls));
        a.attrs
            .insert("UserMessage".to_owned(), PyValue::Class(user_msg_cls));
        a.attrs.insert("LLM".to_owned(), PyValue::Class(llm_cls));
        a.attrs
            .insert("DataMasking".to_owned(), PyValue::Class(data_masking_cls));
        a.attrs.insert(
            "SAPDataPrivacyIntegration".to_owned(),
            PyValue::Class(dpi_cls),
        );
        a.attrs.insert(
            "ProfileEntity".to_owned(),
            PyValue::Class(profile_entity_cls),
        );
        a.attrs.insert(
            "ContentFilter".to_owned(),
            PyValue::Class(content_filter_cls),
        );
        a.attrs.insert(
            "AzureContentFilter".to_owned(),
            PyValue::Class(azure_filter_cls),
        );
        a.attrs
            .insert("GroundingModule".to_owned(), PyValue::Class(grounding_cls));
        a.attrs.insert(
            "DocumentGroundingServiceConfig".to_owned(),
            PyValue::Class(grounding_cfg_cls),
        );
    }

    let mut map = BTreeMap::new();
    map.insert(
        "gen_ai_hub.orchestration".to_owned(),
        PyValue::Module(m_root),
    );
    map.insert(
        "gen_ai_hub.orchestration.service".to_owned(),
        PyValue::Module(m_service),
    );
    map.insert(
        "gen_ai_hub.orchestration.models".to_owned(),
        PyValue::Module(m_models),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.config".to_owned(),
        PyValue::Module(m_config),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.template".to_owned(),
        PyValue::Module(m_template),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.message".to_owned(),
        PyValue::Module(m_message),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.llm".to_owned(),
        PyValue::Module(m_llm),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.data_masking".to_owned(),
        PyValue::Module(m_masking),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.content_filtering".to_owned(),
        PyValue::Module(m_filtering),
    );
    map.insert(
        "gen_ai_hub.orchestration.models.grounding".to_owned(),
        PyValue::Module(m_grounding),
    );
    map
}

// ==================== gen_ai_hub.orchestration_v2 ====================

pub(crate) fn build_gen_ai_hub_orchestration_v2_modules() -> BTreeMap<String, PyValue> {
    let service_cls = make_orchestration_service_class();

    // models.config
    let module_cfg_cls = make_simple_model_class(
        "ModuleConfig",
        &[
            "prompt_templating",
            "llm",
            "filtering",
            "masking",
            "grounding",
        ],
        &[],
    );
    let config_cls = make_simple_model_class(
        "OrchestrationConfig",
        &["modules", "stream", "template", "llm"],
        &[],
    );
    let prompt_templating_cls =
        make_simple_model_class("PromptTemplatingModule", &["prompt", "model"], &[]);

    // models.llm_model_details
    let llm_details_cls = make_simple_model_class(
        "LLMModelDetails",
        &["name", "version", "params", "timeout", "max_retries"],
        &[("name", "gpt-4o"), ("version", "latest")],
    );

    // models.template
    let sys_msg_cls = make_simple_model_class("SystemMessage", &["content"], &[("role", "system")]);
    let dev_msg_cls =
        make_simple_model_class("DeveloperMessage", &["content"], &[("role", "developer")]);
    let user_msg_cls = make_simple_model_class("UserMessage", &["content"], &[("role", "user")]);
    let asst_msg_cls =
        make_simple_model_class("AssistantMessage", &["content"], &[("role", "assistant")]);
    let prompt_tpl_cls = make_simple_model_class("PromptTemplate", &["template", "defaults"], &[]);
    let tpl_cls = make_simple_model_class("Template", &["messages", "defaults"], &[]);
    let tpl_val_cls = make_simple_model_class("TemplateValue", &["name", "value"], &[]);

    // models.content_filtering
    let content_filter_cls = make_simple_model_class(
        "ContentFilter",
        &["threshold", "type"],
        &[("type", "azure_content_safety")],
    );
    let azure_cs_cls = make_simple_model_class(
        "AzureContentSafetyFilter",
        &["hate", "self_harm", "sexual", "violence"],
        &[],
    );
    let llama_guard_cls = make_simple_model_class("LlamaGuard38BFilter", &["categories"], &[]);
    let input_filt_cls = make_simple_model_class("InputFilteringConfig", &["filters"], &[]);
    let output_filt_cls = make_simple_model_class("OutputFilteringConfig", &["filters"], &[]);
    let filtering_cfg_cls = make_simple_model_class("FilteringConfig", &["input", "output"], &[]);
    let azure_thresh_cls = PyClass::new("AzureThreshold", Vec::new());
    {
        let mut a = azure_thresh_cls.attrs.borrow_mut();
        a.insert("ALLOW_SAFE".to_owned(), PyValue::Int(0));
        a.insert("ALLOW_SAFE_LOW".to_owned(), PyValue::Int(2));
        a.insert("ALLOW_SAFE_LOW_MEDIUM".to_owned(), PyValue::Int(4));
        a.insert("ALLOW_ALL".to_owned(), PyValue::Int(6));
    }

    // models.grounding
    let grounding_cfg_cls = make_simple_model_class(
        "GroundingConfig",
        &["type", "config", "top_k"],
        &[("type", "document_grounding_service")],
    );
    let grounding_mod_cls = make_simple_model_class(
        "GroundingModule",
        &["type", "config", "top_k"],
        &[("type", "document_grounding_service")],
    );
    let doc_ground_filter_cls = make_simple_model_class(
        "DocumentGroundingFilter",
        &[
            "id",
            "data_repository_type",
            "data_repositories",
            "search_config",
        ],
        &[("data_repository_type", "vector")],
    );
    let ground_search_cfg_cls = make_simple_model_class(
        "GroundingFilterSearchConfiguration",
        &["max_chunk_count"],
        &[],
    );
    let data_repo_type_cls = PyClass::new("DataRepositoryType", Vec::new());
    {
        let mut a = data_repo_type_cls.attrs.borrow_mut();
        a.insert("VECTOR".to_owned(), PyValue::Str("vector".to_owned()));
        a.insert(
            "HELP_SAP_COM".to_owned(),
            PyValue::Str("help.sap.com".to_owned()),
        );
    }

    // models.masking
    let masking_cfg_cls =
        make_simple_model_class("MaskingConfig", &["masking_providers", "entities"], &[]);
    let dpi_cfg_cls = make_simple_model_class(
        "DPIConfig",
        &["method", "entities"],
        &[("method", "anonymization")],
    );
    let dpi_entity_cls =
        make_simple_model_class("DPIEntityConfig", &["type", "replacement_strategy"], &[]);
    let dpi_entities_cls = PyClass::new("DPIEntities", Vec::new());
    {
        let mut a = dpi_entities_cls.attrs.borrow_mut();
        a.insert("EMAIL".to_owned(), PyValue::Str("email".to_owned()));
        a.insert("PHONE".to_owned(), PyValue::Str("phone".to_owned()));
        a.insert("PERSON".to_owned(), PyValue::Str("person".to_owned()));
        a.insert(
            "CREDIT_CARD".to_owned(),
            PyValue::Str("credit_card".to_owned()),
        );
    }
    let dpi_method_cls = PyClass::new("DPIMethod", Vec::new());
    {
        let mut a = dpi_method_cls.attrs.borrow_mut();
        a.insert(
            "ANONYMIZATION".to_owned(),
            PyValue::Str("anonymization".to_owned()),
        );
        a.insert(
            "PSEUDONYMIZATION".to_owned(),
            PyValue::Str("pseudonymization".to_owned()),
        );
    }

    // models.streaming
    let stream_opts_cls =
        make_simple_model_class("StreamOptions", &["global", "output_filtering"], &[]);
    let chunk_stream_cls = make_simple_model_class("ChunkStreamingOptions", &["chunk_size"], &[]);

    // Build submodules
    let m_service = PyModule::new("gen_ai_hub.orchestration_v2.service");
    m_service.borrow_mut().attrs.insert(
        "OrchestrationService".to_owned(),
        PyValue::Class(Rc::clone(&service_cls)),
    );

    let m_config = PyModule::new("gen_ai_hub.orchestration_v2.models.config");
    {
        let mut a = m_config.borrow_mut();
        a.attrs.insert(
            "OrchestrationConfig".to_owned(),
            PyValue::Class(Rc::clone(&config_cls)),
        );
        a.attrs.insert(
            "ModuleConfig".to_owned(),
            PyValue::Class(Rc::clone(&module_cfg_cls)),
        );
        a.attrs.insert(
            "PromptTemplatingModule".to_owned(),
            PyValue::Class(Rc::clone(&prompt_templating_cls)),
        );
    }

    let m_llm = PyModule::new("gen_ai_hub.orchestration_v2.models.llm_model_details");
    m_llm.borrow_mut().attrs.insert(
        "LLMModelDetails".to_owned(),
        PyValue::Class(Rc::clone(&llm_details_cls)),
    );

    let m_template = PyModule::new("gen_ai_hub.orchestration_v2.models.template");
    {
        let mut a = m_template.borrow_mut();
        a.attrs.insert(
            "PromptTemplate".to_owned(),
            PyValue::Class(Rc::clone(&prompt_tpl_cls)),
        );
        a.attrs
            .insert("Template".to_owned(), PyValue::Class(Rc::clone(&tpl_cls)));
        a.attrs.insert(
            "TemplateValue".to_owned(),
            PyValue::Class(Rc::clone(&tpl_val_cls)),
        );
        a.attrs.insert(
            "SystemMessage".to_owned(),
            PyValue::Class(Rc::clone(&sys_msg_cls)),
        );
        a.attrs.insert(
            "DeveloperMessage".to_owned(),
            PyValue::Class(Rc::clone(&dev_msg_cls)),
        );
        a.attrs.insert(
            "UserMessage".to_owned(),
            PyValue::Class(Rc::clone(&user_msg_cls)),
        );
        a.attrs.insert(
            "AssistantMessage".to_owned(),
            PyValue::Class(Rc::clone(&asst_msg_cls)),
        );
        a.attrs.insert(
            "PromptTemplatingModule".to_owned(),
            PyValue::Class(Rc::clone(&prompt_templating_cls)),
        );
    }

    let m_filtering = PyModule::new("gen_ai_hub.orchestration_v2.models.content_filtering");
    {
        let mut a = m_filtering.borrow_mut();
        a.attrs.insert(
            "ContentFilter".to_owned(),
            PyValue::Class(Rc::clone(&content_filter_cls)),
        );
        a.attrs.insert(
            "AzureContentSafetyFilter".to_owned(),
            PyValue::Class(Rc::clone(&azure_cs_cls)),
        );
        a.attrs.insert(
            "AzureThreshold".to_owned(),
            PyValue::Class(Rc::clone(&azure_thresh_cls)),
        );
        a.attrs.insert(
            "LlamaGuard38BFilter".to_owned(),
            PyValue::Class(Rc::clone(&llama_guard_cls)),
        );
        a.attrs.insert(
            "InputFilteringConfig".to_owned(),
            PyValue::Class(Rc::clone(&input_filt_cls)),
        );
        a.attrs.insert(
            "OutputFilteringConfig".to_owned(),
            PyValue::Class(Rc::clone(&output_filt_cls)),
        );
        a.attrs.insert(
            "FilteringConfig".to_owned(),
            PyValue::Class(Rc::clone(&filtering_cfg_cls)),
        );
    }

    let m_grounding = PyModule::new("gen_ai_hub.orchestration_v2.models.grounding");
    {
        let mut a = m_grounding.borrow_mut();
        a.attrs.insert(
            "GroundingConfig".to_owned(),
            PyValue::Class(Rc::clone(&grounding_cfg_cls)),
        );
        a.attrs.insert(
            "GroundingModule".to_owned(),
            PyValue::Class(Rc::clone(&grounding_mod_cls)),
        );
        a.attrs.insert(
            "DocumentGroundingFilter".to_owned(),
            PyValue::Class(Rc::clone(&doc_ground_filter_cls)),
        );
        a.attrs.insert(
            "GroundingFilterSearchConfiguration".to_owned(),
            PyValue::Class(Rc::clone(&ground_search_cfg_cls)),
        );
        a.attrs.insert(
            "DataRepositoryType".to_owned(),
            PyValue::Class(Rc::clone(&data_repo_type_cls)),
        );
    }

    let m_masking = PyModule::new("gen_ai_hub.orchestration_v2.models.masking");
    {
        let mut a = m_masking.borrow_mut();
        a.attrs.insert(
            "MaskingConfig".to_owned(),
            PyValue::Class(Rc::clone(&masking_cfg_cls)),
        );
        a.attrs.insert(
            "MaskingModule".to_owned(),
            PyValue::Class(Rc::clone(&masking_cfg_cls)),
        );
        a.attrs.insert(
            "DPIConfig".to_owned(),
            PyValue::Class(Rc::clone(&dpi_cfg_cls)),
        );
        a.attrs.insert(
            "DPIEntityConfig".to_owned(),
            PyValue::Class(Rc::clone(&dpi_entity_cls)),
        );
        a.attrs.insert(
            "DPIEntities".to_owned(),
            PyValue::Class(Rc::clone(&dpi_entities_cls)),
        );
        a.attrs.insert(
            "DPIMethod".to_owned(),
            PyValue::Class(Rc::clone(&dpi_method_cls)),
        );
    }

    let m_streaming = PyModule::new("gen_ai_hub.orchestration_v2.models.streaming");
    {
        let mut a = m_streaming.borrow_mut();
        a.attrs.insert(
            "StreamOptions".to_owned(),
            PyValue::Class(Rc::clone(&stream_opts_cls)),
        );
        a.attrs.insert(
            "ChunkStreamingOptions".to_owned(),
            PyValue::Class(Rc::clone(&chunk_stream_cls)),
        );
    }

    let m_models = PyModule::new("gen_ai_hub.orchestration_v2.models");
    {
        let mut a = m_models.borrow_mut();
        a.attrs
            .insert("config".to_owned(), PyValue::Module(Rc::clone(&m_config)));
        a.attrs.insert(
            "llm_model_details".to_owned(),
            PyValue::Module(Rc::clone(&m_llm)),
        );
        a.attrs.insert(
            "template".to_owned(),
            PyValue::Module(Rc::clone(&m_template)),
        );
        a.attrs.insert(
            "content_filtering".to_owned(),
            PyValue::Module(Rc::clone(&m_filtering)),
        );
        a.attrs.insert(
            "grounding".to_owned(),
            PyValue::Module(Rc::clone(&m_grounding)),
        );
        a.attrs
            .insert("masking".to_owned(), PyValue::Module(Rc::clone(&m_masking)));
        a.attrs.insert(
            "streaming".to_owned(),
            PyValue::Module(Rc::clone(&m_streaming)),
        );
        // Direct re-exports
        a.attrs.insert(
            "OrchestrationConfig".to_owned(),
            PyValue::Class(Rc::clone(&config_cls)),
        );
        a.attrs.insert(
            "ModuleConfig".to_owned(),
            PyValue::Class(Rc::clone(&module_cfg_cls)),
        );
        a.attrs.insert(
            "PromptTemplatingModule".to_owned(),
            PyValue::Class(Rc::clone(&prompt_templating_cls)),
        );
        a.attrs.insert(
            "LLMModelDetails".to_owned(),
            PyValue::Class(Rc::clone(&llm_details_cls)),
        );
        a.attrs.insert(
            "PromptTemplate".to_owned(),
            PyValue::Class(Rc::clone(&prompt_tpl_cls)),
        );
        a.attrs.insert(
            "SystemMessage".to_owned(),
            PyValue::Class(Rc::clone(&sys_msg_cls)),
        );
        a.attrs.insert(
            "UserMessage".to_owned(),
            PyValue::Class(Rc::clone(&user_msg_cls)),
        );
        a.attrs.insert(
            "MaskingConfig".to_owned(),
            PyValue::Class(Rc::clone(&masking_cfg_cls)),
        );
        a.attrs.insert(
            "DPIConfig".to_owned(),
            PyValue::Class(Rc::clone(&dpi_cfg_cls)),
        );
        a.attrs.insert(
            "DPIEntities".to_owned(),
            PyValue::Class(Rc::clone(&dpi_entities_cls)),
        );
        a.attrs.insert(
            "FilteringConfig".to_owned(),
            PyValue::Class(Rc::clone(&filtering_cfg_cls)),
        );
        a.attrs.insert(
            "InputFilteringConfig".to_owned(),
            PyValue::Class(Rc::clone(&input_filt_cls)),
        );
        a.attrs.insert(
            "AzureContentSafetyFilter".to_owned(),
            PyValue::Class(Rc::clone(&azure_cs_cls)),
        );
        a.attrs.insert(
            "GroundingConfig".to_owned(),
            PyValue::Class(Rc::clone(&grounding_cfg_cls)),
        );
        a.attrs.insert(
            "StreamOptions".to_owned(),
            PyValue::Class(Rc::clone(&stream_opts_cls)),
        );
    }

    let m_root = PyModule::new("gen_ai_hub.orchestration_v2");
    {
        let mut a = m_root.borrow_mut();
        a.attrs
            .insert("service".to_owned(), PyValue::Module(Rc::clone(&m_service)));
        a.attrs
            .insert("models".to_owned(), PyValue::Module(Rc::clone(&m_models)));
        a.attrs.insert(
            "OrchestrationService".to_owned(),
            PyValue::Class(service_cls),
        );
        a.attrs
            .insert("OrchestrationConfig".to_owned(), PyValue::Class(config_cls));
        a.attrs
            .insert("ModuleConfig".to_owned(), PyValue::Class(module_cfg_cls));
        a.attrs.insert(
            "PromptTemplatingModule".to_owned(),
            PyValue::Class(prompt_templating_cls),
        );
        a.attrs.insert(
            "LLMModelDetails".to_owned(),
            PyValue::Class(llm_details_cls),
        );
        a.attrs
            .insert("PromptTemplate".to_owned(), PyValue::Class(prompt_tpl_cls));
        a.attrs
            .insert("SystemMessage".to_owned(), PyValue::Class(sys_msg_cls));
        a.attrs
            .insert("UserMessage".to_owned(), PyValue::Class(user_msg_cls));
        a.attrs
            .insert("MaskingConfig".to_owned(), PyValue::Class(masking_cfg_cls));
        a.attrs
            .insert("DPIConfig".to_owned(), PyValue::Class(dpi_cfg_cls));
        a.attrs
            .insert("DPIEntities".to_owned(), PyValue::Class(dpi_entities_cls));
        a.attrs.insert(
            "FilteringConfig".to_owned(),
            PyValue::Class(filtering_cfg_cls),
        );
        a.attrs.insert(
            "InputFilteringConfig".to_owned(),
            PyValue::Class(input_filt_cls),
        );
        a.attrs.insert(
            "AzureContentSafetyFilter".to_owned(),
            PyValue::Class(azure_cs_cls),
        );
        a.attrs.insert(
            "GroundingConfig".to_owned(),
            PyValue::Class(grounding_cfg_cls),
        );
        a.attrs
            .insert("StreamOptions".to_owned(), PyValue::Class(stream_opts_cls));
    }

    let mut map = BTreeMap::new();
    map.insert(
        "gen_ai_hub.orchestration_v2".to_owned(),
        PyValue::Module(m_root),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.service".to_owned(),
        PyValue::Module(m_service),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models".to_owned(),
        PyValue::Module(m_models),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.config".to_owned(),
        PyValue::Module(m_config),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.llm_model_details".to_owned(),
        PyValue::Module(m_llm),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.template".to_owned(),
        PyValue::Module(m_template),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.content_filtering".to_owned(),
        PyValue::Module(m_filtering),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.grounding".to_owned(),
        PyValue::Module(m_grounding),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.masking".to_owned(),
        PyValue::Module(m_masking),
    );
    map.insert(
        "gen_ai_hub.orchestration_v2.models.streaming".to_owned(),
        PyValue::Module(m_streaming),
    );
    map
}

// ==================== langchain.text_splitter / langchain_text_splitters ====================

fn split_text_recursive(
    text: &str,
    chunk_size: usize,
    chunk_overlap: usize,
    separators: &[String],
) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let chunk_size = chunk_size.max(1);
    let overlap = chunk_overlap.min(chunk_size.saturating_sub(1));
    if text.chars().count() <= chunk_size {
        return vec![text.to_owned()];
    }

    // Choose first separator present in text
    let sep = separators
        .iter()
        .find(|s| s.is_empty() || text.contains(s.as_str()))
        .map(String::as_str)
        .unwrap_or("");

    let pieces: Vec<String> = if sep.is_empty() {
        let chars: Vec<char> = text.chars().collect();
        let mut chunks = Vec::new();
        let mut start = 0usize;
        let step = (chunk_size - overlap).max(1);
        while start < chars.len() {
            let end = (start + chunk_size).min(chars.len());
            chunks.push(chars[start..end].iter().collect());
            if end == chars.len() {
                break;
            }
            start += step;
        }
        return chunks;
    } else {
        text.split(sep).map(ToOwned::to_owned).collect()
    };

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let sep_len = sep.chars().count();

    for piece in pieces {
        if piece.chars().count() > chunk_size {
            if !current.is_empty() {
                chunks.push(current.clone());
                current.clear();
            }
            let next_seps: Vec<String> = separators
                .iter()
                .skip_while(|s| s.as_str() != sep)
                .skip(1)
                .cloned()
                .collect();
            let sub = split_text_recursive(&piece, chunk_size, overlap, &next_seps);
            chunks.extend(sub);
            continue;
        }

        let candidate_len = if current.is_empty() {
            piece.chars().count()
        } else {
            current.chars().count() + sep_len + piece.chars().count()
        };

        if candidate_len <= chunk_size {
            if !current.is_empty() {
                current.push_str(sep);
            }
            current.push_str(&piece);
        } else {
            if !current.is_empty() {
                chunks.push(current.clone());
                // Retain trailing overlap chars from previous chunk
                if overlap > 0 {
                    let chars: Vec<char> = current.chars().collect();
                    let keep_from = chars.len().saturating_sub(overlap);
                    current = chars[keep_from..].iter().collect();
                    if current.chars().count() + sep_len + piece.chars().count() <= chunk_size {
                        current.push_str(sep);
                        current.push_str(&piece);
                    } else {
                        current = piece;
                    }
                } else {
                    current = piece;
                }
            } else {
                current = piece;
            }
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

pub(crate) fn build_text_splitter_module(mod_name: &str) -> PyValue {
    let doc_cls = make_simple_model_class("Document", &["page_content", "metadata"], &[]);
    let splitter_cls = PyClass::new("RecursiveCharacterTextSplitter", Vec::new());
    {
        let sc = Rc::clone(&splitter_cls);
        let dc_create = Rc::clone(&doc_cls);
        let dc_split = Rc::clone(&doc_cls);
        let mut attrs = splitter_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn(
                "RecursiveCharacterTextSplitter.__new__",
                move |vm, args, kwargs| {
                    let chunk_size = kwargs
                        .get("chunk_size")
                        .or_else(|| args.get(1))
                        .and_then(PyValue::as_int)
                        .unwrap_or(1000)
                        .max(1);
                    let chunk_overlap = kwargs
                        .get("chunk_overlap")
                        .or_else(|| args.get(2))
                        .and_then(PyValue::as_int)
                        .unwrap_or(200)
                        .max(0);
                    let seps = if let Some(sv) = kwargs.get("separators").or_else(|| args.get(3)) {
                        vm.to_iterable_vec(sv)?
                            .into_iter()
                            .map(|x| PyValue::Str(x.to_str_basic()))
                            .collect()
                    } else {
                        vec![
                            PyValue::Str("\n\n".to_owned()),
                            PyValue::Str("\n".to_owned()),
                            PyValue::Str(". ".to_owned()),
                            PyValue::Str(" ".to_owned()),
                            PyValue::Str(String::new()),
                        ]
                    };
                    let inst = PyInstance::instantiate(Rc::clone(&sc));
                    if let PyValue::Instance(i) = &inst {
                        let mut b = i.borrow_mut();
                        b.attrs
                            .insert("chunk_size".to_owned(), PyValue::Int(chunk_size));
                        b.attrs
                            .insert("chunk_overlap".to_owned(), PyValue::Int(chunk_overlap));
                        b.attrs.insert("separators".to_owned(), PyValue::list(seps));
                    }
                    Ok(inst)
                },
            ),
        );

        attrs.insert(
            "split_text".to_owned(),
            PyValue::native_fn(
                "RecursiveCharacterTextSplitter.split_text",
                |vm, args, _| {
                    let self_v = args.first().cloned().unwrap_or(PyValue::None);
                    let text = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                        PyException::new("TypeError", "split_text() requires text")
                    })?;
                    let (cs, co, seps) = extract_splitter_params(vm, &self_v);
                    let chunks = split_text_recursive(&text, cs, co, &seps);
                    Ok(PyValue::list(
                        chunks.into_iter().map(PyValue::Str).collect(),
                    ))
                },
            ),
        );

        attrs.insert(
            "create_documents".to_owned(),
            PyValue::native_fn(
                "RecursiveCharacterTextSplitter.create_documents",
                move |vm, args, kwargs| {
                    let self_v = args.first().cloned().unwrap_or(PyValue::None);
                    let texts_v = args.get(1).or_else(|| kwargs.get("texts")).ok_or_else(|| {
                        PyException::new("TypeError", "create_documents() requires texts")
                    })?;
                    let metas_v = args.get(2).or_else(|| kwargs.get("metadatas"));
                    let metas = match metas_v {
                        Some(mv) if !matches!(mv, PyValue::None) => vm.to_iterable_vec(mv)?,
                        _ => Vec::new(),
                    };
                    let (cs, co, seps) = extract_splitter_params(vm, &self_v);
                    let mut docs = Vec::new();
                    for (idx, t) in vm.to_iterable_vec(texts_v)?.into_iter().enumerate() {
                        let meta = metas
                            .get(idx)
                            .cloned()
                            .unwrap_or_else(|| PyValue::dict(Vec::new()));
                        for chunk in split_text_recursive(&t.to_str_basic(), cs, co, &seps) {
                            let d = PyInstance::instantiate(Rc::clone(&dc_create));
                            if let PyValue::Instance(i) = &d {
                                let mut b = i.borrow_mut();
                                b.attrs
                                    .insert("page_content".to_owned(), PyValue::Str(chunk));
                                b.attrs.insert("metadata".to_owned(), meta.clone());
                            }
                            docs.push(d);
                        }
                    }
                    Ok(PyValue::list(docs))
                },
            ),
        );

        attrs.insert(
            "split_documents".to_owned(),
            PyValue::native_fn(
                "RecursiveCharacterTextSplitter.split_documents",
                move |vm, args, _| {
                    let self_v = args.first().cloned().unwrap_or(PyValue::None);
                    let docs_v = args.get(1).ok_or_else(|| {
                        PyException::new("TypeError", "split_documents() requires documents")
                    })?;
                    let (cs, co, seps) = extract_splitter_params(vm, &self_v);
                    let mut out = Vec::new();
                    for doc in vm.to_iterable_vec(docs_v)? {
                        let text = get_inst_str(&doc, "page_content")
                            .unwrap_or_else(|| doc.to_str_basic());
                        let meta = get_inst_attr(&doc, "metadata")
                            .unwrap_or_else(|| PyValue::dict(Vec::new()));
                        for chunk in split_text_recursive(&text, cs, co, &seps) {
                            let d = PyInstance::instantiate(Rc::clone(&dc_split));
                            if let PyValue::Instance(i) = &d {
                                let mut b = i.borrow_mut();
                                b.attrs
                                    .insert("page_content".to_owned(), PyValue::Str(chunk));
                                b.attrs.insert("metadata".to_owned(), meta.clone());
                            }
                            out.push(d);
                        }
                    }
                    Ok(PyValue::list(out))
                },
            ),
        );
    }

    let m = PyModule::new(mod_name);
    {
        let mut a = m.borrow_mut();
        a.attrs.insert(
            "RecursiveCharacterTextSplitter".to_owned(),
            PyValue::Class(splitter_cls),
        );
        a.attrs
            .insert("Document".to_owned(), PyValue::Class(doc_cls));
    }
    PyValue::Module(m)
}

fn extract_splitter_params(vm: &mut Vm<'_>, val: &PyValue) -> (usize, usize, Vec<String>) {
    let cs = get_inst_attr(val, "chunk_size")
        .and_then(|v| v.as_int())
        .unwrap_or(1000)
        .max(1) as usize;
    let co = get_inst_attr(val, "chunk_overlap")
        .and_then(|v| v.as_int())
        .unwrap_or(200)
        .max(0) as usize;
    let seps = get_inst_attr(val, "separators")
        .and_then(|v| vm.to_iterable_vec(&v).ok())
        .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
        .unwrap_or_else(|| {
            vec![
                "\n\n".to_owned(),
                "\n".to_owned(),
                ". ".to_owned(),
                " ".to_owned(),
                String::new(),
            ]
        });
    (cs, co, seps)
}

pub(crate) fn build_langchain_root() -> PyValue {
    let m = PyModule::new("langchain");
    {
        let mut a = m.borrow_mut();
        a.attrs.insert(
            "text_splitter".to_owned(),
            build_text_splitter_module("langchain.text_splitter"),
        );
        a.attrs
            .insert("chains".to_owned(), build_langchain_chains_module());
    }
    PyValue::Module(m)
}

// ==================== langchain_hana.vectorstores (HanaDB) ====================

fn make_document_instance(page_content: String, metadata: PyValue) -> PyValue {
    let cls = make_simple_model_class("Document", &["page_content", "metadata"], &[]);
    let inst = PyInstance::instantiate(cls);
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs
            .insert("page_content".to_owned(), PyValue::Str(page_content));
        b.attrs.insert("metadata".to_owned(), metadata);
    }
    inst
}

fn compute_embedding_with_model(
    vm: &mut Vm<'_>,
    embedding_opt: Option<&PyValue>,
    text: &str,
) -> Result<Vec<f64>, PyException> {
    if let Some(emb) = embedding_opt
        && !matches!(emb, PyValue::None)
        && let Ok(method) = vm.get_attr(emb, "embed_query")
    {
        let res = vm.call_value(method, vec![PyValue::Str(text.to_owned())], BTreeMap::new())?;
        let items = vm.to_iterable_vec(&res)?;
        let vec: Vec<f64> = items.into_iter().filter_map(|v| v.as_float()).collect();
        if !vec.is_empty() {
            return Ok(vec);
        }
    }
    Ok(deterministic_embedding(text))
}

fn hanadb_search_impl(
    vm: &mut Vm<'_>,
    self_v: &PyValue,
    query: &str,
    k: usize,
) -> Result<Vec<(PyValue, f64)>, PyException> {
    let table_name =
        get_inst_str(self_v, "table_name").unwrap_or_else(|| "SAP_DOCS_VECTORS".to_owned());
    let emb_obj = get_inst_attr(self_v, "embedding");
    let query_vec = compute_embedding_with_model(vm, emb_obj.as_ref(), query)?;

    let table_exists = vm.hana.borrow().get_table(&table_name).is_some();
    let effective_table = if table_exists {
        table_name
    } else {
        "SAP_DOCS_VECTORS".to_owned()
    };

    let cols = vm
        .hana
        .borrow()
        .get_table(&effective_table)
        .map(|t| t.columns.clone())
        .unwrap_or_default();
    let content_col = cols
        .iter()
        .find(|c| {
            c.eq_ignore_ascii_case("VEC_TEXT")
                || c.eq_ignore_ascii_case("CONTENT")
                || c.eq_ignore_ascii_case("PAGE_CONTENT")
        })
        .cloned()
        .unwrap_or_else(|| "CONTENT".to_owned());
    let vector_col = cols
        .iter()
        .find(|c| c.eq_ignore_ascii_case("VEC_VECTOR") || c.eq_ignore_ascii_case("EMBEDDING"))
        .cloned()
        .unwrap_or_else(|| "EMBEDDING".to_owned());
    let has_title = cols.iter().any(|c| c.eq_ignore_ascii_case("TITLE"));
    let has_meta = cols
        .iter()
        .any(|c| c.eq_ignore_ascii_case("VEC_META") || c.eq_ignore_ascii_case("METADATA"));
    let meta_col = cols
        .iter()
        .find(|c| c.eq_ignore_ascii_case("VEC_META") || c.eq_ignore_ascii_case("METADATA"))
        .cloned()
        .unwrap_or_else(|| "METADATA".to_owned());

    let sql = if has_meta {
        format!(
            "SELECT \"{content_col}\", \"{meta_col}\", COSINE_SIMILARITY(\"{vector_col}\", TO_REAL_VECTOR(?)) AS SCORE \
             FROM \"{effective_table}\" ORDER BY SCORE DESC LIMIT {k}"
        )
    } else if has_title {
        format!(
            "SELECT \"{content_col}\", \"TITLE\", COSINE_SIMILARITY(\"{vector_col}\", TO_REAL_VECTOR(?)) AS SCORE \
             FROM \"{effective_table}\" ORDER BY SCORE DESC LIMIT {k}"
        )
    } else {
        format!(
            "SELECT \"{content_col}\", COSINE_SIMILARITY(\"{vector_col}\", TO_REAL_VECTOR(?)) AS SCORE \
             FROM \"{effective_table}\" ORDER BY SCORE DESC LIMIT {k}"
        )
    };

    let res = vm
        .hana
        .borrow_mut()
        .execute(&sql, &[SqlValue::Vector(query_vec)])
        .map_err(|e| PyException::new("RuntimeError", e))?;

    let mut out = Vec::with_capacity(res.rows.len());
    for row in res.rows {
        let content = row.first().map(SqlValue::display_str).unwrap_or_default();
        let (meta_py, score) = if has_meta {
            let m_str = row.get(1).map(SqlValue::display_str).unwrap_or_default();
            let parsed_meta = serde_json::from_str::<serde_json::Value>(&m_str)
                .map(|jv| PyValue::from_json(&jv))
                .unwrap_or_else(|_| {
                    PyValue::dict(vec![(
                        PyValue::Str("source".to_owned()),
                        PyValue::Str(m_str),
                    )])
                });
            let sc = row.get(2).and_then(SqlValue::as_f64).unwrap_or(0.0);
            (parsed_meta, sc)
        } else if has_title {
            let title = row.get(1).map(SqlValue::display_str).unwrap_or_default();
            let sc = row.get(2).and_then(SqlValue::as_f64).unwrap_or(0.0);
            let meta = PyValue::dict(vec![
                (PyValue::Str("title".to_owned()), PyValue::Str(title)),
                (
                    PyValue::Str("table".to_owned()),
                    PyValue::Str(effective_table.clone()),
                ),
            ]);
            (meta, sc)
        } else {
            let sc = row.get(1).and_then(SqlValue::as_f64).unwrap_or(0.0);
            (PyValue::dict(Vec::new()), sc)
        };
        let doc = make_document_instance(content, meta_py);
        out.push((doc, (score * 10_000.0).round() / 10_000.0));
    }
    Ok(out)
}

pub(crate) fn build_langchain_hana_vectorstores_module() -> PyValue {
    let retriever_cls = PyClass::new("HanaVectorStoreRetriever", Vec::new());
    {
        let mut attrs = retriever_cls.attrs.borrow_mut();
        let search_fn = PyValue::native_fn("HanaVectorStoreRetriever.invoke", |vm, args, _| {
            let self_v = args.first().cloned().unwrap_or(PyValue::None);
            let query = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
            let store = get_inst_attr(&self_v, "vectorstore")
                .ok_or_else(|| PyException::new("RuntimeError", "Retriever missing vectorstore"))?;
            let k = get_inst_attr(&self_v, "k")
                .and_then(|v| v.as_int())
                .unwrap_or(4)
                .clamp(1, 50) as usize;
            let hits = hanadb_search_impl(vm, &store, &query, k)?;
            Ok(PyValue::list(hits.into_iter().map(|(d, _)| d).collect()))
        });
        attrs.insert("invoke".to_owned(), search_fn.clone());
        attrs.insert("get_relevant_documents".to_owned(), search_fn);
    }

    let hanadb_cls = PyClass::new("HanaDB", Vec::new());
    {
        let hc = Rc::clone(&hanadb_cls);
        let rc_ret = Rc::clone(&retriever_cls);
        let mut attrs = hanadb_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("HanaDB.__new__", move |_, args, kwargs| {
                let connection = kwargs
                    .get("connection")
                    .or_else(|| args.get(1))
                    .cloned()
                    .unwrap_or(PyValue::None);
                let embedding = kwargs
                    .get("embedding")
                    .or_else(|| args.get(2))
                    .cloned()
                    .unwrap_or(PyValue::None);
                let table_name = kwargs
                    .get("table_name")
                    .or_else(|| args.get(3))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "SAP_DOCS_VECTORS".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&hc));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("connection".to_owned(), connection);
                    b.attrs.insert("embedding".to_owned(), embedding);
                    b.attrs
                        .insert("table_name".to_owned(), PyValue::Str(table_name));
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "add_documents".to_owned(),
            PyValue::native_fn("HanaDB.add_documents", |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let docs_v = args
                    .get(1)
                    .or_else(|| kwargs.get("documents"))
                    .ok_or_else(|| {
                        PyException::new("TypeError", "add_documents() requires documents")
                    })?;
                let table_name = get_inst_str(&self_v, "table_name")
                    .unwrap_or_else(|| "EMBEDDINGS".to_owned());
                let emb_obj = get_inst_attr(&self_v, "embedding");

                // Ensure table exists in SAP HANA Cloud sandbox DB
                let create_sql = format!(
                    "CREATE TABLE IF NOT EXISTS \"{table_name}\" \
                     (VEC_TEXT NVARCHAR(5000), VEC_META NVARCHAR(5000), VEC_VECTOR REAL_VECTOR)"
                );
                vm.hana
                    .borrow_mut()
                    .execute(&create_sql, &[])
                    .map_err(|e| PyException::new("RuntimeError", e))?;

                let cols = vm
                    .hana
                    .borrow()
                    .get_table(&table_name)
                    .map(|t| t.columns.clone())
                    .unwrap_or_default();
                let is_default_schema = cols.iter().any(|c| c.eq_ignore_ascii_case("VEC_TEXT"));

                let mut ids = Vec::new();
                for (idx, doc) in vm.to_iterable_vec(docs_v)?.into_iter().enumerate() {
                    let content = get_inst_str(&doc, "page_content")
                        .unwrap_or_else(|| doc.to_str_basic());
                    let meta_json = get_inst_attr(&doc, "metadata")
                        .and_then(|m| m.to_json().ok())
                        .map(|jv| jv.to_string())
                        .unwrap_or_else(|| "{}".to_owned());
                    let vec = compute_embedding_with_model(vm, emb_obj.as_ref(), &content)?;
                    let id_str = format!("doc-{}", idx + 1);
                    if is_default_schema {
                        let ins = format!(
                            "INSERT INTO \"{table_name}\" (VEC_TEXT, VEC_META, VEC_VECTOR) VALUES (?, ?, ?)"
                        );
                        vm.hana
                            .borrow_mut()
                            .execute(
                                &ins,
                                &[
                                    SqlValue::Str(content),
                                    SqlValue::Str(meta_json),
                                    SqlValue::Vector(vec),
                                ],
                            )
                            .map_err(|e| PyException::new("RuntimeError", e))?;
                    } else {
                        let ins = format!(
                            "INSERT INTO \"{table_name}\" (ID, TITLE, CONTENT, EMBEDDING) VALUES (?, ?, ?, ?)"
                        );
                        vm.hana
                            .borrow_mut()
                            .execute(
                                &ins,
                                &[
                                    SqlValue::Str(id_str.clone()),
                                    SqlValue::Str(meta_json),
                                    SqlValue::Str(content),
                                    SqlValue::Vector(vec),
                                ],
                            )
                            .map_err(|e| PyException::new("RuntimeError", e))?;
                    }
                    ids.push(PyValue::Str(id_str));
                }
                Ok(PyValue::list(ids))
            }),
        );

        attrs.insert(
            "add_texts".to_owned(),
            PyValue::native_fn("HanaDB.add_texts", |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let texts_v = args
                    .get(1)
                    .or_else(|| kwargs.get("texts"))
                    .ok_or_else(|| PyException::new("TypeError", "add_texts() requires texts"))?;
                let metas = match args.get(2).or_else(|| kwargs.get("metadatas")) {
                    Some(mv) if !matches!(mv, PyValue::None) => vm.to_iterable_vec(mv)?,
                    _ => Vec::new(),
                };
                let docs: Vec<PyValue> = vm
                    .to_iterable_vec(texts_v)?
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let meta = metas
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| PyValue::dict(Vec::new()));
                        make_document_instance(t.to_str_basic(), meta)
                    })
                    .collect();
                let add_docs = vm.get_attr(&self_v, "add_documents")?;
                vm.call_value(add_docs, vec![PyValue::list(docs)], BTreeMap::new())
            }),
        );

        attrs.insert(
            "similarity_search".to_owned(),
            PyValue::native_fn("HanaDB.similarity_search", |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let query = args
                    .get(1)
                    .or_else(|| kwargs.get("query"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "similarity_search() requires query")
                    })?;
                let k = args
                    .get(2)
                    .or_else(|| kwargs.get("k"))
                    .and_then(PyValue::as_int)
                    .unwrap_or(4)
                    .clamp(1, 50) as usize;
                let hits = hanadb_search_impl(vm, &self_v, &query, k)?;
                Ok(PyValue::list(hits.into_iter().map(|(d, _)| d).collect()))
            }),
        );

        attrs.insert(
            "similarity_search_with_score".to_owned(),
            PyValue::native_fn("HanaDB.similarity_search_with_score", |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let query = args
                    .get(1)
                    .or_else(|| kwargs.get("query"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new(
                            "TypeError",
                            "similarity_search_with_score() requires query",
                        )
                    })?;
                let k = args
                    .get(2)
                    .or_else(|| kwargs.get("k"))
                    .and_then(PyValue::as_int)
                    .unwrap_or(4)
                    .clamp(1, 50) as usize;
                let hits = hanadb_search_impl(vm, &self_v, &query, k)?;
                Ok(PyValue::list(
                    hits.into_iter()
                        .map(|(d, s)| PyValue::Tuple(vec![d, PyValue::Float(s)]))
                        .collect(),
                ))
            }),
        );

        attrs.insert(
            "as_retriever".to_owned(),
            PyValue::native_fn("HanaDB.as_retriever", move |_, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let mut k = 4i64;
                if let Some(PyValue::Dict(sk)) = kwargs.get("search_kwargs")
                    && let Some(kv) = dict_get(&sk.borrow(), &PyValue::Str("k".to_owned()))
                    && let Some(ki) = kv.as_int()
                {
                    k = ki;
                }
                if let Some(kv) = kwargs.get("k").and_then(PyValue::as_int) {
                    k = kv;
                }
                let inst = PyInstance::instantiate(Rc::clone(&rc_ret));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("vectorstore".to_owned(), self_v);
                    b.attrs.insert("k".to_owned(), PyValue::Int(k));
                }
                Ok(inst)
            }),
        );
    }

    let m = PyModule::new("langchain_hana.vectorstores");
    m.borrow_mut()
        .attrs
        .insert("HanaDB".to_owned(), PyValue::Class(hanadb_cls));
    PyValue::Module(m)
}

pub(crate) fn build_langchain_hana_module() -> PyValue {
    let vs = build_langchain_hana_vectorstores_module();
    let m = PyModule::new("langchain_hana");
    {
        let mut a = m.borrow_mut();
        if let PyValue::Module(vs_m) = &vs
            && let Some(hdb) = vs_m.borrow().attrs.get("HanaDB").cloned()
        {
            a.attrs.insert("HanaDB".to_owned(), hdb);
        }
        a.attrs.insert("vectorstores".to_owned(), vs);
    }
    PyValue::Module(m)
}

// ==================== langchain_community.document_loaders ====================

pub(crate) fn build_langchain_community_document_loaders_module() -> PyValue {
    let text_loader_cls = PyClass::new("TextLoader", Vec::new());
    {
        let tc = Rc::clone(&text_loader_cls);
        let mut attrs = text_loader_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("TextLoader.__new__", move |vm, args, kwargs| {
                let path_val =
                    args.get(1)
                        .or_else(|| kwargs.get("file_path"))
                        .ok_or_else(|| {
                            PyException::new("TypeError", "TextLoader() requires file_path")
                        })?;
                let path = vm.py_str(path_val)?;
                let inst = PyInstance::instantiate(Rc::clone(&tc));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("file_path".to_owned(), PyValue::Str(path));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "load".to_owned(),
            PyValue::native_fn("TextLoader.load", |vm, args, _| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let path = get_inst_str(&self_v, "file_path").unwrap_or_default();
                let content = vm.vfs_read(&path).ok_or_else(|| {
                    PyException::new(
                        "FileNotFoundError",
                        format!("TextLoader: file '{path}' not found in virtual filesystem"),
                    )
                })?;
                let meta = PyValue::dict(vec![(
                    PyValue::Str("source".to_owned()),
                    PyValue::Str(path),
                )]);
                Ok(PyValue::list(vec![make_document_instance(content, meta)]))
            }),
        );
    }

    let pdf_dir_cls = PyClass::new("PyPDFDirectoryLoader", Vec::new());
    {
        let pc = Rc::clone(&pdf_dir_cls);
        let mut attrs = pdf_dir_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("PyPDFDirectoryLoader.__new__", move |vm, args, kwargs| {
                let path = match args.get(1).or_else(|| kwargs.get("path")) {
                    Some(v) => vm.py_str(v)?,
                    None => "docs".to_owned(),
                };
                let inst = PyInstance::instantiate(Rc::clone(&pc));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("path".to_owned(), PyValue::Str(path));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "load".to_owned(),
            PyValue::native_fn("PyPDFDirectoryLoader.load", |vm, args, _| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let raw_dir = get_inst_str(&self_v, "path").unwrap_or_else(|| "docs".to_owned());
                let norm = crate::vm::normalize_vfs_path(&raw_dir);
                let prefix = if norm.is_empty() {
                    String::new()
                } else {
                    format!("{norm}/")
                };
                let vfs = vm.vfs_files.borrow();
                let mut matched: Vec<(String, String)> = vfs
                    .iter()
                    .filter(|(k, _)| {
                        !k.starts_with('.')
                            && (prefix.is_empty() || k.starts_with(&prefix))
                            && !k.ends_with(".py")
                            && !k.ends_with(".ipynb")
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if matched.is_empty() {
                    // Fall back to seeded docs/* files for educational CodeJams
                    matched = vfs
                        .iter()
                        .filter(|(k, _)| k.starts_with("docs/"))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                }
                let docs: Vec<PyValue> = matched
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (src, body))| {
                        let meta = PyValue::dict(vec![
                            (PyValue::Str("source".to_owned()), PyValue::Str(src)),
                            (PyValue::Str("page".to_owned()), PyValue::Int(idx as i64)),
                        ]);
                        make_document_instance(body, meta)
                    })
                    .collect();
                Ok(PyValue::list(docs))
            }),
        );
    }

    let m = PyModule::new("langchain_community.document_loaders");
    {
        let mut a = m.borrow_mut();
        a.attrs.insert(
            "TextLoader".to_owned(),
            PyValue::Class(Rc::clone(&text_loader_cls)),
        );
        a.attrs.insert(
            "PyPDFDirectoryLoader".to_owned(),
            PyValue::Class(pdf_dir_cls),
        );
        a.attrs
            .insert("PyPDFLoader".to_owned(), PyValue::Class(text_loader_cls));
    }
    PyValue::Module(m)
}

pub(crate) fn build_langchain_community_module() -> PyValue {
    let m = PyModule::new("langchain_community");
    m.borrow_mut().attrs.insert(
        "document_loaders".to_owned(),
        build_langchain_community_document_loaders_module(),
    );
    PyValue::Module(m)
}

// ==================== langchain.chains (RetrievalQA) ====================

pub(crate) fn build_langchain_chains_module() -> PyValue {
    let qa_cls = PyClass::new("RetrievalQA", Vec::new());
    {
        let qc_from = Rc::clone(&qa_cls);
        let mut attrs = qa_cls.attrs.borrow_mut();

        attrs.insert(
            "from_chain_type".to_owned(),
            PyValue::native_fn("RetrievalQA.from_chain_type", move |_, args, kwargs| {
                let llm = kwargs
                    .get("llm")
                    .or_else(|| args.first())
                    .cloned()
                    .unwrap_or(PyValue::None);
                let chain_type = kwargs
                    .get("chain_type")
                    .or_else(|| args.get(1))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "stuff".to_owned());
                let retriever = kwargs
                    .get("retriever")
                    .or_else(|| args.get(2))
                    .cloned()
                    .unwrap_or(PyValue::None);
                let ret_sources = kwargs
                    .get("return_source_documents")
                    .cloned()
                    .unwrap_or(PyValue::Bool(false));
                let inst = PyInstance::instantiate(Rc::clone(&qc_from));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("llm".to_owned(), llm);
                    b.attrs
                        .insert("chain_type".to_owned(), PyValue::Str(chain_type));
                    b.attrs.insert("retriever".to_owned(), retriever);
                    b.attrs
                        .insert("return_source_documents".to_owned(), ret_sources);
                }
                Ok(inst)
            }),
        );

        let run_qa = |vm: &mut Vm<'_>,
                      self_v: &PyValue,
                      query: String|
         -> Result<(String, Vec<PyValue>), PyException> {
            let docs = if let Some(ret) =
                get_inst_attr(self_v, "retriever").filter(|v| !matches!(v, PyValue::None))
            {
                let inv = vm
                    .get_attr(&ret, "invoke")
                    .or_else(|_| vm.get_attr(&ret, "get_relevant_documents"))?;
                let res = vm.call_value(inv, vec![PyValue::Str(query.clone())], BTreeMap::new())?;
                vm.to_iterable_vec(&res)?
            } else {
                Vec::new()
            };

            let context = docs
                .iter()
                .map(|d| {
                    format!(
                        "- {}",
                        get_inst_str(d, "page_content").unwrap_or_else(|| d.to_str_basic())
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let prompt = format!("Context:\n{context}\n\nQuestion: {query}");

            let answer = if let Some(llm) =
                get_inst_attr(self_v, "llm").filter(|v| !matches!(v, PyValue::None))
            {
                let inv = vm.get_attr(&llm, "invoke")?;
                let msg = vm.call_value(inv, vec![PyValue::Str(prompt)], BTreeMap::new())?;
                get_inst_str(&msg, "content").unwrap_or_else(|| msg.to_str_basic())
            } else {
                format!(
                    "[SAP Generative AI Hub RetrievalQA] Grounded answer for \"{query}\" using {} retrieved document(s): {context}",
                    docs.len()
                )
            };
            Ok((answer, docs))
        };

        attrs.insert(
            "invoke".to_owned(),
            PyValue::native_fn("RetrievalQA.invoke", move |vm, args, _| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let query = match args.get(1) {
                    Some(PyValue::Dict(d)) => {
                        let e = d.borrow();
                        dict_get(&e, &PyValue::Str("query".to_owned()))
                            .or_else(|| dict_get(&e, &PyValue::Str("input".to_owned())))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_default()
                    }
                    Some(v) => v.to_str_basic(),
                    None => String::new(),
                };
                let (answer, docs) = run_qa(vm, &self_v, query.clone())?;
                Ok(PyValue::dict(vec![
                    (PyValue::Str("query".to_owned()), PyValue::Str(query)),
                    (PyValue::Str("result".to_owned()), PyValue::Str(answer)),
                    (
                        PyValue::Str("source_documents".to_owned()),
                        PyValue::list(docs),
                    ),
                ]))
            }),
        );

        attrs.insert(
            "run".to_owned(),
            PyValue::native_fn("RetrievalQA.run", move |vm, args, _| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let query = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let (answer, _) = run_qa(vm, &self_v, query)?;
                Ok(PyValue::Str(answer))
            }),
        );
    }

    let m = PyModule::new("langchain.chains");
    m.borrow_mut()
        .attrs
        .insert("RetrievalQA".to_owned(), PyValue::Class(qa_cls));
    PyValue::Module(m)
}

// ==================== crewai / crewai.tools ====================

fn make_tool_wrapper(
    func: PyValue,
    explicit_name: Option<String>,
    explicit_desc: Option<String>,
) -> PyValue {
    let default_name = match &func {
        PyValue::Function(f) => f.name.clone(),
        PyValue::NativeFn(f) => f.name.clone(),
        _ => "tool".to_owned(),
    };
    let name = explicit_name.unwrap_or(default_name);
    let desc = explicit_desc.unwrap_or_else(|| format!("CrewAI tool '{name}'"));

    let cls = PyClass::new("CrewTool", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "__call__".to_owned(),
            PyValue::native_fn("CrewTool.__call__", |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let inner = get_inst_attr(&self_v, "func").ok_or_else(|| {
                    PyException::new("RuntimeError", "CrewTool missing inner function")
                })?;
                let call_args = if args.len() > 1 {
                    args[1..].to_vec()
                } else {
                    Vec::new()
                };
                vm.call_value(inner, call_args, kwargs)
            }),
        );
        let call_fn = attrs.get("__call__").cloned().unwrap();
        attrs.insert("run".to_owned(), call_fn);
    }
    let inst = PyInstance::instantiate(cls);
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("name".to_owned(), PyValue::Str(name));
        b.attrs.insert("description".to_owned(), PyValue::Str(desc));
        b.attrs.insert("func".to_owned(), func);
    }
    inst
}

fn build_crewai_tool_decorator() -> PyValue {
    PyValue::native_fn("crewai.tool", |_, args, kwargs| {
        // Case 1: @tool directly decorating a function
        if let Some(first) = args.first()
            && matches!(first, PyValue::Function(_) | PyValue::NativeFn(_))
        {
            return Ok(make_tool_wrapper(first.clone(), None, None));
        }
        // Case 2: @tool("my_tool") or @tool(name="...", description="...")
        let name_opt = args
            .first()
            .filter(|v| !matches!(v, PyValue::None))
            .map(|v| v.to_str_basic())
            .or_else(|| kwargs.get("name").map(|v| v.to_str_basic()));
        let desc_opt = kwargs.get("description").map(|v| v.to_str_basic());
        Ok(PyValue::native_fn(
            "crewai.tool.decorator",
            move |_, dargs, _| {
                let func = dargs.into_iter().next().ok_or_else(|| {
                    PyException::new("TypeError", "@tool decorator requires a function")
                })?;
                Ok(make_tool_wrapper(func, name_opt.clone(), desc_opt.clone()))
            },
        ))
    })
}

fn invoke_crew_tool(
    vm: &mut Vm<'_>,
    tool_val: &PyValue,
    task_desc: &str,
    inputs: &BTreeMap<String, PyValue>,
    prev_output: &str,
) -> Result<(String, String), PyException> {
    let (tool_name, inner_fn) = if let Some(inner) = get_inst_attr(tool_val, "func") {
        let name = get_inst_str(tool_val, "name").unwrap_or_else(|| "tool".to_owned());
        (name, inner)
    } else {
        let name = match tool_val {
            PyValue::Function(f) => f.name.clone(),
            PyValue::NativeFn(f) => f.name.clone(),
            _ => "tool".to_owned(),
        };
        (name, tool_val.clone())
    };

    // Match tool parameters against inputs / task description / previous output
    let mut call_pos = Vec::new();
    let mut call_kw = BTreeMap::new();
    if let PyValue::Function(pyf) = &inner_fn {
        for (idx, param) in pyf.params.iter().enumerate() {
            if param.kind != crate::parser::ParamKind::Normal {
                continue;
            }
            if let Some(v) = inputs.get(&param.name) {
                call_kw.insert(param.name.clone(), v.clone());
            } else if pyf.defaults.get(idx).and_then(|d| d.as_ref()).is_some() {
                // Use default parameter value
            } else {
                // Provide contextual argument
                let val = if !prev_output.is_empty()
                    && (param.name.contains("context")
                        || param.name.contains("data")
                        || param.name.contains("text")
                        || param.name.contains("summary"))
                {
                    PyValue::Str(prev_output.to_owned())
                } else if let Some((_, first_inp)) = inputs.iter().next() {
                    first_inp.clone()
                } else {
                    PyValue::Str(task_desc.to_owned())
                };
                call_kw.insert(param.name.clone(), val);
            }
        }
    } else {
        call_pos.push(PyValue::Str(task_desc.to_owned()));
    }

    let result = vm.call_value(inner_fn, call_pos, call_kw)?;
    Ok((tool_name, vm.py_str(&result)?))
}

pub(crate) fn build_crewai_tools_module() -> PyValue {
    let m = PyModule::new("crewai.tools");
    m.borrow_mut()
        .attrs
        .insert("tool".to_owned(), build_crewai_tool_decorator());
    PyValue::Module(m)
}

pub(crate) fn build_crewai_module() -> PyValue {
    let agent_cls = make_simple_model_class(
        "Agent",
        &["role", "goal", "backstory", "tools", "llm"],
        &[
            ("role", "SAP AI Agent"),
            ("goal", "Complete enterprise task"),
        ],
    );
    let task_cls =
        make_simple_model_class("Task", &["description", "expected_output", "agent"], &[]);

    let crew_cls = PyClass::new("Crew", Vec::new());
    {
        let cc = Rc::clone(&crew_cls);
        let mut attrs = crew_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("Crew.__new__", move |_, args, kwargs| {
                let inst = PyInstance::instantiate(Rc::clone(&cc));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    let agents = kwargs
                        .get("agents")
                        .or_else(|| args.get(1))
                        .cloned()
                        .unwrap_or_else(|| PyValue::list(Vec::new()));
                    let tasks = kwargs
                        .get("tasks")
                        .or_else(|| args.get(2))
                        .cloned()
                        .unwrap_or_else(|| PyValue::list(Vec::new()));
                    let verbose = kwargs
                        .get("verbose")
                        .or_else(|| args.get(3))
                        .cloned()
                        .unwrap_or(PyValue::Bool(false));
                    let process = kwargs
                        .get("process")
                        .cloned()
                        .unwrap_or_else(|| PyValue::Str("sequential".to_owned()));
                    b.attrs.insert("agents".to_owned(), agents);
                    b.attrs.insert("tasks".to_owned(), tasks);
                    b.attrs.insert("verbose".to_owned(), verbose);
                    b.attrs.insert("process".to_owned(), process);
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "kickoff".to_owned(),
            PyValue::native_fn("Crew.kickoff", |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let verbose = get_inst_attr(&self_v, "verbose").is_some_and(|v| v.is_truthy());

                let mut input_map: BTreeMap<String, PyValue> = BTreeMap::new();
                let mut str_inputs: BTreeMap<String, String> = BTreeMap::new();
                if let Some(PyValue::Dict(d)) = kwargs.get("inputs").or_else(|| args.get(1)) {
                    for (k, v) in d.borrow().iter() {
                        let ks = k.to_str_basic();
                        str_inputs.insert(ks.clone(), v.to_str_basic());
                        input_map.insert(ks, v.clone());
                    }
                }

                let tasks_val =
                    get_inst_attr(&self_v, "tasks").unwrap_or_else(|| PyValue::list(Vec::new()));
                let tasks = vm.to_iterable_vec(&tasks_val)?;

                let mut trace: Vec<PyValue> = Vec::new();
                let mut tasks_output: Vec<PyValue> = Vec::new();
                let mut prev_output = String::new();
                let mut final_raw = String::new();

                for task in tasks {
                    vm.consume_fuel(5)?;
                    let raw_desc = get_inst_str(&task, "description").unwrap_or_default();
                    let desc = render_template_text(&raw_desc, &str_inputs);
                    let agent = get_inst_attr(&task, "agent").unwrap_or(PyValue::None);
                    let role =
                        get_inst_str(&agent, "role").unwrap_or_else(|| "SAP AI Agent".to_owned());
                    let goal = get_inst_str(&agent, "goal").unwrap_or_default();

                    let thought = format!("Role '{role}' executing task: {desc} (goal: {goal})");
                    if verbose {
                        vm.console
                            .push(ConsoleLevel::Info, format!("[CrewAI Thought] {thought}"));
                    }

                    let mut observations: Vec<String> = Vec::new();
                    let mut tool_calls_py: Vec<PyValue> = Vec::new();

                    if let Some(tools_v) =
                        get_inst_attr(&agent, "tools").filter(|v| !matches!(v, PyValue::None))
                    {
                        for tool_v in vm.to_iterable_vec(&tools_v)? {
                            vm.consume_fuel(5)?;
                            let (tname, obs) =
                                invoke_crew_tool(vm, &tool_v, &desc, &input_map, &prev_output)?;
                            if verbose {
                                vm.console.push(
                                    ConsoleLevel::Info,
                                    format!("[CrewAI Action] {tname} -> [Observation] {obs}"),
                                );
                            }
                            observations.push(format!("{tname}: {obs}"));
                            tool_calls_py.push(PyValue::dict(vec![
                                (PyValue::Str("tool".to_owned()), PyValue::Str(tname.clone())),
                                (
                                    PyValue::Str("observation".to_owned()),
                                    PyValue::Str(obs.clone()),
                                ),
                            ]));
                            trace.push(PyValue::dict(vec![
                                (PyValue::Str("agent".to_owned()), PyValue::Str(role.clone())),
                                (
                                    PyValue::Str("thought".to_owned()),
                                    PyValue::Str(thought.clone()),
                                ),
                                (PyValue::Str("action".to_owned()), PyValue::Str(tname)),
                                (PyValue::Str("observation".to_owned()), PyValue::Str(obs)),
                            ]));
                        }
                    }

                    let task_raw = if observations.is_empty() {
                        format!("[{role}] Completed task \"{desc}\" on SAP Business AI Platform.")
                    } else {
                        format!(
                            "[{role}] Final Answer for \"{desc}\": {}",
                            observations.join(" | ")
                        )
                    };

                    prev_output = task_raw.clone();
                    final_raw = task_raw.clone();
                    tasks_output.push(make_obj(
                        "TaskOutput",
                        vec![
                            ("raw", PyValue::Str(task_raw)),
                            ("agent", PyValue::Str(role)),
                            ("description", PyValue::Str(desc)),
                            ("tool_calls", PyValue::list(tool_calls_py)),
                        ],
                    ));
                }

                let out_cls = PyClass::new("CrewOutput", Vec::new());
                out_cls.attrs.borrow_mut().insert(
                    "__str__".to_owned(),
                    PyValue::native_fn("CrewOutput.__str__", |_, a, _| {
                        Ok(PyValue::Str(
                            a.first()
                                .and_then(|v| get_inst_str(v, "raw"))
                                .unwrap_or_default(),
                        ))
                    }),
                );
                let out_inst = PyInstance::instantiate(out_cls);
                if let PyValue::Instance(i) = &out_inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("raw".to_owned(), PyValue::Str(final_raw));
                    b.attrs
                        .insert("tasks_output".to_owned(), PyValue::list(tasks_output));
                    b.attrs.insert("trace".to_owned(), PyValue::list(trace));
                }
                Ok(out_inst)
            }),
        );
    }

    let process_cls = PyClass::new("Process", Vec::new());
    {
        let mut pa = process_cls.attrs.borrow_mut();
        pa.insert(
            "sequential".to_owned(),
            PyValue::Str("sequential".to_owned()),
        );
        pa.insert(
            "hierarchical".to_owned(),
            PyValue::Str("hierarchical".to_owned()),
        );
    }

    let m = PyModule::new("crewai");
    {
        let mut a = m.borrow_mut();
        a.attrs
            .insert("Agent".to_owned(), PyValue::Class(agent_cls));
        a.attrs.insert("Task".to_owned(), PyValue::Class(task_cls));
        a.attrs.insert("Crew".to_owned(), PyValue::Class(crew_cls));
        a.attrs
            .insert("Process".to_owned(), PyValue::Class(process_cls));
        a.attrs
            .insert("tool".to_owned(), build_crewai_tool_decorator());
        a.attrs
            .insert("tools".to_owned(), build_crewai_tools_module());
    }
    PyValue::Module(m)
}

// ==================== langgraph / langgraph.graph ====================

const LG_START: &str = "__start__";
const LG_END: &str = "__end__";

#[derive(Clone)]
struct ConditionalEdge {
    router: PyValue,
    mapping: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Default)]
struct StateGraphData {
    nodes: BTreeMap<String, PyValue>,
    edges: BTreeMap<String, String>,
    conditional_edges: BTreeMap<String, ConditionalEdge>,
    entry_point: Option<String>,
}

fn execute_compiled_graph(
    vm: &mut Vm<'_>,
    graph: &StateGraphData,
    initial_state: PyValue,
    collect_stream: bool,
) -> Result<(PyValue, Vec<PyValue>), PyException> {
    let mut state = match &initial_state {
        PyValue::Dict(d) => PyValue::dict(d.borrow().clone()),
        other => other.clone(),
    };

    let mut current = graph
        .entry_point
        .clone()
        .or_else(|| graph.edges.get(LG_START).cloned())
        .ok_or_else(|| {
            PyException::new(
                "ValueError",
                "StateGraph has no entry point (call set_entry_point or add_edge(START, ...))",
            )
        })?;

    let mut steps = 0usize;
    let mut stream_events = Vec::new();

    while current != LG_END {
        vm.consume_fuel(5)?;
        steps += 1;
        if steps > MAX_LANGGRAPH_STEPS {
            return Err(PyException::new(
                "RuntimeError",
                format!("LangGraph StateGraph exceeded maximum step guard ({MAX_LANGGRAPH_STEPS})"),
            ));
        }

        let node_fn = graph.nodes.get(&current).cloned().ok_or_else(|| {
            PyException::new("KeyError", format!("StateGraph node '{current}' not found"))
        })?;

        let update = vm.call_value(node_fn, vec![state.clone()], BTreeMap::new())?;
        if collect_stream {
            stream_events.push(PyValue::dict(vec![(
                PyValue::Str(current.clone()),
                update.clone(),
            )]));
        }

        // Merge dict updates into state dict (LangGraph state reducer behavior)
        if let (PyValue::Dict(s_dict), PyValue::Dict(u_dict)) = (&state, &update) {
            let mut sb = s_dict.borrow_mut();
            for (k, v) in u_dict.borrow().iter() {
                dict_set(&mut sb, k.clone(), v.clone());
            }
        } else if !matches!(update, PyValue::None) {
            state = update;
        }

        // Determine next node
        if let Some(cond) = graph.conditional_edges.get(&current) {
            let route_val =
                vm.call_value(cond.router.clone(), vec![state.clone()], BTreeMap::new())?;
            let route_key = route_val.to_str_basic();
            current = if let Some(map) = &cond.mapping {
                map.get(&route_key)
                    .cloned()
                    .ok_or_else(|| {
                        PyException::new(
                            "KeyError",
                            format!(
                                "Conditional edge from '{current}' returned unmapped route '{route_key}'"
                            ),
                        )
                    })?
            } else {
                route_key
            };
        } else if let Some(next_node) = graph.edges.get(&current) {
            current = next_node.clone();
        } else {
            current = LG_END.to_owned();
        }
    }

    Ok((state, stream_events))
}

pub(crate) fn build_langgraph_graph_module() -> PyValue {
    let compiled_cls = PyClass::new("CompiledStateGraph", Vec::new());
    {
        let mut attrs = compiled_cls.attrs.borrow_mut();
        attrs.insert(
            "invoke".to_owned(),
            PyValue::native_fn("CompiledStateGraph.invoke", |vm, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected CompiledStateGraph"));
                };
                let init = args
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| PyValue::dict(Vec::new()));
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc
                    .borrow()
                    .downcast_ref::<StateGraphData>()
                    .unwrap()
                    .clone();
                let (final_state, _) = execute_compiled_graph(vm, &g, init, false)?;
                Ok(final_state)
            }),
        );
        attrs.insert(
            "stream".to_owned(),
            PyValue::native_fn("CompiledStateGraph.stream", |vm, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected CompiledStateGraph"));
                };
                let init = args
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| PyValue::dict(Vec::new()));
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc
                    .borrow()
                    .downcast_ref::<StateGraphData>()
                    .unwrap()
                    .clone();
                let (_, events) = execute_compiled_graph(vm, &g, init, true)?;
                Ok(PyValue::list(events))
            }),
        );
    }

    let sg_cls = PyClass::new("StateGraph", Vec::new());
    {
        let sgc = Rc::clone(&sg_cls);
        let cc = Rc::clone(&compiled_cls);
        let mut attrs = sg_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("StateGraph.__new__", move |_, _, _| {
                Ok(PyInstance::with_native(
                    Rc::clone(&sgc),
                    Rc::new(RefCell::new(StateGraphData::default())),
                ))
            }),
        );

        attrs.insert(
            "add_node".to_owned(),
            PyValue::native_fn("StateGraph.add_node", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected StateGraph"));
                };
                let (name, func) = if args.len() >= 3 {
                    (args[1].to_str_basic(), args[2].clone())
                } else if let Some(PyValue::Function(f)) = args.get(1) {
                    (f.name.clone(), args[1].clone())
                } else {
                    return Err(PyException::new(
                        "TypeError",
                        "add_node() requires (name, fn)",
                    ));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                drc.borrow_mut()
                    .downcast_mut::<StateGraphData>()
                    .unwrap()
                    .nodes
                    .insert(name, func);
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "add_edge".to_owned(),
            PyValue::native_fn("StateGraph.add_edge", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected StateGraph"));
                };
                if args.len() < 3 {
                    return Err(PyException::new(
                        "TypeError",
                        "add_edge() requires (src, dst)",
                    ));
                }
                let src = args[1].to_str_basic();
                let dst = args[2].to_str_basic();
                let drc = i.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let data = g.downcast_mut::<StateGraphData>().unwrap();
                if src == LG_START {
                    data.entry_point = Some(dst.clone());
                }
                data.edges.insert(src, dst);
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "add_conditional_edges".to_owned(),
            PyValue::native_fn("StateGraph.add_conditional_edges", |_, args, kwargs| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected StateGraph"));
                };
                if args.len() < 3 {
                    return Err(PyException::new(
                        "TypeError",
                        "add_conditional_edges() requires (src, router_fn[, mapping])",
                    ));
                }
                let src = args[1].to_str_basic();
                let router = args[2].clone();
                let mapping_v = args.get(3).or_else(|| kwargs.get("path_map"));
                let mapping = match mapping_v {
                    Some(PyValue::Dict(d)) => {
                        let mut m = BTreeMap::new();
                        for (k, v) in d.borrow().iter() {
                            m.insert(k.to_str_basic(), v.to_str_basic());
                        }
                        Some(m)
                    }
                    _ => None,
                };
                let drc = i.borrow().native_data.clone().unwrap();
                drc.borrow_mut()
                    .downcast_mut::<StateGraphData>()
                    .unwrap()
                    .conditional_edges
                    .insert(src, ConditionalEdge { router, mapping });
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "set_entry_point".to_owned(),
            PyValue::native_fn("StateGraph.set_entry_point", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected StateGraph"));
                };
                let name = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "set_entry_point() requires name")
                })?;
                let drc = i.borrow().native_data.clone().unwrap();
                drc.borrow_mut()
                    .downcast_mut::<StateGraphData>()
                    .unwrap()
                    .entry_point = Some(name);
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "set_finish_point".to_owned(),
            PyValue::native_fn("StateGraph.set_finish_point", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected StateGraph"));
                };
                let name = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "set_finish_point() requires name")
                })?;
                let drc = i.borrow().native_data.clone().unwrap();
                drc.borrow_mut()
                    .downcast_mut::<StateGraphData>()
                    .unwrap()
                    .edges
                    .insert(name, LG_END.to_owned());
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "compile".to_owned(),
            PyValue::native_fn("StateGraph.compile", move |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected StateGraph"));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let snapshot = drc
                    .borrow()
                    .downcast_ref::<StateGraphData>()
                    .unwrap()
                    .clone();
                Ok(PyInstance::with_native(
                    Rc::clone(&cc),
                    Rc::new(RefCell::new(snapshot)),
                ))
            }),
        );
    }

    let m = PyModule::new("langgraph.graph");
    {
        let mut a = m.borrow_mut();
        a.attrs
            .insert("StateGraph".to_owned(), PyValue::Class(sg_cls));
        a.attrs
            .insert("START".to_owned(), PyValue::Str(LG_START.to_owned()));
        a.attrs
            .insert("END".to_owned(), PyValue::Str(LG_END.to_owned()));
    }
    PyValue::Module(m)
}

pub(crate) fn build_langgraph_root() -> PyValue {
    let m = PyModule::new("langgraph");
    m.borrow_mut()
        .attrs
        .insert("graph".to_owned(), build_langgraph_graph_module());
    PyValue::Module(m)
}

// ==================== litellm ====================

pub(crate) fn build_litellm_module() -> PyValue {
    let m = PyModule::new("litellm");
    m.borrow_mut().attrs.insert(
        "completion".to_owned(),
        PyValue::native_fn("litellm.completion", |vm, args, kwargs| {
            let model = kwargs
                .get("model")
                .or_else(|| args.first())
                .map(|v| v.to_str_basic())
                .unwrap_or_else(|| "sap/gpt-4o".to_owned());
            let msgs_v = kwargs
                .get("messages")
                .or_else(|| args.get(1))
                .cloned()
                .unwrap_or_else(|| PyValue::list(Vec::new()));
            let mut user_msg = String::new();
            for item in vm.to_iterable_vec(&msgs_v)? {
                if let PyValue::Dict(d) = item {
                    let e = d.borrow();
                    let role = dict_get(&e, &PyValue::Str("role".to_owned()))
                        .map(|v| v.to_str_basic())
                        .unwrap_or_else(|| "user".to_owned());
                    let content = dict_get(&e, &PyValue::Str("content".to_owned()))
                        .map(|v| v.to_str_basic())
                        .unwrap_or_default();
                    if role == "user" {
                        user_msg = content;
                    }
                }
            }

            let tools_opt = kwargs
                .get("tools")
                .filter(|v| !matches!(v, PyValue::None))
                .cloned();

            let (content, tool_calls_val, finish_reason) = if let Some(tv) = tools_opt {
                let tool_list = vm.to_iterable_vec(&tv)?;
                if let Some(chosen) = pick_best_tool(&tool_list, &user_msg) {
                    let (fn_name, arg_keys) = chosen;
                    let mut arg_map = serde_json::Map::new();
                    for k in arg_keys {
                        arg_map.insert(k, serde_json::Value::String(user_msg.clone()));
                    }
                    let arg_json = serde_json::to_string(&serde_json::Value::Object(arg_map))
                        .unwrap_or_else(|_| "{}".to_owned());
                    let tc = make_obj(
                        "ToolCall",
                        vec![
                            ("id", PyValue::Str("call_sap_litellm_001".to_owned())),
                            ("type", PyValue::Str("function".to_owned())),
                            (
                                "function",
                                make_obj(
                                    "FunctionCall",
                                    vec![
                                        ("name", PyValue::Str(fn_name)),
                                        ("arguments", PyValue::Str(arg_json)),
                                    ],
                                ),
                            ),
                        ],
                    );
                    (PyValue::None, PyValue::list(vec![tc]), "tool_calls")
                } else {
                    (
                        PyValue::Str(format!(
                            "[SAP Generative AI Hub via LiteLLM ({model})] Response for: \"{user_msg}\""
                        )),
                        PyValue::None,
                        "stop",
                    )
                }
            } else {
                (
                    PyValue::Str(format!(
                        "[SAP Generative AI Hub via LiteLLM ({model})] Response for: \"{user_msg}\""
                    )),
                    PyValue::None,
                    "stop",
                )
            };

            let msg_obj = make_obj(
                "Message",
                vec![
                    ("role", PyValue::Str("assistant".to_owned())),
                    ("content", content),
                    ("tool_calls", tool_calls_val),
                ],
            );
            let choice = make_obj(
                "Choices",
                vec![
                    ("index", PyValue::Int(0)),
                    ("message", msg_obj),
                    ("finish_reason", PyValue::Str(finish_reason.to_owned())),
                ],
            );
            Ok(make_obj(
                "ModelResponse",
                vec![
                    ("id", PyValue::Str("chatcmpl-litellm-sap-001".to_owned())),
                    ("model", PyValue::Str(model)),
                    ("choices", PyValue::list(vec![choice])),
                ],
            ))
        }),
    );
    PyValue::Module(m)
}

fn pick_best_tool(tools: &[PyValue], user_msg: &str) -> Option<(String, Vec<String>)> {
    let lower_msg = user_msg.to_ascii_lowercase();
    let mut best: Option<(usize, String, Vec<String>)> = None;
    for t in tools {
        let (name, param_keys) = match t {
            PyValue::Dict(d) => {
                let entries = d.borrow();
                let fn_dict = dict_get(&entries, &PyValue::Str("function".to_owned()));
                let (n, params_v) = match fn_dict {
                    Some(PyValue::Dict(fd)) => {
                        let fe = fd.borrow();
                        let n = dict_get(&fe, &PyValue::Str("name".to_owned()))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "tool".to_owned());
                        let pv = dict_get(&fe, &PyValue::Str("parameters".to_owned()));
                        (n, pv)
                    }
                    _ => (
                        dict_get(&entries, &PyValue::Str("name".to_owned()))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "tool".to_owned()),
                        dict_get(&entries, &PyValue::Str("parameters".to_owned())),
                    ),
                };
                let mut keys = Vec::new();
                if let Some(PyValue::Dict(pd)) = params_v
                    && let Some(PyValue::Dict(props)) =
                        dict_get(&pd.borrow(), &PyValue::Str("properties".to_owned()))
                {
                    for (pk, _) in props.borrow().iter() {
                        keys.push(pk.to_str_basic());
                    }
                }
                (n, keys)
            }
            other => (
                get_inst_str(other, "name").unwrap_or_else(|| "tool".to_owned()),
                vec!["query".to_owned()],
            ),
        };
        let score = name
            .to_ascii_lowercase()
            .split('_')
            .filter(|w| !w.is_empty() && lower_msg.contains(w))
            .count();
        match &best {
            None => best = Some((score, name, param_keys)),
            Some((bs, _, _)) if score > *bs => best = Some((score, name, param_keys)),
            _ => {}
        }
    }
    best.map(|(_, n, k)| (n, k))
}

// ==================== sap_rpt_1 / sap.ai.rpt1 ====================

#[derive(Clone)]
pub(crate) struct Rpt1ResultData {
    pub df: DfData,
}

pub(crate) fn build_sap_rpt_1_module(mod_name: &str) -> PyValue {
    let df_cls = make_dataframe_class();
    let res_cls = PyClass::new("RPT1PredictionResult", Vec::new());
    {
        let df_c = Rc::clone(&df_cls);
        let mut attrs = res_cls.attrs.borrow_mut();
        attrs.insert(
            "to_dataframe".to_owned(),
            PyValue::native_fn("RPT1PredictionResult.to_dataframe", move |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected RPT1PredictionResult",
                    ));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<Rpt1ResultData>().unwrap();
                Ok(make_dataframe_instance(Rc::clone(&df_c), data.df.clone()))
            }),
        );
        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("RPT1PredictionResult.__len__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<Rpt1ResultData>().unwrap();
                Ok(PyValue::Int(data.df.rows.len() as i64))
            }),
        );
        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("RPT1PredictionResult.__getitem__", |_, args, _| {
                let (Some(PyValue::Instance(i)), Some(idx)) = (args.first(), args.get(1)) else {
                    return Err(PyException::new(
                        "TypeError",
                        "RPT1PredictionResult.__getitem__",
                    ));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<Rpt1ResultData>().unwrap();
                let n = idx
                    .as_int()
                    .ok_or_else(|| PyException::new("TypeError", "index must be integer"))?;
                let len = data.df.rows.len() as i64;
                let pos = if n < 0 { len + n } else { n };
                if pos < 0 || pos >= len {
                    return Err(PyException::new("IndexError", "index out of range"));
                }
                Ok(data.df.row_to_dict(pos as usize))
            }),
        );
        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("RPT1PredictionResult.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("RPT1PredictionResult()".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<Rpt1ResultData>().unwrap();
                Ok(PyValue::Str(data.df.format_table()))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);
    }

    let client_cls = PyClass::new("RPT1Client", Vec::new());
    {
        let cc = Rc::clone(&client_cls);
        let rc = Rc::clone(&res_cls);
        let mut attrs = client_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("RPT1Client.__new__", move |_, args, kwargs| {
                let model = kwargs
                    .get("model_name")
                    .or_else(|| kwargs.get("model"))
                    .or_else(|| args.get(1))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "sap-rpt-1-small".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&cc));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("model_name".to_owned(), PyValue::Str(model));
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "predict".to_owned(),
            PyValue::native_fn("RPT1Client.predict", move |vm, args, kwargs| {
                let self_v = args.first().cloned().unwrap_or(PyValue::None);
                let model = get_inst_str(&self_v, "model_name")
                    .unwrap_or_else(|| "sap-rpt-1-small".to_owned());

                let table_arg = kwargs
                    .get("table")
                    .or_else(|| args.get(1))
                    .ok_or_else(|| PyException::new("TypeError", "predict() requires 'table'"))?;
                let target_col = kwargs
                    .get("target_column")
                    .or_else(|| args.get(2))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "predict() requires 'target_column'")
                    })?;

                let context_df = if let PyValue::Str(tbl_name) = table_arg {
                    let sql = format!("SELECT * FROM \"{tbl_name}\"");
                    let res = vm
                        .hana
                        .borrow_mut()
                        .execute(&sql, &[])
                        .map_err(|e| PyException::new("RuntimeError", e))?;
                    DfData {
                        columns: res.columns,
                        rows: res
                            .rows
                            .iter()
                            .map(|r| r.iter().map(PyValue::from_sql).collect())
                            .collect(),
                        title: Some(tbl_name.clone()),
                    }
                } else {
                    extract_df_data(table_arg)?
                };

                let target_idx = context_df.col_index(&target_col).ok_or_else(|| {
                    PyException::new(
                        "KeyError",
                        format!("target_column '{target_col}' not found in table"),
                    )
                })?;

                // Separate known context rows from rows to predict
                let mut known_rows: Vec<&Vec<PyValue>> = Vec::new();
                let mut auto_query_rows: Vec<BTreeMap<String, PyValue>> = Vec::new();
                for r in &context_df.rows {
                    let tv = r.get(target_idx).unwrap_or(&PyValue::None);
                    let is_missing = matches!(tv, PyValue::None)
                        || matches!(tv, PyValue::Str(s) if s == "[PREDICT]" || s.is_empty());
                    if is_missing {
                        let mut m = BTreeMap::new();
                        for (ci, col) in context_df.columns.iter().enumerate() {
                            m.insert(col.clone(), r.get(ci).cloned().unwrap_or(PyValue::None));
                        }
                        auto_query_rows.push(m);
                    } else {
                        known_rows.push(r);
                    }
                }

                let query_rows: Vec<BTreeMap<String, PyValue>> =
                    if let Some(rows_v) = kwargs.get("rows").or_else(|| args.get(3)) {
                        let qdf = extract_df_data(rows_v)?;
                        qdf.rows
                            .iter()
                            .map(|r| {
                                qdf.columns
                                    .iter()
                                    .enumerate()
                                    .map(|(ci, col)| {
                                        (col.clone(), r.get(ci).cloned().unwrap_or(PyValue::None))
                                    })
                                    .collect()
                            })
                            .collect()
                    } else if !auto_query_rows.is_empty() {
                        auto_query_rows
                    } else {
                        context_df
                            .rows
                            .iter()
                            .map(|r| {
                                context_df
                                    .columns
                                    .iter()
                                    .enumerate()
                                    .map(|(ci, col)| {
                                        (col.clone(), r.get(ci).cloned().unwrap_or(PyValue::None))
                                    })
                                    .collect()
                            })
                            .collect()
                    };

                let is_numeric_target = !known_rows.is_empty()
                    && known_rows.iter().all(|r| {
                        let tv = r.get(target_idx).unwrap_or(&PyValue::None);
                        tv.as_float().is_some() && !matches!(tv, PyValue::Bool(_))
                    });

                // Build output columns & predict each query row via weighted k-NN similarity
                let mut out_cols = context_df.columns.clone();
                if !out_cols
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case("confidence"))
                {
                    out_cols.push("confidence".to_owned());
                }

                let mut pred_rows = Vec::with_capacity(query_rows.len());
                let mut pred_dicts = Vec::with_capacity(query_rows.len());

                for q in &query_rows {
                    let (pred_val, conf) = rpt1_predict_single(
                        &context_df.columns,
                        &known_rows,
                        target_idx,
                        is_numeric_target,
                        q,
                    );
                    let mut row_vals = Vec::with_capacity(out_cols.len());
                    let mut dict_entries = Vec::with_capacity(out_cols.len());
                    for col in &out_cols {
                        let v = if col.eq_ignore_ascii_case(&target_col) {
                            pred_val.clone()
                        } else if col.eq_ignore_ascii_case("confidence") {
                            PyValue::Float(conf)
                        } else {
                            q.iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case(col))
                                .map(|(_, v)| v.clone())
                                .unwrap_or(PyValue::None)
                        };
                        row_vals.push(v.clone());
                        dict_entries.push((PyValue::Str(col.clone()), v));
                    }
                    pred_rows.push(row_vals);
                    pred_dicts.push(PyValue::dict(dict_entries));
                }

                let out_df = DfData {
                    columns: out_cols,
                    rows: pred_rows,
                    title: Some(format!("SAP RPT-1 ({model}) Predictions: {target_col}")),
                };

                let inst = PyInstance::with_native(
                    Rc::clone(&rc),
                    Rc::new(RefCell::new(Rpt1ResultData { df: out_df })),
                );
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs
                        .insert("predictions".to_owned(), PyValue::list(pred_dicts));
                    b.attrs.insert("model".to_owned(), PyValue::Str(model));
                    b.attrs
                        .insert("target_column".to_owned(), PyValue::Str(target_col));
                }
                Ok(inst)
            }),
        );
    }

    let m = PyModule::new(mod_name);
    {
        let mut a = m.borrow_mut();
        a.attrs
            .insert("RPT1Client".to_owned(), PyValue::Class(client_cls));
        a.attrs
            .insert("RPT1PredictionResult".to_owned(), PyValue::Class(res_cls));
    }
    PyValue::Module(m)
}

fn rpt1_predict_single(
    columns: &[String],
    known_rows: &[&Vec<PyValue>],
    target_idx: usize,
    is_numeric_target: bool,
    query: &BTreeMap<String, PyValue>,
) -> (PyValue, f64) {
    if known_rows.is_empty() {
        return (PyValue::None, 0.0);
    }

    let mut scored: Vec<(f64, &PyValue)> = Vec::with_capacity(known_rows.len());
    for kr in known_rows {
        let mut sim = 0.05;
        let mut compared = 0usize;
        for (ci, col) in columns.iter().enumerate() {
            if ci == target_idx {
                continue;
            }
            let Some((_, qv)) = query.iter().find(|(k, _)| k.eq_ignore_ascii_case(col)) else {
                continue;
            };
            if matches!(qv, PyValue::None) {
                continue;
            }
            let kv = kr.get(ci).unwrap_or(&PyValue::None);
            if matches!(kv, PyValue::None) {
                continue;
            }
            compared += 1;
            if let (Some(qf), Some(kf)) = (qv.as_float(), kv.as_float()) {
                let scale = qf.abs().max(kf.abs()).max(1.0);
                let dist = (qf - kf).abs() / scale;
                sim += 1.0 / (1.0 + dist * 4.0);
            } else if qv.to_str_basic().eq_ignore_ascii_case(&kv.to_str_basic()) {
                sim += 1.5;
            }
        }
        let weight = if compared > 0 {
            sim / compared as f64
        } else {
            1.0
        };
        scored.push((weight, kr.get(target_idx).unwrap_or(&PyValue::None)));
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    let k = scored.len().min(3);
    let top = &scored[..k];

    if is_numeric_target {
        let wsum: f64 = top.iter().map(|(w, _)| *w).sum::<f64>().max(1e-9);
        let pred: f64 = top
            .iter()
            .map(|(w, v)| *w * v.as_float().unwrap_or(0.0))
            .sum::<f64>()
            / wsum;
        let rounded = (pred * 100.0).round() / 100.0;
        let conf = ((top[0].0 / (top[0].0 + 0.35)) * 1000.0).round() / 1000.0;
        (PyValue::Float(rounded), conf.clamp(0.5, 0.99))
    } else {
        let mut votes: Vec<(PyValue, f64)> = Vec::new();
        let mut total_w = 0.0;
        for (w, v) in top {
            total_w += *w;
            if let Some((_, acc)) = votes.iter_mut().find(|(lbl, _)| lbl.py_eq(v)) {
                *acc += *w;
            } else {
                votes.push(((*v).clone(), *w));
            }
        }
        votes.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
        let (best_lbl, best_w) = votes.into_iter().next().unwrap_or((PyValue::None, 0.0));
        let conf = if total_w > 1e-9 {
            ((best_w / total_w) * 1000.0).round() / 1000.0
        } else {
            0.0
        };
        (best_lbl, conf)
    }
}

pub(crate) fn build_sap_ai_pkg() -> PyValue {
    let m = PyModule::new("sap.ai");
    m.borrow_mut()
        .attrs
        .insert("rpt1".to_owned(), build_sap_rpt_1_module("sap.ai.rpt1"));
    PyValue::Module(m)
}

// ==================== a2a (Agent-to-Agent Protocol) ====================

fn agent_card_to_json(val: &PyValue) -> serde_json::Value {
    let name = get_inst_str(val, "name").unwrap_or_else(|| "SAP Enterprise Agent".to_owned());
    let description = get_inst_str(val, "description").unwrap_or_default();
    let url = get_inst_str(val, "url")
        .unwrap_or_else(|| "https://agent.sandbox.sap.internal/a2a".to_owned());
    let version = get_inst_str(val, "version").unwrap_or_else(|| "1.0.0".to_owned());
    let protocol_version =
        get_inst_str(val, "protocol_version").unwrap_or_else(|| "0.2.5".to_owned());

    let mut skills_json = Vec::new();
    if let Some(PyValue::List(skills_l)) = get_inst_attr(val, "skills") {
        for (idx, sk) in skills_l.borrow().iter().enumerate() {
            match sk {
                PyValue::Dict(_) => {
                    if let Ok(jv) = sk.to_json() {
                        skills_json.push(jv);
                    }
                }
                PyValue::Str(s) => {
                    skills_json.push(serde_json::json!({
                        "id": format!("skill-{}", idx + 1),
                        "name": s,
                        "description": s,
                    }));
                }
                _ => {
                    let sid =
                        get_inst_str(sk, "id").unwrap_or_else(|| format!("skill-{}", idx + 1));
                    let sname = get_inst_str(sk, "name").unwrap_or_else(|| sid.clone());
                    let sdesc = get_inst_str(sk, "description").unwrap_or_default();
                    let tags = get_inst_attr(sk, "tags")
                        .and_then(|v| v.to_json().ok())
                        .unwrap_or_else(|| serde_json::json!([]));
                    let examples = get_inst_attr(sk, "examples")
                        .and_then(|v| v.to_json().ok())
                        .unwrap_or_else(|| serde_json::json!([]));
                    skills_json.push(serde_json::json!({
                        "id": sid,
                        "name": sname,
                        "description": sdesc,
                        "tags": tags,
                        "examples": examples,
                    }));
                }
            }
        }
    }

    let capabilities = get_inst_attr(val, "capabilities")
        .and_then(|v| v.to_json().ok())
        .unwrap_or_else(|| {
            serde_json::json!({
                "streaming": false,
                "pushNotifications": false,
                "stateTransitionHistory": true
            })
        });

    serde_json::json!({
        "name": name,
        "description": description,
        "url": url,
        "version": version,
        "protocolVersion": protocol_version,
        "provider": {
            "organization": "SAP Business AI Platform",
            "url": "https://www.sap.com/products/artificial-intelligence.html"
        },
        "capabilities": capabilities,
        "defaultInputModes": ["text/plain", "application/json"],
        "defaultOutputModes": ["text/plain", "application/json"],
        "skills": skills_json,
        "wellKnownPath": "/.well-known/agent.json"
    })
}

pub(crate) fn build_a2a_module(mod_name: &str) -> PyValue {
    let skill_cls = make_simple_model_class(
        "AgentSkill",
        &["id", "name", "description", "tags", "examples"],
        &[],
    );

    let card_cls = PyClass::new("AgentCard", Vec::new());
    {
        let cc = Rc::clone(&card_cls);
        let mut attrs = card_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("AgentCard.__new__", move |_, args, kwargs| {
                let inst = PyInstance::instantiate(Rc::clone(&cc));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs
                        .insert("version".to_owned(), PyValue::Str("1.0.0".to_owned()));
                    b.attrs
                        .insert("skills".to_owned(), PyValue::list(Vec::new()));
                    for (idx, field) in ["name", "description", "url", "skills"].iter().enumerate()
                    {
                        if let Some(v) = args.get(idx + 1) {
                            b.attrs.insert((*field).to_owned(), v.clone());
                        }
                    }
                    for (k, v) in kwargs {
                        b.attrs.insert(k, v);
                    }
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "to_dict".to_owned(),
            PyValue::native_fn("AgentCard.to_dict", |_, args, _| {
                let val = args.first().cloned().unwrap_or(PyValue::None);
                Ok(PyValue::from_json(&agent_card_to_json(&val)))
            }),
        );

        attrs.insert(
            "to_well_known_json".to_owned(),
            PyValue::native_fn("AgentCard.to_well_known_json", |_, args, _| {
                let val = args.first().cloned().unwrap_or(PyValue::None);
                let json = serde_json::to_string_pretty(&agent_card_to_json(&val))
                    .unwrap_or_else(|_| "{}".to_owned());
                Ok(PyValue::Str(json))
            }),
        );

        let json_fn = attrs.get("to_well_known_json").cloned().unwrap();
        attrs.insert("__str__".to_owned(), json_fn.clone());
        attrs.insert("__repr__".to_owned(), json_fn);
    }

    let m = PyModule::new(mod_name);
    {
        let mut a = m.borrow_mut();
        a.attrs
            .insert("AgentCard".to_owned(), PyValue::Class(card_cls));
        a.attrs
            .insert("AgentSkill".to_owned(), PyValue::Class(skill_cls));
    }
    PyValue::Module(m)
}
