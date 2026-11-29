// SPDX-License-Identifier: MIT OR Apache-2.0
// Per-document CADF session registry keyed by AcDbDatabase*.

#pragma once

#include <mutex>
#include <string>
#include <unordered_map>

#include "host_headers.hpp"

namespace cadf_arx {

struct CadfDocSession {
    std::string bound_cadf_path;
    bool in_cadf_op = false;
    bool bypass_next_saveas = false;
    bool prompt_in_progress = false;
};

class SessionStore {
public:
    static SessionStore& instance();

    void bind(AcDbDatabase* db, const std::string& path_utf8);
    void detach(AcDbDatabase* db);
    void erase(AcDbDatabase* db);
    void clear();

    CadfDocSession* find(AcDbDatabase* db);
    bool is_bound(AcDbDatabase* db) const;
    std::string bound_path(AcDbDatabase* db) const;

    bool is_in_cadf_op(AcDbDatabase* db) const;
    bool set_in_cadf_op(AcDbDatabase* db, bool in_op);

    bool is_prompt_in_progress(AcDbDatabase* db) const;
    bool set_prompt_in_progress(AcDbDatabase* db, bool in_prompt);

    void set_bypass_next_saveas(AcDbDatabase* db, bool bypass);
    bool consume_bypass_next_saveas(AcDbDatabase* db);

private:
    SessionStore() = default;
    void prune_if_idle_locked(AcDbDatabase* db);

    mutable std::mutex mutex_;
    std::unordered_map<AcDbDatabase*, CadfDocSession> sessions_;
};

/// RAII guard marking `in_cadf_op = true` on entry and restoring prior state on exit.
class ScopedCadfOp {
public:
    explicit ScopedCadfOp(AcDbDatabase* db);
    ~ScopedCadfOp();

    ScopedCadfOp(const ScopedCadfOp&) = delete;
    ScopedCadfOp& operator=(const ScopedCadfOp&) = delete;

private:
    AcDbDatabase* db_ = nullptr;
    bool prev_ = false;
};

/// RAII guard marking `prompt_in_progress = true` on entry and restoring prior state on exit.
class ScopedPromptGuard {
public:
    explicit ScopedPromptGuard(AcDbDatabase* db);
    ~ScopedPromptGuard();

    ScopedPromptGuard(const ScopedPromptGuard&) = delete;
    ScopedPromptGuard& operator=(const ScopedPromptGuard&) = delete;

private:
    AcDbDatabase* db_ = nullptr;
    bool prev_ = false;
};

}  // namespace cadf_arx
