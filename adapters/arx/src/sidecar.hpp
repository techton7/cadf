// SPDX-License-Identifier: MIT OR Apache-2.0
// D2 Host-DB Sidecar: RegApp "CADF", per-object XDATA IDs, and ACAD_NOD -> CADF_SIDECAR Xrecord.

#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <vector>

#include "host_headers.hpp"

namespace cadf_arx {

/// Registered application name for CADF XDATA.
inline constexpr const char* kCadfRegAppName = "CADF";

/// Named Objects Dictionary entry key for the CSDC sidecar Xrecord.
inline constexpr const char* kCadfSidecarKey = "CADF_SIDECAR";

/// Maximum byte length of a single DXF/DWG binary chunk (group code 310).
inline constexpr std::size_t kMaxDxfBinaryChunkBytes = 127;

/// Ensures RegApp "CADF" exists in `db`'s `AcDbRegAppTable`.
Acad::ErrorStatus ensure_cadf_regapp(AcDbDatabase* db);

/// Stamps `CADF_EID:<16-hex>` XDATA under RegApp "CADF" on `obj` (must be open for write).
Acad::ErrorStatus stamp_entity_id(AcDbObject* obj, std::uint64_t entity_id);

/// Reads `CADF_EID:<hex>` XDATA from `obj`, if present.
std::optional<std::uint64_t> read_entity_id(const AcDbObject* obj);

/// Stamps `CADF_SID:<8-hex>` XDATA under RegApp "CADF" on a space/layout/block record.
Acad::ErrorStatus stamp_space_id(AcDbObject* obj, std::uint32_t space_id);

/// Reads `CADF_SID:<hex>` XDATA from a space/layout/block record, if present.
std::optional<std::uint32_t> read_space_id(const AcDbObject* obj);

/// Stamps `CADF_LID:<8-hex>` XDATA under RegApp "CADF" on a layer table record.
Acad::ErrorStatus stamp_layer_id(AcDbObject* obj, std::uint32_t layer_id);

/// Reads `CADF_LID:<hex>` XDATA from a layer table record, if present.
std::optional<std::uint32_t> read_layer_id(const AcDbObject* obj);

/// Clears all RegApp "CADF" XDATA from `obj` (must be open for write).
Acad::ErrorStatus clear_cadf_xdata(AcDbObject* obj);

/// Removes any existing `CADF_SIDECAR` Xrecord from `db`'s Named Objects Dictionary.
Acad::ErrorStatus clear_sidecar_xrecord(AcDbDatabase* db);

/// Writes an opaque `CSDC` byte buffer into `ACAD_NOD -> CADF_SIDECAR` Xrecord,
/// split into ordered `AcDb::kDxfBinaryChunk` (`310`) groups of `<= 127` bytes each.
Acad::ErrorStatus write_sidecar_xrecord(AcDbDatabase* db,
                                        const std::uint8_t* data,
                                        std::size_t len,
                                        std::string& err);

/// Reads and reassembles `ACAD_NOD -> CADF_SIDECAR` `310` binary chunks into `out_bytes`.
/// Returns `true` if the Xrecord existed (even if empty), `false` if absent.
bool read_sidecar_xrecord(AcDbDatabase* db,
                          std::vector<std::uint8_t>& out_bytes,
                          std::string& err);

}  // namespace cadf_arx
