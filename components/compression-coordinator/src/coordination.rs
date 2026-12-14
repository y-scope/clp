//! The coordinator poll loop that discovers pending CLP compression jobs and dispatches them to
//! Spider.
//!
//! The coordinator is responsible for the compression jobs in the `compression_jobs` table that are
//! in one of the following states:
//!
//! | `status` | `spider_id` | `dispatch_time` | Description                                      |
//! |----------|-------------|-----------------|--------------------------------------------------|
//! | PENDING  | NULL        | NULL            | New jobs awaiting dispatch.                      |
//! | PENDING  | NULL        | NOT NULL        | Jobs dispatched but not yet submitted to Spider. |
//! | RUNNING  | NOT NULL    | NOT NULL        | Jobs submitted to Spider.                        |
//!
//! NOTE:
//!
//! * These are the only legal states for a job that hasn't terminated.
//! * A non-NULL `dispatch_time` indicates that the coordinator has picked up the job and granted it
//!   permission to run under the concurrency limit.

use std::sync::Arc;
use std::time::Duration;

use clp_db::ClpDbClient;
use clp_rust_utils::clp_config::package::config::ArchiveOutput;
use clp_rust_utils::clp_config::package::config::CompressionCoordinator as CoordinatorConfig;
use clp_rust_utils::clp_config::package::config::Spider as SpiderConfig;
use clp_rust_utils::job_config::COMPRESSION_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::ClpIoConfig;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::CompressionJobStatus;
use clp_rust_utils::serde::ZstdMsgpack;
use const_format::formatcp;
use spider_client::SpiderClient;
use spider_core::task::ExecutionPolicy;
use spider_core::task::TimeoutPolicy;
use spider_core::types::id::JobId as SpiderJobId;
use spider_core::types::id::ResourceGroupId;
use spider_core::types::resource_group::ExternalResourceGroupCredentials;
use tokio::select;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tonic::transport::Endpoint;

use crate::Error;
use crate::job_handle::CompressionJobHandle;
use crate::job_handle::CompressionJobHandleContext;
use crate::job_handle::SpiderOption;

/// Coordinator for fetching new compression jobs and submitting them to Spider.
pub struct Coordinator {
    resource_group_id: ResourceGroupId,
    spider_client: SpiderClient,
    context: Arc<CompressionJobHandleContext>,
    is_first_fetch: bool,
    job_polling_interval: Duration,
    cancellation_token: CancellationToken,
    job_handler_sem: Arc<Semaphore>,
}

impl Coordinator {
    /// Factory function.
    ///
    /// On construction, this recovers compression jobs that a previous coordinator instance had
    /// already submitted to Spider (those still [`CompressionJobStatus::Running`] with a Spider job
    /// ID) by spawning a detached handle to drive each one to completion.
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
    /// * [`spider_client::SpiderClientBuilder::connect`]'s errors.
    /// * [`ExternalResourceGroupCredentials::from_env`]'s errors.
    /// * [`SpiderClient::add_or_verify_resource_group`]'s errors.
    /// * [`Self::fetch_submitted_running_jobs`]'s errors.
    /// * [`Endpoint::from_shared`]'s errors, as [`Error::InvalidEndpoint`], if the Spider host and
    ///   port do not form a valid endpoint.
    pub async fn new(
        coordinator_config: &CoordinatorConfig,
        spider_config: &SpiderConfig,
        clp_db: ClpDbClient,
        archive_output: ArchiveOutput,
    ) -> Result<(Self, CancellationToken), Error> {
        let max_concurrent_jobs = coordinator_config.max_concurrent_jobs.get();
        if max_concurrent_jobs > Semaphore::MAX_PERMITS {
            return Err(Error::InvalidConfiguration(format!(
                "`max_concurrent_jobs` must not exceed {}, got {max_concurrent_jobs}",
                Semaphore::MAX_PERMITS,
            )));
        }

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

        let spider_option = SpiderOption {
            compression_task_max_retry: coordinator_config.compression_task_max_retry,
            commit_task_execution_policy: ExecutionPolicy {
                max_num_instances: 1,
                max_num_retry: coordinator_config.commit_task_max_retry,
                timeout_policy: TimeoutPolicy {
                    soft_timeout_ms: coordinator_config.commit_task_soft_timeout_secs.get() * 1000,
                    hard_timeout_ms: coordinator_config.commit_task_hard_timeout_secs.get() * 1000,
                },
            },
            initial_poll_backoff: Duration::from_millis(
                coordinator_config
                    .result_polling
                    .init_backoff_millisecs
                    .get(),
            ),
            max_poll_backoff: Duration::from_millis(
                coordinator_config
                    .result_polling
                    .max_backoff_millisecs
                    .get(),
            ),
        };

        let cancellation_token = CancellationToken::new();

        let coordinator = Self {
            resource_group_id,
            spider_client,
            context: Arc::new(CompressionJobHandleContext {
                clp_db,
                archive_output,
                spider_option,
            }),
            is_first_fetch: true,
            job_polling_interval: Duration::from_millis(
                coordinator_config.job_polling_interval_millisecs.get(),
            ),
            cancellation_token: cancellation_token.clone(),
            job_handler_sem: Arc::new(Semaphore::new(max_concurrent_jobs)),
        };

        // NOTE: The current implementation does not enforce concurrency limits for recovered jobs
        // since they were already submitted to Spider. See #2472.
        for (job_id, spider_job_id, clp_io_config) in
            coordinator.fetch_submitted_running_jobs().await?
        {
            tracing::info!(
                job_id = % job_id,
                spider_job_id = % spider_job_id,
                "Recovering a previously submitted job."
            );
            let Ok(job_handle) = coordinator.create_job_handle(job_id, clp_io_config).await else {
                continue;
            };
            tokio::spawn(async move {
                let _ = job_handle.recover(spider_job_id).await.inspect_err(|e| {
                    tracing::error!(
                        error = % e,
                        job_id = % job_id,
                        spider_job_id = % spider_job_id,
                        "The recovered compression job failed."
                    );
                });
            });
        }

        Ok((coordinator, cancellation_token))
    }

    /// Runs the coordinator's poll loop until cancelled.
    ///
    /// On each iteration, this method fetches the pending compression jobs, spawns a detached
    /// handle to drive each one, and then sleeps until the next poll or until the cancellation
    /// token is triggered. The jobs dispatched in the iteration are marked once the sleep elapses,
    /// so their update does not contend with concurrent job submissions during the poll interval.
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
        Ok(())
    }

    /// Marks the compression job identified by `job_id` as [`CompressionJobStatus::Failed`] and
    /// records its duration, if the job is still [`CompressionJobStatus::Pending`] or
    /// [`CompressionJobStatus::Running`].
    ///
    /// This is a best-effort update: a job in any other status is left unchanged, and a database
    /// error is logged and otherwise ignored.
    async fn mark_job_failed(&self, job_id: CompressionJobId, status_msg: &str) {
        const QUERY: &str = formatcp!(
            "UPDATE `{table}` SET `status` = ?, `status_msg` = ?, `update_time` = \
             CURRENT_TIMESTAMP(), `duration` = TIMESTAMPDIFF(MICROSECOND, `start_time`, \
             CURRENT_TIMESTAMP(3)) / 1000000 WHERE `id` = ? AND `status` IN (?, ?);",
            table = COMPRESSION_JOBS_TABLE_NAME,
        );
        tracing::info!(job_id = % job_id, "Failing the compression job.");
        let result = async {
            let mut connection = self.context.clp_db.acquire_sqlx_connection().await?;
            let result = sqlx::query(QUERY)
                .bind(CompressionJobStatus::Failed)
                .bind(status_msg)
                .bind(job_id)
                .bind(CompressionJobStatus::Pending)
                .bind(CompressionJobStatus::Running)
                .execute(&mut *connection)
                .await?;
            Ok::<_, Error>(result)
        }
        .await;
        match result {
            Ok(result) if result.rows_affected() == 0 => {
                tracing::warn!(
                    job_id = % job_id,
                    "Compression job is no longer pending or running; skipped marking it as \
                     failed."
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!(
                    error = % e,
                    job_id = % job_id,
                    "Failed to mark the compression job as failed."
                );
            }
        }
    }

    /// Fetches pending compression jobs and spawns a detached handle to drive each one as permitted
    /// by the job-handler semaphore.
    ///
    /// A job whose config cannot be deserialized is marked [`CompressionJobStatus::Failed`] and
    /// skipped; a job whose handle cannot be constructed is also marked
    /// [`CompressionJobStatus::Failed`] and skipped.
    ///
    /// # Returns
    ///
    /// The IDs of the fetched jobs that were dispatched in this poll.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::fetch_new_job_rows`]'s errors.
    /// * [`Semaphore::acquire_owned`]'s errors, as [`Error::Semaphore`], if `job_handler_sem` has
    ///   been closed.
    async fn schedule_new_jobs(&mut self) -> Result<Vec<CompressionJobId>, Error> {
        if self.job_handler_sem.available_permits() == 0 {
            return Ok(Vec::new());
        }

        let new_job_rows = self.fetch_new_job_rows().await.inspect_err(|e| {
            tracing::error!(error = % e, "Failed to fetch new jobs from database.");
        })?;

        let dispatched_job_ids: Vec<CompressionJobId> =
            new_job_rows.iter().map(|row| row.id).collect();
        for job_row in new_job_rows {
            let job_id = job_row.id;
            let clp_io_config: ClpIoConfig =
                match ZstdMsgpack::deserialize(&job_row.serialized_clp_io_config) {
                    Ok(clp_io_config) => clp_io_config,
                    Err(e) => {
                        tracing::error!(
                            error = % e,
                            job_id = % job_id,
                            "Failed to deserialize CLP I/O config. Skipping."
                        );
                        self.mark_job_failed(
                            job_id,
                            &format!("Failed to deserialize CLP I/O config: {e}"),
                        )
                        .await;
                        continue;
                    }
                };
            tracing::info!(job_id = % job_id, "Scheduling new job.");
            let Ok(job_handle) = self.create_job_handle(job_id, clp_io_config).await else {
                continue;
            };

            let permit = self
                .job_handler_sem
                .clone()
                .acquire_owned()
                .await
                .map_err(|e| {
                    Error::Semaphore(format!("failed to acquire a job handler permit: {e}"))
                })?;

            tokio::spawn(async move {
                let _permit = permit;
                let _ = job_handle.run().await.inspect_err(|e| {
                    tracing::error!(
                        error = % e,
                        job_id = % job_id,
                        "Failed to schedule compression job."
                    );
                });
            });
        }
        Ok(dispatched_job_ids)
    }

    /// Marks the compression jobs identified by `job_ids` with the current dispatch time.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::begin`]'s errors.
    /// * [`sqlx::query::Query::execute`]'s errors.
    /// * [`clp_db::ClpDbTransaction::commit`]'s errors.
    async fn mark_jobs_dispatched(&self, job_ids: &[CompressionJobId]) -> Result<(), Error> {
        if job_ids.is_empty() {
            return Ok(());
        }

        let mut tx = self.context.clp_db.begin().await?;
        for chunk in job_ids.chunks(1000) {
            let mut query_builder = sqlx::QueryBuilder::<sqlx::MySql>::new(formatcp!(
                "UPDATE `{table}` SET `dispatch_time` = COALESCE(`dispatch_time`, \
                 CURRENT_TIMESTAMP()) WHERE `id` IN (",
                table = COMPRESSION_JOBS_TABLE_NAME,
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

    /// Constructs a [`CompressionJobHandle`] for the given job.
    ///
    /// A construction failure is logged, and the job is marked [`CompressionJobStatus::Failed`].
    ///
    /// # Returns
    ///
    /// The constructed [`CompressionJobHandle`] on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`CompressionJobHandle::new`]'s errors.
    async fn create_job_handle(
        &self,
        job_id: CompressionJobId,
        clp_io_config: ClpIoConfig,
    ) -> Result<CompressionJobHandle<SpiderClient>, Error> {
        let result = CompressionJobHandle::new(
            self.context.clone(),
            job_id,
            self.spider_client.clone(),
            self.resource_group_id,
            clp_io_config,
        );

        if let Err(e) = &result {
            tracing::error!(
                error = % e,
                job_id = % job_id,
                "Failed to create compression job handle. Skipping."
            );
            self.mark_job_failed(
                job_id,
                &format!("Failed to create the compression job handle: {e}"),
            )
            .await;
        }

        result
    }

    /// Fetches pending compression jobs eligible for dispatch.
    ///
    /// The first fetch after startup returns every [`CompressionJobStatus::Pending`] job whose
    /// `dispatch_time` is set, so that jobs dispatched but not started by the previous coordinator
    /// instance can be re-dispatched. No explicit limit is imposed because:
    ///
    /// * This query runs only once, so limiting it could leave previously dispatched jobs
    ///   unfetched.
    /// * The recovery set is bounded by the previous coordinator's concurrency limit.
    ///
    /// Every subsequent fetch returns only [`CompressionJobStatus::Pending`] jobs whose dispatch
    /// time is not set. The available permit count determines how many rows are fetched, ensuring
    /// that the coordinator does not fetch more jobs than it can dispatch during the current
    /// polling iteration.
    ///
    /// # Returns
    ///
    /// A vector of rows projected from the compression job table on success, each row represents a
    /// pending compression job.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::acquire_sqlx_connection`]'s errors.
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    async fn fetch_new_job_rows(&mut self) -> Result<Vec<PendingJobRowProjection>, Error> {
        const FIRST_FETCH_QUERY: &str = formatcp!(
            "SELECT `id`, `clp_config` FROM `{table}` WHERE `status` = ? AND `dispatch_time` IS \
             NOT NULL ORDER BY `id` ASC;",
            table = COMPRESSION_JOBS_TABLE_NAME,
        );
        const SUBSEQUENT_FETCH_QUERY: &str = formatcp!(
            "SELECT `id`, `clp_config` FROM `{table}` WHERE `status` = ? AND `dispatch_time` IS \
             NULL ORDER BY `id` ASC LIMIT ?;",
            table = COMPRESSION_JOBS_TABLE_NAME,
        );

        let query = if self.is_first_fetch {
            self.is_first_fetch = false;
            sqlx::query_as::<_, PendingJobRowProjection>(FIRST_FETCH_QUERY)
                .bind(CompressionJobStatus::Pending)
        } else {
            sqlx::query_as::<_, PendingJobRowProjection>(SUBSEQUENT_FETCH_QUERY)
                .bind(CompressionJobStatus::Pending)
                .bind(
                    i64::try_from(self.job_handler_sem.available_permits())
                        .expect("limit is bounded by Semaphore::MAX_PERMITS, which fits in i64"),
                )
        };

        let mut connection = self.context.clp_db.acquire_sqlx_connection().await?;
        let rows = query.fetch_all(&mut *connection).await?;

        Ok(rows)
    }

    /// Fetches jobs that are still in [`CompressionJobStatus::Running`] and were previously
    /// submitted by the compression coordinator.
    ///
    /// A running job whose config cannot be deserialized is marked [`CompressionJobStatus::Failed`]
    /// and skipped.
    ///
    /// # Returns
    ///
    /// A vector of tuples on success, each tuple containing:
    ///
    /// * The compression job ID.
    /// * The Spider job ID.
    /// * The IO config of the compression job.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::acquire_sqlx_connection`]'s errors.
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    async fn fetch_submitted_running_jobs(
        &self,
    ) -> Result<Vec<(CompressionJobId, SpiderJobId, ClpIoConfig)>, Error> {
        const QUERY: &str = formatcp!(
            "SELECT `id`, `spider_id`, `clp_config` FROM `{table}` WHERE `status` = ? AND \
             `spider_id` IS NOT NULL;",
            table = COMPRESSION_JOBS_TABLE_NAME,
        );

        let mut connection = self.context.clp_db.acquire_sqlx_connection().await?;
        let rows = sqlx::query_as::<_, RunningJobRowProjection>(QUERY)
            .bind(CompressionJobStatus::Running)
            .fetch_all(&mut *connection)
            .await?;
        drop(connection);

        let mut recovery_context = Vec::new();
        for row in rows {
            let clp_io_config: ClpIoConfig =
                match ZstdMsgpack::deserialize(&row.serialized_clp_io_config) {
                    Ok(clp_io_config) => clp_io_config,
                    Err(e) => {
                        tracing::error!(
                            error = % e,
                            job_id = % row.id,
                            "Failed to deserialize CLP I/O config of a running job. The database \
                             might be corrupted. Skipping."
                        );
                        self.mark_job_failed(
                            row.id,
                            &format!("Failed to deserialize CLP I/O config: {e}"),
                        )
                        .await;
                        continue;
                    }
                };
            recovery_context.push((row.id, row.spider_job_id, clp_io_config));
        }

        Ok(recovery_context)
    }
}

/// A projection of the columns read from a [`CompressionJobStatus::Pending`] compression job row.
#[derive(Debug, sqlx::FromRow)]
struct PendingJobRowProjection {
    id: CompressionJobId,
    #[sqlx(rename = "clp_config")]
    serialized_clp_io_config: Vec<u8>,
}

/// A projection of the columns read from a [`CompressionJobStatus::Running`] compression job row.
#[derive(Debug, sqlx::FromRow)]
struct RunningJobRowProjection {
    id: CompressionJobId,
    #[sqlx(rename = "spider_id")]
    spider_job_id: SpiderJobId,
    #[sqlx(rename = "clp_config")]
    serialized_clp_io_config: Vec<u8>,
}
