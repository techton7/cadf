// SPDX-License-Identifier: MIT OR Apache-2.0
// D2 Host-DB Sidecar: RegApp "CADF", per-object XDATA IDs, and ACAD_NOD -> CADF_SIDECAR Xrecord.

#include "sidecar.hpp"

#include <cstdio>
#include <cstdlib>
#include <cstring>

#include "utf8_conv.hpp"

namespace cadf_arx {

namespace {

static constexpr const ACHAR* kCadfRegAppW = ACRX_T("CADF");

struct ResbufGuard {
    resbuf* rb = nullptr;
    explicit ResbufGuard(resbuf* p = nullptr) : rb(p) {}
    ~ResbufGuard() {
        if (rb != nullptr) {
            acutRelRb(rb);
        }
    }
    ResbufGuard(const ResbufGuard&) = delete;
    ResbufGuard& operator=(const ResbufGuard&) = delete;
};

Acad::ErrorStatus stamp_tagged_string(AcDbObject* obj, const std::string& payload_utf8) {
    if (obj == nullptr) {
        return Acad::eNullEntityPointer;
    }
    const auto app_w = utf8_to_achar(kCadfRegAppName);
    const auto val_w = utf8_to_achar(payload_utf8);

    ResbufGuard rb(acutBuildList(
        AcDb::kDxfRegAppName, app_w.c_str(),
        AcDb::kDxfXdAsciiString, val_w.c_str(),
        RTNONE));
    if (rb.rb == nullptr) {
        return Acad::eOutOfMemory;
    }
    return obj->setXData(rb.rb);
}

std::optional<std::string> read_tagged_string(const AcDbObject* obj, const char* prefix) {
    if (obj == nullptr) {
        return std::nullopt;
    }
    const auto app_w = utf8_to_achar(kCadfRegAppName);
    ResbufGuard rb(obj->xData(app_w.c_str()));
    if (rb.rb == nullptr) {
        return std::nullopt;
    }
    const std::size_t prefix_len = std::strlen(prefix);
    for (const resbuf* cur = rb.rb; cur != nullptr; cur = cur->rbnext) {
        if (cur->restype == AcDb::kDxfXdAsciiString && cur->resval.rstring != nullptr) {
            std::string s = achar_to_utf8(cur->resval.rstring);
            if (s.size() > prefix_len && s.compare(0, prefix_len, prefix) == 0) {
                return s.substr(prefix_len);
            }
        }
    }
    return std::nullopt;
}

}  // namespace

Acad::ErrorStatus ensure_cadf_regapp(AcDbDatabase* db) {
    if (db == nullptr) {
        return Acad::eNoDatabase;
    }
    const auto app_w = utf8_to_achar(kCadfRegAppName);

    AcDbRegAppTable* raw_table = nullptr;
    Acad::ErrorStatus es = db->getRegAppTable(raw_table, AcDb::kForRead);
    if (es != Acad::eOk || raw_table == nullptr) {
        return es != Acad::eOk ? es : Acad::eNullObjectPointer;
    }
    AcDbObjectPointer<AcDbRegAppTable> table;
    table.acquire(raw_table);

    if (table->has(app_w.c_str())) {
        return Acad::eOk;
    }

    es = table->upgradeOpen();
    if (es != Acad::eOk) {
        return es;
    }
    auto* rec = new AcDbRegAppTableRecord();
    es = rec->setName(app_w.c_str());
    if (es != Acad::eOk) {
        delete rec;
        return es;
    }
    AcDbObjectId rec_id;
    es = table->add(rec_id, rec);
    if (es != Acad::eOk) {
        delete rec;
        return es;
    }
    rec->close();
    return Acad::eOk;
}

Acad::ErrorStatus stamp_entity_id(AcDbObject* obj, std::uint64_t entity_id) {
    if (obj == nullptr) {
        return Acad::eNullEntityPointer;
    }
    static constexpr const char kPrefix[] = "CADF_EID:";
    static constexpr const char kHex[] = "0123456789abcdef";
    ACHAR val_buf[32];
    for (std::size_t i = 0; i < 9; ++i) {
        val_buf[i] = static_cast<ACHAR>(kPrefix[i]);
    }
    for (int i = 0; i < 16; ++i) {
        const unsigned int nibble =
            static_cast<unsigned int>((entity_id >> (60 - i * 4)) & 0xFULL);
        val_buf[9 + i] = static_cast<ACHAR>(kHex[nibble]);
    }
    val_buf[25] = static_cast<ACHAR>(0);

    resbuf rb_val{};
    rb_val.rbnext = nullptr;
    rb_val.restype = AcDb::kDxfXdAsciiString;
    rb_val.resval.rstring = val_buf;

    resbuf rb_app{};
    rb_app.rbnext = &rb_val;
    rb_app.restype = AcDb::kDxfRegAppName;
    rb_app.resval.rstring = const_cast<ACHAR*>(kCadfRegAppW);

    return obj->setXData(&rb_app);
}

std::optional<std::uint64_t> read_entity_id(const AcDbObject* obj) {
    if (obj == nullptr) {
        return std::nullopt;
    }
    ResbufGuard rb(obj->xData(kCadfRegAppW));
    if (rb.rb == nullptr) {
        return std::nullopt;
    }
    static constexpr const char kPrefix[] = "CADF_EID:";
    for (const resbuf* cur = rb.rb; cur != nullptr; cur = cur->rbnext) {
        if (cur->restype == AcDb::kDxfXdAsciiString && cur->resval.rstring != nullptr) {
            const ACHAR* s = cur->resval.rstring;
            bool match = true;
            for (std::size_t i = 0; i < 9; ++i) {
                if (s[i] != static_cast<ACHAR>(kPrefix[i])) {
                    match = false;
                    break;
                }
            }
            if (!match) {
                continue;
            }
            const ACHAR* p = s + 9;
            std::uint64_t val = 0;
            std::size_t digits = 0;
            while (*p != static_cast<ACHAR>(0)) {
                const auto ch = static_cast<unsigned int>(*p);
                std::uint64_t d = 0;
                if (ch >= '0' && ch <= '9') {
                    d = static_cast<std::uint64_t>(ch - '0');
                } else if (ch >= 'a' && ch <= 'f') {
                    d = static_cast<std::uint64_t>(10 + (ch - 'a'));
                } else if (ch >= 'A' && ch <= 'F') {
                    d = static_cast<std::uint64_t>(10 + (ch - 'A'));
                } else {
                    break;
                }
                val = (val << 4) | d;
                ++digits;
                ++p;
            }
            if (digits == 0 || val == 0) {
                return std::nullopt;
            }
            return val;
        }
    }
    return std::nullopt;
}

Acad::ErrorStatus stamp_space_id(AcDbObject* obj, std::uint32_t space_id) {
    char buf[32];
    std::snprintf(buf, sizeof(buf), "CADF_SID:%08x", static_cast<unsigned int>(space_id));
    return stamp_tagged_string(obj, buf);
}

std::optional<std::uint32_t> read_space_id(const AcDbObject* obj) {
    auto hex = read_tagged_string(obj, "CADF_SID:");
    if (!hex.has_value() || hex->empty()) {
        return std::nullopt;
    }
    char* end = nullptr;
    const unsigned long val = std::strtoul(hex->c_str(), &end, 16);
    if (end == hex->c_str()) {
        return std::nullopt;
    }
    return static_cast<std::uint32_t>(val);
}

Acad::ErrorStatus stamp_layer_id(AcDbObject* obj, std::uint32_t layer_id) {
    char buf[32];
    std::snprintf(buf, sizeof(buf), "CADF_LID:%08x", static_cast<unsigned int>(layer_id));
    return stamp_tagged_string(obj, buf);
}

std::optional<std::uint32_t> read_layer_id(const AcDbObject* obj) {
    auto hex = read_tagged_string(obj, "CADF_LID:");
    if (!hex.has_value() || hex->empty()) {
        return std::nullopt;
    }
    char* end = nullptr;
    const unsigned long val = std::strtoul(hex->c_str(), &end, 16);
    if (end == hex->c_str()) {
        return std::nullopt;
    }
    return static_cast<std::uint32_t>(val);
}

Acad::ErrorStatus clear_cadf_xdata(AcDbObject* obj) {
    if (obj == nullptr) {
        return Acad::eNullEntityPointer;
    }
    const auto app_w = utf8_to_achar(kCadfRegAppName);
    ResbufGuard rb(acutBuildList(AcDb::kDxfRegAppName, app_w.c_str(), RTNONE));
    if (rb.rb == nullptr) {
        return Acad::eOutOfMemory;
    }
    return obj->setXData(rb.rb);
}

Acad::ErrorStatus clear_sidecar_xrecord(AcDbDatabase* db) {
    if (db == nullptr) {
        return Acad::eNoDatabase;
    }
    const auto key_w = utf8_to_achar(kCadfSidecarKey);
    AcDbDictionary* raw_nod = nullptr;
    Acad::ErrorStatus es = db->getNamedObjectsDictionary(raw_nod, AcDb::kForRead);
    if (es != Acad::eOk || raw_nod == nullptr) {
        return es;
    }
    AcDbObjectPointer<AcDbDictionary> nod;
    nod.acquire(raw_nod);

    AcDbObjectId xrec_id;
    if (nod->getAt(key_w.c_str(), xrec_id) != Acad::eOk) {
        return Acad::eOk;
    }
    es = nod->upgradeOpen();
    if (es != Acad::eOk) {
        return es;
    }
    nod->remove(key_w.c_str());

    AcDbObjectPointer<AcDbObject> obj(xrec_id, AcDb::kForWrite);
    if (obj.openStatus() == Acad::eOk) {
        obj->erase();
    }
    return Acad::eOk;
}

Acad::ErrorStatus write_sidecar_xrecord(AcDbDatabase* db,
                                        const std::uint8_t* data,
                                        std::size_t len,
                                        std::string& err) {
    if (db == nullptr) {
        err = "null AcDbDatabase";
        return Acad::eNoDatabase;
    }
    Acad::ErrorStatus es = clear_sidecar_xrecord(db);
    if (es != Acad::eOk) {
        err = "failed to clear existing CADF_SIDECAR Xrecord";
        return es;
    }
    if (data == nullptr || len == 0) {
        return Acad::eOk;
    }

    // Build ordered chain of kDxfBinaryChunk (310) resbuf nodes, each <= 127 bytes.
    // Use acutBuildList so the host allocator owns each rbinary.buf freed by acutRelRb.
    resbuf* head = nullptr;
    resbuf* tail = nullptr;
    std::size_t offset = 0;
    while (offset < len) {
        const std::size_t chunk_len =
            (len - offset > kMaxDxfBinaryChunkBytes) ? kMaxDxfBinaryChunkBytes : (len - offset);
        ads_binary bin;
        bin.clen = static_cast<short>(chunk_len);
        bin.buf = const_cast<char*>(reinterpret_cast<const char*>(data + offset));
        resbuf* node = acutBuildList(AcDb::kDxfBinaryChunk, &bin, RTNONE);
        if (node == nullptr) {
            if (head != nullptr) {
                acutRelRb(head);
            }
            err = "out of memory allocating sidecar resbuf";
            return Acad::eOutOfMemory;
        }
        if (head == nullptr) {
            head = node;
            tail = node;
        } else {
            tail->rbnext = node;
            tail = node;
        }
        offset += chunk_len;
    }
    ResbufGuard guard(head);

    AcDbDictionary* raw_nod = nullptr;
    es = db->getNamedObjectsDictionary(raw_nod, AcDb::kForWrite);
    if (es != Acad::eOk || raw_nod == nullptr) {
        err = "failed to open Named Objects Dictionary for write";
        return es != Acad::eOk ? es : Acad::eNullObjectPointer;
    }
    AcDbObjectPointer<AcDbDictionary> nod;
    nod.acquire(raw_nod);

    auto* xrec = new AcDbXrecord();
    es = xrec->setFromRbChain(*head, db);
    if (es != Acad::eOk) {
        delete xrec;
        err = "failed to populate CADF_SIDECAR Xrecord";
        return es;
    }

    const auto key_w = utf8_to_achar(kCadfSidecarKey);
    AcDbObjectId xrec_id;
    es = nod->setAt(key_w.c_str(), xrec, xrec_id);
    if (es != Acad::eOk) {
        delete xrec;
        err = "failed to attach CADF_SIDECAR Xrecord to Named Objects Dictionary";
        return es;
    }
    xrec->close();
    return Acad::eOk;
}

bool read_sidecar_xrecord(AcDbDatabase* db,
                          std::vector<std::uint8_t>& out_bytes,
                          std::string& err) {
    out_bytes.clear();
    if (db == nullptr) {
        return false;
    }
    AcDbDictionary* raw_nod = nullptr;
    if (db->getNamedObjectsDictionary(raw_nod, AcDb::kForRead) != Acad::eOk || raw_nod == nullptr) {
        return false;
    }
    AcDbObjectPointer<AcDbDictionary> nod;
    nod.acquire(raw_nod);

    const auto key_w = utf8_to_achar(kCadfSidecarKey);
    AcDbObjectId xrec_id;
    if (nod->getAt(key_w.c_str(), xrec_id) != Acad::eOk) {
        return false;
    }

    AcDbObjectPointer<AcDbXrecord> xrec(xrec_id, AcDb::kForRead);
    if (xrec.openStatus() != Acad::eOk) {
        err = "failed to open CADF_SIDECAR Xrecord for read";
        return false;
    }

    resbuf* raw_rb = nullptr;
    if (xrec->rbChain(&raw_rb, db) != Acad::eOk) {
        err = "failed to read CADF_SIDECAR Xrecord resbuf chain";
        return false;
    }
    ResbufGuard guard(raw_rb);

    for (const resbuf* cur = raw_rb; cur != nullptr; cur = cur->rbnext) {
        if (cur->restype == AcDb::kDxfBinaryChunk &&
            cur->resval.rbinary.clen > 0 &&
            cur->resval.rbinary.buf != nullptr) {
            const auto* bytes = reinterpret_cast<const std::uint8_t*>(cur->resval.rbinary.buf);
            out_bytes.insert(out_bytes.end(),
                             bytes,
                             bytes + static_cast<std::size_t>(cur->resval.rbinary.clen));
        }
    }
    return true;
}

}  // namespace cadf_arx
