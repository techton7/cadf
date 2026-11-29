// SPDX-License-Identifier: MIT OR Apache-2.0
// CADF -> AcDbDatabase importer for AutoCAD ObjectARX and BricsCAD BRX.

#pragma once

#include <string>

#include "host_headers.hpp"

namespace cadf_arx {

/// Imports a `.cadf` file at `path_utf8` into `db`, clearing existing ModelSpace /
/// PaperSpace entities and `CADF_SIDECAR` Xrecord first (D3).
/// Returns `true` on success, or `false` with a human-readable message in `err`.
bool cadf_import_into_db(AcDbDatabase* db, const char* path_utf8, std::string& err);

}  // namespace cadf_arx
