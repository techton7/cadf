// SPDX-License-Identifier: MIT OR Apache-2.0
// Cross-host parity shim for AutoCAD ObjectARX and BricsCAD BRX (macOS & Windows).

#pragma once

#include <string>

#include "host_headers.hpp"

namespace cadf_arx {

/// Returns the current DBMOD sysvar bitmask (0 if unmodified or unavailable).
int get_dbmod(AcDbDatabase* db);

/// Resets the DBMOD bitmask on `db` to 0 via `acdbSetDbmod(db, 0)`.
void reset_dbmod(AcDbDatabase* db);

/// Sets the MDI document tab/window title using a UTF-8 string.
void set_doc_title(AcApDocument* doc, const std::string& utf8_title);

/// Returns the current FILEDIA sysvar value (defaults to 1 if unavailable).
int get_filedia();

/// Returns the current EXPERT sysvar value (defaults to 0 if unavailable).
int get_expert();

/// Extracts the filename component after the last '/' or '\' in a UTF-8 path.
std::string path_basename_utf8(const std::string& path);

}  // namespace cadf_arx
