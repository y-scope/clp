//! The query tasks: the `#[task]` wrappers Spider invokes and their implementations.

use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::job_config::QueryOutput;
use clp_rust_utils::job_config::SearchQuery;
use clp_rust_utils::task_io::extraction::ExtractTaskInput;
use clp_rust_utils::task_io::top_n::TopNSearch;
use clp_rust_utils::types::ArchiveUuid;
use spider_tdl::TaskContext;
use spider_tdl::TdlError;
use spider_tdl::task;

use crate::task::utils::into_tdl_error;

mod archive_input;
mod commit;
mod extract;
mod results_cache;
mod search;
mod top_n;

#[task(name = "query::clp_s_search")]
pub(crate) fn clp_s_search_task(
    ctx: TaskContext,
    query_job_id: QueryJobId,
    query: SearchQuery,
    dataset: DatasetName,
    archive_uuid: ArchiveUuid,
    output: QueryOutput,
) -> Result<(), TdlError> {
    search::search(
        &ctx,
        crate::common::spider_task_executor_config(),
        query_job_id,
        &query,
        archive_uuid,
        &dataset,
        &output,
    )
    .map_err(into_tdl_error)
}

#[task(name = "query::clp_s_extract_json")]
pub(crate) fn clp_s_extract_json_task(
    ctx: TaskContext,
    input: ExtractTaskInput,
) -> Result<(), TdlError> {
    extract::extract(
        &crate::common::runtime(),
        crate::common::clp_home(),
        crate::common::spider_task_executor_config(),
        ctx.task_instance_id(),
        &input,
    )
    .inspect_err(|error| {
        tracing::error!(
            job_id = % ctx.job_id(),
            task_id = % ctx.task_id(),
            task_instance_id = ctx.task_instance_id(),
            query_job_id = input.job_id,
            error = ? error,
            "CLP extraction task failed."
        );
    })
    .map_err(into_tdl_error)
}

#[task(name = "query::commit_timeline")]
pub(crate) fn commit_timeline_task(ctx: TaskContext) -> Result<(), TdlError> {
    crate::common::runtime()
        .block_on(commit::commit_timeline_results(
            ctx.job_id(),
            crate::common::spider_task_executor_config(),
        ))
        .map_err(into_tdl_error)
}

#[task(name = "query::count_timeline")]
pub(crate) fn count_timeline_task(
    ctx: TaskContext,
    query_job_id: QueryJobId,
    query: SearchQuery,
    dataset: DatasetName,
    archive_uuid: ArchiveUuid,
    output: QueryOutput,
) -> Result<(), TdlError> {
    tracing::info!(
        job_id = % ctx.job_id(),
        task_id = % ctx.task_id(),
        task_instance_id = ctx.task_instance_id(),
        query_job_id,
        dataset = % dataset,
        archive_uuid = % archive_uuid,
        "Started the timeline count task."
    );
    search::count_timeline(
        crate::common::spider_task_executor_config(),
        query_job_id,
        &query,
        archive_uuid,
        &dataset,
        &output,
    )
    .inspect_err(|error| {
        tracing::error!(
            job_id = % ctx.job_id(),
            task_id = % ctx.task_id(),
            task_instance_id = ctx.task_instance_id(),
            query_job_id,
            dataset = % dataset,
            archive_uuid = % archive_uuid,
            error = ? error,
            "CLP archive count task failed."
        );
    })
    .map_err(into_tdl_error)
}

#[task(name = "query::publish_hits")]
pub(crate) fn publish_hits_task(ctx: TaskContext) -> Result<(), TdlError> {
    let query_job_id = ctx
        .get_task_graph_outputs()
        .and_then(|outputs| top_n::decode_query_job_id(outputs.as_deref()))
        .inspect_err(|error| {
            tracing::error!(
                job_id = % ctx.job_id(),
                task_id = % ctx.task_id(),
                task_instance_id = ctx.task_instance_id(),
                error = ? error,
                "Failed to decode the query job ID of the hit publication task."
            );
        })?;
    tracing::info!(
        job_id = % ctx.job_id(),
        task_id = % ctx.task_id(),
        task_instance_id = ctx.task_instance_id(),
        query_job_id,
        "Started the hit publication task."
    );
    let results_cache = &crate::common::spider_task_executor_config().results_cache;
    crate::common::runtime()
        .block_on(top_n::publish_hits(query_job_id, results_cache))
        .inspect_err(|error| {
            tracing::error!(
                job_id = % ctx.job_id(),
                task_id = % ctx.task_id(),
                task_instance_id = ctx.task_instance_id(),
                query_job_id,
                error = ? error,
                "CLP hit publication task failed."
            );
        })
        .map_err(into_tdl_error)
}

/// Prepares a combined search's child jobs.
///
/// Existing [`TdlError`] values pass through and other errors become [`TdlError::ExecutionError`].
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`top_n::start_search`]'s errors, as [`TdlError`].
#[task(name = "query::start_search")]
pub(crate) fn start_search_task(ctx: TaskContext, search: TopNSearch) -> Result<(), TdlError> {
    let query_job_id = search.job_id();
    tracing::info!(
        job_id = % ctx.job_id(),
        task_id = % ctx.task_id(),
        task_instance_id = ctx.task_instance_id(),
        query_job_id,
        "Started the combined search task."
    );
    top_n::start_search(&ctx, search)
        .inspect_err(|error| {
            tracing::error!(
                job_id = % ctx.job_id(),
                task_id = % ctx.task_id(),
                task_instance_id = ctx.task_instance_id(),
                query_job_id,
                error = ? error,
                "CLP combined search task failed."
            );
        })
        .map_err(into_tdl_error)
}

/// Advances the hit search after a batch completes.
///
/// Existing [`TdlError`] values pass through and other errors become [`TdlError::ExecutionError`].
///
/// # Returns
///
/// The CLP query job ID on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`top_n::finish_hit_batch`]'s errors, as [`TdlError`].
#[task(name = "query::finish_hit_batch")]
pub(crate) fn finish_hit_batch_task(
    ctx: TaskContext,
    search: TopNSearch,
) -> Result<QueryJobId, TdlError> {
    let query_job_id = search.job_id();
    tracing::info!(
        job_id = % ctx.job_id(),
        task_id = % ctx.task_id(),
        task_instance_id = ctx.task_instance_id(),
        query_job_id,
        "Started the hit batch finisher task."
    );
    let results_cache = &crate::common::spider_task_executor_config().results_cache;
    crate::common::runtime()
        .block_on(top_n::finish_hit_batch(&ctx, search, results_cache))
        .inspect_err(|error| {
            tracing::error!(
                job_id = % ctx.job_id(),
                task_id = % ctx.task_id(),
                task_instance_id = ctx.task_instance_id(),
                query_job_id,
                error = ? error,
                "CLP hit batch finisher task failed."
            );
        })
        .map_err(into_tdl_error)
}
