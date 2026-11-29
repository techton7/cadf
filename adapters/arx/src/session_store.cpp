// SPDX-License-Identifier: MIT OR Apache-2.0
// Per-document CADF session registry keyed by AcDbDatabase*.

#include "session_store.hpp"

namespace cadf_arx {

SessionStore& SessionStore::instance() {
    static SessionStore store;
    return store;
}

void SessionStore::bind(AcDbDatabase* db, const std::string& path_utf8) {
    if (db == nullptr) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto& entry = sessions_[db];
    entry.bound_cadf_path = path_utf8;
    entry.bypass_next_saveas = false;
}

void SessionStore::detach(AcDbDatabase* db) {
    if (db == nullptr) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return;
    }
    it->second.bound_cadf_path.clear();
    it->second.bypass_next_saveas = false;
    prune_if_idle_locked(db);
}

void SessionStore::erase(AcDbDatabase* db) {
    if (db == nullptr) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    sessions_.erase(db);
}

void SessionStore::clear() {
    std::lock_guard<std::mutex> lock(mutex_);
    sessions_.clear();
}

CadfDocSession* SessionStore::find(AcDbDatabase* db) {
    if (db == nullptr) {
        return nullptr;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return nullptr;
    }
    return &it->second;
}

bool SessionStore::is_bound(AcDbDatabase* db) const {
    if (db == nullptr) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    const auto it = sessions_.find(db);
    return it != sessions_.end() && !it->second.bound_cadf_path.empty();
}

std::string SessionStore::bound_path(AcDbDatabase* db) const {
    if (db == nullptr) {
        return {};
    }
    std::lock_guard<std::mutex> lock(mutex_);
    const auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return {};
    }
    return it->second.bound_cadf_path;
}

bool SessionStore::is_in_cadf_op(AcDbDatabase* db) const {
    if (db == nullptr) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    const auto it = sessions_.find(db);
    return it != sessions_.end() && it->second.in_cadf_op;
}

bool SessionStore::set_in_cadf_op(AcDbDatabase* db, bool in_op) {
    if (db == nullptr) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (in_op) {
        auto& entry = sessions_[db];
        const bool prev = entry.in_cadf_op;
        entry.in_cadf_op = true;
        return prev;
    }
    auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return false;
    }
    const bool prev = it->second.in_cadf_op;
    it->second.in_cadf_op = false;
    prune_if_idle_locked(db);
    return prev;
}

bool SessionStore::is_prompt_in_progress(AcDbDatabase* db) const {
    if (db == nullptr) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    const auto it = sessions_.find(db);
    return it != sessions_.end() && it->second.prompt_in_progress;
}

bool SessionStore::set_prompt_in_progress(AcDbDatabase* db, bool in_prompt) {
    if (db == nullptr) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (in_prompt) {
        auto& entry = sessions_[db];
        const bool prev = entry.prompt_in_progress;
        entry.prompt_in_progress = true;
        return prev;
    }
    auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return false;
    }
    const bool prev = it->second.prompt_in_progress;
    it->second.prompt_in_progress = false;
    prune_if_idle_locked(db);
    return prev;
}

void SessionStore::set_bypass_next_saveas(AcDbDatabase* db, bool bypass) {
    if (db == nullptr) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return;
    }
    it->second.bypass_next_saveas = bypass;
}

bool SessionStore::consume_bypass_next_saveas(AcDbDatabase* db) {
    if (db == nullptr) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = sessions_.find(db);
    if (it == sessions_.end() || !it->second.bypass_next_saveas) {
        return false;
    }
    it->second.bypass_next_saveas = false;
    return true;
}

void SessionStore::prune_if_idle_locked(AcDbDatabase* db) {
    auto it = sessions_.find(db);
    if (it == sessions_.end()) {
        return;
    }
    const auto& s = it->second;
    if (s.bound_cadf_path.empty() && !s.in_cadf_op && !s.bypass_next_saveas &&
        !s.prompt_in_progress) {
        sessions_.erase(it);
    }
}

ScopedCadfOp::ScopedCadfOp(AcDbDatabase* db) : db_(db) {
    if (db_ != nullptr) {
        prev_ = SessionStore::instance().set_in_cadf_op(db_, true);
    }
}

ScopedCadfOp::~ScopedCadfOp() {
    if (db_ != nullptr) {
        SessionStore::instance().set_in_cadf_op(db_, prev_);
    }
}

ScopedPromptGuard::ScopedPromptGuard(AcDbDatabase* db) : db_(db) {
    if (db_ != nullptr) {
        prev_ = SessionStore::instance().set_prompt_in_progress(db_, true);
    }
}

ScopedPromptGuard::~ScopedPromptGuard() {
    if (db_ != nullptr) {
        SessionStore::instance().set_prompt_in_progress(db_, prev_);
    }
}

}  // namespace cadf_arx
