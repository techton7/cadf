// SPDX-License-Identifier: MIT OR Apache-2.0
// AcDbDatabase -> CADF exporter for AutoCAD ObjectARX and BricsCAD BRX.

#pragma once

#include <string>

#include "host_headers.hpp"

namespace cadf_arx {

/// Exports `db` (tables, all spaces, entities, draw order, and `CADF_SIDECAR`)
/// to a `.cadf` file at `path_utf8`.
/// Returns `true` on success, or `false` with a human-readable message in `err`.
bool cadf_export_from_db(AcDbDatabase* db, const char* path_utf8, std::string& err);

}  // namespace cadf_arx
