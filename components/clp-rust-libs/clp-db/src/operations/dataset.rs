//! The implementations of the dataset operations.

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

use super::DatasetLookup;
use super::DatasetManagement;
use crate::client::ClpDbHandle;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::types::Dataset;
use crate::types::NewDataset;

#[async_trait]
impl<HandleType: ClpDbHandle> DatasetLookup for HandleType {
    async fn get_datasets(&mut self) -> Result<Vec<Dataset>, Error> {
        todo!("not implemented")
    }

    async fn get_dataset_by_name(&mut self, _name: &DatasetName) -> Result<Option<Dataset>, Error> {
        todo!("not implemented")
    }

    async fn get_dataset_ids_by_names(
        &mut self,
        _names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error> {
        todo!("not implemented")
    }
}

#[async_trait]
impl DatasetManagement for ClpDbTransaction<'_> {
    async fn create_or_get_dataset(&mut self, _dataset: &NewDataset) -> Result<DatasetId, Error> {
        todo!("not implemented")
    }

    async fn mark_dataset_deleted(&mut self, _name: &DatasetName) -> Result<DatasetId, Error> {
        todo!("not implemented")
    }
}
