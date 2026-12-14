//! The archives that the CLP database selects.

use clp_rust_utils::archive::ArchiveUuid;

/// The metadata of an archive selected for a query.
#[derive(Debug)]
pub struct ArchiveToQuery {
    pub uuid: ArchiveUuid,
    pub num_uncompressed_bytes: u64,
    pub end_timestamp_millisecs: i64,
}
