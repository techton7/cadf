// SPDX-License-Identifier: MIT OR Apache-2.0
// Phase 3 MDI document lifecycle, QSAVE/SAVEAS/DBMOD/close reactors, and commands.

#include "doc_lifecycle.hpp"

#include <cctype>
#include <memory>
#include <string>

#include "exporter.hpp"
#include "file_dialogs.hpp"
#include "host_compat.hpp"
#include "host_headers.hpp"
#include "importer.hpp"
#include "session_store.hpp"
#include "utf8_conv.hpp"

namespace cadf_arx {

namespace {

void print_msg(const std::string& utf8) {
    const auto w = utf8_to_achar(utf8);
    acutPrintf(ACRX_T("\n[CADF] %s\n"), w.c_str());
}

AcApDocument* active_document() {
    if (acDocManager == nullptr) {
        return nullptr;
    }
    AcApDocument* doc = acDocManager->curDocument();
    if (doc != nullptr) {
        return doc;
    }
    return acDocManager->mdiActiveDocument();
}

AcDbDatabase* active_database() {
    AcApDocument* doc = active_document();
    if (doc != nullptr && doc->database() != nullptr) {
        return doc->database();
    }
    if (acdbHostApplicationServices() != nullptr) {
        return acdbHostApplicationServices()->workingDatabase();
    }
    return nullptr;
}

class ScopedDocWriteLock {
public:
    explicit ScopedDocWriteLock(AcApDocument* doc) : doc_(doc) {
        if (doc_ != nullptr && acDocManager != nullptr) {
            locked_ = (acDocManager->lockDocument(doc_, AcAp::kWrite) == Acad::eOk);
        }
    }
    ~ScopedDocWriteLock() {
        if (locked_ && doc_ != nullptr && acDocManager != nullptr) {
            acDocManager->unlockDocument(doc_);
        }
    }
    ScopedDocWriteLock(const ScopedDocWriteLock&) = delete;
    ScopedDocWriteLock& operator=(const ScopedDocWriteLock&) = delete;

private:
    AcApDocument* doc_ = nullptr;
    bool locked_ = false;
};

std::string normalize_global_cmd_name(const ACHAR* raw_cmd) {
    if (raw_cmd == nullptr) {
        return {};
    }
    const std::string utf8 = achar_to_utf8(raw_cmd);
    std::size_t idx = 0;
    while (idx < utf8.size() && (utf8[idx] == '_' || utf8[idx] == '.')) {
        ++idx;
    }
    std::string out;
    out.reserve(utf8.size() - idx);
    for (; idx < utf8.size(); ++idx) {
        out.push_back(static_cast<char>(std::toupper(static_cast<unsigned char>(utf8[idx]))));
    }
    return out;
}

bool model_space_is_empty(AcDbDatabase* db) {
    if (db == nullptr) {
        return false;
    }
    AcDbBlockTable* bt = nullptr;
    if (db->getBlockTable(bt, AcDb::kForRead) != Acad::eOk || bt == nullptr) {
        return false;
    }
    AcDbBlockTableRecord* ms = nullptr;
    const Acad::ErrorStatus es = bt->getAt(ACDB_MODEL_SPACE, ms, AcDb::kForRead);
    bt->close();
    if (es != Acad::eOk || ms == nullptr) {
        return false;
    }
    AcDbBlockTableRecordIterator* it = nullptr;
    bool is_empty = false;
    if (ms->newIterator(it) == Acad::eOk && it != nullptr) {
        is_empty = it->done();
        delete it;
    }
    ms->close();
    return is_empty;
}

// Note: Intentionally NO ACRX_DECLARE_MEMBERS (BRX KnownDifferences.txt:85-94)
// and NO ARX-only overrides (documentTitleUpdated, beginCloseAll, getDocumentIterator).
class CadfDocManagerReactor : public AcApDocManagerReactor {
public:
    void documentLockModeChanged(AcApDocument* pDoc,
                                 AcAp::DocLockMode myPreviousMode,
                                 AcAp::DocLockMode myCurrentMode,
                                 AcAp::DocLockMode currentMode,
                                 const ACHAR* pGlobalCmdName) override {
        if (pDoc == nullptr || pDoc->database() == nullptr || pGlobalCmdName == nullptr) {
            return;
        }
        // Ignore unlock notifications (prefixed with '#') or empty command names.
        if (pGlobalCmdName[0] == ACRX_T('\0') || pGlobalCmdName[0] == ACRX_T('#')) {
            return;
        }

        AcDbDatabase* db = pDoc->database();
        auto& store = SessionStore::instance();
        if (!store.is_bound(db) || store.is_in_cadf_op(db)) {
            return;
        }

        const std::string cmd = normalize_global_cmd_name(pGlobalCmdName);
        if (cmd == "QSAVE" || cmd == "SAVE") {
            veto();
            if (acDocManager != nullptr) {
                acDocManager->sendStringToExecute(
                    pDoc, ACRX_T("_.CADFSAVE_BOUND "), true, false, false);
            }
            return;
        }

        if (cmd == "SAVEAS") {
            if (store.consume_bypass_next_saveas(db)) {
                // One-shot bypass for native DWG/DXF SAVEAS.
                return;
            }
            veto();
            if (acDocManager != nullptr) {
                acDocManager->sendStringToExecute(
                    pDoc, ACRX_T("_.CADFSAVEAS_DISPATCH "), true, false, false);
            }
            return;
        }
    }

    void documentToBeDestroyed(AcApDocument* pDoc) override {
        if (pDoc != nullptr && pDoc->database() != nullptr) {
            SessionStore::instance().erase(pDoc->database());
        }
    }
};

// Note: Intentionally NO ACRX_DECLARE_MEMBERS and NO signature-divergent sysVarChanged.
class CadfEditorReactor : public AcEditorReactor {
public:
    void saveComplete(AcDbDatabase* pDb, const ACHAR* pActualName) override {
        if (pDb == nullptr) {
            return;
        }
        auto& store = SessionStore::instance();
        if (store.is_bound(pDb) && !store.is_in_cadf_op(pDb)) {
            // Native DWG/DXF save completed: detach CADF session so subsequent QSAVE writes DWG.
            store.detach(pDb);
        }
    }

    void beginDocClose(AcDbDatabase* pDb) override {
        if (pDb == nullptr) {
            return;
        }
        auto& store = SessionStore::instance();
        if (!store.is_bound(pDb) || store.is_in_cadf_op(pDb) ||
            store.is_prompt_in_progress(pDb)) {
            return;
        }
        if (get_dbmod(pDb) == 0) {
            return;
        }
        if (get_expert() >= 2) {
            return;
        }

        ScopedPromptGuard prompt_guard(pDb);
        const std::string bound_path = store.bound_path(pDb);
        const CloseChoice choice = prompt_close_dirty(path_basename_utf8(bound_path));
        if (choice == CloseChoice::kSave) {
            AcApDocument* doc = (acDocManager != nullptr) ? acDocManager->document(pDb) : nullptr;
            ScopedDocWriteLock lock(doc);
            ScopedCadfOp op_guard(pDb);
            std::string err;
            if (!cadf_export_from_db(pDb, bound_path.c_str(), err)) {
                print_msg("Failed to save CADF before close: " + err);
                veto();
                return;
            }
            reset_dbmod(pDb);
        } else if (choice == CloseChoice::kDiscard) {
            reset_dbmod(pDb);
        } else {
            veto();
        }
    }

    void databaseToBeDestroyed(AcDbDatabase* pDb) override {
        if (pDb != nullptr) {
            SessionStore::instance().erase(pDb);
        }
    }
};

std::unique_ptr<CadfDocManagerReactor> g_doc_reactor;
std::unique_ptr<CadfEditorReactor> g_editor_reactor;

struct MdiOpenContext {
    std::string path_utf8;
    bool force_new_doc = false;
    bool ok = false;
    std::string err;
};

void open_cadf_in_app_context(void* raw_ctx) {
    auto* ctx = static_cast<MdiOpenContext*>(raw_ctx);
    if (ctx == nullptr) {
        return;
    }
    if (acDocManager == nullptr) {
        ctx->err = "Document manager is unavailable.";
        ctx->ok = false;
        return;
    }

    AcApDocument* cur_doc = acDocManager->mdiActiveDocument();
    if (cur_doc == nullptr) {
        cur_doc = acDocManager->curDocument();
    }

    bool can_reuse = false;
    if (!ctx->force_new_doc && cur_doc != nullptr) {
        AcDbDatabase* cur_db = cur_doc->database();
        if (cur_db != nullptr &&
            !SessionStore::instance().is_bound(cur_db) &&
            get_dbmod(cur_db) == 0 &&
            !cur_doc->isNamedDrawing() &&
            model_space_is_empty(cur_db)) {
            can_reuse = true;
        }
    }

    AcApDocument* target_doc = nullptr;
    bool created_new_doc = false;
    if (can_reuse) {
        target_doc = cur_doc;
    } else {
        Acad::ErrorStatus es = acDocManager->appContextNewDocument(nullptr);
        if (es != Acad::eOk) {
            es = acDocManager->appContextNewDocument(ACRX_T(""));
        }
        if (es != Acad::eOk) {
            ctx->err = "Failed to create new MDI document.";
            ctx->ok = false;
            return;
        }
        target_doc = acDocManager->mdiActiveDocument();
        if (target_doc == nullptr) {
            target_doc = acDocManager->curDocument();
        }
        if (target_doc == nullptr) {
            ctx->err = "No active document available after appContextNewDocument.";
            ctx->ok = false;
            return;
        }
        created_new_doc = true;
    }

    AcDbDatabase* target_db = target_doc->database();
    if (target_db == nullptr) {
        if (created_new_doc) {
            acDocManager->appContextCloseDocument(target_doc);
        }
        ctx->err = "Target MDI document has no database.";
        ctx->ok = false;
        return;
    }

    bool import_ok = false;
    {
        ScopedDocWriteLock lock(target_doc);
        ScopedCadfOp op_guard(target_db);
        target_doc->pushDbmod();
        import_ok = cadf_import_into_db(target_db, ctx->path_utf8.c_str(), ctx->err);
        target_doc->popDbmod();
        if (import_ok) {
            reset_dbmod(target_db);
            set_doc_title(target_doc, path_basename_utf8(ctx->path_utf8));
            SessionStore::instance().bind(target_db, ctx->path_utf8);
        }
    }

    if (!import_ok) {
        if (created_new_doc) {
            acDocManager->appContextCloseDocument(target_doc);
        }
        ctx->ok = false;
        return;
    }

    ctx->ok = true;
}

}  // namespace

void install_lifecycle_reactors() {
    if (!g_doc_reactor && acDocManager != nullptr) {
        g_doc_reactor = std::make_unique<CadfDocManagerReactor>();
        acDocManager->addReactor(g_doc_reactor.get());
    }
    if (!g_editor_reactor && acedEditor != nullptr) {
        g_editor_reactor = std::make_unique<CadfEditorReactor>();
        acedEditor->addReactor(g_editor_reactor.get());
    }
}

void remove_lifecycle_reactors() {
    if (g_editor_reactor) {
        if (acedEditor != nullptr) {
            acedEditor->removeReactor(g_editor_reactor.get());
        }
        g_editor_reactor.reset();
    }
    if (g_doc_reactor) {
        if (acDocManager != nullptr) {
            acDocManager->removeReactor(g_doc_reactor.get());
        }
        g_doc_reactor.reset();
    }
    SessionStore::instance().clear();
}

bool open_cadf_in_mdi(const std::string& path_utf8, bool force_new_doc, std::string& err) {
    if (path_utf8.empty()) {
        err = "Empty CADF file path.";
        return false;
    }
    if (acDocManager == nullptr) {
        AcDbDatabase* db = active_database();
        ScopedCadfOp op_guard(db);
        if (!cadf_import_into_db(db, path_utf8.c_str(), err)) {
            return false;
        }
        reset_dbmod(db);
        SessionStore::instance().bind(db, path_utf8);
        return true;
    }

    MdiOpenContext ctx;
    ctx.path_utf8 = path_utf8;
    ctx.force_new_doc = force_new_doc;

    if (acDocManager->isApplicationContext()) {
        open_cadf_in_app_context(&ctx);
    } else {
        acDocManager->executeInApplicationContext(open_cadf_in_app_context, &ctx);
    }

    err = ctx.err;
    return ctx.ok;
}

bool save_active_doc_as_cadf(const std::string& path_utf8, bool update_title, std::string& err) {
    if (path_utf8.empty()) {
        err = "Empty CADF destination path.";
        return false;
    }
    AcApDocument* doc = active_document();
    AcDbDatabase* db = active_database();
    if (db == nullptr) {
        err = "No active database available.";
        return false;
    }

    ScopedDocWriteLock lock(doc);
    ScopedCadfOp op_guard(db);
    if (!cadf_export_from_db(db, path_utf8.c_str(), err)) {
        return false;
    }

    SessionStore::instance().bind(db, path_utf8);
    if (update_title && doc != nullptr) {
        set_doc_title(doc, path_basename_utf8(path_utf8));
    }
    reset_dbmod(db);
    return true;
}

void cmd_cadf_open_mdi() {
    std::string path_utf8;
    if (!prompt_open_cadf_path(path_utf8)) {
        return;
    }
    std::string err;
    if (!open_cadf_in_mdi(path_utf8, /*force_new_doc=*/false, err)) {
        print_msg("CADFOPEN failed: " + err);
        return;
    }
    print_msg("Imported: " + path_utf8);
}

void cmd_cadf_save_interactive() {
    AcDbDatabase* db = active_database();
    const std::string default_path = SessionStore::instance().bound_path(db);
    std::string path_utf8;
    if (!prompt_save_cadf_path(default_path, path_utf8)) {
        return;
    }
    std::string err;
    if (!save_active_doc_as_cadf(path_utf8, /*update_title=*/true, err)) {
        print_msg("CADFSAVE failed: " + err);
        return;
    }
    print_msg("Exported: " + path_utf8);
}

void cmd_cadf_save_bound() {
    AcDbDatabase* db = active_database();
    if (db == nullptr) {
        print_msg("CADFSAVE_BOUND failed: No active database.");
        return;
    }
    const std::string bound_path = SessionStore::instance().bound_path(db);
    if (bound_path.empty()) {
        cmd_cadf_saveas();
        return;
    }
    std::string err;
    if (!save_active_doc_as_cadf(bound_path, /*update_title=*/false, err)) {
        print_msg("CADFSAVE_BOUND failed: " + err);
        return;
    }
    print_msg("Saved: " + bound_path);
}

void cmd_cadf_saveas() {
    AcDbDatabase* db = active_database();
    const std::string default_path = SessionStore::instance().bound_path(db);
    std::string path_utf8;
    if (!prompt_save_cadf_path(default_path, path_utf8)) {
        return;
    }
    std::string err;
    if (!save_active_doc_as_cadf(path_utf8, /*update_title=*/true, err)) {
        print_msg("CADFSAVEAS failed: " + err);
        return;
    }
    print_msg("Saved as: " + path_utf8);
}

void cmd_cadf_saveas_dispatch() {
    AcApDocument* doc = active_document();
    AcDbDatabase* db = active_database();
    if (doc == nullptr || db == nullptr) {
        return;
    }
    const SaveAsChoice choice = prompt_saveas_format();
    if (choice == SaveAsChoice::kCadf) {
        cmd_cadf_saveas();
    } else if (choice == SaveAsChoice::kDwg) {
        SessionStore::instance().set_bypass_next_saveas(db, true);
        if (acDocManager != nullptr) {
            acDocManager->sendStringToExecute(doc, ACRX_T("_.SAVEAS "), true, false, false);
        }
    }
}

}  // namespace cadf_arx
