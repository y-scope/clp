//! Archive selection for search queries from the shared metadata tables.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::HashSet;
use std::num::NonZeroU64;
use std::num::NonZeroUsize;

use clp_db::ArchiveLookup;
use clp_db::DatasetLocking;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::dataset::NonEmptyDatasetNames;
use clp_rust_utils::job_config::SearchQuery;
use clp_rust_utils::task_io::query::SelectedArchive;
use spider_core::task::TimeoutPolicy;

use crate::Error;
use crate::job_handle::ArchiveSelectionOptions;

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
    /// * [`DistinctDatasetNames::deduplicate_and_validate`]'s errors.
    /// * [`DatasetLocking::lock_datasets_by_names`]'s errors.
    /// * [`resolve_dataset_ids`]'s errors.
    /// * [`ArchiveLookup::find_archives_for_query`]'s errors.
    pub(super) async fn select(
        &mut self,
        query: &SearchQuery,
        job_creation_timestamp_millisecs: i64,
    ) -> Result<Vec<SelectedArchive>, Error> {
        let dataset_names: Vec<DatasetName> = DistinctDatasetNames::deduplicate_and_validate(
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

const SEARCH_TIMEOUT_RATES: ArchiveTaskTimeoutRates = ArchiveTaskTimeoutRates {
    soft_millisecs_per_mib: 10,
    hard_millisecs_per_mib: 2000,
};

/// Timeout rates in milliseconds per MiB of uncompressed archive data.
struct ArchiveTaskTimeoutRates {
    soft_millisecs_per_mib: u64,
    hard_millisecs_per_mib: u64,
}

/// A non-empty list of distinct dataset names, in the order they were requested.
///
/// # Type Parameters
///
/// * `'dataset_lifetime` - The lifetime of the borrowed dataset names.
#[derive(Debug)]
struct DistinctDatasetNames<'dataset_lifetime> {
    names: Vec<&'dataset_lifetime DatasetName>,
}

impl<'dataset_lifetime> DistinctDatasetNames<'dataset_lifetime> {
    /// Factory function.
    ///
    /// Deduplicates the datasets requested by a query job and validates their number.
    ///
    /// # Returns
    ///
    /// The distinct requested datasets on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::InvalidJobConfig`] if the number of distinct datasets exceeds
    ///   `max_datasets_per_query`.
    fn deduplicate_and_validate(
        requested_datasets: &'dataset_lifetime NonEmptyDatasetNames,
        max_datasets_per_query: Option<NonZeroUsize>,
    ) -> Result<Self, Error> {
        let mut seen_names = HashSet::new();
        let datasets = Self {
            names: requested_datasets
                .as_slice()
                .iter()
                .filter(|name| seen_names.insert(*name))
                .collect(),
        };

        if let Some(max_datasets_per_query) = max_datasets_per_query
            && datasets.len() > max_datasets_per_query.get()
        {
            return Err(Error::InvalidJobConfig(format!(
                "the number of requested datasets ({}) exceeds `max_datasets_per_query` \
                 ({max_datasets_per_query})",
                datasets.len()
            )));
        }

        Ok(datasets)
    }

    /// # Returns
    ///
    /// An iterator over the distinct dataset names, in the order they were requested.
    fn iter(&self) -> impl Iterator<Item = &'dataset_lifetime DatasetName> + '_ {
        self.names.iter().copied()
    }

    /// # Returns
    ///
    /// The number of distinct dataset names.
    const fn len(&self) -> usize {
        self.names.len()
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

/// Computes the retention cutoff relative to the job's creation time.
///
/// # Returns
///
/// The inclusive lower bound on archive end timestamps in Unix epoch milliseconds.
const fn retention_cutoff_millisecs(
    job_creation_timestamp_millisecs: i64,
    archive_retention_period_millisecs: NonZeroU64,
) -> i64 {
    job_creation_timestamp_millisecs
        .saturating_sub_unsigned(archive_retention_period_millisecs.get())
}

/// Derives a task's timeout policy from the size of the archive it processes.
///
/// The soft timeout is an aggressive estimate of the task's execution time, whereas the hard
/// timeout is a conservative deadline that assumes the entire archive is extracted.
///
/// # Returns
///
/// The task's timeout policy.
fn task_timeout_policy(
    archive_uncompressed_size: u64,
    rates: &ArchiveTaskTimeoutRates,
) -> TimeoutPolicy {
    const BYTES_PER_MIB: u64 = 1024 * 1024;
    const MIN_SOFT_TIMEOUT_MILLISECS: u64 = 1000;
    const MIN_HARD_TIMEOUT_MILLISECS: u64 = 10_000;

    /// The maximum timeout accepted by Spider, in milliseconds (24 hours).
    const MAX_TIMEOUT_MILLISECS: u64 = 1000 * 60 * 60 * 24;

    const _: () = assert!(MIN_SOFT_TIMEOUT_MILLISECS < MIN_HARD_TIMEOUT_MILLISECS);
    const _: () = assert!(MIN_HARD_TIMEOUT_MILLISECS <= MAX_TIMEOUT_MILLISECS);

    let hard_timeout_ms = (archive_uncompressed_size.saturating_mul(rates.hard_millisecs_per_mib)
        / BYTES_PER_MIB)
        .clamp(MIN_HARD_TIMEOUT_MILLISECS, MAX_TIMEOUT_MILLISECS);
    let soft_timeout_ms = (archive_uncompressed_size.saturating_mul(rates.soft_millisecs_per_mib)
        / BYTES_PER_MIB)
        .clamp(MIN_SOFT_TIMEOUT_MILLISECS, hard_timeout_ms - 1);

    TimeoutPolicy {
        soft_timeout_ms,
        hard_timeout_ms,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::num::NonZeroU64;
    use std::num::NonZeroUsize;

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
    use clp_rust_utils::task_io::query::SelectedArchive;
    use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
    use non_empty_string::NonEmptyString;
    use spider_core::task::TimeoutPolicy;

    use super::ArchiveSelector;
    use super::DistinctDatasetNames;
    use super::SEARCH_TIMEOUT_RATES;
    use super::resolve_dataset_ids;
    use super::retention_cutoff_millisecs;
    use super::task_timeout_policy;
    use crate::Error;
    use crate::job_handle::ArchiveSelectionOptions;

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

    #[test]
    fn duplicate_requested_datasets_count_once_toward_max_datasets_per_query() -> anyhow::Result<()>
    {
        let max_datasets_per_query = NonZeroUsize::new(1);
        let default_dataset = DatasetName::default();
        let duplicates =
            NonEmptyDatasetNames::try_from(vec![default_dataset.clone(), default_dataset.clone()])?;
        assert_eq!(
            DistinctDatasetNames::deduplicate_and_validate(&duplicates, max_datasets_per_query)
                .expect("duplicate datasets should count once")
                .iter()
                .collect::<Vec<_>>(),
            [&default_dataset]
        );
        let other_dataset: DatasetName = "other".parse()?;
        let distinct = NonEmptyDatasetNames::try_from(vec![default_dataset, other_dataset])?;
        let error =
            DistinctDatasetNames::deduplicate_and_validate(&distinct, max_datasets_per_query)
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
        Ok(())
    }

    #[test]
    fn deduplicated_requested_datasets_keep_their_request_order() -> anyhow::Result<()> {
        let [c, a, d, b]: [DatasetName; 4] =
            ["c".parse()?, "a".parse()?, "d".parse()?, "b".parse()?];
        let requested = NonEmptyDatasetNames::try_from(vec![
            c.clone(),
            a.clone(),
            c.clone(),
            d.clone(),
            b.clone(),
            a.clone(),
        ])?;
        assert_eq!(
            DistinctDatasetNames::deduplicate_and_validate(&requested, None)
                .expect("no limit should accept every dataset")
                .iter()
                .collect::<Vec<_>>(),
            [&c, &a, &d, &b]
        );
        Ok(())
    }

    #[test]
    fn retention_cutoff_is_relative_to_job_creation() {
        assert_eq!(
            retention_cutoff_millisecs(
                1500,
                NonZeroU64::new(1000).expect("1000 is a positive retention period")
            ),
            500
        );
        assert_eq!(
            retention_cutoff_millisecs(i64::MIN, NonZeroU64::MIN),
            i64::MIN
        );
    }

    #[test]
    fn search_task_timeouts_scale_with_archive_size_and_respect_limits() {
        const MIB: u64 = 1024 * 1024;

        for (archive_size, expected_soft_timeout_ms, expected_hard_timeout_ms) in [
            (1, 1_000, 10_000),
            (1024 * MIB + MIB / 2, 10_245, 2_049_000),
            (u64::MAX, 86_399_999, 86_400_000),
        ] {
            assert_eq!(
                task_timeout_policy(archive_size, &SEARCH_TIMEOUT_RATES),
                TimeoutPolicy {
                    soft_timeout_ms: expected_soft_timeout_ms,
                    hard_timeout_ms: expected_hard_timeout_ms,
                },
                "timeout policy for {archive_size} bytes"
            );
        }
    }
}
