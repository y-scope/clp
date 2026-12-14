//! The archives that the CLP database selects.

use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveTimestampRange;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;

/// The metadata of an archive as the archive manager selects it.
#[derive(Debug)]
pub struct ArchiveForView {
    pub id: ArchiveId,
    pub dataset_id: DatasetId,
    pub uuid: ArchiveUuid,
    pub timestamp_range: ArchiveTimestampRange,
}

/// The metadata of an archive selected for a query.
#[derive(Debug)]
pub struct ArchiveToQuery {
    pub id: ArchiveId,
    pub uuid: ArchiveUuid,
    pub num_uncompressed_bytes: u64,
    pub end_timestamp_millisecs: i64,
}
