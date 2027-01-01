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
