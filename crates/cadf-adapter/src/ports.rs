//! Core host reader/writer traits and optional capability ports.

use alloc::vec::Vec;

use cadf::{
    CoreTables, CustomEntityEnvelope, Entity, EntityId, ExtensionStore, Metadata, SpaceId,
    StringPool,
};

use crate::capabilities::HostCapabilities;
use crate::error::AdapterResult;

/// Optional capability port for reading and writing per-space relative draw order.
pub trait DrawOrderPort {
    /// Returns the ordered list of entity identifiers for `space_id` from back to front.
    fn read_draw_order(&mut self, space_id: SpaceId) -> AdapterResult<Vec<EntityId>>;

    /// Applies relative draw order (`ordered_ids`, back to front) within `space_id`.
    fn write_draw_order(
        &mut self,
        space_id: SpaceId,
        ordered_ids: &[EntityId],
    ) -> AdapterResult<()>;
}

/// Optional capability port for persistent host handle (`u64`) <-> `cadf::EntityId` mapping.
pub trait PersistentHandlePort {
    /// Returns known `(host_handle, entity_id)` mappings from the host database.
    fn read_handle_mappings(&mut self) -> AdapterResult<Vec<(u64, EntityId)>>;

    /// Records a persistent `(host_handle, entity_id)` mapping in the host database.
    fn write_handle_mapping(&mut self, host_handle: u64, entity_id: EntityId) -> AdapterResult<()>;
}

/// Optional capability port for opaque `ExtensionRecord` and sidecar data preservation.
pub trait ExtensionDataPort {
    /// Reads preserved extension declarations and records from the host sidecar.
    fn read_extensions(&mut self) -> AdapterResult<ExtensionStore>;

    /// Writes extension declarations and records to the host sidecar.
    fn write_extensions(&mut self, store: &ExtensionStore) -> AdapterResult<()>;
}

/// Optional capability port for `CustomEntityEnvelope` payload preservation.
pub trait CustomEntityPort {
    /// Reads custom entity envelopes from the host sidecar.
    fn read_custom_entities(&mut self) -> AdapterResult<Vec<CustomEntityEnvelope>>;

    /// Writes custom entity envelopes to the host sidecar.
    fn write_custom_entities(&mut self, envelopes: &[CustomEntityEnvelope]) -> AdapterResult<()>;
}

/// Optional capability port for cooperative progress reporting and cancellation.
pub trait ProgressPort {
    /// Reports progress for a named pipeline stage.
    fn on_progress(&mut self, completed: u64, total: u64, stage: &str);

    /// Returns `true` if the caller requested cancellation.
    fn is_cancelled(&self) -> bool;
}

/// Required trait implemented by host adapters that export a host drawing into a CADF `Document`.
pub trait HostReader {
    /// Returns the capabilities advertised by this host reader.
    fn capabilities(&self) -> HostCapabilities;

    /// Reads document metadata and interns any referenced strings into `strings`.
    fn read_metadata(&mut self, strings: &mut StringPool) -> AdapterResult<Metadata>;

    /// Reads core symbol tables and interns any referenced strings into `strings`.
    fn read_tables(&mut self, strings: &mut StringPool) -> AdapterResult<CoreTables>;

    /// Streams host entities in deterministic batches of at most `batch_size` into `sink`.
    fn read_entities(
        &mut self,
        strings: &mut StringPool,
        batch_size: usize,
        sink: &mut dyn FnMut(SpaceId, Vec<Entity>) -> AdapterResult<()>,
    ) -> AdapterResult<()>;

    /// Optional draw-order capability port.
    fn draw_order_port(&mut self) -> Option<&mut dyn DrawOrderPort> {
        None
    }

    /// Optional persistent-handle capability port.
    fn persistent_handle_port(&mut self) -> Option<&mut dyn PersistentHandlePort> {
        None
    }

    /// Optional extension-data capability port.
    fn extension_data_port(&mut self) -> Option<&mut dyn ExtensionDataPort> {
        None
    }

    /// Optional custom-entity capability port.
    fn custom_entity_port(&mut self) -> Option<&mut dyn CustomEntityPort> {
        None
    }

    /// Optional progress/cancellation capability port.
    fn progress_port(&mut self) -> Option<&mut dyn ProgressPort> {
        None
    }
}

/// Required trait implemented by host adapters that import a CADF `Document` into a host drawing.
pub trait HostWriter {
    /// Returns the capabilities advertised by this host writer.
    fn capabilities(&self) -> HostCapabilities;

    /// Initializes a host write transaction.
    fn begin_write(&mut self) -> AdapterResult<()>;

    /// Writes document-level metadata and units to the host.
    fn write_metadata(&mut self, metadata: &Metadata, strings: &StringPool) -> AdapterResult<()>;

    /// Writes core symbol tables to the host.
    ///
    /// `tables.blocks` is guaranteed to be topologically ordered leaf-first by the pipeline.
    fn write_tables(&mut self, tables: &CoreTables, strings: &StringPool) -> AdapterResult<()>;

    /// Writes a deterministic batch of entities belonging to `space_id`.
    fn write_entities(
        &mut self,
        space_id: SpaceId,
        entities: &[Entity],
        strings: &StringPool,
    ) -> AdapterResult<()>;

    /// Finalizes the host write transaction.
    fn finish_write(&mut self) -> AdapterResult<()>;

    /// Optional draw-order capability port.
    fn draw_order_port(&mut self) -> Option<&mut dyn DrawOrderPort> {
        None
    }

    /// Optional persistent-handle capability port.
    fn persistent_handle_port(&mut self) -> Option<&mut dyn PersistentHandlePort> {
        None
    }

    /// Optional extension-data capability port.
    fn extension_data_port(&mut self) -> Option<&mut dyn ExtensionDataPort> {
        None
    }

    /// Optional custom-entity capability port.
    fn custom_entity_port(&mut self) -> Option<&mut dyn CustomEntityPort> {
        None
    }

    /// Optional progress/cancellation capability port.
    fn progress_port(&mut self) -> Option<&mut dyn ProgressPort> {
        None
    }
}
