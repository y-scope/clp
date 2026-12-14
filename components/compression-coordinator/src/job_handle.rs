//! Handle for driving a single compression job to completion.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use clp_rust_utils::clp_config::package::config::Database;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::COMPRESSION_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::ClpIoConfig;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::CompressionJobStatus;
use clp_rust_utils::job_config::FsInputConfig;
use clp_rust_utils::job_config::InputConfig;
use clp_rust_utils::job_config::S3ObjectMetadataInputConfig;
use clp_rust_utils::logs_input::default_mount_point;
use clp_rust_utils::s3::ObjectMetadata;
use clp_rust_utils::s3::S3ObjectMetadataId;
use clp_rust_utils::task_io::compression::ClpSCompressionOption;
use clp_rust_utils::task_io::compression::FsInputSource;
use clp_rust_utils::task_io::compression::S3InputSource;
use const_format::formatcp;
use non_empty_string::NonEmptyString;
use spider_core::task::ExecutionPolicy;
use spider_core::task::TimeoutPolicy;
use spider_core::types::id::JobId as SpiderJobId;
use spider_core::types::id::ResourceGroupId;
use sqlx::MySqlPool;

use crate::Error;
use crate::compression_job_submitter::CompressionJobOutcome;
use crate::compression_job_submitter::CompressionJobSubmitter;
use crate::compression_job_submitter::CompressionManifest;
use crate::input::discover_fs_entries;
use crate::partition::CompressionInputBuilder;
use crate::partition::FsSource;

/// Options for a compression job running in Spider.
pub struct SpiderOption {
    pub compression_task_max_retry: u32,
    pub commit_task_execution_policy: ExecutionPolicy,
    pub initial_poll_backoff: Duration,
    pub max_poll_backoff: Duration,
}

/// Resources and execution options shared by compression job handles.
pub struct CompressionJobHandleContext {
    pub db_pool: MySqlPool,
    pub db_config: Database,
    pub spider_option: SpiderOption,
}

/// Handles the asynchronous submission of a compression job and the retrieval of its result.
///
/// # Type Parameters
///
/// * `SubmitterType` - The type of the job submitter for Spider job submission.
pub struct CompressionJobHandle<SubmitterType: CompressionJobSubmitter> {
    context: Arc<CompressionJobHandleContext>,
    compression_job_id: CompressionJobId,
    job_submitter: SubmitterType,
    resource_group_id: ResourceGroupId,

    input_config: InputConfig,
    clp_s_compression_option: ClpSCompressionOption,
    dataset: DatasetName,
    target_archive_size: u64,
}

impl<SubmitterType: CompressionJobSubmitter> CompressionJobHandle<SubmitterType> {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// A newly created [`CompressionJobHandle`] for the given compression job, with the `clp-s`
    /// compression options derived from `clp_io_config`'s output config.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::UnsupportedInputConfig`] if `clp_io_config` requests direct S3 discovery.
    pub fn new(
        context: Arc<CompressionJobHandleContext>,
        compression_job_id: CompressionJobId,
        job_submitter: SubmitterType,
        resource_group_id: ResourceGroupId,
        clp_io_config: ClpIoConfig,
    ) -> Result<Self, Error> {
        let input_config = clp_io_config.input;
        let (dataset, timestamp_key, unstructured) = match &input_config {
            InputConfig::S3ObjectMetadataInputConfig { config } => (
                config.dataset.clone(),
                config.timestamp_key.clone(),
                config.unstructured,
            ),
            InputConfig::FsInputConfig { config } => (
                config.dataset.clone(),
                config.timestamp_key.clone(),
                config.unstructured,
            ),
            InputConfig::S3InputConfig { .. } => return Err(Error::UnsupportedInputConfig),
        };

        let output_config = clp_io_config.output;
        let clp_s_compression_option = ClpSCompressionOption {
            target_encoded_size: output_config.target_segment_size
                + output_config.target_dictionaries_size,
            compression_level: output_config.compression_level,
            timestamp_key: timestamp_key.map(String::from),
            unstructured,
        };

        Ok(Self {
            context,
            compression_job_id,
            job_submitter,
            resource_group_id,
            input_config,
            clp_s_compression_option,
            dataset,
            target_archive_size: output_config.target_archive_size,
        })
    }

    /// Submits the compression job to Spider and drives it to completion.
    ///
    /// This method prepares the compression tasks' inputs, ensures the dataset's metadata tables
    /// exist, submits the job, persists the Spider job ID it was assigned, and then waits for the
    /// job to reach a terminal state. On any failure, the compression job is marked as
    /// [`CompressionJobStatus::Failed`], unless it's already terminal, before the error is
    /// returned.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::submit_and_wait`]'s errors.
    pub async fn run(self) -> Result<(), Error> {
        tracing::info!(compression_job_id = % self.compression_job_id, "Starting compression job.");

        let result = self.submit_and_wait().await;
        if let Err(err) = &result {
            self.report_failure(err).await;
        }

        result
    }

    /// Resumes a compression job that was already submitted to Spider.
    ///
    /// This method skips submission and waits for the Spider job identified by `spider_job_id` to
    /// reach a terminal state. On failure, the compression job is marked as
    /// [`CompressionJobStatus::Failed`], unless it's already terminal, before the error is
    /// returned.
    ///
    /// NOTE: It's the caller's responsibility to ensure that the given Spider job ID is associated
    /// with the compression job.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::to_completion`]'s errors.
    pub async fn recover(self, spider_job_id: SpiderJobId) -> Result<(), Error> {
        tracing::info!(
            compression_job_id = % self.compression_job_id,
            spider_job_id = % spider_job_id,
            "Recovering compression job.",
        );
        match self.to_completion(spider_job_id).await {
            Ok(()) => Ok(()),
            Err(err) => {
                self.report_failure(&err).await;
                Err(err)
            }
        }
    }

    /// Submits the compression job to Spider and waits for it to reach a terminal state.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::prepare_s3_task_inputs`]'s errors.
    /// * [`Self::prepare_fs_task_inputs`]'s errors.
    /// * [`Self::submit`]'s errors.
    /// * [`Self::to_completion`]'s errors.
    async fn submit_and_wait(&self) -> Result<(), Error> {
        let spider_job_id = match &self.input_config {
            InputConfig::S3ObjectMetadataInputConfig { config } => {
                self.submit(self.prepare_s3_task_inputs(config).await?)
                    .await?
            }
            InputConfig::FsInputConfig { config } => {
                self.submit(self.prepare_fs_task_inputs(config).await?)
                    .await?
            }
            InputConfig::S3InputConfig { .. } => {
                unreachable!("the input config is validated in the factory")
            }
        };
        self.to_completion(spider_job_id).await
    }

    /// Submits the compression job and persists its Spider association.
    ///
    /// # Type Parameters
    ///
    /// * `ManifestType` - The concrete input manifest consumed by each compression task.
    ///
    /// # Returns
    ///
    /// The submitted Spider job ID on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::upsert_metadata_tables`]'s errors.
    /// * [`CompressionJobSubmitter::submit_compression_job`]'s errors.
    /// * [`Self::persist_spider_job_id`]'s errors.
    async fn submit<ManifestType: CompressionManifest>(
        &self,
        input_sources: Vec<(ManifestType, ExecutionPolicy)>,
    ) -> Result<SpiderJobId, Error> {
        let num_tasks = input_sources.len();

        self.upsert_metadata_tables().await?;

        let spider_job_id = self
            .job_submitter
            .submit_compression_job(
                self.compression_job_id,
                self.resource_group_id,
                self.clp_s_compression_option.clone(),
                self.dataset.clone(),
                input_sources,
                self.context
                    .spider_option
                    .commit_task_execution_policy
                    .clone(),
            )
            .await?;
        tracing::info!(
            compression_job_id = % self.compression_job_id,
            spider_job_id = % spider_job_id,
            "Compression job submitted.",
        );

        self.persist_spider_job_id(spider_job_id, num_tasks).await?;
        tracing::info!(
            compression_job_id = % self.compression_job_id,
            spider_job_id = % spider_job_id,
            "Compression job submission persisted.",
        );

        Ok(spider_job_id)
    }

    /// Reports a compression job failure.
    ///
    /// This method logs the original error and attempts to mark the compression job as
    /// [`CompressionJobStatus::Failed`] in the CLP database. The stored status message includes the
    /// original error message. A job that is no longer [`CompressionJobStatus::Pending`] or
    /// [`CompressionJobStatus::Running`] is left unchanged, which is logged.
    ///
    /// If updating the job status fails, the status-update error is logged for observability and
    /// otherwise ignored.
    async fn report_failure(&self, err: &Error) {
        tracing::error!(
            compression_job_id = % self.compression_job_id,
            error = % err,
            "Compression job failed.",
        );
        let status_message = format!("Compression job failed: {err}");
        match self.mark_job_failed(&status_message).await {
            Ok(MarkJobFailedOutcome::Marked) => {}
            Ok(MarkJobFailedOutcome::Unchanged { status }) => {
                tracing::warn!(
                    compression_job_id = % self.compression_job_id,
                    status = ? status,
                    "Compression job is no longer pending or running; skipped marking it as \
                     failed.",
                );
            }
            Err(e) => {
                tracing::error!(
                    compression_job_id = % self.compression_job_id,
                    error = % e,
                    "Failed to update job status on a job failure.",
                );
            }
        }
    }

    /// Prepares the task inputs for the compression job.
    ///
    /// This method retrieves object metadata from the S3 object metadata table in the CLP database,
    /// partitions the objects into compression task inputs, and attaches the configured execution
    /// policy to each task.
    ///
    /// # Returns
    ///
    /// A vector of tuples on success, where each tuple contains:
    ///
    /// * An [`S3InputSource`] representing the input to a single compression task.
    /// * The [`ExecutionPolicy`] for that task.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::NoS3ObjectMetadata`] if the job doesn't request any object metadata IDs.
    /// * [`Error::DuplicateS3ObjectMetadata`] if the requested IDs contain a duplicate.
    /// * [`Error::MissingS3ObjectMetadata`] if a requested ID does not exist in the metadata table
    ///   for the configured ingestion job.
    /// * [`Error::NoTaskInputs`] if no compression task inputs are produced.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    /// * [`CompressionInputBuilder::add`]'s errors.
    /// * [`NonEmptyString::new`]'s errors, as [`Error::EmptyS3ObjectMetadataField`], if the stored
    ///   bucket or key of a requested object is empty.
    async fn prepare_s3_task_inputs(
        &self,
        config: &S3ObjectMetadataInputConfig,
    ) -> Result<Vec<(S3InputSource, ExecutionPolicy)>, Error> {
        // NOTE: We batch the metadata fetch to avoid hitting the maximum placeholder limit of
        // MySQL.
        const FETCH_CHUNK_SIZE: usize = 1000;

        if config.s3_object_metadata_ids.is_empty() {
            return Err(Error::NoS3ObjectMetadata(config.ingestion_job_id));
        }

        let mut sorted_metadata_ids = config.s3_object_metadata_ids.clone();
        sorted_metadata_ids.sort_unstable();
        let mut duplicate_ids: Vec<S3ObjectMetadataId> = Vec::new();
        sorted_metadata_ids.dedup_by(|a, b| {
            if *a != *b {
                return false;
            }
            if duplicate_ids.last().copied() != Some(*b) {
                duplicate_ids.push(*b);
            }
            true
        });
        if !duplicate_ids.is_empty() {
            return Err(Error::DuplicateS3ObjectMetadata {
                ingestion_job_id: config.ingestion_job_id,
                ids: duplicate_ids,
            });
        }

        let mut input_builder =
            CompressionInputBuilder::new(config.s3_config.clone(), self.target_archive_size);
        for chunk in sorted_metadata_ids.chunks(FETCH_CHUNK_SIZE) {
            let mut query_builder = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
                "SELECT `id`, `bucket`, `key`, `size` FROM \
                 `{INGESTED_S3_OBJECT_METADATA_TABLE_NAME}` WHERE `id` IN ("
            ));
            let mut separated_ids = query_builder.separated(", ");
            for metadata_id in chunk {
                separated_ids.push_bind(metadata_id);
            }
            query_builder
                .push(") AND `ingestion_job_id` = ")
                .push_bind(config.ingestion_job_id);
            query_builder.push(" ORDER BY `id` ASC");

            let metadata_rows = query_builder
                .build_query_as::<S3ObjectMetadataRow>()
                .fetch_all(&self.context.db_pool)
                .await?;

            let mut row_iter = metadata_rows.into_iter().peekable();
            for &expected_id in chunk {
                if row_iter.peek().is_none_or(|row| row.id != expected_id) {
                    return Err(Error::MissingS3ObjectMetadata {
                        ingestion_job_id: config.ingestion_job_id,
                        id: expected_id,
                    });
                }
                let row = row_iter
                    .next()
                    .expect("row should have been validated by the previous peek");
                let bucket = NonEmptyString::new(row.bucket).map_err(|_| {
                    Error::EmptyS3ObjectMetadataField {
                        id: row.id,
                        field: "bucket",
                    }
                })?;
                let key = NonEmptyString::new(row.key).map_err(|_| {
                    Error::EmptyS3ObjectMetadataField {
                        id: row.id,
                        field: "key",
                    }
                })?;
                input_builder.add(ObjectMetadata {
                    bucket,
                    key,
                    size: row.size,
                })?;
            }
        }

        let partitions = input_builder.build();
        if partitions.is_empty() {
            return Err(Error::NoTaskInputs);
        }

        Ok(partitions
            .into_iter()
            .map(|partition| {
                let execution_policy = self.s3_compression_task_execution_policy(
                    partition.estimated_uncompressed_size,
                    partition.input.object_keys.len() as u64,
                );
                (partition.input, execution_policy)
            })
            .collect())
    }

    /// Discovers and partitions filesystem inputs and attaches each task's execution policy.
    ///
    /// # Returns
    ///
    /// Regular-file manifests paired with their execution policies on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::NoFsInputPaths`] if no input paths are requested.
    /// * [`tokio::task::JoinError`] if the blocking discovery task panics or is cancelled,
    ///   converted into [`Error::FsDiscoveryJoin`].
    /// * [`Error::NoTaskInputs`] if the selection contains no regular files.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`default_mount_point`]'s errors.
    /// * [`discover_fs_entries`]'s errors.
    /// * [`CompressionInputBuilder::add`]'s errors.
    async fn prepare_fs_task_inputs(
        &self,
        config: &FsInputConfig,
    ) -> Result<Vec<(FsInputSource, ExecutionPolicy)>, Error> {
        if config.paths_to_compress.is_empty() {
            return Err(Error::NoFsInputPaths);
        }
        let paths = config.paths_to_compress.clone();
        let entries = tokio::task::spawn_blocking(move || {
            discover_fs_entries(&paths, default_mount_point()?)
        })
        .await??;
        let mut input_builder = CompressionInputBuilder::new(FsSource, self.target_archive_size);
        for entry in entries {
            input_builder.add(entry)?;
        }
        let partitions = input_builder.build();
        if partitions.is_empty() {
            return Err(Error::NoTaskInputs);
        }
        Ok(partitions
            .into_iter()
            .map(|partition| {
                let execution_policy = self.fs_compression_task_execution_policy(
                    partition.estimated_uncompressed_size,
                    partition.input.file_paths.len() as u64,
                );
                (partition.input, execution_policy)
            })
            .collect())
    }

    /// Derives an S3 compression task's retry and timeout policy from its input size and download
    /// input count.
    ///
    /// # Returns
    ///
    /// The configured retry policy with compression and upload timeouts based on estimated sizes
    /// and per-input download latency.
    fn s3_compression_task_execution_policy(
        &self,
        estimated_uncompressed_size: u64,
        num_download_inputs: u64,
    ) -> ExecutionPolicy {
        const FACTORS: CompressionTimeoutFactors = CompressionTimeoutFactors {
            download_input_latency_ms: 1000,
            soft_compression_throughput_bytes_per_sec: NonZeroU64::new(40 * 1024 * 1024)
                .expect("40 MiB/s is nonzero"),
            hard_compression_throughput_bytes_per_sec: NonZeroU64::new(8 * 1024 * 1024)
                .expect("8 MiB/s is nonzero"),
            output_compression_ratio_estimate: NonZeroU64::new(15).expect("15 is nonzero"),
            soft_upload_throughput_bytes_per_sec: NonZeroU64::new(40 * 1024 * 1024)
                .expect("40 MiB/s is nonzero"),
            hard_upload_throughput_bytes_per_sec: NonZeroU64::new(8 * 1024 * 1024)
                .expect("8 MiB/s is nonzero"),
        };

        ExecutionPolicy {
            max_num_retry: self.context.spider_option.compression_task_max_retry,
            timeout_policy: compression_timeout_policy(
                &FACTORS,
                estimated_uncompressed_size,
                num_download_inputs,
            ),
            ..ExecutionPolicy::default()
        }
    }

    /// Derives a filesystem compression task's retry and timeout policy from its input size and
    /// download input count.
    ///
    /// # Returns
    ///
    /// The configured retry policy with compression and upload timeouts based on estimated sizes
    /// and per-input download latency.
    fn fs_compression_task_execution_policy(
        &self,
        estimated_uncompressed_size: u64,
        num_download_inputs: u64,
    ) -> ExecutionPolicy {
        const FACTORS: CompressionTimeoutFactors = CompressionTimeoutFactors {
            download_input_latency_ms: 1000,
            soft_compression_throughput_bytes_per_sec: NonZeroU64::new(40 * 1024 * 1024)
                .expect("40 MiB/s is nonzero"),
            hard_compression_throughput_bytes_per_sec: NonZeroU64::new(8 * 1024 * 1024)
                .expect("8 MiB/s is nonzero"),
            output_compression_ratio_estimate: NonZeroU64::new(15).expect("15 is nonzero"),
            soft_upload_throughput_bytes_per_sec: NonZeroU64::new(40 * 1024 * 1024)
                .expect("40 MiB/s is nonzero"),
            hard_upload_throughput_bytes_per_sec: NonZeroU64::new(8 * 1024 * 1024)
                .expect("8 MiB/s is nonzero"),
        };

        ExecutionPolicy {
            max_num_retry: self.context.spider_option.compression_task_max_retry,
            timeout_policy: compression_timeout_policy(
                &FACTORS,
                estimated_uncompressed_size,
                num_download_inputs,
            ),
            ..ExecutionPolicy::default()
        }
    }

    /// Ensures that the required metadata tables exist for the configured dataset.
    ///
    /// This method creates the following tables in the CLP database if they do not already exist:
    ///
    /// * The archive metadata table.
    /// * The column metadata table.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::Query::execute`]'s errors, as [`Error::MetadataTableCreation`], if either
    ///   table cannot be created.
    async fn upsert_metadata_tables(&self) -> Result<(), Error> {
        let archives_table = self.context.db_config.archives_table_name(&self.dataset);
        let column_metadata_table = self
            .context
            .db_config
            .column_metadata_table_name(&self.dataset);

        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS `{archives_table}` (
                `pagination_id` BIGINT unsigned NOT NULL AUTO_INCREMENT,
                `id` VARCHAR(64) NOT NULL,
                `begin_timestamp` BIGINT NOT NULL,
                `end_timestamp` BIGINT NOT NULL,
                `uncompressed_size` BIGINT NOT NULL,
                `size` BIGINT NOT NULL,
                `creator_id` VARCHAR(64) NOT NULL,
                `creation_ix` INT NOT NULL,
                KEY `archives_creation_order` (`creator_id`,`creation_ix`) USING BTREE,
                UNIQUE KEY `archive_id` (`id`) USING BTREE,
                PRIMARY KEY (`pagination_id`)
            )"
        ))
        .execute(&self.context.db_pool)
        .await
        .map_err(|source| Error::MetadataTableCreation {
            table: archives_table,
            source,
        })?;

        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS `{column_metadata_table}` (
                `name` VARCHAR(512) NOT NULL,
                `type` TINYINT NOT NULL,
                PRIMARY KEY (`name`, `type`)
            )"
        ))
        .execute(&self.context.db_pool)
        .await
        .map_err(|source| Error::MetadataTableCreation {
            table: column_metadata_table,
            source,
        })?;

        Ok(())
    }

    /// Persists the Spider job ID and marks the compression job as running.
    ///
    /// This method associates the given Spider job ID with the compression job in the CLP database
    /// and updates the compression job status to [`CompressionJobStatus::Running`].
    ///
    /// This method also ensures that the job has a valid `dispatch_time`, which the coordinator
    /// uses to mark jobs as dispatched. A coordinator restart may occur before the marker is
    /// persisted, leaving the Spider job running without a valid `dispatch_time`. Therefore, this
    /// method sets the field as part of row update if it has not already been set by the
    /// coordinator.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::Query::execute`]'s errors.
    /// * [`i32::try_from`]'s errors, as [`Error::TooManyCompressionTasks`], if `num_tasks` exceeds
    ///   `i32`'s range.
    async fn persist_spider_job_id(
        &self,
        spider_job_id: SpiderJobId,
        num_tasks: usize,
    ) -> Result<(), Error> {
        let num_tasks =
            i32::try_from(num_tasks).map_err(|_| Error::TooManyCompressionTasks(num_tasks))?;
        sqlx::query(formatcp!(
            "UPDATE `{COMPRESSION_JOBS_TABLE_NAME}` SET `spider_id` = ?, `status` = ?, \
             `num_tasks` = ?, `start_time` = CURRENT_TIMESTAMP(3), `dispatch_time` = \
             COALESCE(`dispatch_time`, CURRENT_TIMESTAMP()) WHERE `id` = ?"
        ))
        .bind(spider_job_id.get())
        .bind(CompressionJobStatus::Running)
        .bind(num_tasks)
        .bind(self.compression_job_id)
        .execute(&self.context.db_pool)
        .await?;

        Ok(())
    }

    /// Waits for the associated Spider job to complete and finalizes the compression job.
    ///
    /// This method monitors the specified Spider job until it reaches a terminal state, then
    /// updates the compression job according to the Spider job's result. If the Spider job failed
    /// or was cancelled, the compression job is marked as [`CompressionJobStatus::Failed`] unless
    /// it's already terminal.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`CompressionJobSubmitter::run_compression_job_to_completion`]'s errors.
    /// * [`Self::mark_job_failed`]'s errors.
    async fn to_completion(&self, spider_job_id: SpiderJobId) -> Result<(), Error> {
        let outcome = self
            .job_submitter
            .run_compression_job_to_completion(
                spider_job_id,
                self.context.spider_option.initial_poll_backoff,
                self.context.spider_option.max_poll_backoff,
            )
            .await?;
        tracing::info!(
            compression_job_id = % self.compression_job_id,
            spider_job_id = % spider_job_id,
            outcome = ? outcome,
            "Compression job reached a terminal state.",
        );

        let status_message = match outcome {
            // The commit task records the successful CLP job status and publishes the archives in
            // the same transaction.
            CompressionJobOutcome::Succeeded => return Ok(()),
            CompressionJobOutcome::Failed { error_message } => {
                format!("The Spider compression job failed: {error_message}")
            }
            CompressionJobOutcome::Cancelled => {
                "The Spider compression job was cancelled.".to_owned()
            }
        };
        match self.mark_job_failed(&status_message).await? {
            MarkJobFailedOutcome::Marked => {}
            MarkJobFailedOutcome::Unchanged { status } => {
                // NOTE: The commit task may successfully proceed but fail to report to Spider's
                // control unit. In that case, the compression outcome has already committed to CLP
                // DB, and thus the job should be considered `Succeeded`.
                tracing::info!(
                    compression_job_id = % self.compression_job_id,
                    spider_job_id = % spider_job_id,
                    status = ? status,
                    "Compression job is no longer pending or running; skipped marking it as \
                     failed.",
                );
            }
        }
        Ok(())
    }

    /// Reads the current status of the compression job from the CLP database.
    ///
    /// # Returns
    ///
    /// The current [`CompressionJobStatus`] of the compression job on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::CompressionJobNotFound`] if the compression job doesn't exist.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::QueryScalar::fetch_optional`]'s errors.
    async fn get_job_status(&self) -> Result<CompressionJobStatus, Error> {
        let job_status: CompressionJobStatus = sqlx::query_scalar(formatcp!(
            "SELECT `status` FROM `{COMPRESSION_JOBS_TABLE_NAME}` WHERE `id` = ?"
        ))
        .bind(self.compression_job_id)
        .fetch_optional(&self.context.db_pool)
        .await?
        .ok_or(Error::CompressionJobNotFound(self.compression_job_id))?;

        Ok(job_status)
    }

    /// Marks the compression job as [`CompressionJobStatus::Failed`] with `status_message` and
    /// records its duration in the CLP database, if the job is still
    /// [`CompressionJobStatus::Pending`] or [`CompressionJobStatus::Running`].
    ///
    /// This is a best-effort update: a job in any other status is left unchanged and reported as
    /// [`MarkJobFailedOutcome::Unchanged`].
    ///
    /// # Returns
    ///
    /// A [`MarkJobFailedOutcome`] telling whether the job was marked as failed on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::Query::execute`]'s errors.
    /// * [`Self::get_job_status`]'s errors.
    async fn mark_job_failed(&self, status_message: &str) -> Result<MarkJobFailedOutcome, Error> {
        let result = sqlx::query(formatcp!(
            "UPDATE `{COMPRESSION_JOBS_TABLE_NAME}` SET `status` = ?, `status_msg` = ?, \
             `duration` = TIMESTAMPDIFF(MICROSECOND, `start_time`, CURRENT_TIMESTAMP(3)) / \
             1000000 WHERE `id` = ? AND `status` IN (?, ?)"
        ))
        .bind(CompressionJobStatus::Failed)
        .bind(status_message)
        .bind(self.compression_job_id)
        .bind(CompressionJobStatus::Pending)
        .bind(CompressionJobStatus::Running)
        .execute(&self.context.db_pool)
        .await?;
        if result.rows_affected() != 0 {
            return Ok(MarkJobFailedOutcome::Marked);
        }

        Ok(MarkJobFailedOutcome::Unchanged {
            status: self.get_job_status().await?,
        })
    }
}

const INGESTED_S3_OBJECT_METADATA_TABLE_NAME: &str = "ingested_s3_object_metadata";

/// A projection of the columns read from an ingested S3 object metadata row.
#[derive(Debug, sqlx::FromRow)]
struct S3ObjectMetadataRow {
    id: S3ObjectMetadataId,
    bucket: String,
    key: String,
    size: u64,
}

/// The outcome of marking a compression job as [`CompressionJobStatus::Failed`].
enum MarkJobFailedOutcome {
    /// The job was marked as [`CompressionJobStatus::Failed`].
    Marked,

    /// The job was no longer [`CompressionJobStatus::Pending`] or
    /// [`CompressionJobStatus::Running`], so it was left unchanged.
    Unchanged { status: CompressionJobStatus },
}

/// Throughput and latency assumptions for estimating a compression task's timeouts.
///
/// A task's timeout is its input download allowance plus the time to compress its estimated
/// uncompressed size and to upload its estimated compressed size. The soft timeout uses the
/// expected throughputs, and the hard timeout uses the pessimistic ones.
struct CompressionTimeoutFactors {
    /// The allowance for downloading each input file or object.
    download_input_latency_ms: u64,

    /// The expected compression throughput, used for the soft timeout.
    soft_compression_throughput_bytes_per_sec: NonZeroU64,

    /// The pessimistic compression throughput, used for the hard timeout.
    hard_compression_throughput_bytes_per_sec: NonZeroU64,

    /// The estimated ratio of uncompressed input size to archive size, used for estimating the
    /// archive size to upload.
    output_compression_ratio_estimate: NonZeroU64,

    /// The expected archive upload throughput, used for the soft timeout.
    soft_upload_throughput_bytes_per_sec: NonZeroU64,

    /// The pessimistic archive upload throughput, used for the hard timeout.
    hard_upload_throughput_bytes_per_sec: NonZeroU64,
}

/// Estimates task timeouts from the input size and count using the supplied factors.
///
/// # Returns
///
/// A [`TimeoutPolicy`] covering download, compression, and upload within Spider's timeout limits.
fn compression_timeout_policy(
    factors: &CompressionTimeoutFactors,
    estimated_uncompressed_size: u64,
    num_download_inputs: u64,
) -> TimeoutPolicy {
    const MIN_SOFT_TIMEOUT_MS: u64 = 1000;
    const MIN_HARD_TIMEOUT_MS: u64 = 10_000;
    const MAX_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;

    let download_latency_ms = num_download_inputs.saturating_mul(factors.download_input_latency_ms);
    let estimated_compressed_size =
        estimated_uncompressed_size.div_ceil(factors.output_compression_ratio_estimate.get());
    let timeout_ms = |compression_throughput: NonZeroU64, upload_throughput: NonZeroU64| {
        let compression_ms = estimated_uncompressed_size
            .saturating_mul(1000)
            .div_ceil(compression_throughput.get());
        let upload_ms = estimated_compressed_size
            .saturating_mul(1000)
            .div_ceil(upload_throughput.get());
        download_latency_ms
            .saturating_add(compression_ms)
            .saturating_add(upload_ms)
    };
    let soft_timeout_ms = timeout_ms(
        factors.soft_compression_throughput_bytes_per_sec,
        factors.soft_upload_throughput_bytes_per_sec,
    )
    .clamp(MIN_SOFT_TIMEOUT_MS, MAX_TIMEOUT_MS - 1);
    let hard_timeout_ms = timeout_ms(
        factors.hard_compression_throughput_bytes_per_sec,
        factors.hard_upload_throughput_bytes_per_sec,
    )
    .clamp(MIN_HARD_TIMEOUT_MS.max(soft_timeout_ms + 1), MAX_TIMEOUT_MS);
    TimeoutPolicy {
        soft_timeout_ms,
        hard_timeout_ms,
    }
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::logs_input::LogsInputPath;
    use spider_core::task::TaskGraph;
    use spider_core::task::TdlContext;
    use spider_core::task::TerminationTaskDescriptor;

    use super::*;
    use crate::partition::FsEntry;
    use crate::partition::FsSource;

    const TEST_MAX_RETRY: u32 = 7;

    #[derive(Clone)]
    struct UnreachableSubmitter;

    #[async_trait::async_trait]
    impl CompressionJobSubmitter for UnreachableSubmitter {
        async fn submit_compression_job<ManifestType: CompressionManifest>(
            &self,
            _compression_job_id: CompressionJobId,
            _resource_group_id: ResourceGroupId,
            _clp_s_option: ClpSCompressionOption,
            _dataset: DatasetName,
            _input_sources: Vec<(ManifestType, ExecutionPolicy)>,
            _commit_task_execution_policy: ExecutionPolicy,
        ) -> Result<SpiderJobId, Error> {
            unreachable!("policy tests do not submit compression jobs")
        }

        async fn run_compression_job_to_completion(
            &self,
            _spider_job_id: SpiderJobId,
            _initial_poll_backoff: Duration,
            _max_poll_backoff: Duration,
        ) -> Result<CompressionJobOutcome, Error> {
            unreachable!("policy tests do not run compression jobs")
        }
    }

    impl CompressionJobHandle<UnreachableSubmitter> {
        /// # Returns
        ///
        /// A compression job handle for policy tests, with a database pool that connects lazily.
        ///
        /// # Panics
        ///
        /// Panics if the fixture's database URL or filesystem job configuration is invalid.
        fn new_for_policy_tests() -> Self {
            use clp_rust_utils::clp_config::package::config::ArchiveOutput;
            use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;

            Self::new(
                Arc::new(CompressionJobHandleContext {
                    db_pool: MySqlPool::connect_lazy("mysql://localhost/clp-db")
                        .expect("the fixture database URL is valid"),
                    db_config: Database::default(),
                    spider_option: SpiderOption {
                        compression_task_max_retry: TEST_MAX_RETRY,
                        commit_task_execution_policy: ExecutionPolicy::default(),
                        initial_poll_backoff: Duration::from_secs(1),
                        max_poll_backoff: Duration::from_secs(1),
                    },
                }),
                1,
                UnreachableSubmitter,
                ResourceGroupId::from(1),
                ClpIoConfig {
                    input: InputConfig::FsInputConfig {
                        config: FsInputConfig {
                            dataset: DatasetName::default(),
                            paths_to_compress: vec![NonEmptyString::from_static_str("/mnt/logs")],
                            path_prefix_to_remove: None,
                            timestamp_key: None,
                            unstructured: false,
                        },
                    },
                    output: (&ArchiveOutput::default()).into(),
                },
            )
            .expect("the fixture uses a supported filesystem input configuration")
        }
    }

    #[tokio::test]
    async fn compression_timeouts_include_download_compression_and_upload() -> anyhow::Result<()> {
        let handle = CompressionJobHandle::new_for_policy_tests();
        for (size, num_download_inputs, soft_timeout_ms, hard_timeout_ms) in [
            (0, 0, 1000, 10_000),
            (1, 0, 1000, 10_000),
            (0, 1, 1000, 10_000),
            (1, 1, 1002, 10_000),
            (0, 9, 9000, 10_000),
            (0, 10, 10_000, 10_001),
            (40 * 1024 * 1024, 2, 3067, 10_000),
            (15 * 40 * 1024 * 1024 + 1, 1, 17_002, 81_002),
            (1024 * 1024 * 1024 * 1024, 1, 27_963_027, 86_400_000),
            (u64::MAX, 1, 86_399_999, 86_400_000),
            (0, 4096, 4_096_000, 4_096_001),
        ] {
            for policy in [
                handle.s3_compression_task_execution_policy(size, num_download_inputs),
                handle.fs_compression_task_execution_policy(size, num_download_inputs),
            ] {
                assert_eq!(policy.max_num_retry, TEST_MAX_RETRY);
                assert_eq!(
                    policy.timeout_policy,
                    TimeoutPolicy {
                        soft_timeout_ms,
                        hard_timeout_ms
                    }
                );
                TaskGraph::new(
                    Some(TerminationTaskDescriptor {
                        tdl_context: TdlContext {
                            package: "clp".to_owned(),
                            task_func: "compression::commit".to_owned(),
                        },
                        execution_policy: Some(policy),
                    }),
                    None,
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn timeout_factors_control_each_budget_and_round_up_output_size() {
        const FACTORS: CompressionTimeoutFactors = CompressionTimeoutFactors {
            download_input_latency_ms: 250,
            soft_compression_throughput_bytes_per_sec: NonZeroU64::new(20)
                .expect("20 bytes/s is nonzero"),
            hard_compression_throughput_bytes_per_sec: NonZeroU64::new(10)
                .expect("10 bytes/s is nonzero"),
            output_compression_ratio_estimate: NonZeroU64::new(4).expect("4 is nonzero"),
            soft_upload_throughput_bytes_per_sec: NonZeroU64::new(5).expect("5 bytes/s is nonzero"),
            hard_upload_throughput_bytes_per_sec: NonZeroU64::new(2).expect("2 bytes/s is nonzero"),
        };
        assert_eq!(
            compression_timeout_policy(&FACTORS, 41, 2),
            TimeoutPolicy {
                soft_timeout_ms: 4750,
                hard_timeout_ms: 10_100,
            }
        );
    }

    #[tokio::test]
    async fn full_filesystem_partition_has_valid_size_based_timeouts() -> anyhow::Result<()> {
        const TARGET_ARCHIVE_SIZE: u64 = 256 * 1024 * 1024;
        const NUM_FILES: u64 = 4096;

        let mut builder = CompressionInputBuilder::new(FsSource, TARGET_ARCHIVE_SIZE);
        for index in 0..NUM_FILES {
            builder.add(FsEntry {
                path: LogsInputPath::try_from(format!("/logs/{index}"))?,
                size: TARGET_ARCHIVE_SIZE / NUM_FILES,
            })?;
        }
        let partitions = builder.build();
        assert_eq!(partitions.len(), 1);
        let partition = &partitions[0];
        assert_eq!(partition.input.file_paths.len() as u64, NUM_FILES);
        let handle = CompressionJobHandle::new_for_policy_tests();
        let policy = handle.fs_compression_task_execution_policy(
            partition.estimated_uncompressed_size,
            partition.input.file_paths.len() as u64,
        );
        assert_eq!(
            policy.timeout_policy,
            TimeoutPolicy {
                soft_timeout_ms: 4_102_827,
                hard_timeout_ms: 4_130_134,
            }
        );
        TaskGraph::new(
            Some(TerminationTaskDescriptor {
                tdl_context: TdlContext {
                    package: "clp".to_owned(),
                    task_func: "compression::commit".to_owned(),
                },
                execution_policy: Some(policy),
            }),
            None,
        )?;
        Ok(())
    }
}
