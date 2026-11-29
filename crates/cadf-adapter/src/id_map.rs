//! Deterministic bidirectional mapping between persistent host handles (`u64`) and [`EntityId`].

use alloc::collections::BTreeMap;

use cadf::{EntityId, IdGenerator};

use crate::error::{AdapterError, AdapterResult};

/// Bidirectional persistent host handle (`u64`) <-> [`EntityId`] mapper.
///
/// Uses [`BTreeMap`] exclusively for deterministic iteration order and allocates fresh
/// nonzero [`EntityId`] values via [`IdGenerator`] when an unmapped host handle is seen.
#[derive(Debug, Clone)]
pub struct IdMap {
    host_to_cadf: BTreeMap<u64, EntityId>,
    cadf_to_host: BTreeMap<EntityId, u64>,
    generator: IdGenerator,
}

impl Default for IdMap {
    fn default() -> Self {
        Self::new(0x4341_4446_0000_0001)
    }
}

impl IdMap {
    /// Creates an empty [`IdMap`] with a deterministic [`IdGenerator`] seed.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            host_to_cadf: BTreeMap::new(),
            cadf_to_host: BTreeMap::new(),
            generator: IdGenerator::new(seed),
        }
    }

    /// Inserts an explicit `(host_handle, entity_id)` mapping.
    ///
    /// Rejects `entity_id == 0` or conflicting existing mappings.
    pub fn insert(&mut self, host_handle: u64, entity_id: EntityId) -> AdapterResult<()> {
        let _ = EntityId::new(entity_id.0)?;
        if let Some(&existing) = self.host_to_cadf.get(&host_handle) {
            if existing == entity_id {
                return Ok(());
            }
            return Err(AdapterError::DuplicateEntityId { entity_id });
        }
        if let Some(&existing_host) = self.cadf_to_host.get(&entity_id) {
            if existing_host == host_handle {
                return Ok(());
            }
            return Err(AdapterError::DuplicateEntityId { entity_id });
        }
        self.host_to_cadf.insert(host_handle, entity_id);
        self.cadf_to_host.insert(entity_id, host_handle);
        Ok(())
    }

    /// Looks up the [`EntityId`] for `host_handle`, or deterministically allocates a new
    /// collision-free nonzero [`EntityId`] if unmapped.
    pub fn get_or_allocate(&mut self, host_handle: u64) -> EntityId {
        if let Some(&eid) = self.host_to_cadf.get(&host_handle) {
            return eid;
        }
        let eid = loop {
            let candidate = self.generator.next_id();
            if !self.cadf_to_host.contains_key(&candidate) {
                break candidate;
            }
        };
        self.host_to_cadf.insert(host_handle, eid);
        self.cadf_to_host.insert(eid, host_handle);
        eid
    }

    /// Returns the mapped [`EntityId`] for `host_handle`, if present.
    #[must_use]
    pub fn entity_for_handle(&self, host_handle: u64) -> Option<EntityId> {
        self.host_to_cadf.get(&host_handle).copied()
    }

    /// Returns the mapped host handle for `entity_id`, if present.
    #[must_use]
    pub fn handle_for_entity(&self, entity_id: EntityId) -> Option<u64> {
        self.cadf_to_host.get(&entity_id).copied()
    }

    /// Returns the number of recorded handle mappings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.host_to_cadf.len()
    }

    /// Returns `true` if no handle mappings are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.host_to_cadf.is_empty()
    }

    /// Iterates over all `(host_handle, EntityId)` pairs in ascending `host_handle` order.
    pub fn iter(&self) -> impl Iterator<Item = (u64, EntityId)> + '_ {
        self.host_to_cadf.iter().map(|(&h, &e)| (h, e))
    }
}
