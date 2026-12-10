//! The metadata statistics: [`MetadataStatistics`].

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;

use crate::error::Error;
use crate::types::ArchiveTimestampRange;
use crate::types::ColumnType;
use crate::types::SpaceSavings;

/// Operations that view statistics over the archive and column metadata of the live datasets.
#[async_trait]
pub trait MetadataStatistics {
    /// # Parameters
    ///
    /// * `dataset_ids` - The datasets whose archives to cover.
    ///
    /// # Returns
    ///
    /// The range from the smallest begin timestamp to the largest end timestamp over the archives
    /// of the live datasets among `dataset_ids`, or `None` if there are none, on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if:
    ///   * the smallest stored begin timestamp exceeds the largest stored end timestamp; or
    ///   * a dataset's stored archives have a smallest begin timestamp but no largest end
    ///     timestamp.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_timestamp_bounds(
        &mut self,
        dataset_ids: &[DatasetId],
    ) -> Result<Option<ArchiveTimestampRange>, Error>;

    /// # Returns
    ///
    /// The uncompressed and compressed sizes summed over the archives of every live dataset on
    /// success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_space_savings(&mut self) -> Result<SpaceSavings, Error>;

    /// # Parameters
    ///
    /// * `dataset_id` - The dataset whose columns to read.
    /// * `types` - The column types to select.
    ///
    /// # Returns
    ///
    /// The distinct names of the dataset's columns with one of `types`, ordered by name, on
    /// success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CorruptedDbState`] if a stored column name isn't valid UTF-8.
    /// * [`Error::Sqlx`] if a statement fails or a row can't be decoded.
    async fn get_column_names_by_types(
        &mut self,
        dataset_id: DatasetId,
        types: &[ColumnType],
    ) -> Result<Vec<String>, Error>;
}
