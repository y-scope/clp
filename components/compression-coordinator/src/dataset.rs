//! Creation of the datasets that compression jobs compress into.

use clp_db::DatasetManagement;
use clp_db::NewDataset;
use clp_rust_utils::clp_config::package::config::ArchiveOutput;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

use crate::Error;

/// Creates the dataset named `name` with `archive_output`'s package-wide default settings, or gets
/// the existing one.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the dataset is created through.
///
/// # Returns
///
/// The ID of the new or existing dataset on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatasetManagement::create_or_get_dataset`]'s errors, as [`Error::DatasetCreation`].
pub async fn create_or_get_dataset<ClpDbType: DatasetManagement>(
    clp_db: &mut ClpDbType,
    archive_output: &ArchiveOutput,
    name: DatasetName,
) -> Result<DatasetId, Error> {
    let dataset = NewDataset {
        config: archive_output.default_dataset_config(&name),
        name,
    };
    clp_db
        .create_or_get_dataset(&dataset)
        .await
        .map_err(|source| Error::DatasetCreation {
            dataset: dataset.name,
            source,
        })
}
