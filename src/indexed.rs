//! High-level lazy/partial spatial tile and blob reader ([`IndexedReader`]) for CADF v0.1+.
//!
//! Unlike [`crate::Document::open`], which eagerly decodes every spatial tile, blob, and
//! disposable cache in the container, [`IndexedReader::open_indexed`] reads only lightweight
//! structural metadata (`Strings`, `Metadata`, `Tables`, optional `Extension`, and per-space
//! [`PackedRTree`] indices). Spatial tiles, authoritative blobs, and disposable caches are
//! decoded strictly on demand when requested by viewport queries or explicit chunk loads.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use crate::container::{ChunkKind, ChunkSource, ContainerReader};
use crate::document::{
    decode_tagged_payload, local_tile_slot_from_chunk_id, space_id_from_oversized_tile_chunk_id,
    space_id_from_spatial_index_chunk_id, ChunkProvenance, BLOB_CHUNK_PREFIX, BLOB_MAGIC,
    CHUNK_LOW60_MASK, DISPOSABLE_CHUNK_PREFIX, DISPOSABLE_MAGIC,
};
use crate::error::{Error, Result};
use crate::extensions::{decode_extensions_chunk, CustomEntityEnvelope, ExtensionStore};
use crate::hash::xxh3_64;
use crate::limits::{try_vec_with_capacity, Limits, WorkBudget};
use crate::schema::{Aabb3, Entity};
use crate::spatial::{
    merge_visible_tiles, CombinedSpatialTile, PackedRTree, SpatialTier, SpatialTile,
};
use crate::tables::{CoreTables, LayerId, Metadata, SpaceId, StringPool};

/// High-level lazy/partial reader over a `.cadf` container.
///
/// Eagerly loads only lightweight structural metadata (`Strings`, `Metadata`, `Tables`,
/// `Extension`, and per-space `SpatialIndex` R-trees) while leaving all `SpatialTile`,
/// `Blob`, and `DisposableCache` payloads unread until explicitly queried or loaded.
///
/// Every decoded chunk (eager or lazy) has its [`ChunkProvenance`] recorded in
/// [`IndexedReader::source_provenance`], allowing callers to reuse untouched compressed
/// chunks verbatim on subsequent saves.
#[derive(Debug)]
pub struct IndexedReader<S: ChunkSource> {
    container: ContainerReader<S>,
    strings: StringPool,
    metadata: Metadata,
    tables: CoreTables,
    extensions: ExtensionStore,
    rtrees: BTreeMap<SpaceId, PackedRTree>,
    oversized_tiles: BTreeMap<SpaceId, u64>,
    blob_chunk_ids: BTreeSet<u64>,
    disposable_cache_chunk_ids: BTreeSet<u64>,
    source_provenance: BTreeMap<u64, ChunkProvenance>,
    decode_budget: WorkBudget,
}

impl<S: ChunkSource> IndexedReader<S> {
    /// Opens a `.cadf` container for lazy spatial and blob loading.
    ///
    /// Enforces O(1) dual-slot superblock recovery, TOCTOU length stability, and O(1)
    /// `extensions_required` capability gating via [`ContainerReader::open`]. Eagerly
    /// decodes only `Strings`, `Metadata`, `Tables`, `Extension` (if present), and
    /// per-space `SpatialIndex` ([`PackedRTree`]) chunks. Zero `SpatialTile`, `Blob`, or
    /// `DisposableCache` chunk payloads are read or decompressed during open.
    pub fn open_indexed(source: S, limits: Limits, supported_extensions: &[&str]) -> Result<Self> {
        let mut container = ContainerReader::open(source, limits, supported_extensions)?;
        let active_limits = *container.limits();
        let mut decode_budget = WorkBudget::new(active_limits.max_work_units);
        let chunks = container.toc().chunks.clone();

        let mut strings = StringPool::new();
        let mut metadata = Metadata::default();
        let mut tables = CoreTables::default();
        let mut extensions = ExtensionStore::default();
        let mut rtrees: BTreeMap<SpaceId, PackedRTree> = BTreeMap::new();
        let mut oversized_tiles: BTreeMap<SpaceId, u64> = BTreeMap::new();
        let mut blob_chunk_ids: BTreeSet<u64> = BTreeSet::new();
        let mut disposable_cache_chunk_ids: BTreeSet<u64> = BTreeSet::new();
        let mut source_provenance: BTreeMap<u64, ChunkProvenance> = BTreeMap::new();

        let mut saw_strings = false;
        let mut saw_metadata = false;
        let mut saw_tables = false;
        let mut saw_extensions = false;

        for entry in &chunks {
            match entry.kind {
                ChunkKind::Strings => {
                    if saw_strings {
                        return Err(Error::InvalidData("duplicate Strings chunk in container"));
                    }
                    let payload = container.read_decoded_chunk(entry.chunk_id)?;
                    source_provenance.insert(
                        entry.chunk_id,
                        ChunkProvenance {
                            entry: entry.clone(),
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    strings = StringPool::decode(&payload, &active_limits, &mut decode_budget)?;
                    saw_strings = true;
                }
                ChunkKind::Metadata => {
                    if saw_metadata {
                        return Err(Error::InvalidData("duplicate Metadata chunk in container"));
                    }
                    let payload = container.read_decoded_chunk(entry.chunk_id)?;
                    source_provenance.insert(
                        entry.chunk_id,
                        ChunkProvenance {
                            entry: entry.clone(),
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    metadata = Metadata::decode(&payload, &active_limits, &mut decode_budget)?;
                    saw_metadata = true;
                }
                ChunkKind::Tables => {
                    if saw_tables {
                        return Err(Error::InvalidData("duplicate Tables chunk in container"));
                    }
                    let payload = container.read_decoded_chunk(entry.chunk_id)?;
                    source_provenance.insert(
                        entry.chunk_id,
                        ChunkProvenance {
                            entry: entry.clone(),
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    tables = CoreTables::decode(&payload, &active_limits, &mut decode_budget)?;
                    saw_tables = true;
                }
                ChunkKind::Extension => {
                    if saw_extensions {
                        return Err(Error::InvalidData("duplicate Extension chunk in container"));
                    }
                    let payload = container.read_decoded_chunk(entry.chunk_id)?;
                    source_provenance.insert(
                        entry.chunk_id,
                        ChunkProvenance {
                            entry: entry.clone(),
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    extensions =
                        decode_extensions_chunk(&payload, &active_limits, &mut decode_budget)?;
                    saw_extensions = true;
                }
                ChunkKind::SpatialIndex => {
                    let space_id = space_id_from_spatial_index_chunk_id(entry.chunk_id).ok_or(
                        Error::InvalidData("SpatialIndex chunk_id does not encode a valid SpaceId"),
                    )?;
                    if rtrees.contains_key(&space_id) {
                        return Err(Error::InvalidData("duplicate SpatialIndex chunk for space"));
                    }
                    let payload = container.read_decoded_chunk(entry.chunk_id)?;
                    source_provenance.insert(
                        entry.chunk_id,
                        ChunkProvenance {
                            entry: entry.clone(),
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    let rtree = PackedRTree::decode(&payload, &active_limits, &mut decode_budget)?;
                    rtree.verify_internal_consistency()?;
                    rtrees.insert(space_id, rtree);
                }
                ChunkKind::SpatialTile => {
                    // Never read or decompress tile payloads during open_indexed.
                    if let Some(space_id) = space_id_from_oversized_tile_chunk_id(entry.chunk_id) {
                        oversized_tiles.insert(space_id, entry.chunk_id);
                    }
                }
                ChunkKind::Blob => {
                    // Never read or decompress blob payloads during open_indexed.
                    blob_chunk_ids.insert(entry.chunk_id);
                }
                ChunkKind::DisposableCache => {
                    // Never read or decompress disposable cache payloads during open_indexed.
                    disposable_cache_chunk_ids.insert(entry.chunk_id);
                }
                ChunkKind::Toc | ChunkKind::Unknown(_) => {}
            }
        }

        Ok(Self {
            container,
            strings,
            metadata,
            tables,
            extensions,
            rtrees,
            oversized_tiles,
            blob_chunk_ids,
            disposable_cache_chunk_ids,
            source_provenance,
            decode_budget,
        })
    }

    /// Returns the decoded global UTF-8 [`StringPool`].
    #[must_use]
    pub const fn strings(&self) -> &StringPool {
        &self.strings
    }

    /// Returns the decoded document [`Metadata`].
    #[must_use]
    pub const fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// Returns the decoded [`CoreTables`].
    #[must_use]
    pub const fn tables(&self) -> &CoreTables {
        &self.tables
    }

    /// Returns the decoded [`ExtensionStore`].
    #[must_use]
    pub const fn extensions(&self) -> &ExtensionStore {
        &self.extensions
    }

    /// Returns a shared reference to the underlying [`ContainerReader`].
    #[must_use]
    pub const fn container(&self) -> &ContainerReader<S> {
        &self.container
    }

    /// Consumes this [`IndexedReader`] and returns the underlying [`ContainerReader`].
    #[must_use]
    pub fn into_container(self) -> ContainerReader<S> {
        self.container
    }

    /// Returns all known [`SpaceId`]s indexed in this container in deterministic ascending order.
    #[must_use]
    pub fn space_ids(&self) -> Vec<SpaceId> {
        let mut ids: BTreeSet<SpaceId> = BTreeSet::new();
        ids.extend(self.rtrees.keys().copied());
        ids.extend(self.oversized_tiles.keys().copied());
        for env in &self.extensions.custom_entities {
            ids.insert(env.space_id);
        }
        ids.into_iter().collect()
    }

    /// Returns the [`PackedRTree`] for `space_id`, if a `SpatialIndex` chunk exists for it.
    #[must_use]
    pub fn rtree(&self, space_id: SpaceId) -> Option<&PackedRTree> {
        self.rtrees.get(&space_id)
    }

    /// Returns the TOC-indexed Tier 0 (`Oversized`) tile chunk ID for `space_id`, if present.
    #[must_use]
    pub fn oversized_chunk_id(&self, space_id: SpaceId) -> Option<u64> {
        self.oversized_tiles.get(&space_id).copied()
    }

    /// Returns the TOC-indexed `Blob` chunk IDs discovered during open (without reading them).
    #[must_use]
    pub const fn blob_chunk_ids(&self) -> &BTreeSet<u64> {
        &self.blob_chunk_ids
    }

    /// Returns the TOC-indexed `DisposableCache` chunk IDs discovered during open (without reading them).
    #[must_use]
    pub const fn disposable_cache_chunk_ids(&self) -> &BTreeSet<u64> {
        &self.disposable_cache_chunk_ids
    }

    /// Returns accumulated [`ChunkProvenance`] for all eagerly loaded metadata chunks and
    /// every lazily loaded tile, blob, or cache chunk.
    ///
    /// Callers can copy or pass this provenance map to [`crate::Document::save_reusing_from_source`]
    /// to reuse untouched compressed chunks verbatim.
    #[must_use]
    pub const fn source_provenance(&self) -> &BTreeMap<u64, ChunkProvenance> {
        &self.source_provenance
    }

    /// Queries the deterministic list of spatial tile chunk IDs intersecting `bbox` in `space_id`
    /// with at least one visible layer according to `layer_visible`.
    ///
    /// Performs zero tile payload reads:
    /// - Validates `bbox` is finite and non-inverted (`Error::InvalidData` otherwise).
    /// - Prepends the Tier 0 (`Oversized`) tile chunk ID if one exists in the TOC for `space_id`.
    /// - Appends matching Tier 1 (`LocalHilbert`) tile chunk IDs from the space's [`PackedRTree`],
    ///   skipping subtrees and tiles whose [`crate::LayerSummary`] contains only hidden/frozen layers.
    pub fn query_space_tiles<F>(
        &self,
        space_id: SpaceId,
        bbox: &Aabb3,
        layer_visible: F,
    ) -> Result<Vec<u64>>
    where
        F: Fn(LayerId) -> bool,
    {
        bbox.validate()?;
        let mut out = Vec::new();
        if let Some(&oversized_id) = self.oversized_tiles.get(&space_id) {
            out.push(oversized_id);
        }
        if let Some(rtree) = self.rtrees.get(&space_id) {
            let local_ids = rtree.query_bbox(bbox, &layer_visible)?;
            out.extend(local_ids);
        }
        Ok(out)
    }

    /// Lazily reads, checksum-verifies, decompresses, and decodes a single [`SpatialTile`] chunk.
    ///
    /// Returns [`Error::ChunkNotFound`] if `chunk_id` is absent from the TOC, or
    /// [`Error::InvalidData`] if `chunk_id` is not a [`ChunkKind::SpatialTile`]. Records the
    /// decoded chunk's [`ChunkProvenance`] only after decoding succeeds.
    pub fn load_tile(&mut self, chunk_id: u64) -> Result<SpatialTile> {
        let entry = self
            .container
            .chunk_entry(chunk_id)
            .ok_or(Error::ChunkNotFound(chunk_id))?
            .clone();
        if entry.kind != ChunkKind::SpatialTile {
            return Err(Error::InvalidData("requested chunk is not a SpatialTile"));
        }

        let payload = self.container.read_decoded_chunk(chunk_id)?;
        let limits = *self.container.limits();
        let mut tile = SpatialTile::decode(&payload, &limits, &mut self.decode_budget)?;
        if tile.header.tier == SpatialTier::LocalHilbert {
            if let Some(slot) = local_tile_slot_from_chunk_id(chunk_id, tile.header.space_id) {
                tile.tile_slot = slot;
            }
        }
        self.source_provenance.insert(
            chunk_id,
            ChunkProvenance {
                entry,
                uncompressed_hash: xxh3_64(&payload),
            },
        );
        Ok(tile)
    }

    /// Deterministically resolves the unique spatial tile chunk ID that owns `env`.
    ///
    /// Checks all Tier 1 [`PackedRTree`] leaves for `env.space_id` whose AABB encloses
    /// `env.aabb` and whose [`crate::LayerSummary`] contains `env.layer_id`, breaking ties
    /// by smallest bounding volume/area and then lowest `chunk_id`. Falls back to the
    /// space's Tier 0 (`Oversized`) tile chunk ID if no Tier 1 leaf encloses `env`.
    #[must_use]
    fn custom_entity_owner_chunk_id(&self, env: &CustomEntityEnvelope) -> Option<u64> {
        if let Some(rtree) = self.rtrees.get(&env.space_id) {
            let mut best: Option<(f64, u64)> = None;
            for leaf in rtree.leaves() {
                if aabb_encloses(&leaf.aabb, &env.aabb) && leaf.layer_summary.contains(env.layer_id)
                {
                    let measure = aabb_measure(&leaf.aabb);
                    let replace = match best {
                        None => true,
                        Some((best_measure, best_id)) => match measure.total_cmp(&best_measure) {
                            core::cmp::Ordering::Less => true,
                            core::cmp::Ordering::Equal => leaf.chunk_id < best_id,
                            core::cmp::Ordering::Greater => false,
                        },
                    };
                    if replace {
                        best = Some((measure, leaf.chunk_id));
                    }
                }
            }
            if let Some((_, owner_id)) = best {
                return Some(owner_id);
            }
        }
        self.oversized_tiles.get(&env.space_id).copied()
    }

    /// Lazily loads a single [`SpatialTile`] chunk and pairs its core entities with only those
    /// [`CustomEntityEnvelope`]s from [`IndexedReader::extensions`] deterministically owned by
    /// `chunk_id` (preventing cross-tile leakage between Tier 0 and Tier 1 tiles).
    ///
    /// Updates `header.entity_count` to `entities.len() + custom_entities.len()`.
    pub fn load_combined_tile(&mut self, chunk_id: u64) -> Result<CombinedSpatialTile> {
        let mut tile = self.load_tile(chunk_id)?;
        let mut custom_entities: Vec<CustomEntityEnvelope> = self
            .extensions
            .custom_entities
            .iter()
            .filter(|env| {
                env.space_id == tile.header.space_id
                    && aabb_encloses(&tile.header.aabb, &env.aabb)
                    && self.custom_entity_owner_chunk_id(env) == Some(chunk_id)
            })
            .cloned()
            .collect();
        custom_entities.sort_unstable_by_key(|env| (env.draw_order, env.entity_id));
        let total_count = tile
            .entities
            .len()
            .checked_add(custom_entities.len())
            .ok_or(Error::InvalidData("combined tile entity count overflow"))?;
        tile.header.entity_count = u32::try_from(total_count)
            .map_err(|_| Error::InvalidData("combined tile entity count exceeds u32"))?;
        Ok(CombinedSpatialTile {
            tile_slot: tile.tile_slot,
            header: tile.header,
            entities: tile.entities,
            custom_entities,
        })
    }

    /// Returns all [`CustomEntityEnvelope`]s in `space_id` whose `aabb` intersects `bbox` and
    /// whose `layer_id` satisfies `layer_visible`, sorted ascending by `(draw_order, entity_id)`.
    ///
    /// Performs zero tile payload reads (queries the eagerly loaded [`ExtensionStore`]). Returns
    /// an empty vector if `bbox` is non-finite or inverted.
    #[must_use]
    pub fn custom_entities_in_bbox<F>(
        &self,
        space_id: SpaceId,
        bbox: &Aabb3,
        layer_visible: F,
    ) -> Vec<&CustomEntityEnvelope>
    where
        F: Fn(LayerId) -> bool,
    {
        if bbox.validate().is_err() {
            return Vec::new();
        }
        let mut matches: Vec<&CustomEntityEnvelope> = self
            .extensions
            .custom_entities
            .iter()
            .filter(|env| {
                env.space_id == space_id && env.aabb.intersects(bbox) && layer_visible(env.layer_id)
            })
            .collect();
        matches.sort_unstable_by_key(|env| (env.draw_order, env.entity_id));
        matches
    }

    /// Queries intersecting spatial tiles for `(space_id, bbox, layer_visible)`, lazily decodes
    /// **only** those matching tiles, and merges their entities in exact global
    /// `(draw_order, entity_id)` painter's order via [`merge_visible_tiles`].
    ///
    /// This performs exact tile-level spatial and layer culling and returns all entities
    /// contained in the intersecting tiles (including any Tier 0 `Oversized` tile for `space_id`).
    /// For per-entity bbox and layer filtering on top of tile-level culling, see
    /// [`IndexedReader::query_and_merge_filtered`].
    pub fn query_and_merge<F>(
        &mut self,
        space_id: SpaceId,
        bbox: &Aabb3,
        layer_visible: F,
    ) -> Result<Vec<Entity>>
    where
        F: Fn(LayerId) -> bool,
    {
        let chunk_ids = self.query_space_tiles(space_id, bbox, &layer_visible)?;
        if chunk_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut loaded_tiles = try_vec_with_capacity::<SpatialTile>(chunk_ids.len())?;
        for chunk_id in chunk_ids {
            loaded_tiles.push(self.load_tile(chunk_id)?);
        }
        let slices: Vec<&[Entity]> = loaded_tiles.iter().map(|t| t.entities.as_slice()).collect();
        let merged = merge_visible_tiles(&slices);
        let mut out = try_vec_with_capacity::<Entity>(merged.len())?;
        for entity in merged {
            out.push(entity.clone());
        }
        Ok(out)
    }

    /// Performs [`IndexedReader::query_and_merge`] and additionally filters individual entities
    /// (including Tier 0 `Oversized` entities) by `layer_visible` and context-aware
    /// [`Entity::aabb_with_context`] intersection against `bbox`, preserving exact
    /// `(draw_order, entity_id)` painter's order.
    pub fn query_and_merge_filtered<F>(
        &mut self,
        space_id: SpaceId,
        bbox: &Aabb3,
        layer_visible: F,
    ) -> Result<Vec<Entity>>
    where
        F: Fn(LayerId) -> bool,
    {
        let merged = self.query_and_merge(space_id, bbox, &layer_visible)?;
        let mut filtered = try_vec_with_capacity::<Entity>(merged.len())?;
        for entity in merged {
            if !layer_visible(entity.common.layer_id) {
                continue;
            }
            let entity_aabb = entity.aabb_with_context(&self.tables, &self.strings)?;
            if entity_aabb.intersects(bbox) {
                filtered.push(entity);
            }
        }
        Ok(filtered)
    }

    /// Lazily reads, verifies, decompresses, and unwraps a single authoritative blob payload by
    /// `blob_id` (`RefKind::BlobHash`), recording its [`ChunkProvenance`].
    pub fn load_blob(&mut self, blob_id: u64) -> Result<Vec<u8>> {
        self.load_tagged_chunk(blob_id, ChunkKind::Blob, BLOB_CHUNK_PREFIX, &BLOB_MAGIC)
    }

    /// Lazily reads, verifies, decompresses, and unwraps a single disposable cache payload
    /// (such as a thumbnail or preview) by `cache_id`, recording its [`ChunkProvenance`].
    pub fn load_disposable_cache(&mut self, cache_id: u64) -> Result<Vec<u8>> {
        self.load_tagged_chunk(
            cache_id,
            ChunkKind::DisposableCache,
            DISPOSABLE_CHUNK_PREFIX,
            &DISPOSABLE_MAGIC,
        )
    }

    fn load_tagged_chunk(
        &mut self,
        target_id: u64,
        expected_kind: ChunkKind,
        prefix: u64,
        magic: &[u8; 4],
    ) -> Result<Vec<u8>> {
        let mut low = target_id & CHUNK_LOW60_MASK;
        for _ in 0..4096 {
            let candidate = prefix | low;
            let Some(entry) = self.container.chunk_entry(candidate).cloned() else {
                break;
            };
            if entry.kind == expected_kind {
                let payload = self.container.read_decoded_chunk(candidate)?;
                let (decoded_id, raw) = decode_tagged_payload(candidate, prefix, magic, &payload)?;
                if decoded_id == target_id {
                    self.source_provenance.insert(
                        candidate,
                        ChunkProvenance {
                            entry,
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    return Ok(raw);
                }
            }
            low = low.wrapping_add(1) & CHUNK_LOW60_MASK;
        }

        // Fallback for non-prefixed raw blob/cache chunks keyed directly by chunk_id == target_id.
        if let Some(entry) = self.container.chunk_entry(target_id).cloned() {
            if entry.kind == expected_kind {
                let payload = self.container.read_decoded_chunk(target_id)?;
                let (decoded_id, raw) = decode_tagged_payload(target_id, prefix, magic, &payload)?;
                if decoded_id == target_id {
                    self.source_provenance.insert(
                        target_id,
                        ChunkProvenance {
                            entry,
                            uncompressed_hash: xxh3_64(&payload),
                        },
                    );
                    return Ok(raw);
                }
            }
        }

        Err(Error::ChunkNotFound(
            prefix | (target_id & CHUNK_LOW60_MASK),
        ))
    }
}

#[must_use]
fn aabb_encloses(outer: &Aabb3, inner: &Aabb3) -> bool {
    outer.min[0] <= inner.min[0]
        && outer.min[1] <= inner.min[1]
        && outer.min[2] <= inner.min[2]
        && outer.max[0] >= inner.max[0]
        && outer.max[1] >= inner.max[1]
        && outer.max[2] >= inner.max[2]
}

#[must_use]
fn aabb_measure(aabb: &Aabb3) -> f64 {
    let [dx, dy, dz] = aabb.extent();
    let area = dx * dy;
    if dz > 0.0 {
        area * dz
    } else {
        area
    }
}

#[cfg(feature = "std")]
impl IndexedReader<crate::container::FileSource> {
    /// Opens a `.cadf` container from a filesystem path for lazy spatial and blob loading.
    pub fn open_indexed_path(
        path: impl AsRef<std::path::Path>,
        limits: Limits,
        supported_extensions: &[&str],
    ) -> Result<Self> {
        let source = crate::container::FileSource::open(path)?;
        Self::open_indexed(source, limits, supported_extensions)
    }
}
