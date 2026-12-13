//! Archive selection for search queries from the shared metadata tables.

use std::cmp::Reverse;
use std::collections::HashMap;

use clp_db::ArchiveLookup;
use clp_db::DatasetLocking;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::SearchQuery;
use spider_core::task::TimeoutPolicy;

use crate::Error;
use crate::job_handle::ArchiveSelectionOptions;
use crate::job_handle::archive::NonEmptyDatasetNameSet;
use crate::job_handle::archive::SEARCH_TIMEOUT_RATES;
use crate::job_handle::archive::retention_cutoff_millisecs;
use crate::job_handle::archive::task_timeout_policy;

/// An archive selected for a query job to search.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct SelectedArchive {
    /// The name of the archive's dataset.
    pub(super) dataset: DatasetName,

    /// The archive's UUID.
    pub(super) uuid: clp_rust_utils::archive::ArchiveUuid,

    /// The archive's end timestamp in Unix epoch milliseconds.
    pub(super) end_timestamp_millisecs: i64,

    /// The timeout policy of the task that searches the archive.
    pub(super) timeout_policy: TimeoutPolicy,
}

/// Selects the archives a query job should search from the shared metadata tables, and derives each
/// one's task timeout policy.
///
/// # Type Parameters
///
/// * `'context_lifetime` - The lifetime of the CLP database handle and selection options.
/// * `ClpDbType` - The type of the CLP database handle that the archives are selected from.
pub(super) struct ArchiveSelector<'context_lifetime, ClpDbType: DatasetLocking + ArchiveLookup> {
    clp_db: &'context_lifetime mut ClpDbType,
    options: &'context_lifetime ArchiveSelectionOptions,
}

impl<'context_lifetime, ClpDbType: DatasetLocking + ArchiveLookup>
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
    /// This method validates and deduplicates the job's requested datasets, locks them in shared
    /// mode until the transaction ends, then retrieves from the CLP database the metadata of the
    /// archives matching the query, ordered by descending archive end timestamp, and pairs each
    /// archive with its dataset's name and a timeout policy derived from the archive's uncompressed
    /// size. The retention filter excludes archives that end before the cutoff, except archives
    /// without timestamps.
    ///
    /// # Returns
    ///
    /// A vector of [`SelectedArchive`] on success, one per archive searched by a single query task,
    /// ordered by descending archive end timestamp.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`NonEmptyDatasetNameSet::deduplicate_and_validate`]'s errors.
    /// * [`DatasetLocking::lock_datasets_by_names`]'s errors.
    /// * [`resolve_dataset_ids`]'s errors.
    /// * [`ArchiveLookup::find_archives_for_query`]'s errors.
    pub(super) async fn select(
        &mut self,
        query: &SearchQuery,
        job_creation_timestamp_millisecs: i64,
    ) -> Result<Vec<SelectedArchive>, Error> {
        let dataset_names: Vec<DatasetName> = NonEmptyDatasetNameSet::deduplicate_and_validate(
            &query.datasets,
            self.options.max_datasets_per_query,
        )?
        .iter()
        .cloned()
        .collect();
        let dataset_ids = self.clp_db.lock_datasets_by_names(&dataset_names).await?;
        let datasets = resolve_dataset_ids(dataset_names, &dataset_ids)?;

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
            selected_archives.extend(
                archives
                    .into_iter()
                    .map(|archive| (archive, dataset.clone())),
            );
        }
        selected_archives.sort_by_key(|(archive, _)| Reverse(archive.end_timestamp_millisecs));

        Ok(selected_archives
            .into_iter()
            .map(|(archive, dataset)| SelectedArchive {
                dataset,
                uuid: archive.uuid,
                end_timestamp_millisecs: archive.end_timestamp_millisecs,
                timeout_policy: task_timeout_policy(
                    archive.num_uncompressed_bytes,
                    &SEARCH_TIMEOUT_RATES,
                ),
            })
            .collect())
    }
}

/// Pairs each requested dataset with its ID.
///
/// # Returns
///
/// A vector of tuples on success, one per requested dataset, where each tuple contains:
///
/// * The dataset's name.
/// * The dataset's ID from `dataset_ids`.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::InvalidJobConfig`] if any requested dataset isn't in `dataset_ids`. The error names
///   every such dataset.
fn resolve_dataset_ids(
    requested_datasets: Vec<DatasetName>,
    dataset_ids: &HashMap<DatasetName, DatasetId>,
) -> Result<Vec<(DatasetName, DatasetId)>, Error> {
    let mut resolved_datasets = Vec::with_capacity(requested_datasets.len());
    let mut missing_datasets = Vec::new();
    for name in requested_datasets {
        if let Some(id) = dataset_ids.get(&name) {
            resolved_datasets.push((name, *id));
        } else {
            missing_datasets.push(name);
        }
    }

    if !missing_datasets.is_empty() {
        return Err(Error::InvalidJobConfig(format!(
            "requested datasets don't exist: {}",
            missing_datasets
                .iter()
                .map(DatasetName::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    Ok(resolved_datasets)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::num::NonZeroU64;

    use async_trait::async_trait;
    use clp_db::ArchiveForView;
    use clp_db::ArchiveToQuery;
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
    use super::SelectedArchive;
    use super::resolve_dataset_ids;
    use crate::Error;
    use crate::job_handle::ArchiveSelectionOptions;
    use crate::job_handle::archive::SEARCH_TIMEOUT_RATES;
    use crate::job_handle::archive::task_timeout_policy;

    /// A CLP database handle with canned datasets and archives that records its archive lookups.
    #[derive(Default)]
    struct MockClpDb {
        dataset_ids: HashMap<DatasetName, DatasetId>,
        archives: HashMap<DatasetId, Vec<ArchiveToQuery>>,
        find_archives_for_query_calls: Vec<FindArchivesForQueryCall>,
    }

    #[async_trait]
    impl clp_db::DatasetLocking for MockClpDb {
        async fn lock_datasets_by_names(
            &mut self,
            names: &[DatasetName],
        ) -> Result<HashMap<DatasetName, DatasetId>, clp_db::Error> {
            Ok(names
                .iter()
                .filter_map(|name| self.dataset_ids.get(name).map(|id| (name.clone(), *id)))
                .collect())
        }

        async fn lock_dataset(&mut self, _id: DatasetId) -> Result<(), clp_db::Error> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl clp_db::ArchiveLookup for MockClpDb {
        async fn find_archives_for_query(
            &mut self,
            dataset_id: DatasetId,
            time_range: &TimeRange,
            retention_cutoff_millisecs: Option<i64>,
        ) -> Result<Vec<ArchiveToQuery>, clp_db::Error> {
            self.find_archives_for_query_calls
                .push(FindArchivesForQueryCall {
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
            unimplemented!()
        }

        async fn find_archives_by_ids(
            &mut self,
            _ids: &[ArchiveId],
        ) -> Result<HashMap<ArchiveId, ArchiveForView>, clp_db::Error> {
            unimplemented!()
        }

        async fn find_archive_ids_by_uuids(
            &mut self,
            _dataset_id: DatasetId,
            _uuids: &[ArchiveUuid],
        ) -> Result<HashMap<ArchiveUuid, ArchiveId>, clp_db::Error> {
            unimplemented!()
        }
    }

    /// The arguments of a [`clp_db::ArchiveLookup::find_archives_for_query`] call.
    #[derive(Debug, Eq, PartialEq)]
    struct FindArchivesForQueryCall {
        dataset_id: DatasetId,
        time_range: TimeRange,
        retention_cutoff_millisecs: Option<i64>,
    }

    #[tokio::test]
    async fn select_merges_the_datasets_archives_by_descending_end_timestamp_within_retention()
    -> anyhow::Result<()> {
        const MIB: u64 = 1024 * 1024;

        let [logs, metrics]: [DatasetName; 2] = ["logs".parse()?, "metrics".parse()?];
        let [logs_id, metrics_id] = [DatasetId::new(1), DatasetId::new(2)];
        let [uuid_300, uuid_200, uuid_100] =
            [3, 2, 1].map(|byte| ArchiveUuid::from_bytes([byte; 16]));
        let [size_300, size_200, size_100] = [64 * MIB, 512 * MIB, 4096 * MIB];
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(logs.clone(), logs_id), (metrics.clone(), metrics_id)]),
            archives: HashMap::from([
                (
                    logs_id,
                    vec![
                        ArchiveToQuery {
                            id: ArchiveId::new(1),
                            uuid: uuid_300,
                            num_uncompressed_bytes: size_300,
                            end_timestamp_millisecs: 300,
                        },
                        ArchiveToQuery {
                            id: ArchiveId::new(3),
                            uuid: uuid_100,
                            num_uncompressed_bytes: size_100,
                            end_timestamp_millisecs: 100,
                        },
                    ],
                ),
                (
                    metrics_id,
                    vec![ArchiveToQuery {
                        id: ArchiveId::new(2),
                        uuid: uuid_200,
                        num_uncompressed_bytes: size_200,
                        end_timestamp_millisecs: 200,
                    }],
                ),
            ]),
            find_archives_for_query_calls: Vec::new(),
        };
        let options = ArchiveSelectionOptions {
            archive_retention_period_millisecs: NonZeroU64::new(1_000),
            max_datasets_per_query: None,
        };
        let time_range = TimeRange::new(Some(0), Some(1_000))?;
        let query = SearchQuery {
            datasets: NonEmptyDatasetNames::try_from(vec![logs.clone(), metrics.clone()])?,
            query_string: NonEmptyString::from_static_str("*"),
            time_range,
            ignore_case: false,
        };

        let selected_archives = ArchiveSelector::new(&mut clp_db, &options)
            .select(&query, 1_050)
            .await?;

        let expected_archives = [
            (&logs, uuid_300, 300, size_300),
            (&metrics, uuid_200, 200, size_200),
            (&logs, uuid_100, 100, size_100),
        ]
        .map(
            |(dataset, uuid, end_timestamp_millisecs, num_uncompressed_bytes)| SelectedArchive {
                dataset: dataset.clone(),
                uuid,
                end_timestamp_millisecs,
                timeout_policy: task_timeout_policy(num_uncompressed_bytes, &SEARCH_TIMEOUT_RATES),
            },
        );
        assert_eq!(selected_archives, expected_archives);

        let mut find_archives_for_query_calls = clp_db.find_archives_for_query_calls;
        find_archives_for_query_calls.sort_by_key(|call| call.dataset_id);
        assert_eq!(
            find_archives_for_query_calls,
            [logs_id, metrics_id].map(|dataset_id| FindArchivesForQueryCall {
                dataset_id,
                time_range,
                retention_cutoff_millisecs: Some(50),
            })
        );
        Ok(())
    }

    #[tokio::test]
    async fn select_fails_on_a_missing_dataset_before_finding_any_archives() -> anyhow::Result<()> {
        let [logs, missing]: [DatasetName; 2] = ["logs".parse()?, "missing".parse()?];
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(logs.clone(), DatasetId::new(1))]),
            ..MockClpDb::default()
        };
        let options = ArchiveSelectionOptions {
            archive_retention_period_millisecs: None,
            max_datasets_per_query: None,
        };
        let query = SearchQuery {
            datasets: NonEmptyDatasetNames::try_from(vec![logs, missing])?,
            query_string: NonEmptyString::from_static_str("*"),
            time_range: TimeRange::default(),
            ignore_case: false,
        };

        let error = ArchiveSelector::new(&mut clp_db, &options)
            .select(&query, 0)
            .await
            .expect_err("a missing dataset should fail the selection");
        assert!(
            matches!(
                &error,
                Error::InvalidJobConfig(message)
                    if message == "requested datasets don't exist: missing"
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(clp_db.find_archives_for_query_calls, []);
        Ok(())
    }

    #[test]
    fn resolve_dataset_ids_pairs_each_dataset_with_its_id_or_names_the_missing_ones()
    -> anyhow::Result<()> {
        let [logs, other, missing, absent]: [DatasetName; 4] = [
            "logs".parse()?,
            "other".parse()?,
            "missing".parse()?,
            "absent".parse()?,
        ];
        let dataset_ids = HashMap::from([
            (logs.clone(), DatasetId::new(1)),
            (other.clone(), DatasetId::new(2)),
        ]);

        for (requested_datasets, expected) in [
            (
                vec![other.clone(), logs.clone()],
                Ok(vec![
                    (other.clone(), DatasetId::new(2)),
                    (logs.clone(), DatasetId::new(1)),
                ]),
            ),
            (
                vec![logs, missing.clone(), other],
                Err("requested datasets don't exist: missing"),
            ),
            (
                vec![missing, absent],
                Err("requested datasets don't exist: missing, absent"),
            ),
        ] {
            let result = resolve_dataset_ids(requested_datasets.clone(), &dataset_ids);
            match expected {
                Ok(expected) => assert_eq!(
                    result.expect("every requested dataset should resolve"),
                    expected,
                    "requested datasets: {requested_datasets:?}"
                ),
                Err(expected_message) => {
                    let error = result.expect_err("a missing dataset should fail the resolution");
                    assert!(
                        matches!(
                            &error,
                            Error::InvalidJobConfig(message) if message == expected_message
                        ),
                        "unexpected error for {requested_datasets:?}: {error:?}"
                    );
                }
            }
        }
        Ok(())
    }
}
