// SPDX-License-Identifier: MIT OR Apache-2.0
// Cross-host parity shim for AutoCAD ObjectARX and BricsCAD BRX (macOS & Windows).

#include "host_compat.hpp"

#include "utf8_conv.hpp"

#if defined(CAD_TARGET_BRX)
#include "ArxUndocumented.h"
#else
extern int acdbSetDbmod(AcDbDatabase* pDb, int newVal);
#endif

namespace cadf_arx {

namespace {

int get_int_sysvar(const ACHAR* name, int default_value) {
    resbuf rb{};
    if (acedGetVar(name, &rb) != RTNORM) {
        return default_value;
    }
    if (rb.restype == RTSHORT) {
        return static_cast<int>(rb.resval.rint);
    }
    if (rb.restype == RTLONG) {
        return static_cast<int>(rb.resval.rlong);
    }
    return default_value;
}

}  // namespace

int get_dbmod(AcDbDatabase* db) {
    if (db == nullptr) {
        return 0;
    }
    return get_int_sysvar(ACRX_T("DBMOD"), 0);
}

void reset_dbmod(AcDbDatabase* db) {
    if (db == nullptr) {
        return;
    }
    acdbSetDbmod(db, 0);
}

void set_doc_title(AcApDocument* doc, const std::string& utf8_title) {
    if (doc == nullptr || utf8_title.empty()) {
        return;
    }
    const auto w = utf8_to_achar(utf8_title);
    doc->setDocTitle(w.c_str());
}

int get_filedia() {
    return get_int_sysvar(ACRX_T("FILEDIA"), 1);
}

int get_expert() {
    return get_int_sysvar(ACRX_T("EXPERT"), 0);
}

std::string path_basename_utf8(const std::string& path) {
    const std::size_t pos = path.find_last_of("/\\");
    if (pos == std::string::npos) {
        return path;
    }
    if (pos + 1 >= path.size()) {
        return path;
    }
    return path.substr(pos + 1);
}

}  // namespace cadf_arx
