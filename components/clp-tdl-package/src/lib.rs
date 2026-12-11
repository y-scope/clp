//! Spider TDL package `clp`, providing CLP compression and query tasks for Spider task executors.

pub mod common;
mod task;

use spider_tdl::TdlError;

/// Initializes this package's process-global state.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`common::init_runtime`]'s errors, as [`TdlError::ExecutionError`].
/// * [`common::init_config`]'s errors, as [`TdlError::ExecutionError`].
/// * [`common::init_clp_home`]'s errors, as [`TdlError::ExecutionError`].
/// * [`common::init_stderr_tracing_subscriber`]'s errors, as [`TdlError::ExecutionError`].
fn package_init() -> Result<(), TdlError> {
    common::init_runtime().map_err(|e| TdlError::ExecutionError(format!("{e:#}")))?;
    common::init_config().map_err(|e| TdlError::ExecutionError(format!("{e:#}")))?;
    common::init_clp_home().map_err(|e| TdlError::ExecutionError(format!("{e:#}")))?;
    common::init_stderr_tracing_subscriber().map_err(|e| {
        TdlError::ExecutionError(format!("failed to install the tracing subscriber: {e}"))
    })?;
    Ok(())
}

spider_tdl::register_tdl_package! {
    package_name: "clp",
    init: package_init,
    tasks: [
        task::compression::s3_compress_task,
        task::compression::fs_compress_task,
        task::compression::commit_task,
        task::query::clp_s_search_task,
        task::query::count_timeline_task,
        task::query::clp_s_extract_json_task,
        task::query::commit_timeline_task,
        task::query::launch_top_n_query_subtrees_task,
        task::query::finish_hit_batch_task,
        task::query::publish_hits_task,
    ],
}
