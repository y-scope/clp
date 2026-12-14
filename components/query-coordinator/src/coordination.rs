//! The coordinator poll loop that discovers pending CLP query jobs and dispatches them to Spider.
//!
//! The coordinator is responsible for the query jobs in the `query_jobs` table that are in one of
//! the following states:
//!
//! | `status`             | `spider_id` | `dispatch_time` | Description                     |
//! |----------------------|-------------|-----------------|---------------------------------|
//! | `PENDING`            | NULL        | NULL            | New jobs awaiting dispatch.     |
//! | `PENDING`            | NULL        | NOT NULL        | Dispatched or deferred.         |
//! | `RUNNING`            | NOT NULL    | NOT NULL        | Submitted to Spider.            |
//! | `CANCEL_REQUESTED`   | ANY         | ANY             | Requested to cancel.            |
//! | `CANCELLING`         | NOT NULL    | NOT NULL        | Cancellation relayed to Spider. |
//!
//! NOTE:
//!
//! * These are the only legal states for a job that hasn't terminated.
//! * A non-NULL `dispatch_time` means the coordinator admitted the job or deferred it until restart
//!   because it couldn't persist a failure for an unreadable config.
//! * `CANCEL_REQUESTED` is non-terminal and is reachable from both `PENDING` and `RUNNING`.
//! * `CANCELLING` is non-terminal and is reachable only from `CANCEL_REQUESTED`.

use std::future::Future;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use clp_db::ClpDbClient;
use clp_rust_utils::clp_config::package::config::ArchiveOutput as ArchiveOutputConfig;
use clp_rust_utils::clp_config::package::config::QueryCoordinator as CoordinatorConfig;
use clp_rust_utils::clp_config::package::config::ResultsCache;
use clp_rust_utils::clp_config::package::config::Spider as SpiderConfig;
use clp_rust_utils::job_config::JobConfig;
use clp_rust_utils::job_config::QUERY_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::job_config::QueryJobStatus;
use const_format::formatcp;
use spider_client::SpiderClient;
use spider_core::types::id::JobId as SpiderJobId;
use spider_core::types::id::ResourceGroupId;
use spider_core::types::resource_group::ExternalResourceGroupCredentials;
use tokio::select;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tonic::transport::Endpoint;

use crate::Error;
use crate::cancellation_monitor::CancellationMonitor;
use crate::job_handle::ArchiveSelectionOptions;
use crate::job_handle::JobHandle;
use crate::job_handle::JobHandleContext;
use crate::job_handle::SpiderOption;
use crate::job_handle::extract;
use crate::job_handle::query;

/// Coordinator for fetching new query jobs and submitting them to Spider.
pub struct Coordinator {
    resource_group_id: ResourceGroupId,
    spider_client: SpiderClient,
    job_handle_context: Arc<JobHandleContext>,
    is_first_fetch: bool,
    job_polling_interval: Duration,
    cancellation_token: CancellationToken,
    cancellation_monitor_handle: JoinHandle<()>,
    job_handler_sem: Arc<Semaphore>,
}

impl Coordinator {
    /// Factory function.
    ///
    /// On construction, this recovers query jobs that a previous coordinator instance had already
    /// submitted to Spider (those still non-terminal with a Spider job ID) by spawning a detached
    /// handle to drive each one to completion.
    ///
    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The constructed [`Coordinator`].
    /// * The [`CancellationToken`] the caller uses to request shutdown.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::InvalidConfiguration`] if `max_concurrent_jobs` exceeds
    ///   [`Semaphore::MAX_PERMITS`].
    ///
    /// ## Forwarded from calls
    ///
    /// * [`mongodb::Client::with_uri_str`]'s errors.
    /// * [`spider_client::SpiderClientBuilder::connect`]'s errors.
    /// * [`ExternalResourceGroupCredentials::from_env`]'s errors.
    /// * [`SpiderClient::add_or_verify_resource_group`]'s errors.
    /// * [`CancellationMonitor::sweep_unsubmitted_jobs`]'s errors.
    /// * [`Self::recover_submitted_jobs`]'s errors.
    /// * [`Endpoint::from_shared`]'s errors, as [`Error::InvalidEndpoint`], if the Spider host and
    ///   port do not form a valid endpoint.
    pub async fn new(
        coordinator_config: &CoordinatorConfig,
        spider_config: &SpiderConfig,
        archive_output_config: &ArchiveOutputConfig,
        results_cache_config: &ResultsCache,
        clp_db: ClpDbClient,
    ) -> Result<(Self, CancellationToken), Error> {
        let max_concurrent_jobs = coordinator_config.max_concurrent_jobs.get();
        if max_concurrent_jobs > Semaphore::MAX_PERMITS {
            return Err(Error::InvalidConfiguration(format!(
                "`max_concurrent_jobs` must not exceed {}, got {max_concurrent_jobs}",
                Semaphore::MAX_PERMITS,
            )));
        }

        let mongodb_client =
            mongodb::Client::with_uri_str(results_cache_config.uri().as_str()).await?;
        let spider_host = spider_config.host.as_str();
        let spider_port = spider_config.port;
        let endpoint_str = format!("http://{spider_host}:{spider_port}");
        let endpoint = Endpoint::from_shared(endpoint_str)
            .inspect_err(|e| {
                tracing::error!(error = % e, "Failed to create Spider endpoint.");
            })
            .map_err(|e| Error::InvalidEndpoint(e.to_string()))?;
        let spider_client = SpiderClient::builder(endpoint)
            .connect()
            .await
            .inspect_err(|e| {
                tracing::error!(error = % e, "Failed to connect to Spider.");
            })?;
        let resource_group_id = spider_client
            .add_or_verify_resource_group(ExternalResourceGroupCredentials::from_env()?)
            .await
            .inspect_err(|e| {
                tracing::error!(error = % e, "Failed to add or verify resource group.");
            })?;

        let job_handle_context = Arc::new(JobHandleContext {
            clp_db: clp_db.clone(),
            results_cache: mongodb_client.database(&results_cache_config.db_name),
            archive_selection_options: ArchiveSelectionOptions {
                archive_retention_period_millisecs: archive_output_config
                    .retention_period
                    .map(|period| period.saturating_mul(MILLISECS_PER_MINUTE)),
                max_datasets_per_query: coordinator_config.max_datasets_per_query,
            },
            top_n_initial_batch_size: coordinator_config.top_n_initial_batch_size,
            spider_option: SpiderOption {
                poll_interval: Duration::from_millis(
                    coordinator_config.result_polling_interval_millisecs.get(),
                ),
                query_task_max_retry: coordinator_config.query_task_max_retry,
            },
        });

        let cancellation_token = CancellationToken::new();
        let job_polling_interval =
            Duration::from_millis(coordinator_config.job_polling_interval_millisecs.get());

        let cancellation_monitor =
            CancellationMonitor::new(clp_db, spider_client.clone(), job_polling_interval);
        cancellation_monitor.sweep_unsubmitted_jobs().await?;
        let cancellation_monitor_handle =
            tokio::spawn(cancellation_monitor.run(cancellation_token.clone()));

        let coordinator = Self {
            resource_group_id,
            spider_client,
            job_handle_context,
            is_first_fetch: true,
            job_polling_interval,
            cancellation_token: cancellation_token.clone(),
            cancellation_monitor_handle,
            job_handler_sem: Arc::new(Semaphore::new(max_concurrent_jobs)),
        };

        coordinator
            .recover_submitted_jobs()
            .await
            .inspect_err(|_| cancellation_token.cancel())?;

        Ok((coordinator, cancellation_token))
    }

    /// Runs the coordinator's poll loop until cancelled.
    ///
    /// On each iteration, this method fetches pending query jobs, spawns detached handles for the
    /// jobs it schedules, and sleeps until the next poll or until the cancellation token is
    /// triggered. Fetched jobs are marked once the sleep elapses so their update does not contend
    /// with concurrent job submissions during the poll interval.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::mark_jobs_dispatched`]'s errors.
    ///
    /// ## Forwarded from values
    ///
    /// * [`Self::schedule_new_jobs`]'s errors, received as the result of the scheduling `select!`
    ///   arm.
    pub async fn run(mut self) -> Result<(), Error> {
        const CANCELLATION_MONITOR_JOIN_TIMEOUT: Duration = Duration::from_secs(10);

        let cancellation_token = self.cancellation_token.clone();

        loop {
            let now = Instant::now();

            let dispatched_job_ids;
            // yscope-linter: allow(errors-doc-opaque): the scheduling arm's `result` is the result
            // of `Self::schedule_new_jobs`, whose errors are documented
            select! {
                () = cancellation_token.cancelled() => {
                    break;
                }
                result = self.schedule_new_jobs() => {
                    dispatched_job_ids = result.inspect_err(|e| {
                        tracing::error!(error = % e, "Failed to schedule new jobs.");
                    })?;
                }
            }

            let elapsed = now.elapsed();
            let sleep_duration = self.job_polling_interval.saturating_sub(elapsed);
            if sleep_duration.is_zero() {
                tokio::task::yield_now().await;
            } else if tokio::time::timeout(sleep_duration, cancellation_token.cancelled())
                .await
                .is_ok()
            {
                break;
            }

            self.mark_jobs_dispatched(&dispatched_job_ids).await?;
        }

        tracing::info!("Coordinator shutting down.");
        match tokio::time::timeout(
            CANCELLATION_MONITOR_JOIN_TIMEOUT,
            self.cancellation_monitor_handle,
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::error!(error = % e, "Failed to join the cancellation monitor.");
            }
            Err(_) => {
                tracing::error!("Timed out joining the cancellation monitor.");
            }
        }
        Ok(())
    }

    /// Spawns a detached handle to drive each query job that a previous coordinator instance had
    /// already submitted to Spider.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::fetch_submitted_jobs`]'s errors.
    async fn recover_submitted_jobs(&self) -> Result<(), Error> {
        // NOTE: The current implementation does not enforce concurrency limits for recovered jobs
        // since they were already submitted to Spider. See #2472.
        for SubmittedJob {
            id: job_id,
            spider_job_id,
            status,
        } in self.fetch_submitted_jobs().await?
        {
            tracing::info!(
                job_id = % job_id,
                spider_job_id = % spider_job_id,
                status = ? status,
                "Recovering a previously submitted job."
            );
            let job_handle = self.create_job_handle(job_id);
            tokio::spawn(async move {
                // `JobHandle::recover` already logs and attempts to persist failures.
                let _ = job_handle.recover(spider_job_id).await;
            });
        }

        Ok(())
    }

    /// Marks a job with an unreadable config as [`QueryJobStatus::Failed`] and records its
    /// duration, if the job is still [`QueryJobStatus::Pending`] and has no Spider job ID.
    ///
    /// This is a best-effort update: a job in any other state is left unchanged, and a database
    /// error is logged and otherwise ignored.
    async fn mark_undecodable_job_failed(&self, job_id: QueryJobId) {
        const QUERY: &str = formatcp!(
            "UPDATE `{table}` SET `status` = ?, `status_msg` = ?, `duration` = \
             TIMESTAMPDIFF(MICROSECOND, `start_time`, CURRENT_TIMESTAMP(3)) / 1000000 WHERE `id` \
             = ? AND `status` = ? AND `spider_id` IS NULL;",
            table = QUERY_JOBS_TABLE_NAME,
        );
        tracing::info!(job_id = % job_id, "Failing the query job.");
        let result = async {
            let mut connection = self
                .job_handle_context
                .clp_db
                .acquire_sqlx_connection()
                .await?;
            let result = sqlx::query(QUERY)
                .bind(QueryJobStatus::Failed)
                .bind("Failed to deserialize query job config")
                .bind(job_id)
                .bind(QueryJobStatus::Pending)
                .execute(&mut *connection)
                .await?;
            Ok::<_, Error>(result)
        }
        .await;
        match result {
            Ok(result) if result.rows_affected() == 0 => {
                tracing::info!(
                    job_id = % job_id,
                    "Query job is no longer pending or already has a Spider job ID; skipped \
                     marking it as failed."
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!(
                    error = % e,
                    job_id = % job_id,
                    "Failed to mark the query job as failed."
                );
            }
        }
    }

    /// Fetches pending query jobs and spawns a detached handle to drive each one as permitted by
    /// the job-handler semaphore.
    ///
    /// A job whose config cannot be deserialized is skipped and marked [`QueryJobStatus::Failed`]
    /// if it is still pending and has no Spider ID.
    ///
    /// # Returns
    ///
    /// The IDs of all the query jobs fetched in this poll, including those that were skipped, so
    /// that a skipped job isn't re-fetched on every subsequent poll.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::fetch_new_job_rows`]'s errors.
    /// * [`Semaphore::acquire_owned`]'s errors, as [`Error::Semaphore`], if `job_handler_sem` has
    ///   been closed.
    async fn schedule_new_jobs(&mut self) -> Result<Vec<QueryJobId>, Error> {
        if self.job_handler_sem.available_permits() == 0 {
            return Ok(Vec::new());
        }

        let new_job_rows = self.fetch_new_job_rows().await.inspect_err(|e| {
            tracing::error!(error = % e, "Failed to fetch new jobs from database.");
        })?;

        let dispatched_job_ids: Vec<QueryJobId> = new_job_rows.iter().map(|row| row.id).collect();
        for job_row in new_job_rows {
            let job_id = job_row.id;
            let job_config: JobConfig = match rmp_serde::from_slice(&job_row.serialized_job_config)
            {
                Ok(job_config) => job_config,
                Err(e) => {
                    tracing::error!(
                        error = % e,
                        job_id = % job_id,
                        "Failed to deserialize query job config. Skipping."
                    );
                    self.mark_undecodable_job_failed(job_id).await;
                    continue;
                }
            };
            tracing::info!(job_id = % job_id, "Scheduling new job.");
            let permit = self
                .job_handler_sem
                .clone()
                .acquire_owned()
                .await
                .map_err(|e| {
                    Error::Semaphore(format!("failed to acquire a job handler permit: {e}"))
                })?;

            let job_handle = self.create_job_handle(job_id);
            let context = self.job_handle_context.clone();
            let plan = async move {
                match job_config {
                    JobConfig::Query(config) => {
                        query::plan(
                            context,
                            job_id,
                            config,
                            job_row.job_creation_timestamp_millisecs,
                        )
                        .await
                    }
                    JobConfig::Extract(config) => {
                        extract::plan(job_id, config, context.spider_option.query_task_max_retry)
                            .map(Some)
                    }
                }
            };
            Self::spawn_job(permit, job_handle.run(plan));
        }
        Ok(dispatched_job_ids)
    }

    /// Creates a handle with the coordinator's Spider execution settings.
    ///
    /// # Returns
    ///
    /// A [`JobHandle`] for the given job.
    fn create_job_handle(&self, job_id: QueryJobId) -> JobHandle<SpiderClient> {
        JobHandle::new(
            self.job_handle_context.clp_db.clone(),
            self.job_handle_context.spider_option.poll_interval,
            job_id,
            self.spider_client.clone(),
            self.resource_group_id,
        )
    }

    /// Spawns a job and holds its admission permit until it finishes.
    ///
    /// # Type Parameters
    ///
    /// * `JobFutureType` - The type of the future that drives the job to completion.
    fn spawn_job<JobFutureType: Future<Output = Result<(), Error>> + Send + 'static>(
        permit: OwnedSemaphorePermit,
        job: JobFutureType,
    ) {
        tokio::spawn(async move {
            let _permit = permit;
            // `JobHandle::run` already logs and attempts to persist failures.
            let _ = job.await;
        });
    }

    /// Marks the query jobs identified by `job_ids` with the current dispatch time.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::begin`]'s errors.
    /// * [`sqlx::query::Query::execute`]'s errors.
    /// * [`clp_db::ClpDbTransaction::commit`]'s errors.
    async fn mark_jobs_dispatched(&self, job_ids: &[QueryJobId]) -> Result<(), Error> {
        if job_ids.is_empty() {
            return Ok(());
        }

        let mut tx = self.job_handle_context.clp_db.begin().await?;
        for chunk in job_ids.chunks(1000) {
            let mut query_builder = sqlx::QueryBuilder::<sqlx::MySql>::new(formatcp!(
                "UPDATE `{table}` SET `dispatch_time` = COALESCE(`dispatch_time`, \
                 CURRENT_TIMESTAMP()) WHERE `id` IN (",
                table = QUERY_JOBS_TABLE_NAME,
            ));
            let mut separated_ids = query_builder.separated(", ");
            for job_id in chunk {
                separated_ids.push_bind(job_id);
            }
            query_builder.push(");");
            query_builder
                .build()
                .execute(&mut **tx.sqlx_transaction())
                .await?;
        }
        tx.commit().await?;

        Ok(())
    }

    /// Fetches pending query jobs eligible for dispatch.
    ///
    /// The first fetch after startup returns every [`QueryJobStatus::Pending`] job whose
    /// `dispatch_time` is set. This retries jobs that were scheduled but not started or deferred
    /// because their failure update errored. This query runs only once, so limiting it could leave
    /// pending jobs with a dispatch time unfetched.
    ///
    /// Every subsequent fetch returns only [`QueryJobStatus::Pending`] jobs whose dispatch time is
    /// not set. The available permit count determines how many rows are fetched, ensuring that the
    /// coordinator does not fetch more jobs than it can dispatch during the current polling
    /// iteration.
    ///
    /// # Returns
    ///
    /// A vector of rows projected from the query job table on success, each row represents a
    /// pending query job.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::acquire_sqlx_connection`]'s errors.
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    async fn fetch_new_job_rows(&mut self) -> Result<Vec<PendingJobRowProjection>, Error> {
        const FIRST_FETCH_QUERY: &str = formatcp!(
            "SELECT `id`, `job_config`, CAST(UNIX_TIMESTAMP(`creation_time`) * 1000 AS SIGNED) AS \
             `job_creation_timestamp_millisecs` FROM `{table}` WHERE `status` = ? AND \
             `dispatch_time` IS NOT NULL ORDER BY `id` ASC;",
            table = QUERY_JOBS_TABLE_NAME,
        );
        const SUBSEQUENT_FETCH_QUERY: &str = formatcp!(
            "SELECT `id`, `job_config`, CAST(UNIX_TIMESTAMP(`creation_time`) * 1000 AS SIGNED) AS \
             `job_creation_timestamp_millisecs` FROM `{table}` WHERE `status` = ? AND \
             `dispatch_time` IS NULL ORDER BY `id` ASC LIMIT ?;",
            table = QUERY_JOBS_TABLE_NAME,
        );

        let query = if self.is_first_fetch {
            self.is_first_fetch = false;
            sqlx::query_as::<_, PendingJobRowProjection>(FIRST_FETCH_QUERY)
                .bind(QueryJobStatus::Pending)
        } else {
            sqlx::query_as::<_, PendingJobRowProjection>(SUBSEQUENT_FETCH_QUERY)
                .bind(QueryJobStatus::Pending)
                .bind(
                    i64::try_from(self.job_handler_sem.available_permits())
                        .expect("limit is bounded by Semaphore::MAX_PERMITS, which fits in i64"),
                )
        };

        let mut connection = self
            .job_handle_context
            .clp_db
            .acquire_sqlx_connection()
            .await?;
        let rows = query.fetch_all(&mut *connection).await?;

        Ok(rows)
    }

    /// Fetches jobs that were previously submitted to Spider by the query coordinator and are still
    /// in [`QueryJobStatus::Running`], [`QueryJobStatus::CancelRequested`], or
    /// [`QueryJobStatus::Cancelling`].
    ///
    /// # Returns
    ///
    /// The submitted query jobs to recover on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::acquire_sqlx_connection`]'s errors.
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    async fn fetch_submitted_jobs(&self) -> Result<Vec<SubmittedJob>, Error> {
        const QUERY: &str = formatcp!(
            "SELECT `id`, `spider_id`, `status` FROM `{table}` WHERE `status` IN (?, ?, ?) AND \
             `spider_id` IS NOT NULL;",
            table = QUERY_JOBS_TABLE_NAME,
        );

        let mut connection = self
            .job_handle_context
            .clp_db
            .acquire_sqlx_connection()
            .await?;
        let jobs = sqlx::query_as::<_, SubmittedJob>(QUERY)
            .bind(QueryJobStatus::Running)
            .bind(QueryJobStatus::CancelRequested)
            .bind(QueryJobStatus::Cancelling)
            .fetch_all(&mut *connection)
            .await?;

        Ok(jobs)
    }
}

const MILLISECS_PER_MINUTE: NonZeroU64 =
    NonZeroU64::new(60_000).expect("constant should not be zero");

/// A query job that was submitted to Spider by a previous coordinator instance.
#[derive(sqlx::FromRow)]
struct SubmittedJob {
    id: QueryJobId,
    #[sqlx(rename = "spider_id")]
    spider_job_id: SpiderJobId,
    status: QueryJobStatus,
}

/// A projection of the columns read from a [`QueryJobStatus::Pending`] query job row.
#[derive(Debug, sqlx::FromRow)]
struct PendingJobRowProjection {
    id: QueryJobId,
    #[sqlx(rename = "job_config")]
    serialized_job_config: Vec<u8>,
    job_creation_timestamp_millisecs: i64,
}
