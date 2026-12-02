//! The dataset operations: [`DatasetLookup`] and [`DatasetManagement`].

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

use crate::client::ClpDbHandle;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::types::Dataset;
use crate::types::NewDataset;

/// Reads of datasets. Every read skips datasets marked as deleted.
#[async_trait]
pub trait DatasetLookup {
    /// # Returns
    ///
    /// The live datasets, ordered by name, on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_datasets(&mut self) -> Result<Vec<Dataset>, Error>;

    /// # Parameters
    ///
    /// * `name` - The name of the dataset to read.
    ///
    /// # Returns
    ///
    /// The live dataset named `name`, or `None` if there is none, on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_dataset_by_name(&mut self, name: &DatasetName) -> Result<Option<Dataset>, Error>;

    /// # Parameters
    ///
    /// * `names` - The names of the datasets to resolve.
    ///
    /// # Returns
    ///
    /// The IDs of the live datasets among `names`, keyed by name, on success. Names that don't
    /// resolve are absent.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_dataset_ids_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error>;
}

/// Writes to datasets. Implemented only for [`ClpDbTransaction`]: the guarantees below last until
/// that transaction ends.
///
/// A connection doesn't implement it, so a write outside a transaction doesn't compile:
///
/// ```rust,compile_fail
/// fn require_dataset_management<HandleType: clp_db::DatasetManagement>() {}
/// require_dataset_management::<clp_db::ClpDbConnection<'static>>();
/// ```
#[async_trait]
pub trait DatasetManagement {
    /// Creates `dataset`, or returns the existing live dataset with the same name. Concurrent
    /// callers with the same name all get the same ID. An existing dataset's settings must match
    /// `dataset`'s.
    ///
    /// Until this transaction ends, no other transaction can mark the dataset as deleted.
    ///
    /// # Parameters
    ///
    /// * `dataset` - The name and settings of the dataset.
    ///
    /// # Returns
    ///
    /// The ID of the new or existing dataset on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::DatasetDeleted`] if the dataset with `dataset`'s name is marked as deleted.
    /// * [`Error::DatasetConfigMismatch`] if the dataset exists with other settings than
    ///   `dataset`'s.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn create_or_get_dataset(&mut self, dataset: &NewDataset) -> Result<DatasetId, Error>;

    /// Marks the dataset named `name` as deleted.
    ///
    /// Archive inserts into the dataset by other transactions wait until this transaction ends,
    /// then fail, so commit promptly. Don't call it in a transaction that has already used the same
    /// dataset in another operation: the lock upgrade can deadlock.
    ///
    /// # Parameters
    ///
    /// * `name` - The name of the dataset to mark.
    ///
    /// # Returns
    ///
    /// The marked dataset's ID on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::DatasetNotFound`] if no dataset is named `name`.
    /// * [`Error::DatasetDeleted`] if the dataset is already marked as deleted.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn mark_dataset_deleted(&mut self, name: &DatasetName) -> Result<DatasetId, Error>;
}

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
