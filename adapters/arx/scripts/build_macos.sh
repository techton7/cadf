#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Builds macOS AutoCAD (.bundle, arm64) and/or BricsCAD (.mrx, x86_64) CADF adapters.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ADAPTER_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${ADAPTER_DIR}/../.." && pwd)"

TARGET_MODE="${1:-all}" # arx | brx | all
BUILD_ROOT="${CADF_ADAPTER_BUILD_DIR:-/tmp/cadf-p2-build}"
CARGO_TARGET="${CARGO_TARGET_DIR:-/tmp/cadf-p2-target}"

ARX_SDK_DIR="${ARX_SDK_DIR:-}"
BRX_SDK_DIR="${BRX_SDK_DIR:-}"
AUTOCAD_FRAMEWORKS="${AUTOCAD_FRAMEWORKS:-/Applications/Autodesk/AutoCAD 2025/AutoCAD 2025.app/Contents/Frameworks}"
BRICSCAD_APP="${BRICSCAD_APP:-/Applications/BricsCAD V24.app/Contents/MacOS}"
BRX_MACOS_LIB_NAME="${BRX_MACOS_LIB_NAME:-brx24}"
CADF_ENABLE_LIFECYCLE_REACTORS="${CADF_ENABLE_LIFECYCLE_REACTORS:-ON}"

build_arx() {
    if [[ -z "${ARX_SDK_DIR}" || ! -d "${ARX_SDK_DIR}" ]]; then
        echo "ERROR: ARX_SDK_DIR environment variable must be set to an existing directory" >&2
        exit 1
    fi

    echo "[cadf-adapter] Building cadf-ffi staticlib (aarch64-apple-darwin)..."
    CARGO_TARGET_DIR="${CARGO_TARGET}" cargo build \
        --manifest-path "${REPO_ROOT}/Cargo.toml" \
        --release -p cadf-ffi --target aarch64-apple-darwin

    local ffi_lib="${CARGO_TARGET}/aarch64-apple-darwin/release/libcadf_ffi.a"
    local build_dir="${BUILD_ROOT}/arx"
    mkdir -p "${build_dir}"

    echo "[cadf-adapter] Configuring & building macOS ARX bundle (arm64)..."
    cmake -S "${ADAPTER_DIR}" -B "${build_dir}" \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_OSX_ARCHITECTURES=arm64 \
        -DCADF_HOST_TARGET=ARX \
        -DCADF_ENABLE_LIFECYCLE_REACTORS="${CADF_ENABLE_LIFECYCLE_REACTORS}" \
        -DCADF_FFI_LIB="${ffi_lib}" \
        -DARX_SDK_DIR="${ARX_SDK_DIR}" \
        -DAUTOCAD_FRAMEWORKS="${AUTOCAD_FRAMEWORKS}"
    cmake --build "${build_dir}" --parallel

    echo "[cadf-adapter] ARX artifact: ${build_dir}/cadf_adapter.bundle/Contents/MacOS/cadf_adapter"
}

build_brx() {
    if [[ -z "${BRX_SDK_DIR}" || ! -d "${BRX_SDK_DIR}" ]]; then
        echo "ERROR: BRX_SDK_DIR environment variable must be set to an existing directory" >&2
        exit 1
    fi

    echo "[cadf-adapter] Building cadf-ffi staticlib (x86_64-apple-darwin)..."
    if [[ -n "${RUSTC:-}" ]]; then
        CARGO_TARGET_DIR="${CARGO_TARGET}" RUSTC="${RUSTC}" cargo build \
            --manifest-path "${REPO_ROOT}/Cargo.toml" \
            --release -p cadf-ffi --target x86_64-apple-darwin
    else
        CARGO_TARGET_DIR="${CARGO_TARGET}" cargo build \
            --manifest-path "${REPO_ROOT}/Cargo.toml" \
            --release -p cadf-ffi --target x86_64-apple-darwin
    fi

    local ffi_lib="${CARGO_TARGET}/x86_64-apple-darwin/release/libcadf_ffi.a"
    local build_dir="${BUILD_ROOT}/brx"
    mkdir -p "${build_dir}"

    echo "[cadf-adapter] Configuring & building macOS BRX module (x86_64)..."
    cmake -S "${ADAPTER_DIR}" -B "${build_dir}" \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_OSX_ARCHITECTURES=x86_64 \
        -DCADF_HOST_TARGET=BRX \
        -DCADF_ENABLE_LIFECYCLE_REACTORS="${CADF_ENABLE_LIFECYCLE_REACTORS}" \
        -DCADF_FFI_LIB="${ffi_lib}" \
        -DBRX_SDK_DIR="${BRX_SDK_DIR}" \
        -DBRICSCAD_APP="${BRICSCAD_APP}" \
        -DBRX_MACOS_LIB_NAME="${BRX_MACOS_LIB_NAME}"
    cmake --build "${build_dir}" --parallel

    echo "[cadf-adapter] BRX artifact: ${build_dir}/cadf_adapter.mrx"
}

case "${TARGET_MODE}" in
    arx) build_arx ;;
    brx) build_brx ;;
    all)
        build_arx
        build_brx
        ;;
    *)
        echo "Usage: $0 [arx|brx|all]" >&2
        exit 2
        ;;
esac
