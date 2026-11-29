#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Idempotent marker-delimited autoload installer/uninstaller for macOS BricsCAD V24 on_doc_load.lsp.
# Note: Omits vl-load-com and fboundp per BricsCAD BRX macOS compatibility guidance.

set -euo pipefail

START_MARKER="; >>> CADF_ADAPTER_START >>>"
END_MARKER="; <<< CADF_ADAPTER_END <<<"

MODE=""
MRX_PATH=""
SUPPORT_DIR_OVERRIDE=""

usage() {
    cat >&2 <<'EOF'
Usage:
  install_bricscad_autoload.sh --install <mrx_path> [--support-dir <dir>]
  install_bricscad_autoload.sh --uninstall [--support-dir <dir>]
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --install)
            MODE="install"
            MRX_PATH="${2:-}"
            shift 2
            ;;
        --uninstall)
            MODE="uninstall"
            shift
            ;;
        --support-dir)
            SUPPORT_DIR_OVERRIDE="${2:-}"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "ERROR: Unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
done

if [[ -z "${MODE}" ]]; then
    echo "ERROR: Specify --install <mrx_path> or --uninstall" >&2
    usage
    exit 2
fi

if [[ "${MODE}" == "install" && -z "${MRX_PATH}" ]]; then
    echo "ERROR: --install requires <mrx_path>" >&2
    exit 2
fi

discover_support_dirs() {
    if [[ -n "${SUPPORT_DIR_OVERRIDE}" ]]; then
        printf '%s\n' "${SUPPORT_DIR_OVERRIDE}"
        return 0
    fi

    local base_dir="${HOME}/Library/Preferences/Bricsys/BricsCAD/V24x64"
    local found=0
    if [[ -d "${base_dir}" ]]; then
        local lang_dir
        for lang_dir in "${base_dir}"/*; do
            if [[ -d "${lang_dir}" ]]; then
                printf '%s\n' "${lang_dir}/Support"
                found=1
            fi
        done
    fi

    if [[ "${found}" -eq 0 ]]; then
        printf '%s\n' "${base_dir}/en_US/Support"
    fi
}

strip_marker_block() {
    local target_file="$1"
    local tmp_file="$2"
    awk -v start="${START_MARKER}" -v end="${END_MARKER}" '
        $0 == start { skipping = 1; next }
        $0 == end   { skipping = 0; next }
        !skipping   { print }
    ' "${target_file}" > "${tmp_file}"
}

escape_lisp_string() {
    local raw="$1"
    raw="${raw//\\/\\\\}"
    raw="${raw//\"/\\\"}"
    printf '%s' "${raw}"
}

while IFS= read -r support_dir; do
    [[ -z "${support_dir}" ]] && continue
    lsp_file="${support_dir}/on_doc_load.lsp"

    if [[ "${MODE}" == "install" ]]; then
        mkdir -p "${support_dir}"
        tmp_file="$(mktemp "${support_dir}/.on_doc_load.XXXXXX")"
        if [[ -f "${lsp_file}" ]]; then
            strip_marker_block "${lsp_file}" "${tmp_file}"
        else
            : > "${tmp_file}"
        fi

        escaped_mrx="$(escape_lisp_string "${MRX_PATH}")"
        cat >> "${tmp_file}" <<EOF
${START_MARKER}
;; Managed by CADF Official Adapter installer. Do not edit inside markers.
(if (and (findfile "${escaped_mrx}")
         (not (member "cadf_adapter.mrx" (arx))))
  (arxload "${escaped_mrx}" nil)
)
${END_MARKER}
EOF
        mv "${tmp_file}" "${lsp_file}"
        echo "[cadf-autoload] Installed BricsCAD autoload block in: ${lsp_file}"
    else
        if [[ -f "${lsp_file}" ]]; then
            tmp_file="$(mktemp "${support_dir}/.on_doc_load.XXXXXX")"
            strip_marker_block "${lsp_file}" "${tmp_file}"
            mv "${tmp_file}" "${lsp_file}"
            echo "[cadf-autoload] Removed BricsCAD autoload block from: ${lsp_file}"
        fi
    fi
done < <(discover_support_dirs)
