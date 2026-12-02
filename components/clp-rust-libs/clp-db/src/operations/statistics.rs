//! The implementations of the metadata statistics.

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;

use super::MetadataStatistics;
use crate::client::ClpDbHandle;
use crate::error::Error;
use crate::types::ArchiveTimestampRange;
use crate::types::ColumnType;
use crate::types::SpaceSavings;

#[async_trait]
impl<HandleType: ClpDbHandle> MetadataStatistics for HandleType {
    async fn get_timestamp_bounds(
        &mut self,
        _dataset_ids: &[DatasetId],
    ) -> Result<Option<ArchiveTimestampRange>, Error> {
        todo!("not implemented")
    }

    async fn get_space_savings(&mut self) -> Result<SpaceSavings, Error> {
        todo!("not implemented")
    }

    async fn get_column_names_by_types(
        &mut self,
        _dataset_id: DatasetId,
        _types: &[ColumnType],
    ) -> Result<Vec<String>, Error> {
        todo!("not implemented")
    }
}
