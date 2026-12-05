//! Submission and status polling for extraction jobs.

use std::ops::ControlFlow;

use clp_rust_utils::clp_config::package::config::QueryJobPollingConfig;
use clp_rust_utils::clp_config::package::config::StorageEngine;
use clp_rust_utils::database::mysql::query_job;
use clp_rust_utils::job_config::ExtractJobConfig;
use clp_rust_utils::job_config::JobConfig;
use clp_rust_utils::job_config::QueryJobStatus;
use serde::Serialize;
use sqlx::MySqlPool;
use utoipa::ToSchema;

use crate::error::ClientError;
use crate::job_polling;

/// The terminal outcome of a submitted extraction job.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Succeeded {
        job_id: u64,
    },
    Unsuccessful {
        job_id: u64,
        status: ExtractionFailureStatus,
    },
}

impl Outcome {
    /// # Returns
    ///
    /// The job outcome if the status is terminal, or [`None`] if it is not.
    const fn from_status(job_id: u64, status: QueryJobStatus) -> Option<Self> {
        let status = match status {
            QueryJobStatus::Succeeded => return Some(Self::Succeeded { job_id }),
            QueryJobStatus::Failed => ExtractionFailureStatus::Failed,
            QueryJobStatus::Killed => ExtractionFailureStatus::Killed,
            QueryJobStatus::Cancelled => ExtractionFailureStatus::Cancelled,
            QueryJobStatus::Pending
            | QueryJobStatus::Running
            | QueryJobStatus::CancelRequested
            | QueryJobStatus::Cancelling => return None,
        };
        Some(Self::Unsuccessful { job_id, status })
    }
}

/// Unsuccessful terminal statuses of an extraction job.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionFailureStatus {
    Failed,
    Killed,
    Cancelled,
}

impl From<ExtractionFailureStatus> for QueryJobStatus {
    fn from(status: ExtractionFailureStatus) -> Self {
        match status {
            ExtractionFailureStatus::Failed => Self::Failed,
            ExtractionFailureStatus::Killed => Self::Killed,
            ExtractionFailureStatus::Cancelled => Self::Cancelled,
        }
    }
}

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
/// The ID and terminal outcome of the completed extraction job on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`query_job::submit`]'s errors.
/// * [`job_polling::wait_for_status`]'s errors, including [`ClientError::ExtractionJobNotFound`] if
///   the job is missing during polling.
/// * [`query_job::get_status`]'s errors.
pub async fn submit_and_wait(
    sql_pool: &MySqlPool,
    polling_config: &QueryJobPollingConfig,
    job_config: ExtractJobConfig,
) -> Result<Outcome, ClientError> {
    let job_id = query_job::submit(sql_pool, &JobConfig::Extract(job_config)).await?;
    let sql_pool = sql_pool.clone();
    let status = job_polling::wait_for_status(
        polling_config,
        async move || query_job::get_status(&sql_pool, job_id).await,
        || ClientError::ExtractionJobNotFound(job_id),
        |status| {
            if Outcome::from_status(job_id, status).is_some() {
                ControlFlow::Break(Ok(()))
            } else {
                ControlFlow::Continue(())
            }
        },
    )
    .await?;
    Ok(Outcome::from_status(job_id, status).expect("polling stops only for a terminal outcome"))
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::job_config::QueryJobStatus as Status;

    use super::ExtractionFailureStatus;
    use super::Outcome;

    #[test]
    fn extraction_outcome_exists_only_for_terminal_statuses() {
        const JOB_ID: u64 = 42;

        for (status, expected) in [
            (Status::Pending, None),
            (Status::Running, None),
            (Status::CancelRequested, None),
            (Status::Cancelling, None),
            (
                Status::Succeeded,
                Some(Outcome::Succeeded { job_id: JOB_ID }),
            ),
            (
                Status::Failed,
                Some(Outcome::Unsuccessful {
                    job_id: JOB_ID,
                    status: ExtractionFailureStatus::Failed,
                }),
            ),
            (
                Status::Killed,
                Some(Outcome::Unsuccessful {
                    job_id: JOB_ID,
                    status: ExtractionFailureStatus::Killed,
                }),
            ),
            (
                Status::Cancelled,
                Some(Outcome::Unsuccessful {
                    job_id: JOB_ID,
                    status: ExtractionFailureStatus::Cancelled,
                }),
            ),
        ] {
            assert_eq!(
                Outcome::from_status(JOB_ID, status),
                expected,
                "status: {status:?}"
            );
        }
    }
}
