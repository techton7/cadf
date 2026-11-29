// SPDX-License-Identifier: MIT OR Apache-2.0
// Host-native file and keyword prompt helpers (FILEDIA=1 and FILEDIA=0 safe, zero MFC).

#include "file_dialogs.hpp"

#include <cctype>

#include "host_compat.hpp"
#include "host_headers.hpp"
#include "utf8_conv.hpp"

namespace cadf_arx {

namespace {

std::string ascii_upper(const std::string& s) {
    std::string out;
    out.reserve(s.size());
    for (unsigned char c : s) {
        out.push_back(static_cast<char>(std::toupper(c)));
    }
    return out;
}

}  // namespace

bool prompt_open_cadf_path(std::string& out_utf8) {
    out_utf8.clear();
    if (get_filedia() == 1) {
        resbuf* result = nullptr;
        const int rc = acedGetFileNavDialog(
            ACRX_T("Open CADF File"),
            ACRX_T(""),
            ACRX_T("cadf"),
            ACRX_T("CADF_OPEN"),
            0,
            &result);
        if (rc == RTNORM && result != nullptr && result->restype == RTSTR &&
            result->resval.rstring != nullptr) {
            out_utf8 = achar_to_utf8(result->resval.rstring);
            acutRelRb(result);
            return !out_utf8.empty();
        }
        if (result != nullptr) {
            acutRelRb(result);
        }
        if (rc == RTCAN || rc == RTNONE) {
            return false;
        }
        // Fall through to command-line prompt if host dialog failed (e.g. headless console).
    }

    ACHAR path_buf[1024] = {0};
    if (acedGetString(1, ACRX_T("\nCADF file path to open: "), path_buf) != RTNORM) {
        return false;
    }
    out_utf8 = achar_to_utf8(path_buf);
    return !out_utf8.empty();
}

bool prompt_save_cadf_path(const std::string& default_path_utf8, std::string& out_utf8) {
    out_utf8.clear();
    if (get_filedia() == 1) {
        const auto default_w = utf8_to_achar(default_path_utf8);
        resbuf* result = acutNewRb(RTSTR);
        if (result == nullptr) {
            return false;
        }
        const int rc = acedGetFileD(
            ACRX_T("Save CADF File"),
            default_w.c_str(),
            ACRX_T("cadf"),
            1,
            result);
        if (rc == RTNORM && result != nullptr && result->restype == RTSTR &&
            result->resval.rstring != nullptr) {
            out_utf8 = achar_to_utf8(result->resval.rstring);
            acutRelRb(result);
            return !out_utf8.empty();
        }
        if (result != nullptr) {
            acutRelRb(result);
        }
        if (rc == RTCAN || rc == RTNONE) {
            return false;
        }
        // Fall through to command-line prompt if host dialog failed (e.g. headless console).
    }

    ACHAR path_buf[1024] = {0};
    if (acedGetString(1, ACRX_T("\nCADF file path to save: "), path_buf) != RTNORM) {
        return false;
    }
    out_utf8 = achar_to_utf8(path_buf);
    return !out_utf8.empty();
}

SaveAsChoice prompt_saveas_format() {
    acedInitGet(0, ACRX_T("Cadf Dwg"));
    ACHAR kw[64] = {0};
    const int rc = acedGetKword(
        ACRX_T("\nSave CADF-bound drawing as [Cadf/Dwg] <Cadf>: "),
        kw);
    if (rc == RTNONE) {
        return SaveAsChoice::kCadf;
    }
    if (rc != RTNORM) {
        return SaveAsChoice::kCancel;
    }
    const std::string upper = ascii_upper(achar_to_utf8(kw));
    if (!upper.empty() && upper[0] == 'C') {
        return SaveAsChoice::kCadf;
    }
    if (!upper.empty() && upper[0] == 'D') {
        return SaveAsChoice::kDwg;
    }
    return SaveAsChoice::kCancel;
}

CloseChoice prompt_close_dirty(const std::string& filename_utf8) {
    acedInitGet(0, ACRX_T("Yes No Cancel"));
    const std::string display_name = filename_utf8.empty() ? "drawing.cadf" : filename_utf8;
    const auto prompt_w = utf8_to_achar(
        "\nSave changes to " + display_name + "? [Yes/No/Cancel] <Yes>: ");
    ACHAR kw[64] = {0};
    const int rc = acedGetKword(prompt_w.c_str(), kw);
    if (rc == RTNONE) {
        return CloseChoice::kSave;
    }
    if (rc != RTNORM) {
        return CloseChoice::kCancel;
    }
    const std::string upper = ascii_upper(achar_to_utf8(kw));
    if (!upper.empty() && upper[0] == 'Y') {
        return CloseChoice::kSave;
    }
    if (!upper.empty() && upper[0] == 'N') {
        return CloseChoice::kDiscard;
    }
    return CloseChoice::kCancel;
}

}  // namespace cadf_arx
