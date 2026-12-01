//! Spider execution and row-locked status transitions for jobs in the query jobs table.

use std::future::Future;
use std::time::Duration;

use clp_rust_utils::job_config::QUERY_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::job_config::QueryJobStatus;
use const_format::formatcp;
use spider_core::task::TaskGraph;
use spider_core::types::id::JobId as SpiderJobId;
use spider_core::types::id::ResourceGroupId;
use spider_core::types::io::TaskGraphInput;
use sqlx::MySql;
use sqlx::MySqlPool;
use sqlx::Transaction;

use crate::Error;
use crate::spider_job_submitter::JobOutcome;
use crate::spider_job_submitter::SpiderJobSubmitter;

/// Drives one job to completion and persists its state.
pub(super) struct JobLifecycle {
    db_pool: MySqlPool,
    poll_interval: Duration,
    job_id: QueryJobId,
}

impl JobLifecycle {
    /// Creates the lifecycle for the given job in the CLP database.
    ///
    /// # Returns
    ///
    /// A newly created [`JobLifecycle`].
    pub(super) const fn new(
        db_pool: MySqlPool,
        poll_interval: Duration,
        job_id: QueryJobId,
    ) -> Self {
        Self {
            db_pool,
            poll_interval,
            job_id,
        }
    }

    /// # Returns
    ///
    /// The CLP job ID.
    pub(super) const fn job_id(&self) -> QueryJobId {
        self.job_id
    }

    /// Plans and drives a dispatched job to completion.
    ///
    /// When the plan has no work, persists success without registering a Spider job. On failure,
    /// logs the error and attempts to persist a terminal status.
    ///
    /// # Type Parameters
    ///
    /// * `SubmitterType` - The type of the Spider job submitter.
    /// * `PlanFutureType` - The type of the future that produces the task graph and its inputs.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * The planning future resolves to an error.
    /// * Forwards [`Self::terminate`]'s return values on failure when there is no work to submit.
    /// * Forwards [`Self::submit`]'s return values on failure.
    /// * Forwards [`Self::to_completion`]'s return values on failure.
    pub(super) async fn run<
        SubmitterType: SpiderJobSubmitter,
        PlanFutureType: Future<Output = Result<Option<(TaskGraph, TaskGraphInput)>, Error>> + Send,
    >(
        &self,
        submitter: &SubmitterType,
        resource_group_id: ResourceGroupId,
        plan: PlanFutureType,
    ) -> Result<(), Error> {
        tracing::info!(job_id = % self.job_id, "Starting job.");

        let result = async {
            let Some((graph, input)) = plan.await? else {
                return self.terminate(JobOutcome::Succeeded).await;
            };
            let spider_job_id = self
                .submit(submitter, resource_group_id, &graph, &input)
                .await?;
            self.to_completion(submitter, spider_job_id).await
        }
        .await;
        if let Err(error) = &result {
            self.finalize_on_error(error).await;
        }
        result
    }

    /// Resumes a job that was already submitted to Spider.
    ///
    /// The Spider job ID must be the one recorded for this job. On failure, logs the error and
    /// attempts to persist a terminal status.
    ///
    /// # Type Parameters
    ///
    /// * `SubmitterType` - The type of the Spider job submitter.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * Forwards [`Self::to_completion`]'s return values on failure.
    pub(super) async fn recover<SubmitterType: SpiderJobSubmitter>(
        &self,
        submitter: &SubmitterType,
        spider_job_id: SpiderJobId,
    ) -> Result<(), Error> {
        tracing::info!(
            job_id = % self.job_id,
            spider_job_id = % spider_job_id,
            "Recovering job.",
        );

        let result = self.to_completion(submitter, spider_job_id).await;
        if let Err(error) = &result {
            self.finalize_on_error(error).await;
        }
        result
    }

    /// Registers a task graph with Spider and persists the job's running state.
    ///
    /// Persists the graph's regular task count, excluding separate termination tasks.
    ///
    /// If persisting the running state fails, makes a best-effort request to cancel the Spider job.
    ///
    /// # Type Parameters
    ///
    /// * `SubmitterType` - The type of the Spider job submitter.
    ///
    /// # Returns
    ///
    /// The submitted Spider job ID on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::TooManyTasks`] if the number of regular tasks in the graph exceeds [`i32::MAX`].
    /// * Forwards [`SpiderJobSubmitter::submit_job`]'s return values on failure.
    /// * Forwards [`Self::start`]'s return values on failure.
    async fn submit<SubmitterType: SpiderJobSubmitter>(
        &self,
        submitter: &SubmitterType,
        resource_group_id: ResourceGroupId,
        graph: &TaskGraph,
        input: &TaskGraphInput,
    ) -> Result<SpiderJobId, Error> {
        let num_tasks = graph.get_num_tasks();
        let num_tasks = i32::try_from(num_tasks).map_err(|_| Error::TooManyTasks(num_tasks))?;
        let spider_job_id = submitter
            .submit_job(resource_group_id, graph, input)
            .await?;
        tracing::info!(
            job_id = % self.job_id,
            spider_job_id = % spider_job_id,
            num_tasks,
            "Submitted job to Spider.",
        );

        if let Err(start_error) = self.start(spider_job_id, num_tasks).await {
            if let Err(error) = submitter.cancel_job(spider_job_id).await {
                tracing::warn!(
                    job_id = % self.job_id,
                    spider_job_id = % spider_job_id,
                    error = % error,
                    "Failed to cancel the Spider job after failing to start the job.",
                );
            }
            return Err(start_error);
        }
        Ok(spider_job_id)
    }

    /// Starts the Spider job if needed, waits for completion, and persists the outcome.
    ///
    /// # Type Parameters
    ///
    /// * `SubmitterType` - The type of the Spider job submitter.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * Forwards [`SpiderJobSubmitter::run_job_to_completion`]'s return values on failure.
    /// * Forwards [`Self::terminate`]'s return values on failure.
    async fn to_completion<SubmitterType: SpiderJobSubmitter>(
        &self,
        submitter: &SubmitterType,
        spider_job_id: SpiderJobId,
    ) -> Result<(), Error> {
        let outcome = submitter
            .run_job_to_completion(spider_job_id, self.poll_interval)
            .await?;

        tracing::info!(
            job_id = % self.job_id,
            spider_job_id = % spider_job_id,
            outcome = ? outcome,
            "Job reached a terminal Spider state.",
        );

        self.terminate(outcome).await
    }

    /// Logs a job execution error and attempts to persist the implied terminal status.
    ///
    /// Skips the status update if the error indicates a missing job row or an already-terminal job.
    /// A failed update is logged and otherwise ignored.
    async fn finalize_on_error(&self, error: &Error) {
        tracing::error!(
            job_id = % self.job_id,
            error = % error,
            "Job failed.",
        );

        let outcome = match error {
            Error::JobMetadataCorrupted(_) => return,
            Error::InvalidJobStatusTransition { from, .. } if from.is_terminal() => return,
            Error::JobCancelled => JobOutcome::Cancelled,
            error => JobOutcome::Failed {
                error_message: format!("Job failed: {error}"),
            },
        };

        let Err(terminate_error) = self.terminate(outcome).await else {
            return;
        };
        match terminate_error {
            Error::InvalidJobStatusTransition { from, .. } if from.is_terminal() => {
                tracing::warn!(
                    job_id = % self.job_id,
                    from = ? from,
                    "Job already reached a terminal status; skipping the status update.",
                );
            }
            terminate_error => {
                tracing::error!(
                    job_id = % self.job_id,
                    error = % terminate_error,
                    "Failed to update job status on a job failure.",
                );
            }
        }
    }

    /// Persists the job's terminal status and message in the CLP database.
    ///
    /// The current status is read under a row lock so a concurrent cancellation cannot change it
    /// before the update is committed.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * Forwards [`sqlx::Pool::begin`]'s return values on failure.
    /// * Forwards [`Self::lock_and_get_status`]'s return values on failure.
    /// * Forwards [`resolve_terminal_transition`]'s return values on failure.
    /// * Forwards [`sqlx::query::Query::execute`]'s return values on failure.
    /// * Forwards [`sqlx::Transaction::commit`]'s return values on failure.
    async fn terminate(&self, outcome: JobOutcome) -> Result<(), Error> {
        const UPDATE_QUERY: &str = formatcp!(
            "UPDATE `{QUERY_JOBS_TABLE_NAME}` SET `status` = ?, `status_msg` = ? WHERE `id` = ?"
        );

        let mut tx = self.db_pool.begin().await?;
        let current_status = self.lock_and_get_status(&mut tx).await?;
        let transition = resolve_terminal_transition(outcome, current_status)?;

        match &transition {
            TerminalTransition::CancelledAfterCompletion => {
                tracing::info!(
                    job_id = % self.job_id,
                    "{CANCELLED_AFTER_COMPLETION_MESSAGE}",
                );
            }
            TerminalTransition::UnexpectedCancellation => {
                tracing::error!(
                    job_id = % self.job_id,
                    "{CANCELLED_UNEXPECTED_MESSAGE}",
                );
            }
            TerminalTransition::Succeeded
            | TerminalTransition::Cancelled
            | TerminalTransition::Failed { .. } => {}
        }

        sqlx::query(UPDATE_QUERY)
            .bind(transition.status())
            .bind(transition.into_message())
            .bind(self.job_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        Ok(())
    }

    /// Records the Spider job ID, regular task count, and start time, and moves the job from
    /// [`QueryJobStatus::Pending`] to [`QueryJobStatus::Running`] under a row lock.
    ///
    /// Sets `dispatch_time` if the coordinator hasn't recorded it yet, so the dispatch marker is
    /// persisted before Spider starts the job.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::JobCancelled`] if the job is in [`QueryJobStatus::CancelRequested`].
    /// * [`Error::InvalidJobStatusTransition`] if the job's status is neither
    ///   [`QueryJobStatus::Pending`] nor [`QueryJobStatus::CancelRequested`].
    /// * Forwards [`sqlx::Pool::begin`]'s return values on failure.
    /// * Forwards [`Self::lock_and_get_status`]'s return values on failure.
    /// * Forwards [`sqlx::query::Query::execute`]'s return values on failure.
    /// * Forwards [`sqlx::Transaction::commit`]'s return values on failure.
    async fn start(&self, spider_job_id: SpiderJobId, num_tasks: i32) -> Result<(), Error> {
        const UPDATE_QUERY: &str = formatcp!(
            "UPDATE `{QUERY_JOBS_TABLE_NAME}` SET `spider_id` = ?, `status` = ?, `num_tasks` = ?, \
             `start_time` = CURRENT_TIMESTAMP(3), `dispatch_time` = COALESCE(`dispatch_time`, \
             CURRENT_TIMESTAMP()) WHERE `id` = ?"
        );

        let mut tx = self.db_pool.begin().await?;
        match self.lock_and_get_status(&mut tx).await? {
            QueryJobStatus::Pending => {}
            QueryJobStatus::CancelRequested => return Err(Error::JobCancelled),
            from => {
                return Err(Error::InvalidJobStatusTransition {
                    from,
                    to: QueryJobStatus::Running,
                });
            }
        }

        sqlx::query(UPDATE_QUERY)
            .bind(spider_job_id.get())
            .bind(QueryJobStatus::Running)
            .bind(num_tasks)
            .bind(self.job_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        Ok(())
    }

    /// Reads the job's current status, locking its row until `tx` ends.
    ///
    /// # Returns
    ///
    /// The job's current status on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`Error::JobMetadataCorrupted`] if the job's row no longer exists.
    /// * Forwards [`sqlx::query::QueryScalar::fetch_optional`]'s return values on failure.
    async fn lock_and_get_status(
        &self,
        tx: &mut Transaction<'_, MySql>,
    ) -> Result<QueryJobStatus, Error> {
        const SELECT_QUERY: &str =
            formatcp!("SELECT `status` FROM `{QUERY_JOBS_TABLE_NAME}` WHERE `id` = ? FOR UPDATE");

        sqlx::query_scalar::<_, QueryJobStatus>(SELECT_QUERY)
            .bind(self.job_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::JobMetadataCorrupted(self.job_id))
    }
}

const CANCELLED_AFTER_COMPLETION_MESSAGE: &str =
    "The query job completed, but it had already been requested to be cancelled.";
const CANCELLED_UNEXPECTED_MESSAGE: &str =
    "The query job was cancelled unexpectedly without a cancellation request.";

/// A valid transition to a terminal job status.
#[derive(Debug, Eq, PartialEq)]
enum TerminalTransition {
    Succeeded,
    Cancelled,
    CancelledAfterCompletion,
    UnexpectedCancellation,
    Failed { error_message: String },
}

impl TerminalTransition {
    /// # Returns
    ///
    /// The terminal status to persist.
    const fn status(&self) -> QueryJobStatus {
        match self {
            Self::Succeeded => QueryJobStatus::Succeeded,
            Self::Cancelled | Self::CancelledAfterCompletion => QueryJobStatus::Cancelled,
            Self::UnexpectedCancellation | Self::Failed { .. } => QueryJobStatus::Failed,
        }
    }

    /// # Returns
    ///
    /// The status message to persist, if any.
    fn into_message(self) -> Option<String> {
        const CANCELLED_MESSAGE: &str = "The query job was cancelled.";

        match self {
            Self::Succeeded => None,
            Self::Cancelled => Some(CANCELLED_MESSAGE.to_owned()),
            Self::CancelledAfterCompletion => Some(CANCELLED_AFTER_COMPLETION_MESSAGE.to_owned()),
            Self::UnexpectedCancellation => Some(CANCELLED_UNEXPECTED_MESSAGE.to_owned()),
            Self::Failed { error_message } => Some(error_message),
        }
    }
}

impl From<&JobOutcome> for QueryJobStatus {
    fn from(outcome: &JobOutcome) -> Self {
        match outcome {
            JobOutcome::Succeeded => Self::Succeeded,
            JobOutcome::Failed { .. } => Self::Failed,
            JobOutcome::Cancelled => Self::Cancelled,
        }
    }
}

/// Resolves the terminal transition for a job with the given outcome and current status.
///
/// For non-terminal jobs, failure takes precedence over cancellation, and a cancellation request
/// takes precedence over success. A reported cancellation for a job still marked
/// [`QueryJobStatus::Running`] resolves to [`QueryJobStatus::Failed`].
///
/// # Returns
///
/// The selected [`TerminalTransition`] on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * [`Error::InvalidJobStatusTransition`] if the current status doesn't permit the outcome.
fn resolve_terminal_transition(
    outcome: JobOutcome,
    current_status: QueryJobStatus,
) -> Result<TerminalTransition, Error> {
    match (outcome, current_status) {
        (JobOutcome::Succeeded, QueryJobStatus::Pending | QueryJobStatus::Running) => {
            Ok(TerminalTransition::Succeeded)
        }
        (JobOutcome::Cancelled, QueryJobStatus::CancelRequested | QueryJobStatus::Cancelling) => {
            Ok(TerminalTransition::Cancelled)
        }
        (JobOutcome::Succeeded, QueryJobStatus::CancelRequested | QueryJobStatus::Cancelling) => {
            Ok(TerminalTransition::CancelledAfterCompletion)
        }
        (JobOutcome::Cancelled, QueryJobStatus::Running) => {
            Ok(TerminalTransition::UnexpectedCancellation)
        }
        (JobOutcome::Failed { error_message }, from) if !from.is_terminal() => {
            Ok(TerminalTransition::Failed { error_message })
        }
        (outcome, from) => Err(Error::InvalidJobStatusTransition {
            from,
            to: QueryJobStatus::from(&outcome),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use async_trait::async_trait;
    use clp_rust_utils::job_config::QueryJobId;
    use clp_rust_utils::job_config::QueryJobStatus;
    use spider_client::error::ClientError;
    use spider_core::task::TaskGraph;
    use spider_core::types::id::JobId as SpiderJobId;
    use spider_core::types::id::ResourceGroupId;
    use spider_core::types::io::TaskGraphInput;
    use tracing::Event;
    use tracing::Level;
    use tracing::Metadata;
    use tracing::Subscriber;
    use tracing::span::Attributes;
    use tracing::span::Id;
    use tracing::span::Record;

    use super::JobLifecycle;
    use super::TerminalTransition;
    use crate::Error;
    use crate::spider_job_submitter::JobOutcome;
    use crate::spider_job_submitter::SpiderJobSubmitter;

    const JOB_ID: QueryJobId = 42;
    const RESOURCE_GROUP_ID: ResourceGroupId = ResourceGroupId::from(7);
    const TRANSPORT_ERROR_MESSAGE: &str = "connection lost during job registration";

    /// Counts lifecycle error events without collecting spans.
    struct LifecycleErrorCounter {
        error_count: Arc<AtomicUsize>,
    }

    impl Subscriber for LifecycleErrorCounter {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.is_event()
                && *metadata.level() == Level::ERROR
                && module_path!().strip_suffix("::tests") == Some(metadata.target())
        }

        fn new_span(&self, _span: &Attributes<'_>) -> Id {
            unreachable!("the error counter does not enable spans")
        }

        fn record(&self, _span: &Id, _values: &Record<'_>) {}

        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

        fn event(&self, event: &Event<'_>) {
            if self.enabled(event.metadata()) {
                self.error_count.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn enter(&self, _span: &Id) {}

        fn exit(&self, _span: &Id) {}
    }

    #[derive(Clone)]
    struct FailingRegistrationSubmitter;

    #[async_trait]
    impl SpiderJobSubmitter for FailingRegistrationSubmitter {
        async fn submit_job(
            &self,
            resource_group_id: ResourceGroupId,
            graph: &TaskGraph,
            _input: &TaskGraphInput,
        ) -> Result<SpiderJobId, Error> {
            assert_eq!(resource_group_id, RESOURCE_GROUP_ID);
            assert_eq!(graph.get_num_tasks(), 1);
            Err(ClientError::Transport(TRANSPORT_ERROR_MESSAGE.to_owned()).into())
        }

        async fn run_job_to_completion(
            &self,
            _spider_job_id: SpiderJobId,
            _poll_interval: Duration,
        ) -> Result<JobOutcome, Error> {
            panic!("registration failure must not start a Spider job");
        }

        async fn cancel_job(&self, _spider_job_id: SpiderJobId) -> Result<(), Error> {
            panic!("registration failure leaves no Spider job to cancel");
        }
    }

    /// Verifies that a failed Spider registration doesn't reach the SQL start transition.
    #[tokio::test]
    async fn run_returns_registration_failure_before_start() {
        use spider_core::task::TaskDescriptor;
        use spider_core::task::TdlContext;
        use spider_core::types::io::TaskGraphInputBuilder;

        let lifecycle = create_lifecycle();
        lifecycle.db_pool.close().await;
        let mut graph = TaskGraph::new(None, None).expect("create a task graph");
        graph
            .insert_task(TaskDescriptor {
                tdl_context: TdlContext {
                    package: "test".to_owned(),
                    task_func: "test_task".to_owned(),
                },
                execution_policy: None,
                inputs: vec![],
                outputs: vec![],
                input_sources: None,
            })
            .expect("insert one task");
        let input = TaskGraphInputBuilder::new().build();

        let error = lifecycle
            .run(
                &FailingRegistrationSubmitter,
                RESOURCE_GROUP_ID,
                ready(Ok(Some((graph, input)))),
            )
            .await
            .expect_err("Spider registration should fail");
        let Error::SpiderClient(ClientError::Transport(message)) = error else {
            panic!("expected Spider transport error, got {error:?}");
        };
        assert_eq!(message, TRANSPORT_ERROR_MESSAGE);
    }

    /// Verifies that a plan without work skips registration and goes straight to termination.
    #[tokio::test]
    async fn run_with_no_plan_skips_spider_registration() {
        let lifecycle = create_lifecycle();
        lifecycle.db_pool.close().await;

        let error = lifecycle
            .run(
                &FailingRegistrationSubmitter,
                RESOURCE_GROUP_ID,
                ready(Ok(None)),
            )
            .await
            .expect_err("terminating without registering a Spider job should use the closed pool");
        assert!(
            matches!(error, Error::Sqlx(sqlx::Error::PoolClosed)),
            "{error:?}"
        );
    }

    /// Verifies that a planning error is returned after attempting terminal persistence.
    #[tokio::test]
    async fn run_finalizes_planning_failure() {
        use tracing::instrument::WithSubscriber;

        let lifecycle = create_lifecycle();
        lifecycle.db_pool.close().await;
        let error_count = Arc::new(AtomicUsize::new(0));
        let error = lifecycle
            .run(
                &FailingRegistrationSubmitter,
                RESOURCE_GROUP_ID,
                ready(Err(Error::InvalidJobConfig(
                    "test planning error".to_owned(),
                ))),
            )
            .with_subscriber(LifecycleErrorCounter {
                error_count: error_count.clone(),
            })
            .await
            .expect_err("planning should fail");
        let Error::InvalidJobConfig(message) = error else {
            panic!("expected the planning error, got {error:?}");
        };
        assert_eq!(message, "test planning error");
        // The original planning error and the attempted update against the closed pool both log.
        assert_eq!(error_count.load(Ordering::Relaxed), 2);
    }

    /// Verifies that error finalization skips writes for missing or terminal jobs.
    #[tokio::test]
    async fn finalize_on_error_skips_database_for_missing_or_terminal_job() {
        use tracing::instrument::WithSubscriber;

        let lifecycle = create_lifecycle();
        lifecycle.db_pool.close().await;
        for (error, expected_error_count) in [
            (Error::JobMetadataCorrupted(JOB_ID), 1),
            (
                Error::InvalidJobStatusTransition {
                    from: QueryJobStatus::Succeeded,
                    to: QueryJobStatus::Failed,
                },
                1,
            ),
            (Error::JobCancelled, 2),
        ] {
            // A SQL update against the closed pool logs a second error.
            let error_count = Arc::new(AtomicUsize::new(0));
            lifecycle
                .finalize_on_error(&error)
                .with_subscriber(LifecycleErrorCounter {
                    error_count: error_count.clone(),
                })
                .await;
            assert_eq!(
                error_count.load(Ordering::Relaxed),
                expected_error_count,
                "{error:?}"
            );
        }
    }

    #[test]
    fn resolve_success_from_every_status() {
        let cancelled_after_completion = Ok(&TerminalTransition::CancelledAfterCompletion);
        let succeeded = Ok(&TerminalTransition::Succeeded);
        let rejected = Err(QueryJobStatus::Succeeded);

        for (status, expected) in [
            (QueryJobStatus::Pending, succeeded),
            (QueryJobStatus::Running, succeeded),
            (QueryJobStatus::Succeeded, rejected),
            (QueryJobStatus::Failed, rejected),
            (QueryJobStatus::CancelRequested, cancelled_after_completion),
            (QueryJobStatus::Cancelling, cancelled_after_completion),
            (QueryJobStatus::Cancelled, rejected),
            (QueryJobStatus::Killed, rejected),
        ] {
            assert_terminal_transition(JobOutcome::Succeeded, status, expected);
        }
    }

    #[test]
    fn resolve_failure_from_every_status() {
        const ERROR_MESSAGE: &str = "the test job failed";
        let failed = Ok(&TerminalTransition::Failed {
            error_message: ERROR_MESSAGE.to_owned(),
        });
        let rejected = Err(QueryJobStatus::Failed);

        for (status, expected) in [
            (QueryJobStatus::Pending, failed),
            (QueryJobStatus::Running, failed),
            (QueryJobStatus::Succeeded, rejected),
            (QueryJobStatus::Failed, rejected),
            (QueryJobStatus::CancelRequested, failed),
            (QueryJobStatus::Cancelling, failed),
            (QueryJobStatus::Cancelled, rejected),
            (QueryJobStatus::Killed, rejected),
        ] {
            assert_terminal_transition(
                JobOutcome::Failed {
                    error_message: ERROR_MESSAGE.to_owned(),
                },
                status,
                expected,
            );
        }
    }

    #[test]
    fn resolve_cancellation_from_every_status() {
        let cancelled = Ok(&TerminalTransition::Cancelled);
        let unexpected_cancellation = Ok(&TerminalTransition::UnexpectedCancellation);
        let rejected = Err(QueryJobStatus::Cancelled);

        for (status, expected) in [
            (QueryJobStatus::Pending, rejected),
            (QueryJobStatus::Running, unexpected_cancellation),
            (QueryJobStatus::Succeeded, rejected),
            (QueryJobStatus::Failed, rejected),
            (QueryJobStatus::CancelRequested, cancelled),
            (QueryJobStatus::Cancelling, cancelled),
            (QueryJobStatus::Cancelled, rejected),
            (QueryJobStatus::Killed, rejected),
        ] {
            assert_terminal_transition(JobOutcome::Cancelled, status, expected);
        }
    }

    #[test]
    fn terminal_transitions_map_to_status_and_message() {
        const ERROR_MESSAGE: &str = "the test job failed";

        for (transition, status, message) in [
            (
                TerminalTransition::Succeeded,
                QueryJobStatus::Succeeded,
                None,
            ),
            (
                TerminalTransition::Cancelled,
                QueryJobStatus::Cancelled,
                Some("The query job was cancelled."),
            ),
            (
                TerminalTransition::CancelledAfterCompletion,
                QueryJobStatus::Cancelled,
                Some("The query job completed, but it had already been requested to be cancelled."),
            ),
            (
                TerminalTransition::UnexpectedCancellation,
                QueryJobStatus::Failed,
                Some("The query job was cancelled unexpectedly without a cancellation request."),
            ),
            (
                TerminalTransition::Failed {
                    error_message: ERROR_MESSAGE.to_owned(),
                },
                QueryJobStatus::Failed,
                Some(ERROR_MESSAGE),
            ),
        ] {
            assert_eq!(transition.status(), status, "{transition:?}");
            assert_eq!(transition.into_message().as_deref(), message);
        }
    }

    /// Creates the fixture job's lifecycle without connecting to a database.
    ///
    /// # Returns
    ///
    /// A [`JobLifecycle`] backed by a lazy database pool.
    fn create_lifecycle() -> JobLifecycle {
        use sqlx::MySqlPool;

        JobLifecycle::new(
            MySqlPool::connect_lazy("mysql://localhost/clp-db")
                .expect("the fixture database URL is valid"),
            Duration::from_secs(1),
            JOB_ID,
        )
    }

    /// Asserts the terminal transition or the rejected transition's source and target.
    ///
    /// # Panics
    ///
    /// Panics if the resolved result doesn't match the expected transition or rejection.
    fn assert_terminal_transition(
        outcome: JobOutcome,
        current_status: QueryJobStatus,
        expected: Result<&TerminalTransition, QueryJobStatus>,
    ) {
        use super::resolve_terminal_transition;

        match (
            resolve_terminal_transition(outcome, current_status),
            expected,
        ) {
            (Ok(transition), Ok(expected)) => {
                assert_eq!(&transition, expected, "from {current_status:?}");
            }
            (Err(Error::InvalidJobStatusTransition { from, to }), Err(expected_to)) => {
                assert_eq!((from, to), (current_status, expected_to));
            }
            (actual, expected) => {
                panic!(
                    "unexpected transition from {current_status:?}: {actual:?}, expected \
                     {expected:?}"
                );
            }
        }
    }
}
