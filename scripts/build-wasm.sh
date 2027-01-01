#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT_DIR}/target}"
WEB_OUT="${ROOT_DIR}/pkg-web"
NODE_OUT="${ROOT_DIR}/pkg-node"

echo "Building sap-platform-wasm (wasm32-unknown-unknown, profile=wasm-release)..."
cargo build \
  --manifest-path "${ROOT_DIR}/Cargo.toml" \
  --profile wasm-release \
  --target wasm32-unknown-unknown \
  -p sap-platform-wasm

WASM_IN="${TARGET_DIR}/wasm32-unknown-unknown/wasm-release/sap_platform_wasm.wasm"
rm -rf "${WEB_OUT}" "${NODE_OUT}"
mkdir -p "${WEB_OUT}" "${NODE_OUT}"

echo "Running wasm-bindgen (--target web & --target nodejs)..."
wasm-bindgen "${WASM_IN}" \
  --target web \
  --out-dir "${WEB_OUT}" \
  --out-name sap_platform_wasm

wasm-bindgen "${WASM_IN}" \
  --target nodejs \
  --out-dir "${NODE_OUT}" \
  --out-name sap_platform_wasm
printf '{"type":"commonjs"}\n' > "${NODE_OUT}/package.json"

if command -v wasm-opt >/dev/null 2>&1; then
  echo "Optimizing .wasm with wasm-opt -Oz..."
  for f in "${WEB_OUT}/sap_platform_wasm_bg.wasm" "${NODE_OUT}/sap_platform_wasm_bg.wasm"; do
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int "$f" -o "$f"
  done
fi

RAW_BYTES="$(wc -c < "${WEB_OUT}/sap_platform_wasm_bg.wasm" | tr -d ' ')"
GZIP_BYTES="$(gzip -c "${WEB_OUT}/sap_platform_wasm_bg.wasm" | wc -c | tr -d ' ')"
echo "sap_platform_wasm_bg.wasm raw size:     ${RAW_BYTES} bytes"
echo "sap_platform_wasm_bg.wasm gzipped size: ${GZIP_BYTES} bytes"
