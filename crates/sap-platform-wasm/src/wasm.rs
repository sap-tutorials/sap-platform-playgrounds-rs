//! `wasm-bindgen` exports compiled exclusively for `wasm32-unknown-unknown`.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(js_name = "runCapWorkspaceJson")]
pub fn run_cap_workspace_json_wasm(req_json: &str) -> String {
    crate::run_cap_workspace_json(req_json)
}

#[wasm_bindgen(js_name = "compileCapCdsJson")]
pub fn compile_cap_cds_json_wasm(req_json: &str) -> String {
    crate::compile_cap_cds_json(req_json)
}

#[wasm_bindgen(js_name = "runPythonWorkspaceJson")]
pub fn run_python_workspace_json_wasm(req_json: &str) -> String {
    crate::run_python_workspace_json(req_json)
}

#[wasm_bindgen(js_name = "runPlatformSimJson")]
pub fn run_platform_sim_json_wasm(req_json: &str) -> String {
    crate::run_platform_sim_json(req_json)
}

#[wasm_bindgen(js_name = "runMeshRequestJson")]
pub fn run_mesh_request_json_wasm(req_json: &str) -> String {
    crate::run_mesh_request_json(req_json)
}

#[wasm_bindgen(js_name = "highlightSourceJson")]
pub fn highlight_source_json_wasm(req_json: &str) -> String {
    crate::highlight_source_json(req_json)
}

#[wasm_bindgen(js_name = "getStarterTemplatesJson")]
pub fn get_starter_templates_json_wasm() -> String {
    crate::get_starter_templates_json()
}

#[wasm_bindgen(js_name = "runPlatformCliSessionJson")]
pub fn run_platform_cli_session_json_wasm(req_json: &str) -> String {
    crate::run_platform_cli_session_json(req_json)
}

#[wasm_bindgen(js_name = "runPythonNotebookJson")]
pub fn run_python_notebook_json_wasm(req_json: &str) -> String {
    crate::run_python_notebook_json(req_json)
}

#[wasm_bindgen(js_name = "runCapTestSuiteJson")]
pub fn run_cap_test_suite_json_wasm(req_json: &str) -> String {
    crate::run_cap_test_suite_json(req_json)
}

#[wasm_bindgen(js_name = "runCapReplJson")]
pub fn run_cap_repl_json_wasm(req_json: &str) -> String {
    crate::run_cap_repl_json(req_json)
}

#[wasm_bindgen(js_name = "importCapExternalJson")]
pub fn import_cap_external_json_wasm(req_json: &str) -> String {
    crate::import_cap_external_json(req_json)
}

#[wasm_bindgen(js_name = "runMcpGatewayJson")]
pub fn run_mcp_gateway_json_wasm(req_json: &str) -> String {
    crate::run_mcp_gateway_json(req_json)
}

#[wasm_bindgen(js_name = "runEventMeshPipelineJson")]
pub fn run_event_mesh_pipeline_json_wasm(req_json: &str) -> String {
    crate::run_event_mesh_pipeline_json(req_json)
}
