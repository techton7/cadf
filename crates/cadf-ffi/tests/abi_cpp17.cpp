#include "cadf.h"

#include <cassert>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <vector>

static_assert(offsetof(CadfLimits, struct_size) == 0, "CadfLimits::struct_size offset");
static_assert(offsetof(CadfLoadOptions, struct_size) == 0, "CadfLoadOptions::struct_size offset");
static_assert(offsetof(CadfSaveOptions, struct_size) == 0, "CadfSaveOptions::struct_size offset");
static_assert(offsetof(CadfMetadata, struct_size) == 0, "CadfMetadata::struct_size offset");
static_assert(sizeof(CadfColor) == 4, "CadfColor size");
static_assert(sizeof(CadfAabb3) == 48, "CadfAabb3 size");

static CadfStrView sv(const char *s) {
    return CadfStrView{reinterpret_cast<const uint8_t *>(s), std::strlen(s)};
}

int main() {
    assert(cadf_abi_version() == CADF_ABI_VERSION);

    // Panic guard in C++17
    assert(cadf_internal_test_panic() == CADF_ERR_PANIC);
    assert(std::strlen(cadf_last_error_message()) > 0);

    // Cancellation token test
    CadfCancelToken *tok = nullptr;
    assert(cadf_cancel_token_new(&tok) == CADF_OK);
    assert(!cadf_cancel_token_is_cancelled(tok));
    assert(cadf_cancel_token_cancel(tok) == CADF_OK);
    assert(cadf_cancel_token_is_cancelled(tok));

    CadfDoc *doc = nullptr;
    assert(cadf_doc_new(&doc) == CADF_OK);

    CadfSaveOptions save_opts{};
    save_opts.struct_size = sizeof(CadfSaveOptions);
    save_opts.codec_id = CADF_CODEC_RAW;
    save_opts.generation = 1;
    save_opts.cancel_token = tok;

    CadfByteBuffer *buf = nullptr;
    assert(cadf_doc_save_buffer(doc, &save_opts, &buf) == CADF_ERR_CANCELLED);
    assert(buf == nullptr);
    cadf_cancel_token_free(tok);

    // Nested blocks topological order: block 2 references block 1 -> leaf-first order [1, 2]
    CadfBlockDefInfo b1{1, sv("Leaf"), {0, 0, 0}, {{0, 0, 0}, {1, 1, 0}}, 10};
    CadfBlockDefInfo b2{2, sv("Parent"), {0, 0, 0}, {{0, 0, 0}, {2, 2, 0}}, 20};
    assert(cadf_doc_upsert_block_def(doc, &b2) == CADF_OK);
    assert(cadf_doc_upsert_block_def(doc, &b1) == CADF_OK);

    CadfCommonProps cp{};
    cp.entity_id = 42;
    cp.draw_order = 0;
    cp.layer_id = 0;
    cp.flags = CADF_ENTITY_FLAG_VISIBLE;
    uint32_t bids[1] = {1};
    double pos[1][3] = {{0, 0, 0}};
    double scl[1][3] = {{1, 1, 1}};
    double rot[1] = {0.0};
    uint16_t rows[1] = {1};
    uint16_t cols[1] = {1};
    double sp[1] = {0.0};
    CadfBlockInsertBatch bi{1, &cp, bids, pos, scl, rot, rows, cols, sp, sp, nullptr, nullptr};
    assert(cadf_doc_push_block_inserts(doc, 20, &bi) == CADF_OK);

    uint32_t topo[4] = {0, 0, 0, 0};
    size_t topo_count = 0;
    assert(cadf_doc_block_topo_order(doc, topo, 4, &topo_count) == CADF_OK);
    assert(topo_count == 2);
    assert(topo[0] == 1);
    assert(topo[1] == 2);

    // Save to buffer and reopen
    save_opts.cancel_token = nullptr;
    assert(cadf_doc_save_buffer(doc, &save_opts, &buf) == CADF_OK);
    assert(buf != nullptr && cadf_byte_buffer_len(buf) > 0);

    CadfDoc *reopened = nullptr;
    assert(cadf_doc_open_buffer(cadf_byte_buffer_data(buf), cadf_byte_buffer_len(buf), nullptr, &reopened) == CADF_OK);
    assert(cadf_doc_block_def_count(reopened) == 2);

    // Sidecar tamper detection (1-bit flip -> CADF_ERR_FORMAT)
    CadfByteBuffer *sc = nullptr;
    assert(cadf_doc_export_sidecar_bytes(reopened, &sc) == CADF_OK);
    std::vector<uint8_t> tampered(cadf_byte_buffer_data(sc), cadf_byte_buffer_data(sc) + cadf_byte_buffer_len(sc));
    tampered.back() ^= 0x01;
    assert(cadf_doc_import_sidecar_bytes(doc, tampered.data(), tampered.size()) == CADF_ERR_FORMAT);

    cadf_byte_buffer_free(sc);
    cadf_doc_free(reopened);
    cadf_byte_buffer_free(buf);
    cadf_doc_free(doc);
    std::printf("abi_cpp17: PASS\n");
    return 0;
}
