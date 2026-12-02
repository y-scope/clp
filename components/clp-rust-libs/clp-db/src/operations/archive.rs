//! The implementations of the archive operations.

use std::num::NonZeroU32;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::TimeRange;

use super::ArchiveLookup;
use super::ArchiveManagement;
use crate::client::ClpDbHandle;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::types::ArchiveForQuery;
use crate::types::ArchiveForView;
use crate::types::NewArchive;

#[async_trait]
impl<HandleType: ClpDbHandle> ArchiveLookup for HandleType {
    async fn find_archives_for_query(
        &mut self,
        _dataset_id: DatasetId,
        _time_range: &TimeRange,
        _retention_period_minutes: Option<NonZeroU32>,
        _job_creation_timestamp_millisecs: i64,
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
    ) -> Result<Vec<Option<ArchiveForView>>, Error> {
        todo!("not implemented")
    }

    async fn find_archive_ids_by_uuids(
        &mut self,
        _dataset_id: DatasetId,
        _uuids: &[ArchiveUuid],
    ) -> Result<Vec<Option<ArchiveId>>, Error> {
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
