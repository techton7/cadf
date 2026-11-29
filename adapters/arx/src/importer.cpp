// SPDX-License-Identifier: MIT OR Apache-2.0
// CADF -> AcDbDatabase importer for AutoCAD ObjectARX and BricsCAD BRX.

#include "importer.hpp"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <string>
#include <string_view>
#include <unordered_map>
#include <vector>

#include "cadf.h"
#include "sidecar.hpp"
#include "utf8_conv.hpp"

namespace cadf_arx {

namespace {

struct CadfDocGuard {
    CadfDoc* doc = nullptr;
    ~CadfDocGuard() {
        if (doc != nullptr) {
            cadf_doc_free(doc);
        }
    }
    CadfDocGuard(const CadfDocGuard&) = delete;
    CadfDocGuard& operator=(const CadfDocGuard&) = delete;
    CadfDocGuard() = default;
};

struct CadfSpaceReaderGuard {
    CadfSpaceReader* reader = nullptr;
    ~CadfSpaceReaderGuard() {
        if (reader != nullptr) {
            cadf_space_reader_free(reader);
        }
    }
    CadfSpaceReaderGuard(const CadfSpaceReaderGuard&) = delete;
    CadfSpaceReaderGuard& operator=(const CadfSpaceReaderGuard&) = delete;
    CadfSpaceReaderGuard() = default;
};

struct CadfBatchGuard {
    CadfReadBatchView* batch = nullptr;
    ~CadfBatchGuard() {
        if (batch != nullptr) {
            cadf_read_batch_free(batch);
        }
    }
    CadfBatchGuard(const CadfBatchGuard&) = delete;
    CadfBatchGuard& operator=(const CadfBatchGuard&) = delete;
    CadfBatchGuard() = default;
};

struct CadfByteBufferGuard {
    CadfByteBuffer* buf = nullptr;
    ~CadfByteBufferGuard() {
        if (buf != nullptr) {
            cadf_byte_buffer_free(buf);
        }
    }
    CadfByteBufferGuard(const CadfByteBufferGuard&) = delete;
    CadfByteBufferGuard& operator=(const CadfByteBufferGuard&) = delete;
    CadfByteBufferGuard() = default;
};

struct ScopedUndoDisable {
    AcDbDatabase* db = nullptr;
    bool was_recording = false;
    explicit ScopedUndoDisable(AcDbDatabase* target_db) : db(target_db) {
        if (db != nullptr) {
            was_recording = db->undoRecording();
            if (was_recording) {
                db->disableUndoRecording(true);
            }
        }
    }
    ~ScopedUndoDisable() {
        if (db != nullptr && was_recording) {
            db->disableUndoRecording(false);
        }
    }
    ScopedUndoDisable(const ScopedUndoDisable&) = delete;
    ScopedUndoDisable& operator=(const ScopedUndoDisable&) = delete;
};

std::string_view sv_from_cadf(CadfStrView v) {
    if (v.ptr == nullptr || v.len == 0) {
        return {};
    }
    return std::string_view(reinterpret_cast<const char*>(v.ptr), v.len);
}

std::string last_ffi_err(const char* ctx) {
    const char* msg = cadf_last_error_message();
    if (msg != nullptr && msg[0] != '\0') {
        return std::string(ctx) + ": " + msg;
    }
    return std::string(ctx);
}

AcCmColor to_accm_color(const CadfColor& c) {
    AcCmColor out;
    switch (c.tag) {
        case CADF_COLOR_BY_LAYER:
            out.setColorIndex(256);
            break;
        case CADF_COLOR_BY_BLOCK:
            out.setColorIndex(0);
            break;
        case CADF_COLOR_INDEX:
            out.setColorIndex(static_cast<Adesk::UInt16>(c.r));
            break;
        case CADF_COLOR_TRUE_COLOR:
            out.setRGB(c.r, c.g, c.b);
            break;
        default:
            out.setColorIndex(256);
            break;
    }
    return out;
}

AcDb::LineWeight to_acdb_lineweight(std::int16_t lw) {
    switch (lw) {
        case -3: return AcDb::kLnWtByLwDefault;
        case -2: return AcDb::kLnWtByBlock;
        case -1: return AcDb::kLnWtByLayer;
        default: break;
    }
    if (lw < 0) {
        return AcDb::kLnWtByLayer;
    }
    static constexpr AcDb::LineWeight kValidWeights[] = {
        AcDb::kLnWt000, AcDb::kLnWt005, AcDb::kLnWt009, AcDb::kLnWt013,
        AcDb::kLnWt015, AcDb::kLnWt018, AcDb::kLnWt020, AcDb::kLnWt025,
        AcDb::kLnWt030, AcDb::kLnWt035, AcDb::kLnWt040, AcDb::kLnWt050,
        AcDb::kLnWt053, AcDb::kLnWt060, AcDb::kLnWt070, AcDb::kLnWt080,
        AcDb::kLnWt090, AcDb::kLnWt100, AcDb::kLnWt106, AcDb::kLnWt120,
        AcDb::kLnWt140, AcDb::kLnWt158, AcDb::kLnWt200, AcDb::kLnWt211
    };
    AcDb::LineWeight best = AcDb::kLnWt000;
    int best_diff = std::abs(static_cast<int>(lw) - static_cast<int>(best));
    for (AcDb::LineWeight cand : kValidWeights) {
        const int diff = std::abs(static_cast<int>(lw) - static_cast<int>(cand));
        if (diff < best_diff) {
            best_diff = diff;
            best = cand;
        }
    }
    return best;
}

AcGeVector3d read_normal(const bool* has_ext, const double (*exts)[3], std::size_t idx) {
    if (has_ext != nullptr && exts != nullptr && has_ext[idx]) {
        AcGeVector3d v(exts[idx][0], exts[idx][1], exts[idx][2]);
        const double len = v.length();
        if (len > 1e-12) {
            return v / len;
        }
    }
    return AcGeVector3d::kZAxis;
}

bool iequals_ascii(std::string_view a, std::string_view b) {
    if (a.size() != b.size()) {
        return false;
    }
    for (std::size_t i = 0; i < a.size(); ++i) {
        unsigned char ca = static_cast<unsigned char>(a[i]);
        unsigned char cb = static_cast<unsigned char>(b[i]);
        if (ca >= 'A' && ca <= 'Z') ca = static_cast<unsigned char>(ca - 'A' + 'a');
        if (cb >= 'A' && cb <= 'Z') cb = static_cast<unsigned char>(cb - 'A' + 'a');
        if (ca != cb) return false;
    }
    return true;
}

bool clear_btr_entities(AcDbBlockTableRecord* btr, bool preserve_viewports) {
    if (btr == nullptr) {
        return false;
    }
    AcDbBlockTableRecordIterator* raw_it = nullptr;
    if (btr->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        return false;
    }
    std::vector<AcDbObjectId> to_erase;
    for (; !raw_it->done(); raw_it->step()) {
        AcDbObjectId ent_id;
        if (raw_it->getEntityId(ent_id) == Acad::eOk && !ent_id.isNull()) {
            to_erase.push_back(ent_id);
        }
    }
    delete raw_it;

    bool preserved_existing = false;
    for (const AcDbObjectId& id : to_erase) {
        AcDbObjectPointer<AcDbEntity> ent(id, AcDb::kForWrite);
        if (ent.openStatus() == Acad::eOk) {
            if (preserve_viewports && AcDbViewport::cast(ent.object()) != nullptr) {
                preserved_existing = true;
                continue;
            }
            if (ent->erase() != Acad::eOk) {
                preserved_existing = true;
            }
        }
    }

    // Clear any stale draw-order sortents table on this BTR so fresh imports start clean.
    AcDbSortentsTable* raw_sort = nullptr;
    if (btr->getSortentsTable(raw_sort, AcDb::kForWrite, false) == Acad::eOk &&
        raw_sort != nullptr) {
        AcDbObjectPointer<AcDbSortentsTable> sort_tbl;
        sort_tbl.acquire(raw_sort);
        sort_tbl->erase();
    }
    return preserved_existing;
}

void unlock_and_thaw_all_layers(AcDbDatabase* db) {
    if (db == nullptr) {
        return;
    }
    AcDbLayerTable* raw_tbl = nullptr;
    if (db->getLayerTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        return;
    }
    AcDbObjectPointer<AcDbLayerTable> tbl;
    tbl.acquire(raw_tbl);

    AcDbLayerTableIterator* raw_it = nullptr;
    if (tbl->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        return;
    }
    std::vector<AcDbObjectId> layer_ids;
    for (; !raw_it->done(); raw_it->step()) {
        AcDbObjectId lid;
        if (raw_it->getRecordId(lid) == Acad::eOk && !lid.isNull()) {
            layer_ids.push_back(lid);
        }
    }
    delete raw_it;

    for (const AcDbObjectId& lid : layer_ids) {
        AcDbObjectPointer<AcDbLayerTableRecord> rec(lid, AcDb::kForWrite);
        if (rec.openStatus() == Acad::eOk) {
            if (rec->isLocked()) {
                rec->setIsLocked(false);
            }
            if (rec->isFrozen()) {
                rec->setIsFrozen(false);
            }
        }
    }
}

void clear_all_database_entities(AcDbDatabase* db) {
    if (db == nullptr) {
        return;
    }
    AcDbBlockTable* raw_bt = nullptr;
    if (db->getBlockTable(raw_bt, AcDb::kForRead) != Acad::eOk || raw_bt == nullptr) {
        return;
    }
    AcDbObjectPointer<AcDbBlockTable> bt;
    bt.acquire(raw_bt);

    AcDbObjectId ms_btr_id;
    bt->getAt(ACDB_MODEL_SPACE, ms_btr_id);

    AcDbBlockTableIterator* raw_it = nullptr;
    if (bt->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        return;
    }
    std::vector<AcDbObjectId> btr_ids;
    for (; !raw_it->done(); raw_it->step()) {
        AcDbObjectId bid;
        if (raw_it->getRecordId(bid) == Acad::eOk && !bid.isNull()) {
            btr_ids.push_back(bid);
        }
    }
    delete raw_it;

    for (const AcDbObjectId& bid : btr_ids) {
        AcDbObjectPointer<AcDbBlockTableRecord> btr(bid, AcDb::kForWrite);
        if (btr.openStatus() != Acad::eOk) {
            continue;
        }
        if (btr->isAnonymous() || btr->isFromExternalReference()) {
            continue;
        }
        if (bid == ms_btr_id) {
            clear_btr_entities(btr.object(), false);
        } else if (btr->isLayout()) {
            clear_btr_entities(btr.object(), true);
        } else {
            const ACHAR* name_w = nullptr;
            if (btr->getName(name_w) == Acad::eOk && name_w != nullptr) {
                const std::string name = achar_to_utf8(name_w);
                if (!name.empty() && name[0] != '*') {
                    clear_btr_entities(btr.object(), false);
                }
            }
        }
    }
}

void erase_stale_blocks(AcDbDatabase* db, const CadfDoc* doc) {
    if (db == nullptr || doc == nullptr) {
        return;
    }
    std::vector<std::string> incoming_blocks;
    const std::size_t blk_count = cadf_doc_block_def_count(doc);
    incoming_blocks.reserve(blk_count);
    for (std::size_t i = 0; i < blk_count; ++i) {
        CadfBlockDefInfo info{};
        if (cadf_doc_get_block_def(doc, i, &info) == CADF_OK) {
            const std::string_view sv = sv_from_cadf(info.name);
            if (!sv.empty()) {
                incoming_blocks.emplace_back(sv);
            }
        }
    }

    auto is_incoming = [&](std::string_view name) {
        for (const auto& inc : incoming_blocks) {
            if (iequals_ascii(inc, name)) {
                return true;
            }
        }
        return false;
    };

    AcDbBlockTable* raw_bt = nullptr;
    if (db->getBlockTable(raw_bt, AcDb::kForRead) != Acad::eOk || raw_bt == nullptr) {
        return;
    }
    AcDbObjectPointer<AcDbBlockTable> bt;
    bt.acquire(raw_bt);

    AcDbBlockTableIterator* raw_it = nullptr;
    if (bt->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        return;
    }
    std::vector<AcDbObjectId> stale_ids;
    for (; !raw_it->done(); raw_it->step()) {
        AcDbBlockTableRecord* raw_btr = nullptr;
        if (raw_it->getRecord(raw_btr, AcDb::kForRead) != Acad::eOk || raw_btr == nullptr) {
            continue;
        }
        AcDbObjectPointer<AcDbBlockTableRecord> btr;
        btr.acquire(raw_btr);
        if (btr->isLayout() || btr->isAnonymous() || btr->isFromExternalReference()) {
            continue;
        }
        const ACHAR* name_w = nullptr;
        if (btr->getName(name_w) != Acad::eOk || name_w == nullptr) {
            continue;
        }
        const std::string name = achar_to_utf8(name_w);
        if (name.empty() || name[0] == '*') {
            continue;
        }
        if (!is_incoming(name)) {
            stale_ids.push_back(btr->objectId());
        }
    }
    delete raw_it;

    for (const AcDbObjectId& bid : stale_ids) {
        AcDbObjectPointer<AcDbBlockTableRecord> btr(bid, AcDb::kForWrite);
        if (btr.openStatus() == Acad::eOk) {
            if (btr->erase() != Acad::eOk) {
                clear_cadf_xdata(btr.object());
            }
        }
    }
}

struct ImportTables {
    std::unordered_map<std::uint32_t, AcDbObjectId> linetypes;
    std::unordered_map<std::uint32_t, AcDbObjectId> text_styles;
    std::unordered_map<std::uint32_t, AcDbObjectId> layers;
    std::unordered_map<std::uint32_t, AcDbObjectId> blocks;
    AcDbObjectId default_layer_id;
    AcDbObjectId default_text_style_id;
};

void apply_common_props(AcDbEntity* ent, const CadfCommonProps& cp, const ImportTables& tables) {
    if (ent == nullptr) {
        return;
    }
    auto layer_it = tables.layers.find(cp.layer_id);
    if (layer_it != tables.layers.end() && !layer_it->second.isNull()) {
        ent->setLayer(layer_it->second);
    } else if (!tables.default_layer_id.isNull()) {
        ent->setLayer(tables.default_layer_id);
    }

    if (cp.has_color) {
        ent->setColor(to_accm_color(cp.color));
    } else if ((cp.flags & CADF_ENTITY_FLAG_BY_BLOCK) != 0) {
        AcCmColor c;
        c.setColorIndex(0);
        ent->setColor(c);
    } else {
        AcCmColor c;
        c.setColorIndex(256);
        ent->setColor(c);
    }

    if (cp.has_linetype_id) {
        auto lt_it = tables.linetypes.find(cp.linetype_id);
        if (lt_it != tables.linetypes.end() && !lt_it->second.isNull()) {
            ent->setLinetype(lt_it->second);
        }
    }

    if (cp.has_lineweight) {
        ent->setLineWeight(to_acdb_lineweight(cp.lineweight));
    } else {
        ent->setLineWeight(AcDb::kLnWtByLayer);
    }

    if (cp.has_ltscale && cp.ltscale > 0.0) {
        ent->setLinetypeScale(cp.ltscale);
    }

    if (cp.has_transparency) {
        AcCmTransparency tr;
        tr.setAlpha(cp.transparency);
        ent->setTransparency(tr);
    }

    const bool visible = (cp.flags & CADF_ENTITY_FLAG_VISIBLE) != 0;
    ent->setVisibility(visible ? AcDb::kVisible : AcDb::kInvisible);
}

bool upsert_linetypes(AcDbDatabase* db, const CadfDoc* doc, ImportTables& tables, std::string& err) {
    AcDbLinetypeTable* raw_tbl = nullptr;
    if (db->getLinetypeTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        err = "failed to open AcDbLinetypeTable";
        return false;
    }
    AcDbObjectPointer<AcDbLinetypeTable> tbl;
    tbl.acquire(raw_tbl);

    const std::size_t count = cadf_doc_linetype_count(doc);
    for (std::size_t i = 0; i < count; ++i) {
        CadfLinetypeInfo info{};
        if (cadf_doc_get_linetype(doc, i, &info) != CADF_OK) {
            err = last_ffi_err("cadf_doc_get_linetype");
            return false;
        }
        const std::string_view name_sv = sv_from_cadf(info.name);
        if (name_sv.empty()) {
            continue;
        }
        const auto name_w = utf8_to_achar(name_sv);

        AcDbObjectId rec_id;
        if (tbl->getAt(name_w.c_str(), rec_id) == Acad::eOk && !rec_id.isNull()) {
            tables.linetypes[info.id] = rec_id;
            if (!iequals_ascii(name_sv, "ByLayer") && !iequals_ascii(name_sv, "ByBlock")) {
                AcDbObjectPointer<AcDbLinetypeTableRecord> rec(rec_id, AcDb::kForWrite);
                if (rec.openStatus() == Acad::eOk) {
                    const auto desc_w = utf8_to_achar(sv_from_cadf(info.description));
                    rec->setComments(desc_w.c_str());
                    if (!iequals_ascii(name_sv, "Continuous") &&
                        info.dashes_len > 0 && info.dashes_ptr != nullptr) {
                        rec->setNumDashes(static_cast<int>(info.dashes_len));
                        double total_len = 0.0;
                        for (std::size_t d = 0; d < info.dashes_len; ++d) {
                            total_len += std::fabs(info.dashes_ptr[d]);
                            rec->setDashLengthAt(static_cast<int>(d), info.dashes_ptr[d]);
                        }
                        rec->setPatternLength(total_len);
                    }
                }
            }
            continue;
        }

        if (!tbl->isWriteEnabled() && tbl->upgradeOpen() != Acad::eOk) {
            err = "failed to upgrade AcDbLinetypeTable for write";
            return false;
        }
        auto* rec = new AcDbLinetypeTableRecord();
        rec->setName(name_w.c_str());
        const auto desc_w = utf8_to_achar(sv_from_cadf(info.description));
        rec->setComments(desc_w.c_str());
        if (info.dashes_len > 0 && info.dashes_ptr != nullptr) {
            rec->setNumDashes(static_cast<int>(info.dashes_len));
            double total_len = 0.0;
            for (std::size_t d = 0; d < info.dashes_len; ++d) {
                total_len += std::fabs(info.dashes_ptr[d]);
                rec->setDashLengthAt(static_cast<int>(d), info.dashes_ptr[d]);
            }
            rec->setPatternLength(total_len);
        }
        if (tbl->add(rec_id, rec) != Acad::eOk) {
            delete rec;
            continue;
        }
        rec->close();
        tables.linetypes[info.id] = rec_id;
    }
    return true;
}

bool upsert_text_styles(AcDbDatabase* db, const CadfDoc* doc, ImportTables& tables, std::string& err) {
    AcDbTextStyleTable* raw_tbl = nullptr;
    if (db->getTextStyleTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        err = "failed to open AcDbTextStyleTable";
        return false;
    }
    AcDbObjectPointer<AcDbTextStyleTable> tbl;
    tbl.acquire(raw_tbl);

    const auto std_w = utf8_to_achar("Standard");
    tbl->getAt(std_w.c_str(), tables.default_text_style_id);

    const std::size_t count = cadf_doc_text_style_count(doc);
    for (std::size_t i = 0; i < count; ++i) {
        CadfTextStyleInfo info{};
        if (cadf_doc_get_text_style(doc, i, &info) != CADF_OK) {
            err = last_ffi_err("cadf_doc_get_text_style");
            return false;
        }
        const std::string_view name_sv = sv_from_cadf(info.name);
        if (name_sv.empty()) {
            continue;
        }
        const auto name_w = utf8_to_achar(name_sv);
        const auto font_w = utf8_to_achar(sv_from_cadf(info.font));

        AcDbObjectId rec_id;
        if (tbl->getAt(name_w.c_str(), rec_id) == Acad::eOk && !rec_id.isNull()) {
            AcDbObjectPointer<AcDbTextStyleTableRecord> rec(rec_id, AcDb::kForWrite);
            if (rec.openStatus() == Acad::eOk) {
                if (!font_w.empty()) {
                    rec->setFileName(font_w.c_str());
                }
                rec->setTextSize(info.fixed_height >= 0.0 ? info.fixed_height : 0.0);
                rec->setXScale(info.width_factor > 0.0 ? info.width_factor : 1.0);
                rec->setObliquingAngle(info.oblique_angle);
            }
            tables.text_styles[info.id] = rec_id;
            continue;
        }

        if (!tbl->isWriteEnabled() && tbl->upgradeOpen() != Acad::eOk) {
            err = "failed to upgrade AcDbTextStyleTable for write";
            return false;
        }
        auto* rec = new AcDbTextStyleTableRecord();
        rec->setName(name_w.c_str());
        if (!font_w.empty()) {
            rec->setFileName(font_w.c_str());
        }
        rec->setTextSize(info.fixed_height >= 0.0 ? info.fixed_height : 0.0);
        rec->setXScale(info.width_factor > 0.0 ? info.width_factor : 1.0);
        rec->setObliquingAngle(info.oblique_angle);
        if (tbl->add(rec_id, rec) != Acad::eOk) {
            delete rec;
            continue;
        }
        rec->close();
        tables.text_styles[info.id] = rec_id;
    }
    return true;
}

bool upsert_layers(AcDbDatabase* db, const CadfDoc* doc, ImportTables& tables, std::string& err) {
    AcDbLayerTable* raw_tbl = nullptr;
    if (db->getLayerTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        err = "failed to open AcDbLayerTable";
        return false;
    }
    AcDbObjectPointer<AcDbLayerTable> tbl;
    tbl.acquire(raw_tbl);

    const auto zero_w = utf8_to_achar("0");
    tbl->getAt(zero_w.c_str(), tables.default_layer_id);

    // Keep all layers unlocked and thawed during entity import; `finalize_layer_flags`
    // applies incoming CADF frozen/locked/off flags after all entities are appended.
    auto configure_layer = [&](AcDbLayerTableRecord* rec, const CadfLayerInfo& info) {
        rec->setColor(to_accm_color(info.color));
        auto lt_it = tables.linetypes.find(info.linetype_id);
        if (lt_it != tables.linetypes.end() && !lt_it->second.isNull()) {
            rec->setLinetypeObjectId(lt_it->second);
        }
        rec->setLineWeight(to_acdb_lineweight(info.lineweight));
        rec->setIsLocked(false);
        if (rec->isFrozen()) {
            rec->setIsFrozen(false);
        }
        rec->setIsPlottable((info.flags & CADF_LAYER_FLAG_PLOTTABLE) != 0);
        stamp_layer_id(rec, info.id);
    };

    const std::size_t count = cadf_doc_layer_count(doc);
    for (std::size_t i = 0; i < count; ++i) {
        CadfLayerInfo info{};
        if (cadf_doc_get_layer(doc, i, &info) != CADF_OK) {
            err = last_ffi_err("cadf_doc_get_layer");
            return false;
        }
        const std::string_view name_sv = sv_from_cadf(info.name);
        if (name_sv.empty()) {
            continue;
        }
        const auto name_w = utf8_to_achar(name_sv);

        AcDbObjectId rec_id;
        if (tbl->getAt(name_w.c_str(), rec_id) == Acad::eOk && !rec_id.isNull()) {
            AcDbObjectPointer<AcDbLayerTableRecord> rec(rec_id, AcDb::kForWrite);
            if (rec.openStatus() == Acad::eOk) {
                configure_layer(rec.object(), info);
            }
            tables.layers[info.id] = rec_id;
            continue;
        }

        if (!tbl->isWriteEnabled() && tbl->upgradeOpen() != Acad::eOk) {
            err = "failed to upgrade AcDbLayerTable for write";
            return false;
        }
        auto* rec = new AcDbLayerTableRecord();
        rec->setName(name_w.c_str());
        if (tbl->add(rec_id, rec) != Acad::eOk) {
            delete rec;
            continue;
        }
        configure_layer(rec, info);
        rec->close();
        tables.layers[info.id] = rec_id;
    }
    return true;
}

void finalize_layer_flags(AcDbDatabase* db, const CadfDoc* doc, const ImportTables& tables) {
    if (db == nullptr || doc == nullptr) {
        return;
    }
    const AcDbObjectId current_layer_id = db->clayer();
    const std::size_t count = cadf_doc_layer_count(doc);
    for (std::size_t i = 0; i < count; ++i) {
        CadfLayerInfo info{};
        if (cadf_doc_get_layer(doc, i, &info) != CADF_OK) {
            continue;
        }
        auto it = tables.layers.find(info.id);
        if (it == tables.layers.end() || it->second.isNull()) {
            continue;
        }
        AcDbObjectPointer<AcDbLayerTableRecord> rec(it->second, AcDb::kForWrite);
        if (rec.openStatus() != Acad::eOk) {
            continue;
        }
        rec->setIsOff((info.flags & CADF_LAYER_FLAG_OFF) != 0);
        if (it->second != current_layer_id) {
            rec->setIsFrozen((info.flags & CADF_LAYER_FLAG_FROZEN) != 0);
        }
        rec->setIsLocked((info.flags & CADF_LAYER_FLAG_LOCKED) != 0);
    }
}

AcDbEntity* create_entity_from_batch(const CadfReadBatchView& batch,
                                     std::uint8_t kind,
                                     std::uint32_t idx,
                                     const ImportTables& tables,
                                     CadfCommonProps& out_cp) {
    switch (kind) {
        case CADF_ENTITY_KIND_POINT: {
            out_cp = batch.points.common[idx];
            const auto& p = batch.points.positions[idx];
            return new AcDbPoint(AcGePoint3d(p[0], p[1], p[2]));
        }
        case CADF_ENTITY_KIND_LINE: {
            out_cp = batch.lines.common[idx];
            const auto& s = batch.lines.starts[idx];
            const auto& e = batch.lines.ends[idx];
            return new AcDbLine(AcGePoint3d(s[0], s[1], s[2]), AcGePoint3d(e[0], e[1], e[2]));
        }
        case CADF_ENTITY_KIND_CIRCLE: {
            out_cp = batch.circles.common[idx];
            const auto& c = batch.circles.centers[idx];
            const AcGeVector3d normal =
                read_normal(batch.circles.has_extrusion, batch.circles.extrusions, idx);
            return new AcDbCircle(AcGePoint3d(c[0], c[1], c[2]), normal, batch.circles.radii[idx]);
        }
        case CADF_ENTITY_KIND_ARC: {
            out_cp = batch.arcs.common[idx];
            const auto& c = batch.arcs.centers[idx];
            const AcGeVector3d normal =
                read_normal(batch.arcs.has_extrusion, batch.arcs.extrusions, idx);
            return new AcDbArc(AcGePoint3d(c[0], c[1], c[2]),
                               normal,
                               batch.arcs.radii[idx],
                               batch.arcs.start_angles[idx],
                               batch.arcs.end_angles[idx]);
        }
        case CADF_ENTITY_KIND_ELLIPSE: {
            out_cp = batch.ellipses.common[idx];
            const auto& c = batch.ellipses.centers[idx];
            const auto& m = batch.ellipses.major_axes[idx];
            const AcGeVector3d normal =
                read_normal(batch.ellipses.has_extrusion, batch.ellipses.extrusions, idx);
            AcGeVector3d major(m[0], m[1], m[2]);
            if (major.length() < 1e-12) {
                major = AcGeVector3d::kXAxis;
            }
            // Ensure major axis is orthogonal to unit normal.
            major -= normal * major.dotProduct(normal);
            if (major.length() < 1e-12) {
                major = normal.perpVector();
            }
            double ratio = batch.ellipses.minor_ratios[idx];
            if (ratio <= 0.0 || ratio > 1.0) {
                ratio = std::clamp(ratio, 1e-6, 1.0);
            }
            return new AcDbEllipse(AcGePoint3d(c[0], c[1], c[2]),
                                   normal,
                                   major,
                                   ratio,
                                   batch.ellipses.start_params[idx],
                                   batch.ellipses.end_params[idx]);
        }
        case CADF_ENTITY_KIND_POLYLINE3D: {
            out_cp = batch.polylines3d.common[idx];
            const std::uint32_t v0 = batch.polylines3d.vertex_offsets[idx];
            const std::uint32_t v1 = batch.polylines3d.vertex_offsets[idx + 1];
            AcGePoint3dArray pts;
            pts.setLogicalLength(static_cast<int>(v1 - v0));
            for (std::uint32_t vi = v0; vi < v1; ++vi) {
                const auto& p = batch.polylines3d.vertices[vi];
                pts[static_cast<int>(vi - v0)] = AcGePoint3d(p[0], p[1], p[2]);
            }
            return new AcDb3dPolyline(AcDb::k3dSimplePoly,
                                      pts,
                                      batch.polylines3d.closed[idx] ? Adesk::kTrue : Adesk::kFalse);
        }
        case CADF_ENTITY_KIND_LWPOLYLINE: {
            out_cp = batch.lwpolylines.common[idx];
            const std::uint32_t v0 = batch.lwpolylines.vertex_offsets[idx];
            const std::uint32_t v1 = batch.lwpolylines.vertex_offsets[idx + 1];
            const std::uint32_t nverts = v1 - v0;

            const std::uint32_t b0 =
                (batch.lwpolylines.bulge_offsets != nullptr && batch.lwpolylines.bulges != nullptr)
                    ? batch.lwpolylines.bulge_offsets[idx]
                    : 0;
            const std::uint32_t b1 =
                (batch.lwpolylines.bulge_offsets != nullptr && batch.lwpolylines.bulges != nullptr)
                    ? batch.lwpolylines.bulge_offsets[idx + 1]
                    : 0;
            const std::uint32_t w0 =
                (batch.lwpolylines.width_offsets != nullptr && batch.lwpolylines.widths != nullptr)
                    ? batch.lwpolylines.width_offsets[idx]
                    : 0;
            const std::uint32_t w1 =
                (batch.lwpolylines.width_offsets != nullptr && batch.lwpolylines.widths != nullptr)
                    ? batch.lwpolylines.width_offsets[idx + 1]
                    : 0;

            auto* pl = new AcDbPolyline(static_cast<unsigned int>(nverts));
            pl->setNormal(
                read_normal(batch.lwpolylines.has_extrusion, batch.lwpolylines.extrusions, idx));
            pl->setElevation(batch.lwpolylines.elevations[idx]);

            if (b0 == b1 && w0 == w1) {
                for (std::uint32_t k = 0; k < nverts; ++k) {
                    const auto& pt = batch.lwpolylines.vertices[v0 + k];
                    pl->addVertexAt(k, AcGePoint2d(pt[0], pt[1]), 0.0, 0.0, 0.0);
                }
            } else {
                std::vector<double> bulges(nverts, 0.0);
                std::vector<double> swidths(nverts, 0.0);
                std::vector<double> ewidths(nverts, 0.0);
                for (std::uint32_t bi = b0; bi < b1; ++bi) {
                    const auto& b = batch.lwpolylines.bulges[bi];
                    if (b.vertex_index < nverts) {
                        bulges[b.vertex_index] = b.bulge;
                    }
                }
                for (std::uint32_t wi = w0; wi < w1; ++wi) {
                    const auto& w = batch.lwpolylines.widths[wi];
                    if (w.vertex_index < nverts) {
                        swidths[w.vertex_index] = w.start_width;
                        ewidths[w.vertex_index] = w.end_width;
                    }
                }
                for (std::uint32_t k = 0; k < nverts; ++k) {
                    const auto& pt = batch.lwpolylines.vertices[v0 + k];
                    pl->addVertexAt(k,
                                    AcGePoint2d(pt[0], pt[1]),
                                    bulges[k],
                                    swidths[k],
                                    ewidths[k]);
                }
            }
            pl->setClosed(batch.lwpolylines.closed[idx] ? Adesk::kTrue : Adesk::kFalse);
            return pl;
        }
        case CADF_ENTITY_KIND_SPLINE: {
            out_cp = batch.splines.common[idx];
            const int degree = static_cast<int>(batch.splines.degrees[idx]);
            const Adesk::Boolean closed =
                batch.splines.closed[idx] ? Adesk::kTrue : Adesk::kFalse;

            const std::uint32_t c0 = batch.splines.control_point_offsets[idx];
            const std::uint32_t c1 = batch.splines.control_point_offsets[idx + 1];
            AcGePoint3dArray ctrl_pts;
            ctrl_pts.setLogicalLength(static_cast<int>(c1 - c0));
            for (std::uint32_t ci = c0; ci < c1; ++ci) {
                const auto& p = batch.splines.control_points[ci];
                ctrl_pts[static_cast<int>(ci - c0)] = AcGePoint3d(p[0], p[1], p[2]);
            }

            const std::uint32_t k0 = batch.splines.knot_offsets[idx];
            const std::uint32_t k1 = batch.splines.knot_offsets[idx + 1];
            AcGeDoubleArray knots;
            knots.setLogicalLength(static_cast<int>(k1 - k0));
            for (std::uint32_t ki = k0; ki < k1; ++ki) {
                knots[static_cast<int>(ki - k0)] = batch.splines.knots[ki];
            }

            AcGeDoubleArray weights;
            Adesk::Boolean rational = Adesk::kFalse;
            if (batch.splines.weight_offsets != nullptr && batch.splines.weights != nullptr) {
                const std::uint32_t w0 = batch.splines.weight_offsets[idx];
                const std::uint32_t w1 = batch.splines.weight_offsets[idx + 1];
                if (w1 > w0) {
                    rational = Adesk::kTrue;
                    weights.setLogicalLength(static_cast<int>(w1 - w0));
                    for (std::uint32_t wi = w0; wi < w1; ++wi) {
                        weights[static_cast<int>(wi - w0)] = batch.splines.weights[wi];
                    }
                }
            }

            return new AcDbSpline(degree,
                                  rational,
                                  closed,
                                  Adesk::kFalse,
                                  ctrl_pts,
                                  knots,
                                  weights,
                                  0.0,
                                  0.0);
        }
        case CADF_ENTITY_KIND_HATCH: {
            out_cp = batch.hatches.common[idx];
            auto* hatch = new AcDbHatch();
            // CRITICAL ORDER: normal -> elevation -> associative(false) -> pattern -> loops -> evaluateHatch.
            hatch->setNormal(
                read_normal(batch.hatches.has_extrusion, batch.hatches.extrusions, idx));
            hatch->setElevation(batch.hatches.elevations[idx]);
            hatch->setAssociative(Adesk::kFalse);

            const bool is_solid = batch.hatches.solid[idx];
            const std::string_view pat_sv = sv_from_cadf(batch.hatches.pattern_names[idx]);
            if (is_solid) {
                hatch->setPattern(AcDbHatch::kPreDefined, ACRX_T("SOLID"));
            } else {
                const auto pat_w = utf8_to_achar(pat_sv.empty() ? "ANSI31" : pat_sv);
                if (hatch->setPattern(AcDbHatch::kPreDefined, pat_w.c_str()) != Acad::eOk) {
                    hatch->setPattern(AcDbHatch::kPreDefined, ACRX_T("ANSI31"));
                }
                hatch->setPatternAngle(batch.hatches.angles[idx]);
                const double scale = batch.hatches.scales[idx];
                hatch->setPatternScale(scale > 0.0 ? scale : 1.0);
            }

            const std::uint32_t l0 = batch.hatches.loop_offsets[idx];
            const std::uint32_t l1 = batch.hatches.loop_offsets[idx + 1];
            for (std::uint32_t li = l0; li < l1; ++li) {
                const std::uint32_t v0 = batch.hatches.loop_vertex_offsets[li];
                const std::uint32_t v1 = batch.hatches.loop_vertex_offsets[li + 1];
                const std::uint32_t nverts = v1 - v0;
                if (nverts < 2) {
                    continue;
                }
                AcGePoint2dArray pts;
                AcGeDoubleArray bulges;
                pts.setLogicalLength(static_cast<int>(nverts));
                bulges.setLogicalLength(static_cast<int>(nverts));
                for (std::uint32_t k = 0; k < nverts; ++k) {
                    const auto& pt = batch.hatches.loop_vertices[v0 + k];
                    pts[static_cast<int>(k)] = AcGePoint2d(pt[0], pt[1]);
                    bulges[static_cast<int>(k)] = 0.0;
                }
                if (batch.hatches.loop_bulge_offsets != nullptr &&
                    batch.hatches.loop_bulges != nullptr) {
                    const std::uint32_t b0 = batch.hatches.loop_bulge_offsets[li];
                    const std::uint32_t b1 = batch.hatches.loop_bulge_offsets[li + 1];
                    for (std::uint32_t bi = b0; bi < b1; ++bi) {
                        const auto& b = batch.hatches.loop_bulges[bi];
                        if (b.vertex_index < nverts) {
                            bulges[static_cast<int>(b.vertex_index)] = b.bulge;
                        }
                    }
                }
                // Close polyline loop explicitly if first != last.
                AcGeTol eq_tol;
                eq_tol.setEqualPoint(1e-12);
                if (!pts[0].isEqualTo(pts[pts.length() - 1], eq_tol)) {
                    pts.append(pts[0]);
                    bulges.append(0.0);
                }
                const Adesk::Int32 loop_type =
                    (li == l0)
                        ? (AcDbHatch::kExternal | AcDbHatch::kPolyline)
                        : (AcDbHatch::kDefault | AcDbHatch::kPolyline);
                hatch->appendLoop(loop_type, pts, bulges);
            }
            hatch->evaluateHatch();
            return hatch;
        }
        case CADF_ENTITY_KIND_TEXT: {
            out_cp = batch.texts.common[idx];
            const auto& p = batch.texts.positions[idx];
            const auto txt_w = utf8_to_achar(sv_from_cadf(batch.texts.texts[idx]));
            auto* text = new AcDbText();
            text->setNormal(read_normal(batch.texts.has_extrusion, batch.texts.extrusions, idx));
            text->setPosition(AcGePoint3d(p[0], p[1], p[2]));
            text->setHeight(batch.texts.heights[idx]);
            text->setRotation(batch.texts.rotations[idx]);

            auto st_it = tables.text_styles.find(batch.texts.style_ids[idx]);
            if (st_it != tables.text_styles.end() && !st_it->second.isNull()) {
                text->setTextStyle(st_it->second);
            } else if (!tables.default_text_style_id.isNull()) {
                text->setTextStyle(tables.default_text_style_id);
            }

            text->setTextString(txt_w.c_str());

            const std::uint8_t h_align = batch.texts.h_aligns[idx];
            const std::uint8_t v_align = batch.texts.v_aligns[idx];
            if (h_align <= 5) {
                text->setHorizontalMode(static_cast<AcDb::TextHorzMode>(h_align));
            }
            if (v_align <= 3) {
                text->setVerticalMode(static_cast<AcDb::TextVertMode>(v_align));
            }
            if ((h_align != 0 || v_align != 0) &&
                batch.texts.has_align_point != nullptr &&
                batch.texts.align_points != nullptr &&
                batch.texts.has_align_point[idx]) {
                const auto& ap = batch.texts.align_points[idx];
                text->setAlignmentPoint(AcGePoint3d(ap[0], ap[1], ap[2]));
            }
            return text;
        }
        case CADF_ENTITY_KIND_MTEXT: {
            out_cp = batch.mtexts.common[idx];
            const auto& p = batch.mtexts.positions[idx];
            const auto txt_w = utf8_to_achar(sv_from_cadf(batch.mtexts.texts[idx]));
            auto* mtext = new AcDbMText();
            mtext->setNormal(read_normal(batch.mtexts.has_extrusion, batch.mtexts.extrusions, idx));
            mtext->setLocation(AcGePoint3d(p[0], p[1], p[2]));
            mtext->setTextHeight(batch.mtexts.heights[idx]);
            mtext->setWidth(batch.mtexts.widths[idx]);
            const std::uint8_t att = batch.mtexts.attachments[idx];
            if (att >= 1 && att <= 9) {
                mtext->setAttachment(static_cast<AcDbMText::AttachmentPoint>(att));
            }
            mtext->setRotation(batch.mtexts.rotations[idx]);
            mtext->setContents(txt_w.c_str());

            auto st_it = tables.text_styles.find(batch.mtexts.style_ids[idx]);
            if (st_it != tables.text_styles.end() && !st_it->second.isNull()) {
                mtext->setTextStyle(st_it->second);
            } else if (!tables.default_text_style_id.isNull()) {
                mtext->setTextStyle(tables.default_text_style_id);
            }
            return mtext;
        }
        case CADF_ENTITY_KIND_BLOCK_INSERT: {
            out_cp = batch.block_inserts.common[idx];
            auto blk_it = tables.blocks.find(batch.block_inserts.block_ids[idx]);
            if (blk_it == tables.blocks.end() || blk_it->second.isNull()) {
                return nullptr;
            }
            const auto& p = batch.block_inserts.positions[idx];
            const auto& sc = batch.block_inserts.scales[idx];
            const AcGePoint3d pos(p[0], p[1], p[2]);
            const AcGeVector3d normal = read_normal(
                batch.block_inserts.has_extrusion, batch.block_inserts.extrusions, idx);
            const std::uint16_t rows = batch.block_inserts.rows[idx];
            const std::uint16_t cols = batch.block_inserts.cols[idx];

            // CRITICAL ORDER: setBlockTableRecord -> setNormal FIRST -> setPosition
            // so AcDbBlockReference stores WCS position under the final OCS normal.
            AcDbBlockReference* ref = nullptr;
            if (rows > 1 || cols > 1) {
                auto* mins = new AcDbMInsertBlock();
                mins->setBlockTableRecord(blk_it->second);
                mins->setNormal(normal);
                mins->setPosition(pos);
                mins->setScaleFactors(AcGeScale3d(sc[0], sc[1], sc[2]));
                mins->setRotation(batch.block_inserts.rotations[idx]);
                mins->setColumns(cols);
                mins->setRows(rows);
                mins->setColumnSpacing(batch.block_inserts.col_spacings[idx]);
                mins->setRowSpacing(batch.block_inserts.row_spacings[idx]);
                ref = mins;
            } else {
                auto* bref = new AcDbBlockReference();
                bref->setBlockTableRecord(blk_it->second);
                bref->setNormal(normal);
                bref->setPosition(pos);
                bref->setScaleFactors(AcGeScale3d(sc[0], sc[1], sc[2]));
                bref->setRotation(batch.block_inserts.rotations[idx]);
                ref = bref;
            }
            return ref;
        }
        default:
            return nullptr;
    }
}

bool import_space_entities(const CadfDoc* doc,
                           std::uint32_t space_id,
                           AcDbBlockTableRecord* btr,
                           const ImportTables& tables,
                           bool preserved_existing_entities,
                           std::string& err) {
    CadfSpaceReaderGuard reader_guard;
    if (cadf_doc_read_space_begin(doc, space_id, 16384, &reader_guard.reader) != CADF_OK) {
        err = last_ffi_err("cadf_doc_read_space_begin");
        return false;
    }

    AcDbObjectIdArray ordered_ids;

    while (true) {
        CadfBatchGuard batch_guard;
        if (cadf_space_reader_next_batch(reader_guard.reader, &batch_guard.batch) != CADF_OK) {
            err = last_ffi_err("cadf_space_reader_next_batch");
            return false;
        }
        if (batch_guard.batch == nullptr) {
            break;
        }
        const CadfReadBatchView& batch = *batch_guard.batch;
        for (std::size_t i = 0; i < batch.total_count; ++i) {
            CadfCommonProps cp{};
            AcDbEntity* ent = create_entity_from_batch(
                batch, batch.order_kinds[i], batch.order_indices[i], tables, cp);
            if (ent == nullptr) {
                continue;
            }
            apply_common_props(ent, cp, tables);
            AcDbObjectId ent_id;
            if (btr->appendAcDbEntity(ent_id, ent) != Acad::eOk) {
                delete ent;
                continue;
            }
            if (cp.entity_id != 0) {
                stamp_entity_id(ent, cp.entity_id);
            }
            ent->close();
            if (preserved_existing_entities) {
                ordered_ids.append(ent_id);
            }
        }
    }

    if (preserved_existing_entities && ordered_ids.length() > 1) {
        AcDbSortentsTable* raw_sort = nullptr;
        if (btr->getSortentsTable(raw_sort, AcDb::kForWrite, true) == Acad::eOk &&
            raw_sort != nullptr) {
            AcDbObjectPointer<AcDbSortentsTable> sort_tbl;
            sort_tbl.acquire(raw_sort);
            sort_tbl->setRelativeDrawOrder(ordered_ids);
        }
    }
    return true;
}

bool import_blocks_topo(AcDbDatabase* db,
                        const CadfDoc* doc,
                        ImportTables& tables,
                        std::string& err) {
    const std::size_t blk_count = cadf_doc_block_def_count(doc);
    if (blk_count == 0) {
        return true;
    }

    std::unordered_map<std::uint32_t, CadfBlockDefInfo> blk_by_id;
    blk_by_id.reserve(blk_count);
    for (std::size_t i = 0; i < blk_count; ++i) {
        CadfBlockDefInfo info{};
        if (cadf_doc_get_block_def(doc, i, &info) != CADF_OK) {
            err = last_ffi_err("cadf_doc_get_block_def");
            return false;
        }
        blk_by_id[info.id] = info;
    }

    std::size_t topo_count = 0;
    if (cadf_doc_block_topo_order(doc, nullptr, 0, &topo_count) != CADF_OK) {
        err = last_ffi_err("cadf_doc_block_topo_order(count)");
        return false;
    }
    std::vector<std::uint32_t> topo_ids(topo_count);
    if (topo_count > 0) {
        if (cadf_doc_block_topo_order(doc, topo_ids.data(), topo_ids.size(), &topo_count) !=
            CADF_OK) {
            err = last_ffi_err("cadf_doc_block_topo_order");
            return false;
        }
    }

    for (std::uint32_t blk_id : topo_ids) {
        auto it = blk_by_id.find(blk_id);
        if (it == blk_by_id.end()) {
            continue;
        }
        const CadfBlockDefInfo& info = it->second;
        const std::string_view name_sv = sv_from_cadf(info.name);
        if (name_sv.empty()) {
            continue;
        }
        const auto name_w = utf8_to_achar(name_sv);

        AcDbObjectId btr_id;
        {
            AcDbBlockTable* raw_bt = nullptr;
            if (db->getBlockTable(raw_bt, AcDb::kForRead) != Acad::eOk || raw_bt == nullptr) {
                err = "failed to open AcDbBlockTable";
                return false;
            }
            AcDbObjectPointer<AcDbBlockTable> bt;
            bt.acquire(raw_bt);

            if (bt->getAt(name_w.c_str(), btr_id) != Acad::eOk || btr_id.isNull()) {
                if (!bt->isWriteEnabled() && bt->upgradeOpen() != Acad::eOk) {
                    err = "failed to upgrade AcDbBlockTable for write";
                    return false;
                }
                auto* btr = new AcDbBlockTableRecord();
                btr->setName(name_w.c_str());
                btr->setOrigin(
                    AcGePoint3d(info.base_point[0], info.base_point[1], info.base_point[2]));
                if (bt->add(btr_id, btr) != Acad::eOk) {
                    delete btr;
                    err = "failed to add block definition: " + std::string(name_sv);
                    return false;
                }
                btr->close();
            }
        }

        tables.blocks[info.id] = btr_id;

        AcDbObjectPointer<AcDbBlockTableRecord> btr(btr_id, AcDb::kForWrite);
        if (btr.openStatus() != Acad::eOk) {
            err = "failed to open block record for write: " + std::string(name_sv);
            return false;
        }
        const bool preserved = clear_btr_entities(btr.object(), false);
        btr->setOrigin(AcGePoint3d(info.base_point[0], info.base_point[1], info.base_point[2]));
        stamp_space_id(btr.object(), info.space_id);

        if (!import_space_entities(doc, info.space_id, btr.object(), tables, preserved, err)) {
            return false;
        }
    }
    return true;
}

bool import_layouts(AcDbDatabase* db,
                    const CadfDoc* doc,
                    const ImportTables& tables,
                    std::string& err) {
    AcDbObjectId ms_btr_id;
    {
        AcDbBlockTable* raw_bt = nullptr;
        if (db->getBlockTable(raw_bt, AcDb::kForRead) != Acad::eOk || raw_bt == nullptr) {
            err = "failed to open AcDbBlockTable";
            return false;
        }
        AcDbObjectPointer<AcDbBlockTable> bt;
        bt.acquire(raw_bt);
        if (bt->getAt(ACDB_MODEL_SPACE, ms_btr_id) != Acad::eOk || ms_btr_id.isNull()) {
            err = "failed to locate ACDB_MODEL_SPACE";
            return false;
        }
    }

    // Clear existing ModelSpace first.
    bool ms_preserved = false;
    {
        AcDbObjectPointer<AcDbBlockTableRecord> ms_btr(ms_btr_id, AcDb::kForWrite);
        if (ms_btr.openStatus() != Acad::eOk) {
            err = "failed to open ModelSpace for write";
            return false;
        }
        ms_preserved = clear_btr_entities(ms_btr.object(), false);
    }

    AcDbLayoutManager* layout_mgr =
        acdbHostApplicationServices() != nullptr ? acdbHostApplicationServices()->layoutManager()
                                                 : nullptr;

    const std::size_t layout_count = cadf_doc_layout_count(doc);
    bool imported_model = false;
    std::vector<std::string> incoming_paper_layouts;

    for (std::size_t i = 0; i < layout_count; ++i) {
        CadfLayoutInfo info{};
        if (cadf_doc_get_layout(doc, i, &info) != CADF_OK) {
            err = last_ffi_err("cadf_doc_get_layout");
            return false;
        }

        if (info.kind == CADF_SPACE_KIND_MODEL) {
            AcDbObjectPointer<AcDbBlockTableRecord> ms_btr(ms_btr_id, AcDb::kForWrite);
            if (ms_btr.openStatus() != Acad::eOk) {
                err = "failed to open ModelSpace for import";
                return false;
            }
            stamp_space_id(ms_btr.object(), info.space_id);
            if (!import_space_entities(
                    doc, info.space_id, ms_btr.object(), tables, ms_preserved, err)) {
                return false;
            }
            imported_model = true;
        } else if (info.kind == CADF_SPACE_KIND_PAPER && layout_mgr != nullptr) {
            const std::string_view name_sv = sv_from_cadf(info.name);
            if (name_sv.empty()) {
                continue;
            }
            incoming_paper_layouts.emplace_back(name_sv);
            const auto name_w = utf8_to_achar(name_sv);
            AcDbObjectId layout_id = layout_mgr->findLayoutNamed(name_w.c_str(), db);
            AcDbObjectId ps_btr_id;
            if (layout_id.isNull()) {
                if (layout_mgr->createLayout(name_w.c_str(), layout_id, ps_btr_id, db) !=
                    Acad::eOk) {
                    continue;
                }
            } else {
                AcDbObjectPointer<AcDbLayout> layout(layout_id, AcDb::kForRead);
                if (layout.openStatus() == Acad::eOk) {
                    ps_btr_id = layout->getBlockTableRecordId();
                }
            }
            if (ps_btr_id.isNull()) {
                continue;
            }
            AcDbObjectPointer<AcDbBlockTableRecord> ps_btr(ps_btr_id, AcDb::kForWrite);
            if (ps_btr.openStatus() != Acad::eOk) {
                continue;
            }
            const bool ps_preserved = clear_btr_entities(ps_btr.object(), true);
            stamp_space_id(ps_btr.object(), info.space_id);
            if (!import_space_entities(
                    doc, info.space_id, ps_btr.object(), tables, ps_preserved, err)) {
                return false;
            }
        }
    }

    // Delete stale PaperSpace layouts not present in the incoming CADF doc.
    // Incoming PaperSpace layouts were created above so AutoCAD always retains >= 1 PaperSpace
    // layout when the incoming doc has one.
    if (layout_mgr != nullptr) {
        auto is_incoming_paper = [&](std::string_view name) {
            for (const auto& inc : incoming_paper_layouts) {
                if (iequals_ascii(inc, name)) {
                    return true;
                }
            }
            return false;
        };

        std::vector<std::string> stale_layouts;
        AcDbObjectId layout_dict_id = db->layoutDictionaryId();
        if (!layout_dict_id.isNull()) {
            AcDbObjectPointer<AcDbDictionary> dict(layout_dict_id, AcDb::kForRead);
            if (dict.openStatus() == Acad::eOk) {
                AcDbDictionaryIterator* raw_it = dict->newIterator();
                if (raw_it != nullptr) {
                    for (; !raw_it->done(); raw_it->next()) {
                        AcDbObjectPointer<AcDbLayout> layout(raw_it->objectId(), AcDb::kForRead);
                        if (layout.openStatus() != Acad::eOk || layout->modelType()) {
                            continue;
                        }
                        const ACHAR* lname_w = nullptr;
                        if (layout->getLayoutName(lname_w) == Acad::eOk && lname_w != nullptr) {
                            const std::string lname = achar_to_utf8(lname_w);
                            if (!lname.empty() && !is_incoming_paper(lname)) {
                                stale_layouts.push_back(lname);
                            }
                        }
                    }
                    delete raw_it;
                }
            }
        }

        if (!stale_layouts.empty()) {
            layout_mgr->setCurrentLayout(ACRX_T("Model"), db);
            for (const std::string& lname : stale_layouts) {
                const auto name_w = utf8_to_achar(lname);
                layout_mgr->deleteLayout(name_w.c_str(), db);
            }
        }
    }

    // Fallback: if the document had no explicit Layout entry for ModelSpace, still import space 0.
    if (!imported_model) {
        AcDbObjectPointer<AcDbBlockTableRecord> ms_btr(ms_btr_id, AcDb::kForWrite);
        if (ms_btr.openStatus() == Acad::eOk) {
            stamp_space_id(ms_btr.object(), 0);
            if (!import_space_entities(doc, 0, ms_btr.object(), tables, ms_preserved, err)) {
                return false;
            }
        }
    }

    return true;
}

}  // namespace

bool cadf_import_into_db(AcDbDatabase* db, const char* path_utf8, std::string& err) {
    err.clear();
    if (db == nullptr) {
        err = "null AcDbDatabase";
        return false;
    }
    if (path_utf8 == nullptr || path_utf8[0] == '\0') {
        err = "empty input path";
        return false;
    }

    CadfDocGuard doc_guard;
    if (cadf_doc_open_path(path_utf8, nullptr, &doc_guard.doc) != CADF_OK) {
        err = last_ffi_err("cadf_doc_open_path");
        return false;
    }

    ScopedUndoDisable undo_guard(db);

    if (ensure_cadf_regapp(db) != Acad::eOk) {
        err = "failed to register RegApp CADF";
        return false;
    }

    // Clear existing CADF_SIDECAR before importing.
    clear_sidecar_xrecord(db);

    // Unlock and thaw all layers before clearing entities so locked/frozen layers never block
    // erasing stale entities or appending incoming ones.
    unlock_and_thaw_all_layers(db);
    clear_all_database_entities(db);
    erase_stale_blocks(db, doc_guard.doc);

    // Set $INSUNITS via explicit FFI lookup table.
    std::uint16_t cadf_units = 0;
    if (cadf_doc_get_units(doc_guard.doc, &cadf_units) == CADF_OK) {
        const std::uint16_t insunits = cadf_units_to_insunits(cadf_units);
        db->setInsunits(static_cast<AcDb::UnitsValue>(insunits));
    }

    ImportTables tables;
    if (!upsert_linetypes(db, doc_guard.doc, tables, err)) {
        return false;
    }
    if (!upsert_text_styles(db, doc_guard.doc, tables, err)) {
        return false;
    }
    if (!upsert_layers(db, doc_guard.doc, tables, err)) {
        return false;
    }
    if (!import_blocks_topo(db, doc_guard.doc, tables, err)) {
        return false;
    }
    if (!import_layouts(db, doc_guard.doc, tables, err)) {
        return false;
    }

    // Re-apply incoming CADF layer off/frozen/locked flags now that all entities are imported.
    finalize_layer_flags(db, doc_guard.doc, tables);

    // Export CSDC sidecar and persist to ACAD_NOD -> CADF_SIDECAR.
    CadfByteBufferGuard sidecar_buf;
    if (cadf_doc_export_sidecar_bytes(doc_guard.doc, &sidecar_buf.buf) != CADF_OK) {
        err = last_ffi_err("cadf_doc_export_sidecar_bytes");
        return false;
    }
    const std::uint8_t* sdata = cadf_byte_buffer_data(sidecar_buf.buf);
    const std::size_t slen = cadf_byte_buffer_len(sidecar_buf.buf);
    if (slen > 0 && sdata != nullptr) {
        if (write_sidecar_xrecord(db, sdata, slen, err) != Acad::eOk) {
            return false;
        }
    }

    return true;
}

}  // namespace cadf_arx
