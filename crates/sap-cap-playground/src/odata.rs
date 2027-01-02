//! Full OData V4 HTTP Request Router, `$filter` Parser, RBAC Engine (`@requires`/`@restrict`),
//! CAP 10 Validation Engine (`ASSERT_NOT_NULL`, `@assert.range`), and JS Handler Lifecycle Runner.

use crate::cds_parser::{
    ActionKind, CdsAction, CdsEntity, CdsModel, CdsService, annotation_get, annotation_truthy,
    service_slug,
};
use crate::db::{
    CapDatabase, CqlSelect, FilterExpr, OrderBy, UpdateOp, eval_filter, parse_sql_where_filter,
};
use crate::js_vm::{CapJsSession, JsError, JsProgram, JsRequestInput};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    CloudEvent, FuelMeter, RuntimeContext, VirtualHttpRequest, VirtualHttpResponse,
    VirtualMeshHandler,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAX_BATCH_REQUESTS: usize = 50;
const BATCH_SUBREQUEST_FUEL: u64 = 100;

/// Dispatch a single OData V4/V2 `VirtualHttpRequest` against the compiled CAP workspace.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_odata_request<'m>(
    model: &CdsModel,
    js_bindings: &BTreeMap<String, Vec<JsProgram>>,
    db: &mut CapDatabase,
    req: &VirtualHttpRequest,
    ctx: &RuntimeContext,
    fuel: &mut FuelMeter,
    console: &mut ConsoleBuffer,
    mesh: Option<&mut (dyn VirtualMeshHandler + 'm)>,
) -> VirtualHttpResponse {
    let mut events = Vec::new();
    dispatch_odata_request_with_events(
        model,
        js_bindings,
        db,
        req,
        ctx,
        fuel,
        console,
        mesh,
        &mut events,
        0,
    )
}

/// Dispatch a single OData V4/V2 `VirtualHttpRequest`, capturing any emitted `CloudEvent`s.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_odata_request_with_events<'m>(
    model: &CdsModel,
    js_bindings: &BTreeMap<String, Vec<JsProgram>>,
    db: &mut CapDatabase,
    req: &VirtualHttpRequest,
    ctx: &RuntimeContext,
    fuel: &mut FuelMeter,
    console: &mut ConsoleBuffer,
    mut mesh: Option<&mut (dyn VirtualMeshHandler + 'm)>,
    emitted_events: &mut Vec<CloudEvent>,
    batch_depth: usize,
) -> VirtualHttpResponse {
    let method = req.method.trim().to_ascii_uppercase();
    let (clean_path, merged_query) = split_path_and_query(&req.path, &req.query);
    let effective_ctx = merge_caller_context(req, ctx);

    // 1. Service index at `/`, `/odata/v4`, `/odata/v2`, or `/v2`
    let trimmed_path = clean_path.trim_end_matches('/');
    let trimmed_lower = trimmed_path.to_ascii_lowercase();
    if trimmed_path.is_empty()
        || trimmed_lower == "/odata/v4"
        || trimmed_lower == "/odata/v2"
        || trimmed_lower == "/v2"
    {
        if method != "GET" {
            return VirtualHttpResponse::error(
                405,
                "METHOD_NOT_ALLOWED",
                "Service index only supports GET",
            );
        }
        return build_service_index(model);
    }

    let is_v2 = trimmed_lower.starts_with("/v2/") || trimmed_lower.starts_with("/odata/v2/");

    // 2. Match a mounted CdsService
    let Some((svc, remainder)) = match_service(model, &clean_path) else {
        return VirtualHttpResponse::error(
            404,
            "SERVICE_NOT_FOUND",
            format!("No CAP OData service mounted at '{clean_path}'"),
        );
    };

    let rem = remainder.trim_matches('/');

    // 3. Service document: GET /odata/v4/<svc>/ or /v2/<svc>/
    if rem.is_empty() {
        if method != "GET" {
            return VirtualHttpResponse::error(
                405,
                "METHOD_NOT_ALLOWED",
                "OData service document only supports GET",
            );
        }
        return build_service_document(svc);
    }

    // 4. $metadata: GET /odata/v4/<svc>/$metadata
    if rem.eq_ignore_ascii_case("$metadata") {
        return VirtualHttpResponse::text(
            200,
            "application/xml; charset=utf-8",
            model.to_odata_edmx(&svc.name),
        );
    }

    // 5. $batch: POST /odata/v4/<svc>/$batch (JSON OData V4 batch)
    if rem.eq_ignore_ascii_case("$batch") {
        if method != "POST" {
            return VirtualHttpResponse::error(
                405,
                "METHOD_NOT_ALLOWED",
                "OData V4 $batch requires POST",
            );
        }
        if batch_depth > 0 {
            return VirtualHttpResponse::error(
                400,
                "BATCH_NESTED_NOT_ALLOWED",
                "Nested OData V4 $batch requests are not allowed on SAP Business AI Platform",
            );
        }
        return handle_json_batch(
            model,
            svc,
            js_bindings,
            db,
            req,
            &effective_ctx,
            fuel,
            console,
            mesh,
            emitted_events,
            batch_depth,
        );
    }

    // 6. Parse entity / key / action / function route segments
    let segments: Vec<&str> = rem.split('/').filter(|s| !s.is_empty()).collect();

    // Case A: Bound action or function:
    //   `Books(201)/discount` or `Books(201)/CatalogService.discount` or `Books/201/discount`
    if segments.len() >= 2 {
        let (first_name, first_key) = split_segment_and_parens(segments[0]);
        if let Some(ent) = find_service_entity(svc, first_name) {
            if let Some(key_raw) = first_key {
                // segments[1] is action/function name (optionally prefixed with service name)
                let (act_seg, act_args_raw) = split_segment_and_parens(segments[1]);
                let act_name = act_seg.rsplit('.').next().unwrap_or(act_seg);
                if let Some(action) = find_bound_action(ent, act_name) {
                    let key_map = parse_key_params(key_raw, ent);
                    return handle_action_or_function(
                        model,
                        svc,
                        Some(ent),
                        Some(key_map),
                        action,
                        act_args_raw,
                        &method,
                        req,
                        &merged_query,
                        &effective_ctx,
                        js_bindings,
                        db,
                        fuel,
                        console,
                        mesh.as_deref_mut(),
                        emitted_events,
                        is_v2,
                    );
                }
            } else if segments.len() == 3 {
                let (act_seg, act_args_raw) = split_segment_and_parens(segments[2]);
                let act_name = act_seg.rsplit('.').next().unwrap_or(act_seg);
                if let Some(action) = find_bound_action(ent, act_name) {
                    let key_map = parse_key_params(segments[1], ent);
                    return handle_action_or_function(
                        model,
                        svc,
                        Some(ent),
                        Some(key_map),
                        action,
                        act_args_raw,
                        &method,
                        req,
                        &merged_query,
                        &effective_ctx,
                        js_bindings,
                        db,
                        fuel,
                        console,
                        mesh.as_deref_mut(),
                        emitted_events,
                        is_v2,
                    );
                }
            } else if segments.len() == 2 {
                // `/Books/201` shorthand for single entity by key
                let key_map = parse_key_params(segments[1], ent);
                return handle_single_entity(
                    model,
                    svc,
                    ent,
                    key_map,
                    &method,
                    req,
                    &merged_query,
                    &effective_ctx,
                    js_bindings,
                    db,
                    fuel,
                    console,
                    mesh.as_deref_mut(),
                    emitted_events,
                );
            }
        }
    }

    // Case B: Single segment: unbound action/function, entity collection, or `EntitySet(key)`
    if segments.len() == 1 {
        let (seg_name, parens_raw) = split_segment_and_parens(segments[0]);
        let short_seg = seg_name.rsplit('.').next().unwrap_or(seg_name);

        // Check unbound action/function on service
        if let Some(action) = svc
            .actions
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(short_seg))
        {
            return handle_action_or_function(
                model,
                svc,
                None,
                None,
                action,
                parens_raw,
                &method,
                req,
                &merged_query,
                &effective_ctx,
                js_bindings,
                db,
                fuel,
                console,
                mesh.as_deref_mut(),
                emitted_events,
                is_v2,
            );
        }

        // Check entity set on service
        if let Some(ent) = find_service_entity(svc, short_seg) {
            if let Some(key_raw) = parens_raw {
                let key_map = parse_key_params(key_raw, ent);
                return handle_single_entity(
                    model,
                    svc,
                    ent,
                    key_map,
                    &method,
                    req,
                    &merged_query,
                    &effective_ctx,
                    js_bindings,
                    db,
                    fuel,
                    console,
                    mesh.as_deref_mut(),
                    emitted_events,
                );
            }
            return handle_entity_collection(
                model,
                svc,
                ent,
                &method,
                req,
                &merged_query,
                &effective_ctx,
                js_bindings,
                db,
                fuel,
                console,
                mesh,
                emitted_events,
            );
        }
    }

    VirtualHttpResponse::error(
        404,
        "ENTITY_NOT_FOUND",
        format!("Resource '{rem}' not found in CAP service '{}'", svc.name),
    )
}

// ---------------------------------------------------------------------------
// Service Index, Service Document, $batch
// ---------------------------------------------------------------------------

fn build_service_index(model: &CdsModel) -> VirtualHttpResponse {
    let services: Vec<Value> = model
        .services
        .values()
        .map(|s| {
            json!({
                "name": s.name,
                "path": s.path,
                "metadata": format!("{}/$metadata", s.path.trim_end_matches('/')),
                "entitySets": s.entities.iter().map(|e| &e.short_name).collect::<Vec<_>>(),
                "actions": s.actions.iter().filter(|a| a.kind == ActionKind::Action).map(|a| &a.name).collect::<Vec<_>>(),
                "functions": s.actions.iter().filter(|a| a.kind == ActionKind::Function).map(|a| &a.name).collect::<Vec<_>>(),
            })
        })
        .collect();
    VirtualHttpResponse::json_ok(json!({
        "platform": "SAP Business AI Platform",
        "runtime": "CAP OData V4",
        "services": services
    }))
}

fn build_service_document(svc: &CdsService) -> VirtualHttpResponse {
    let value: Vec<Value> = svc
        .entities
        .iter()
        .map(|e| {
            json!({
                "name": e.short_name,
                "kind": "EntitySet",
                "url": e.short_name
            })
        })
        .collect();
    VirtualHttpResponse::json_ok(json!({
        "@odata.context": "$metadata",
        "value": value
    }))
}

#[allow(clippy::too_many_arguments)]
fn handle_json_batch<'m>(
    model: &CdsModel,
    svc: &CdsService,
    js_bindings: &BTreeMap<String, Vec<JsProgram>>,
    db: &mut CapDatabase,
    req: &VirtualHttpRequest,
    effective_ctx: &RuntimeContext,
    fuel: &mut FuelMeter,
    console: &mut ConsoleBuffer,
    mut mesh: Option<&mut (dyn VirtualMeshHandler + 'm)>,
    emitted_events: &mut Vec<CloudEvent>,
    batch_depth: usize,
) -> VirtualHttpResponse {
    if batch_depth > 0 {
        return VirtualHttpResponse::error(
            400,
            "BATCH_NESTED_NOT_ALLOWED",
            "Nested OData V4 $batch requests are not allowed on SAP Business AI Platform",
        );
    }
    let body_str = req.body.as_deref().unwrap_or("{}");
    let parsed: Value = match serde_json::from_str(body_str) {
        Ok(v) => v,
        Err(e) => {
            return VirtualHttpResponse::error(
                400,
                "INVALID_BATCH_JSON",
                format!("Invalid OData V4 $batch JSON body: {e}"),
            );
        }
    };
    let Some(requests) = parsed.get("requests").and_then(Value::as_array) else {
        return VirtualHttpResponse::error(
            400,
            "INVALID_BATCH_FORMAT",
            "OData V4 JSON $batch payload must contain a 'requests' array",
        );
    };
    if requests.len() > MAX_BATCH_REQUESTS {
        return VirtualHttpResponse::error(
            400,
            "BATCH_TOO_MANY_REQUESTS",
            format!(
                "OData V4 $batch contains {} sub-requests, exceeding the limit of {MAX_BATCH_REQUESTS} on SAP Business AI Platform",
                requests.len()
            ),
        );
    }

    let base = svc.path.trim_end_matches('/');
    let mut responses = Vec::with_capacity(requests.len());

    for (idx, sub) in requests.iter().enumerate() {
        if let Err(err) = fuel.consume(BATCH_SUBREQUEST_FUEL) {
            return VirtualHttpResponse::error(500, "SANDBOX_LIMIT", err.to_string());
        }
        let id = sub
            .get("id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| (idx + 1).to_string());
        let sub_method = sub
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let sub_url = sub.get("url").and_then(Value::as_str).unwrap_or("");
        let full_path = if sub_url.starts_with('/') {
            sub_url.to_owned()
        } else {
            format!("{base}/{sub_url}")
        };
        let sub_body = sub.get("body").map(|b| {
            if let Some(s) = b.as_str() {
                s.to_owned()
            } else {
                serde_json::to_string(b).unwrap_or_default()
            }
        });
        let mut sub_headers = BTreeMap::new();
        if let Some(Value::Object(h)) = sub.get("headers") {
            for (k, v) in h {
                if let Some(s) = v.as_str() {
                    sub_headers.insert(k.clone(), s.to_owned());
                }
            }
        }

        let sub_req = VirtualHttpRequest {
            method: sub_method,
            path: full_path,
            headers: sub_headers,
            query: BTreeMap::new(),
            body: sub_body,
            user: effective_ctx.user.clone(),
            roles: effective_ctx.roles.clone(),
            scopes: effective_ctx.scopes.clone(),
        };

        let sub_resp = dispatch_odata_request_with_events(
            model,
            js_bindings,
            db,
            &sub_req,
            effective_ctx,
            fuel,
            console,
            mesh.as_deref_mut(),
            emitted_events,
            batch_depth + 1,
        );
        let body_json = sub_resp.json.unwrap_or(Value::String(sub_resp.body));
        responses.push(json!({
            "id": id,
            "status": sub_resp.status,
            "headers": sub_resp.headers,
            "body": body_json
        }));
    }

    VirtualHttpResponse::json_ok(json!({ "responses": responses }))
}

// ---------------------------------------------------------------------------
// Entity Collection (`GET /Books`, `POST /Books`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn handle_entity_collection<'m>(
    model: &CdsModel,
    svc: &CdsService,
    ent: &CdsEntity,
    method: &str,
    req: &VirtualHttpRequest,
    query: &BTreeMap<String, String>,
    ctx: &RuntimeContext,
    js_bindings: &BTreeMap<String, Vec<JsProgram>>,
    db: &mut CapDatabase,
    fuel: &mut FuelMeter,
    console: &mut ConsoleBuffer,
    mesh: Option<&mut (dyn VirtualMeshHandler + 'm)>,
    emitted_events: &mut Vec<CloudEvent>,
) -> VirtualHttpResponse {
    match method {
        "GET" => {
            if let Some(err) = check_rbac(svc, Some(ent), None, "READ", ctx) {
                return err;
            }
            let mut cql = match parse_odata_query(query) {
                Ok(q) => q,
                Err(msg) => return VirtualHttpResponse::error(400, "INVALID_QUERY", msg),
            };
            let restrict_filter = build_restrict_where_filter(svc, ent, "READ", ctx);
            if let Some(ref rf) = restrict_filter {
                cql.filter = Some(match cql.filter {
                    Some(existing) => FilterExpr::And(Box::new(existing), Box::new(rf.clone())),
                    None => rf.clone(),
                });
            }
            cql.locale = extract_request_locale(req, query, ctx);
            let include_count = query
                .get("$count")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"));

            let mut js_input = JsRequestInput {
                event: "READ".to_owned(),
                entity: Some(ent.short_name.clone()),
                data: Value::Object(Map::new()),
                params: Vec::new(),
                headers: req.headers.clone(),
                query: query.clone(),
            };

            let target_table = ent.projection_on.as_deref().unwrap_or(&ent.short_name);
            let programs = programs_for_service(js_bindings, svc);

            let result = (|| -> Result<(Value, Option<usize>), JsError> {
                if programs.is_empty() {
                    let cnt = if include_count {
                        Some(
                            db.count(target_table, model, cql.filter.as_ref())
                                .unwrap_or(0),
                        )
                    } else {
                        None
                    };
                    let rows = db
                        .select(target_table, model, &cql)
                        .map_err(|e| JsError::Runtime(e.to_string()))?;
                    let val = Value::Array(
                        rows.into_iter()
                            .map(|r| Value::Object(r.into_iter().collect()))
                            .collect(),
                    );
                    return Ok((val, cnt));
                }

                let mut session = CapJsSession::new_with_bindings(
                    &svc.name,
                    &programs,
                    Some(js_bindings),
                    db,
                    model,
                    fuel,
                    console,
                    ctx,
                    mesh,
                )?;
                session.run_before(&mut js_input)?;

                let (rows_val, total_count) = if let Some(custom) = session.run_on(&js_input)? {
                    let filtered_custom = if let Some(ref rf) = restrict_filter {
                        filter_json_rows_by_restrict(custom, rf)
                    } else {
                        custom
                    };
                    let cnt = if include_count {
                        filtered_custom.as_array().map(Vec::len)
                    } else {
                        None
                    };
                    (filtered_custom, cnt)
                } else {
                    let cnt = if include_count {
                        Some(
                            session
                                .db()
                                .count(target_table, model, cql.filter.as_ref())
                                .unwrap_or(0),
                        )
                    } else {
                        None
                    };
                    let rows = session
                        .db()
                        .select(target_table, model, &cql)
                        .map_err(|e| JsError::Runtime(e.to_string()))?;
                    let val = Value::Array(
                        rows.into_iter()
                            .map(|r| Value::Object(r.into_iter().collect()))
                            .collect(),
                    );
                    (val, cnt)
                };

                let after_val = session.run_after(&js_input, rows_val)?;
                emitted_events.extend(session.take_emitted_events());
                Ok((after_val, total_count))
            })();

            let (final_val, total_count) = match result {
                Ok(pair) => pair,
                Err(e) => return js_error_to_http(e),
            };

            let mut resp_obj = Map::new();
            resp_obj.insert(
                "@odata.context".into(),
                json!(format!("$metadata#{}", ent.short_name)),
            );
            if let Some(c) = total_count {
                resp_obj.insert("@odata.count".into(), json!(c));
            }
            resp_obj.insert(
                "value".into(),
                if final_val.is_array() {
                    final_val
                } else {
                    Value::Array(vec![final_val])
                },
            );
            VirtualHttpResponse::json_ok(Value::Object(resp_obj))
        }
        "POST" => {
            if let Some(err) = check_rbac(svc, Some(ent), None, "CREATE", ctx) {
                return err;
            }
            if is_readonly(svc, ent) {
                return VirtualHttpResponse::error(
                    405,
                    "ENTITY_IS_READ_ONLY",
                    format!(
                        "Entity '{}' is @readonly and cannot be created",
                        ent.short_name
                    ),
                );
            }
            let payload = match parse_json_body(req.body.as_deref()) {
                Ok(v) => v,
                Err(resp) => return resp,
            };

            let mut js_input = JsRequestInput {
                event: "CREATE".to_owned(),
                entity: Some(ent.short_name.clone()),
                data: payload,
                params: Vec::new(),
                headers: req.headers.clone(),
                query: query.clone(),
            };

            let programs = programs_for_service(js_bindings, svc);
            let target_table = ent.projection_on.as_deref().unwrap_or(&ent.short_name);
            let user = ctx.effective_user().to_owned();
            let date = ctx.date.clone().unwrap_or_else(|| "2027-01-01".to_owned());

            let final_val = if programs.is_empty() {
                if let Some(err) = validate_entity_payload(model, ent, &js_input.data, true) {
                    return err;
                }
                let row: BTreeMap<String, Value> = match &js_input.data {
                    Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    _ => BTreeMap::new(),
                };
                match db.insert(target_table, model, vec![row], &user, &date) {
                    Ok(mut rows) => {
                        Value::Object(rows.pop().unwrap_or_default().into_iter().collect())
                    }
                    Err(e) => {
                        return VirtualHttpResponse::error(400, "DB_INSERT_ERROR", e.to_string());
                    }
                }
            } else {
                let mut session = match CapJsSession::new_with_bindings(
                    &svc.name,
                    &programs,
                    Some(js_bindings),
                    db,
                    model,
                    fuel,
                    console,
                    ctx,
                    mesh,
                ) {
                    Ok(s) => s,
                    Err(e) => return js_error_to_http(e),
                };
                if let Err(e) = session.run_before(&mut js_input) {
                    return js_error_to_http(e);
                }
                if let Some(err) = validate_entity_payload(model, ent, &js_input.data, true) {
                    return err;
                }
                let created_val = match session.run_on(&js_input) {
                    Ok(Some(custom)) => custom,
                    Ok(None) => {
                        let row: BTreeMap<String, Value> = match &js_input.data {
                            Value::Object(m) => {
                                m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                            }
                            _ => BTreeMap::new(),
                        };
                        match session
                            .db_mut()
                            .insert(target_table, model, vec![row], &user, &date)
                        {
                            Ok(mut rows) => {
                                Value::Object(rows.pop().unwrap_or_default().into_iter().collect())
                            }
                            Err(e) => {
                                return VirtualHttpResponse::error(
                                    400,
                                    "DB_INSERT_ERROR",
                                    e.to_string(),
                                );
                            }
                        }
                    }
                    Err(e) => return js_error_to_http(e),
                };
                let after = match session.run_after(&js_input, created_val) {
                    Ok(v) => v,
                    Err(e) => return js_error_to_http(e),
                };
                emitted_events.extend(session.take_emitted_events());
                after
            };

            VirtualHttpResponse::json(201, with_entity_context(final_val, &ent.short_name))
        }
        _ => VirtualHttpResponse::error(
            405,
            "METHOD_NOT_ALLOWED",
            format!(
                "Method '{method}' is not supported on entity collection '{}'",
                ent.short_name
            ),
        ),
    }
}

// ---------------------------------------------------------------------------
// Single Entity (`GET/PATCH/PUT/DELETE /Books(201)`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn handle_single_entity<'m>(
    model: &CdsModel,
    svc: &CdsService,
    ent: &CdsEntity,
    key_map: BTreeMap<String, Value>,
    method: &str,
    req: &VirtualHttpRequest,
    query: &BTreeMap<String, String>,
    ctx: &RuntimeContext,
    js_bindings: &BTreeMap<String, Vec<JsProgram>>,
    db: &mut CapDatabase,
    fuel: &mut FuelMeter,
    console: &mut ConsoleBuffer,
    mesh: Option<&mut (dyn VirtualMeshHandler + 'm)>,
    emitted_events: &mut Vec<CloudEvent>,
) -> VirtualHttpResponse {
    let target_table = ent.projection_on.as_deref().unwrap_or(&ent.short_name);
    let programs = programs_for_service(js_bindings, svc);
    let key_param = Value::Object(
        key_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );

    match method {
        "GET" => {
            if let Some(err) = check_rbac(svc, Some(ent), None, "READ", ctx) {
                return err;
            }
            let mut cql = match parse_odata_query(query) {
                Ok(q) => q,
                Err(msg) => return VirtualHttpResponse::error(400, "INVALID_QUERY", msg),
            };
            cql.locale = extract_request_locale(req, query, ctx);
            let base_key_filter = FilterExpr::MapMatch(key_map);
            cql.filter = Some(
                if let Some(rf) = build_restrict_where_filter(svc, ent, "READ", ctx) {
                    FilterExpr::And(Box::new(base_key_filter), Box::new(rf))
                } else {
                    base_key_filter
                },
            );
            cql.limit = Some(1);

            let mut js_input = JsRequestInput {
                event: "READ".to_owned(),
                entity: Some(ent.short_name.clone()),
                data: Value::Object(Map::new()),
                params: vec![key_param],
                headers: req.headers.clone(),
                query: query.clone(),
            };

            let final_val = if programs.is_empty() {
                match db.select(target_table, model, &cql) {
                    Ok(mut rows) => {
                        let Some(first) = rows.pop() else {
                            return VirtualHttpResponse::error(
                                404,
                                "NOT_FOUND",
                                format!("Entity '{}' not found", ent.short_name),
                            );
                        };
                        Value::Object(first.into_iter().collect())
                    }
                    Err(e) => return VirtualHttpResponse::error(404, "NOT_FOUND", e.to_string()),
                }
            } else {
                let mut session = match CapJsSession::new_with_bindings(
                    &svc.name,
                    &programs,
                    Some(js_bindings),
                    db,
                    model,
                    fuel,
                    console,
                    ctx,
                    mesh,
                ) {
                    Ok(s) => s,
                    Err(e) => return js_error_to_http(e),
                };
                if let Err(e) = session.run_before(&mut js_input) {
                    return js_error_to_http(e);
                }
                let entity_val = match session.run_on(&js_input) {
                    Ok(Some(v)) => v,
                    Ok(None) => match session.db().select(target_table, model, &cql) {
                        Ok(mut rows) => {
                            let Some(first) = rows.pop() else {
                                return VirtualHttpResponse::error(
                                    404,
                                    "NOT_FOUND",
                                    format!("Entity '{}' not found", ent.short_name),
                                );
                            };
                            Value::Object(first.into_iter().collect())
                        }
                        Err(e) => {
                            return VirtualHttpResponse::error(404, "NOT_FOUND", e.to_string());
                        }
                    },
                    Err(e) => return js_error_to_http(e),
                };
                let after = match session.run_after(&js_input, entity_val) {
                    Ok(v) => v,
                    Err(e) => return js_error_to_http(e),
                };
                emitted_events.extend(session.take_emitted_events());
                after
            };

            VirtualHttpResponse::json_ok(with_entity_context(final_val, &ent.short_name))
        }
        "PATCH" | "PUT" => {
            if let Some(err) = check_rbac(svc, Some(ent), None, "UPDATE", ctx) {
                return err;
            }
            if is_readonly(svc, ent) || annotation_truthy(&ent.annotations, "insertonly") {
                return VirtualHttpResponse::error(
                    405,
                    "ENTITY_IS_READ_ONLY",
                    format!("Entity '{}' does not allow updates", ent.short_name),
                );
            }
            let payload = match parse_json_body(req.body.as_deref()) {
                Ok(v) => v,
                Err(resp) => return resp,
            };

            let mut js_input = JsRequestInput {
                event: "UPDATE".to_owned(),
                entity: Some(ent.short_name.clone()),
                data: payload,
                params: vec![key_param],
                headers: req.headers.clone(),
                query: query.clone(),
            };

            let final_val = if programs.is_empty() {
                if let Some(err) = validate_entity_payload(model, ent, &js_input.data, false) {
                    return err;
                }
                let mut patch = BTreeMap::new();
                if let Value::Object(m) = &js_input.data {
                    for (k, v) in m {
                        patch.insert(k.clone(), UpdateOp::Set(v.clone()));
                    }
                }
                let filter = FilterExpr::MapMatch(key_map.clone());
                match db.update(target_table, Some(&filter), &patch) {
                    Ok(0) => {
                        return VirtualHttpResponse::error(
                            404,
                            "NOT_FOUND",
                            format!("Entity '{}' not found for update", ent.short_name),
                        );
                    }
                    Ok(_) => {
                        let q = CqlSelect {
                            filter: Some(FilterExpr::MapMatch(key_map)),
                            limit: Some(1),
                            ..CqlSelect::default()
                        };
                        let row = db
                            .select(target_table, model, &q)
                            .ok()
                            .and_then(|mut r| r.pop())
                            .unwrap_or_default();
                        Value::Object(row.into_iter().collect())
                    }
                    Err(e) => {
                        return VirtualHttpResponse::error(400, "DB_UPDATE_ERROR", e.to_string());
                    }
                }
            } else {
                let mut session = match CapJsSession::new_with_bindings(
                    &svc.name,
                    &programs,
                    Some(js_bindings),
                    db,
                    model,
                    fuel,
                    console,
                    ctx,
                    mesh,
                ) {
                    Ok(s) => s,
                    Err(e) => return js_error_to_http(e),
                };
                if let Err(e) = session.run_before(&mut js_input) {
                    return js_error_to_http(e);
                }
                if let Some(err) = validate_entity_payload(model, ent, &js_input.data, false) {
                    return err;
                }
                let updated_val = match session.run_on(&js_input) {
                    Ok(Some(v)) => v,
                    Ok(None) => {
                        let mut patch = BTreeMap::new();
                        if let Value::Object(m) = &js_input.data {
                            for (k, v) in m {
                                patch.insert(k.clone(), UpdateOp::Set(v.clone()));
                            }
                        }
                        let filter = FilterExpr::MapMatch(key_map.clone());
                        match session.db_mut().update(target_table, Some(&filter), &patch) {
                            Ok(0) => {
                                return VirtualHttpResponse::error(
                                    404,
                                    "NOT_FOUND",
                                    format!("Entity '{}' not found for update", ent.short_name),
                                );
                            }
                            Ok(_) => {
                                let q = CqlSelect {
                                    filter: Some(FilterExpr::MapMatch(key_map)),
                                    limit: Some(1),
                                    ..CqlSelect::default()
                                };
                                let row = session
                                    .db()
                                    .select(target_table, model, &q)
                                    .ok()
                                    .and_then(|mut r| r.pop())
                                    .unwrap_or_default();
                                Value::Object(row.into_iter().collect())
                            }
                            Err(e) => {
                                return VirtualHttpResponse::error(
                                    400,
                                    "DB_UPDATE_ERROR",
                                    e.to_string(),
                                );
                            }
                        }
                    }
                    Err(e) => return js_error_to_http(e),
                };
                let after = match session.run_after(&js_input, updated_val) {
                    Ok(v) => v,
                    Err(e) => return js_error_to_http(e),
                };
                emitted_events.extend(session.take_emitted_events());
                after
            };

            VirtualHttpResponse::json_ok(with_entity_context(final_val, &ent.short_name))
        }
        "DELETE" => {
            if let Some(err) = check_rbac(svc, Some(ent), None, "DELETE", ctx) {
                return err;
            }
            if is_readonly(svc, ent) || annotation_truthy(&ent.annotations, "insertonly") {
                return VirtualHttpResponse::error(
                    405,
                    "ENTITY_IS_READ_ONLY",
                    format!("Entity '{}' does not allow deletion", ent.short_name),
                );
            }

            let mut js_input = JsRequestInput {
                event: "DELETE".to_owned(),
                entity: Some(ent.short_name.clone()),
                data: Value::Object(
                    key_map
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
                params: vec![key_param],
                headers: req.headers.clone(),
                query: query.clone(),
            };

            let handled = if !programs.is_empty() {
                let mut session = match CapJsSession::new_with_bindings(
                    &svc.name,
                    &programs,
                    Some(js_bindings),
                    db,
                    model,
                    fuel,
                    console,
                    ctx,
                    mesh,
                ) {
                    Ok(s) => s,
                    Err(e) => return js_error_to_http(e),
                };
                if let Err(e) = session.run_before(&mut js_input) {
                    return js_error_to_http(e);
                }
                let ran = match session.run_on(&js_input) {
                    Ok(v) => v.is_some(),
                    Err(e) => return js_error_to_http(e),
                };
                emitted_events.extend(session.take_emitted_events());
                ran
            } else {
                false
            };

            if !handled {
                let filter = FilterExpr::MapMatch(key_map);
                match db.delete(target_table, Some(&filter)) {
                    Ok(0) => {
                        return VirtualHttpResponse::error(
                            404,
                            "NOT_FOUND",
                            format!("Entity '{}' not found for delete", ent.short_name),
                        );
                    }
                    Ok(_) => {}
                    Err(e) => {
                        return VirtualHttpResponse::error(400, "DB_DELETE_ERROR", e.to_string());
                    }
                }
            }

            VirtualHttpResponse::text(204, "application/json", "")
        }
        _ => VirtualHttpResponse::error(
            405,
            "METHOD_NOT_ALLOWED",
            format!(
                "Method '{method}' is not supported on entity '{}'",
                ent.short_name
            ),
        ),
    }
}

// ---------------------------------------------------------------------------
// Actions & Functions (Unbound & Bound)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn handle_action_or_function<'m>(
    model: &CdsModel,
    svc: &CdsService,
    bound_ent: Option<&CdsEntity>,
    bound_key: Option<BTreeMap<String, Value>>,
    action: &CdsAction,
    fn_args_raw: Option<&str>,
    method: &str,
    req: &VirtualHttpRequest,
    query: &BTreeMap<String, String>,
    ctx: &RuntimeContext,
    js_bindings: &BTreeMap<String, Vec<JsProgram>>,
    db: &mut CapDatabase,
    fuel: &mut FuelMeter,
    console: &mut ConsoleBuffer,
    mesh: Option<&mut (dyn VirtualMeshHandler + 'm)>,
    emitted_events: &mut Vec<CloudEvent>,
    is_v2: bool,
) -> VirtualHttpResponse {
    if is_v2 {
        if method != "GET" && method != "POST" {
            return VirtualHttpResponse::error(
                405,
                "METHOD_NOT_ALLOWED",
                format!(
                    "OData V2 function import '{}' must be invoked with GET or POST",
                    action.name
                ),
            );
        }
    } else {
        if action.kind == ActionKind::Action && method != "POST" {
            return VirtualHttpResponse::error(
                405,
                "METHOD_NOT_ALLOWED",
                format!(
                    "OData V4 action '{}' must be invoked with POST",
                    action.name
                ),
            );
        }
        if action.kind == ActionKind::Function && method != "GET" {
            return VirtualHttpResponse::error(
                405,
                "METHOD_NOT_ALLOWED",
                format!(
                    "OData V4 function '{}' must be invoked with GET",
                    action.name
                ),
            );
        }
    }

    if let Some(err) = check_rbac(svc, bound_ent, Some(action), &action.name, ctx) {
        return err;
    }

    let data = if method == "POST" && (action.kind == ActionKind::Action || is_v2) {
        let mut body_val = match parse_json_body(req.body.as_deref()) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        if is_v2 && let Value::Object(ref mut map) = body_val {
            let extra = parse_function_args(fn_args_raw, action, query);
            if let Value::Object(extra_map) = extra {
                for (k, v) in extra_map {
                    map.entry(k).or_insert(v);
                }
            }
        }
        body_val
    } else {
        parse_function_args(fn_args_raw, action, query)
    };

    let params = bound_key
        .map(|km| vec![Value::Object(km.into_iter().collect())])
        .unwrap_or_default();

    let mut js_input = JsRequestInput {
        event: action.name.clone(),
        entity: bound_ent.map(|e| e.short_name.clone()),
        data,
        params,
        headers: req.headers.clone(),
        query: query.clone(),
    };

    let programs = programs_for_service(js_bindings, svc);
    if programs.is_empty() {
        return VirtualHttpResponse::error(
            501,
            "NOT_IMPLEMENTED",
            format!("No CAP JS handler registered for '{}'", action.name),
        );
    }

    let result = (|| -> Result<Option<Value>, JsError> {
        let mut session = CapJsSession::new_with_bindings(
            &svc.name,
            &programs,
            Some(js_bindings),
            db,
            model,
            fuel,
            console,
            ctx,
            mesh,
        )?;
        session.run_before(&mut js_input)?;
        let Some(val) = session.run_on(&js_input)? else {
            emitted_events.extend(session.take_emitted_events());
            return Ok(None);
        };
        let enriched = session.run_after(&js_input, val)?;
        emitted_events.extend(session.take_emitted_events());
        Ok(Some(enriched))
    })();

    match result {
        Ok(Some(val)) => match val {
            Value::Array(items) => VirtualHttpResponse::json_ok(json!({
                "@odata.context": format!("$metadata#Collection({})", action.name),
                "value": items
            })),
            Value::Object(mut map) => {
                map.entry("@odata.context".to_owned())
                    .or_insert_with(|| json!(format!("$metadata#{}", action.name)));
                VirtualHttpResponse::json_ok(Value::Object(map))
            }
            primitive => VirtualHttpResponse::json_ok(json!({
                "@odata.context": format!("$metadata#{}", action.name),
                "value": primitive
            })),
        },
        Ok(None) => VirtualHttpResponse::error(
            501,
            "NOT_IMPLEMENTED",
            format!("No 'on' handler matched '{}'", action.name),
        ),
        Err(e) => js_error_to_http(e),
    }
}

// ---------------------------------------------------------------------------
// RBAC Engine (`@requires` & `@restrict`)
// ---------------------------------------------------------------------------

fn merge_caller_context(req: &VirtualHttpRequest, ctx: &RuntimeContext) -> RuntimeContext {
    let mut merged = ctx.clone();
    if req.user.is_some() {
        merged.user = req.user.clone();
    }
    for r in &req.roles {
        if !merged.roles.contains(r) {
            merged.roles.push(r.clone());
        }
    }
    for s in &req.scopes {
        if !merged.scopes.contains(s) {
            merged.scopes.push(s.clone());
        }
    }
    merged
}

fn is_authenticated(ctx: &RuntimeContext) -> bool {
    ctx.user
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("anonymous"))
        || !ctx.roles.is_empty()
        || !ctx.scopes.is_empty()
}

fn check_rbac(
    svc: &CdsService,
    ent: Option<&CdsEntity>,
    action: Option<&CdsAction>,
    event: &str,
    ctx: &RuntimeContext,
) -> Option<VirtualHttpResponse> {
    // 1. Service-level @requires & @restrict
    if let Some(err) = check_annotations_rbac(&svc.annotations, event, ctx, &svc.name) {
        return Some(err);
    }
    // 2. Entity-level @requires & @restrict
    if let Some(e) = ent
        && let Some(err) = check_annotations_rbac(&e.annotations, event, ctx, &e.short_name)
    {
        return Some(err);
    }
    // 3. Action-level @requires & @restrict
    if let Some(a) = action
        && let Some(err) = check_annotations_rbac(&a.annotations, event, ctx, &a.name)
    {
        return Some(err);
    }
    None
}

fn check_annotations_rbac(
    anns: &BTreeMap<String, Value>,
    event: &str,
    ctx: &RuntimeContext,
    target_name: &str,
) -> Option<VirtualHttpResponse> {
    let authed = is_authenticated(ctx);

    if let Some(req_val) = annotation_get(anns, "requires") {
        let required_roles = value_to_string_vec(req_val);
        if !required_roles.is_empty()
            && !required_roles.iter().any(|r| r.eq_ignore_ascii_case("any"))
        {
            if !authed {
                return Some(VirtualHttpResponse::error(
                    401,
                    "UNAUTHORIZED",
                    format!(
                        "Authentication required to access '{target_name}' on SAP Business AI Platform"
                    ),
                ));
            }
            if !required_roles.iter().any(|r| ctx.has_role(r)) {
                return Some(VirtualHttpResponse::error(
                    403,
                    "FORBIDDEN",
                    format!(
                        "Access to '{target_name}' requires one of roles [{}]",
                        required_roles.join(", ")
                    ),
                ));
            }
        }
    }

    if let Some(restrict_val) = annotation_get(anns, "restrict") {
        let rules: Vec<&Value> = match restrict_val {
            Value::Array(arr) => arr.iter().collect(),
            Value::Object(_) => vec![restrict_val],
            _ => Vec::new(),
        };
        if !rules.is_empty() {
            let mut granted = false;
            for rule in &rules {
                let grants = rule
                    .get("grant")
                    .map(value_to_string_vec)
                    .unwrap_or_else(|| vec!["*".to_owned()]);
                let grant_matches = grants.iter().any(|g| {
                    g == "*"
                        || g.eq_ignore_ascii_case(event)
                        || (g.eq_ignore_ascii_case("WRITE")
                            && matches!(
                                event.to_ascii_uppercase().as_str(),
                                "CREATE" | "UPDATE" | "DELETE"
                            ))
                });
                if !grant_matches {
                    continue;
                }
                let tos = rule
                    .get("to")
                    .map(value_to_string_vec)
                    .unwrap_or_else(|| vec!["any".to_owned()]);
                if tos.iter().any(|role| ctx.has_role(role)) {
                    granted = true;
                    break;
                }
            }
            if !granted {
                if !authed {
                    return Some(VirtualHttpResponse::error(
                        401,
                        "UNAUTHORIZED",
                        format!("Authentication required for '{event}' on '{target_name}'"),
                    ));
                }
                return Some(VirtualHttpResponse::error(
                    403,
                    "FORBIDDEN",
                    format!(
                        "Caller is not authorized for '{event}' on '{target_name}' (@restrict)"
                    ),
                ));
            }
        }
    }

    None
}

fn build_restrict_where_filter(
    svc: &CdsService,
    ent: &CdsEntity,
    event: &str,
    ctx: &RuntimeContext,
) -> Option<FilterExpr> {
    let svc_f = extract_annotations_restrict_where(&svc.annotations, event, ctx);
    let ent_f = extract_annotations_restrict_where(&ent.annotations, event, ctx);
    match (svc_f, ent_f) {
        (Some(a), Some(b)) => Some(FilterExpr::And(Box::new(a), Box::new(b))),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn extract_annotations_restrict_where(
    anns: &BTreeMap<String, Value>,
    event: &str,
    ctx: &RuntimeContext,
) -> Option<FilterExpr> {
    let restrict_val = annotation_get(anns, "restrict")?;
    let rules: Vec<&Value> = match restrict_val {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![restrict_val],
        _ => return None,
    };
    if rules.is_empty() {
        return None;
    }

    let mut matched_wheres: Vec<FilterExpr> = Vec::new();
    let mut matched_any = false;
    let caller_user = ctx.effective_user();

    for rule in rules {
        let grants = rule
            .get("grant")
            .map(value_to_string_vec)
            .unwrap_or_else(|| vec!["*".to_owned()]);
        let grant_matches = grants.iter().any(|g| {
            g == "*"
                || g.eq_ignore_ascii_case(event)
                || (g.eq_ignore_ascii_case("WRITE")
                    && matches!(
                        event.to_ascii_uppercase().as_str(),
                        "CREATE" | "UPDATE" | "DELETE"
                    ))
        });
        if !grant_matches {
            continue;
        }
        let tos = rule
            .get("to")
            .map(value_to_string_vec)
            .unwrap_or_else(|| vec!["any".to_owned()]);
        if !tos.iter().any(|role| ctx.has_role(role)) {
            continue;
        }
        matched_any = true;

        match rule
            .get("where")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => {
                // Any matching rule without a `where` clause grants unrestricted row visibility
                return None;
            }
            Some(where_str) => {
                if let Ok(parsed) = parse_sql_where_filter(where_str, Some(caller_user)) {
                    matched_wheres.push(parsed);
                }
            }
        }
    }

    if !matched_any || matched_wheres.is_empty() {
        return None;
    }

    let mut iter = matched_wheres.into_iter();
    let first = iter.next()?;
    Some(iter.fold(first, |acc, next| {
        FilterExpr::Or(Box::new(acc), Box::new(next))
    }))
}

fn filter_json_rows_by_restrict(val: Value, rf: &FilterExpr) -> Value {
    match val {
        Value::Array(items) => {
            let kept: Vec<Value> = items
                .into_iter()
                .filter(|item| {
                    if let Value::Object(map) = item {
                        let btree: BTreeMap<String, Value> =
                            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                        eval_filter(rf, &btree)
                    } else {
                        true
                    }
                })
                .collect();
            Value::Array(kept)
        }
        other => other,
    }
}

fn value_to_string_vec(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str().map(ToOwned::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// CAP 10 Validation (`@assert.notNull` / `@mandatory` -> `ASSERT_NOT_NULL`, `@assert.range`)
// ---------------------------------------------------------------------------

fn is_readonly(svc: &CdsService, ent: &CdsEntity) -> bool {
    annotation_truthy(&svc.annotations, "readonly")
        || annotation_truthy(&ent.annotations, "readonly")
}

fn extract_request_locale(
    req: &VirtualHttpRequest,
    query: &BTreeMap<String, String>,
    ctx: &RuntimeContext,
) -> Option<String> {
    if let Some(loc) = query
        .get("$locale")
        .or_else(|| query.get("sap-language"))
        .filter(|s| !s.trim().is_empty())
    {
        return Some(loc.trim().to_owned());
    }
    if let Some(al) = req.header("accept-language") {
        let primary = al
            .split(',')
            .next()
            .unwrap_or(al)
            .split(';')
            .next()
            .unwrap_or(al)
            .trim();
        if !primary.is_empty() && primary != "*" {
            return Some(primary.to_owned());
        }
    }
    ctx.locale
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
}

fn validate_entity_payload(
    model: &CdsModel,
    ent: &CdsEntity,
    payload: &Value,
    is_create: bool,
) -> Option<VirtualHttpResponse> {
    let Value::Object(map) = payload else {
        return Some(VirtualHttpResponse::error(
            400,
            "INVALID_PAYLOAD",
            "Request body must be a JSON object",
        ));
    };

    for field in &ent.fields {
        if field.is_many || field.is_virtual {
            continue;
        }
        let col = field
            .foreign_key_col()
            .unwrap_or_else(|| field.name.clone());
        let val = map.get(&col).or_else(|| map.get(&field.name)).or_else(|| {
            map.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&col) || k.eq_ignore_ascii_case(&field.name))
                .map(|(_, v)| v)
        });

        // 1. @assert.notNull / @mandatory / not null -> CAP 10 ASSERT_NOT_NULL
        if field.is_mandatory() {
            let is_auto_id = field.is_key && field.name.eq_ignore_ascii_case("ID");
            let missing_on_create =
                is_create && !is_auto_id && field.default_value.is_none() && val.is_none();
            let explicit_null = matches!(val, Some(Value::Null));
            if missing_on_create || explicit_null {
                return Some(VirtualHttpResponse::error(
                    400,
                    "ASSERT_NOT_NULL",
                    format!(
                        "Value is required for mandatory element '{}.{}' (ASSERT_NOT_NULL)",
                        ent.short_name, field.name
                    ),
                ));
            }
        }

        // 2. @assert.range: [min, max]
        if let Some(Value::Array(bounds)) = annotation_get(&field.annotations, "assert.range")
            && bounds.len() >= 2
            && let Some(actual) = val.and_then(Value::as_f64)
        {
            let min = bounds[0].as_f64().unwrap_or(f64::NEG_INFINITY);
            let max = bounds[1].as_f64().unwrap_or(f64::INFINITY);
            if actual < min || actual > max {
                return Some(VirtualHttpResponse::error(
                    400,
                    "ASSERT_RANGE",
                    format!(
                        "Value {actual} for '{}.{}' is outside allowed range [{min}, {max}]",
                        ent.short_name, field.name
                    ),
                ));
            }
        }

        // 3. CDS enum validation (inline `field : String enum { ... }` or `type Status : String enum { ... }`)
        if let Some(actual_val) = val
            && !actual_val.is_null()
        {
            let enum_map = if !field.enum_values.is_empty() {
                Some(&field.enum_values)
            } else {
                model
                    .find_type(&field.type_name)
                    .filter(|td| !td.enum_values.is_empty())
                    .map(|td| &td.enum_values)
            };
            if let Some(emap) = enum_map {
                let allowed = emap.iter().any(|(k, v)| {
                    actual_val == v
                        || actual_val
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case(k))
                });
                if !allowed {
                    let allowed_keys: Vec<&str> = emap.keys().map(String::as_str).collect();
                    return Some(VirtualHttpResponse::error(
                        400,
                        "ASSERT_ENUM",
                        format!(
                            "Value {actual_val} for '{}.{}' is not in allowed enum [{}]",
                            ent.short_name,
                            field.name,
                            allowed_keys.join(", ")
                        ),
                    ));
                }
            }
        }
    }

    None
}

// ---------------------------------------------------------------------------
// OData Query Parameter Parsing (`$filter`, `$orderby`, `$select`, `$top`, `$skip`, `$expand`, `$search`)
// ---------------------------------------------------------------------------

fn parse_odata_query(query: &BTreeMap<String, String>) -> Result<CqlSelect, String> {
    let mut cql = CqlSelect::default();

    if let Some(select) = query.get("$select") {
        cql.columns = select
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }

    if let Some(expand) = query.get("$expand") {
        cql.expand = expand
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }

    if let Some(orderby) = query.get("$orderby") {
        for part in orderby.split(',') {
            let mut ws = part.split_whitespace();
            if let Some(field) = ws.next() {
                let desc = ws.next().is_some_and(|d| d.eq_ignore_ascii_case("desc"));
                cql.order_by.push(OrderBy {
                    field: field.to_owned(),
                    descending: desc,
                });
            }
        }
    }

    if let Some(top) = query.get("$top") {
        cql.limit = Some(
            top.trim()
                .parse::<usize>()
                .map_err(|_| format!("Invalid $top value '{top}'"))?,
        );
    }

    if let Some(skip) = query.get("$skip") {
        cql.offset = Some(
            skip.trim()
                .parse::<usize>()
                .map_err(|_| format!("Invalid $skip value '{skip}'"))?,
        );
    }

    let mut filter = if let Some(fstr) = query.get("$filter") {
        if fstr.trim().is_empty() {
            None
        } else {
            Some(parse_odata_filter(fstr)?)
        }
    } else {
        None
    };

    if let Some(search) = query.get("$search") {
        let s = search.trim();
        if !s.is_empty() {
            let sf = FilterExpr::Search(s.to_owned());
            filter = Some(match filter {
                Some(existing) => FilterExpr::And(Box::new(existing), Box::new(sf)),
                None => sf,
            });
        }
    }

    cql.filter = filter;
    Ok(cql)
}

// OData V4 `$filter` Recursive-Descent Parser
#[derive(Debug, Clone, PartialEq)]
enum FTok {
    Ident(String),
    Str(String),
    Num(f64),
    LParen,
    RParen,
    Comma,
    Eof,
}

struct FilterParser {
    tokens: Vec<FTok>,
    pos: usize,
}

pub fn parse_odata_filter(input: &str) -> Result<FilterExpr, String> {
    let mut parser = FilterParser {
        tokens: tokenize_filter(input),
        pos: 0,
    };
    parser.parse_or()
}

fn tokenize_filter(src: &str) -> Vec<FTok> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                out.push(FTok::LParen);
                i += 1;
            }
            ')' => {
                out.push(FTok::RParen);
                i += 1;
            }
            ',' => {
                out.push(FTok::Comma);
                i += 1;
            }
            '\'' => {
                i += 1;
                let mut s = String::new();
                while i < chars.len() {
                    if chars[i] == '\'' {
                        if chars.get(i + 1) == Some(&'\'') {
                            s.push('\'');
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
                out.push(FTok::Str(s));
            }
            '-' if chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()) => {
                let start = i;
                i += 1;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                out.push(FTok::Num(s.parse::<f64>().unwrap_or(0.0)));
            }
            d if d.is_ascii_digit() => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                out.push(FTok::Num(s.parse::<f64>().unwrap_or(0.0)));
            }
            a if a.is_ascii_alphabetic() || a == '_' || a == '$' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || chars[i] == '_'
                        || chars[i] == '/'
                        || chars[i] == '.')
                {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                out.push(FTok::Ident(s));
            }
            _ => {
                i += 1;
            }
        }
    }
    out.push(FTok::Eof);
    out
}

impl FilterParser {
    fn peek(&self) -> &FTok {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn advance(&mut self) -> FTok {
        let t = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if matches!(self.peek(), FTok::Ident(s) if s.eq_ignore_ascii_case(kw)) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn parse_or(&mut self) -> Result<FilterExpr, String> {
        let mut left = self.parse_and()?;
        while self.eat_kw("or") {
            let right = self.parse_and()?;
            left = FilterExpr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<FilterExpr, String> {
        let mut left = self.parse_not()?;
        while self.eat_kw("and") {
            let right = self.parse_not()?;
            left = FilterExpr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<FilterExpr, String> {
        if self.eat_kw("not") {
            let inner = self.parse_not()?;
            return Ok(FilterExpr::Not(Box::new(inner)));
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<FilterExpr, String> {
        if *self.peek() == FTok::LParen {
            self.advance();
            let e = self.parse_or()?;
            if *self.peek() == FTok::RParen {
                self.advance();
            }
            return Ok(e);
        }

        let FTok::Ident(name) = self.advance() else {
            return Err("Expected field or function name in $filter".to_owned());
        };

        // String functions: contains(field,'val'), startswith(field,'val'), endswith(field,'val')
        if *self.peek() == FTok::LParen {
            self.advance(); // '('
            let field = match self.advance() {
                FTok::Ident(f) | FTok::Str(f) => f,
                _ => return Err(format!("Expected field argument in {name}(...)")),
            };
            if matches!(name.to_ascii_lowercase().as_str(), "tolower" | "toupper") {
                if *self.peek() == FTok::RParen {
                    self.advance();
                }
                return self.parse_comparison_tail(field);
            }
            if *self.peek() == FTok::Comma {
                self.advance();
            }
            let arg = match self.advance() {
                FTok::Str(s) | FTok::Ident(s) => s,
                FTok::Num(n) => n.to_string(),
                _ => String::new(),
            };
            if *self.peek() == FTok::RParen {
                self.advance();
            }
            let func_expr = match name.to_ascii_lowercase().as_str() {
                "contains" => FilterExpr::Contains(field, arg),
                "startswith" => FilterExpr::StartsWith(field, arg),
                "endswith" => FilterExpr::EndsWith(field, arg),
                other => return Err(format!("Unsupported $filter function '{other}'")),
            };
            // Optional `eq true` / `eq false`
            if self.eat_kw("eq") {
                let rhs = self.parse_literal()?;
                if rhs == Value::Bool(false) {
                    return Ok(FilterExpr::Not(Box::new(func_expr)));
                }
            }
            return Ok(func_expr);
        }

        self.parse_comparison_tail(name)
    }

    fn parse_comparison_tail(&mut self, field: String) -> Result<FilterExpr, String> {
        let op = match self.advance() {
            FTok::Ident(s) => s.to_ascii_lowercase(),
            other => {
                return Err(format!(
                    "Expected comparison operator after '{field}' in $filter, found {other:?}"
                ));
            }
        };
        let val = self.parse_literal()?;
        match op.as_str() {
            "eq" => Ok(FilterExpr::Eq(field, val)),
            "ne" => Ok(FilterExpr::Ne(field, val)),
            "gt" => Ok(FilterExpr::Gt(field, val)),
            "ge" => Ok(FilterExpr::Ge(field, val)),
            "lt" => Ok(FilterExpr::Lt(field, val)),
            "le" => Ok(FilterExpr::Le(field, val)),
            _ => Err(format!("Unsupported $filter operator '{op}'")),
        }
    }

    fn parse_literal(&mut self) -> Result<Value, String> {
        match self.advance() {
            FTok::Str(s) => Ok(Value::String(s)),
            FTok::Num(n) => {
                if n.fract().abs() < 1e-12 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                    Ok(json!(n as i64))
                } else {
                    Ok(json!(n))
                }
            }
            FTok::Ident(s) => match s.to_ascii_lowercase().as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                "null" => Ok(Value::Null),
                _ => Ok(Value::String(s)),
            },
            other => Err(format!(
                "Expected literal value in $filter, found {other:?}"
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Routing & Parsing Utilities
// ---------------------------------------------------------------------------

fn match_service<'a>(model: &'a CdsModel, path: &str) -> Option<(&'a CdsService, String)> {
    let path_lower = path.to_ascii_lowercase();
    let mut best: Option<(&'a CdsService, usize)> = None;

    for svc in model.services.values() {
        let slug = service_slug(&svc.short_name);
        let svc_path_lower = svc.path.trim_end_matches('/').to_ascii_lowercase();
        let v2_from_path = if let Some(rest) = svc_path_lower.strip_prefix("/odata/v4/") {
            format!("/v2/{rest}")
        } else if svc_path_lower.starts_with('/') {
            format!("/v2{svc_path_lower}")
        } else {
            format!("/v2/{svc_path_lower}")
        };
        let odata_v2_from_path = if let Some(rest) = svc_path_lower.strip_prefix("/odata/v4/") {
            format!("/odata/v2/{rest}")
        } else {
            format!("/odata/v2/{slug}")
        };
        let candidates = [
            svc_path_lower,
            format!("/odata/v4/{slug}"),
            format!("/odata/v4/{}", svc.short_name.to_ascii_lowercase()),
            format!("/odata/v4/{}", svc.name.to_ascii_lowercase()),
            v2_from_path,
            odata_v2_from_path,
            format!("/v2/{slug}"),
            format!("/v2/{}", svc.short_name.to_ascii_lowercase()),
            format!("/v2/{}", svc.name.to_ascii_lowercase()),
            format!("/odata/v2/{}", svc.short_name.to_ascii_lowercase()),
            format!("/odata/v2/{}", svc.name.to_ascii_lowercase()),
            format!("/{slug}"),
            format!("/{}", svc.short_name.to_ascii_lowercase()),
        ];

        for cand in candidates {
            if cand.is_empty() {
                continue;
            }
            let exact = path_lower == cand;
            let prefix = path_lower.starts_with(&format!("{cand}/"));
            if (exact || prefix) && best.is_none_or(|(_, blen)| cand.len() > blen) {
                best = Some((svc, cand.len()));
            }
        }
    }

    best.map(|(svc, len)| (svc, path[len..].to_owned()))
}

fn find_service_entity<'a>(svc: &'a CdsService, name: &str) -> Option<&'a CdsEntity> {
    svc.entities
        .iter()
        .find(|e| e.short_name.eq_ignore_ascii_case(name) || e.name.eq_ignore_ascii_case(name))
}

fn find_bound_action<'a>(ent: &'a CdsEntity, name: &str) -> Option<&'a CdsAction> {
    ent.actions
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(name))
}

fn split_segment_and_parens(seg: &str) -> (&str, Option<&str>) {
    if let Some(open) = seg.find('(')
        && seg.ends_with(')')
    {
        return (&seg[..open], Some(&seg[open + 1..seg.len() - 1]));
    }
    (seg, None)
}

fn parse_key_params(raw: &str, ent: &CdsEntity) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return map;
    }

    if trimmed.contains('=') {
        for pair in split_top_level_commas(trimmed) {
            if let Some((k, v)) = pair.split_once('=') {
                map.insert(k.trim().to_owned(), parse_odata_literal(v.trim()));
            }
        }
    } else {
        let pk_name = ent
            .fields
            .iter()
            .find(|f| f.is_key)
            .map(|f| f.foreign_key_col().unwrap_or_else(|| f.name.clone()))
            .unwrap_or_else(|| "ID".to_owned());
        map.insert(pk_name, parse_odata_literal(trimmed));
    }
    map
}

fn parse_function_args(
    raw: Option<&str>,
    action: &CdsAction,
    query: &BTreeMap<String, String>,
) -> Value {
    let mut map = Map::new();
    if let Some(r) = raw {
        let trimmed = r.trim();
        if !trimmed.is_empty() {
            for (idx, part) in split_top_level_commas(trimmed).into_iter().enumerate() {
                if let Some((k, v)) = part.split_once('=') {
                    map.insert(k.trim().to_owned(), parse_odata_literal(v.trim()));
                } else if let Some(param) = action.params.get(idx) {
                    map.insert(param.name.clone(), parse_odata_literal(part.trim()));
                }
            }
        }
    }
    for p in &action.params {
        if !map.contains_key(&p.name)
            && let Some(qv) = query.get(&p.name)
        {
            map.insert(p.name.clone(), parse_odata_literal(qv));
        }
    }
    // Also forward any remaining non-system OData V2 urlParameters query args
    for (k, v) in query {
        if !k.starts_with('$') && !k.eq_ignore_ascii_case("sap-language") && !map.contains_key(k) {
            map.insert(k.clone(), parse_odata_literal(v));
        }
    }
    Value::Object(map)
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quote = false;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' {
            in_quote = !in_quote;
        } else if b == b',' && !in_quote {
            out.push(&s[start..i]);
            start = i + 1;
        }
    }
    out.push(&s[start..]);
    out
}

fn parse_odata_literal(raw: &str) -> Value {
    let s = raw.trim();
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return Value::String(s[1..s.len() - 1].replace("''", "'"));
    }
    if s.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if s.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if s.eq_ignore_ascii_case("null") {
        return Value::Null;
    }
    if let Ok(i) = s.parse::<i64>() {
        return json!(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return json!(f);
    }
    Value::String(s.to_owned())
}

fn split_path_and_query(
    raw_path: &str,
    explicit_query: &BTreeMap<String, String>,
) -> (String, BTreeMap<String, String>) {
    let mut query = BTreeMap::new();
    let clean_path = if let Some((p, qs)) = raw_path.split_once('?') {
        for pair in qs.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            query.insert(percent_decode(k), percent_decode(v));
        }
        percent_decode(p)
    } else {
        percent_decode(raw_path)
    };
    for (k, v) in explicit_query {
        query.insert(k.clone(), v.clone());
    }
    (clean_path, query)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_json_body(body: Option<&str>) -> Result<Value, VirtualHttpResponse> {
    let raw = body.unwrap_or("").trim();
    if raw.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(raw).map_err(|e| {
        VirtualHttpResponse::error(400, "INVALID_JSON", format!("Invalid JSON body: {e}"))
    })
}

fn with_entity_context(val: Value, entity_name: &str) -> Value {
    match val {
        Value::Object(mut map) => {
            map.entry("@odata.context".to_owned())
                .or_insert_with(|| json!(format!("$metadata#{entity_name}/$entity")));
            Value::Object(map)
        }
        other => other,
    }
}

fn programs_for_service<'a>(
    js_bindings: &'a BTreeMap<String, Vec<JsProgram>>,
    svc: &CdsService,
) -> Vec<&'a JsProgram> {
    js_bindings
        .get(&svc.name)
        .map(|v| v.iter().collect())
        .unwrap_or_default()
}

fn js_error_to_http(err: JsError) -> VirtualHttpResponse {
    match err {
        JsError::Rejected {
            status,
            code,
            message,
        } => VirtualHttpResponse::error(status, &code, message),
        JsError::Sandbox(se) => VirtualHttpResponse::error(500, "SANDBOX_LIMIT", se.to_string()),
        JsError::Runtime(msg) => VirtualHttpResponse::error(500, "CAP_HANDLER_ERROR", msg),
    }
}
