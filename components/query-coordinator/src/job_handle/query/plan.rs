//! Archive selection and task graph construction for search queries.

use std::sync::Arc;

use clp_rust_utils::job_config::QueryJobConfig;
use clp_rust_utils::job_config::QueryJobId;

use super::archive_selector::ArchiveSelector;
use super::task_graph::build_query_task_graph;
use crate::Error;
use crate::job_handle::JobHandleContext;
use crate::job_handle::JobPlan;

/// Selects the archives to search and builds the query task graph.
///
/// # Returns
///
/// A [`JobPlan`] on success, or [`None`] if no archives matched and no timeline was requested.
///
/// # Errors
///
/// Returns an error if:
///
/// * Forwards [`ArchiveSelector::select`]'s return values on failure.
/// * Forwards [`build_query_task_graph`]'s return values on failure.
pub async fn plan(
    context: Arc<JobHandleContext>,
    job_id: QueryJobId,
    query_job_config: QueryJobConfig,
    job_creation_timestamp_millisecs: i64,
) -> Result<Option<JobPlan>, Error> {
    let archives_to_search = ArchiveSelector::new(
        &context.db_pool,
        &context.db_config,
        &context.archive_selection_options,
    )
    .select(
        &query_job_config.query,
        job_creation_timestamp_millisecs,
        context.spider_option.query_task_max_retry,
    )
    .await?;

    // A timeline still needs a commit task to publish an empty result.
    if archives_to_search.is_empty() && !query_job_config.output.has_timeline() {
        return Ok(None);
    }

    let (graph, input) = build_query_task_graph(
        job_id,
        &query_job_config.query,
        &query_job_config.output,
        archives_to_search,
    )?;
    Ok(Some(JobPlan { graph, input }))
}
