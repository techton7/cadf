// SPDX-License-Identifier: MIT OR Apache-2.0
// Thin ObjectARX / BRX plugin entrypoint exposing CADFOPEN, CADFSAVE, (cadf-open), (cadf-save).

#include <string>

#include "exporter.hpp"
#include "host_headers.hpp"
#include "importer.hpp"
#include "utf8_conv.hpp"

namespace {

constexpr const ACHAR* kCmdGroup = ACRX_T("CADF_ADAPTER");
constexpr int kLispFuncOpen = 0;
constexpr int kLispFuncSave = 1;
constexpr int kLispFuncLastError = 2;

std::string g_last_error;

class ScopedDocLock {
public:
    ScopedDocLock() {
        if (acDocManager != nullptr) {
            doc_ = acDocManager->curDocument();
            if (doc_ != nullptr) {
                locked_ = (acDocManager->lockDocument(doc_) == Acad::eOk);
            }
        }
    }
    ~ScopedDocLock() {
        if (locked_ && acDocManager != nullptr && doc_ != nullptr) {
            acDocManager->unlockDocument(doc_);
        }
    }
    ScopedDocLock(const ScopedDocLock&) = delete;
    ScopedDocLock& operator=(const ScopedDocLock&) = delete;

private:
    AcApDocument* doc_ = nullptr;
    bool locked_ = false;
};

void print_msg(const std::string& utf8) {
    const auto w = cadf_arx::utf8_to_achar(utf8);
    acutPrintf(ACRX_T("\n[CADF] %s\n"), w.c_str());
}

AcDbDatabase* active_database() {
    if (acDocManager != nullptr && acDocManager->curDocument() != nullptr) {
        AcDbDatabase* doc_db = acDocManager->curDocument()->database();
        if (doc_db != nullptr) {
            return doc_db;
        }
    }
    if (acdbHostApplicationServices() != nullptr) {
        return acdbHostApplicationServices()->workingDatabase();
    }
    return nullptr;
}

void cmd_cadf_open() {
    ACHAR path_buf[1024] = {0};
    if (acedGetString(1, ACRX_T("\nCADF file path to open: "), path_buf) != RTNORM) {
        return;
    }
    const std::string path_utf8 = cadf_arx::achar_to_utf8(path_buf);
    if (path_utf8.empty()) {
        return;
    }
    ScopedDocLock lock;
    AcDbDatabase* db = active_database();
    std::string err;
    g_last_error.clear();
    if (!cadf_arx::cadf_import_into_db(db, path_utf8.c_str(), err)) {
        g_last_error = err;
        print_msg("CADFOPEN failed: " + err);
        return;
    }
    print_msg("Imported: " + path_utf8);
}

void cmd_cadf_save() {
    ACHAR path_buf[1024] = {0};
    if (acedGetString(1, ACRX_T("\nCADF file path to save: "), path_buf) != RTNORM) {
        return;
    }
    const std::string path_utf8 = cadf_arx::achar_to_utf8(path_buf);
    if (path_utf8.empty()) {
        return;
    }
    ScopedDocLock lock;
    AcDbDatabase* db = active_database();
    std::string err;
    g_last_error.clear();
    if (!cadf_arx::cadf_export_from_db(db, path_utf8.c_str(), err)) {
        g_last_error = err;
        print_msg("CADFSAVE failed: " + err);
        return;
    }
    print_msg("Exported: " + path_utf8);
}

void invoke_lisp_subr() {
    const int fn_code = acedGetFunCode();
    if (fn_code == kLispFuncLastError) {
        const auto w = cadf_arx::utf8_to_achar(g_last_error);
        acedRetStr(w.c_str());
        return;
    }

    resbuf* args = acedGetArgs();
    struct ArgsGuard {
        resbuf* rb = nullptr;
        ~ArgsGuard() {
            if (rb != nullptr) {
                acutRelRb(rb);
            }
        }
        ArgsGuard(const ArgsGuard&) = delete;
        ArgsGuard& operator=(const ArgsGuard&) = delete;
    } args_guard{args};

    if (args == nullptr || args->restype != RTSTR || args->resval.rstring == nullptr) {
        g_last_error = "Expected a single UTF-8 string path argument.";
        print_msg(g_last_error);
        acedRetNil();
        return;
    }

    const std::string path_utf8 = cadf_arx::achar_to_utf8(args->resval.rstring);
    ScopedDocLock lock;
    AcDbDatabase* db = active_database();
    std::string err;
    g_last_error.clear();

    if (fn_code == kLispFuncOpen) {
        if (!cadf_arx::cadf_import_into_db(db, path_utf8.c_str(), err)) {
            g_last_error = err;
            print_msg("cadf-open failed: " + err);
            acedRetNil();
            return;
        }
        acedRetT();
        return;
    }

    if (fn_code == kLispFuncSave) {
        if (!cadf_arx::cadf_export_from_db(db, path_utf8.c_str(), err)) {
            g_last_error = err;
            print_msg("cadf-save failed: " + err);
            acedRetNil();
            return;
        }
        acedRetT();
        return;
    }

    g_last_error = "Unknown cadf LISP function code.";
    acedRetNil();
}

}  // namespace

#if defined(_WIN32)
#define CADF_ADAPTER_EXPORT extern "C" __declspec(dllexport)
#else
#define CADF_ADAPTER_EXPORT extern "C" __attribute__((visibility("default")))
#endif

#if defined(_ADESK_MAC_) && !defined(CAD_TARGET_BRX)
#include "id.h"
CADF_ADAPTER_EXPORT int acrxGetApiVersion() {
    return (ACADV_RELMAJOR << 16) | ACADV_RELMINOR;
}
#endif

CADF_ADAPTER_EXPORT AcRx::AppRetCode acrxEntryPoint(AcRx::AppMsgCode msg, void* pkt) {
    switch (msg) {
        case AcRx::kInitAppMsg:
            acrxDynamicLinker->unlockApplication(pkt);
            acrxDynamicLinker->registerAppMDIAware(pkt);
            acedRegCmds->addCommand(kCmdGroup,
                                    ACRX_T("CADFOPEN"),
                                    ACRX_T("CADFOPEN"),
                                    ACRX_CMD_MODAL,
                                    cmd_cadf_open);
            acedRegCmds->addCommand(kCmdGroup,
                                    ACRX_T("CADFSAVE"),
                                    ACRX_T("CADFSAVE"),
                                    ACRX_CMD_MODAL,
                                    cmd_cadf_save);
            break;

        case AcRx::kLoadDwgMsg:
            acedDefun(ACRX_T("cadf-open"), kLispFuncOpen);
            acedDefun(ACRX_T("cadf-save"), kLispFuncSave);
            acedDefun(ACRX_T("cadf-last-error"), kLispFuncLastError);
            break;

        case AcRx::kInvkSubrMsg:
            invoke_lisp_subr();
            return AcRx::kRetOK;

        case AcRx::kUnloadDwgMsg:
            acedUndef(ACRX_T("cadf-open"), kLispFuncOpen);
            acedUndef(ACRX_T("cadf-save"), kLispFuncSave);
            acedUndef(ACRX_T("cadf-last-error"), kLispFuncLastError);
            break;

        case AcRx::kUnloadAppMsg:
            acedRegCmds->removeGroup(kCmdGroup);
            break;

        default:
            break;
    }
    return AcRx::kRetOK;
}
