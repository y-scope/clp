//! The datasets that the CLP database stores.

use clp_rust_utils::dataset::DatasetConfig;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

/// The metadata of a dataset to create. The database assigns its ID.
#[derive(Debug)]
pub struct NewDataset {
    pub name: DatasetName,
    pub config: DatasetConfig,
}

/// The metadata of a live dataset, i.e. one not marked as deleted.
#[derive(Clone, Debug)]
pub struct Dataset {
    pub id: DatasetId,
    pub name: DatasetName,
    pub config: DatasetConfig,
}
