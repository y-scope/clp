//! Archive selection for search queries from the shared metadata tables.

use std::cmp::Reverse;

use clp_db::ArchiveLookup;
use clp_db::DatasetLookup;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::SearchQuery;
use spider_core::task::ExecutionPolicy;

use crate::Error;
use crate::job_handle::ArchiveMetadata;
use crate::job_handle::ArchiveSelectionOptions;
use crate::job_handle::archive::NonEmptyDatasetNameSet;
use crate::job_handle::archive::SEARCH_TIMEOUT_RATES;
use crate::job_handle::archive::retention_cutoff_millisecs;
use crate::job_handle::archive::task_execution_policy;

/// Selects the archives a query job should search from the shared metadata tables, and derives each
/// one's task execution policy.
///
/// # Type Parameters
///
/// * `'context_lifetime` - The lifetime of the CLP database handle and selection options.
/// * `ClpDbType` - The type of the CLP database handle that the archives are selected from.
pub(super) struct ArchiveSelector<'context_lifetime, ClpDbType: DatasetLookup + ArchiveLookup> {
    clp_db: &'context_lifetime mut ClpDbType,
    options: &'context_lifetime ArchiveSelectionOptions,
}

impl<'context_lifetime, ClpDbType: DatasetLookup + ArchiveLookup>
    ArchiveSelector<'context_lifetime, ClpDbType>
{
    /// Creates an archive selector with the given CLP database handle and selection options.
    ///
    /// # Returns
    ///
    /// A newly created [`ArchiveSelector`].
    pub(super) const fn new(
        clp_db: &'context_lifetime mut ClpDbType,
        options: &'context_lifetime ArchiveSelectionOptions,
    ) -> Self {
        Self { clp_db, options }
    }

    /// Prepares the task inputs for the query job.
    ///
    /// This method validates and deduplicates the job's requested datasets, then retrieves from the
    /// CLP database the metadata of the archives matching the query, ordered by descending archive
    /// end timestamp, and attaches an execution policy derived from each archive's uncompressed
    /// size to its task. The retention filter excludes archives that end before the cutoff, except
    /// archives without timestamps.
    ///
    /// # Returns
    ///
    /// A vector of tuples on success, where each tuple contains:
    ///
    /// * The [`ArchiveMetadata`] identifying the archive searched by a single query task.
    /// * The [`ExecutionPolicy`] for that task.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::InvalidJobConfig`] if any requested dataset doesn't exist.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`NonEmptyDatasetNameSet::deduplicate_and_validate`]'s errors.
    /// * [`DatasetLookup::get_dataset_ids_by_names`]'s errors.
    /// * [`ArchiveLookup::find_archives_for_query`]'s errors.
    pub(super) async fn select(
        &mut self,
        query: &SearchQuery,
        job_creation_timestamp_millisecs: i64,
        max_num_retry: u32,
    ) -> Result<Vec<(ArchiveMetadata, ExecutionPolicy)>, Error> {
        let dataset_names: Vec<DatasetName> = NonEmptyDatasetNameSet::deduplicate_and_validate(
            &query.datasets,
            self.options.max_datasets_per_query,
        )?
        .iter()
        .cloned()
        .collect();
        let dataset_ids = self.clp_db.get_dataset_ids_by_names(&dataset_names).await?;
        let datasets = dataset_names
            .into_iter()
            .map(|name| {
                let id = *dataset_ids.get(&name)?;
                Some((name, id))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                Error::InvalidJobConfig("one or more requested datasets don't exist".to_owned())
            })?;

        let retention_cutoff_millisecs = self
            .options
            .archive_retention_period_millisecs
            .map(|period| retention_cutoff_millisecs(job_creation_timestamp_millisecs, period));
        let mut selected_archives = Vec::new();
        for (dataset, dataset_id) in datasets {
            let archives = self
                .clp_db
                .find_archives_for_query(dataset_id, &query.time_range, retention_cutoff_millisecs)
                .await?;
            selected_archives.extend(archives.into_iter().map(|archive| ArchiveMetadata {
                uuid: archive.uuid.into(),
                dataset: dataset.clone(),
                uncompressed_size: archive.num_uncompressed_bytes,
                end_timestamp: archive.end_timestamp_millisecs,
            }));
        }
        selected_archives.sort_by_key(|archive| Reverse(archive.end_timestamp));

        Ok(selected_archives
            .into_iter()
            .map(|archive| {
                let execution_policy = task_execution_policy(
                    archive.uncompressed_size,
                    &SEARCH_TIMEOUT_RATES,
                    max_num_retry,
                );
                (archive, execution_policy)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::num::NonZeroU64;
    use std::num::NonZeroUsize;

    use async_trait::async_trait;
    use clp_db::ArchiveForView;
    use clp_db::ArchiveLookup;
    use clp_db::ArchiveToQuery;
    use clp_db::Dataset;
    use clp_db::DatasetLookup;
    use clp_rust_utils::archive::ArchiveId;
    use clp_rust_utils::archive::ArchiveUuid;
    use clp_rust_utils::dataset::DatasetId;
    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::dataset::NonEmptyDatasetNames;
    use clp_rust_utils::job_config::SearchQuery;
    use clp_rust_utils::job_config::TimeRange;
    use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
    use non_empty_string::NonEmptyString;

    use super::ArchiveSelector;
    use crate::Error;
    use crate::job_handle::ArchiveMetadata;
    use crate::job_handle::ArchiveSelectionOptions;
    use crate::job_handle::archive::SEARCH_TIMEOUT_RATES;
    use crate::job_handle::archive::task_execution_policy;

    /// The arguments of an [`ArchiveLookup::find_archives_for_query`] call.
    #[derive(Debug, Eq, PartialEq)]
    struct ArchiveQuery {
        dataset_id: DatasetId,
        time_range: TimeRange,
        retention_cutoff_millisecs: Option<i64>,
    }

    /// A CLP database holding the given live datasets and their archives, which records the archive
    /// queries it receives.
    #[derive(Default)]
    struct MockClpDb {
        dataset_ids: HashMap<DatasetName, DatasetId>,

        /// Each dataset's archives, returned by its first archive query.
        archives: HashMap<DatasetId, Vec<ArchiveToQuery>>,

        archive_queries: Vec<ArchiveQuery>,
    }

    #[async_trait]
    impl DatasetLookup for MockClpDb {
        async fn get_datasets(&mut self) -> Result<Vec<Dataset>, clp_db::Error> {
            unreachable!("archive selection doesn't list datasets")
        }

        async fn get_dataset_by_name(
            &mut self,
            _name: &DatasetName,
        ) -> Result<Option<Dataset>, clp_db::Error> {
            unreachable!("archive selection doesn't read datasets by name")
        }

        async fn get_dataset_ids_by_names(
            &mut self,
            names: &[DatasetName],
        ) -> Result<HashMap<DatasetName, DatasetId>, clp_db::Error> {
            Ok(names
                .iter()
                .filter_map(|name| Some((name.clone(), *self.dataset_ids.get(name)?)))
                .collect())
        }
    }

    #[async_trait]
    impl ArchiveLookup for MockClpDb {
        async fn find_archives_for_query(
            &mut self,
            dataset_id: DatasetId,
            time_range: &TimeRange,
            retention_cutoff_millisecs: Option<i64>,
        ) -> Result<Vec<ArchiveToQuery>, clp_db::Error> {
            self.archive_queries.push(ArchiveQuery {
                dataset_id,
                time_range: *time_range,
                retention_cutoff_millisecs,
            });
            Ok(self.archives.remove(&dataset_id).unwrap_or_default())
        }

        async fn find_archives_by_time_range(
            &mut self,
            _dataset_id: DatasetId,
            _time_range: &TimeRange,
        ) -> Result<Vec<ArchiveForView>, clp_db::Error> {
            unreachable!("archive selection doesn't view archives by time range")
        }

        async fn find_archives_by_ids(
            &mut self,
            _ids: &[ArchiveId],
        ) -> Result<HashMap<ArchiveId, ArchiveForView>, clp_db::Error> {
            unreachable!("archive selection doesn't look up archives by ID")
        }

        async fn find_archive_ids_by_uuids(
            &mut self,
            _dataset_id: DatasetId,
            _uuids: &[ArchiveUuid],
        ) -> Result<HashMap<ArchiveUuid, ArchiveId>, clp_db::Error> {
            unreachable!("archive selection doesn't resolve archive UUIDs")
        }
    }

    /// # Returns
    ///
    /// The dataset name `name`.
    ///
    /// # Panics
    ///
    /// Panics if `name` isn't a valid dataset name.
    fn dataset_name(name: &str) -> DatasetName {
        name.parse().expect("name should be a valid dataset name")
    }

    /// # Returns
    ///
    /// A search query over `datasets` for every log event in the time range `[100, 300]`.
    ///
    /// # Panics
    ///
    /// Panics if `datasets` is empty.
    fn search_query(datasets: Vec<DatasetName>) -> SearchQuery {
        SearchQuery {
            datasets: NonEmptyDatasetNames::try_from(datasets)
                .expect("dataset names should be non-empty"),
            query_string: NonEmptyString::from_static_str("*"),
            time_range: TimeRange::new(Some(100), Some(300)).expect("time range should be valid"),
            ignore_case: false,
        }
    }

    /// # Returns
    ///
    /// The archive with the ID `seed`, a UUID made of `seed`, and the given size and end timestamp.
    fn archive_to_query(
        seed: u8,
        num_uncompressed_bytes: u64,
        end_timestamp: i64,
    ) -> ArchiveToQuery {
        ArchiveToQuery {
            id: ArchiveId::new(u64::from(seed)),
            uuid: ArchiveUuid::from_bytes([seed; 16]),
            num_uncompressed_bytes,
            end_timestamp_millisecs: end_timestamp,
        }
    }

    #[tokio::test]
    async fn selection_fails_if_distinct_datasets_exceed_max_datasets_per_query() {
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([
                (DatasetName::default(), DatasetId::new(1)),
                (dataset_name("other"), DatasetId::new(2)),
            ]),
            ..MockClpDb::default()
        };
        let options = ArchiveSelectionOptions {
            archive_retention_period_millisecs: None,
            max_datasets_per_query: NonZeroUsize::new(1),
        };

        let error = ArchiveSelector::new(&mut clp_db, &options)
            .select(
                &search_query(vec![
                    DatasetName::default(),
                    dataset_name("other"),
                    DatasetName::default(),
                ]),
                0,
                0,
            )
            .await
            .expect_err("two distinct datasets should exceed the limit");
        assert!(
            matches!(
                &error,
                Error::InvalidJobConfig(message)
                    if message == "the number of requested datasets (2) exceeds \
                                   `max_datasets_per_query` (1)"
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(clp_db.archive_queries, []);
    }

    #[tokio::test]
    async fn selection_fails_if_any_requested_dataset_does_not_exist() {
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(DatasetName::default(), DatasetId::new(1))]),
            archives: HashMap::from([(DatasetId::new(1), vec![archive_to_query(1, 1, 200)])]),
            ..MockClpDb::default()
        };
        let options = ArchiveSelectionOptions {
            archive_retention_period_millisecs: None,
            max_datasets_per_query: None,
        };

        let error = ArchiveSelector::new(&mut clp_db, &options)
            .select(
                &search_query(vec![DatasetName::default(), dataset_name("missing")]),
                0,
                0,
            )
            .await
            .expect_err("a missing dataset should fail the selection");
        assert!(
            matches!(
                &error,
                Error::InvalidJobConfig(message)
                    if message == "one or more requested datasets don't exist"
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(clp_db.archive_queries, []);
    }

    #[tokio::test]
    async fn selection_merges_datasets_by_descending_end_timestamp_with_execution_policies()
    -> anyhow::Result<()> {
        const JOB_CREATION_TIMESTAMP_MILLISECS: i64 = 1_000_000;
        const RETENTION_PERIOD_MILLISECS: u64 = 600_000;
        const MAX_NUM_RETRY: u32 = 2;
        const MIB: u64 = 1024 * 1024;

        let logs = dataset_name("logs");
        let other = dataset_name("other");
        let logs_id = DatasetId::new(1);
        let other_id = DatasetId::new(2);
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(logs.clone(), logs_id), (other.clone(), other_id)]),
            archives: HashMap::from([
                (
                    logs_id,
                    vec![
                        archive_to_query(1, MIB, 100),
                        archive_to_query(2, 2 * MIB, 300),
                    ],
                ),
                (
                    other_id,
                    vec![
                        archive_to_query(3, 1024 * MIB, 0),
                        archive_to_query(4, 4 * MIB, 200),
                    ],
                ),
            ]),
            ..MockClpDb::default()
        };
        let options = ArchiveSelectionOptions {
            archive_retention_period_millisecs: NonZeroU64::new(RETENTION_PERIOD_MILLISECS),
            max_datasets_per_query: None,
        };
        let query = search_query(vec![logs.clone(), other.clone(), logs.clone()]);

        let selected = ArchiveSelector::new(&mut clp_db, &options)
            .select(&query, JOB_CREATION_TIMESTAMP_MILLISECS, MAX_NUM_RETRY)
            .await?;

        let expected: Vec<_> = [
            (2, &logs, 2 * MIB, 300),
            (4, &other, 4 * MIB, 200),
            (1, &logs, MIB, 100),
            (3, &other, 1024 * MIB, 0),
        ]
        .into_iter()
        .map(|(seed, dataset, uncompressed_size, end_timestamp)| {
            let archive = ArchiveMetadata {
                uuid: format!(
                    "{0}{0}{0}{0}-{0}{0}-{0}{0}-{0}{0}-{0}{0}{0}{0}{0}{0}",
                    format!("{seed:02x}")
                )
                .parse()
                .expect("the UUID should be valid"),
                dataset: dataset.clone(),
                uncompressed_size,
                end_timestamp,
            };
            let execution_policy =
                task_execution_policy(uncompressed_size, &SEARCH_TIMEOUT_RATES, MAX_NUM_RETRY);
            (archive, execution_policy)
        })
        .collect();
        assert_eq!(selected, expected);

        let expected_cutoff =
            Some(JOB_CREATION_TIMESTAMP_MILLISECS - i64::try_from(RETENTION_PERIOD_MILLISECS)?);
        let mut archive_queries = clp_db.archive_queries;
        archive_queries.sort_by_key(|archive_query| archive_query.dataset_id);
        assert_eq!(
            archive_queries,
            [
                ArchiveQuery {
                    dataset_id: logs_id,
                    time_range: query.time_range,
                    retention_cutoff_millisecs: expected_cutoff,
                },
                ArchiveQuery {
                    dataset_id: other_id,
                    time_range: query.time_range,
                    retention_cutoff_millisecs: expected_cutoff,
                },
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn selection_passes_no_retention_cutoff_without_retention_period() -> anyhow::Result<()> {
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(DatasetName::default(), DatasetId::new(1))]),
            ..MockClpDb::default()
        };
        let options = ArchiveSelectionOptions {
            archive_retention_period_millisecs: None,
            max_datasets_per_query: None,
        };
        let query = search_query(vec![DatasetName::default()]);

        let selected = ArchiveSelector::new(&mut clp_db, &options)
            .select(&query, 1_000_000, 0)
            .await?;

        assert_eq!(selected, []);
        assert_eq!(
            clp_db.archive_queries,
            [ArchiveQuery {
                dataset_id: DatasetId::new(1),
                time_range: query.time_range,
                retention_cutoff_millisecs: None,
            }]
        );
        Ok(())
    }
}
