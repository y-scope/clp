//! Task graph construction for extraction jobs.

use clp_rust_utils::job_config::ExtractJobConfig;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::task_io::extraction::ExtractTaskInput;
use spider_core::task::ExecutionPolicy;
use spider_core::task::TimeoutPolicy;

use super::task_graph::build_extract_task_graph;
use crate::Error;
use crate::job_handle::JobPlan;

/// Builds the extraction task graph for the requested archive.
///
/// # Returns
///
/// The extraction [`JobPlan`] on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * Forwards `build_extract_task_graph`'s return values on failure.
pub fn plan(
    job_id: QueryJobId,
    extract_job_config: ExtractJobConfig,
    max_num_retry: u32,
) -> Result<JobPlan, Error> {
    const SOFT_TIMEOUT_MILLISECS: u64 = 30 * 60 * 1000;
    const HARD_TIMEOUT_MILLISECS: u64 = 2 * 60 * 60 * 1000;

    let policy = ExecutionPolicy {
        max_num_retry,
        timeout_policy: TimeoutPolicy {
            soft_timeout_ms: SOFT_TIMEOUT_MILLISECS,
            hard_timeout_ms: HARD_TIMEOUT_MILLISECS,
        },
        ..ExecutionPolicy::default()
    };
    let input = ExtractTaskInput {
        job_id,
        dataset: extract_job_config.dataset,
        archive_uuid: extract_job_config.archive_uuid,
        target_chunk_size: extract_job_config.target_chunk_size,
    };
    build_extract_task_graph(policy, &input)
}
