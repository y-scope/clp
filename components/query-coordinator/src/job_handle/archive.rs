//! Shared helpers for archive planning.

use std::collections::HashSet;
use std::num::NonZeroI64;
use std::num::NonZeroU64;

use clp_rust_utils::clp_config::package::config::Database;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::dataset::NonEmptyDatasetNames;
use clp_rust_utils::types::ArchiveUuid;
use spider_core::task::ExecutionPolicy;
use spider_core::task::TimeoutPolicy;
use sqlx::MySqlPool;

use crate::Error;

pub(super) const EXTRACTION_TIMEOUT_RATES: ArchiveTaskTimeoutRates = ArchiveTaskTimeoutRates {
    soft_millisecs_per_mib: 500,
    hard_millisecs_per_mib: 2000,
};

pub(super) const SEARCH_TIMEOUT_RATES: ArchiveTaskTimeoutRates = ArchiveTaskTimeoutRates {
    soft_millisecs_per_mib: 10,
    hard_millisecs_per_mib: 2000,
};

/// Metadata for an archive in a dataset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ArchiveMetadata {
    /// The archive's UUID.
    pub(super) uuid: ArchiveUuid,

    /// The archive's dataset.
    pub(super) dataset: DatasetName,

    /// The archive's uncompressed size in bytes.
    pub(super) uncompressed_size: u64,

    /// The archive's end timestamp in Unix epoch milliseconds, if known.
    pub(super) end_timestamp: Option<NonZeroI64>,
}

impl ArchiveMetadata {
    /// # Returns
    ///
    /// Whether the archive has a known end timestamp before the retention cutoff.
    pub(super) fn is_outside_retention(&self, cutoff_millisecs: Option<i64>) -> bool {
        self.end_timestamp
            .zip(cutoff_millisecs)
            .is_some_and(|(end_timestamp, cutoff)| end_timestamp.get() < cutoff)
    }
}

/// Timeout rates in milliseconds per MiB of uncompressed archive data.
pub(super) struct ArchiveTaskTimeoutRates {
    soft_millisecs_per_mib: u64,
    hard_millisecs_per_mib: u64,
}

/// A non-empty set of distinct dataset names.
///
/// # Type Parameters
///
/// * `'dataset_lifetime` - The lifetime of the borrowed dataset names.
#[derive(Debug)]
pub(super) struct NonEmptyDatasetNameSet<'dataset_lifetime> {
    names: HashSet<&'dataset_lifetime DatasetName>,
}

impl<'dataset_lifetime> NonEmptyDatasetNameSet<'dataset_lifetime> {
    /// # Returns
    ///
    /// An iterator over the distinct dataset names.
    pub(super) fn iter(&self) -> impl Iterator<Item = &'dataset_lifetime DatasetName> + '_ {
        self.names.iter().copied()
    }

    /// # Returns
    ///
    /// The number of distinct dataset names.
    pub(super) fn len(&self) -> usize {
        self.names.len()
    }
}

impl<'dataset_lifetime> From<&'dataset_lifetime NonEmptyDatasetNames>
    for NonEmptyDatasetNameSet<'dataset_lifetime>
{
    fn from(names: &'dataset_lifetime NonEmptyDatasetNames) -> Self {
        Self {
            names: names.as_slice().iter().collect(),
        }
    }
}

impl<'dataset_lifetime> From<&'dataset_lifetime DatasetName>
    for NonEmptyDatasetNameSet<'dataset_lifetime>
{
    fn from(dataset: &'dataset_lifetime DatasetName) -> Self {
        Self {
            names: HashSet::from([dataset]),
        }
    }
}

/// Checks that every requested dataset exists in the metadata database.
///
/// # Errors
///
/// Returns an error if:
///
/// * [`Error::InvalidJobConfig`] if any requested dataset doesn't exist.
/// * Forwards [`sqlx::query::QueryScalar::fetch_one`]'s return values on failure.
pub(super) async fn ensure_datasets_exist(
    db_pool: &MySqlPool,
    db_config: &Database,
    datasets: &NonEmptyDatasetNameSet<'_>,
) -> Result<(), Error> {
    let datasets_table = db_config.datasets_table_name();
    let mut query_builder = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
        "SELECT COUNT(*) FROM `{datasets_table}` WHERE CAST(`name` AS BINARY) IN ("
    ));
    let mut separated_datasets = query_builder.separated(", ");
    for dataset in datasets.iter() {
        separated_datasets.push_bind(dataset);
    }
    query_builder.push(")");

    let num_existing_datasets: i64 = query_builder
        .build_query_scalar()
        .fetch_one(db_pool)
        .await?;
    if usize::try_from(num_existing_datasets).ok() != Some(datasets.len()) {
        return Err(Error::InvalidJobConfig(
            "one or more requested datasets don't exist".to_owned(),
        ));
    }

    Ok(())
}

/// Looks up one archive in the given dataset's metadata table.
///
/// # Returns
///
/// The requested archive's metadata on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * [`Error::InvalidJobConfig`] if the archive doesn't exist in the dataset.
/// * Forwards [`ensure_datasets_exist`]'s return values on failure.
/// * Forwards [`sqlx::query::QueryAs::fetch_optional`]'s return values on failure.
pub(super) async fn fetch_archive_metadata(
    db_pool: &MySqlPool,
    db_config: &Database,
    dataset: DatasetName,
    archive_uuid: ArchiveUuid,
) -> Result<ArchiveMetadata, Error> {
    ensure_datasets_exist(db_pool, db_config, &NonEmptyDatasetNameSet::from(&dataset)).await?;
    let archives_table = db_config.archives_table_name(&dataset);
    let Some(row) = sqlx::query_as::<_, ArchiveSizeAndTimestamp>(&format!(
        "SELECT `uncompressed_size`, `end_timestamp` FROM `{archives_table}` WHERE `id` = ?"
    ))
    .bind(archive_uuid)
    .fetch_optional(db_pool)
    .await?
    else {
        return Err(Error::InvalidJobConfig(format!(
            "archive {archive_uuid} doesn't exist in dataset {dataset}"
        )));
    };

    Ok(ArchiveMetadata {
        uuid: archive_uuid,
        dataset,
        uncompressed_size: row.uncompressed_size,
        end_timestamp: NonZeroI64::new(row.end_timestamp),
    })
}

/// Computes the retention cutoff relative to the job's creation time.
///
/// # Returns
///
/// The inclusive lower bound on archive end timestamps in Unix epoch milliseconds.
pub(super) const fn retention_cutoff_millisecs(
    job_creation_timestamp_millisecs: i64,
    archive_retention_period_millisecs: NonZeroU64,
) -> i64 {
    job_creation_timestamp_millisecs
        .saturating_sub_unsigned(archive_retention_period_millisecs.get())
}

/// Derives a task's execution policy from the size of the archive it processes.
///
/// The soft timeout is an aggressive estimate of the task's execution time, whereas the hard
/// timeout is a conservative deadline that assumes the entire archive is extracted.
///
/// # Returns
///
/// The task's execution policy.
pub(super) fn task_execution_policy(
    archive_uncompressed_size: u64,
    rates: &ArchiveTaskTimeoutRates,
    max_num_retry: u32,
) -> ExecutionPolicy {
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

    ExecutionPolicy {
        max_num_retry,
        timeout_policy: TimeoutPolicy {
            soft_timeout_ms,
            hard_timeout_ms,
        },
        ..ExecutionPolicy::default()
    }
}

/// The size and end timestamp columns in an archives table.
#[derive(sqlx::FromRow)]
struct ArchiveSizeAndTimestamp {
    #[sqlx(try_from = "i64")]
    uncompressed_size: u64,
    end_timestamp: i64,
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::SEARCH_TIMEOUT_RATES;
    use super::retention_cutoff_millisecs;
    use super::task_execution_policy;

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
    fn retention_exempts_unknown_end_timestamps_and_includes_the_cutoff() {
        use std::num::NonZeroI64;

        use clp_rust_utils::dataset::DatasetName;

        use super::ArchiveMetadata;

        let archive = ArchiveMetadata {
            uuid: "018e90e5-8b2a-4a61-a2fc-cac799936caf"
                .parse()
                .expect("the fixture archive UUID is valid"),
            dataset: DatasetName::default(),
            uncompressed_size: 1,
            end_timestamp: None,
        };
        for (end_timestamp, cutoff, is_expired) in [
            (499, None, false),
            (0, Some(500), false),
            (-1, Some(500), true),
            (499, Some(500), true),
            (500, Some(500), false),
            (501, Some(500), false),
        ] {
            let archive = ArchiveMetadata {
                end_timestamp: NonZeroI64::new(end_timestamp),
                ..archive.clone()
            };
            assert_eq!(
                archive.is_outside_retention(cutoff),
                is_expired,
                "end timestamp {end_timestamp} and cutoff {cutoff:?}"
            );
        }
    }

    #[test]
    fn search_task_timeouts_scale_with_archive_size_and_respect_limits() {
        const MIB: u64 = 1024 * 1024;
        const MAX_NUM_RETRY: u32 = 3;

        for (archive_size, expected_soft_timeout_ms, expected_hard_timeout_ms) in [
            (1, 1_000, 10_000),
            (1024 * MIB + MIB / 2, 10_245, 2_049_000),
            (u64::MAX, 86_399_999, 86_400_000),
        ] {
            let policy = task_execution_policy(archive_size, &SEARCH_TIMEOUT_RATES, MAX_NUM_RETRY);
            assert_eq!(
                policy.timeout_policy.soft_timeout_ms, expected_soft_timeout_ms,
                "soft timeout for {archive_size} bytes"
            );
            assert_eq!(
                policy.timeout_policy.hard_timeout_ms, expected_hard_timeout_ms,
                "hard timeout for {archive_size} bytes"
            );
            assert_eq!(policy.max_num_retry, MAX_NUM_RETRY);
        }
    }

    #[test]
    fn extraction_task_timeouts_scale_with_archive_size_and_respect_limits() {
        use super::EXTRACTION_TIMEOUT_RATES;

        const MIB: u64 = 1024 * 1024;

        for (archive_size, expected_soft_timeout_ms, expected_hard_timeout_ms) in [
            (1, 1_000, 10_000),
            (100 * MIB + MIB / 2, 50_250, 201_000),
            (u64::MAX, 86_399_999, 86_400_000),
        ] {
            let policy = task_execution_policy(archive_size, &EXTRACTION_TIMEOUT_RATES, 3);
            assert_eq!(
                policy.timeout_policy.soft_timeout_ms, expected_soft_timeout_ms,
                "soft timeout for {archive_size} bytes"
            );
            assert_eq!(
                policy.timeout_policy.hard_timeout_ms, expected_hard_timeout_ms,
                "hard timeout for {archive_size} bytes"
            );
        }
    }
}
