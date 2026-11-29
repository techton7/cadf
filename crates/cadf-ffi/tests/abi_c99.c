#include "cadf.h"

#include <assert.h>
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static CadfStrView str_view(const char *s) {
    CadfStrView v;
    v.ptr = (const uint8_t *)s;
    v.len = strlen(s);
    return v;
}

static CadfCommonProps make_common(uint64_t eid, uint32_t draw_order, uint32_t layer_id) {
    CadfCommonProps c;
    memset(&c, 0, sizeof(c));
    c.entity_id = eid;
    c.draw_order = draw_order;
    c.layer_id = layer_id;
    c.flags = CADF_ENTITY_FLAG_VISIBLE | CADF_ENTITY_FLAG_BY_LAYER;
    c.has_color = false;
    c.color.tag = CADF_COLOR_BY_LAYER;
    return c;
}

static void test_abi_layout_and_guards(void) {
    assert(cadf_abi_version() == CADF_ABI_VERSION);

    assert(offsetof(CadfLimits, struct_size) == 0);
    assert(offsetof(CadfLoadOptions, struct_size) == 0);
    assert(offsetof(CadfSaveOptions, struct_size) == 0);
    assert(offsetof(CadfMetadata, struct_size) == 0);
    assert(sizeof(CadfColor) == 4);
    assert(sizeof(CadfAabb3) == 48);
    assert(sizeof(CadfCommonProps) >= 40);
    assert(sizeof(CadfReadBatchView) > sizeof(CadfPointBatch));

    /* NULL-safe frees */
    cadf_doc_free(NULL);
    cadf_indexed_reader_free(NULL);
    cadf_byte_buffer_free(NULL);
    cadf_cancel_token_free(NULL);
    cadf_space_reader_free(NULL);
    cadf_read_batch_free(NULL);

    /* NULL pointer checks */
    assert(cadf_doc_new(NULL) == CADF_ERR_NULL_POINTER);
    assert(strlen(cadf_last_error_message()) > 0);
    assert(cadf_doc_open_path(NULL, NULL, NULL) == CADF_ERR_NULL_POINTER);

    /* Bad struct_size -> CADF_ERR_ABI_MISMATCH */
    CadfDoc *doc = NULL;
    assert(cadf_doc_new(&doc) == CADF_OK);
    assert(doc != NULL);

    CadfMetadata bad_meta;
    memset(&bad_meta, 0, sizeof(bad_meta));
    bad_meta.struct_size = sizeof(CadfMetadata) - 1;
    assert(cadf_doc_set_metadata(doc, &bad_meta) == CADF_ERR_ABI_MISMATCH);
    assert(strlen(cadf_last_error_message()) > 0);

    CadfSaveOptions bad_save;
    memset(&bad_save, 0, sizeof(bad_save));
    bad_save.struct_size = 4;
    CadfByteBuffer *buf = NULL;
    assert(cadf_doc_save_buffer(doc, &bad_save, &buf) == CADF_ERR_ABI_MISMATCH);
    assert(buf == NULL);

    /* Panic guard test */
    assert(cadf_internal_test_panic() == CADF_ERR_PANIC);
    const char *panic_msg = cadf_last_error_message();
    assert(panic_msg != NULL);
    assert(strstr(panic_msg, "cadf_internal_test_panic") != NULL);

    /* $INSUNITS divergence check */
    assert(cadf_units_to_insunits(11) == 13); /* Microns */
    assert(cadf_units_to_insunits(12) == 14); /* Decimeters */
    assert(cadf_units_to_insunits(13) == 15); /* Decameters */
    assert(cadf_units_to_insunits(14) == 16); /* Hectometers */
    uint16_t out_u = 999;
    assert(cadf_insunits_to_units(13, &out_u) == CADF_OK && out_u == 11);
    assert(cadf_insunits_to_units(11, &out_u) == CADF_ERR_UNSUPPORTED);
    assert(cadf_insunits_to_units(12, &out_u) == CADF_ERR_UNSUPPORTED);

    cadf_doc_free(doc);
}

static void test_full_12_entity_roundtrip(const char *tmp_path) {
    CadfDoc *doc = NULL;
    assert(cadf_doc_new(&doc) == CADF_OK);

    /* Metadata */
    CadfMetadata meta;
    meta.struct_size = sizeof(CadfMetadata);
    meta.units = 11; /* Microns */
    meta.linear_precision = 4;
    meta.angular_precision = 2;
    meta.default_ltscale = 1.0;
    meta.default_text_height = 2.5;
    assert(cadf_doc_set_metadata(doc, &meta) == CADF_OK);
    assert(cadf_doc_set_metadata_property(doc, str_view("author"), str_view("c99-harness")) == CADF_OK);

    /* Linetype */
    double dashes[2] = { 10.0, -5.0 };
    CadfLinetypeInfo lt0 = { 0, str_view("CONTINUOUS"), str_view("Solid"), NULL, 0 };
    CadfLinetypeInfo lt1 = { 1, str_view("DASHED"), str_view("Dashed"), dashes, 2 };
    assert(cadf_doc_upsert_linetype(doc, &lt0) == CADF_OK);
    assert(cadf_doc_upsert_linetype(doc, &lt1) == CADF_OK);

    /* Layer */
    CadfColor rgb = { CADF_COLOR_TRUE_COLOR, 12, 34, 56 };
    CadfLayerInfo layer0 = { 0, str_view("0"), rgb, 0, 25, CADF_LAYER_FLAG_PLOTTABLE };
    assert(cadf_doc_upsert_layer(doc, &layer0) == CADF_OK);

    /* TextStyle */
    CadfTextStyleInfo ts0 = { 0, str_view("Standard"), str_view("Arial"), 0.0, 1.0, 0.0 };
    assert(cadf_doc_upsert_text_style(doc, &ts0) == CADF_OK);

    /* BlockDefinition (space 2) */
    CadfBlockDefInfo blk = {
        1,
        str_view("UnitSquare"),
        { 0.0, 0.0, 0.0 },
        { { 0.0, 0.0, 0.0 }, { 1.0, 1.0, 0.0 } },
        2
    };
    assert(cadf_doc_upsert_block_def(doc, &blk) == CADF_OK);

    /* Layout (ModelSpace = space 0) */
    CadfLayoutInfo lay = {
        0,
        str_view("Model"),
        CADF_SPACE_KIND_MODEL,
        { { -100.0, -100.0, -10.0 }, { 100.0, 100.0, 10.0 } },
        true
    };
    assert(cadf_doc_upsert_layout(doc, &lay) == CADF_OK);

    /* Push 1 line into block space 2 */
    {
        CadfCommonProps bc = make_common(200, 0, 0);
        double s[1][3] = { { 0.0, 0.0, 0.0 } };
        double e[1][3] = { { 1.0, 0.0, 0.0 } };
        CadfLineBatch lb = { 1, &bc, s, e };
        assert(cadf_doc_push_lines(doc, 2, &lb) == CADF_OK);
    }

    /* Push all 12 core entity kinds into ModelSpace (space 0) with out-of-order draw_order */
    /* 1. Point (draw_order 12) */
    {
        CadfCommonProps c = make_common(101, 12, 0);
        double pos[1][3] = { { 1.0, 2.0, 3.0 } };
        CadfPointBatch b = { 1, &c, pos };
        assert(cadf_doc_push_points(doc, 0, &b) == CADF_OK);
    }
    /* 2. Line (draw_order 11) */
    {
        CadfCommonProps c = make_common(102, 11, 0);
        c.has_color = true;
        c.color.tag = CADF_COLOR_INDEX;
        c.color.r = 3;
        c.has_lineweight = true;
        c.lineweight = 50;
        double s[1][3] = { { 0.0, 0.0, 0.0 } };
        double e[1][3] = { { 10.0, 20.0, 0.0 } };
        CadfLineBatch b = { 1, &c, s, e };
        assert(cadf_doc_push_lines(doc, 0, &b) == CADF_OK);
    }
    /* 3. Circle (draw_order 10) */
    {
        CadfCommonProps c = make_common(103, 10, 0);
        double ctr[1][3] = { { 5.0, 5.0, 0.0 } };
        double rad[1] = { 2.5 };
        CadfCircleBatch b = { 1, &c, ctr, rad, NULL, NULL };
        assert(cadf_doc_push_circles(doc, 0, &b) == CADF_OK);
    }
    /* 4. Arc (draw_order 9) */
    {
        CadfCommonProps c = make_common(104, 9, 0);
        double ctr[1][3] = { { 0.0, 0.0, 0.0 } };
        double rad[1] = { 4.0 };
        double sa[1] = { 0.0 };
        double ea[1] = { 1.5707963267948966 };
        CadfArcBatch b = { 1, &c, ctr, rad, sa, ea, NULL, NULL };
        assert(cadf_doc_push_arcs(doc, 0, &b) == CADF_OK);
    }
    /* 5. Ellipse (draw_order 8) */
    {
        CadfCommonProps c = make_common(105, 8, 0);
        double ctr[1][3] = { { 2.0, 3.0, 0.0 } };
        double maj[1][3] = { { 5.0, 0.0, 0.0 } };
        double rat[1] = { 0.5 };
        double sp[1] = { 0.0 };
        double ep[1] = { 6.283185307179586 };
        CadfEllipseBatch b = { 1, &c, ctr, maj, rat, sp, ep, NULL, NULL };
        assert(cadf_doc_push_ellipses(doc, 0, &b) == CADF_OK);
    }
    /* 6. Polyline3d (draw_order 7) */
    {
        CadfCommonProps c = make_common(106, 7, 0);
        bool cl[1] = { false };
        uint32_t offs[2] = { 0, 3 };
        double verts[3][3] = { { 0.0, 0.0, 0.0 }, { 1.0, 1.0, 1.0 }, { 2.0, 0.0, 2.0 } };
        CadfPolyline3dBatch b = { 1, &c, cl, offs, verts, 3 };
        assert(cadf_doc_push_polylines(doc, 0, &b) == CADF_OK);
    }
    /* 7. LwPolyline (draw_order 6) */
    {
        CadfCommonProps c = make_common(107, 6, 0);
        bool cl[1] = { true };
        double elev[1] = { 1.25 };
        uint32_t voffs[2] = { 0, 3 };
        double verts[3][2] = { { 0.0, 0.0 }, { 10.0, 0.0 }, { 10.0, 10.0 } };
        uint32_t boffs[2] = { 0, 1 };
        CadfBulgeEntry bulges[1] = { { 1, 0.5 } };
        uint32_t woffs[2] = { 0, 1 };
        CadfWidthEntry widths[1] = { { 0, 0.2, 0.4 } };
        CadfLwPolylineBatch b = {
            1, &c, cl, elev, NULL, NULL,
            voffs, verts, 3,
            boffs, bulges, 1,
            woffs, widths, 1
        };
        assert(cadf_doc_push_lwpolylines(doc, 0, &b) == CADF_OK);
    }
    /* 8. Spline (draw_order 5) */
    {
        CadfCommonProps c = make_common(108, 5, 0);
        uint16_t deg[1] = { 2 };
        bool cl[1] = { false };
        uint32_t koffs[2] = { 0, 6 };
        double knots[6] = { 0.0, 0.0, 0.0, 1.0, 1.0, 1.0 };
        uint32_t cpoffs[2] = { 0, 3 };
        double cps[3][3] = { { 0.0, 0.0, 0.0 }, { 5.0, 10.0, 0.0 }, { 10.0, 0.0, 0.0 } };
        CadfSplineBatch b = { 1, &c, deg, cl, koffs, knots, 6, cpoffs, cps, 3, NULL, NULL, 0 };
        assert(cadf_doc_push_splines(doc, 0, &b) == CADF_OK);
    }
    /* 9. Hatch (draw_order 4) */
    {
        CadfCommonProps c = make_common(109, 4, 0);
        CadfStrView pat[1] = { str_view("SOLID") };
        bool solid[1] = { true };
        double ang[1] = { 0.0 };
        double scl[1] = { 1.0 };
        double elev[1] = { 0.0 };
        uint32_t loffs[2] = { 0, 1 };
        uint32_t lvoffs[2] = { 0, 4 };
        double lverts[4][2] = { { 0.0, 0.0 }, { 4.0, 0.0 }, { 4.0, 4.0 }, { 0.0, 4.0 } };
        CadfHatchBatch b = {
            1, &c, pat, solid, ang, scl, elev, NULL, NULL,
            loffs, 1, lvoffs, lverts, 4, NULL, NULL, 0
        };
        assert(cadf_doc_push_hatches(doc, 0, &b) == CADF_OK);
    }
    /* 10. Text (draw_order 3) */
    {
        CadfCommonProps c = make_common(110, 3, 0);
        double pos[1][3] = { { 1.0, 1.0, 0.0 } };
        double h[1] = { 2.5 };
        double r[1] = { 0.0 };
        CadfStrView tx[1] = { str_view("Hello C99") };
        uint32_t st[1] = { 0 };
        uint8_t ha[1] = { 0 };
        uint8_t va[1] = { 0 };
        CadfTextBatch b = { 1, &c, pos, NULL, NULL, h, r, tx, st, ha, va, NULL, NULL };
        assert(cadf_doc_push_texts(doc, 0, &b) == CADF_OK);
    }
    /* 11. MText (draw_order 2) */
    {
        CadfCommonProps c = make_common(111, 2, 0);
        double pos[1][3] = { { 2.0, 2.0, 0.0 } };
        double w[1] = { 20.0 };
        double h[1] = { 3.0 };
        double r[1] = { 0.0 };
        CadfStrView tx[1] = { str_view("Line1\\PLine2") };
        uint32_t st[1] = { 0 };
        uint8_t att[1] = { 1 };
        CadfMTextBatch b = { 1, &c, pos, w, h, r, tx, st, att, NULL, NULL };
        assert(cadf_doc_push_mtexts(doc, 0, &b) == CADF_OK);
    }
    /* 12. BlockInsert / MINSERT (draw_order 1) */
    {
        CadfCommonProps c = make_common(112, 1, 0);
        uint32_t bid[1] = { 1 };
        double pos[1][3] = { { 10.0, 10.0, 0.0 } };
        double scl[1][3] = { { 1.0, 1.0, 1.0 } };
        double rot[1] = { 0.0 };
        uint16_t rows[1] = { 2 };
        uint16_t cols[1] = { 3 };
        double rsp[1] = { 5.0 };
        double csp[1] = { 6.0 };
        CadfBlockInsertBatch b = { 1, &c, bid, pos, scl, rot, rows, cols, rsp, csp, NULL, NULL };
        assert(cadf_doc_push_block_inserts(doc, 0, &b) == CADF_OK);
    }

    /* Extensions + Custom Entity + Extension Record + Blob */
    CadfExtensionDecl ext_decl = { 1, 0, 1, false, str_view("cadf.test.c99") };
    assert(cadf_doc_declare_extension(doc, &ext_decl) == CADF_OK);

    const uint8_t custom_payload[4] = { 0xDE, 0xAD, 0xBE, 0xEF };
    CadfCustomEntityInfo ce;
    memset(&ce, 0, sizeof(ce));
    ce.entity_id = 500;
    ce.extension_id = 1;
    ce.space_id = 0;
    ce.layer_id = 0;
    ce.draw_order = 20;
    ce.aabb.min[0] = 0.0; ce.aabb.min[1] = 0.0; ce.aabb.min[2] = 0.0;
    ce.aabb.max[0] = 5.0; ce.aabb.max[1] = 5.0; ce.aabb.max[2] = 0.0;
    ce.envelope_transform[0] = 1.0;
    ce.envelope_transform[5] = 1.0;
    ce.envelope_transform[10] = 1.0;
    ce.envelope_transform[15] = 1.0;
    ce.transform_policy = 2; /* Affine3D */
    ce.payload.ptr = custom_payload;
    ce.payload.len = sizeof(custom_payload);
    assert(cadf_doc_push_custom_entities(doc, &ce, 1) == CADF_OK);

    const uint8_t rec_payload[3] = { 1, 2, 3 };
    CadfExtensionRecordInfo rec;
    memset(&rec, 0, sizeof(rec));
    rec.record_id = 1;
    rec.extension_id = 1;
    rec.binding_kind = CADF_BINDING_DOCUMENT;
    rec.payload.ptr = rec_payload;
    rec.payload.len = sizeof(rec_payload);
    assert(cadf_doc_push_extension_record(doc, &rec) == CADF_OK);

    const uint8_t blob_bytes[5] = { 10, 20, 30, 40, 50 };
    assert(cadf_doc_set_blob(doc, 77, blob_bytes, sizeof(blob_bytes)) == CADF_OK);

    /* Save to file */
    assert(cadf_doc_save_path(doc, tmp_path, NULL) == CADF_OK);

    /* Reopen and verify */
    CadfDoc *reopened = NULL;
    assert(cadf_doc_open_path(tmp_path, NULL, &reopened) == CADF_OK);
    assert(reopened != NULL);

    uint16_t units_out = 0;
    assert(cadf_doc_get_units(reopened, &units_out) == CADF_OK && units_out == 11);
    assert(cadf_doc_layer_count(reopened) == 1);
    assert(cadf_doc_linetype_count(reopened) == 2);
    assert(cadf_doc_text_style_count(reopened) == 1);
    assert(cadf_doc_block_def_count(reopened) == 1);
    assert(cadf_doc_layout_count(reopened) == 1);
    assert(cadf_doc_custom_entity_count(reopened) == 1);
    assert(cadf_doc_extension_record_count(reopened) == 1);
    assert(cadf_doc_blob_count(reopened) == 1);

    /* Read space 0 in small batches (5 per batch) and verify strict (draw_order, entity_id) order */
    CadfSpaceReader *reader = NULL;
    assert(cadf_doc_read_space_begin(reopened, 0, 5, &reader) == CADF_OK);
    assert(cadf_space_reader_space_id(reader) == 0);

    size_t total_read = 0;
    uint32_t expected_draw_order = 1;
    for (;;) {
        CadfReadBatchView *batch = NULL;
        assert(cadf_space_reader_next_batch(reader, &batch) == CADF_OK);
        if (batch == NULL) {
            break;
        }
        for (size_t i = 0; i < batch->total_count; ++i) {
            uint8_t kind = batch->order_kinds[i];
            uint32_t idx = batch->order_indices[i];
            uint32_t draw_ord = 0;
            switch (kind) {
                case CADF_ENTITY_KIND_BLOCK_INSERT: draw_ord = batch->block_inserts.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_MTEXT:        draw_ord = batch->mtexts.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_TEXT:         draw_ord = batch->texts.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_HATCH:        draw_ord = batch->hatches.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_SPLINE:       draw_ord = batch->splines.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_LWPOLYLINE:   draw_ord = batch->lwpolylines.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_POLYLINE3D:   draw_ord = batch->polylines3d.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_ELLIPSE:      draw_ord = batch->ellipses.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_ARC:          draw_ord = batch->arcs.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_CIRCLE:       draw_ord = batch->circles.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_LINE:         draw_ord = batch->lines.common[idx].draw_order; break;
                case CADF_ENTITY_KIND_POINT:        draw_ord = batch->points.common[idx].draw_order; break;
                default: assert(0 && "unexpected entity kind");
            }
            assert(draw_ord == expected_draw_order);
            expected_draw_order++;
            total_read++;
        }
        cadf_read_batch_free(batch);
    }
    assert(total_read == 12);
    cadf_space_reader_free(reader);

    /* IndexedReader AABB query */
    CadfIndexedReader *idx_reader = NULL;
    assert(cadf_indexed_reader_open_path(tmp_path, NULL, &idx_reader) == CADF_OK);
    CadfAabb3 query_box = { { -50.0, -50.0, -50.0 }, { 50.0, 50.0, 50.0 } };
    size_t tile_count = 0;
    assert(cadf_indexed_reader_query_aabb(idx_reader, 0, &query_box, NULL, 0, &tile_count) == CADF_OK);
    assert(tile_count >= 1);
    cadf_indexed_reader_free(idx_reader);

    /* Sidecar export + import round-trip */
    CadfByteBuffer *sidecar = NULL;
    assert(cadf_doc_export_sidecar_bytes(reopened, &sidecar) == CADF_OK);
    assert(cadf_byte_buffer_len(sidecar) > 16);

    CadfDoc *dst = NULL;
    assert(cadf_doc_new(&dst) == CADF_OK);
    assert(cadf_doc_import_sidecar_bytes(dst, cadf_byte_buffer_data(sidecar), cadf_byte_buffer_len(sidecar)) == CADF_OK);
    assert(cadf_doc_custom_entity_count(dst) == 1);
    assert(cadf_doc_extension_record_count(dst) == 1);
    assert(cadf_doc_blob_count(dst) == 1);
    assert(cadf_doc_metadata_property_count(dst) == 1);

    cadf_doc_free(dst);
    cadf_byte_buffer_free(sidecar);
    cadf_doc_free(reopened);
    cadf_doc_free(doc);
}

int main(int argc, char **argv) {
    const char *tmp_path = (argc > 1) ? argv[1] : "/tmp/cadf_ffi_c99_test.cadf";
    test_abi_layout_and_guards();
    test_full_12_entity_roundtrip(tmp_path);
    printf("abi_c99: PASS\n");
    return 0;
}
