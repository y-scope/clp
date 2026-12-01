//! Archive selection and task graph construction for extraction jobs.

use std::sync::Arc;

use clp_rust_utils::job_config::ExtractJobConfig;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::task_io::extraction::ExtractTaskInput;

use super::task_graph::build_extract_task_graph;
use crate::Error;
use crate::job_handle::JobHandleContext;
use crate::job_handle::JobPlan;
use crate::job_handle::archive::EXTRACTION_TIMEOUT_RATES;
use crate::job_handle::archive::fetch_archive_metadata;
use crate::job_handle::archive::retention_cutoff_millisecs;
use crate::job_handle::archive::task_execution_policy;

/// Selects the requested archive and builds its extraction task graph.
///
/// # Returns
///
/// [`Some`] containing a [`JobPlan`] on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * [`Error::InvalidJobConfig`] if the archive lies outside the retention period.
/// * Forwards `fetch_archive_metadata`'s return values on failure.
/// * Forwards `build_extract_task_graph`'s return values on failure.
pub async fn plan(
    context: Arc<JobHandleContext>,
    job_id: QueryJobId,
    extract_job_config: ExtractJobConfig,
    job_creation_timestamp_millisecs: i64,
) -> Result<Option<JobPlan>, Error> {
    let archive = fetch_archive_metadata(
        &context.db_pool,
        &context.db_config,
        extract_job_config.dataset,
        extract_job_config.archive_uuid,
    )
    .await?;
    let cutoff = context
        .archive_selection_options
        .archive_retention_period_millisecs
        .map(|period| retention_cutoff_millisecs(job_creation_timestamp_millisecs, period));
    if archive.is_outside_retention(cutoff) {
        return Err(Error::InvalidJobConfig(format!(
            "archive {} in dataset {} lies outside the retention period",
            archive.uuid, archive.dataset
        )));
    }

    let policy = task_execution_policy(
        archive.uncompressed_size,
        &EXTRACTION_TIMEOUT_RATES,
        context.spider_option.query_task_max_retry,
    );
    let input = ExtractTaskInput {
        job_id,
        dataset: archive.dataset,
        archive_uuid: archive.uuid,
        target_chunk_size: extract_job_config.target_chunk_size,
    };
    build_extract_task_graph(policy, &input).map(Some)
}
