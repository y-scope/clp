//! Archive selection for search queries from the shared metadata tables.

use std::cmp::Reverse;
use std::collections::HashMap;

use clp_db::ArchiveLookup;
use clp_db::DatasetLookup;
use clp_rust_utils::dataset::DatasetId;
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
    /// ## Forwarded from calls
    ///
    /// * [`NonEmptyDatasetNameSet::deduplicate_and_validate`]'s errors.
    /// * [`DatasetLookup::get_dataset_ids_by_names`]'s errors.
    /// * [`resolve_dataset_ids`]'s errors.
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

/// Pairs each requested dataset with its ID.
///
/// # Returns
///
/// The requested datasets, in the requested order, each paired with its ID from `dataset_ids`, on
/// success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::InvalidJobConfig`] naming, in the requested order, every requested dataset that isn't
///   in `dataset_ids`, if there is any.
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

    use clp_rust_utils::dataset::DatasetId;
    use clp_rust_utils::dataset::DatasetName;

    use super::resolve_dataset_ids;
    use crate::Error;

    #[test]
    fn resolve_dataset_ids_keeps_the_requested_order_and_fails_if_any_dataset_is_missing()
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
