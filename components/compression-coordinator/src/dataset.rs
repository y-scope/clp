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

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use clp_rust_utils::dataset::DatasetConfig;

    use super::*;

    /// A CLP database handle that records the dataset it's asked to create or get.
    #[derive(Default)]
    struct MockClpDb {
        /// The ID that the dataset gets, or `None` if the dataset is marked as deleted.
        dataset_id: Option<DatasetId>,
        requested_dataset: Option<NewDataset>,
    }

    #[async_trait]
    impl DatasetManagement for MockClpDb {
        async fn create_or_get_dataset(
            &mut self,
            dataset: &NewDataset,
        ) -> Result<DatasetId, clp_db::Error> {
            self.requested_dataset = Some(NewDataset {
                name: dataset.name.clone(),
                config: DatasetConfig {
                    archive_storage_path: dataset.config.archive_storage_path.clone(),
                    retention_period_minutes: dataset.config.retention_period_minutes,
                },
            });
            self.dataset_id.ok_or(clp_db::Error::DatasetDeleted)
        }

        async fn mark_dataset_deleted(&mut self, _name: &DatasetName) -> Result<(), clp_db::Error> {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn create_or_get_dataset_requests_the_package_wide_defaults_and_returns_the_id()
    -> anyhow::Result<()> {
        let dataset_id = DatasetId::new(7);
        let mut clp_db = MockClpDb {
            dataset_id: Some(dataset_id),
            ..MockClpDb::default()
        };
        let archive_output = ArchiveOutput::default();
        let name: DatasetName = "logs".parse()?;

        assert_eq!(
            create_or_get_dataset(&mut clp_db, &archive_output, name.clone()).await?,
            dataset_id
        );

        let requested_dataset = clp_db
            .requested_dataset
            .expect("the dataset should be requested");
        assert_eq!(requested_dataset.name, name);
        assert_eq!(
            requested_dataset.config,
            archive_output.default_dataset_config(&name)
        );
        Ok(())
    }

    #[tokio::test]
    async fn create_or_get_dataset_names_the_dataset_that_is_marked_as_deleted()
    -> anyhow::Result<()> {
        let name: DatasetName = "logs".parse()?;

        let error = create_or_get_dataset(
            &mut MockClpDb::default(),
            &ArchiveOutput::default(),
            name.clone(),
        )
        .await
        .expect_err("a dataset marked as deleted should fail the creation");
        assert!(
            matches!(
                &error,
                Error::DatasetCreation {
                    dataset,
                    source: clp_db::Error::DatasetDeleted,
                } if *dataset == name
            ),
            "unexpected error: {error:?}"
        );
        Ok(())
    }
}
