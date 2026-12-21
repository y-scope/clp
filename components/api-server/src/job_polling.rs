//! Polling for job status in the query jobs table.

use std::num::NonZeroU64;
use std::ops::ControlFlow;
use std::time::Duration;

use clp_rust_utils::clp_config::package::config::QueryJobPollingConfig;
use clp_rust_utils::job_config::QueryJobStatus;

use crate::error::ClientError;

/// Reads a job's status immediately, then polls with backoff until `evaluate_status` returns
/// [`ControlFlow::Break`].
///
/// # Returns
///
/// The job status at which polling stopped on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError`] returned from `job_not_found` if the job doesn't exist.
///
/// ## Forwarded from calls
///
/// * `read_status`'s errors.
///
/// ## Forwarded from values
///
/// * The errors of the [`ControlFlow::Break`] that `evaluate_status` returns to stop polling.
///
/// # Cancel safety
///
/// Dropping the future stops polling and drops any in-progress status read or evaluation. It does
/// not undo work already performed by the callbacks.
pub async fn wait_for_status(
    config: &QueryJobPollingConfig,
    mut read_status: impl AsyncFnMut() -> Result<Option<QueryJobStatus>, clp_rust_utils::Error>,
    job_not_found: impl FnOnce() -> ClientError,
    mut evaluate_status: impl AsyncFnMut(QueryJobStatus) -> ControlFlow<Result<(), ClientError>>,
) -> Result<QueryJobStatus, ClientError> {
    let mut backoff = Backoff::new(config);
    loop {
        let Some(status) = read_status().await? else {
            return Err(job_not_found());
        };
        if let ControlFlow::Break(result) = evaluate_status(status).await {
            // yscope-linter: allow(errors-doc-opaque): `result` is the `Result` that
            // `evaluate_status` breaks with, whose errors are documented
            return result.map(|()| status);
        }
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// The backoff between status reads. The initial delay is at least one millisecond, and each next
/// delay doubles the previous one up to the configured maximum or the initial delay, whichever is
/// greater.
struct Backoff {
    delay_ms: NonZeroU64,
    max_delay_ms: NonZeroU64,
}

impl Backoff {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// A backoff initialized from `config`.
    fn new(config: &QueryJobPollingConfig) -> Self {
        let delay_ms = NonZeroU64::new(config.initial_backoff_ms).unwrap_or(NonZeroU64::MIN);
        let max_delay_ms = NonZeroU64::new(config.max_backoff_ms)
            .unwrap_or(delay_ms)
            .max(delay_ms);
        Self {
            delay_ms,
            max_delay_ms,
        }
    }

    /// Advances the backoff for subsequent reads.
    ///
    /// # Returns
    ///
    /// The delay before the next status read.
    fn next_delay(&mut self) -> Duration {
        const BACKOFF_FACTOR: NonZeroU64 = NonZeroU64::new(2).expect("the factor is nonzero");

        let delay = Duration::from_millis(self.delay_ms.get());
        self.delay_ms = self
            .delay_ms
            .saturating_mul(BACKOFF_FACTOR)
            .min(self.max_delay_ms);
        delay
    }
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;
    use std::time::Duration;

    use clp_rust_utils::clp_config::package::config::QueryJobPollingConfig;

    use super::Backoff;
    use super::wait_for_status;
    use crate::error::ClientError;

    const POLL_CONFIG: QueryJobPollingConfig = QueryJobPollingConfig {
        initial_backoff_ms: 10,
        max_backoff_ms: 100,
    };
    const POLL_TIMEOUT: Duration = Duration::from_secs(1);

    #[test]
    fn backoff_doubles_and_clamps_its_delays() {
        for (config, expected_delays_ms) in [
            (
                QueryJobPollingConfig {
                    initial_backoff_ms: 100,
                    max_backoff_ms: 500,
                },
                [100, 200, 400, 500, 500],
            ),
            (
                QueryJobPollingConfig {
                    initial_backoff_ms: 0,
                    max_backoff_ms: 4,
                },
                [1, 2, 4, 4, 4],
            ),
            (
                QueryJobPollingConfig {
                    initial_backoff_ms: 100,
                    max_backoff_ms: 50,
                },
                [100; 5],
            ),
            (
                QueryJobPollingConfig {
                    initial_backoff_ms: 0,
                    max_backoff_ms: 0,
                },
                [1; 5],
            ),
            (
                QueryJobPollingConfig {
                    initial_backoff_ms: u64::MAX / 2 + 1,
                    max_backoff_ms: u64::MAX,
                },
                [u64::MAX / 2 + 1, u64::MAX, u64::MAX, u64::MAX, u64::MAX],
            ),
        ] {
            let mut backoff = Backoff::new(&config);
            for expected_delay_ms in expected_delays_ms {
                assert_eq!(
                    backoff.next_delay(),
                    Duration::from_millis(expected_delay_ms),
                    "config: {config:?}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn polling_reads_immediately_then_backs_off_until_the_policy_stops() {
        use clp_rust_utils::job_config::QueryJobStatus;
        use tokio::time::Instant;

        let statuses = [
            QueryJobStatus::Pending,
            QueryJobStatus::Running,
            QueryJobStatus::Succeeded,
        ];
        let mut unread_statuses = statuses.into_iter();
        let mut read_times = Vec::new();
        let mut observed_statuses = Vec::new();
        let start = Instant::now();

        let terminal_status = tokio::time::timeout(
            POLL_TIMEOUT,
            wait_for_status(
                &POLL_CONFIG,
                async || {
                    read_times.push(start.elapsed());
                    Ok(Some(
                        unread_statuses
                            .next()
                            .expect("no read should follow a terminal status"),
                    ))
                },
                || panic!("the scripted job should exist"),
                async |status| {
                    observed_statuses.push(status);
                    if status == QueryJobStatus::Succeeded {
                        ControlFlow::Break(Ok(()))
                    } else {
                        ControlFlow::Continue(())
                    }
                },
            ),
        )
        .await
        .expect("polling should finish before the test timeout")
        .expect("the terminal status should be returned");

        let initial_delay = Duration::from_millis(POLL_CONFIG.initial_backoff_ms);
        assert_eq!(terminal_status, QueryJobStatus::Succeeded);
        assert_eq!(observed_statuses, statuses);
        assert_eq!(
            read_times,
            [Duration::ZERO, initial_delay, 3 * initial_delay]
        );
        assert_eq!(start.elapsed(), 3 * initial_delay);
    }

    #[tokio::test(start_paused = true)]
    async fn polling_returns_the_supplied_error_for_a_missing_job() {
        const JOB_ID: u64 = 42;

        let mut read_result = Some(Ok(None));
        let result = tokio::time::timeout(
            POLL_TIMEOUT,
            wait_for_status(
                &POLL_CONFIG,
                async || {
                    read_result
                        .take()
                        .expect("a missing job should not be read again")
                },
                || ClientError::ExtractionJobNotFound(JOB_ID),
                async |_| panic!("the policy should not run without a status"),
            ),
        )
        .await
        .expect("polling should finish before the test timeout");

        assert!(
            matches!(result, Err(ClientError::ExtractionJobNotFound(JOB_ID))),
            "unexpected poll result: {result:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn polling_propagates_the_status_read_error() {
        let mut read_result = Some(Err(sqlx::Error::PoolTimedOut.into()));
        let result = tokio::time::timeout(
            POLL_TIMEOUT,
            wait_for_status(
                &POLL_CONFIG,
                async || {
                    read_result
                        .take()
                        .expect("a failed read should not be retried")
                },
                || panic!("a read error should not be mistaken for a missing job"),
                async |_| panic!("the policy should not run after a read error"),
            ),
        )
        .await
        .expect("polling should finish before the test timeout");

        assert!(
            matches!(result, Err(ClientError::Sql(sqlx::Error::PoolTimedOut))),
            "unexpected poll result: {result:?}"
        );
    }
}
