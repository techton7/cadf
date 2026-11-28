//! Core CADF v0.1 tables, canonical UTF-8 string interning pool, and document metadata.
//!
//! Implements the 7 mandatory v0.1 tables:
//! 1. [`StringPool`] (`Strings` chunk)
//! 2. [`Metadata`] (`Metadata` chunk)
//! 3. [`Layer`]
//! 4. [`Linetype`]
//! 5. [`TextStyle`]
//! 6. [`BlockDefinition`]
//! 7. [`Layout`]

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::limits::{try_u64_to_usize, try_vec_with_capacity, Limits, WorkBudget};
use crate::schema::Aabb3;

/// Four-byte magic prefix for an encoded `Strings` chunk.
pub const STRINGS_MAGIC: [u8; 4] = *b"CSTR";

/// Four-byte magic prefix for an encoded `Metadata` chunk.
pub const METADATA_MAGIC: [u8; 4] = *b"CMET";

/// Four-byte magic prefix for an encoded `Tables` chunk.
pub const TABLES_MAGIC: [u8; 4] = *b"CTBL";

/// Wire schema version for v0.1 table chunks.
pub const TABLE_CHUNK_VERSION: u16 = 1;

/// Maximum number of entries permitted in a single table or string pool.
const MAX_TABLE_ENTRIES: usize = 1_000_000;

/// Maximum number of dash/gap segments permitted in a single [`Linetype`].
const MAX_LINETYPE_DASHES: usize = 4096;

/// Maximum number of custom key-value properties in [`Metadata`].
const MAX_METADATA_PROPERTIES: usize = 65_536;

/// Maximum byte length of a single interned UTF-8 string (16 MiB).
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;

/// Interned UTF-8 string identifier referencing an entry in [`StringPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct StringId(pub u32);

/// Compact layer identifier referencing a [`Layer`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LayerId(pub u32);

/// Compact linetype identifier referencing a [`Linetype`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LinetypeId(pub u32);

/// Compact text style identifier referencing a [`TextStyle`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TextStyleId(pub u32);

/// Compact block definition identifier referencing a [`BlockDefinition`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct BlockId(pub u32);

/// Compact drawing space identifier (`ModelSpace`, `PaperSpace` layout, or block space).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SpaceId(pub u32);

/// CAD color value supporting ByLayer, ByBlock, AutoCAD Color Index (ACI), and 24-bit RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Color {
    /// Inherit color from the entity's layer (`tag = 0`).
    #[default]
    ByLayer,
    /// Inherit color from the enclosing block insert (`tag = 1`).
    ByBlock,
    /// Indexed palette color (`tag = 2`, 0..=255).
    Index(u8),
    /// Direct 24-bit RGB true color (`tag = 3`).
    TrueColor {
        /// Red channel.
        r: u8,
        /// Green channel.
        g: u8,
        /// Blue channel.
        b: u8,
    },
}

impl Color {
    /// Encodes this [`Color`] into 4 fixed bytes `[tag, c0, c1, c2]`.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 4] {
        match self {
            Self::ByLayer => [0, 0, 0, 0],
            Self::ByBlock => [1, 0, 0, 0],
            Self::Index(idx) => [2, idx, 0, 0],
            Self::TrueColor { r, g, b } => [3, r, g, b],
        }
    }

    /// Decodes a [`Color`] from 4 fixed bytes `[tag, c0, c1, c2]`.
    pub const fn from_bytes(bytes: [u8; 4]) -> Result<Self> {
        match bytes[0] {
            0 => Ok(Self::ByLayer),
            1 => Ok(Self::ByBlock),
            2 => Ok(Self::Index(bytes[1])),
            3 => Ok(Self::TrueColor {
                r: bytes[1],
                g: bytes[2],
                b: bytes[3],
            }),
            _ => Err(Error::InvalidData("invalid color tag")),
        }
    }
}

/// Canonical UTF-8 string interning pool (`Strings` chunk).
///
/// Strings are deduplicated deterministically using a [`BTreeMap`] and assigned
/// compact zero-based [`StringId`] indices.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StringPool {
    strings: Vec<String>,
    lookup: BTreeMap<String, StringId>,
}

impl StringPool {
    /// Creates an empty [`StringPool`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            strings: Vec::new(),
            lookup: BTreeMap::new(),
        }
    }

    /// Returns the number of interned strings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    /// Returns `true` if no strings have been interned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }

    /// Interns `value`, returning its existing [`StringId`] if already present or assigning a new one.
    pub fn intern(&mut self, value: &str) -> Result<StringId> {
        if let Some(&id) = self.lookup.get(value) {
            return Ok(id);
        }
        if value.len() > MAX_STRING_BYTES {
            return Err(Error::BudgetExceeded {
                resource: "string_bytes",
                limit: MAX_STRING_BYTES as u64,
                requested: value.len() as u64,
            });
        }
        let next_idx = u32::try_from(self.strings.len())
            .map_err(|_| Error::InvalidData("string pool exceeded u32 capacity"))?;
        let id = StringId(next_idx);
        let mut owned = String::new();
        owned
            .try_reserve_exact(value.len())
            .map_err(|_| Error::OutOfMemory {
                requested: value.len(),
            })?;
        owned.push_str(value);
        self.lookup.insert(owned.clone(), id);
        self.strings.push(owned);
        Ok(id)
    }

    /// Resolves `id` to its UTF-8 string slice, if present.
    #[must_use]
    pub fn get(&self, id: StringId) -> Option<&str> {
        self.strings.get(id.0 as usize).map(String::as_str)
    }

    /// Iterates over all `(StringId, &str)` entries in ID order.
    pub fn iter(&self) -> impl Iterator<Item = (StringId, &str)> {
        self.strings
            .iter()
            .enumerate()
            .map(|(i, s)| (StringId(i as u32), s.as_str()))
    }

    /// Encodes this [`StringPool`] into deterministic little-endian binary format.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let count = u32::try_from(self.strings.len())
            .map_err(|_| Error::InvalidData("string pool count exceeds u32"))?;
        let mut total_bytes: usize = 4 + 2 + 2 + 4;
        for s in &self.strings {
            let slen = s.len();
            if slen > MAX_STRING_BYTES {
                return Err(Error::BudgetExceeded {
                    resource: "string_bytes",
                    limit: MAX_STRING_BYTES as u64,
                    requested: slen as u64,
                });
            }
            total_bytes =
                total_bytes
                    .checked_add(4usize.saturating_add(slen))
                    .ok_or(Error::OutOfMemory {
                        requested: usize::MAX,
                    })?;
        }

        let mut out = try_vec_with_capacity::<u8>(total_bytes)?;
        out.extend_from_slice(&STRINGS_MAGIC);
        out.extend_from_slice(&TABLE_CHUNK_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        for s in &self.strings {
            let slen = u32::try_from(s.len())
                .map_err(|_| Error::InvalidData("string length exceeds u32"))?;
            out.extend_from_slice(&slen.to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Ok(out)
    }

    /// Decodes a [`StringPool`] from binary `Strings` chunk bytes with full DoS bounds.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: limits.max_chunk_uncompressed_len,
                requested: bytes.len() as u64,
            });
        }
        let mut cursor = TableCursor::new(bytes);
        let magic = cursor.read_exact::<4>()?;
        if magic != STRINGS_MAGIC {
            return Err(Error::InvalidData("invalid Strings chunk magic"));
        }
        let version = cursor.read_u16()?;
        if version != TABLE_CHUNK_VERSION {
            return Err(Error::InvalidData("unsupported Strings chunk version"));
        }
        let _reserved = cursor.read_u16()?;

        let count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if count > MAX_TABLE_ENTRIES {
            return Err(Error::BudgetExceeded {
                resource: "string_pool_entries",
                limit: MAX_TABLE_ENTRIES as u64,
                requested: count as u64,
            });
        }
        budget.pay(count as u64)?;
        let mut strings = try_vec_with_capacity::<String>(count)?;
        let mut lookup = BTreeMap::new();

        for idx in 0..count {
            let byte_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
            if byte_len > MAX_STRING_BYTES {
                return Err(Error::BudgetExceeded {
                    resource: "string_bytes",
                    limit: MAX_STRING_BYTES as u64,
                    requested: byte_len as u64,
                });
            }
            budget.pay(byte_len as u64)?;
            let raw = cursor.read_slice(byte_len)?;
            let text = core::str::from_utf8(raw)
                .map_err(|_| Error::InvalidData("string pool entry is not valid UTF-8"))?;
            let mut owned = String::new();
            owned
                .try_reserve_exact(text.len())
                .map_err(|_| Error::OutOfMemory {
                    requested: text.len(),
                })?;
            owned.push_str(text);
            let id = StringId(idx as u32);
            if lookup.insert(owned.clone(), id).is_some() {
                return Err(Error::InvalidData("duplicate string in canonical pool"));
            }
            strings.push(owned);
        }

        if cursor.remaining() != 0 {
            return Err(Error::InvalidData(
                "unexpected trailing bytes in Strings chunk",
            ));
        }

        Ok(Self { strings, lookup })
    }
}

/// Drawing measurement units stored in [`Metadata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Units {
    /// Unitless drawing (`0`).
    #[default]
    Unitless,
    /// Inches (`1`).
    Inches,
    /// Feet (`2`).
    Feet,
    /// Miles (`3`).
    Miles,
    /// Millimeters (`4`).
    Millimeters,
    /// Centimeters (`5`).
    Centimeters,
    /// Meters (`6`).
    Meters,
    /// Kilometers (`7`).
    Kilometers,
    /// Microinches (`8`).
    Microinches,
    /// Mils (`9`).
    Mils,
    /// Yards (`10`).
    Yards,
    /// Microns (`11`).
    Microns,
    /// Decimeters (`12`).
    Decimeters,
    /// Decameters (`13`).
    Decameters,
    /// Hectometers (`14`).
    Hectometers,
}

impl Units {
    /// Converts this [`Units`] variant to its wire `u16` tag.
    #[must_use]
    pub const fn to_u16(self) -> u16 {
        match self {
            Self::Unitless => 0,
            Self::Inches => 1,
            Self::Feet => 2,
            Self::Miles => 3,
            Self::Millimeters => 4,
            Self::Centimeters => 5,
            Self::Meters => 6,
            Self::Kilometers => 7,
            Self::Microinches => 8,
            Self::Mils => 9,
            Self::Yards => 10,
            Self::Microns => 11,
            Self::Decimeters => 12,
            Self::Decameters => 13,
            Self::Hectometers => 14,
        }
    }

    /// Decodes a wire `u16` tag into a [`Units`] variant.
    pub const fn from_u16(value: u16) -> Result<Self> {
        match value {
            0 => Ok(Self::Unitless),
            1 => Ok(Self::Inches),
            2 => Ok(Self::Feet),
            3 => Ok(Self::Miles),
            4 => Ok(Self::Millimeters),
            5 => Ok(Self::Centimeters),
            6 => Ok(Self::Meters),
            7 => Ok(Self::Kilometers),
            8 => Ok(Self::Microinches),
            9 => Ok(Self::Mils),
            10 => Ok(Self::Yards),
            11 => Ok(Self::Microns),
            12 => Ok(Self::Decimeters),
            13 => Ok(Self::Decameters),
            14 => Ok(Self::Hectometers),
            _ => Err(Error::InvalidData("unknown drawing units tag")),
        }
    }
}

/// Document-level metadata stored in the `Metadata` chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct Metadata {
    /// Drawing measurement units.
    pub units: Units,
    /// Linear display precision (decimal places).
    pub linear_precision: u8,
    /// Angular display precision (decimal places).
    pub angular_precision: u8,
    /// Global default linetype scale factor (`> 0.0`, finite).
    pub default_ltscale: f64,
    /// Default annotation/text height (`>= 0.0`, finite).
    pub default_text_height: f64,
    /// Deterministic custom key-value properties referencing [`StringPool`].
    pub properties: BTreeMap<StringId, StringId>,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            units: Units::Millimeters,
            linear_precision: 4,
            angular_precision: 2,
            default_ltscale: 1.0,
            default_text_height: 2.5,
            properties: BTreeMap::new(),
        }
    }
}

impl Metadata {
    /// Validates all numeric invariants on this [`Metadata`].
    pub fn validate(&self) -> Result<()> {
        validate_finite_f64(self.default_ltscale, "metadata.default_ltscale")?;
        validate_finite_f64(self.default_text_height, "metadata.default_text_height")?;
        if self.default_ltscale <= 0.0 {
            return Err(Error::InvalidData("metadata.default_ltscale must be > 0"));
        }
        if self.default_text_height < 0.0 {
            return Err(Error::InvalidData(
                "metadata.default_text_height must be >= 0",
            ));
        }
        if self.properties.len() > MAX_METADATA_PROPERTIES {
            return Err(Error::BudgetExceeded {
                resource: "metadata_properties",
                limit: MAX_METADATA_PROPERTIES as u64,
                requested: self.properties.len() as u64,
            });
        }
        Ok(())
    }

    /// Encodes this [`Metadata`] into deterministic little-endian binary format.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let prop_count = u32::try_from(self.properties.len())
            .map_err(|_| Error::InvalidData("metadata property count exceeds u32"))?;
        let prop_bytes = self
            .properties
            .len()
            .checked_mul(8)
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
        let total = 4usize
            .checked_add(2 + 2 + 2 + 1 + 1 + 8 + 8 + 4)
            .and_then(|n| n.checked_add(prop_bytes))
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;

        let mut out = try_vec_with_capacity::<u8>(total)?;
        out.extend_from_slice(&METADATA_MAGIC);
        out.extend_from_slice(&TABLE_CHUNK_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.units.to_u16().to_le_bytes());
        out.push(self.linear_precision);
        out.push(self.angular_precision);
        out.extend_from_slice(&self.default_ltscale.to_le_bytes());
        out.extend_from_slice(&self.default_text_height.to_le_bytes());
        out.extend_from_slice(&prop_count.to_le_bytes());
        for (&k, &v) in &self.properties {
            out.extend_from_slice(&k.0.to_le_bytes());
            out.extend_from_slice(&v.0.to_le_bytes());
        }
        Ok(out)
    }

    /// Decodes a [`Metadata`] chunk with full validation and DoS bounds.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: limits.max_chunk_uncompressed_len,
                requested: bytes.len() as u64,
            });
        }
        let mut cursor = TableCursor::new(bytes);
        if cursor.read_exact::<4>()? != METADATA_MAGIC {
            return Err(Error::InvalidData("invalid Metadata chunk magic"));
        }
        if cursor.read_u16()? != TABLE_CHUNK_VERSION {
            return Err(Error::InvalidData("unsupported Metadata chunk version"));
        }
        let _reserved = cursor.read_u16()?;

        let units = Units::from_u16(cursor.read_u16()?)?;
        let linear_precision = cursor.read_u8()?;
        let angular_precision = cursor.read_u8()?;
        let default_ltscale = cursor.read_finite_f64("metadata.default_ltscale")?;
        let default_text_height = cursor.read_finite_f64("metadata.default_text_height")?;

        let prop_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if prop_count > MAX_METADATA_PROPERTIES {
            return Err(Error::BudgetExceeded {
                resource: "metadata_properties",
                limit: MAX_METADATA_PROPERTIES as u64,
                requested: prop_count as u64,
            });
        }
        budget.pay(prop_count as u64)?;
        let mut properties = BTreeMap::new();
        for _ in 0..prop_count {
            let key = StringId(cursor.read_u32()?);
            let value = StringId(cursor.read_u32()?);
            if properties.insert(key, value).is_some() {
                return Err(Error::InvalidData("duplicate metadata property key"));
            }
        }
        if cursor.remaining() != 0 {
            return Err(Error::InvalidData(
                "unexpected trailing bytes in Metadata chunk",
            ));
        }

        let meta = Self {
            units,
            linear_precision,
            angular_precision,
            default_ltscale,
            default_text_height,
            properties,
        };
        meta.validate()?;
        Ok(meta)
    }
}

/// Bitflags for a [`Layer`] table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LayerFlags(pub u16);

impl LayerFlags {
    /// No layer flags set.
    pub const NONE: Self = Self(0);
    /// Bit 0: layer is turned off.
    pub const OFF: Self = Self(1 << 0);
    /// Bit 1: layer is frozen.
    pub const FROZEN: Self = Self(1 << 1);
    /// Bit 2: layer is locked against editing.
    pub const LOCKED: Self = Self(1 << 2);
    /// Bit 3: layer is plottable.
    pub const PLOTTABLE: Self = Self(1 << 3);

    /// Returns the raw `u16` bit representation.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Wraps raw bitflags.
    #[must_use]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the bitwise OR of `self` and `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` if the layer is neither off nor frozen.
    #[must_use]
    pub const fn is_visible(self) -> bool {
        !self.contains(Self::OFF) && !self.contains(Self::FROZEN)
    }
}

/// Layer table entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// Unique layer identifier.
    pub id: LayerId,
    /// Interned layer name.
    pub name: StringId,
    /// Default layer color.
    pub color: Color,
    /// Default linetype identifier.
    pub linetype_id: LinetypeId,
    /// Lineweight in hundredths of a millimeter (negative values represent ByDefault/ByLayer/ByBlock).
    pub lineweight: i16,
    /// Layer visibility, freeze, lock, and plot flags.
    pub flags: LayerFlags,
}

/// Linetype table entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Linetype {
    /// Unique linetype identifier.
    pub id: LinetypeId,
    /// Interned linetype name.
    pub name: StringId,
    /// Interned linetype description.
    pub description: StringId,
    /// Dash/gap segment lengths (`> 0` dash, `< 0` gap, `0` dot); all values must be finite.
    pub dashes: Vec<f64>,
}

/// Text style table entry.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    /// Unique text style identifier.
    pub id: TextStyleId,
    /// Interned text style name.
    pub name: StringId,
    /// Interned font family or file name.
    pub font: StringId,
    /// Fixed text height (`0.0` means non-fixed; must be finite and `>= 0.0`).
    pub fixed_height: f64,
    /// Horizontal width scale factor (must be finite and `> 0.0`).
    pub width_factor: f64,
    /// Oblique slant angle in radians (must be finite).
    pub oblique_angle: f64,
}

/// Block definition table entry.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockDefinition {
    /// Unique block identifier.
    pub id: BlockId,
    /// Interned block name.
    pub name: StringId,
    /// Block insertion base point in local coordinates.
    pub base_point: [f64; 3],
    /// Local axis-aligned bounding box of the block definition.
    pub local_aabb: Aabb3,
    /// Dedicated space identifier holding this block's entities.
    pub space_id: SpaceId,
}

/// Kind of drawing layout space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayoutKind {
    /// Primary model space (`0`).
    ModelSpace,
    /// Named paper space sheet (`1`).
    PaperSpace,
}

impl LayoutKind {
    /// Converts this [`LayoutKind`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::ModelSpace => 0,
            Self::PaperSpace => 1,
        }
    }

    /// Decodes a wire `u8` tag into a [`LayoutKind`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::ModelSpace),
            1 => Ok(Self::PaperSpace),
            _ => Err(Error::InvalidData("invalid layout kind tag")),
        }
    }
}

/// Layout table entry describing ModelSpace or a PaperSpace sheet.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Unique space identifier for this layout.
    pub space_id: SpaceId,
    /// Interned layout name.
    pub name: StringId,
    /// ModelSpace or PaperSpace classification.
    pub kind: LayoutKind,
    /// Drawing extents of the layout.
    pub extents: Aabb3,
    /// Whether this layout is the active sheet.
    pub active: bool,
}

/// Core symbol tables encoded in the `Tables` chunk.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CoreTables {
    /// Layer definitions.
    pub layers: Vec<Layer>,
    /// Linetype definitions.
    pub linetypes: Vec<Linetype>,
    /// Text style definitions.
    pub text_styles: Vec<TextStyle>,
    /// Block definitions.
    pub blocks: Vec<BlockDefinition>,
    /// ModelSpace and PaperSpace layouts.
    pub layouts: Vec<Layout>,
}

impl CoreTables {
    /// Validates uniqueness of IDs and numeric finiteness across all 5 symbol tables.
    pub fn validate(&self) -> Result<()> {
        let mut layer_ids = BTreeSet::new();
        for layer in &self.layers {
            if !layer_ids.insert(layer.id) {
                return Err(Error::InvalidData("duplicate layer id"));
            }
        }

        let mut linetype_ids = BTreeSet::new();
        for lt in &self.linetypes {
            if !linetype_ids.insert(lt.id) {
                return Err(Error::InvalidData("duplicate linetype id"));
            }
            if lt.dashes.len() > MAX_LINETYPE_DASHES {
                return Err(Error::BudgetExceeded {
                    resource: "linetype_dashes",
                    limit: MAX_LINETYPE_DASHES as u64,
                    requested: lt.dashes.len() as u64,
                });
            }
            for &dash in &lt.dashes {
                validate_finite_f64(dash, "linetype.dash")?;
            }
        }

        let mut style_ids = BTreeSet::new();
        for style in &self.text_styles {
            if !style_ids.insert(style.id) {
                return Err(Error::InvalidData("duplicate text style id"));
            }
            validate_finite_f64(style.fixed_height, "text_style.fixed_height")?;
            validate_finite_f64(style.width_factor, "text_style.width_factor")?;
            validate_finite_f64(style.oblique_angle, "text_style.oblique_angle")?;
            if style.fixed_height < 0.0 {
                return Err(Error::InvalidData("text_style.fixed_height must be >= 0"));
            }
            if style.width_factor <= 0.0 {
                return Err(Error::InvalidData("text_style.width_factor must be > 0"));
            }
        }

        let mut block_ids = BTreeSet::new();
        for block in &self.blocks {
            if !block_ids.insert(block.id) {
                return Err(Error::InvalidData("duplicate block id"));
            }
            validate_finite_point3(block.base_point, "block.base_point")?;
            block.local_aabb.validate()?;
        }

        let mut space_ids = BTreeSet::new();
        for layout in &self.layouts {
            if !space_ids.insert(layout.space_id) {
                return Err(Error::InvalidData("duplicate layout space_id"));
            }
            layout.extents.validate()?;
        }

        Ok(())
    }

    /// Encodes all core tables into deterministic little-endian binary format (sorted by ID).
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;

        let mut layers: Vec<&Layer> = self.layers.iter().collect();
        layers.sort_unstable_by_key(|l| l.id);
        let mut linetypes: Vec<&Linetype> = self.linetypes.iter().collect();
        linetypes.sort_unstable_by_key(|l| l.id);
        let mut text_styles: Vec<&TextStyle> = self.text_styles.iter().collect();
        text_styles.sort_unstable_by_key(|s| s.id);
        let mut blocks: Vec<&BlockDefinition> = self.blocks.iter().collect();
        blocks.sort_unstable_by_key(|b| b.id);
        let mut layouts: Vec<&Layout> = self.layouts.iter().collect();
        layouts.sort_unstable_by_key(|l| l.space_id);

        let mut total_bytes: usize = 4 + 2 + 2 + 4 * 5;
        total_bytes = total_bytes
            .checked_add(layers.len().saturating_mul(20))
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
        for lt in &linetypes {
            total_bytes = total_bytes
                .checked_add(16usize.saturating_add(lt.dashes.len().saturating_mul(8)))
                .ok_or(Error::OutOfMemory {
                    requested: usize::MAX,
                })?;
        }
        total_bytes = total_bytes
            .checked_add(text_styles.len().saturating_mul(36))
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
        total_bytes = total_bytes
            .checked_add(blocks.len().saturating_mul(84))
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
        total_bytes = total_bytes
            .checked_add(layouts.len().saturating_mul(58))
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;

        let mut out = try_vec_with_capacity::<u8>(total_bytes)?;
        out.extend_from_slice(&TABLES_MAGIC);
        out.extend_from_slice(&TABLE_CHUNK_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        // 1. Layers
        write_len_u32(&mut out, layers.len())?;
        for layer in layers {
            out.extend_from_slice(&layer.id.0.to_le_bytes());
            out.extend_from_slice(&layer.name.0.to_le_bytes());
            out.extend_from_slice(&layer.color.to_bytes());
            out.extend_from_slice(&layer.linetype_id.0.to_le_bytes());
            out.extend_from_slice(&layer.lineweight.to_le_bytes());
            out.extend_from_slice(&layer.flags.bits().to_le_bytes());
        }

        // 2. Linetypes
        write_len_u32(&mut out, linetypes.len())?;
        for lt in linetypes {
            out.extend_from_slice(&lt.id.0.to_le_bytes());
            out.extend_from_slice(&lt.name.0.to_le_bytes());
            out.extend_from_slice(&lt.description.0.to_le_bytes());
            write_len_u32(&mut out, lt.dashes.len())?;
            for &dash in &lt.dashes {
                out.extend_from_slice(&dash.to_le_bytes());
            }
        }

        // 3. Text styles
        write_len_u32(&mut out, text_styles.len())?;
        for style in text_styles {
            out.extend_from_slice(&style.id.0.to_le_bytes());
            out.extend_from_slice(&style.name.0.to_le_bytes());
            out.extend_from_slice(&style.font.0.to_le_bytes());
            out.extend_from_slice(&style.fixed_height.to_le_bytes());
            out.extend_from_slice(&style.width_factor.to_le_bytes());
            out.extend_from_slice(&style.oblique_angle.to_le_bytes());
        }

        // 4. Block definitions
        write_len_u32(&mut out, blocks.len())?;
        for block in blocks {
            out.extend_from_slice(&block.id.0.to_le_bytes());
            out.extend_from_slice(&block.name.0.to_le_bytes());
            for v in block.base_point {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in block.local_aabb.min {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in block.local_aabb.max {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&block.space_id.0.to_le_bytes());
        }

        // 5. Layouts
        write_len_u32(&mut out, layouts.len())?;
        for layout in layouts {
            out.extend_from_slice(&layout.space_id.0.to_le_bytes());
            out.extend_from_slice(&layout.name.0.to_le_bytes());
            out.push(layout.kind.to_u8());
            out.push(u8::from(layout.active));
            for v in layout.extents.min {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in layout.extents.max {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }

        Ok(out)
    }

    /// Decodes a `Tables` chunk with full validation and DoS bounds.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: limits.max_chunk_uncompressed_len,
                requested: bytes.len() as u64,
            });
        }
        let mut cursor = TableCursor::new(bytes);
        if cursor.read_exact::<4>()? != TABLES_MAGIC {
            return Err(Error::InvalidData("invalid Tables chunk magic"));
        }
        if cursor.read_u16()? != TABLE_CHUNK_VERSION {
            return Err(Error::InvalidData("unsupported Tables chunk version"));
        }
        let _reserved = cursor.read_u16()?;

        // 1. Layers
        let layer_count = read_bounded_count(&mut cursor, "layers", MAX_TABLE_ENTRIES, budget)?;
        let mut layers = try_vec_with_capacity::<Layer>(layer_count)?;
        for _ in 0..layer_count {
            let id = LayerId(cursor.read_u32()?);
            let name = StringId(cursor.read_u32()?);
            let color = Color::from_bytes(cursor.read_exact::<4>()?)?;
            let linetype_id = LinetypeId(cursor.read_u32()?);
            let lineweight = cursor.read_i16()?;
            let flags = LayerFlags::from_bits(cursor.read_u16()?);
            layers.push(Layer {
                id,
                name,
                color,
                linetype_id,
                lineweight,
                flags,
            });
        }

        // 2. Linetypes
        let lt_count = read_bounded_count(&mut cursor, "linetypes", MAX_TABLE_ENTRIES, budget)?;
        let mut linetypes = try_vec_with_capacity::<Linetype>(lt_count)?;
        for _ in 0..lt_count {
            let id = LinetypeId(cursor.read_u32()?);
            let name = StringId(cursor.read_u32()?);
            let description = StringId(cursor.read_u32()?);
            let dash_count =
                read_bounded_count(&mut cursor, "linetype_dashes", MAX_LINETYPE_DASHES, budget)?;
            let mut dashes = try_vec_with_capacity::<f64>(dash_count)?;
            for _ in 0..dash_count {
                dashes.push(cursor.read_finite_f64("linetype.dash")?);
            }
            linetypes.push(Linetype {
                id,
                name,
                description,
                dashes,
            });
        }

        // 3. Text styles
        let style_count =
            read_bounded_count(&mut cursor, "text_styles", MAX_TABLE_ENTRIES, budget)?;
        let mut text_styles = try_vec_with_capacity::<TextStyle>(style_count)?;
        for _ in 0..style_count {
            let id = TextStyleId(cursor.read_u32()?);
            let name = StringId(cursor.read_u32()?);
            let font = StringId(cursor.read_u32()?);
            let fixed_height = cursor.read_finite_f64("text_style.fixed_height")?;
            let width_factor = cursor.read_finite_f64("text_style.width_factor")?;
            let oblique_angle = cursor.read_finite_f64("text_style.oblique_angle")?;
            text_styles.push(TextStyle {
                id,
                name,
                font,
                fixed_height,
                width_factor,
                oblique_angle,
            });
        }

        // 4. Block definitions
        let block_count = read_bounded_count(&mut cursor, "blocks", MAX_TABLE_ENTRIES, budget)?;
        let mut blocks = try_vec_with_capacity::<BlockDefinition>(block_count)?;
        for _ in 0..block_count {
            let id = BlockId(cursor.read_u32()?);
            let name = StringId(cursor.read_u32()?);
            let base_point = cursor.read_finite_point3("block.base_point")?;
            let min = cursor.read_finite_point3("block.local_aabb.min")?;
            let max = cursor.read_finite_point3("block.local_aabb.max")?;
            let local_aabb = Aabb3::new(min, max)?;
            let space_id = SpaceId(cursor.read_u32()?);
            blocks.push(BlockDefinition {
                id,
                name,
                base_point,
                local_aabb,
                space_id,
            });
        }

        // 5. Layouts
        let layout_count = read_bounded_count(&mut cursor, "layouts", MAX_TABLE_ENTRIES, budget)?;
        let mut layouts = try_vec_with_capacity::<Layout>(layout_count)?;
        for _ in 0..layout_count {
            let space_id = SpaceId(cursor.read_u32()?);
            let name = StringId(cursor.read_u32()?);
            let kind = LayoutKind::from_u8(cursor.read_u8()?)?;
            let active_byte = cursor.read_u8()?;
            let active = match active_byte {
                0 => false,
                1 => true,
                _ => return Err(Error::InvalidData("invalid layout active boolean")),
            };
            let min = cursor.read_finite_point3("layout.extents.min")?;
            let max = cursor.read_finite_point3("layout.extents.max")?;
            let extents = Aabb3::new(min, max)?;
            layouts.push(Layout {
                space_id,
                name,
                kind,
                extents,
                active,
            });
        }

        if cursor.remaining() != 0 {
            return Err(Error::InvalidData(
                "unexpected trailing bytes in Tables chunk",
            ));
        }

        let tables = Self {
            layers,
            linetypes,
            text_styles,
            blocks,
            layouts,
        };
        tables.validate()?;
        Ok(tables)
    }
}

pub(crate) fn validate_finite_f64(value: f64, label: &'static str) -> Result<f64> {
    if !value.is_finite() {
        return Err(Error::InvalidData(label));
    }
    Ok(value)
}

pub(crate) fn validate_finite_point2(point: [f64; 2], label: &'static str) -> Result<[f64; 2]> {
    validate_finite_f64(point[0], label)?;
    validate_finite_f64(point[1], label)?;
    Ok(point)
}

pub(crate) fn validate_finite_point3(point: [f64; 3], label: &'static str) -> Result<[f64; 3]> {
    validate_finite_f64(point[0], label)?;
    validate_finite_f64(point[1], label)?;
    validate_finite_f64(point[2], label)?;
    Ok(point)
}

fn write_len_u32(out: &mut Vec<u8>, len: usize) -> Result<()> {
    let val = u32::try_from(len).map_err(|_| Error::InvalidData("table length exceeds u32"))?;
    out.extend_from_slice(&val.to_le_bytes());
    Ok(())
}

fn read_bounded_count(
    cursor: &mut TableCursor<'_>,
    resource: &'static str,
    max: usize,
    budget: &mut WorkBudget,
) -> Result<usize> {
    let count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if count > max {
        return Err(Error::BudgetExceeded {
            resource,
            limit: max as u64,
            requested: count as u64,
        });
    }
    budget.pay(count as u64)?;
    Ok(count)
}

struct TableCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> TableCursor<'a> {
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

    fn read_i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.read_exact::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_exact::<4>()?))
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
