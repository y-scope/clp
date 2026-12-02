//! The error type of every CLP database operation.

use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetConfig;

use crate::types::InvalidArchiveTimestampRangeError;

/// An error returned by a CLP database operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The dataset is marked as deleted.
    #[error("the dataset is marked as deleted")]
    DatasetDeleted,

    /// No live dataset has the given ID or name.
    #[error("no live dataset has the given ID or name")]
    DatasetNotFound,

    /// A stored archive row has a begin timestamp after its end timestamp.
    #[error("invalid stored archive timestamp range: {0}")]
    InvalidArchiveTimestampRange(#[source] InvalidArchiveTimestampRangeError),

    /// [`create_or_get_dataset`](crate::DatasetManagement::create_or_get_dataset) found the
    /// dataset, but with other settings than requested.
    #[error("the dataset exists with other settings than requested: {existing:?}")]
    DatasetConfigMismatch { existing: DatasetConfig },

    /// [`find_archive_ids_by_uuids`](crate::ArchiveLookup::find_archive_ids_by_uuids) found more
    /// than one archive with the same UUID.
    #[error("more than one archive has the UUID {uuid}")]
    AmbiguousArchiveUuid { uuid: ArchiveUuid },

    /// Any other `sqlx` error, e.g. a lost connection, a failed statement, or a column value that
    /// fails to decode.
    #[error("sqlx error: {0}")]
    Sqlx(#[from] sqlx::Error),
}
