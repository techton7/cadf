// SPDX-License-Identifier: MIT OR Apache-2.0
// Host-native file and keyword prompt helpers (FILEDIA=1 and FILEDIA=0 safe, zero MFC).

#pragma once

#include <string>

namespace cadf_arx {

enum class SaveAsChoice {
    kCadf,
    kDwg,
    kCancel,
};

enum class CloseChoice {
    kSave,
    kDiscard,
    kCancel,
};

/// Prompts the user for an existing `.cadf` path (dialog when FILEDIA=1, command line when FILEDIA=0).
bool prompt_open_cadf_path(std::string& out_utf8);

/// Prompts the user for a destination `.cadf` path (save dialog when FILEDIA=1, command line when FILEDIA=0).
bool prompt_save_cadf_path(const std::string& default_path_utf8, std::string& out_utf8);

/// Prompts whether to save a CADF-bound drawing as CADF or native DWG/DXF.
/// Must ONLY be called from a deferred command (never inside documentLockModeChanged).
SaveAsChoice prompt_saveas_format();

/// Prompts whether to save, discard, or cancel closing a modified CADF-bound drawing.
CloseChoice prompt_close_dirty(const std::string& filename_utf8);

}  // namespace cadf_arx
