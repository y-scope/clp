//! Submission and status polling for extraction jobs.

use std::ops::ControlFlow;

use clp_rust_utils::clp_config::package::config::QueryJobPollingConfig;
use clp_rust_utils::clp_config::package::config::StorageEngine;
use clp_rust_utils::database::mysql::query_job;
use clp_rust_utils::job_config::ExtractJobConfig;
use clp_rust_utils::job_config::JobConfig;
use clp_rust_utils::job_config::QueryJobStatus;
use sqlx::MySqlPool;

use crate::error::ClientError;
use crate::job_polling;

/// Checks that the storage engine supports stream extraction.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError::InvalidInput`] if the storage engine isn't clp-s.
pub fn validate_storage_engine(storage_engine: &StorageEngine) -> Result<(), ClientError> {
    if *storage_engine != StorageEngine::ClpS {
        return Err(ClientError::InvalidInput(
            "stream extraction requires the clp-s storage engine".to_owned(),
        ));
    }
    Ok(())
}

/// Submits a JSON extraction job and waits until it finishes.
///
/// # Returns
///
/// The ID of the completed extraction job on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`query_job::submit`]'s errors.
/// * [`job_polling::wait_for_status`]'s errors, including [`ClientError::ExtractionJobNotFound`] if
///   the job is missing during polling.
/// * [`query_job::get_status`]'s errors.
/// * [`extraction_poll_result`]'s errors.
pub async fn submit_and_wait(
    sql_pool: &MySqlPool,
    polling_config: &QueryJobPollingConfig,
    job_config: ExtractJobConfig,
) -> Result<u64, ClientError> {
    let job_id = query_job::submit(sql_pool, &JobConfig::Extract(job_config)).await?;
    let sql_pool = sql_pool.clone();
    job_polling::wait_for_status(
        polling_config,
        async move || query_job::get_status(&sql_pool, job_id).await,
        || ClientError::ExtractionJobNotFound(job_id),
        |status| extraction_poll_result(job_id, status),
    )
    .await?;
    Ok(job_id)
}

/// # Returns
///
/// [`ControlFlow::Break`] with `Ok(())` on success, or [`ControlFlow::Continue`] if the extraction
/// job has not reached a terminal status.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError::ExtractionJobFailed`] if the extraction job fails, is killed, or is cancelled.
///   The error is returned as [`Err`] inside [`ControlFlow::Break`].
const fn extraction_poll_result(
    job_id: u64,
    status: QueryJobStatus,
) -> ControlFlow<Result<(), ClientError>> {
    match status {
        QueryJobStatus::Succeeded => ControlFlow::Break(Ok(())),
        QueryJobStatus::Pending
        | QueryJobStatus::Running
        | QueryJobStatus::CancelRequested
        | QueryJobStatus::Cancelling => ControlFlow::Continue(()),
        QueryJobStatus::Failed | QueryJobStatus::Killed | QueryJobStatus::Cancelled => {
            ControlFlow::Break(Err(ClientError::ExtractionJobFailed { job_id, status }))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;

    use clp_rust_utils::job_config::QueryJobStatus as Status;

    use super::extraction_poll_result;
    use crate::error::ClientError;

    #[test]
    fn extraction_poll_result_maps_every_status() {
        const JOB_ID: u64 = 42;

        for (status, expected) in [
            (Status::Pending, ControlFlow::Continue(())),
            (Status::Running, ControlFlow::Continue(())),
            (Status::Succeeded, ControlFlow::Break(Ok(()))),
            (Status::Failed, ControlFlow::Break(Err(Status::Failed))),
            (Status::CancelRequested, ControlFlow::Continue(())),
            (Status::Cancelling, ControlFlow::Continue(())),
            (
                Status::Cancelled,
                ControlFlow::Break(Err(Status::Cancelled)),
            ),
            (Status::Killed, ControlFlow::Break(Err(Status::Killed))),
        ] {
            let result = extraction_poll_result(JOB_ID, status).map_break(|result| {
                result.map_err(|error| {
                    let ClientError::ExtractionJobFailed {
                        job_id,
                        status: failed_status,
                    } = error
                    else {
                        panic!("status {status:?} returned {error:?}");
                    };
                    assert_eq!(job_id, JOB_ID, "status: {status:?}");
                    failed_status
                })
            });
            assert_eq!(result, expected, "status: {status:?}");
        }
    }
}
