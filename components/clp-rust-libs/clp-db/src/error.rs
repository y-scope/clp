//! The error type of every CLP database operation.

use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetConfig;

/// An error returned by a CLP database operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No dataset has the given ID or name.
    #[error("no dataset has the given ID or name")]
    DatasetNotFound,

    /// The dataset with the given ID or name exists, but is marked as deleted.
    #[error("the dataset is marked as deleted")]
    DatasetDeleted,

    /// [`create_or_get_dataset`](crate::DatasetManagement::create_or_get_dataset) found the
    /// dataset, but with other settings than requested.
    #[error("the dataset exists with other settings than requested: {existing:?}")]
    DatasetConfigMismatch { existing: DatasetConfig },

    /// [`find_archive_ids_by_uuids`](crate::ArchiveLookup::find_archive_ids_by_uuids) found more
    /// than one archive with the same UUID.
    #[error("more than one archive has the UUID {uuid}")]
    AmbiguousArchiveUuid { uuid: ArchiveUuid },

    /// A stored row breaks an invariant that the library's writes keep.
    #[error("the stored data is corrupted: {0}")]
    CorruptedDbState(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// Uncategorized sqlx errors.
    #[error("uncategorized sqlx error: {0}")]
    Sqlx(#[from] sqlx::Error),
}
