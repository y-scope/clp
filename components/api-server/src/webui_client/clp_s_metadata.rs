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
    use std::collections::HashSet;
    use std::mem::Discriminant;
    use std::mem::discriminant;

    use async_trait::async_trait;
    use clp_db::ArchiveTimestampRange;
    use clp_db::Dataset;
    use clp_rust_utils::dataset::DatasetConfig;

    use super::*;

    /// A CLP database handle with canned datasets and statistics that records its statistics reads.
    #[derive(Default)]
    struct MockClpDb {
        /// The live datasets, ordered by name.
        datasets: Vec<(DatasetName, DatasetId)>,
        timestamp_bounds: Option<ArchiveTimestampRange>,
        column_names: Vec<String>,
        get_timestamp_bounds_calls: Vec<Vec<DatasetId>>,
        get_column_names_by_types_calls: Vec<GetColumnNamesByTypesCall>,
    }

    #[async_trait]
    impl DatasetLookup for MockClpDb {
        async fn get_datasets(&mut self) -> Result<Vec<Dataset>, clp_db::Error> {
            Ok(self
                .datasets
                .iter()
                .map(|(name, id)| Dataset {
                    id: *id,
                    name: name.clone(),
                    config: DatasetConfig {
                        archive_storage_path: format!("/archives/{name}"),
                        retention_period_minutes: None,
                    },
                })
                .collect())
        }

        async fn get_dataset_by_name(
            &mut self,
            name: &DatasetName,
        ) -> Result<Option<Dataset>, clp_db::Error> {
            let datasets = self.get_datasets().await?;
            Ok(datasets.into_iter().find(|dataset| dataset.name == *name))
        }

        async fn get_dataset_ids_by_names(
            &mut self,
            names: &[DatasetName],
        ) -> Result<HashMap<DatasetName, DatasetId>, clp_db::Error> {
            Ok(self
                .datasets
                .iter()
                .filter(|(name, _)| names.contains(name))
                .cloned()
                .collect())
        }
    }

    #[async_trait]
    impl MetadataStatistics for MockClpDb {
        async fn get_timestamp_bounds(
            &mut self,
            dataset_ids: &[DatasetId],
        ) -> Result<Option<ArchiveTimestampRange>, clp_db::Error> {
            self.get_timestamp_bounds_calls.push(dataset_ids.to_vec());
            Ok(self.timestamp_bounds.take())
        }

        async fn get_space_savings(&mut self) -> Result<clp_db::SpaceSavings, clp_db::Error> {
            unimplemented!()
        }

        async fn get_column_names_by_types(
            &mut self,
            dataset_id: DatasetId,
            types: &[ColumnType],
        ) -> Result<Vec<String>, clp_db::Error> {
            self.get_column_names_by_types_calls
                .push(GetColumnNamesByTypesCall {
                    dataset_id,
                    types: types.iter().map(discriminant).collect(),
                });
            Ok(self.column_names.clone())
        }
    }

    /// The arguments of a [`MetadataStatistics::get_column_names_by_types`] call.
    #[derive(Debug, Eq, PartialEq)]
    struct GetColumnNamesByTypesCall {
        dataset_id: DatasetId,
        types: HashSet<Discriminant<ColumnType>>,
    }

    #[tokio::test]
    async fn get_time_range_covers_exactly_the_requested_datasets() -> anyhow::Result<()> {
        let [logs, metrics, traces]: [DatasetName; 3] =
            ["logs".parse()?, "metrics".parse()?, "traces".parse()?];
        let [logs_id, metrics_id, traces_id] = [1, 2, 3].map(DatasetId::new);
        let mut clp_db = MockClpDb {
            datasets: vec![
                (logs.clone(), logs_id),
                (metrics, metrics_id),
                (traces.clone(), traces_id),
            ],
            timestamp_bounds: Some(ArchiveTimestampRange::new(10, 20)?),
            ..MockClpDb::default()
        };

        assert_eq!(
            get_time_range(&mut clp_db, &[traces, logs]).await?,
            Some(TimeRange {
                begin_timestamp: 10,
                end_timestamp: 20,
            })
        );
        assert_eq!(
            clp_db.get_timestamp_bounds_calls,
            [vec![traces_id, logs_id]]
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_time_range_fails_on_the_first_missing_dataset_before_reading_any_bounds()
    -> anyhow::Result<()> {
        let [logs, missing, absent]: [DatasetName; 3] =
            ["logs".parse()?, "missing".parse()?, "absent".parse()?];
        let mut clp_db = MockClpDb {
            datasets: vec![(logs.clone(), DatasetId::new(1))],
            ..MockClpDb::default()
        };

        let result = get_time_range(&mut clp_db, &[logs, missing.clone(), absent]).await;
        assert!(
            matches!(&result, Err(ClientError::DatasetNotFound(name)) if *name == missing),
            "unexpected result: {result:?}"
        );
        assert_eq!(
            clp_db.get_timestamp_bounds_calls,
            Vec::<Vec<DatasetId>>::new()
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_ingestion_details_covers_every_live_dataset_without_files_or_messages()
    -> anyhow::Result<()> {
        let [logs_id, metrics_id] = [1, 2].map(DatasetId::new);
        for (timestamp_bounds, expected) in [
            (None, None),
            (
                Some(ArchiveTimestampRange::new(10, 20)?),
                Some(IngestionDetails {
                    begin_timestamp: 10,
                    end_timestamp: 20,
                    num_files: 0,
                    num_messages: 0,
                }),
            ),
        ] {
            let mut clp_db = MockClpDb {
                datasets: vec![("logs".parse()?, logs_id), ("metrics".parse()?, metrics_id)],
                timestamp_bounds,
                ..MockClpDb::default()
            };
            assert_eq!(get_ingestion_details(&mut clp_db).await?, expected);
            assert_eq!(
                clp_db.get_timestamp_bounds_calls,
                [vec![logs_id, metrics_id]]
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn get_timestamp_column_names_reads_both_timestamp_types_of_the_dataset()
    -> anyhow::Result<()> {
        let [logs, metrics]: [DatasetName; 2] = ["logs".parse()?, "metrics".parse()?];
        let [logs_id, metrics_id] = [1, 2].map(DatasetId::new);
        let column_names = vec!["date".to_owned(), "ts".to_owned()];
        let mut clp_db = MockClpDb {
            datasets: vec![(logs, logs_id), (metrics.clone(), metrics_id)],
            column_names: column_names.clone(),
            ..MockClpDb::default()
        };

        assert_eq!(
            get_timestamp_column_names(&mut clp_db, &metrics).await?,
            column_names
        );
        assert_eq!(
            clp_db.get_column_names_by_types_calls,
            [GetColumnNamesByTypesCall {
                dataset_id: metrics_id,
                types: HashSet::from([
                    discriminant(&ColumnType::Timestamp),
                    discriminant(&ColumnType::DeprecatedDateString),
                ]),
            }]
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_timestamp_column_names_fails_on_an_unknown_dataset() -> anyhow::Result<()> {
        let missing: DatasetName = "missing".parse()?;
        let mut clp_db = MockClpDb {
            datasets: vec![("logs".parse()?, DatasetId::new(1))],
            ..MockClpDb::default()
        };

        let result = get_timestamp_column_names(&mut clp_db, &missing).await;
        assert!(
            matches!(&result, Err(ClientError::DatasetNotFound(name)) if *name == missing),
            "unexpected result: {result:?}"
        );
        assert_eq!(clp_db.get_column_names_by_types_calls, []);
        Ok(())
    }
}
