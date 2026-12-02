//! The archive operations: [`ArchiveLookup`] and [`ArchiveManagement`].

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::TimeRange;

use crate::client::ClpDbHandle;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::types::ArchiveForQuery;
use crate::types::ArchiveForView;
use crate::types::NewArchive;

/// Reads of archives. Every read skips the archives of datasets marked as deleted.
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
    /// Returns an error if:
    ///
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
    /// Returns an error if:
    ///
    /// * [`Error::InvalidArchiveTimestampRange`] if a selected archive's stored begin timestamp is
    ///   after its end timestamp.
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
    /// Returns an error if:
    ///
    /// * [`Error::InvalidArchiveTimestampRange`] if a found archive's stored begin timestamp is
    ///   after its end timestamp.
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
    /// Returns an error if:
    ///
    /// * [`Error::AmbiguousArchiveUuid`] if more than one archive of the dataset has the same UUID.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn find_archive_ids_by_uuids(
        &mut self,
        dataset_id: DatasetId,
        uuids: &[ArchiveUuid],
    ) -> Result<HashMap<ArchiveUuid, ArchiveId>, Error>;
}

/// Writes to archives. Implemented only for [`ClpDbTransaction`]: the guarantees below last until
/// that transaction ends.
///
/// A connection doesn't implement it, so a write outside a transaction doesn't compile:
///
/// ```rust,compile_fail
/// fn require_archive_management<HandleType: clp_db::ArchiveManagement>() {}
/// require_archive_management::<clp_db::ClpDbConnection<'static>>();
/// ```
#[async_trait]
pub trait ArchiveManagement {
    /// Inserts the archives with `creation_timestamp_millisecs` from the DB clock, then a
    /// `clp_long_span_archives` row for each archive spanning more than 24 hours.
    ///
    /// Until this transaction ends, no other transaction can mark the dataset as deleted: a
    /// concurrent [`DatasetManagement::mark_dataset_deleted`] waits for it.
    ///
    /// # Parameters
    ///
    /// * `dataset_id` - The dataset to insert the archives into.
    /// * `compression_job_id` - The compression job that produced the archives.
    /// * `archives` - The archives to insert.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::DatasetNotFound`] if the dataset doesn't exist.
    /// * [`Error::DatasetDeleted`] if the dataset was marked as deleted before this call.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    ///
    /// [`DatasetManagement::mark_dataset_deleted`]: crate::DatasetManagement::mark_dataset_deleted
    async fn insert_archives(
        &mut self,
        dataset_id: DatasetId,
        compression_job_id: CompressionJobId,
        archives: &[NewArchive],
    ) -> Result<(), Error>;

    /// Deletes the archives with the given IDs, across datasets: their `clp_long_span_archives`
    /// rows, then their `clp_archives` rows. The deletion takes effect when this transaction
    /// commits.
    ///
    /// # Parameters
    ///
    /// * `ids` - The IDs of the archives to delete.
    ///
    /// # Returns
    ///
    /// The IDs among `ids` that match no archive, in input order, on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn delete_archives(&mut self, ids: &[ArchiveId]) -> Result<Vec<ArchiveId>, Error>;
}

#[async_trait]
impl<HandleType: ClpDbHandle> ArchiveLookup for HandleType {
    async fn find_archives_for_query(
        &mut self,
        _dataset_id: DatasetId,
        _time_range: &TimeRange,
        _retention_cutoff_millisecs: Option<i64>,
    ) -> Result<Vec<ArchiveForQuery>, Error> {
        todo!("not implemented")
    }

    async fn find_archives_by_time_range(
        &mut self,
        _dataset_id: DatasetId,
        _time_range: &TimeRange,
    ) -> Result<Vec<ArchiveForView>, Error> {
        todo!("not implemented")
    }

    async fn find_archives_by_ids(
        &mut self,
        _ids: &[ArchiveId],
    ) -> Result<HashMap<ArchiveId, ArchiveForView>, Error> {
        todo!("not implemented")
    }

    async fn find_archive_ids_by_uuids(
        &mut self,
        _dataset_id: DatasetId,
        _uuids: &[ArchiveUuid],
    ) -> Result<HashMap<ArchiveUuid, ArchiveId>, Error> {
        todo!("not implemented")
    }
}

#[async_trait]
impl ArchiveManagement for ClpDbTransaction<'_> {
    async fn insert_archives(
        &mut self,
        _dataset_id: DatasetId,
        _compression_job_id: CompressionJobId,
        _archives: &[NewArchive],
    ) -> Result<(), Error> {
        todo!("not implemented")
    }

    async fn delete_archives(&mut self, _ids: &[ArchiveId]) -> Result<Vec<ArchiveId>, Error> {
        todo!("not implemented")
    }
}
