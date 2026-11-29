<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

# CADF Tier 2 Private Release Orchestrator Runbook

This directory contains the reference release workflow and operational runbook for building, signing, notarizing, and packaging the official CADF AutoCAD and BricsCAD adapters in a private release repository (for example, `techton7/cadf-release`).

## Architecture & Security Boundaries

CADF separates CI and release automation into two strict tiers:

1. **Tier 1 Public CI (`techton7/cadf/.github/workflows/ci.yml`)**:
   - Runs on GitHub-hosted `ubuntu-latest`, `macos-latest`, and `windows-latest` runners.
   - Contains zero proprietary CAD SDKs, zero signing secrets, and zero self-hosted runners.
   - Verifies Rust formatting, Clippy, rustdoc, workspace tests, `no_std`, `wasm32`, C99/C++17 FFI ABI harness, benchmark smoke, and packaging script syntax.

2. **Tier 2 Private Release Orchestrator (`docs/release-orchestrator/release-adapters.yml`)**:
   - Hosted in a private repository (`techton7/cadf-release`) triggered manually via `workflow_dispatch` with an immutable `cadf_tag` from `techton7/cadf`.
   - Runs on private self-hosted runners (`[self-hosted, macOS, ARM64]` and `[self-hosted, windows, x64]`) where proprietary ObjectARX and BricsCAD BRX SDKs are installed locally and exposed via machine-local environment variables.
   - **Never** attach self-hosted runners to public repositories or run them on untrusted pull requests.

## Machine-Local Runner Environment Variables

Configure these non-secret path variables on the self-hosted runners (outside Git):

### macOS Runner (`[self-hosted, macOS, ARM64]`)

- `ARX_MAC_24_SDK_DIR`, `AUTOCAD_MAC_24_FRAMEWORKS` (optional if AutoCAD 2024 is built)
- `ARX_MAC_25_SDK_DIR`, `AUTOCAD_MAC_25_FRAMEWORKS`
- `BRX_MAC_24_SDK_DIR`, `BRICSCAD_MAC_24_APP`

### Windows Runner (`[self-hosted, windows, x64]`)

- `ARX_WIN_24_SDK_DIR` (AutoCAD 2024 / R24.3)
- `ARX_WIN_25_SDK_DIR` (AutoCAD 2025–2026 / R25.0–R25.1)
- `ARX_WIN_27_SDK_DIR` (AutoCAD 2027 / R26.0)
- `BRX_WIN_24_SDK_DIR` (BricsCAD V24)
- `BRX_WIN_25_SDK_DIR` (BricsCAD V25)

## Required Secrets (Release Mode)

When running with `mode=release`, the packaging scripts fail closed if any required signing or notarization secret is missing.

| Secret Name | Platform | Purpose |
| --- | --- | --- |
| `MACOS_SIGN_IDENTITY` | macOS | Developer ID Application certificate identity for `codesign --options runtime --timestamp`. |
| `MACOS_INSTALLER_IDENTITY` | macOS | Developer ID Installer certificate identity for `productsign` on `.pkg`. |
| `NOTARY_KEY_ID` | macOS | App Store Connect API Key ID for `xcrun notarytool submit --wait`. |
| `NOTARY_ISSUER_ID` | macOS | App Store Connect API Issuer UUID for `xcrun notarytool`. |
| `NOTARY_KEY_P8` | macOS | PEM-encoded `.p8` private key content (written to a `0600` temp file and deleted on exit). |
| `WIN_SIGN_CERT_PFX` | Windows | Base64-encoded `.pfx` code-signing certificate (or file path on runner), paired with `WIN_SIGN_CERT_PASSWORD`. |
| `WIN_SIGN_CERT_SHA1` | Windows | Alternative to PFX: SHA-1 thumbprint of a certificate installed in the Windows Certificate Store or HSM. |
| `WIN_SIGN_TIMESTAMP_URL` | Windows | RFC 3161 timestamp authority URL (defaults to `http://timestamp.digicert.com`). |
| `RELEASE_UPLOAD_TOKEN` | All | Fine-grained GitHub PAT with `contents: write` scoped strictly to `techton7/cadf` for `gh release upload`. |

## Modes: `release` vs `unsigned-preview`

- **`release`**:
  - macOS: Hardened runtime `codesign`, `productsign`, `xcrun notarytool submit --wait`, `xcrun stapler staple`, and `SHA256SUMS.txt`. Fails closed if any signing/notarization variable is unset.
  - Windows: Signs `.arx`, `.brx`, `cadf_launcher.exe`, and `.msi` via `signtool.exe` with SHA-256 and RFC 3161 timestamping, then emits `SHA256SUMS.txt`. Fails closed if neither `WIN_SIGN_CERT_PFX` nor `WIN_SIGN_CERT_SHA1` is configured.
- **`unsigned-preview`**:
  - macOS: Ad-hoc signs (`codesign --force --sign -`) binaries and `CADF Launcher.app`, skips notarization with an explicit log message, builds `.pkg` and portable `.zip`, and verifies `SHA256SUMS.txt`.
  - Windows: Skips `signtool.exe` with an explicit log message, builds portable `.zip` and WiX v4 `.msi`, and verifies `SHA256SUMS.txt`.

## Downstream Custom-Adapter Builders

Organizations building customized CADF adapters from `techton7/cadf` can reuse `adapters/arx/packaging/macos/package_macos.sh` and `adapters/arx/packaging/windows/package_windows.ps1` directly by injecting their own signing identities via the environment variables above, or run `--mode unsigned-preview` / `-Mode unsigned-preview` for internal QA and validation builds without any certificates.
