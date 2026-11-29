//! Pre-write document validation: iterative Kahn block topological sort,
//! space ID disjointness, and global `EntityId` uniqueness.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use cadf::{BlockDefinition, BlockId, CoreTables, Document, Entity, EntityGeometry, SpaceId};

use crate::error::{AdapterError, AdapterResult};

/// Performs an iterative Kahn topological sort over the `BlockDefinition` -> `BlockInsert`
/// dependency graph, returning block IDs in **leaf-first** order (dependencies before dependents).
///
/// Uses zero recursion so deeply nested block trees cannot overflow the stack, and rejects
/// cyclic block references deterministically with [`AdapterError::CyclicBlockReference`].
pub fn toposort_blocks(
    blocks: &[BlockDefinition],
    spaces: &BTreeMap<SpaceId, Vec<Entity>>,
) -> AdapterResult<Vec<BlockId>> {
    let mut block_space: BTreeMap<BlockId, SpaceId> = BTreeMap::new();
    let mut in_degree: BTreeMap<BlockId, usize> = BTreeMap::new();
    // dependents[dep] = set of blocks that reference `dep` (so `dep` must come before them).
    let mut dependents: BTreeMap<BlockId, BTreeSet<BlockId>> = BTreeMap::new();

    for blk in blocks {
        block_space.insert(blk.id, blk.space_id);
        in_degree.entry(blk.id).or_insert(0);
        dependents.entry(blk.id).or_default();
    }

    for (&blk_id, &sp_id) in &block_space {
        let Some(ents) = spaces.get(&sp_id) else {
            continue;
        };
        let mut deps_seen = BTreeSet::new();
        for ent in ents {
            if let EntityGeometry::BlockInsert { block_id: dep, .. } = ent.geometry {
                if block_space.contains_key(&dep) && deps_seen.insert(dep) {
                    dependents.entry(dep).or_default().insert(blk_id);
                    if let Some(deg) = in_degree.get_mut(&blk_id) {
                        *deg += 1;
                    }
                }
            }
        }
    }

    // Use BTreeSet as a deterministic min-heap of zero-indegree blocks.
    let mut ready: BTreeSet<BlockId> = in_degree
        .iter()
        .filter_map(|(&id, &deg)| if deg == 0 { Some(id) } else { None })
        .collect();

    let mut ordered = Vec::with_capacity(block_space.len());
    while let Some(next_id) = ready.pop_first() {
        ordered.push(next_id);
        if let Some(children) = dependents.get(&next_id) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(&child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child);
                    }
                }
            }
        }
    }

    if ordered.len() != block_space.len() {
        let cycle: Vec<BlockId> = in_degree
            .into_iter()
            .filter_map(|(id, deg)| if deg > 0 { Some(id) } else { None })
            .collect();
        return Err(AdapterError::CyclicBlockReference { cycle });
    }

    Ok(ordered)
}

/// Verifies that `BlockDefinition::space_id` and `Layout::space_id` sets are strictly disjoint.
pub fn validate_space_id_disjointness(tables: &CoreTables) -> AdapterResult<()> {
    let layout_spaces: BTreeSet<SpaceId> = tables.layouts.iter().map(|l| l.space_id).collect();
    for blk in &tables.blocks {
        if layout_spaces.contains(&blk.space_id) {
            return Err(AdapterError::SpaceIdConflict {
                space_id: blk.space_id,
            });
        }
    }
    Ok(())
}

/// Verifies that every `EntityId` across all spaces and custom entity envelopes is globally unique.
pub fn validate_global_entity_id_uniqueness(doc: &Document) -> AdapterResult<()> {
    let mut seen = BTreeSet::new();
    for entities in doc.spaces.values() {
        for ent in entities {
            let eid = ent.common.entity_id;
            if !seen.insert(eid) {
                return Err(AdapterError::DuplicateEntityId { entity_id: eid });
            }
        }
    }
    for ce in &doc.extensions.custom_entities {
        let eid = ce.entity_id;
        if !seen.insert(eid) {
            return Err(AdapterError::DuplicateEntityId { entity_id: eid });
        }
    }
    Ok(())
}

/// Runs all pre-write safety guards on `doc` and returns the leaf-first block topological order.
pub fn validate_document_for_host_write(doc: &Document) -> AdapterResult<Vec<BlockId>> {
    doc.tables.validate()?;
    validate_space_id_disjointness(&doc.tables)?;
    validate_global_entity_id_uniqueness(doc)?;
    toposort_blocks(&doc.tables.blocks, &doc.spaces)
}
