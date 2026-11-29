// SPDX-License-Identifier: MIT OR Apache-2.0
// AcDbDatabase -> CADF exporter for AutoCAD ObjectARX and BricsCAD BRX.

#include "exporter.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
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

struct ObjectIdHash {
    std::size_t operator()(const AcDbObjectId& id) const noexcept {
        return std::hash<std::uintptr_t>{}(static_cast<std::uintptr_t>(id.asOldId()));
    }
};

CadfStrView cadf_sv(const std::string& s) {
    return CadfStrView{
        s.empty() ? nullptr : reinterpret_cast<const std::uint8_t*>(s.data()),
        s.size(),
    };
}

std::string last_ffi_err(const char* ctx) {
    const char* msg = cadf_last_error_message();
    if (msg != nullptr && msg[0] != '\0') {
        return std::string(ctx) + ": " + msg;
    }
    return std::string(ctx);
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

std::uint64_t handle_to_u64(const AcDbHandle& h) {
    return (static_cast<std::uint64_t>(h.high()) << 32) | static_cast<std::uint64_t>(h.low());
}

CadfColor from_accm_color(const AcCmColor& c) {
    CadfColor out{};
    if (c.isByLayer()) {
        out.tag = CADF_COLOR_BY_LAYER;
    } else if (c.isByBlock()) {
        out.tag = CADF_COLOR_BY_BLOCK;
    } else if (c.isByColor()) {
        out.tag = CADF_COLOR_TRUE_COLOR;
        out.r = c.red();
        out.g = c.green();
        out.b = c.blue();
    } else {
        out.tag = CADF_COLOR_INDEX;
        out.r = static_cast<std::uint8_t>(c.colorIndex() & 0xFF);
    }
    return out;
}

bool normalize_extrusion(const AcGeVector3d& normal, std::array<double, 3>& out_norm) {
    const double len = normal.length();
    if (len <= 1e-12) {
        out_norm = {0.0, 0.0, 1.0};
        return false;
    }
    const double nx = normal.x / len;
    const double ny = normal.y / len;
    const double nz = normal.z / len;
    if (std::fabs(nx) <= 1e-12 && std::fabs(ny) <= 1e-12 && std::fabs(nz - 1.0) <= 1e-12) {
        out_norm = {0.0, 0.0, 1.0};
        return false;
    }
    out_norm = {nx, ny, nz};
    return true;
}

struct ExportTables {
    std::unordered_map<AcDbObjectId, std::uint32_t, ObjectIdHash> linetypes;
    std::unordered_map<AcDbObjectId, std::uint32_t, ObjectIdHash> text_styles;
    std::unordered_map<AcDbObjectId, std::uint32_t, ObjectIdHash> layers;
    std::unordered_map<AcDbObjectId, std::uint32_t, ObjectIdHash> blocks;
    std::unordered_set<std::uint32_t> used_space_ids;
    std::unordered_set<std::uint64_t> used_entity_ids;
    std::uint32_t next_space_id = 1;
    std::uint64_t next_fallback_eid = 0x100000000ULL;
    AcDbObjectId bylayer_lt_id;
    AcDbObjectId byblock_lt_id;
    std::uint32_t default_lt_id = 0;
    std::uint32_t default_style_id = 0;
    std::uint32_t default_layer_id = 0;

    std::uint32_t alloc_space_id(std::optional<std::uint32_t> preferred) {
        if (preferred.has_value() && used_space_ids.insert(*preferred).second) {
            if (*preferred >= next_space_id) {
                next_space_id = *preferred + 1;
            }
            return *preferred;
        }
        while (!used_space_ids.insert(next_space_id).second) {
            ++next_space_id;
        }
        return next_space_id++;
    }

    std::uint64_t alloc_entity_id(const AcDbEntity* ent) {
        if (auto eid = read_entity_id(ent); eid.has_value() && *eid != 0) {
            if (used_entity_ids.insert(*eid).second) {
                return *eid;
            }
        }
        AcDbHandle h;
        ent->getAcDbHandle(h);
        const std::uint64_t hval = handle_to_u64(h);
        if (hval != 0 && used_entity_ids.insert(hval).second) {
            return hval;
        }
        while (!used_entity_ids.insert(next_fallback_eid).second) {
            ++next_fallback_eid;
        }
        return next_fallback_eid++;
    }
};

struct SpaceExportJob {
    std::uint32_t space_id = 0;
    AcDbObjectId btr_id;
    bool skip_viewports = false;
};

bool export_linetypes(AcDbDatabase* db, CadfDoc* doc, ExportTables& tables, std::string& err) {
    AcDbLinetypeTable* raw_tbl = nullptr;
    if (db->getLinetypeTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        err = "failed to open AcDbLinetypeTable";
        return false;
    }
    AcDbObjectPointer<AcDbLinetypeTable> tbl;
    tbl.acquire(raw_tbl);

    AcDbLinetypeTableIterator* raw_it = nullptr;
    if (tbl->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        err = "failed to iterate AcDbLinetypeTable";
        return false;
    }

    std::uint32_t next_id = 1;
    bool have_default = false;
    for (; !raw_it->done(); raw_it->step()) {
        AcDbLinetypeTableRecord* raw_rec = nullptr;
        if (raw_it->getRecord(raw_rec, AcDb::kForRead) != Acad::eOk || raw_rec == nullptr) {
            continue;
        }
        AcDbObjectPointer<AcDbLinetypeTableRecord> rec;
        rec.acquire(raw_rec);

        const ACHAR* name_w = nullptr;
        if (rec->getName(name_w) != Acad::eOk || name_w == nullptr) {
            continue;
        }
        const std::string name = achar_to_utf8(name_w);
        if (iequals_ascii(name, "ByLayer")) {
            tables.bylayer_lt_id = rec->objectId();
            continue;
        }
        if (iequals_ascii(name, "ByBlock")) {
            tables.byblock_lt_id = rec->objectId();
            continue;
        }

        const ACHAR* desc_w = nullptr;
        std::string desc;
        if (rec->comments(desc_w) == Acad::eOk && desc_w != nullptr) {
            desc = achar_to_utf8(desc_w);
        }

        const int num_dashes = rec->numDashes();
        std::vector<double> dashes;
        if (num_dashes > 0) {
            dashes.reserve(static_cast<std::size_t>(num_dashes));
            for (int d = 0; d < num_dashes; ++d) {
                dashes.push_back(rec->dashLengthAt(d));
            }
        }

        const std::uint32_t id = iequals_ascii(name, "Continuous") ? 0u : next_id++;
        CadfLinetypeInfo info{};
        info.id = id;
        info.name = cadf_sv(name);
        info.description = cadf_sv(desc);
        info.dashes_ptr = dashes.empty() ? nullptr : dashes.data();
        info.dashes_len = dashes.size();

        if (cadf_doc_upsert_linetype(doc, &info) != CADF_OK) {
            delete raw_it;
            err = last_ffi_err("cadf_doc_upsert_linetype");
            return false;
        }
        tables.linetypes[rec->objectId()] = id;
        if (!have_default || id == 0) {
            tables.default_lt_id = id;
            have_default = true;
        }
    }
    delete raw_it;
    return true;
}

bool export_text_styles(AcDbDatabase* db, CadfDoc* doc, ExportTables& tables, std::string& err) {
    AcDbTextStyleTable* raw_tbl = nullptr;
    if (db->getTextStyleTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        err = "failed to open AcDbTextStyleTable";
        return false;
    }
    AcDbObjectPointer<AcDbTextStyleTable> tbl;
    tbl.acquire(raw_tbl);

    AcDbTextStyleTableIterator* raw_it = nullptr;
    if (tbl->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        err = "failed to iterate AcDbTextStyleTable";
        return false;
    }

    std::uint32_t next_id = 1;
    bool have_default = false;
    for (; !raw_it->done(); raw_it->step()) {
        AcDbTextStyleTableRecord* raw_rec = nullptr;
        if (raw_it->getRecord(raw_rec, AcDb::kForRead) != Acad::eOk || raw_rec == nullptr) {
            continue;
        }
        AcDbObjectPointer<AcDbTextStyleTableRecord> rec;
        rec.acquire(raw_rec);

        const ACHAR* name_w = nullptr;
        if (rec->getName(name_w) != Acad::eOk || name_w == nullptr) {
            continue;
        }
        const std::string name = achar_to_utf8(name_w);
        if (name.empty()) {
            continue;
        }

        const ACHAR* font_w = nullptr;
        std::string font;
        if (rec->fileName(font_w) == Acad::eOk && font_w != nullptr) {
            font = achar_to_utf8(font_w);
        }

        const std::uint32_t id = iequals_ascii(name, "Standard") ? 0u : next_id++;
        const double fixed_h = rec->textSize();
        const double xscale = rec->xScale();

        CadfTextStyleInfo info{};
        info.id = id;
        info.name = cadf_sv(name);
        info.font = cadf_sv(font);
        info.fixed_height = fixed_h >= 0.0 ? fixed_h : 0.0;
        info.width_factor = xscale > 0.0 ? xscale : 1.0;
        info.oblique_angle = rec->obliquingAngle();

        if (cadf_doc_upsert_text_style(doc, &info) != CADF_OK) {
            delete raw_it;
            err = last_ffi_err("cadf_doc_upsert_text_style");
            return false;
        }
        tables.text_styles[rec->objectId()] = id;
        if (!have_default || id == 0) {
            tables.default_style_id = id;
            have_default = true;
        }
    }
    delete raw_it;
    return true;
}

bool export_layers(AcDbDatabase* db, CadfDoc* doc, ExportTables& tables, std::string& err) {
    AcDbLayerTable* raw_tbl = nullptr;
    if (db->getLayerTable(raw_tbl, AcDb::kForRead) != Acad::eOk || raw_tbl == nullptr) {
        err = "failed to open AcDbLayerTable";
        return false;
    }
    AcDbObjectPointer<AcDbLayerTable> tbl;
    tbl.acquire(raw_tbl);

    AcDbLayerTableIterator* raw_it = nullptr;
    if (tbl->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        err = "failed to iterate AcDbLayerTable";
        return false;
    }

    struct RawLayer {
        AcDbObjectId oid;
        std::string name;
        CadfColor color;
        std::uint32_t linetype_id;
        std::int16_t lineweight;
        std::uint16_t flags;
        std::optional<std::uint32_t> preferred_id;
    };
    std::vector<RawLayer> raw_layers;

    for (; !raw_it->done(); raw_it->step()) {
        AcDbLayerTableRecord* raw_rec = nullptr;
        if (raw_it->getRecord(raw_rec, AcDb::kForRead) != Acad::eOk || raw_rec == nullptr) {
            continue;
        }
        AcDbObjectPointer<AcDbLayerTableRecord> rec;
        rec.acquire(raw_rec);

        const ACHAR* name_w = nullptr;
        if (rec->getName(name_w) != Acad::eOk || name_w == nullptr) {
            continue;
        }
        RawLayer rl;
        rl.oid = rec->objectId();
        rl.name = achar_to_utf8(name_w);
        rl.color = from_accm_color(rec->color());

        auto lt_it = tables.linetypes.find(rec->linetypeObjectId());
        rl.linetype_id =
            (lt_it != tables.linetypes.end()) ? lt_it->second : tables.default_lt_id;
        rl.lineweight = static_cast<std::int16_t>(rec->lineWeight());
        rl.flags = 0;
        if (rec->isOff()) rl.flags |= CADF_LAYER_FLAG_OFF;
        if (rec->isFrozen()) rl.flags |= CADF_LAYER_FLAG_FROZEN;
        if (rec->isLocked()) rl.flags |= CADF_LAYER_FLAG_LOCKED;
        if (rec->isPlottable()) rl.flags |= CADF_LAYER_FLAG_PLOTTABLE;
        rl.preferred_id = read_layer_id(rec.object());
        if (!rl.preferred_id.has_value() && rl.name == "0") {
            rl.preferred_id = 0u;
        }
        raw_layers.push_back(std::move(rl));
    }
    delete raw_it;

    std::unordered_set<std::uint32_t> used_layer_ids;
    std::uint32_t next_id = 1;
    // First pass: claim preferred IDs.
    for (const auto& rl : raw_layers) {
        if (rl.preferred_id.has_value()) {
            used_layer_ids.insert(*rl.preferred_id);
        }
    }

    std::unordered_set<std::uint32_t> assigned_ids;
    bool have_default = false;
    for (const auto& rl : raw_layers) {
        std::uint32_t id = 0;
        if (rl.preferred_id.has_value() && assigned_ids.insert(*rl.preferred_id).second) {
            id = *rl.preferred_id;
        } else {
            while (used_layer_ids.count(next_id) > 0 || !assigned_ids.insert(next_id).second) {
                ++next_id;
            }
            id = next_id++;
        }

        CadfLayerInfo info{};
        info.id = id;
        info.name = cadf_sv(rl.name);
        info.color = rl.color;
        info.linetype_id = rl.linetype_id;
        info.lineweight = rl.lineweight;
        info.flags = rl.flags;

        if (cadf_doc_upsert_layer(doc, &info) != CADF_OK) {
            err = last_ffi_err("cadf_doc_upsert_layer");
            return false;
        }
        tables.layers[rl.oid] = id;
        if (!have_default || rl.name == "0") {
            tables.default_layer_id = id;
            have_default = true;
        }
    }
    return true;
}

bool export_layouts_and_blocks(AcDbDatabase* db,
                               CadfDoc* doc,
                               ExportTables& tables,
                               std::vector<SpaceExportJob>& jobs,
                               std::string& err) {
    // 1. Export layouts from layout dictionary.
    AcDbObjectId layout_dict_id = db->layoutDictionaryId();
    if (!layout_dict_id.isNull()) {
        AcDbObjectPointer<AcDbDictionary> dict(layout_dict_id, AcDb::kForRead);
        if (dict.openStatus() == Acad::eOk) {
            AcDbDictionaryIterator* raw_it = dict->newIterator();
            if (raw_it != nullptr) {
                for (; !raw_it->done(); raw_it->next()) {
                    AcDbObjectId lid = raw_it->objectId();
                    AcDbObjectPointer<AcDbLayout> layout(lid, AcDb::kForRead);
                    if (layout.openStatus() != Acad::eOk) {
                        continue;
                    }
                    const ACHAR* lname_w = nullptr;
                    if (layout->getLayoutName(lname_w) != Acad::eOk || lname_w == nullptr) {
                        continue;
                    }
                    const std::string lname = achar_to_utf8(lname_w);
                    const AcDbObjectId btr_id = layout->getBlockTableRecordId();
                    if (btr_id.isNull()) {
                        continue;
                    }
                    const bool is_model = layout->modelType();

                    std::optional<std::uint32_t> pref_sid;
                    {
                        AcDbObjectPointer<AcDbBlockTableRecord> btr(btr_id, AcDb::kForRead);
                        if (btr.openStatus() == Acad::eOk) {
                            pref_sid = read_space_id(btr.object());
                        }
                    }
                    if (!pref_sid.has_value() && is_model) {
                        pref_sid = 0u;
                    }
                    const std::uint32_t sid = tables.alloc_space_id(pref_sid);

                    CadfLayoutInfo info{};
                    info.space_id = sid;
                    info.name = cadf_sv(lname);
                    info.kind = is_model ? CADF_SPACE_KIND_MODEL : CADF_SPACE_KIND_PAPER;
                    info.extents = CadfAabb3{{0.0, 0.0, 0.0}, {0.0, 0.0, 0.0}};
                    info.active = is_model;

                    if (cadf_doc_upsert_layout(doc, &info) != CADF_OK) {
                        delete raw_it;
                        err = last_ffi_err("cadf_doc_upsert_layout");
                        return false;
                    }
                    jobs.push_back(SpaceExportJob{sid, btr_id, !is_model});
                }
                delete raw_it;
            }
        }
    }

    // 2. Export user block definitions from AcDbBlockTable.
    AcDbBlockTable* raw_bt = nullptr;
    if (db->getBlockTable(raw_bt, AcDb::kForRead) != Acad::eOk || raw_bt == nullptr) {
        err = "failed to open AcDbBlockTable";
        return false;
    }
    AcDbObjectPointer<AcDbBlockTable> bt;
    bt.acquire(raw_bt);

    AcDbBlockTableIterator* raw_it = nullptr;
    if (bt->newIterator(raw_it) != Acad::eOk || raw_it == nullptr) {
        err = "failed to iterate AcDbBlockTable";
        return false;
    }

    std::uint32_t next_block_id = 1;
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
        const ACHAR* bname_w = nullptr;
        if (btr->getName(bname_w) != Acad::eOk || bname_w == nullptr) {
            continue;
        }
        const std::string bname = achar_to_utf8(bname_w);
        if (bname.empty() || bname[0] == '*') {
            continue;
        }

        const std::uint32_t bid = next_block_id++;
        const std::uint32_t sid = tables.alloc_space_id(read_space_id(btr.object()));
        const AcGePoint3d orig = btr->origin();

        CadfBlockDefInfo info{};
        info.id = bid;
        info.name = cadf_sv(bname);
        info.base_point[0] = orig.x;
        info.base_point[1] = orig.y;
        info.base_point[2] = orig.z;
        info.local_aabb = CadfAabb3{{0.0, 0.0, 0.0}, {0.0, 0.0, 0.0}};
        info.space_id = sid;

        if (cadf_doc_upsert_block_def(doc, &info) != CADF_OK) {
            delete raw_it;
            err = last_ffi_err("cadf_doc_upsert_block_def");
            return false;
        }
        tables.blocks[btr->objectId()] = bid;
        jobs.push_back(SpaceExportJob{sid, btr->objectId(), false});
    }
    delete raw_it;
    return true;
}

CadfCommonProps extract_common_props(const AcDbEntity* ent,
                                     std::uint64_t entity_id,
                                     std::uint32_t draw_order,
                                     const ExportTables& tables) {
    CadfCommonProps cp{};
    cp.entity_id = entity_id;
    cp.draw_order = draw_order;

    auto layer_it = tables.layers.find(ent->layerId());
    cp.layer_id = (layer_it != tables.layers.end()) ? layer_it->second : tables.default_layer_id;

    cp.flags = 0;
    if (ent->visibility() == AcDb::kVisible) {
        cp.flags |= CADF_ENTITY_FLAG_VISIBLE;
    }

    const AcCmColor col = ent->color();
    if (col.isByLayer()) {
        cp.flags |= CADF_ENTITY_FLAG_BY_LAYER;
        cp.has_color = false;
    } else if (col.isByBlock()) {
        cp.flags |= CADF_ENTITY_FLAG_BY_BLOCK;
        cp.has_color = true;
        cp.color.tag = CADF_COLOR_BY_BLOCK;
    } else {
        cp.has_color = true;
        cp.color = from_accm_color(col);
    }

    const AcDbObjectId lt_oid = ent->linetypeId();
    if (!lt_oid.isNull() && lt_oid != tables.bylayer_lt_id && lt_oid != tables.byblock_lt_id) {
        auto lt_it = tables.linetypes.find(lt_oid);
        if (lt_it != tables.linetypes.end()) {
            cp.has_linetype_id = true;
            cp.linetype_id = lt_it->second;
        }
    }

    const AcDb::LineWeight lw = ent->lineWeight();
    if (lw != AcDb::kLnWtByLayer) {
        cp.has_lineweight = true;
        cp.lineweight = static_cast<std::int16_t>(lw);
    }

    // CADF v0.1 convention: BY_LAYER indicates any property inherits from layer
    // (unless BY_BLOCK is active on color).
    if (!col.isByBlock() && (col.isByLayer() || !cp.has_linetype_id || !cp.has_lineweight)) {
        cp.flags |= CADF_ENTITY_FLAG_BY_LAYER;
    }

    const double ltscale = ent->linetypeScale();
    if (ltscale > 0.0 && std::fabs(ltscale - 1.0) > 1e-12) {
        cp.has_ltscale = true;
        cp.ltscale = ltscale;
    }

    const AcCmTransparency tr = ent->transparency();
    if (tr.isByAlpha()) {
        cp.has_transparency = true;
        cp.transparency = tr.alpha();
    }

    return cp;
}

std::vector<AcDbObjectId> collect_ordered_entities(AcDbBlockTableRecord* btr) {
    std::vector<AcDbObjectId> result;
    std::unordered_set<AcDbObjectId, ObjectIdHash> seen;

    AcDbSortentsTable* raw_sort = nullptr;
    if (btr->getSortentsTable(raw_sort, AcDb::kForRead, false) == Acad::eOk &&
        raw_sort != nullptr) {
        AcDbObjectPointer<AcDbSortentsTable> sort_tbl;
        sort_tbl.acquire(raw_sort);
        AcDbObjectIdArray sorted_ids;
        if (sort_tbl->getFullDrawOrder(sorted_ids) == Acad::eOk) {
            const std::size_t n = static_cast<std::size_t>(sorted_ids.length());
            result.reserve(n);
            seen.reserve(n);
            for (int i = 0; i < sorted_ids.length(); ++i) {
                const AcDbObjectId& id = sorted_ids[i];
                if (!id.isNull() && seen.insert(id).second) {
                    result.push_back(id);
                }
            }
        }
    }

    AcDbBlockTableRecordIterator* raw_it = nullptr;
    if (btr->newIterator(raw_it) == Acad::eOk && raw_it != nullptr) {
        for (; !raw_it->done(); raw_it->step()) {
            AcDbObjectId id;
            if (raw_it->getEntityId(id) == Acad::eOk && !id.isNull() && seen.insert(id).second) {
                result.push_back(id);
            }
        }
        delete raw_it;
    }
    return result;
}

bool export_space_entities(CadfDoc* doc,
                           const SpaceExportJob& job,
                           ExportTables& tables,
                           std::string& err) {
    AcDbObjectPointer<AcDbBlockTableRecord> btr(job.btr_id, AcDb::kForRead);
    if (btr.openStatus() != Acad::eOk) {
        return true;
    }

    const std::vector<AcDbObjectId> ordered_oids = collect_ordered_entities(btr.object());
    if (ordered_oids.empty()) {
        return true;
    }

    tables.used_entity_ids.reserve(tables.used_entity_ids.size() + ordered_oids.size());

    // Per-kind SoA accumulators (flushed in bounded 16384-entity chunks to cap peak RSS).
    static constexpr std::size_t kExportFlushChunkSize = 16384;
    std::vector<CadfCommonProps> pt_cp;
    std::vector<std::array<double, 3>> pt_pos;

    std::vector<CadfCommonProps> ln_cp;
    std::vector<std::array<double, 3>> ln_s, ln_e;

    std::vector<CadfCommonProps> cir_cp;
    std::vector<std::array<double, 3>> cir_c, cir_ext;
    std::vector<double> cir_r;
    std::vector<std::uint8_t> cir_has_ext;

    std::vector<CadfCommonProps> arc_cp;
    std::vector<std::array<double, 3>> arc_c, arc_ext;
    std::vector<double> arc_r, arc_sa, arc_ea;
    std::vector<std::uint8_t> arc_has_ext;

    std::vector<CadfCommonProps> ell_cp;
    std::vector<std::array<double, 3>> ell_c, ell_maj, ell_ext;
    std::vector<double> ell_ratio, ell_sp, ell_ep;
    std::vector<std::uint8_t> ell_has_ext;

    std::vector<CadfCommonProps> p3_cp;
    std::vector<std::uint8_t> p3_closed;
    std::vector<std::uint32_t> p3_voff{0};
    std::vector<std::array<double, 3>> p3_verts;

    std::vector<CadfCommonProps> lw_cp;
    std::vector<std::uint8_t> lw_closed;
    std::vector<double> lw_elev;
    std::vector<std::uint8_t> lw_has_ext;
    std::vector<std::array<double, 3>> lw_ext;
    std::vector<std::uint32_t> lw_voff{0}, lw_boff{0}, lw_woff{0};
    std::vector<std::array<double, 2>> lw_verts;
    std::vector<CadfBulgeEntry> lw_bulges;
    std::vector<CadfWidthEntry> lw_widths;

    std::vector<CadfCommonProps> sp_cp;
    std::vector<std::uint16_t> sp_deg;
    std::vector<std::uint8_t> sp_closed;
    std::vector<std::uint32_t> sp_koff{0}, sp_coff{0}, sp_woff{0};
    std::vector<double> sp_knots, sp_weights;
    std::vector<std::array<double, 3>> sp_cpts;

    std::vector<CadfCommonProps> ha_cp;
    std::vector<std::string> ha_pat_strs;
    std::vector<std::uint8_t> ha_solid;
    std::vector<double> ha_ang, ha_scale, ha_elev;
    std::vector<std::uint8_t> ha_has_ext;
    std::vector<std::array<double, 3>> ha_ext;
    std::vector<std::uint32_t> ha_loff{0}, ha_lvoff{0}, ha_lboff{0};
    std::vector<std::array<double, 2>> ha_lverts;
    std::vector<CadfBulgeEntry> ha_lbulges;

    std::vector<CadfCommonProps> tx_cp;
    std::vector<std::array<double, 3>> tx_pos, tx_apos, tx_ext;
    std::vector<std::uint8_t> tx_has_apos, tx_has_ext;
    std::vector<double> tx_h, tx_rot;
    std::vector<std::string> tx_strs;
    std::vector<std::uint32_t> tx_sids;
    std::vector<std::uint8_t> tx_ha, tx_va;

    std::vector<CadfCommonProps> mt_cp;
    std::vector<std::array<double, 3>> mt_pos, mt_ext;
    std::vector<std::uint8_t> mt_has_ext;
    std::vector<double> mt_w, mt_h, mt_rot;
    std::vector<std::string> mt_strs;
    std::vector<std::uint32_t> mt_sids;
    std::vector<std::uint8_t> mt_att;

    std::vector<CadfCommonProps> bi_cp;
    std::vector<std::uint32_t> bi_bids;
    std::vector<std::array<double, 3>> bi_pos, bi_sc, bi_ext;
    std::vector<double> bi_rot, bi_rsp, bi_csp;
    std::vector<std::uint16_t> bi_rows, bi_cols;
    std::vector<std::uint8_t> bi_has_ext;

    const bool need_draw_order_call = (cadf_doc_custom_entity_count(doc) > 0);
    std::vector<std::uint64_t> space_draw_order;
    if (need_draw_order_call) {
        space_draw_order.reserve(ordered_oids.size());
    }
    std::uint32_t draw_idx = 0;
    std::size_t buffered_entities = 0;

    auto to_bool_vec = [](const std::vector<std::uint8_t>& src) {
        static_assert(sizeof(bool) == sizeof(std::uint8_t));
        return reinterpret_cast<const bool*>(src.data());
    };

    auto flush_soa_batches = [&]() -> bool {
        if (!pt_cp.empty()) {
            CadfPointBatch b{};
            b.count = pt_cp.size();
            b.common = pt_cp.data();
            b.positions = reinterpret_cast<const double(*)[3]>(pt_pos.data());
            if (cadf_doc_push_points(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_points");
                return false;
            }
            pt_cp.clear();
            pt_pos.clear();
        }
        if (!ln_cp.empty()) {
            CadfLineBatch b{};
            b.count = ln_cp.size();
            b.common = ln_cp.data();
            b.starts = reinterpret_cast<const double(*)[3]>(ln_s.data());
            b.ends = reinterpret_cast<const double(*)[3]>(ln_e.data());
            if (cadf_doc_push_lines(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_lines");
                return false;
            }
            ln_cp.clear();
            ln_s.clear();
            ln_e.clear();
        }
        if (!cir_cp.empty()) {
            CadfCircleBatch b{};
            b.count = cir_cp.size();
            b.common = cir_cp.data();
            b.centers = reinterpret_cast<const double(*)[3]>(cir_c.data());
            b.radii = cir_r.data();
            b.has_extrusion = to_bool_vec(cir_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(cir_ext.data());
            if (cadf_doc_push_circles(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_circles");
                return false;
            }
            cir_cp.clear();
            cir_c.clear();
            cir_r.clear();
            cir_has_ext.clear();
            cir_ext.clear();
        }
        if (!arc_cp.empty()) {
            CadfArcBatch b{};
            b.count = arc_cp.size();
            b.common = arc_cp.data();
            b.centers = reinterpret_cast<const double(*)[3]>(arc_c.data());
            b.radii = arc_r.data();
            b.start_angles = arc_sa.data();
            b.end_angles = arc_ea.data();
            b.has_extrusion = to_bool_vec(arc_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(arc_ext.data());
            if (cadf_doc_push_arcs(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_arcs");
                return false;
            }
            arc_cp.clear();
            arc_c.clear();
            arc_r.clear();
            arc_sa.clear();
            arc_ea.clear();
            arc_has_ext.clear();
            arc_ext.clear();
        }
        if (!ell_cp.empty()) {
            CadfEllipseBatch b{};
            b.count = ell_cp.size();
            b.common = ell_cp.data();
            b.centers = reinterpret_cast<const double(*)[3]>(ell_c.data());
            b.major_axes = reinterpret_cast<const double(*)[3]>(ell_maj.data());
            b.minor_ratios = ell_ratio.data();
            b.start_params = ell_sp.data();
            b.end_params = ell_ep.data();
            b.has_extrusion = to_bool_vec(ell_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(ell_ext.data());
            if (cadf_doc_push_ellipses(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_ellipses");
                return false;
            }
            ell_cp.clear();
            ell_c.clear();
            ell_maj.clear();
            ell_ratio.clear();
            ell_sp.clear();
            ell_ep.clear();
            ell_has_ext.clear();
            ell_ext.clear();
        }
        if (!p3_cp.empty()) {
            CadfPolyline3dBatch b{};
            b.count = p3_cp.size();
            b.common = p3_cp.data();
            b.closed = to_bool_vec(p3_closed);
            b.vertex_offsets = p3_voff.data();
            b.vertices = p3_verts.empty()
                             ? nullptr
                             : reinterpret_cast<const double(*)[3]>(p3_verts.data());
            b.vertices_len = p3_verts.size();
            if (cadf_doc_push_polylines(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_polylines");
                return false;
            }
            p3_cp.clear();
            p3_closed.clear();
            p3_voff.assign(1, 0);
            p3_verts.clear();
        }
        if (!lw_cp.empty()) {
            CadfLwPolylineBatch b{};
            b.count = lw_cp.size();
            b.common = lw_cp.data();
            b.closed = to_bool_vec(lw_closed);
            b.elevations = lw_elev.data();
            b.has_extrusion = to_bool_vec(lw_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(lw_ext.data());
            b.vertex_offsets = lw_voff.data();
            b.vertices = lw_verts.empty()
                             ? nullptr
                             : reinterpret_cast<const double(*)[2]>(lw_verts.data());
            b.vertices_len = lw_verts.size();
            b.bulge_offsets = lw_bulges.empty() ? nullptr : lw_boff.data();
            b.bulges = lw_bulges.empty() ? nullptr : lw_bulges.data();
            b.bulges_len = lw_bulges.size();
            b.width_offsets = lw_widths.empty() ? nullptr : lw_woff.data();
            b.widths = lw_widths.empty() ? nullptr : lw_widths.data();
            b.widths_len = lw_widths.size();
            if (cadf_doc_push_lwpolylines(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_lwpolylines");
                return false;
            }
            lw_cp.clear();
            lw_closed.clear();
            lw_elev.clear();
            lw_has_ext.clear();
            lw_ext.clear();
            lw_voff.assign(1, 0);
            lw_boff.assign(1, 0);
            lw_woff.assign(1, 0);
            lw_verts.clear();
            lw_bulges.clear();
            lw_widths.clear();
        }
        if (!sp_cp.empty()) {
            CadfSplineBatch b{};
            b.count = sp_cp.size();
            b.common = sp_cp.data();
            b.degrees = sp_deg.data();
            b.closed = to_bool_vec(sp_closed);
            b.knot_offsets = sp_koff.data();
            b.knots = sp_knots.empty() ? nullptr : sp_knots.data();
            b.knots_len = sp_knots.size();
            b.control_point_offsets = sp_coff.data();
            b.control_points = sp_cpts.empty()
                                   ? nullptr
                                   : reinterpret_cast<const double(*)[3]>(sp_cpts.data());
            b.control_points_len = sp_cpts.size();
            b.weight_offsets = sp_weights.empty() ? nullptr : sp_woff.data();
            b.weights = sp_weights.empty() ? nullptr : sp_weights.data();
            b.weights_len = sp_weights.size();
            if (cadf_doc_push_splines(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_splines");
                return false;
            }
            sp_cp.clear();
            sp_deg.clear();
            sp_closed.clear();
            sp_koff.assign(1, 0);
            sp_coff.assign(1, 0);
            sp_woff.assign(1, 0);
            sp_knots.clear();
            sp_cpts.clear();
            sp_weights.clear();
        }
        if (!ha_cp.empty()) {
            std::vector<CadfStrView> pat_views;
            pat_views.reserve(ha_pat_strs.size());
            for (const auto& s : ha_pat_strs) {
                pat_views.push_back(cadf_sv(s));
            }
            CadfHatchBatch b{};
            b.count = ha_cp.size();
            b.common = ha_cp.data();
            b.pattern_names = pat_views.data();
            b.solid = to_bool_vec(ha_solid);
            b.angles = ha_ang.data();
            b.scales = ha_scale.data();
            b.elevations = ha_elev.data();
            b.has_extrusion = to_bool_vec(ha_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(ha_ext.data());
            b.loop_offsets = ha_loff.data();
            b.total_loops = ha_lvoff.size() - 1;
            b.loop_vertex_offsets = ha_lvoff.data();
            b.loop_vertices = ha_lverts.empty()
                                  ? nullptr
                                  : reinterpret_cast<const double(*)[2]>(ha_lverts.data());
            b.loop_vertices_len = ha_lverts.size();
            b.loop_bulge_offsets = ha_lbulges.empty() ? nullptr : ha_lboff.data();
            b.loop_bulges = ha_lbulges.empty() ? nullptr : ha_lbulges.data();
            b.loop_bulges_len = ha_lbulges.size();
            if (cadf_doc_push_hatches(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_hatches");
                return false;
            }
            ha_cp.clear();
            ha_pat_strs.clear();
            ha_solid.clear();
            ha_ang.clear();
            ha_scale.clear();
            ha_elev.clear();
            ha_has_ext.clear();
            ha_ext.clear();
            ha_loff.assign(1, 0);
            ha_lvoff.assign(1, 0);
            ha_lboff.assign(1, 0);
            ha_lverts.clear();
            ha_lbulges.clear();
        }
        if (!tx_cp.empty()) {
            std::vector<CadfStrView> txt_views;
            txt_views.reserve(tx_strs.size());
            for (const auto& s : tx_strs) {
                txt_views.push_back(cadf_sv(s));
            }
            CadfTextBatch b{};
            b.count = tx_cp.size();
            b.common = tx_cp.data();
            b.positions = reinterpret_cast<const double(*)[3]>(tx_pos.data());
            b.has_align_point = to_bool_vec(tx_has_apos);
            b.align_points = reinterpret_cast<const double(*)[3]>(tx_apos.data());
            b.heights = tx_h.data();
            b.rotations = tx_rot.data();
            b.texts = txt_views.data();
            b.style_ids = tx_sids.data();
            b.h_aligns = tx_ha.data();
            b.v_aligns = tx_va.data();
            b.has_extrusion = to_bool_vec(tx_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(tx_ext.data());
            if (cadf_doc_push_texts(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_texts");
                return false;
            }
            tx_cp.clear();
            tx_pos.clear();
            tx_has_apos.clear();
            tx_apos.clear();
            tx_h.clear();
            tx_rot.clear();
            tx_strs.clear();
            tx_sids.clear();
            tx_ha.clear();
            tx_va.clear();
            tx_has_ext.clear();
            tx_ext.clear();
        }
        if (!mt_cp.empty()) {
            std::vector<CadfStrView> mt_views;
            mt_views.reserve(mt_strs.size());
            for (const auto& s : mt_strs) {
                mt_views.push_back(cadf_sv(s));
            }
            CadfMTextBatch b{};
            b.count = mt_cp.size();
            b.common = mt_cp.data();
            b.positions = reinterpret_cast<const double(*)[3]>(mt_pos.data());
            b.widths = mt_w.data();
            b.heights = mt_h.data();
            b.rotations = mt_rot.data();
            b.texts = mt_views.data();
            b.style_ids = mt_sids.data();
            b.attachments = mt_att.data();
            b.has_extrusion = to_bool_vec(mt_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(mt_ext.data());
            if (cadf_doc_push_mtexts(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_mtexts");
                return false;
            }
            mt_cp.clear();
            mt_pos.clear();
            mt_w.clear();
            mt_h.clear();
            mt_rot.clear();
            mt_strs.clear();
            mt_sids.clear();
            mt_att.clear();
            mt_has_ext.clear();
            mt_ext.clear();
        }
        if (!bi_cp.empty()) {
            CadfBlockInsertBatch b{};
            b.count = bi_cp.size();
            b.common = bi_cp.data();
            b.block_ids = bi_bids.data();
            b.positions = reinterpret_cast<const double(*)[3]>(bi_pos.data());
            b.scales = reinterpret_cast<const double(*)[3]>(bi_sc.data());
            b.rotations = bi_rot.data();
            b.rows = bi_rows.data();
            b.cols = bi_cols.data();
            b.row_spacings = bi_rsp.data();
            b.col_spacings = bi_csp.data();
            b.has_extrusion = to_bool_vec(bi_has_ext);
            b.extrusions = reinterpret_cast<const double(*)[3]>(bi_ext.data());
            if (cadf_doc_push_block_inserts(doc, job.space_id, &b) != CADF_OK) {
                err = last_ffi_err("cadf_doc_push_block_inserts");
                return false;
            }
            bi_cp.clear();
            bi_bids.clear();
            bi_pos.clear();
            bi_sc.clear();
            bi_rot.clear();
            bi_rows.clear();
            bi_cols.clear();
            bi_rsp.clear();
            bi_csp.clear();
            bi_has_ext.clear();
            bi_ext.clear();
        }
        buffered_entities = 0;
        return true;
    };

    for (const AcDbObjectId& oid : ordered_oids) {
        AcDbObjectPointer<AcDbEntity> ent(oid, AcDb::kForRead);
        if (ent.openStatus() != Acad::eOk || ent->isErased()) {
            continue;
        }
        if (job.skip_viewports && AcDbViewport::cast(ent.object()) != nullptr) {
            continue;
        }

        const std::uint64_t eid = tables.alloc_entity_id(ent.object());
        const CadfCommonProps cp = extract_common_props(ent.object(), eid, draw_idx, tables);
        bool handled = false;

        if (auto* pt = AcDbPoint::cast(ent.object())) {
            const AcGePoint3d p = pt->position();
            pt_cp.push_back(cp);
            pt_pos.push_back({p.x, p.y, p.z});
            handled = true;
        } else if (auto* ln = AcDbLine::cast(ent.object())) {
            const AcGePoint3d s = ln->startPoint();
            const AcGePoint3d e = ln->endPoint();
            ln_cp.push_back(cp);
            ln_s.push_back({s.x, s.y, s.z});
            ln_e.push_back({e.x, e.y, e.z});
            handled = true;
        } else if (auto* cir = AcDbCircle::cast(ent.object())) {
            const AcGePoint3d c = cir->center();
            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(cir->normal(), ext);
            cir_cp.push_back(cp);
            cir_c.push_back({c.x, c.y, c.z});
            cir_r.push_back(cir->radius());
            cir_has_ext.push_back(he ? 1 : 0);
            cir_ext.push_back(ext);
            handled = true;
        } else if (auto* arc = AcDbArc::cast(ent.object())) {
            const AcGePoint3d c = arc->center();
            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(arc->normal(), ext);
            arc_cp.push_back(cp);
            arc_c.push_back({c.x, c.y, c.z});
            arc_r.push_back(arc->radius());
            arc_sa.push_back(arc->startAngle());
            arc_ea.push_back(arc->endAngle());
            arc_has_ext.push_back(he ? 1 : 0);
            arc_ext.push_back(ext);
            handled = true;
        } else if (auto* ell = AcDbEllipse::cast(ent.object())) {
            const AcGePoint3d c = ell->center();
            const AcGeVector3d maj = ell->majorAxis();
            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(ell->normal(), ext);
            double sp = 0.0;
            double ep = 0.0;
            ell->getStartParam(sp);
            ell->getEndParam(ep);
            ell_cp.push_back(cp);
            ell_c.push_back({c.x, c.y, c.z});
            ell_maj.push_back({maj.x, maj.y, maj.z});
            ell_ratio.push_back(ell->radiusRatio());
            ell_sp.push_back(sp);
            ell_ep.push_back(ep);
            ell_has_ext.push_back(he ? 1 : 0);
            ell_ext.push_back(ext);
            handled = true;
        } else if (auto* p3 = AcDb3dPolyline::cast(ent.object())) {
            AcDbObjectIterator* vit = p3->vertexIterator();
            if (vit != nullptr) {
                for (; !vit->done(); vit->step()) {
                    AcDbObjectPointer<AcDb3dPolylineVertex> v(vit->objectId(), AcDb::kForRead);
                    if (v.openStatus() == Acad::eOk) {
                        const AcGePoint3d p = v->position();
                        p3_verts.push_back({p.x, p.y, p.z});
                    }
                }
                delete vit;
            }
            p3_cp.push_back(cp);
            p3_closed.push_back(p3->isClosed() ? 1 : 0);
            p3_voff.push_back(static_cast<std::uint32_t>(p3_verts.size()));
            handled = true;
        } else if (auto* pl = AcDbPolyline::cast(ent.object())) {
            const unsigned int n = pl->numVerts();
            for (unsigned int k = 0; k < n; ++k) {
                AcGePoint2d p2;
                pl->getPointAt(k, p2);
                lw_verts.push_back({p2.x, p2.y});

                double bulge = 0.0;
                if (pl->getBulgeAt(k, bulge) == Acad::eOk && std::fabs(bulge) > 1e-12) {
                    lw_bulges.push_back(CadfBulgeEntry{static_cast<std::uint32_t>(k), bulge});
                }
                double sw = 0.0, ew = 0.0;
                if (pl->getWidthsAt(k, sw, ew) == Acad::eOk &&
                    (std::fabs(sw) > 1e-12 || std::fabs(ew) > 1e-12)) {
                    lw_widths.push_back(CadfWidthEntry{static_cast<std::uint32_t>(k), sw, ew});
                }
            }
            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(pl->normal(), ext);
            lw_cp.push_back(cp);
            lw_closed.push_back(pl->isClosed() ? 1 : 0);
            lw_elev.push_back(pl->elevation());
            lw_has_ext.push_back(he ? 1 : 0);
            lw_ext.push_back(ext);
            lw_voff.push_back(static_cast<std::uint32_t>(lw_verts.size()));
            lw_boff.push_back(static_cast<std::uint32_t>(lw_bulges.size()));
            lw_woff.push_back(static_cast<std::uint32_t>(lw_widths.size()));
            handled = true;
        } else if (auto* p2 = AcDb2dPolyline::cast(ent.object())) {
            std::uint32_t k = 0;
            AcDbObjectIterator* vit = p2->vertexIterator();
            if (vit != nullptr) {
                for (; !vit->done(); vit->step()) {
                    AcDbObjectPointer<AcDb2dVertex> v(vit->objectId(), AcDb::kForRead);
                    if (v.openStatus() == Acad::eOk) {
                        const AcGePoint3d p = v->position();
                        lw_verts.push_back({p.x, p.y});
                        if (std::fabs(v->bulge()) > 1e-12) {
                            lw_bulges.push_back(CadfBulgeEntry{k, v->bulge()});
                        }
                        if (std::fabs(v->startWidth()) > 1e-12 ||
                            std::fabs(v->endWidth()) > 1e-12) {
                            lw_widths.push_back(
                                CadfWidthEntry{k, v->startWidth(), v->endWidth()});
                        }
                        ++k;
                    }
                }
                delete vit;
            }
            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(p2->normal(), ext);
            lw_cp.push_back(cp);
            lw_closed.push_back(p2->isClosed() ? 1 : 0);
            lw_elev.push_back(p2->elevation());
            lw_has_ext.push_back(he ? 1 : 0);
            lw_ext.push_back(ext);
            lw_voff.push_back(static_cast<std::uint32_t>(lw_verts.size()));
            lw_boff.push_back(static_cast<std::uint32_t>(lw_bulges.size()));
            lw_woff.push_back(static_cast<std::uint32_t>(lw_widths.size()));
            handled = true;
        } else if (auto* sp = AcDbSpline::cast(ent.object())) {
            int degree = 3;
            Adesk::Boolean rational = Adesk::kFalse;
            Adesk::Boolean closed = Adesk::kFalse;
            Adesk::Boolean periodic = Adesk::kFalse;
            AcGePoint3dArray cpts;
            AcGeDoubleArray knots;
            AcGeDoubleArray weights;
            double ctol = 0.0, ktol = 0.0;
            if (sp->getNurbsData(
                    degree, rational, closed, periodic, cpts, knots, weights, ctol, ktol) ==
                Acad::eOk) {
                for (int i = 0; i < cpts.length(); ++i) {
                    sp_cpts.push_back({cpts[i].x, cpts[i].y, cpts[i].z});
                }
                for (int i = 0; i < knots.length(); ++i) {
                    sp_knots.push_back(knots[i]);
                }
                if (rational && weights.length() == cpts.length()) {
                    for (int i = 0; i < weights.length(); ++i) {
                        sp_weights.push_back(weights[i]);
                    }
                }
                sp_cp.push_back(cp);
                sp_deg.push_back(static_cast<std::uint16_t>(degree));
                sp_closed.push_back((closed || periodic) ? 1 : 0);
                sp_koff.push_back(static_cast<std::uint32_t>(sp_knots.size()));
                sp_coff.push_back(static_cast<std::uint32_t>(sp_cpts.size()));
                sp_woff.push_back(static_cast<std::uint32_t>(sp_weights.size()));
                handled = true;
            }
        } else if (auto* ha = AcDbHatch::cast(ent.object())) {
            const int nloops = ha->numLoops();
            int exported_loops = 0;
            for (int li = 0; li < nloops; ++li) {
                const Adesk::Int32 ltype = ha->loopTypeAt(li);
                if ((ltype & AcDbHatch::kPolyline) != 0) {
                    Adesk::Int32 out_type = 0;
                    AcGePoint2dArray pts;
                    AcGeDoubleArray bulges;
                    if (ha->getLoopAt(li, out_type, pts, bulges) == Acad::eOk && pts.length() >= 2) {
                        int nverts = pts.length();
                        // Strip duplicate closing vertex if last == first and last bulge == 0.
                        AcGeTol eq_tol;
                        eq_tol.setEqualPoint(1e-12);
                        if (nverts > 2 &&
                            pts[0].isEqualTo(pts[nverts - 1], eq_tol) &&
                            (bulges.length() < nverts || std::fabs(bulges[nverts - 1]) <= 1e-12)) {
                            --nverts;
                        }
                        for (int k = 0; k < nverts; ++k) {
                            ha_lverts.push_back({pts[k].x, pts[k].y});
                            if (k < bulges.length() && std::fabs(bulges[k]) > 1e-12) {
                                ha_lbulges.push_back(
                                    CadfBulgeEntry{static_cast<std::uint32_t>(k), bulges[k]});
                            }
                        }
                        ha_lvoff.push_back(static_cast<std::uint32_t>(ha_lverts.size()));
                        ha_lboff.push_back(static_cast<std::uint32_t>(ha_lbulges.size()));
                        ++exported_loops;
                    }
                } else {
                    Adesk::Int32 out_type = 0;
                    AcGeVoidPointerArray edge_ptrs;
                    AcGeIntArray edge_types;
                    if (ha->getLoopAt(li, out_type, edge_ptrs, edge_types) == Acad::eOk &&
                        edge_ptrs.length() > 0) {
                        std::uint32_t vidx = 0;
                        for (int ei = 0; ei < edge_ptrs.length(); ++ei) {
                            if (edge_types[ei] == AcDbHatch::kLine) {
                                const auto* seg =
                                    static_cast<const AcGeLineSeg2d*>(edge_ptrs[ei]);
                                if (seg != nullptr) {
                                    const AcGePoint2d sp2 = seg->startPoint();
                                    ha_lverts.push_back({sp2.x, sp2.y});
                                    ++vidx;
                                }
                            } else if (edge_types[ei] == AcDbHatch::kCirArc) {
                                const auto* arc2 =
                                    static_cast<const AcGeCircArc2d*>(edge_ptrs[ei]);
                                if (arc2 != nullptr) {
                                    const AcGePoint2d sp2 = arc2->startPoint();
                                    double sweep = arc2->endAng() - arc2->startAng();
                                    if (arc2->isClockWise()) {
                                        sweep = -sweep;
                                    }
                                    const double bulge = std::tan(sweep * 0.25);
                                    ha_lverts.push_back({sp2.x, sp2.y});
                                    if (std::fabs(bulge) > 1e-12) {
                                        ha_lbulges.push_back(CadfBulgeEntry{vidx, bulge});
                                    }
                                    ++vidx;
                                }
                            }
                        }
                        if (vidx >= 2) {
                            ha_lvoff.push_back(static_cast<std::uint32_t>(ha_lverts.size()));
                            ha_lboff.push_back(static_cast<std::uint32_t>(ha_lbulges.size()));
                            ++exported_loops;
                        }
                    }
                }
            }
            if (exported_loops > 0) {
                std::array<double, 3> ext{};
                const bool he = normalize_extrusion(ha->normal(), ext);
                const bool solid = ha->isSolidFill();
                std::string pat_name = achar_to_utf8(ha->patternName());
                if (pat_name.empty()) {
                    pat_name = solid ? "SOLID" : "ANSI31";
                }
                ha_cp.push_back(cp);
                ha_pat_strs.push_back(std::move(pat_name));
                ha_solid.push_back(solid ? 1 : 0);
                ha_ang.push_back(solid ? 0.0 : ha->patternAngle());
                ha_scale.push_back(solid ? 1.0 : (ha->patternScale() > 0.0 ? ha->patternScale() : 1.0));
                ha_elev.push_back(ha->elevation());
                ha_has_ext.push_back(he ? 1 : 0);
                ha_ext.push_back(ext);
                ha_loff.push_back(static_cast<std::uint32_t>(ha_lvoff.size() - 1));
                handled = true;
            }
        } else if (auto* tx = AcDbText::cast(ent.object())) {
            const AcGePoint3d p = tx->position();
            const AcGePoint3d ap = tx->alignmentPoint();
            const std::uint8_t ha_code = static_cast<std::uint8_t>(tx->horizontalMode());
            const std::uint8_t va_code = static_cast<std::uint8_t>(tx->verticalMode());
            const bool has_ap = (ha_code != 0 || va_code != 0);

            ACHAR* raw_str = tx->textString();
            std::string str = achar_to_utf8(raw_str);
            if (raw_str != nullptr) {
                acutDelString(raw_str);
            }

            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(tx->normal(), ext);
            auto st_it = tables.text_styles.find(tx->textStyle());
            const std::uint32_t sid =
                (st_it != tables.text_styles.end()) ? st_it->second : tables.default_style_id;

            tx_cp.push_back(cp);
            tx_pos.push_back({p.x, p.y, p.z});
            tx_has_apos.push_back(has_ap ? 1 : 0);
            tx_apos.push_back({ap.x, ap.y, ap.z});
            tx_h.push_back(tx->height());
            tx_rot.push_back(tx->rotation());
            tx_strs.push_back(std::move(str));
            tx_sids.push_back(sid);
            tx_ha.push_back(ha_code);
            tx_va.push_back(va_code);
            tx_has_ext.push_back(he ? 1 : 0);
            tx_ext.push_back(ext);
            handled = true;
        } else if (auto* mt = AcDbMText::cast(ent.object())) {
            const AcGePoint3d p = mt->location();
            ACHAR* raw_str = mt->contents();
            std::string str = achar_to_utf8(raw_str);
            if (raw_str != nullptr) {
                acutDelString(raw_str);
            }

            std::array<double, 3> ext{};
            const bool he = normalize_extrusion(mt->normal(), ext);
            auto st_it = tables.text_styles.find(mt->textStyle());
            const std::uint32_t sid =
                (st_it != tables.text_styles.end()) ? st_it->second : tables.default_style_id;

            mt_cp.push_back(cp);
            mt_pos.push_back({p.x, p.y, p.z});
            mt_w.push_back(mt->width() >= 0.0 ? mt->width() : 0.0);
            mt_h.push_back(mt->textHeight() >= 0.0 ? mt->textHeight() : 0.0);
            mt_rot.push_back(mt->rotation());
            mt_strs.push_back(std::move(str));
            mt_sids.push_back(sid);
            mt_att.push_back(static_cast<std::uint8_t>(mt->attachment()));
            mt_has_ext.push_back(he ? 1 : 0);
            mt_ext.push_back(ext);
            handled = true;
        } else if (auto* mins = AcDbMInsertBlock::cast(ent.object())) {
            auto blk_it = tables.blocks.find(mins->blockTableRecord());
            if (blk_it != tables.blocks.end()) {
                const AcGePoint3d p = mins->position();
                const AcGeScale3d sc = mins->scaleFactors();
                std::array<double, 3> ext{};
                const bool he = normalize_extrusion(mins->normal(), ext);
                bi_cp.push_back(cp);
                bi_bids.push_back(blk_it->second);
                bi_pos.push_back({p.x, p.y, p.z});
                bi_sc.push_back({sc.sx, sc.sy, sc.sz});
                bi_rot.push_back(mins->rotation());
                bi_rows.push_back(mins->rows() >= 1 ? mins->rows() : 1);
                bi_cols.push_back(mins->columns() >= 1 ? mins->columns() : 1);
                bi_rsp.push_back(mins->rowSpacing());
                bi_csp.push_back(mins->columnSpacing());
                bi_has_ext.push_back(he ? 1 : 0);
                bi_ext.push_back(ext);
                handled = true;
            }
        } else if (auto* bref = AcDbBlockReference::cast(ent.object())) {
            auto blk_it = tables.blocks.find(bref->blockTableRecord());
            if (blk_it != tables.blocks.end()) {
                const AcGePoint3d p = bref->position();
                const AcGeScale3d sc = bref->scaleFactors();
                std::array<double, 3> ext{};
                const bool he = normalize_extrusion(bref->normal(), ext);
                bi_cp.push_back(cp);
                bi_bids.push_back(blk_it->second);
                bi_pos.push_back({p.x, p.y, p.z});
                bi_sc.push_back({sc.sx, sc.sy, sc.sz});
                bi_rot.push_back(bref->rotation());
                bi_rows.push_back(1);
                bi_cols.push_back(1);
                bi_rsp.push_back(0.0);
                bi_csp.push_back(0.0);
                bi_has_ext.push_back(he ? 1 : 0);
                bi_ext.push_back(ext);
                handled = true;
            }
        }

        if (handled) {
            if (need_draw_order_call) {
                space_draw_order.push_back(eid);
            }
            ++draw_idx;
            ++buffered_entities;
            if (buffered_entities >= kExportFlushChunkSize) {
                if (!flush_soa_batches()) {
                    return false;
                }
            }
        }
    }

    if (buffered_entities > 0) {
        if (!flush_soa_batches()) {
            return false;
        }
    }

    if (need_draw_order_call && !space_draw_order.empty()) {
        if (cadf_doc_set_space_draw_order(
                doc, job.space_id, space_draw_order.data(), space_draw_order.size()) != CADF_OK) {
            err = last_ffi_err("cadf_doc_set_space_draw_order");
            return false;
        }
    }

    return true;
}

}  // namespace

bool cadf_export_from_db(AcDbDatabase* db, const char* path_utf8, std::string& err) {
    err.clear();
    if (db == nullptr) {
        err = "null AcDbDatabase";
        return false;
    }
    if (path_utf8 == nullptr || path_utf8[0] == '\0') {
        err = "empty output path";
        return false;
    }

    CadfDocGuard doc_guard;
    if (cadf_doc_new(&doc_guard.doc) != CADF_OK) {
        err = last_ffi_err("cadf_doc_new");
        return false;
    }

    // Export $INSUNITS via explicit FFI lookup table.
    std::uint16_t cadf_units = 0;
    const std::uint16_t insunits = static_cast<std::uint16_t>(db->insunits());
    if (cadf_insunits_to_units(insunits, &cadf_units) != CADF_OK) {
        cadf_units = 0;  // fallback to Unitless for unmapped host unit codes
    }
    if (cadf_doc_set_units(doc_guard.doc, cadf_units) != CADF_OK) {
        err = last_ffi_err("cadf_doc_set_units");
        return false;
    }

    ExportTables tables;
    if (!export_linetypes(db, doc_guard.doc, tables, err)) {
        return false;
    }
    if (!export_text_styles(db, doc_guard.doc, tables, err)) {
        return false;
    }
    if (!export_layers(db, doc_guard.doc, tables, err)) {
        return false;
    }

    std::vector<SpaceExportJob> jobs;
    if (!export_layouts_and_blocks(db, doc_guard.doc, tables, jobs, err)) {
        return false;
    }

    // Restore D2 Host-DB Sidecar (extensions, custom entities, blobs, metadata.properties).
    std::vector<std::uint8_t> sidecar_bytes;
    std::string sidecar_err;
    if (read_sidecar_xrecord(db, sidecar_bytes, sidecar_err) && !sidecar_bytes.empty()) {
        if (cadf_doc_import_sidecar_bytes(
                doc_guard.doc, sidecar_bytes.data(), sidecar_bytes.size()) != CADF_OK) {
            err = last_ffi_err("cadf_doc_import_sidecar_bytes");
            return false;
        }
    }

    for (const SpaceExportJob& job : jobs) {
        if (!export_space_entities(doc_guard.doc, job, tables, err)) {
            return false;
        }
    }

    if (cadf_doc_save_path(doc_guard.doc, path_utf8, nullptr) != CADF_OK) {
        err = last_ffi_err("cadf_doc_save_path");
        return false;
    }

    return true;
}

}  // namespace cadf_arx
