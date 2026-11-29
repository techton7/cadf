//! High-level read/write orchestration pipelines connecting [`cadf::Document`] with
//! [`HostReader`] and [`HostWriter`] implementations.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;

use cadf::{BlockDefinition, BlockId, Document, Entity, EntityId, IdGenerator, SpaceId};

use crate::capabilities::FallbackPolicy;
use crate::error::{AdapterDiagnostic, AdapterError, AdapterResult, DiagnosticCode};
use crate::fallback::{apply_fallbacks_for_entity, lower_custom_entity_to_proxy};
use crate::ports::{HostReader, HostWriter};
use crate::validate::validate_document_for_host_write;

/// Summary report returned by [`read_document_from_host`] and [`write_document_to_host`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdapterReport {
    /// Structured warnings and informational diagnostics emitted during translation.
    pub diagnostics: Vec<AdapterDiagnostic>,
    /// Total number of core entities processed (after fallback expansion, if any).
    pub entities_processed: usize,
    /// Total number of custom entity envelopes processed.
    pub custom_entities_processed: usize,
}

/// Reads a complete [`Document`] from a [`HostReader`], invoking optional capability ports
/// (`DrawOrderPort`, `ExtensionDataPort`, `CustomEntityPort`, `ProgressPort`) when advertised.
pub fn read_document_from_host(
    reader: &mut dyn HostReader,
    batch_size: usize,
) -> AdapterResult<(Document, AdapterReport)> {
    let caps = reader.capabilities();
    let effective_batch = batch_size.max(1);
    let mut doc = Document::new();
    let mut report = AdapterReport::default();

    if let Some(progress) = reader.progress_port() {
        if progress.is_cancelled() {
            return Err(AdapterError::Cancelled);
        }
        progress.on_progress(0, 4, "metadata");
    }

    doc.metadata = reader.read_metadata(&mut doc.strings)?;

    if let Some(progress) = reader.progress_port() {
        if progress.is_cancelled() {
            return Err(AdapterError::Cancelled);
        }
        progress.on_progress(1, 4, "tables");
    }

    doc.tables = reader.read_tables(&mut doc.strings)?;

    if let Some(progress) = reader.progress_port() {
        if progress.is_cancelled() {
            return Err(AdapterError::Cancelled);
        }
        progress.on_progress(2, 4, "entities");
    }

    let mut entity_count = 0usize;
    let mut sink = |space_id: SpaceId, batch: Vec<Entity>| -> AdapterResult<()> {
        entity_count = entity_count.saturating_add(batch.len());
        doc.spaces.entry(space_id).or_default().extend(batch);
        Ok(())
    };
    reader.read_entities(&mut doc.strings, effective_batch, &mut sink)?;
    report.entities_processed = entity_count;

    // Optional draw order port: re-index draw_order monotonically from host order.
    if caps.supports_draw_order {
        let space_ids: Vec<SpaceId> = doc.spaces.keys().copied().collect();
        if let Some(draw_port) = reader.draw_order_port() {
            for sp in space_ids {
                let ordered = draw_port.read_draw_order(sp)?;
                if !ordered.is_empty() {
                    let order_map: BTreeMap<EntityId, u32> = ordered
                        .iter()
                        .enumerate()
                        .map(|(idx, &eid)| (eid, idx as u32))
                        .collect();
                    if let Some(ents) = doc.spaces.get_mut(&sp) {
                        let fallback_base = ordered.len() as u32;
                        for (idx, ent) in ents.iter_mut().enumerate() {
                            if let Some(&ord) = order_map.get(&ent.common.entity_id) {
                                ent.common.draw_order = ord;
                            } else {
                                ent.common.draw_order = fallback_base.saturating_add(idx as u32);
                            }
                        }
                    }
                }
            }
        }
    }

    // Optional extension data port.
    if caps.supports_extensions {
        if let Some(ext_port) = reader.extension_data_port() {
            doc.extensions = ext_port.read_extensions()?;
        }
    }

    // Optional custom entity port.
    if caps.supports_custom_entities {
        if let Some(ce_port) = reader.custom_entity_port() {
            let custom_entities = ce_port.read_custom_entities()?;
            report.custom_entities_processed = custom_entities.len();
            if !custom_entities.is_empty() {
                doc.extensions.custom_entities = custom_entities;
            }
        }
    }

    if let Some(progress) = reader.progress_port() {
        progress.on_progress(4, 4, "done");
    }

    Ok((doc, report))
}

/// Validates `doc`, orders block definitions leaf-first, negotiates capabilities and fallback
/// lowering, and writes the document to a [`HostWriter`].
pub fn write_document_to_host(
    doc: &Document,
    writer: &mut dyn HostWriter,
    batch_size: usize,
) -> AdapterResult<AdapterReport> {
    let caps = writer.capabilities();
    caps.lowering.validate()?;
    let effective_batch = batch_size.max(1);

    // 1. Pre-write safety guards (disjointness, global EntityId uniqueness, Kahn block topo-order).
    let block_order = validate_document_for_host_write(doc)?;

    let mut report = AdapterReport::default();
    let mut id_gen = IdGenerator::new(0x5052_4F58_5900_0001);

    if let Some(progress) = writer.progress_port() {
        if progress.is_cancelled() {
            return Err(AdapterError::Cancelled);
        }
        progress.on_progress(0, 5, "begin");
    }

    writer.begin_write()?;
    writer.write_metadata(&doc.metadata, &doc.strings)?;

    // Reorder blocks into leaf-first topological order before passing tables to host.
    let mut tables_ordered = doc.tables.clone();
    let blk_by_id: BTreeMap<BlockId, &BlockDefinition> =
        doc.tables.blocks.iter().map(|b| (b.id, b)).collect();
    tables_ordered.blocks = block_order
        .iter()
        .filter_map(|id| blk_by_id.get(id).copied().cloned())
        .collect();
    writer.write_tables(&tables_ordered, &doc.strings)?;

    if let Some(progress) = writer.progress_port() {
        if progress.is_cancelled() {
            return Err(AdapterError::Cancelled);
        }
        progress.on_progress(2, 5, "entities");
    }

    // Write entities per space in deterministic (draw_order, entity_id) order.
    // Write block spaces first (in leaf-first order), then remaining spaces.
    let mut ordered_spaces: Vec<SpaceId> = Vec::with_capacity(doc.spaces.len());
    for blk in &tables_ordered.blocks {
        if doc.spaces.contains_key(&blk.space_id) && !ordered_spaces.contains(&blk.space_id) {
            ordered_spaces.push(blk.space_id);
        }
    }
    for &sp in doc.spaces.keys() {
        if !ordered_spaces.contains(&sp) {
            ordered_spaces.push(sp);
        }
    }

    let mut space_draw_orders: BTreeMap<SpaceId, Vec<EntityId>> = BTreeMap::new();

    for sp in ordered_spaces {
        if let Some(progress) = writer.progress_port() {
            if progress.is_cancelled() {
                return Err(AdapterError::Cancelled);
            }
        }
        let Some(ents) = doc.spaces.get(&sp) else {
            continue;
        };
        let mut sorted_ents: Vec<&Entity> = ents.iter().collect();
        sorted_ents.sort_by_key(|e| (e.common.draw_order, e.common.entity_id));

        let mut lowered_all = Vec::with_capacity(sorted_ents.len());
        for ent in sorted_ents {
            let expanded =
                apply_fallbacks_for_entity(ent, &caps, &mut id_gen, &mut report.diagnostics)?;
            lowered_all.extend(expanded);
        }

        let draw_ids: Vec<EntityId> = lowered_all.iter().map(|e| e.common.entity_id).collect();
        space_draw_orders.insert(sp, draw_ids);

        for chunk in lowered_all.chunks(effective_batch) {
            writer.write_entities(sp, chunk, &doc.strings)?;
        }
        report.entities_processed = report.entities_processed.saturating_add(lowered_all.len());
    }

    // Handle CustomEntityEnvelopes: native port or proxy fallback.
    if !doc.extensions.custom_entities.is_empty() {
        if caps.supports_custom_entities {
            if let Some(ce_port) = writer.custom_entity_port() {
                ce_port.write_custom_entities(&doc.extensions.custom_entities)?;
                report.custom_entities_processed = doc.extensions.custom_entities.len();
            } else {
                handle_custom_entity_fallback(doc, writer, &caps, &mut id_gen, &mut report)?;
            }
        } else {
            handle_custom_entity_fallback(doc, writer, &caps, &mut id_gen, &mut report)?;
        }
    }

    // Optional DrawOrderPort.
    if caps.supports_draw_order {
        if let Some(draw_port) = writer.draw_order_port() {
            for (sp, ordered_ids) in &space_draw_orders {
                if !ordered_ids.is_empty() {
                    draw_port.write_draw_order(*sp, ordered_ids)?;
                }
            }
        }
    }

    // Optional ExtensionDataPort.
    if !doc.extensions.records.is_empty() || !doc.blobs.is_empty() {
        let written = if caps.supports_extensions {
            if let Some(ext_port) = writer.extension_data_port() {
                ext_port.write_extensions(&doc.extensions)?;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !written {
            if caps.fallback_policy == FallbackPolicy::StrictReject {
                return Err(AdapterError::UnsupportedFeature {
                    feature: "ExtensionRecord",
                    entity_id: None,
                });
            }
            report.diagnostics.push(AdapterDiagnostic::warning(
                DiagnosticCode::UnmappedPropertyDropped,
                None,
                format!(
                    "Host lacks ExtensionDataPort; {} extension record(s) and {} blob(s) not written",
                    doc.extensions.records.len(),
                    doc.blobs.len()
                ),
            ));
        }
    }

    writer.finish_write()?;

    if let Some(progress) = writer.progress_port() {
        progress.on_progress(5, 5, "done");
    }

    Ok(report)
}

fn handle_custom_entity_fallback(
    doc: &Document,
    writer: &mut dyn HostWriter,
    caps: &crate::capabilities::HostCapabilities,
    id_gen: &mut IdGenerator,
    report: &mut AdapterReport,
) -> AdapterResult<()> {
    for env in &doc.extensions.custom_entities {
        if caps.fallback_policy == FallbackPolicy::StrictReject {
            return Err(AdapterError::UnsupportedFeature {
                feature: "CustomEntityEnvelope",
                entity_id: Some(env.entity_id),
            });
        }
        let proxy = lower_custom_entity_to_proxy(env, &[], id_gen);
        writer.write_entities(env.space_id, &proxy, &doc.strings)?;
        report.custom_entities_processed = report.custom_entities_processed.saturating_add(1);
        report.entities_processed = report.entities_processed.saturating_add(proxy.len());
        report.diagnostics.push(AdapterDiagnostic::warning(
            DiagnosticCode::CustomEntityProxied,
            Some(env.entity_id),
            "CustomEntityEnvelope lowered to proxy geometry".to_string(),
        ));
    }
    Ok(())
}
