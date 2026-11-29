// SPDX-License-Identifier: MIT OR Apache-2.0
// Phase 3 MDI document lifecycle, QSAVE/SAVEAS/DBMOD/close reactors, and commands.

#pragma once

#include <string>

namespace cadf_arx {

/// Installs AcApDocManagerReactor and AcEditorReactor (idempotent).
void install_lifecycle_reactors();

/// Removes and destroys installed lifecycle reactors and clears session state.
void remove_lifecycle_reactors();

/// Opens a `.cadf` file in MDI (creating a new tab or reusing a clean blank doc when
/// `force_new_doc == false`), imports it, sets title, binds session, and zeroes DBMOD.
bool open_cadf_in_mdi(const std::string& path_utf8, bool force_new_doc, std::string& err);

/// Exports the active document to `path_utf8` inside `ScopedCadfOp`, binds the session,
/// optionally updates the document title, and resets DBMOD to 0.
bool save_active_doc_as_cadf(const std::string& path_utf8, bool update_title, std::string& err);

/// Interactive commands registered when CADF_ENABLE_LIFECYCLE_REACTORS=1.
void cmd_cadf_open_mdi();
void cmd_cadf_save_interactive();
void cmd_cadf_save_bound();
void cmd_cadf_saveas();
void cmd_cadf_saveas_dispatch();

}  // namespace cadf_arx
