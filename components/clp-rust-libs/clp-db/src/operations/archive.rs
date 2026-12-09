//! The archive operations: [`ArchiveLookup`] and [`ArchiveManagement`].

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::TimeRange;

use crate::error::Error;
use crate::types::ArchiveForQuery;
use crate::types::ArchiveForView;
use crate::types::NewArchive;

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
    /// after `retention_cutoff_millisecs` (no bound if `None`), ordered by descending end
    /// timestamp, on success. Archives without timestamps pass the retention bound and come last.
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
    ) -> Result<Vec<ArchiveForQuery>, Error>;

    /// # Parameters
    ///
    /// * `dataset_id` - The dataset whose archives to select.
    /// * `time_range` - The range that the selected archives' timestamp ranges lie within.
    ///
    /// # Returns
    ///
    /// The archives of the live dataset whose begin timestamp is at or after `time_range`'s begin
    /// and whose end timestamp is at or before its end, on success. A missing bound of `time_range`
    /// leaves that side unbounded.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a selected archive's stored begin timestamp is after its
    ///   end timestamp. Such an archive is selected only if its begin timestamp is also at or
    ///   before `time_range`'s end.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn find_archives_by_time_range(
        &mut self,
        dataset_id: DatasetId,
        time_range: &TimeRange,
    ) -> Result<Vec<ArchiveForView>, Error>;

    /// Looks up archives by ID, across datasets.
    ///
    /// # Parameters
    ///
    /// * `ids` - The IDs of the archives to look up.
    ///
    /// # Returns
    ///
    /// The metadata of the archives of live datasets among `ids`, keyed by ID, on success. IDs that
    /// match no archive of a live dataset are absent.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a selected archive's stored begin timestamp is after its
    ///   end timestamp.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn find_archives_by_ids(
        &mut self,
        ids: &[ArchiveId],
    ) -> Result<HashMap<ArchiveId, ArchiveForView>, Error>;

    /// Resolves archive UUIDs to archive IDs within one live dataset. It exists only for the
    /// archive management CLI's UUID mode, for compatibility; new APIs take archive IDs.
    ///
    /// # Parameters
    ///
    /// * `dataset_id` - The dataset that the archives belong to.
    /// * `uuids` - The UUIDs of the archives to resolve.
    ///
    /// # Returns
    ///
    /// The IDs of the dataset's archives among `uuids`, keyed by UUID, on success. UUIDs that match
    /// no archive of the dataset are absent.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::AmbiguousArchiveUuid`] if more than one archive of the dataset has the same UUID.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn find_archive_ids_by_uuids(
        &mut self,
        dataset_id: DatasetId,
        uuids: &[ArchiveUuid],
    ) -> Result<HashMap<ArchiveUuid, ArchiveId>, Error>;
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

    /// Deletes the archives with the given IDs, across datasets: their `clp_archives` rows, then
    /// their `clp_long_span_archives` rows. It locks each deleted row exclusively until the
    /// transaction ends, in ascending ID order within each table, and locks no dataset. Its gap
    /// locks depend on the isolation level:
    ///
    /// * Under `REPEATABLE READ`, a deletion may also lock the gap after the last row of an index
    ///   page.
    /// * Under `READ COMMITTED`, a deletion takes no gap locks.
    ///
    /// An archive with inconsistent stored metadata, such as a begin timestamp after its end
    /// timestamp or a missing `clp_long_span_archives` row, is deleted as it is, rather than
    /// failing the call.
    ///
    /// # Parameters
    ///
    /// * `ids` - The IDs of the archives to delete.
    ///
    /// # Returns
    ///
    /// The number of distinct archives among `ids` that this call deleted, on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn delete_archives(&mut self, ids: &[ArchiveId]) -> Result<u64, Error>;
}
