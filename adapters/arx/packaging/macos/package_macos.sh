#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
# Packages macOS CADF.bundle, CADF Launcher.app, portable zip, .pkg installer, and SHA256SUMS.txt.
# Supports secret-gated --mode release (fail-closed) and --mode unsigned-preview (ad-hoc).

set -euo pipefail
export COPYFILE_DISABLE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PACKAGING_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
TEMPLATE_XML="${PACKAGING_DIR}/PackageContents.xml.in"
LAUNCHER_DIR="${SCRIPT_DIR}/launcher"
BRICSCAD_AUTOLOAD_SCRIPT="${SCRIPT_DIR}/install_bricscad_autoload.sh"

VERSION=""
MODE=""
OUT_DIR=""

usage() {
    cat >&2 <<'EOF'
Usage:
  package_macos.sh --version <X.Y.Z> --mode <release|unsigned-preview> --out-dir <dir>

Environment inputs:
  CADF_MAC_ARX_24_BUNDLE   Path to macOS AutoCAD 2024 cadf_adapter.bundle (optional)
  CADF_MAC_ARX_25_BUNDLE   Path to macOS AutoCAD 2025 cadf_adapter.bundle (optional)
  CADF_MAC_BRX_24_MRX      Path to macOS BricsCAD V24 cadf_adapter.mrx (optional)

Signing & notarization (required when --mode release):
  MACOS_SIGN_IDENTITY
  MACOS_INSTALLER_IDENTITY
  NOTARY_KEY_ID
  NOTARY_ISSUER_ID
  NOTARY_KEY_P8_PATH
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --version)
            VERSION="${2:-}"
            shift 2
            ;;
        --mode)
            MODE="${2:-}"
            shift 2
            ;;
        --out-dir)
            OUT_DIR="${2:-}"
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

if [[ -z "${VERSION}" || -z "${MODE}" || -z "${OUT_DIR}" ]]; then
    echo "ERROR: --version, --mode, and --out-dir are required." >&2
    usage
    exit 2
fi

if [[ "${MODE}" != "release" && "${MODE}" != "unsigned-preview" ]]; then
    echo "ERROR: --mode must be 'release' or 'unsigned-preview' (got '${MODE}')." >&2
    exit 2
fi

if [[ "${MODE}" == "release" ]]; then
    missing=()
    [[ -z "${MACOS_SIGN_IDENTITY:-}" ]] && missing+=("MACOS_SIGN_IDENTITY")
    [[ -z "${MACOS_INSTALLER_IDENTITY:-}" ]] && missing+=("MACOS_INSTALLER_IDENTITY")
    [[ -z "${NOTARY_KEY_ID:-}" ]] && missing+=("NOTARY_KEY_ID")
    [[ -z "${NOTARY_ISSUER_ID:-}" ]] && missing+=("NOTARY_ISSUER_ID")
    [[ -z "${NOTARY_KEY_P8_PATH:-}" ]] && missing+=("NOTARY_KEY_P8_PATH")
    if [[ ${#missing[@]} -gt 0 ]]; then
        echo "ERROR: release mode requires signing/notarization env vars: ${missing[*]}" >&2
        exit 1
    fi
    if [[ ! -f "${NOTARY_KEY_P8_PATH}" ]]; then
        echo "ERROR: NOTARY_KEY_P8_PATH does not exist: ${NOTARY_KEY_P8_PATH}" >&2
        exit 1
    fi
fi

staged_count=0
[[ -n "${CADF_MAC_ARX_24_BUNDLE:-}" && -d "${CADF_MAC_ARX_24_BUNDLE}" ]] && staged_count=$((staged_count + 1))
[[ -n "${CADF_MAC_ARX_25_BUNDLE:-}" && -d "${CADF_MAC_ARX_25_BUNDLE}" ]] && staged_count=$((staged_count + 1))
[[ -n "${CADF_MAC_BRX_24_MRX:-}" && -f "${CADF_MAC_BRX_24_MRX}" ]] && staged_count=$((staged_count + 1))

if [[ "${staged_count}" -eq 0 ]]; then
    echo "ERROR: At least one macOS adapter binary input must exist (CADF_MAC_ARX_24_BUNDLE, CADF_MAC_ARX_25_BUNDLE, or CADF_MAC_BRX_24_MRX)." >&2
    exit 1
fi

mkdir -p "${OUT_DIR}"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cadf-macos-pkg.XXXXXX")"
trap 'rm -rf "${WORK_DIR}"' EXIT

STAGE_DIR="${WORK_DIR}/stage"
BUNDLE_DIR="${STAGE_DIR}/CADF.bundle"
LAUNCHER_APP="${STAGE_DIR}/CADF Launcher.app"

mkdir -p "${BUNDLE_DIR}/Contents/MacOS" "${BUNDLE_DIR}/Contents/Scripts"
mkdir -p "${LAUNCHER_APP}/Contents/MacOS"

echo "[cadf-pkg] Rendering PackageContents.xml (version ${VERSION})..."
sed "s/@CADF_VERSION@/${VERSION}/g" "${TEMPLATE_XML}" > "${BUNDLE_DIR}/PackageContents.xml"

cp "${BRICSCAD_AUTOLOAD_SCRIPT}" "${BUNDLE_DIR}/Contents/Scripts/install_bricscad_autoload.sh"
chmod +x "${BUNDLE_DIR}/Contents/Scripts/install_bricscad_autoload.sh"

if [[ -n "${CADF_MAC_ARX_24_BUNDLE:-}" && -d "${CADF_MAC_ARX_24_BUNDLE}" ]]; then
    mkdir -p "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2024"
    cp -R "${CADF_MAC_ARX_24_BUNDLE}" "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2024/cadf_adapter.bundle"
    echo "[cadf-pkg] Staged AutoCAD 2024 bundle."
fi

if [[ -n "${CADF_MAC_ARX_25_BUNDLE:-}" && -d "${CADF_MAC_ARX_25_BUNDLE}" ]]; then
    mkdir -p "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2025"
    cp -R "${CADF_MAC_ARX_25_BUNDLE}" "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2025/cadf_adapter.bundle"
    echo "[cadf-pkg] Staged AutoCAD 2025 bundle."
fi

if [[ -n "${CADF_MAC_BRX_24_MRX:-}" && -f "${CADF_MAC_BRX_24_MRX}" ]]; then
    mkdir -p "${BUNDLE_DIR}/Contents/MacOS/BricsCAD24"
    cp "${CADF_MAC_BRX_24_MRX}" "${BUNDLE_DIR}/Contents/MacOS/BricsCAD24/cadf_adapter.mrx"
    echo "[cadf-pkg] Staged BricsCAD V24 mrx."
fi

echo "[cadf-pkg] Building CADF Launcher.app..."
sed "s/@CADF_VERSION@/${VERSION}/g" "${LAUNCHER_DIR}/Info.plist.in" > "${LAUNCHER_APP}/Contents/Info.plist"
clang++ -std=c++17 -fobjc-arc -O2 -Wall -Wextra \
    -framework Cocoa \
    "${LAUNCHER_DIR}/main.mm" \
    -o "${LAUNCHER_APP}/Contents/MacOS/cadf_launcher"

sign_target() {
    local target="$1"
    if [[ "${MODE}" == "release" ]]; then
        codesign --force --options runtime --timestamp --sign "${MACOS_SIGN_IDENTITY}" "${target}"
    else
        codesign --force --sign - "${target}"
    fi
}

echo "[cadf-pkg] Signing binaries and bundles (mode=${MODE})..."
if [[ -d "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2024/cadf_adapter.bundle" ]]; then
    sign_target "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2024/cadf_adapter.bundle"
fi
if [[ -d "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2025/cadf_adapter.bundle" ]]; then
    sign_target "${BUNDLE_DIR}/Contents/MacOS/AutoCAD2025/cadf_adapter.bundle"
fi
if [[ -f "${BUNDLE_DIR}/Contents/MacOS/BricsCAD24/cadf_adapter.mrx" ]]; then
    sign_target "${BUNDLE_DIR}/Contents/MacOS/BricsCAD24/cadf_adapter.mrx"
fi
sign_target "${LAUNCHER_APP}"

ZIP_NAME="CADFAdapter-v${VERSION}-macos-bundle-portable.zip"
ZIP_PATH="${OUT_DIR}/${ZIP_NAME}"
rm -f "${ZIP_PATH}"
xattr -cr "${BUNDLE_DIR}" "${LAUNCHER_APP}" 2>/dev/null || true
find "${STAGE_DIR}" -name '._*' -delete
echo "[cadf-pkg] Creating portable archive: ${ZIP_NAME}..."
(
    cd "${STAGE_DIR}"
    /usr/bin/zip -r -y -q "${ZIP_PATH}" "CADF.bundle" "CADF Launcher.app"
)

echo "[cadf-pkg] Building component packages with pkgbuild..."
PKG_SCRIPTS_DIR="${WORK_DIR}/pkg-scripts"
mkdir -p "${PKG_SCRIPTS_DIR}"
cat > "${PKG_SCRIPTS_DIR}/postinstall" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
MRX_PATH="/Applications/Autodesk/ApplicationAddins/CADF.bundle/Contents/MacOS/BricsCAD24/cadf_adapter.mrx"
HELPER="/Applications/Autodesk/ApplicationAddins/CADF.bundle/Contents/Scripts/install_bricscad_autoload.sh"
if [[ -f "${MRX_PATH}" && -x "${HELPER}" ]]; then
    CONSOLE_USER="$(stat -f '%Su' /dev/console 2>/dev/null || true)"
    if [[ -n "${CONSOLE_USER}" && "${CONSOLE_USER}" != "root" && "${CONSOLE_USER}" != "loginwindow" ]]; then
        su -l "${CONSOLE_USER}" -c "\"${HELPER}\" --install \"${MRX_PATH}\"" || true
    fi
fi
exit 0
EOF
chmod +x "${PKG_SCRIPTS_DIR}/postinstall"

BUNDLE_ROOT="${WORK_DIR}/root-bundle"
LAUNCHER_ROOT="${WORK_DIR}/root-launcher"
mkdir -p "${BUNDLE_ROOT}/Applications/Autodesk/ApplicationAddins"
mkdir -p "${LAUNCHER_ROOT}/Applications/Utilities"
cp -R "${BUNDLE_DIR}" "${BUNDLE_ROOT}/Applications/Autodesk/ApplicationAddins/CADF.bundle"
cp -R "${LAUNCHER_APP}" "${LAUNCHER_ROOT}/Applications/Utilities/CADF Launcher.app"
xattr -cr "${BUNDLE_ROOT}" "${LAUNCHER_ROOT}" 2>/dev/null || true
find "${BUNDLE_ROOT}" "${LAUNCHER_ROOT}" -name '._*' -delete

PKG_COMPONENTS_DIR="${WORK_DIR}/components"
mkdir -p "${PKG_COMPONENTS_DIR}"

disable_relocatable_components() {
    local plist_path="$1"
    python3 -c '
import plistlib, sys
path = sys.argv[1]
with open(path, "rb") as f:
    comps = plistlib.load(f)
for comp in comps:
    comp["BundleIsRelocatable"] = False
with open(path, "wb") as f:
    plistlib.dump(comps, f)
' "${plist_path}"
}

BUNDLE_COMPONENT_PLIST="${WORK_DIR}/cadf-bundle-components.plist"
LAUNCHER_COMPONENT_PLIST="${WORK_DIR}/cadf-launcher-components.plist"

pkgbuild --analyze --root "${BUNDLE_ROOT}" "${BUNDLE_COMPONENT_PLIST}"
disable_relocatable_components "${BUNDLE_COMPONENT_PLIST}"

pkgbuild --analyze --root "${LAUNCHER_ROOT}" "${LAUNCHER_COMPONENT_PLIST}"
disable_relocatable_components "${LAUNCHER_COMPONENT_PLIST}"

strip_pkg_appledouble() {
    local pkg_path="$1"
    local root_dir="$2"
    local tmp_expand="${WORK_DIR}/expand-$(basename "${pkg_path}" .pkg)"
    local tmp_bom="${WORK_DIR}/bom-$(basename "${pkg_path}" .pkg).txt"
    local tmp_out="${pkg_path}.clean"

    rm -rf "${tmp_expand}" "${tmp_bom}" "${tmp_out}"
    pkgutil --expand "${pkg_path}" "${tmp_expand}"
    lsbom "${tmp_expand}/Bom" | grep -vE $'(^|/)\._' > "${tmp_bom}"
    mkbom -i "${tmp_bom}" "${tmp_expand}/Bom"
    (
        cd "${root_dir}"
        find . -not -name '.DS_Store' -not -name '._*' -print | LC_ALL=C sort | \
            COPYFILE_DISABLE=1 cpio -o --format odc 2>/dev/null | gzip -9 > "${tmp_expand}/Payload"
    )
    pkgutil --flatten "${tmp_expand}" "${tmp_out}"
    mv "${tmp_out}" "${pkg_path}"
    rm -rf "${tmp_expand}" "${tmp_bom}"
}

pkgbuild \
    --root "${BUNDLE_ROOT}" \
    --component-plist "${BUNDLE_COMPONENT_PLIST}" \
    --identifier "org.techton7.cadf.adapter.bundle" \
    --version "${VERSION}" \
    --scripts "${PKG_SCRIPTS_DIR}" \
    "${PKG_COMPONENTS_DIR}/cadf-bundle.pkg"
strip_pkg_appledouble "${PKG_COMPONENTS_DIR}/cadf-bundle.pkg" "${BUNDLE_ROOT}"

pkgbuild \
    --root "${LAUNCHER_ROOT}" \
    --component-plist "${LAUNCHER_COMPONENT_PLIST}" \
    --identifier "org.techton7.cadf.adapter.launcher" \
    --version "${VERSION}" \
    "${PKG_COMPONENTS_DIR}/cadf-launcher.pkg"
strip_pkg_appledouble "${PKG_COMPONENTS_DIR}/cadf-launcher.pkg" "${LAUNCHER_ROOT}"

DIST_XML="${WORK_DIR}/distribution.xml"
cat > "${DIST_XML}" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
    <title>CADF Official Adapter ${VERSION}</title>
    <options customize="never" require-scripts="false" hostArchitectures="arm64,x86_64"/>
    <choices-outline>
        <line choice="default">
            <line choice="org.techton7.cadf.adapter.bundle"/>
            <line choice="org.techton7.cadf.adapter.launcher"/>
        </line>
    </choices-outline>
    <choice id="default"/>
    <choice id="org.techton7.cadf.adapter.bundle" visible="false">
        <pkg-ref id="org.techton7.cadf.adapter.bundle"/>
    </choice>
    <choice id="org.techton7.cadf.adapter.launcher" visible="false">
        <pkg-ref id="org.techton7.cadf.adapter.launcher"/>
    </choice>
    <pkg-ref id="org.techton7.cadf.adapter.bundle" version="${VERSION}" onConclusion="none">cadf-bundle.pkg</pkg-ref>
    <pkg-ref id="org.techton7.cadf.adapter.launcher" version="${VERSION}" onConclusion="none">cadf-launcher.pkg</pkg-ref>
</installer-gui-script>
EOF

PKG_NAME="CADFAdapter-v${VERSION}-macos.pkg"
PKG_PATH="${OUT_DIR}/${PKG_NAME}"
UNSIGNED_PKG="${WORK_DIR}/unsigned.pkg"

echo "[cadf-pkg] Assembling product installer: ${PKG_NAME}..."
productbuild \
    --distribution "${DIST_XML}" \
    --package-path "${PKG_COMPONENTS_DIR}" \
    "${UNSIGNED_PKG}"

if [[ "${MODE}" == "release" ]]; then
    echo "[cadf-pkg] Signing installer with productsign..."
    productsign \
        --sign "${MACOS_INSTALLER_IDENTITY}" \
        --timestamp \
        "${UNSIGNED_PKG}" \
        "${PKG_PATH}"

    echo "[cadf-pkg] Submitting ${PKG_NAME} to Apple Notary service..."
    xcrun notarytool submit "${PKG_PATH}" \
        --key "${NOTARY_KEY_P8_PATH}" \
        --key-id "${NOTARY_KEY_ID}" \
        --issuer "${NOTARY_ISSUER_ID}" \
        --wait

    echo "[cadf-pkg] Stapling notarization ticket to ${PKG_NAME}..."
    xcrun stapler staple "${PKG_PATH}"
else
    mv "${UNSIGNED_PKG}" "${PKG_PATH}"
    echo "[cadf-pkg] unsigned-preview mode: skipped Developer ID installer signing and Apple notarization."
fi

echo "[cadf-pkg] Writing and verifying SHA256SUMS.txt..."
(
    cd "${OUT_DIR}"
    shasum -a 256 "${ZIP_NAME}" "${PKG_NAME}" > SHA256SUMS.txt
    shasum -a 256 -c SHA256SUMS.txt
)

echo "[cadf-pkg] Done. Outputs in ${OUT_DIR}:"
ls -lh "${OUT_DIR}/${ZIP_NAME}" "${OUT_DIR}/${PKG_NAME}" "${OUT_DIR}/SHA256SUMS.txt"
