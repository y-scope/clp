//! The archive operations: [`ArchiveLookup`] and [`ArchiveManagement`].

use async_trait::async_trait;
use clp_rust_utils::archive::NewArchive;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::TimeRange;

use crate::error::Error;
use crate::types::ArchiveToQuery;

/// Operations that view archive metadata. They skip the archives of datasets marked as deleted.
#[async_trait]
pub trait ArchiveLookup {
    /// # Parameters
    ///
    /// * `dataset_id` - The dataset whose archives to select.
    /// * `time_range` - The query's time range.
    /// * `retention_cutoff_millisecs` - The earliest end timestamp that a selected archive may
    ///   have, or `None` if there is no retention bound. The caller computes it from the retention
    ///   period.
    ///
    /// # Returns
    ///
    /// The archives of the live dataset that overlap `time_range` and whose end timestamp is at or
    /// after `retention_cutoff_millisecs` (no bound if `None`), on success. Archives without
    /// timestamps pass the retention bound.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a selected archive's stored begin timestamp is after its
    ///   end timestamp.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn find_archives_for_query(
        &mut self,
        dataset_id: DatasetId,
        time_range: &TimeRange,
        retention_cutoff_millisecs: Option<i64>,
    ) -> Result<Vec<ArchiveToQuery>, Error>;
}

/// Operations that mutate archive metadata. Implemented only for
/// [`ClpDbTransaction`](crate::ClpDbTransaction): their changes take effect when the transaction
/// commits.
#[async_trait]
pub trait ArchiveManagement {
    /// Inserts the archives with `creation_timestamp_millisecs` from the DB clock, then a
    /// `clp_long_span_archives` row for each archive spanning more than 24 hours.
    ///
    /// It doesn't check whether the dataset exists or is live, and doesn't lock it.
    ///
    /// # Parameters
    ///
    /// * `dataset_id` - The dataset to insert the archives into.
    /// * `compression_job_id` - The compression job that produced the archives.
    /// * `archives` - The archives to insert.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if `clp_archives` rows that this call didn't insert have the
    ///   dataset, compression job and UUID of an inserted archive spanning more than 24 hours.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn insert_archives(
        &mut self,
        dataset_id: DatasetId,
        compression_job_id: CompressionJobId,
        archives: &[NewArchive],
    ) -> Result<(), Error>;
}
