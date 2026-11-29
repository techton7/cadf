//! 2-Tier Hilbert spatial partitioning, layer bitmask summaries, Packed Hilbert R-tree,
//! and deterministic K-way draw-order merge for CADF v0.1.

use alloc::collections::{BTreeMap, BTreeSet, BinaryHeap};
use alloc::vec::Vec;
use core::cmp::Reverse;

use crate::error::{Error, Result};
use crate::extensions::CustomEntityEnvelope;
use crate::hash::xxh3_64;
use crate::limits::{try_u64_to_usize, try_vec_with_capacity, Limits, WorkBudget};
use crate::schema::{
    decode_tile_entities, encode_tile_entities, encode_tile_entity_refs, floor_f64, max_f64,
    sqrt_f64, Aabb3, Entity, EntityId,
};
use crate::tables::{
    validate_finite_f64, validate_finite_point3, CoreTables, LayerId, SpaceId, StringPool,
};

/// Four-byte magic prefix for an encoded [`SpatialTileHeader`].
pub const SPATIAL_TILE_MAGIC: [u8; 4] = *b"CSPT";

/// Four-byte magic prefix for an encoded [`PackedRTree`].
pub const RTREE_MAGIC: [u8; 4] = *b"CRTR";

/// Wire schema version for spatial tiles and Packed Hilbert R-trees.
pub const SPATIAL_SCHEMA_VERSION: u16 = 1;

/// Default target number of entities per Tier 1 local Hilbert tile.
pub const DEFAULT_TARGET_TILE_ENTITIES: usize = 2048;

/// Default maximum number of entities in a single stable Hilbert bucket before sub-bucketing (`4096`).
pub const DEFAULT_MAX_TILE_ENTITIES: usize = DEFAULT_TARGET_TILE_ENTITIES * 2;

/// Default oversized entity diagonal multiplier relative to target tile extent (`2.0x`).
pub const DEFAULT_OVERSIZED_MULTIPLIER: f64 = 2.0;

/// Maximum per-space Tier 1 `tile_slot` count (`0..0x00FF_FFFD`, staying inside the 24-bit per-space namespace).
pub(crate) const MAX_LOCAL_TILE_SLOTS: u32 = 0x00FF_FFFD;

/// Upper bound of primary Hilbert slots (`2^20` cells x `8` sub-slots = `0x0080_0000`).
const PRIMARY_SLOT_LIMIT: u32 = 1 << 23;

/// Number of deterministic overflow slots (`[0x0080_0000 .. 0x00FF_FFFD)`).
const OVERFLOW_SLOT_COUNT: u32 = MAX_LOCAL_TILE_SLOTS - PRIMARY_SLOT_LIMIT;

/// Fixed branching factor for [`PackedRTree`].
pub const RTREE_BRANCHING_FACTOR: usize = 16;

/// Maximum number of overflow layer IDs permitted in a single [`LayerSummary`].
const MAX_LAYER_OVERFLOW: usize = 65_536;

/// Maximum number of nodes permitted in a single [`PackedRTree`].
const MAX_RTREE_NODES: usize = 2_000_000;

/// Spatial partitioning tier for a space tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpatialTier {
    /// Tier 0: oversized or unbounded entities that must not bloat Tier 1 leaf MBRs (`0`).
    Oversized,
    /// Tier 1: local entities clustered by 2D Hilbert curve key (`1`).
    LocalHilbert,
}

impl SpatialTier {
    /// Converts this [`SpatialTier`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Oversized => 0,
            Self::LocalHilbert => 1,
        }
    }

    /// Decodes a wire `u8` tag into a [`SpatialTier`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Oversized),
            1 => Ok(Self::LocalHilbert),
            _ => Err(Error::InvalidData("invalid spatial tier tag")),
        }
    }
}

/// Compact set of [`LayerId`]s present in a spatial tile or R-tree node.
///
/// Stores layer IDs `0..256` in a 256-bit `[u64; 4]` bitmask and any `layer_id >= 256`
/// in a sorted, deduplicated `Vec<u32>` overflow list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LayerSummary {
    /// 256-bit bitmask covering `LayerId(0)..=LayerId(255)`.
    pub mask: [u64; 4],
    /// Sorted, deduplicated overflow list for `layer_id >= 256`.
    pub overflow: Vec<u32>,
}

impl LayerSummary {
    /// Creates an empty [`LayerSummary`].
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            mask: [0; 4],
            overflow: Vec::new(),
        }
    }

    /// Inserts `layer_id` into this summary.
    pub fn insert(&mut self, layer_id: LayerId) {
        let id = layer_id.0;
        if id < 256 {
            let word = (id / 64) as usize;
            let bit = id % 64;
            self.mask[word] |= 1u64 << bit;
        } else if let Err(pos) = self.overflow.binary_search(&id) {
            self.overflow.insert(pos, id);
        }
    }

    /// Returns `true` if `layer_id` is recorded in this summary.
    #[must_use]
    pub fn contains(&self, layer_id: LayerId) -> bool {
        let id = layer_id.0;
        if id < 256 {
            let word = (id / 64) as usize;
            let bit = id % 64;
            (self.mask[word] & (1u64 << bit)) != 0
        } else {
            self.overflow.binary_search(&id).is_ok()
        }
    }

    /// Returns `true` if no layer IDs are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mask == [0; 4] && self.overflow.is_empty()
    }

    /// Returns the union of `self` and `other`.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mask = [
            self.mask[0] | other.mask[0],
            self.mask[1] | other.mask[1],
            self.mask[2] | other.mask[2],
            self.mask[3] | other.mask[3],
        ];
        let mut overflow = Vec::with_capacity(self.overflow.len() + other.overflow.len());
        let mut i = 0;
        let mut j = 0;
        while i < self.overflow.len() && j < other.overflow.len() {
            let a = self.overflow[i];
            let b = other.overflow[j];
            if a < b {
                overflow.push(a);
                i += 1;
            } else if b < a {
                overflow.push(b);
                j += 1;
            } else {
                overflow.push(a);
                i += 1;
                j += 1;
            }
        }
        overflow.extend_from_slice(&self.overflow[i..]);
        overflow.extend_from_slice(&other.overflow[j..]);
        Self { mask, overflow }
    }

    /// Returns `true` if at least one layer present in this summary satisfies `is_visible`.
    #[must_use]
    pub fn intersects_visible(&self, is_visible: impl Fn(LayerId) -> bool) -> bool {
        for (word_idx, &word_val) in self.mask.iter().enumerate() {
            let mut bits = word_val;
            while bits != 0 {
                let tz = bits.trailing_zeros();
                let id = (word_idx as u32) * 64 + tz;
                if is_visible(LayerId(id)) {
                    return true;
                }
                bits &= bits - 1;
            }
        }
        for &id in &self.overflow {
            if is_visible(LayerId(id)) {
                return true;
            }
        }
        false
    }

    /// Encodes this [`LayerSummary`] into a byte vector.
    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<()> {
        for word in self.mask {
            out.extend_from_slice(&word.to_le_bytes());
        }
        let count = u32::try_from(self.overflow.len())
            .map_err(|_| Error::InvalidData("layer summary overflow exceeds u32"))?;
        out.extend_from_slice(&count.to_le_bytes());
        for &id in &self.overflow {
            out.extend_from_slice(&id.to_le_bytes());
        }
        Ok(())
    }

    /// Decodes a [`LayerSummary`] from a cursor with sortedness and DoS checks.
    fn decode_from(cursor: &mut SpatialCursor<'_>, budget: &mut WorkBudget) -> Result<Self> {
        let mask = [
            cursor.read_u64()?,
            cursor.read_u64()?,
            cursor.read_u64()?,
            cursor.read_u64()?,
        ];
        let count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if count > MAX_LAYER_OVERFLOW {
            return Err(Error::BudgetExceeded {
                resource: "layer_summary_overflow",
                limit: MAX_LAYER_OVERFLOW as u64,
                requested: count as u64,
            });
        }
        budget.pay(count as u64)?;
        let mut overflow = try_vec_with_capacity::<u32>(count)?;
        let mut prev: Option<u32> = None;
        for _ in 0..count {
            let id = cursor.read_u32()?;
            if id < 256 {
                return Err(Error::InvalidData(
                    "layer summary overflow contains id < 256",
                ));
            }
            if let Some(p) = prev {
                if id <= p {
                    return Err(Error::InvalidData(
                        "layer summary overflow must be strictly ascending",
                    ));
                }
            }
            prev = Some(id);
            overflow.push(id);
        }
        Ok(Self { mask, overflow })
    }
}

/// Metadata header describing a single space-scoped spatial tile.
#[derive(Debug, Clone, PartialEq)]
pub struct SpatialTileHeader {
    /// Owning drawing space identifier.
    pub space_id: SpaceId,
    /// Partition tier (`Oversized` or `LocalHilbert`).
    pub tier: SpatialTier,
    /// Number of entities stored in this tile.
    pub entity_count: u32,
    /// World-space 3D axis-aligned bounding box of all entities in this tile.
    pub aabb: Aabb3,
    /// Relative-to-center origin in world `f64` strictly for caller GPU `f32` rebasing.
    ///
    /// Stored entity coordinates remain exact IEEE-754 world `f64` values.
    pub rtc_origin: [f64; 3],
    /// Summary of layers present in this tile for fast frozen/hidden layer skipping.
    pub layer_summary: LayerSummary,
}

impl SpatialTileHeader {
    /// Validates finite bounds and `rtc_origin`.
    pub fn validate(&self) -> Result<()> {
        self.aabb.validate()?;
        validate_finite_point3(self.rtc_origin, "spatial_tile.rtc_origin")?;
        Ok(())
    }

    /// Encodes this [`SpatialTileHeader`] into deterministic little-endian bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = Vec::new();
        self.encode_into(&mut out)?;
        Ok(out)
    }

    fn encode_into(&self, out: &mut Vec<u8>) -> Result<()> {
        self.validate()?;
        out.extend_from_slice(&SPATIAL_TILE_MAGIC);
        out.extend_from_slice(&SPATIAL_SCHEMA_VERSION.to_le_bytes());
        out.push(self.tier.to_u8());
        out.push(0u8); // reserved
        out.extend_from_slice(&self.space_id.0.to_le_bytes());
        out.extend_from_slice(&self.entity_count.to_le_bytes());
        for v in self.aabb.min {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.aabb.max {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.rtc_origin {
            out.extend_from_slice(&v.to_le_bytes());
        }
        self.layer_summary.encode_into(out)?;
        Ok(())
    }

    /// Decodes a [`SpatialTileHeader`] from binary bytes.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: limits.max_chunk_uncompressed_len,
                requested: bytes.len() as u64,
            });
        }
        let mut cursor = SpatialCursor::new(bytes);
        let header = Self::decode_from(&mut cursor, budget)?;
        if cursor.remaining() != 0 {
            return Err(Error::InvalidData(
                "unexpected trailing bytes in SpatialTileHeader",
            ));
        }
        Ok(header)
    }

    fn decode_from(cursor: &mut SpatialCursor<'_>, budget: &mut WorkBudget) -> Result<Self> {
        if cursor.read_exact::<4>()? != SPATIAL_TILE_MAGIC {
            return Err(Error::InvalidData("invalid spatial tile header magic"));
        }
        if cursor.read_u16()? != SPATIAL_SCHEMA_VERSION {
            return Err(Error::InvalidData("unsupported spatial tile version"));
        }
        let tier = SpatialTier::from_u8(cursor.read_u8()?)?;
        let _reserved = cursor.read_u8()?;
        let space_id = SpaceId(cursor.read_u32()?);
        let entity_count = cursor.read_u32()?;
        let min = cursor.read_finite_point3("spatial_tile.aabb.min")?;
        let max = cursor.read_finite_point3("spatial_tile.aabb.max")?;
        let aabb = Aabb3::new(min, max)?;
        let rtc_origin = cursor.read_finite_point3("spatial_tile.rtc_origin")?;
        let layer_summary = LayerSummary::decode_from(cursor, budget)?;
        Ok(Self {
            space_id,
            tier,
            entity_count,
            aabb,
            rtc_origin,
            layer_summary,
        })
    }
}

/// Complete space-scoped spatial tile pairing its header and draw-order-sorted entities.
#[derive(Debug, Clone, PartialEq)]
pub struct SpatialTile {
    /// Stable per-space tile slot (`0..0x00FF_FFFD`) used to derive deterministic chunk IDs
    /// via [`crate::document::local_tile_chunk_id`]. Not encoded in the tile wire payload.
    pub tile_slot: u32,
    /// Tile spatial and layer metadata header.
    pub header: SpatialTileHeader,
    /// Entities sorted ascending by `(draw_order, entity_id)`.
    pub entities: Vec<Entity>,
}

impl SpatialTile {
    /// Encodes both header and SoA entity payload into one binary chunk buffer.
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.entities.len() != self.header.entity_count as usize {
            return Err(Error::InvalidData(
                "spatial tile header entity_count does not match entities length",
            ));
        }
        let mut out = Vec::new();
        self.header.encode_into(&mut out)?;
        let body = encode_tile_entities(&self.entities)?;
        let body_len = u32::try_from(body.len())
            .map_err(|_| Error::InvalidData("spatial tile body exceeds u32"))?;
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub(crate) fn encode_refs(header: &SpatialTileHeader, entities: &[&Entity]) -> Result<Vec<u8>> {
        if entities.len() != header.entity_count as usize {
            return Err(Error::InvalidData(
                "spatial tile header entity_count does not match entities length",
            ));
        }
        let mut out = Vec::new();
        header.encode_into(&mut out)?;
        let body = encode_tile_entity_refs(entities)?;
        let body_len = u32::try_from(body.len())
            .map_err(|_| Error::InvalidData("spatial tile body exceeds u32"))?;
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decodes a complete [`SpatialTile`] from a binary chunk buffer.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: limits.max_chunk_uncompressed_len,
                requested: bytes.len() as u64,
            });
        }
        let mut cursor = SpatialCursor::new(bytes);
        let header = SpatialTileHeader::decode_from(&mut cursor, budget)?;
        let body_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        let body = cursor.read_slice(body_len)?;
        if cursor.remaining() != 0 {
            return Err(Error::InvalidData(
                "unexpected trailing bytes in SpatialTile",
            ));
        }
        let entities = decode_tile_entities(body, limits, budget)?;
        if entities.len() != header.entity_count as usize {
            return Err(Error::InvalidData(
                "decoded entity count does not match SpatialTileHeader",
            ));
        }
        Ok(Self {
            tile_slot: 0,
            header,
            entities,
        })
    }
}

/// Configuration for [`partition_space_entities`] and [`partition_space_with_custom_entities`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartitionConfig {
    /// Target number of entities per Tier 1 local Hilbert tile (default: `2048`).
    pub target_tile_entities: usize,
    /// Diagonal multiplier above `tile_extent` routing entities into Tier 0 (`Oversized`) (default: `2.0`).
    pub oversized_diagonal_multiplier: f64,
    /// Optional explicit tile extent in world units; when `None`, derived robustly from local entity distribution.
    pub explicit_tile_extent: Option<f64>,
    /// Optional explicit world-space grid cell size for stable Hilbert prefix bucketing.
    /// When `None`, automatically snapped to a power of 2 derived from the space extent.
    pub stable_cell_size: Option<f64>,
    /// Maximum entities allowed in a single stable grid bucket before deterministic sub-bucketing
    /// splits it (default: `2 * DEFAULT_TARGET_TILE_ENTITIES`).
    pub max_tile_entities: usize,
}

impl Default for PartitionConfig {
    fn default() -> Self {
        Self {
            target_tile_entities: DEFAULT_TARGET_TILE_ENTITIES,
            oversized_diagonal_multiplier: DEFAULT_OVERSIZED_MULTIPLIER,
            explicit_tile_extent: None,
            stable_cell_size: None,
            max_tile_entities: DEFAULT_MAX_TILE_ENTITIES,
        }
    }
}

/// Result of 2-tier spatial partitioning for a single drawing space.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionedSpace {
    /// Optional Tier 0 tile holding oversized/spanning entities sorted by `(draw_order, entity_id)`.
    pub oversized: Option<SpatialTile>,
    /// Tier 1 Hilbert-clustered local tiles sorted by `tile_slot`, each sorted internally by `(draw_order, entity_id)`.
    pub local_tiles: Vec<SpatialTile>,
}

impl PartitionedSpace {
    /// Builds a [`PackedRTree`] over all Tier 1 `local_tiles`, assigning chunk IDs
    /// `base_chunk_id + tile.tile_slot`.
    pub fn build_rtree(&self, base_chunk_id: u64) -> Result<PackedRTree> {
        let mut leaves = try_vec_with_capacity::<RTreeLeafEntry>(self.local_tiles.len())?;
        for tile in &self.local_tiles {
            let chunk_id = base_chunk_id
                .checked_add(u64::from(tile.tile_slot))
                .ok_or(Error::InvalidData("rtree chunk_id overflow"))?;
            leaves.push(RTreeLeafEntry {
                chunk_id,
                aabb: tile.header.aabb,
                layer_summary: tile.header.layer_summary.clone(),
            });
        }
        PackedRTree::build(&leaves)
    }
}

/// Partitions a space's entities into Tier 0 (`Oversized`) and Tier 1 (`LocalHilbert`) tiles.
///
/// Guarantees:
/// - Entities whose AABB diagonal exceeds `oversized_diagonal_multiplier * tile_extent` are placed
///   in Tier 0 without geometric splitting, preventing giant entities from bloating Tier 1 MBRs.
/// - Remaining local entities are grouped into stable power-of-2 Hilbert grid buckets with
///   deterministic `tile_slot` assignments so localized edits do not shift unrelated tile IDs.
/// - Entities inside **every** tile (Tier 0 and Tier 1) are sorted ascending by `(draw_order, entity_id)`.
pub fn partition_space_entities(
    space_id: SpaceId,
    entities: Vec<Entity>,
    config: &PartitionConfig,
) -> Result<PartitionedSpace> {
    partition_space_entities_inner(space_id, entities, None, config)
}

/// Partitions a space's entities using [`CoreTables`] and [`StringPool`] context so
/// [`crate::schema::EntityGeometry::BlockInsert`] and [`crate::schema::EntityGeometry::Text`]
/// AABBs reflect their full transformed extents.
pub fn partition_space_entities_with_context(
    space_id: SpaceId,
    entities: Vec<Entity>,
    tables: &CoreTables,
    strings: &StringPool,
    config: &PartitionConfig,
) -> Result<PartitionedSpace> {
    partition_space_entities_inner(space_id, entities, Some((tables, strings)), config)
}

fn partition_space_entities_inner(
    space_id: SpaceId,
    entities: Vec<Entity>,
    context: Option<(&CoreTables, &StringPool)>,
    config: &PartitionConfig,
) -> Result<PartitionedSpace> {
    validate_partition_config(config)?;

    if entities.is_empty() {
        return Ok(PartitionedSpace {
            oversized: None,
            local_tiles: Vec::new(),
        });
    }

    // Validate all entities and compute their AABBs and diagonals once.
    let mut items = try_vec_with_capacity::<(Entity, Aabb3, f64)>(entities.len())?;
    let mut diagonals = try_vec_with_capacity::<f64>(entities.len())?;
    for entity in entities {
        let aabb = match context {
            Some((tables, strings)) => entity.aabb_with_context(tables, strings)?,
            None => entity.aabb()?,
        };
        let diag = aabb.diagonal();
        validate_finite_f64(diag, "entity.aabb.diagonal")?;
        diagonals.push(diag);
        items.push((entity, aabb, diag));
    }

    let tile_extent = compute_tile_extent(&items, &mut diagonals, config);
    let oversized_threshold = config.oversized_diagonal_multiplier * tile_extent;

    let mut oversized_items: Vec<(Entity, Aabb3)> = Vec::new();
    let mut local_items: Vec<(Entity, Aabb3)> = Vec::new();

    for (entity, aabb, diag) in items {
        if oversized_threshold > 0.0 && diag > oversized_threshold {
            oversized_items.push((entity, aabb));
        } else {
            local_items.push((entity, aabb));
        }
    }

    // Build Tier 0 tile if any oversized entities exist.
    let oversized = if oversized_items.is_empty() {
        None
    } else {
        Some(build_tile(
            space_id,
            SpatialTier::Oversized,
            0,
            oversized_items,
        )?)
    };

    // Build Tier 1 stable Hilbert-bucketed tiles.
    let mut local_tiles = Vec::new();
    if !local_items.is_empty() {
        let cell_size = resolve_stable_cell_size(tile_extent, config);
        let buckets = bucket_local_items(local_items, cell_size, config, |e: &Entity| {
            e.common.entity_id
        })?;
        for (tile_slot, batch) in buckets {
            local_tiles.push(build_tile(
                space_id,
                SpatialTier::LocalHilbert,
                tile_slot,
                batch,
            )?);
        }
    }

    Ok(PartitionedSpace {
        oversized,
        local_tiles,
    })
}

fn build_tile(
    space_id: SpaceId,
    tier: SpatialTier,
    tile_slot: u32,
    mut items: Vec<(Entity, Aabb3)>,
) -> Result<SpatialTile> {
    // Mandatory intra-tile sort by (draw_order, entity_id) ascending.
    items.sort_unstable_by_key(|(e, _)| (e.common.draw_order, e.common.entity_id));

    let mut aabb = items[0].1;
    let mut layer_summary = LayerSummary::empty();
    let mut entities = try_vec_with_capacity::<Entity>(items.len())?;

    for (entity, item_aabb) in items {
        aabb = aabb.union(&item_aabb);
        layer_summary.insert(entity.common.layer_id);
        entities.push(entity);
    }

    let rtc_origin = aabb.centroid();
    validate_finite_point3(rtc_origin, "spatial_tile.rtc_origin")?;
    let entity_count = u32::try_from(entities.len())
        .map_err(|_| Error::InvalidData("tile entity count exceeds u32"))?;

    Ok(SpatialTile {
        tile_slot,
        header: SpatialTileHeader {
            space_id,
            tier,
            entity_count,
            aabb,
            rtc_origin,
            layer_summary,
        },
        entities,
    })
}

/// Space-scoped spatial tile containing both core [`Entity`] items and [`CustomEntityEnvelope`]s.
///
/// The [`SpatialTileHeader`] reflects the combined AABB, `rtc_origin`, `entity_count`,
/// and [`LayerSummary`] across both core and custom entities so R-tree queries and
/// frozen/hidden layer skipping remain accurate when custom entities are transformed.
#[derive(Debug, Clone, PartialEq)]
pub struct CombinedSpatialTile {
    /// Stable per-space tile slot (`0..0x00FF_FFFD`) used to derive deterministic chunk IDs.
    pub tile_slot: u32,
    /// Tile spatial and layer metadata header covering both core and custom entities.
    pub header: SpatialTileHeader,
    /// Core entities in this tile, sorted ascending by `(draw_order, entity_id)`.
    pub entities: Vec<Entity>,
    /// Custom entity envelopes in this tile, sorted ascending by `(draw_order, entity_id)`.
    pub custom_entities: Vec<CustomEntityEnvelope>,
}

/// Result of 2-tier spatial partitioning over both core entities and [`CustomEntityEnvelope`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionedSpaceWithCustom {
    /// Optional Tier 0 tile holding oversized core and custom entities.
    pub oversized: Option<CombinedSpatialTile>,
    /// Tier 1 stable Hilbert-bucketed local tiles sorted ascending by `tile_slot`.
    pub local_tiles: Vec<CombinedSpatialTile>,
}

impl PartitionedSpaceWithCustom {
    /// Builds a [`PackedRTree`] over all Tier 1 `local_tiles`, assigning chunk IDs
    /// `base_chunk_id + tile.tile_slot`.
    pub fn build_rtree(&self, base_chunk_id: u64) -> Result<PackedRTree> {
        let mut leaves = try_vec_with_capacity::<RTreeLeafEntry>(self.local_tiles.len())?;
        for tile in &self.local_tiles {
            let chunk_id = base_chunk_id
                .checked_add(u64::from(tile.tile_slot))
                .ok_or(Error::InvalidData("rtree chunk_id overflow"))?;
            leaves.push(RTreeLeafEntry {
                chunk_id,
                aabb: tile.header.aabb,
                layer_summary: tile.header.layer_summary.clone(),
            });
        }
        PackedRTree::build(&leaves)
    }
}

enum CombinedItem {
    Core(Entity),
    Custom(CustomEntityEnvelope),
}

impl CombinedItem {
    const fn draw_order(&self) -> u32 {
        match self {
            Self::Core(e) => e.common.draw_order,
            Self::Custom(c) => c.draw_order,
        }
    }

    const fn entity_id(&self) -> EntityId {
        match self {
            Self::Core(e) => e.common.entity_id,
            Self::Custom(c) => c.entity_id,
        }
    }

    const fn layer_id(&self) -> LayerId {
        match self {
            Self::Core(e) => e.common.layer_id,
            Self::Custom(c) => c.layer_id,
        }
    }
}

/// Partitions a space's live core [`Entity`] items together with live [`CustomEntityEnvelope`]s
/// belonging to `space_id` into Tier 0 (`Oversized`) and Tier 1 (`LocalHilbert`) tiles.
///
/// Envelopes whose `space_id` does not match `space_id` are ignored. Matching envelopes
/// contribute their current `aabb`, `draw_order`, and `layer_id` to tile AABBs, layer summaries,
/// and the resulting [`PackedRTree`], ensuring that transforming a [`CustomEntityEnvelope`]
/// moves it to its new R-tree AABB and out of its old AABB on re-save.
pub fn partition_space_with_custom_entities(
    space_id: SpaceId,
    entities: Vec<Entity>,
    custom_entities: Vec<CustomEntityEnvelope>,
    config: &PartitionConfig,
) -> Result<PartitionedSpaceWithCustom> {
    partition_space_with_custom_entities_inner(space_id, entities, custom_entities, None, config)
}

/// Partitions a space's live core [`Entity`] items and [`CustomEntityEnvelope`]s using
/// [`CoreTables`] and [`StringPool`] context for accurate [`crate::schema::EntityGeometry::BlockInsert`]
/// and [`crate::schema::EntityGeometry::Text`] bounds.
pub fn partition_space_with_custom_entities_with_context(
    space_id: SpaceId,
    entities: Vec<Entity>,
    custom_entities: Vec<CustomEntityEnvelope>,
    tables: &CoreTables,
    strings: &StringPool,
    config: &PartitionConfig,
) -> Result<PartitionedSpaceWithCustom> {
    partition_space_with_custom_entities_inner(
        space_id,
        entities,
        custom_entities,
        Some((tables, strings)),
        config,
    )
}

fn partition_space_with_custom_entities_inner(
    space_id: SpaceId,
    entities: Vec<Entity>,
    custom_entities: Vec<CustomEntityEnvelope>,
    context: Option<(&CoreTables, &StringPool)>,
    config: &PartitionConfig,
) -> Result<PartitionedSpaceWithCustom> {
    validate_partition_config(config)?;

    let matching_custom: Vec<CustomEntityEnvelope> = custom_entities
        .into_iter()
        .filter(|env| env.space_id == space_id)
        .collect();

    let total_len =
        entities
            .len()
            .checked_add(matching_custom.len())
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
    if total_len == 0 {
        return Ok(PartitionedSpaceWithCustom {
            oversized: None,
            local_tiles: Vec::new(),
        });
    }

    let mut items = try_vec_with_capacity::<(CombinedItem, Aabb3, f64)>(total_len)?;
    let mut diagonals = try_vec_with_capacity::<f64>(total_len)?;

    for entity in entities {
        let aabb = match context {
            Some((tables, strings)) => entity.aabb_with_context(tables, strings)?,
            None => entity.aabb()?,
        };
        let diag = aabb.diagonal();
        validate_finite_f64(diag, "entity.aabb.diagonal")?;
        diagonals.push(diag);
        items.push((CombinedItem::Core(entity), aabb, diag));
    }
    for env in matching_custom {
        env.validate()?;
        let aabb = env.aabb;
        let diag = aabb.diagonal();
        validate_finite_f64(diag, "custom_entity.aabb.diagonal")?;
        diagonals.push(diag);
        items.push((CombinedItem::Custom(env), aabb, diag));
    }

    let tile_extent = compute_tile_extent(&items, &mut diagonals, config);
    let oversized_threshold = config.oversized_diagonal_multiplier * tile_extent;

    let mut oversized_items: Vec<(CombinedItem, Aabb3)> = Vec::new();
    let mut local_items: Vec<(CombinedItem, Aabb3)> = Vec::new();

    for (item, aabb, diag) in items {
        if oversized_threshold > 0.0 && diag > oversized_threshold {
            oversized_items.push((item, aabb));
        } else {
            local_items.push((item, aabb));
        }
    }

    let oversized = if oversized_items.is_empty() {
        None
    } else {
        Some(build_combined_tile(
            space_id,
            SpatialTier::Oversized,
            0,
            oversized_items,
        )?)
    };

    let mut local_tiles = Vec::new();
    if !local_items.is_empty() {
        let cell_size = resolve_stable_cell_size(tile_extent, config);
        let buckets = bucket_local_items(local_items, cell_size, config, |item: &CombinedItem| {
            item.entity_id()
        })?;
        for (tile_slot, batch) in buckets {
            local_tiles.push(build_combined_tile(
                space_id,
                SpatialTier::LocalHilbert,
                tile_slot,
                batch,
            )?);
        }
    }

    Ok(PartitionedSpaceWithCustom {
        oversized,
        local_tiles,
    })
}

fn build_combined_tile(
    space_id: SpaceId,
    tier: SpatialTier,
    tile_slot: u32,
    mut items: Vec<(CombinedItem, Aabb3)>,
) -> Result<CombinedSpatialTile> {
    items.sort_unstable_by_key(|(item, _)| (item.draw_order(), item.entity_id()));

    let mut aabb = items[0].1;
    let mut layer_summary = LayerSummary::empty();
    let mut entities = Vec::new();
    let mut custom_entities = Vec::new();

    for (item, item_aabb) in items {
        aabb = aabb.union(&item_aabb);
        layer_summary.insert(item.layer_id());
        match item {
            CombinedItem::Core(e) => entities.push(e),
            CombinedItem::Custom(c) => custom_entities.push(c),
        }
    }

    let rtc_origin = aabb.centroid();
    validate_finite_point3(rtc_origin, "spatial_tile.rtc_origin")?;
    let total_count = entities
        .len()
        .checked_add(custom_entities.len())
        .ok_or(Error::InvalidData("tile entity count overflow"))?;
    let entity_count = u32::try_from(total_count)
        .map_err(|_| Error::InvalidData("tile entity count exceeds u32"))?;

    Ok(CombinedSpatialTile {
        tile_slot,
        header: SpatialTileHeader {
            space_id,
            tier,
            entity_count,
            aabb,
            rtc_origin,
            layer_summary,
        },
        entities,
        custom_entities,
    })
}

pub(crate) struct CombinedSpatialTileRef<'a> {
    pub(crate) tile_slot: u32,
    pub(crate) header: SpatialTileHeader,
    pub(crate) entities: Vec<&'a Entity>,
}

pub(crate) struct PartitionedSpaceRefs<'a> {
    pub(crate) oversized: Option<CombinedSpatialTileRef<'a>>,
    pub(crate) local_tiles: Vec<CombinedSpatialTileRef<'a>>,
}

impl PartitionedSpaceRefs<'_> {
    pub(crate) fn build_rtree(&self, base_chunk_id: u64) -> Result<PackedRTree> {
        let mut leaves = try_vec_with_capacity::<RTreeLeafEntry>(self.local_tiles.len())?;
        for tile in &self.local_tiles {
            let chunk_id = base_chunk_id
                .checked_add(u64::from(tile.tile_slot))
                .ok_or(Error::InvalidData("rtree chunk_id overflow"))?;
            leaves.push(RTreeLeafEntry {
                chunk_id,
                aabb: tile.header.aabb,
                layer_summary: tile.header.layer_summary.clone(),
            });
        }
        PackedRTree::build(&leaves)
    }
}

enum CombinedItemRef<'a> {
    Core(&'a Entity),
    Custom(&'a CustomEntityEnvelope),
}

impl CombinedItemRef<'_> {
    const fn draw_order(&self) -> u32 {
        match self {
            Self::Core(e) => e.common.draw_order,
            Self::Custom(c) => c.draw_order,
        }
    }

    const fn entity_id(&self) -> EntityId {
        match self {
            Self::Core(e) => e.common.entity_id,
            Self::Custom(c) => c.entity_id,
        }
    }

    const fn layer_id(&self) -> LayerId {
        match self {
            Self::Core(e) => e.common.layer_id,
            Self::Custom(c) => c.layer_id,
        }
    }
}

pub(crate) fn partition_space_refs_with_context<'a>(
    space_id: SpaceId,
    entities: &'a [Entity],
    custom_entities: &'a [CustomEntityEnvelope],
    tables: &CoreTables,
    strings: &StringPool,
    config: &PartitionConfig,
) -> Result<PartitionedSpaceRefs<'a>> {
    validate_partition_config(config)?;

    let matching_custom_count = custom_entities
        .iter()
        .filter(|env| env.space_id == space_id)
        .count();

    let total_len =
        entities
            .len()
            .checked_add(matching_custom_count)
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
    if total_len == 0 {
        return Ok(PartitionedSpaceRefs {
            oversized: None,
            local_tiles: Vec::new(),
        });
    }

    let mut items = try_vec_with_capacity::<(CombinedItemRef<'a>, Aabb3, f64)>(total_len)?;
    let mut diagonals = try_vec_with_capacity::<f64>(total_len)?;

    for entity in entities {
        let aabb = entity.aabb_with_context(tables, strings)?;
        let diag = aabb.diagonal();
        validate_finite_f64(diag, "entity.aabb.diagonal")?;
        diagonals.push(diag);
        items.push((CombinedItemRef::Core(entity), aabb, diag));
    }
    for env in custom_entities
        .iter()
        .filter(|env| env.space_id == space_id)
    {
        env.validate()?;
        let aabb = env.aabb;
        let diag = aabb.diagonal();
        validate_finite_f64(diag, "custom_entity.aabb.diagonal")?;
        diagonals.push(diag);
        items.push((CombinedItemRef::Custom(env), aabb, diag));
    }

    let tile_extent = compute_tile_extent(&items, &mut diagonals, config);
    let oversized_threshold = config.oversized_diagonal_multiplier * tile_extent;

    let mut oversized_items: Vec<(CombinedItemRef<'a>, Aabb3)> = Vec::new();
    let mut local_items: Vec<(CombinedItemRef<'a>, Aabb3)> = Vec::new();

    for (item, aabb, diag) in items {
        if oversized_threshold > 0.0 && diag > oversized_threshold {
            oversized_items.push((item, aabb));
        } else {
            local_items.push((item, aabb));
        }
    }

    let oversized = if oversized_items.is_empty() {
        None
    } else {
        Some(build_combined_tile_ref(
            space_id,
            SpatialTier::Oversized,
            0,
            oversized_items,
        )?)
    };

    let mut local_tiles = Vec::new();
    if !local_items.is_empty() {
        let cell_size = resolve_stable_cell_size(tile_extent, config);
        let buckets = bucket_local_items(
            local_items,
            cell_size,
            config,
            |item: &CombinedItemRef<'a>| item.entity_id(),
        )?;
        for (tile_slot, batch) in buckets {
            local_tiles.push(build_combined_tile_ref(
                space_id,
                SpatialTier::LocalHilbert,
                tile_slot,
                batch,
            )?);
        }
    }

    Ok(PartitionedSpaceRefs {
        oversized,
        local_tiles,
    })
}

fn build_combined_tile_ref<'a>(
    space_id: SpaceId,
    tier: SpatialTier,
    tile_slot: u32,
    mut items: Vec<(CombinedItemRef<'a>, Aabb3)>,
) -> Result<CombinedSpatialTileRef<'a>> {
    items.sort_unstable_by_key(|(item, _)| (item.draw_order(), item.entity_id()));

    let mut aabb = items[0].1;
    let mut layer_summary = LayerSummary::empty();
    let mut entities = try_vec_with_capacity::<&'a Entity>(items.len())?;

    for (item, item_aabb) in items {
        aabb = aabb.union(&item_aabb);
        layer_summary.insert(item.layer_id());
        if let CombinedItemRef::Core(e) = item {
            entities.push(e);
        }
    }

    let rtc_origin = aabb.centroid();
    validate_finite_point3(rtc_origin, "spatial_tile.rtc_origin")?;
    let entity_count = u32::try_from(entities.len())
        .map_err(|_| Error::InvalidData("tile entity count exceeds u32"))?;

    Ok(CombinedSpatialTileRef {
        tile_slot,
        header: SpatialTileHeader {
            space_id,
            tier,
            entity_count,
            aabb,
            rtc_origin,
            layer_summary,
        },
        entities,
    })
}

fn validate_partition_config(config: &PartitionConfig) -> Result<()> {
    if config.target_tile_entities == 0 {
        return Err(Error::InvalidData("target_tile_entities must be >= 1"));
    }
    if config.max_tile_entities == 0 {
        return Err(Error::InvalidData("max_tile_entities must be >= 1"));
    }
    validate_finite_f64(
        config.oversized_diagonal_multiplier,
        "partition.oversized_diagonal_multiplier",
    )?;
    if config.oversized_diagonal_multiplier <= 0.0 {
        return Err(Error::InvalidData(
            "oversized_diagonal_multiplier must be > 0",
        ));
    }
    if let Some(ext) = config.explicit_tile_extent {
        validate_finite_f64(ext, "partition.explicit_tile_extent")?;
        if ext <= 0.0 {
            return Err(Error::InvalidData("explicit_tile_extent must be > 0"));
        }
    }
    if let Some(cell) = config.stable_cell_size {
        validate_finite_f64(cell, "partition.stable_cell_size")?;
        if cell <= 0.0 {
            return Err(Error::InvalidData("stable_cell_size must be > 0"));
        }
    }
    Ok(())
}

fn compute_tile_extent<T>(
    items: &[(T, Aabb3, f64)],
    diagonals: &mut [f64],
    config: &PartitionConfig,
) -> f64 {
    if let Some(ext) = config.explicit_tile_extent {
        return ext;
    }
    diagonals.sort_unstable_by(f64::total_cmp);
    let median_diag = diagonals[diagonals.len() / 2];
    let outlier_cutoff = max_f64(median_diag * 10.0, 1e-6);

    let mut cluster_aabb: Option<Aabb3> = None;
    for &(_, ref aabb, diag) in items {
        if diag <= outlier_cutoff {
            cluster_aabb = Some(match cluster_aabb {
                Some(cur) => cur.union(aabb),
                None => *aabb,
            });
        }
    }
    let ref_aabb = match cluster_aabb {
        Some(b) => b,
        None => items[0].1,
    };
    let ext = ref_aabb.extent();
    let local_span = max_f64(ext[0], ext[1]);
    let num_tiles = items.len().div_ceil(config.target_tile_entities);
    if num_tiles <= 1 {
        max_f64(local_span, median_diag)
    } else {
        max_f64(local_span / sqrt_f64(num_tiles as f64), median_diag)
    }
}

fn resolve_stable_cell_size(tile_extent: f64, config: &PartitionConfig) -> f64 {
    if let Some(cell) = config.stable_cell_size {
        cell
    } else {
        snap_pow2_floor(tile_extent)
    }
}

/// Snaps a positive finite `f64` down to the nearest power of 2 via IEEE-754 exponent extraction.
#[must_use]
fn snap_pow2_floor(x: f64) -> f64 {
    if x <= 0.0 || !x.is_finite() {
        return 1.0;
    }
    let exp_bits = x.to_bits() & 0x7FF0_0000_0000_0000;
    if exp_bits == 0 {
        1.0
    } else {
        f64::from_bits(exp_bits)
    }
}

fn quantize_grid_coord(coord: f64, cell_size: f64) -> i64 {
    const MIN_GRID: f64 = -4_503_599_627_370_496.0; // -2^52
    const MAX_GRID: f64 = 4_503_599_627_370_496.0; // +2^52
    let q = floor_f64(coord / cell_size);
    if q.is_nan() {
        return 0;
    }
    if q == f64::INFINITY || q >= MAX_GRID {
        MAX_GRID as i64
    } else if q == f64::NEG_INFINITY || q <= MIN_GRID {
        MIN_GRID as i64
    } else {
        q as i64
    }
}

/// Computes the 20-bit 2D Hilbert curve index for coordinates `(x, y)` on a `1024 x 1024` grid.
#[must_use]
fn xy_to_hilbert_10(mut x: u32, mut y: u32) -> u32 {
    x &= 0x3FF;
    y &= 0x3FF;
    let mut d: u32 = 0;
    let mut s: u32 = 1 << 9;
    while s > 0 {
        let rx = u32::from((x & s) != 0);
        let ry = u32::from((y & s) != 0);
        d = d.wrapping_add(s.wrapping_mul(s).wrapping_mul((3 * rx) ^ ry));
        if ry == 0 {
            if rx == 1 {
                x = 0x3FFu32.wrapping_sub(x);
                y = 0x3FFu32.wrapping_sub(y);
            }
            core::mem::swap(&mut x, &mut y);
        }
        s >>= 1;
    }
    d
}

fn allocate_tile_slot(
    h20: u32,
    gx: i64,
    gy: i64,
    sub: u32,
    used_slots: &mut BTreeSet<u32>,
) -> Result<u32> {
    if sub < 8 {
        let primary = ((h20 & 0x000F_FFFF) << 3) | sub;
        if used_slots.insert(primary) {
            return Ok(primary);
        }
    }
    let mut key_bytes = [0u8; 20];
    key_bytes[0..8].copy_from_slice(&gx.to_le_bytes());
    key_bytes[8..16].copy_from_slice(&gy.to_le_bytes());
    key_bytes[16..20].copy_from_slice(&sub.to_le_bytes());
    let start = (xxh3_64(&key_bytes) % u64::from(OVERFLOW_SLOT_COUNT)) as u32;
    for probe in 0..OVERFLOW_SLOT_COUNT {
        let offset = (start + probe) % OVERFLOW_SLOT_COUNT;
        let candidate = PRIMARY_SLOT_LIMIT + offset;
        if used_slots.insert(candidate) {
            return Ok(candidate);
        }
    }
    Err(Error::InvalidData(
        "local tile slots exhausted 24-bit per-space namespace",
    ))
}

type SlottedBucket<T> = (u32, Vec<(T, Aabb3)>);

fn bucket_local_items<T>(
    local_items: Vec<(T, Aabb3)>,
    cell_size: f64,
    config: &PartitionConfig,
    entity_id_of: impl Fn(&T) -> EntityId,
) -> Result<Vec<SlottedBucket<T>>> {
    let mut cell_buckets: BTreeMap<(u32, i64, i64), Vec<(T, Aabb3)>> = BTreeMap::new();
    for (item, aabb) in local_items {
        let c = aabb.centroid();
        let gx = quantize_grid_coord(c[0], cell_size);
        let gy = quantize_grid_coord(c[1], cell_size);
        let ux = (gx.wrapping_add(512) & 0x3FF) as u32;
        let uy = (gy.wrapping_add(512) & 0x3FF) as u32;
        let h20 = xy_to_hilbert_10(ux, uy);
        cell_buckets
            .entry((h20, gx, gy))
            .or_default()
            .push((item, aabb));
    }

    let mut used_slots: BTreeSet<u32> = BTreeSet::new();
    let mut out: Vec<(u32, Vec<(T, Aabb3)>)> = Vec::new();
    let sub_batch_size = config
        .target_tile_entities
        .min(config.max_tile_entities)
        .max(1);

    for ((h20, gx, gy), bucket_items) in cell_buckets {
        if bucket_items.len() <= config.max_tile_entities {
            let slot = allocate_tile_slot(h20, gx, gy, 0, &mut used_slots)?;
            out.push((slot, bucket_items));
        } else {
            // Deterministic sub-bucketing within an overfull grid cell.
            let mut cell_bounds = bucket_items[0].1;
            for (_, aabb) in &bucket_items[1..] {
                cell_bounds = cell_bounds.union(aabb);
            }
            let span_x = cell_bounds.max[0] - cell_bounds.min[0];
            let span_y = cell_bounds.max[1] - cell_bounds.min[1];

            let mut keyed = try_vec_with_capacity::<(u32, EntityId, T, Aabb3)>(bucket_items.len())?;
            for (item, aabb) in bucket_items {
                let c = aabb.centroid();
                let hx = quantize_coord_u16(c[0], cell_bounds.min[0], span_x);
                let hy = quantize_coord_u16(c[1], cell_bounds.min[1], span_y);
                let hkey = xy_to_hilbert(u32::from(hx), u32::from(hy));
                let eid = entity_id_of(&item);
                keyed.push((hkey, eid, item, aabb));
            }
            keyed.sort_unstable_by_key(|&(hkey, eid, _, _)| (hkey, eid));

            let mut iter = keyed.into_iter();
            let mut sub_idx: u32 = 0;
            loop {
                let mut batch: Vec<(T, Aabb3)> = Vec::new();
                for _ in 0..sub_batch_size {
                    if let Some((_, _, item, aabb)) = iter.next() {
                        batch.push((item, aabb));
                    } else {
                        break;
                    }
                }
                if batch.is_empty() {
                    break;
                }
                let slot = allocate_tile_slot(h20, gx, gy, sub_idx, &mut used_slots)?;
                out.push((slot, batch));
                sub_idx = sub_idx
                    .checked_add(1)
                    .ok_or(Error::InvalidData("sub-bucket index overflow"))?;
            }
        }
    }

    // Sort tiles ascending by tile_slot (preserves Hilbert order for PackedRTree leaves).
    out.sort_unstable_by_key(|(slot, _)| *slot);
    Ok(out)
}

fn quantize_coord_u16(value: f64, min: f64, span: f64) -> u16 {
    if span <= 0.0 || !span.is_finite() {
        return 0;
    }
    let t = (value - min) / span;
    if t <= 0.0 {
        0
    } else if t >= 1.0 {
        u16::MAX
    } else {
        (t * f64::from(u16::MAX)) as u16
    }
}

/// Computes the 32-bit 2D Hilbert curve index for coordinates `(x, y)` on a `65536 x 65536` grid.
#[must_use]
pub fn xy_to_hilbert(mut x: u32, mut y: u32) -> u32 {
    let mut d: u32 = 0;
    let mut s: u32 = 1 << 15;
    while s > 0 {
        let rx = u32::from((x & s) != 0);
        let ry = u32::from((y & s) != 0);
        d = d.wrapping_add(s.wrapping_mul(s).wrapping_mul((3 * rx) ^ ry));
        if ry == 0 {
            if rx == 1 {
                x = 0xFFFFu32.wrapping_sub(x);
                y = 0xFFFFu32.wrapping_sub(y);
            }
            core::mem::swap(&mut x, &mut y);
        }
        s >>= 1;
    }
    d
}

/// Leaf entry inserted into a [`PackedRTree`], referencing a Tier 1 tile chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct RTreeLeafEntry {
    /// Container chunk ID for the indexed Tier 1 tile.
    pub chunk_id: u64,
    /// Minimum bounding rectangle of the tile in world `f64` coordinates.
    pub aabb: Aabb3,
    /// Layer summary of the tile for fast frozen/hidden layer skipping.
    pub layer_summary: LayerSummary,
}

#[derive(Debug, Clone, PartialEq)]
struct RTreeNode {
    aabb: Aabb3,
    /// Leaf nodes store `chunk_id`; internal nodes store `0`.
    chunk_id: u64,
    layer_summary: LayerSummary,
}

/// Flat, pointerless Packed Hilbert R-tree (branching factor 16) over Tier 1 tile MBRs.
///
/// Levels are stored contiguously from leaves (`level 0`) up to the root (`levels - 1`).
/// For any node at `(level, idx)`, its children at `level - 1` occupy indices
/// `[idx * 16 .. min((idx + 1) * 16, prev_level_len))`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PackedRTree {
    /// Starting index in `nodes` for each level (`level_offsets[0] == 0` is leaves;
    /// last element is the start of the root level).
    level_offsets: Vec<usize>,
    /// Flat array of all tree nodes (leaves first, root last).
    nodes: Vec<RTreeNode>,
}

impl PackedRTree {
    /// Builds a [`PackedRTree`] bottom-up from Hilbert-ordered leaf entries.
    pub fn build(entries: &[RTreeLeafEntry]) -> Result<Self> {
        if entries.is_empty() {
            return Ok(Self::default());
        }
        for entry in entries {
            entry.aabb.validate()?;
        }

        let mut nodes = try_vec_with_capacity::<RTreeNode>(entries.len())?;
        for entry in entries {
            nodes.push(RTreeNode {
                aabb: entry.aabb,
                chunk_id: entry.chunk_id,
                layer_summary: entry.layer_summary.clone(),
            });
        }

        let mut level_offsets = Vec::new();
        level_offsets.push(0usize);

        let mut level_start = 0usize;
        let mut level_len = entries.len();

        while level_len > 1 {
            let next_start = nodes.len();
            level_offsets.push(next_start);
            let parent_count = level_len.div_ceil(RTREE_BRANCHING_FACTOR);

            for p in 0..parent_count {
                let child_begin = level_start + p * RTREE_BRANCHING_FACTOR;
                let child_end = (child_begin + RTREE_BRANCHING_FACTOR).min(level_start + level_len);

                let mut merged_aabb = nodes[child_begin].aabb;
                let mut merged_layers = nodes[child_begin].layer_summary.clone();
                for child in &nodes[child_begin + 1..child_end] {
                    merged_aabb = merged_aabb.union(&child.aabb);
                    merged_layers = merged_layers.union(&child.layer_summary);
                }
                nodes.push(RTreeNode {
                    aabb: merged_aabb,
                    chunk_id: 0,
                    layer_summary: merged_layers,
                });
            }

            level_start = next_start;
            level_len = parent_count;
        }

        Ok(Self {
            level_offsets,
            nodes,
        })
    }

    /// Returns the total number of leaf entries indexed by this tree.
    #[must_use]
    pub fn leaf_count(&self) -> usize {
        if self.level_offsets.is_empty() {
            0
        } else if self.level_offsets.len() == 1 {
            self.nodes.len()
        } else {
            self.level_offsets[1]
        }
    }

    /// Returns `true` if the R-tree contains zero entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns all leaf entries stored at level 0 of this [`PackedRTree`].
    #[must_use]
    pub fn leaves(&self) -> Vec<RTreeLeafEntry> {
        let count = self.leaf_count();
        let mut out = Vec::with_capacity(count);
        for node in self.nodes.iter().take(count) {
            out.push(RTreeLeafEntry {
                chunk_id: node.chunk_id,
                aabb: node.aabb,
                layer_summary: node.layer_summary.clone(),
            });
        }
        out
    }

    /// Verifies that every internal node's AABB encloses all of its children's AABBs
    /// and that level counts match [`RTREE_BRANCHING_FACTOR`].
    pub fn verify_internal_consistency(&self) -> Result<()> {
        if self.nodes.is_empty() {
            return Ok(());
        }
        if self.level_offsets.is_empty() || self.level_offsets[0] != 0 {
            return Err(Error::InvalidData(
                "PackedRTree missing root level offset 0",
            ));
        }
        for level in 1..self.level_offsets.len() {
            let parent_len = self.level_len(level);
            let child_len = self.level_len(level - 1);
            let expected_parents = child_len.div_ceil(RTREE_BRANCHING_FACTOR);
            if parent_len != expected_parents {
                return Err(Error::InvalidData(
                    "PackedRTree internal level node count does not match branching factor",
                ));
            }
            let parent_start = self.level_offsets[level];
            let child_start = self.level_offsets[level - 1];
            for p in 0..parent_len {
                let parent = &self.nodes[parent_start + p];
                let c_begin = p * RTREE_BRANCHING_FACTOR;
                let c_end = (c_begin + RTREE_BRANCHING_FACTOR).min(child_len);
                for c in c_begin..c_end {
                    let child = &self.nodes[child_start + c];
                    if child.aabb.min[0] < parent.aabb.min[0]
                        || child.aabb.min[1] < parent.aabb.min[1]
                        || child.aabb.min[2] < parent.aabb.min[2]
                        || child.aabb.max[0] > parent.aabb.max[0]
                        || child.aabb.max[1] > parent.aabb.max[1]
                        || child.aabb.max[2] > parent.aabb.max[2]
                    {
                        return Err(Error::InvalidData(
                            "PackedRTree internal node AABB does not enclose child AABB",
                        ));
                    }
                    for w in 0..4 {
                        if (child.layer_summary.mask[w] & !parent.layer_summary.mask[w]) != 0 {
                            return Err(Error::InvalidData(
                                "PackedRTree internal node layer_summary mask missing child layer bits",
                            ));
                        }
                    }
                    for &id in &child.layer_summary.overflow {
                        if !parent.layer_summary.contains(LayerId(id)) {
                            return Err(Error::InvalidData(
                                "PackedRTree internal node layer_summary overflow missing child layer",
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Queries all leaf `chunk_id`s whose AABB intersects `bbox` and whose [`LayerSummary`]
    /// contains at least one visible layer according to `is_layer_visible`.
    ///
    /// Performs non-recursive, sub-linear traversal and skips entire subtrees/tiles whose
    /// `LayerSummary` has no visible layers.
    pub fn query_bbox(
        &self,
        bbox: &Aabb3,
        is_layer_visible: impl Fn(LayerId) -> bool,
    ) -> Result<Vec<u64>> {
        bbox.validate()?;
        if self.nodes.is_empty() || self.level_offsets.is_empty() {
            return Ok(Vec::new());
        }

        let top_level = self.level_offsets.len() - 1;
        let top_start = self.level_offsets[top_level];
        let top_len = self.nodes.len() - top_start;

        let mut results = Vec::new();
        // Stack entries: (level, index_within_level)
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for idx in (0..top_len).rev() {
            stack.push((top_level, idx));
        }

        while let Some((level, idx)) = stack.pop() {
            let level_start = self.level_offsets[level];
            let node = &self.nodes[level_start + idx];
            if !node.aabb.intersects(bbox) {
                continue;
            }
            if !node.layer_summary.intersects_visible(&is_layer_visible) {
                continue;
            }

            if level == 0 {
                results.push(node.chunk_id);
            } else {
                let child_level = level - 1;
                let child_level_len = self.level_len(child_level);
                let child_begin = idx * RTREE_BRANCHING_FACTOR;
                let child_end = (child_begin + RTREE_BRANCHING_FACTOR).min(child_level_len);
                for c_idx in (child_begin..child_end).rev() {
                    stack.push((child_level, c_idx));
                }
            }
        }

        Ok(results)
    }

    fn level_len(&self, level: usize) -> usize {
        let start = self.level_offsets[level];
        let end = if level + 1 < self.level_offsets.len() {
            self.level_offsets[level + 1]
        } else {
            self.nodes.len()
        };
        end.saturating_sub(start)
    }

    /// Encodes this [`PackedRTree`] into deterministic little-endian flat binary format.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend_from_slice(&RTREE_MAGIC);
        out.extend_from_slice(&SPATIAL_SCHEMA_VERSION.to_le_bytes());
        out.extend_from_slice(&(RTREE_BRANCHING_FACTOR as u16).to_le_bytes());

        let level_count = u32::try_from(self.level_offsets.len())
            .map_err(|_| Error::InvalidData("rtree level count exceeds u32"))?;
        let node_count = u32::try_from(self.nodes.len())
            .map_err(|_| Error::InvalidData("rtree node count exceeds u32"))?;

        out.extend_from_slice(&level_count.to_le_bytes());
        for &off in &self.level_offsets {
            let off_u32 = u32::try_from(off)
                .map_err(|_| Error::InvalidData("rtree level offset exceeds u32"))?;
            out.extend_from_slice(&off_u32.to_le_bytes());
        }

        out.extend_from_slice(&node_count.to_le_bytes());
        for node in &self.nodes {
            node.aabb.validate()?;
            for v in node.aabb.min {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in node.aabb.max {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&node.chunk_id.to_le_bytes());
            node.layer_summary.encode_into(&mut out)?;
        }

        Ok(out)
    }

    /// Decodes a [`PackedRTree`] from binary bytes with structural and DoS validation.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: limits.max_chunk_uncompressed_len,
                requested: bytes.len() as u64,
            });
        }
        let mut cursor = SpatialCursor::new(bytes);
        if cursor.read_exact::<4>()? != RTREE_MAGIC {
            return Err(Error::InvalidData("invalid PackedRTree magic"));
        }
        if cursor.read_u16()? != SPATIAL_SCHEMA_VERSION {
            return Err(Error::InvalidData("unsupported PackedRTree version"));
        }
        let branching = usize::from(cursor.read_u16()?);
        if branching != RTREE_BRANCHING_FACTOR {
            return Err(Error::InvalidData(
                "unsupported PackedRTree branching factor",
            ));
        }

        let level_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if level_count > limits.max_depth {
            return Err(Error::BudgetExceeded {
                resource: "rtree_depth",
                limit: limits.max_depth as u64,
                requested: level_count as u64,
            });
        }
        budget.pay(level_count as u64)?;
        let mut level_offsets = try_vec_with_capacity::<usize>(level_count)?;
        for _ in 0..level_count {
            level_offsets.push(try_u64_to_usize(u64::from(cursor.read_u32()?))?);
        }

        let node_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if node_count > MAX_RTREE_NODES {
            return Err(Error::BudgetExceeded {
                resource: "rtree_nodes",
                limit: MAX_RTREE_NODES as u64,
                requested: node_count as u64,
            });
        }
        budget.pay(node_count as u64)?;
        let mut nodes = try_vec_with_capacity::<RTreeNode>(node_count)?;
        for _ in 0..node_count {
            let min = cursor.read_finite_point3("rtree.aabb.min")?;
            let max = cursor.read_finite_point3("rtree.aabb.max")?;
            let aabb = Aabb3::new(min, max)?;
            let chunk_id = cursor.read_u64()?;
            let layer_summary = LayerSummary::decode_from(&mut cursor, budget)?;
            nodes.push(RTreeNode {
                aabb,
                chunk_id,
                layer_summary,
            });
        }

        if cursor.remaining() != 0 {
            return Err(Error::InvalidData(
                "unexpected trailing bytes in PackedRTree",
            ));
        }

        // Validate level_offsets monotonicity and bounds.
        if node_count == 0 {
            if !level_offsets.is_empty() {
                return Err(Error::InvalidData(
                    "empty PackedRTree must have zero level_offsets",
                ));
            }
        } else {
            if level_offsets.is_empty() || level_offsets[0] != 0 {
                return Err(Error::InvalidData(
                    "non-empty PackedRTree must start with level_offsets[0] == 0",
                ));
            }
            for pair in level_offsets.windows(2) {
                if pair[1] <= pair[0] || pair[1] >= node_count {
                    return Err(Error::InvalidData(
                        "PackedRTree level_offsets must be strictly increasing within node_count",
                    ));
                }
            }
        }

        Ok(Self {
            level_offsets,
            nodes,
        })
    }
}

/// Deterministic K-way draw-order merge over `K` visible tiles (e.g. visible Tier 1 tiles + Tier 0).
///
/// Assumes each input slice is already sorted ascending by `(draw_order, entity_id)` (as guaranteed
/// by [`partition_space_entities`]) and returns a merged sequence in exact global painter's order.
#[must_use]
pub fn merge_visible_tiles<'a>(tiles: &[&'a [Entity]]) -> Vec<&'a Entity> {
    type MergeCursor = Reverse<((u32, EntityId), usize, usize)>;
    let total_len: usize = tiles.iter().map(|t| t.len()).sum();
    let mut out = Vec::with_capacity(total_len);
    let mut heap: BinaryHeap<MergeCursor> = BinaryHeap::with_capacity(tiles.len());

    for (tile_idx, tile) in tiles.iter().enumerate() {
        if let Some(first) = tile.first() {
            heap.push(Reverse((
                (first.common.draw_order, first.common.entity_id),
                tile_idx,
                0,
            )));
        }
    }

    while let Some(Reverse((_, tile_idx, elem_idx))) = heap.pop() {
        let tile = tiles[tile_idx];
        out.push(&tile[elem_idx]);
        let next_idx = elem_idx + 1;
        if let Some(next_entity) = tile.get(next_idx) {
            heap.push(Reverse((
                (next_entity.common.draw_order, next_entity.common.entity_id),
                tile_idx,
                next_idx,
            )));
        }
    }

    out
}

struct SpatialCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SpatialCursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or(Error::UnexpectedEof {
            expected: u64::MAX,
            actual: self.bytes.len() as u64,
        })?;
        if end > self.bytes.len() {
            return Err(Error::UnexpectedEof {
                expected: end as u64,
                actual: self.bytes.len() as u64,
            });
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_exact<const N: usize>(&mut self) -> Result<[u8; N]> {
        let slice = self.read_slice(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_exact::<1>()?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read_exact::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_exact::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_exact::<8>()?))
    }

    fn read_finite_f64(&mut self, label: &'static str) -> Result<f64> {
        let val = f64::from_le_bytes(self.read_exact::<8>()?);
        validate_finite_f64(val, label)
    }

    fn read_finite_point3(&mut self, label: &'static str) -> Result<[f64; 3]> {
        let x = self.read_finite_f64(label)?;
        let y = self.read_finite_f64(label)?;
        let z = self.read_finite_f64(label)?;
        Ok([x, y, z])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_grid_coord_saturates_monotonically_at_extremes() {
        const MIN_GRID: i64 = -4_503_599_627_370_496;
        const MAX_GRID: i64 = 4_503_599_627_370_496;

        assert_eq!(quantize_grid_coord(f64::NAN, 1.0), 0);
        // Tiny cell_size causes coord / cell_size to overflow to +/-infinity.
        assert_eq!(quantize_grid_coord(1.0e300, 1.0e-20), MAX_GRID);
        assert_eq!(quantize_grid_coord(-1.0e300, 1.0e-20), MIN_GRID);
        assert_eq!(quantize_grid_coord(1.0e308, 0.5), MAX_GRID);
        assert_eq!(quantize_grid_coord(-1.0e308, 0.5), MIN_GRID);

        // Monotonic ordering across extreme negative to positive values.
        let coords = [-1.0e308, -1.0e300, -100.0, 0.0, 100.0, 1.0e300, 1.0e308];
        let quantized: Vec<i64> = coords
            .iter()
            .map(|&c| quantize_grid_coord(c, 1.0e-20))
            .collect();
        for pair in quantized.windows(2) {
            assert!(
                pair[0] <= pair[1],
                "quantize_grid_coord not monotonic: {} > {}",
                pair[0],
                pair[1]
            );
        }
    }
}
