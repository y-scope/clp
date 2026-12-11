//! The dataset operations: [`DatasetLookup`], [`DatasetManagement`], and [`DatasetLocking`].

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

use crate::error::Error;
use crate::types::Dataset;
use crate::types::NewDataset;

/// Operations that view dataset metadata. They skip datasets marked as deleted.
///
/// They take no locks; to keep datasets live for the length of a transaction, use
/// [`DatasetLocking`].
#[async_trait]
pub trait DatasetLookup {
    /// # Returns
    ///
    /// The live datasets, ordered by name, on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a stored dataset row is invalid (e.g. its name fails
    ///   validation or its retention period is zero).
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
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a stored dataset row is invalid (e.g. its name fails
    ///   validation or its retention period is zero).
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
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a stored dataset name fails validation.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_dataset_ids_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error>;
}

/// Operations that mutate dataset metadata. Implemented only for
/// [`ClpDbConnection`](crate::ClpDbConnection), not for transactions: each operation runs on its
/// own (autocommit) and can't join a caller's transaction.
#[async_trait]
pub trait DatasetManagement {
    /// Creates `dataset`, or returns the existing live dataset with the same name. Concurrent
    /// callers with the same name all get the same ID. An existing dataset's settings must match
    /// `dataset`'s.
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
    /// ## Returned directly
    ///
    /// * [`Error::DatasetDeleted`] if a dataset with `dataset`'s name is marked as deleted: its
    ///   name can't be reused.
    /// * [`Error::DatasetConfigMismatch`] if the dataset exists with other settings than
    ///   `dataset`'s.
    /// * [`Error::CorruptedDbState`] if:
    ///   * the existing dataset's stored settings are invalid (e.g. a zero retention period); or
    ///   * the new dataset's ID doesn't fit a [`DatasetId`].
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn create_or_get_dataset(&mut self, dataset: &NewDataset) -> Result<DatasetId, Error>;

    /// Marks the dataset named `name` as deleted. Marking a dataset that's already marked as
    /// deleted succeeds.
    ///
    /// It waits for the transactions that hold a lock on the dataset to end. Once it returns, the
    /// dataset is marked as deleted, so operations that require a live dataset fail with
    /// [`Error::DatasetDeleted`].
    ///
    /// # Parameters
    ///
    /// * `name` - The name of the dataset to mark.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::DatasetNotFound`] if no dataset is named `name`.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn mark_dataset_deleted(&mut self, name: &DatasetName) -> Result<(), Error>;
}

/// Operations that lock dataset metadata. Implemented only for
/// [`ClpDbTransaction`](crate::ClpDbTransaction): a lock lasts until the transaction ends.
#[async_trait]
pub trait DatasetLocking {
    /// Locks the live datasets among `names` in shared mode until the transaction ends.
    ///
    /// The locked datasets can't be marked as deleted until the transaction ends; other shared
    /// locks of them don't wait. The datasets are locked in ascending ID order, so concurrent
    /// transactions locking overlapping datasets can't deadlock with each other or with a
    /// concurrent deletion of the datasets.
    ///
    /// Under `REPEATABLE READ`, `names` resolve against the transaction's snapshot, which the
    /// transaction's first plain read takes. A dataset created after that is absent, even though
    /// [`lock_dataset`](Self::lock_dataset) with its ID would lock it. Called before any plain read
    /// in the transaction, this resolves `names` against the latest committed datasets.
    ///
    /// # Parameters
    ///
    /// * `names` - The names of the datasets to lock.
    ///
    /// # Returns
    ///
    /// The IDs of the locked datasets, keyed by name, on success. Names that match no live dataset
    /// are absent.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a stored dataset name fails validation.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn lock_datasets_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error>;

    /// Locks the live dataset with `id` in shared mode until the transaction ends, so that the
    /// transaction can write the dataset's archive metadata.
    ///
    /// The dataset can't be marked as deleted until the transaction ends; other shared locks of it
    /// don't wait.
    ///
    /// # Parameters
    ///
    /// * `id` - The ID of the dataset to lock.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::DatasetNotFound`] if no dataset has `id`.
    /// * [`Error::DatasetDeleted`] if the dataset is marked as deleted.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn lock_dataset(&mut self, id: DatasetId) -> Result<(), Error>;
}
