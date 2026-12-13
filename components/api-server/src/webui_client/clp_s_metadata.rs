//! Reads of the clp-s metadata behind the `WebUI`'s metadata routes from the shared metadata
//! tables.

use clp_db::ColumnType;
use clp_db::DatasetLookup;
use clp_db::MetadataStatistics;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

use crate::error::ClientError;
use crate::webui_client::IngestionDetails;
use crate::webui_client::SpaceSavings;
use crate::webui_client::TimeRange;

/// Fetches the names of all live datasets.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the datasets are read from.
///
/// # Returns
///
/// The dataset names, ordered by name, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_datasets`]'s errors.
pub(super) async fn get_dataset_names<ClpDbType: DatasetLookup>(
    clp_db: &mut ClpDbType,
) -> Result<Vec<DatasetName>, ClientError> {
    Ok(clp_db
        .get_datasets()
        .await?
        .into_iter()
        .map(|dataset| dataset.name)
        .collect())
}

/// Fetches the earliest and latest log entry timestamps across the given datasets.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the metadata is read from.
///
/// # Returns
///
/// The earliest and latest log entry timestamps on success, or `None` when the datasets have no
/// archives.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`resolve_dataset_ids`]'s errors.
/// * [`MetadataStatistics::get_timestamp_bounds`]'s errors.
pub(super) async fn get_time_range<ClpDbType: DatasetLookup + MetadataStatistics>(
    clp_db: &mut ClpDbType,
    datasets: &[DatasetName],
) -> Result<Option<TimeRange>, ClientError> {
    let dataset_ids = resolve_dataset_ids(clp_db, datasets).await?;
    let bounds = clp_db.get_timestamp_bounds(&dataset_ids).await?;
    Ok(bounds.map(TimeRange::from))
}

/// Fetches aggregated space-savings statistics across all live datasets.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the metadata is read from.
///
/// # Returns
///
/// The total uncompressed and compressed sizes on success; both are `0` when no data has been
/// ingested yet.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`MetadataStatistics::get_space_savings`]'s errors.
/// * [`SpaceSavings::try_from`]'s errors.
pub(super) async fn get_space_savings<ClpDbType: MetadataStatistics>(
    clp_db: &mut ClpDbType,
) -> Result<SpaceSavings, ClientError> {
    SpaceSavings::try_from(clp_db.get_space_savings().await?)
}

/// Fetches ingestion details across all live datasets.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the metadata is read from.
///
/// # Returns
///
/// The ingestion details on success, or `None` when no data has been ingested yet. The file and
/// message counts are always `0`, since clp-s doesn't record them.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_datasets`]'s errors.
/// * [`MetadataStatistics::get_timestamp_bounds`]'s errors.
pub(super) async fn get_ingestion_details<ClpDbType: DatasetLookup + MetadataStatistics>(
    clp_db: &mut ClpDbType,
) -> Result<Option<IngestionDetails>, ClientError> {
    let dataset_ids: Vec<DatasetId> = clp_db
        .get_datasets()
        .await?
        .into_iter()
        .map(|dataset| dataset.id)
        .collect();
    let bounds = clp_db.get_timestamp_bounds(&dataset_ids).await?;
    Ok(bounds.map(|range| IngestionDetails {
        begin_timestamp: range.begin_timestamp_millisecs(),
        end_timestamp: range.end_timestamp_millisecs(),
        num_files: 0,
        num_messages: 0,
    }))
}

/// Fetches the timestamp column names for a given dataset.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the metadata is read from.
///
/// # Returns
///
/// The distinct timestamp column names, ordered by name, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError::DatasetNotFound`] if no live dataset is named `dataset`.
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_dataset_by_name`]'s errors.
/// * [`MetadataStatistics::get_column_names_by_types`]'s errors.
pub(super) async fn get_timestamp_column_names<ClpDbType: DatasetLookup + MetadataStatistics>(
    clp_db: &mut ClpDbType,
    dataset: &DatasetName,
) -> Result<Vec<String>, ClientError> {
    let Some(stored_dataset) = clp_db.get_dataset_by_name(dataset).await? else {
        return Err(ClientError::DatasetNotFound(dataset.clone()));
    };
    let names = clp_db
        .get_column_names_by_types(
            stored_dataset.id,
            &[ColumnType::Timestamp, ColumnType::DeprecatedDateString],
        )
        .await?;
    Ok(names)
}

/// Resolves the names of live datasets to their IDs.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the datasets are read from.
///
/// # Returns
///
/// The IDs of `datasets`, in the same order, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError::DatasetNotFound`] if any of `datasets` isn't a live dataset. The first missing
///   dataset in `datasets` is reported.
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_dataset_ids_by_names`]'s errors.
async fn resolve_dataset_ids<ClpDbType: DatasetLookup>(
    clp_db: &mut ClpDbType,
    datasets: &[DatasetName],
) -> Result<Vec<DatasetId>, ClientError> {
    let dataset_ids = clp_db.get_dataset_ids_by_names(datasets).await?;
    datasets
        .iter()
        .map(|dataset| {
            dataset_ids
                .get(dataset)
                .copied()
                .ok_or_else(|| ClientError::DatasetNotFound(dataset.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use async_trait::async_trait;
    use clp_db::Dataset;

    use super::*;

    /// A CLP database handle that resolves names against canned live datasets.
    struct MockClpDb {
        dataset_ids: HashMap<DatasetName, DatasetId>,
    }

    #[async_trait]
    impl DatasetLookup for MockClpDb {
        async fn get_datasets(&mut self) -> Result<Vec<Dataset>, clp_db::Error> {
            unimplemented!()
        }

        async fn get_dataset_by_name(
            &mut self,
            _name: &DatasetName,
        ) -> Result<Option<Dataset>, clp_db::Error> {
            unimplemented!()
        }

        async fn get_dataset_ids_by_names(
            &mut self,
            names: &[DatasetName],
        ) -> Result<HashMap<DatasetName, DatasetId>, clp_db::Error> {
            let mut dataset_ids = self.dataset_ids.clone();
            dataset_ids.retain(|name, _| names.contains(name));
            Ok(dataset_ids)
        }
    }

    #[tokio::test]
    async fn resolve_dataset_ids_returns_only_the_requested_ids_in_request_order()
    -> anyhow::Result<()> {
        let [logs, metrics, traces]: [DatasetName; 3] =
            ["logs".parse()?, "metrics".parse()?, "traces".parse()?];
        let [logs_id, metrics_id, traces_id] = [1, 2, 3].map(DatasetId::new);
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([
                (logs.clone(), logs_id),
                (metrics, metrics_id),
                (traces.clone(), traces_id),
            ]),
        };

        assert_eq!(
            resolve_dataset_ids(&mut clp_db, &[traces, logs]).await?,
            [traces_id, logs_id]
        );
        Ok(())
    }

    #[tokio::test]
    async fn resolve_dataset_ids_fails_on_the_first_missing_dataset() -> anyhow::Result<()> {
        let [logs, missing, absent]: [DatasetName; 3] =
            ["logs".parse()?, "missing".parse()?, "absent".parse()?];
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(logs.clone(), DatasetId::new(1))]),
        };

        let result = resolve_dataset_ids(&mut clp_db, &[logs, missing.clone(), absent]).await;
        assert!(
            matches!(&result, Err(ClientError::DatasetNotFound(name)) if *name == missing),
            "unexpected result: {result:?}"
        );
        Ok(())
    }
}
