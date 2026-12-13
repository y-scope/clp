//! The `clp-s` compression worker that turns filesystem or S3 inputs into archives.

use std::ffi::OsString;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::Context;
use clp_rust_utils::archive::ArchiveTimestampRange;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::archive::NewArchive;
use clp_rust_utils::aws::AWS_DEFAULT_REGION;
use clp_rust_utils::clp_config::package::config::ArchiveOutput;
use clp_rust_utils::clp_config::package::config::ArchiveOutputStorage;
use clp_rust_utils::clp_config::package::config::Database;
use clp_rust_utils::clp_config::package::config::LOGS_INPUT_MOUNT_POINT;
use clp_rust_utils::clp_config::package::config::SpiderTaskExecutorConfig;
use clp_rust_utils::clp_config::package::config::StorageEngine;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::logs_input::LogsInputMountPoint;
use clp_rust_utils::s3::generate_s3_url;
use clp_rust_utils::task_io::compression::ClpSCompressionOption;
use clp_rust_utils::task_io::compression::CompressionTaskOutput;
use clp_rust_utils::task_io::compression::FsInputSource;
use clp_rust_utils::task_io::compression::S3InputSource;
use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
use non_empty_string::NonEmptyString;
use serde::Deserialize;

use crate::common::clp_home;
use crate::common::runtime;
use crate::task::utils::TmpFileDeleter;
use crate::task::utils::build_s3_client;
use crate::task::utils::clp_binary_path;
use crate::task::utils::s3_credential_env;
use crate::task::utils::upload_file_to_s3;

/// Source-specific validation and preparation for compression.
pub(super) trait Source {
    /// Validates the inputs and prepares their paths or URLs and authentication.
    ///
    /// # Returns
    ///
    /// The prepared inputs on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if:
    ///   * the source has no inputs;
    ///   * entries are invalid or cannot be read;
    ///   * the logs-input mount point cannot be resolved;
    ///   * the S3 endpoint URL is not supported; or
    ///   * S3 credentials cannot be resolved.
    fn prepare(self) -> anyhow::Result<PreparedSource>;
}

/// Input-list contents and authentication for compression.
pub(super) struct PreparedSource {
    logs_list: String,
    auth: InputAuth,
}

impl Source for S3InputSource {
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if the source has no object keys.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`build_s3_logs_list`]'s errors.
    /// * [`s3_credential_env`]'s errors.
    fn prepare(self) -> anyhow::Result<PreparedSource> {
        if self.object_keys.is_empty() {
            anyhow::bail!("compression source must contain at least one input");
        }
        let logs_list = build_s3_logs_list(&self)?;
        let input_region = self
            .region_code
            .as_ref()
            .map_or(AWS_DEFAULT_REGION, NonEmptyString::as_str);
        let credential_env = s3_credential_env(&runtime(), input_region, &self.aws_authentication)?;
        Ok(PreparedSource {
            logs_list,
            auth: InputAuth::S3 { credential_env },
        })
    }
}

impl Source for FsInputSource {
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if the source has no file paths.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`LogsInputMountPoint::resolve`]'s errors.
    /// * [`build_fs_logs_list`]'s errors.
    fn prepare(self) -> anyhow::Result<PreparedSource> {
        if self.file_paths.is_empty() {
            anyhow::bail!("compression source must contain at least one input");
        }
        let mount_point =
            LogsInputMountPoint::resolve(NonEmptyString::from_static_str(LOGS_INPUT_MOUNT_POINT))?;
        let logs_list = build_fs_logs_list(&self, &mount_point)?;
        Ok(PreparedSource {
            logs_list,
            auth: InputAuth::None,
        })
    }
}

/// Compresses the given inputs into archives, publishes them, and returns their metadata for the
/// commit task.
///
/// # Type Parameters
///
/// * `SourceType` - The input type and its validation and preparation implementation.
///
/// # Returns
///
/// The metadata of every archive this task produced on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the configured storage engine is not CLP-S.
///
/// ## Forwarded from calls
///
/// * [`Source::prepare`]'s errors.
/// * [`InputList::new`]'s errors.
/// * [`std::fs::create_dir_all`]'s errors.
/// * [`std::fs::create_dir`]'s errors.
/// * [`ClpSInput::new`]'s errors.
/// * [`run_compression`]'s errors.
pub(super) fn compress<SourceType: Source>(
    ctx: &spider_tdl::TaskContext,
    config: &SpiderTaskExecutorConfig,
    clp_s_option: &ClpSCompressionOption,
    dataset: DatasetName,
    input_source: SourceType,
) -> anyhow::Result<CompressionTaskOutput> {
    if StorageEngine::ClpS != config.package.storage_engine {
        anyhow::bail!("compression requires the clp-s storage engine");
    }
    let prepared_source = input_source.prepare()?;
    let clp_home = clp_home();
    let list_path = config.abs_tmp_directory(clp_home).join(format!(
        "compression-{}-{}-{}-log-paths.txt",
        ctx.job_id(),
        ctx.task_id(),
        ctx.task_instance_id(),
    ));
    tracing::info!(
        job_id = % ctx.job_id(),
        task_id = % ctx.task_id(),
        task_instance_id = ctx.task_instance_id(),
        list_path = % list_path.display(),
        "CLP compression task started."
    );
    let mut tmp_file_deleter = TmpFileDeleter::new();
    let input_list = InputList::new(list_path, prepared_source, &mut tmp_file_deleter)?;
    let runtime = runtime();

    let dataset_dir = config
        .abs_archive_output_staging(clp_home)
        .join(dataset.as_str());
    let archive_dir = dataset_dir.join(format!(
        ".compression-{}-{}-{}-{}",
        ctx.job_id(),
        ctx.task_id(),
        ctx.task_instance_id(),
        uuid::Uuid::new_v4(),
    ));
    std::fs::create_dir_all(&dataset_dir).with_context(|| {
        format!(
            "failed to create dataset directory {}",
            dataset_dir.display()
        )
    })?;
    std::fs::create_dir(&archive_dir).with_context(|| {
        format!(
            "failed to create archive staging directory {}",
            archive_dir.display()
        )
    })?;
    tmp_file_deleter.add(archive_dir.clone());

    let clp_s_bin = clp_binary_path(clp_home, "clp-s");
    let indexer_bin = clp_binary_path(clp_home, "indexer");

    let clp_s_input = ClpSInput::new(
        ctx,
        clp_home,
        config,
        clp_s_option,
        input_list,
        &mut tmp_file_deleter,
    )?;

    let destination = match &config.archive_output.storage {
        ArchiveOutputStorage::Fs { .. } => Destination::Fs {
            directory: dataset_dir,
        },
        ArchiveOutputStorage::S3 { s3_config, .. } => Destination::S3 {
            client: build_s3_client(&runtime, s3_config),
            bucket: s3_config.bucket.to_string(),
            archive_output: Arc::new(config.archive_output.clone()),
        },
    };
    let archives = run_compression(
        &runtime,
        &clp_s_bin,
        &archive_dir,
        clp_s_option,
        &clp_s_input,
        &ArchiveFinisher {
            destination,
            indexer_bin,
            database: config.database.clone(),
            dataset: dataset.clone(),
        },
    )?;

    tracing::info!(
        job_id = % ctx.job_id(),
        task_id = % ctx.task_id(),
        task_instance_id = % ctx.task_instance_id(),
        "CLP compression task completed successfully.",
    );
    Ok(CompressionTaskOutput { dataset, archives })
}

/// How the original input list's entries are authenticated.
enum InputAuth {
    /// The entries are S3 object URLs read with the given credential env.
    S3 {
        credential_env: Vec<(&'static str, String)>,
    },

    /// The entries are local paths that need no authentication.
    None,
}

impl InputAuth {
    /// # Returns
    ///
    /// The credential env a subprocess reading the input list should run with.
    fn credential_env(&self) -> &[(&'static str, String)] {
        match self {
            Self::S3 { credential_env } => credential_env,
            Self::None => &[],
        }
    }
}

struct InputList {
    path: PathBuf,
    auth: InputAuth,
}

impl InputList {
    /// Creates a temporary input list from a prepared source.
    ///
    /// # Returns
    ///
    /// The input-list path and its authentication on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`std::fs::write`]'s errors.
    fn new(
        path: PathBuf,
        prepared_source: PreparedSource,
        tmp_file_deleter: &mut TmpFileDeleter,
    ) -> anyhow::Result<Self> {
        tmp_file_deleter.add(path.clone());
        std::fs::write(&path, prepared_source.logs_list)
            .with_context(|| format!("failed to write logs list to {}", path.display()))
            .inspect_err(|e| {
                tracing::error!(
                    error = % e,
                    list_path = % path.display(),
                    "Failed to write logs list to tmp directory."
                );
            })?;
        Ok(Self {
            path,
            auth: prepared_source.auth,
        })
    }
}

/// How clp-s reads its input.
enum ClpSInput {
    /// An explicit `--files-from` list of local paths or S3 object URLs.
    FilesFrom(InputList),

    /// A local directory of converted logs.
    Directory(PathBuf),
}

impl ClpSInput {
    /// Factory function.
    ///
    /// Prepares structured input for compression, converting unstructured sources as needed.
    ///
    /// # Returns
    ///
    /// The clp-s input on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`std::fs::create_dir`]'s errors.
    /// * [`run_log_converter`]'s errors.
    fn new(
        ctx: &spider_tdl::TaskContext,
        clp_home: &Path,
        config: &SpiderTaskExecutorConfig,
        clp_s_option: &ClpSCompressionOption,
        input_list: InputList,
        tmp_file_deleter: &mut TmpFileDeleter,
    ) -> anyhow::Result<Self> {
        if !clp_s_option.unstructured {
            return Ok(Self::FilesFrom(input_list));
        }

        let converted_dir = config.abs_tmp_directory(clp_home).join(format!(
            "compression-{}-{}-{}-converted",
            ctx.job_id(),
            ctx.task_id(),
            ctx.task_instance_id(),
        ));
        std::fs::create_dir(&converted_dir)
            .with_context(|| {
                format!(
                    "failed to create the log-converter output directory {}",
                    converted_dir.display()
                )
            })
            .inspect_err(|e| {
                tracing::error!(
                    error = % e,
                    converted_dir = % converted_dir.display(),
                    "Failed to create the log-converter output directory."
                );
            })?;
        tmp_file_deleter.add(converted_dir.clone());
        let log_converter_bin = clp_binary_path(clp_home, "log-converter");
        run_log_converter(&log_converter_bin, &converted_dir, &input_list)?;
        Ok(Self::Directory(converted_dir))
    }
}

/// The storage destination for published archives.
#[derive(Clone)]
enum Destination {
    Fs {
        directory: PathBuf,
    },
    S3 {
        client: aws_sdk_s3::Client,
        bucket: String,
        archive_output: Arc<ArchiveOutput>,
    },
}

impl Destination {
    /// Finishes indexing and publishes the archive.
    ///
    /// Waits for `indexing_task` before returning, including on publication failure, so the caller
    /// can safely remove staging paths.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`tokio::fs::rename`]'s errors.
    ///
    /// ## Forwarded from values
    ///
    /// * `indexing_task`'s join error, a [`tokio::task::JoinError`], if the indexing task panics or
    ///   is cancelled.
    /// * `indexing_task`'s errors, which are those of [`run_indexer`].
    /// * The S3 upload's errors, which are those of [`upload_file_to_s3`].
    async fn finish(
        self,
        local_path: &Path,
        archive_uuid: ArchiveUuid,
        dataset: &DatasetName,
        indexing_task: tokio::task::JoinHandle<anyhow::Result<()>>,
    ) -> anyhow::Result<()> {
        match self {
            Self::Fs { directory } => {
                // yscope-linter: allow(errors-doc-opaque): `indexing_task`'s join error and errors
                indexing_task
                    .await
                    .context("failed to join indexing task")??;
                tokio::fs::rename(local_path, directory.join(archive_uuid.to_string()))
                    .await
                    .with_context(|| format!("failed to publish archive {archive_uuid}"))?;
            }
            Self::S3 {
                client,
                bucket,
                archive_output,
            } => {
                let key = archive_output.dataset_archive_object_key(dataset, &archive_uuid);
                let (publication_result, indexing_result) = tokio::join!(
                    upload_file_to_s3(&client, &bucket, key.as_str(), local_path),
                    indexing_task
                );
                // yscope-linter: allow(errors-doc-opaque): the S3 upload's errors
                publication_result?;
                // yscope-linter: allow(errors-doc-opaque): `indexing_task`'s join error and errors
                indexing_result.context("failed to join indexing task")??;
            }
        }
        Ok(())
    }
}

/// An async finisher for publishing archives.
#[derive(Clone)]
struct ArchiveFinisher {
    destination: Destination,
    indexer_bin: PathBuf,
    database: Database,
    dataset: DatasetName,
}

impl ArchiveFinisher {
    /// Finishes indexing and publication of one archive.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Destination::finish`]'s errors.
    async fn finish(self, local_path: PathBuf, archive_uuid: ArchiveUuid) -> anyhow::Result<()> {
        let index_path = local_path.clone();
        let dataset = self.dataset.clone();
        let indexing_task = tokio::task::spawn_blocking(move || {
            run_indexer(&self.indexer_bin, &self.database, &dataset, &index_path)
        });
        self.destination
            .finish(&local_path, archive_uuid, &self.dataset, indexing_task)
            .await
            .inspect_err(|e| {
                tracing::error!(
                    archive_uuid = % archive_uuid,
                    local_path = % local_path.display(),
                    error = ? e,
                    "Failed to finish archive."
                );
            })
    }
}

/// The stats that clp-s prints for an archive with `--print-archive-stats`.
///
/// NOTE: clp-s emits a superset of these fields per line; unknown fields are ignored.
#[derive(Deserialize)]
struct ArchiveStats {
    // `clp-s --print-archive-stats` names the archive's UUID `id`.
    #[serde(rename = "id")]
    uuid: ArchiveUuid,
    begin_timestamp: i64,
    end_timestamp: i64,
    size: u64,
    uncompressed_size: u64,
}

/// Runs compression and waits for all archive indexing and publication to finish.
///
/// # Returns
///
/// The finished archives' metadata on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`run_clp_s`]'s errors.
///
/// ## Forwarded from values
///
/// * The join error of the next archive finisher to complete, which
///   [`tokio::task::JoinSet::join_next`] waits for when the finisher set is full, if that finisher
///   panics or is cancelled.
/// * That finisher's errors, which are those of [`ArchiveFinisher::finish`].
/// * The first error that [`drain_finishers`] collects from the remaining finishers, if
///   [`run_clp_s`] succeeds.
///
/// The first two leave only through [`run_clp_s`]'s error, as `on_archive`'s errors.
///
/// # Panics
///
/// Panics if a full finisher set unexpectedly has no tasks (should be unreachable).
fn run_compression(
    runtime: &tokio::runtime::Handle,
    clp_s_bin: &Path,
    archive_dir: &Path,
    clp_s_option: &ClpSCompressionOption,
    input: &ClpSInput,
    finisher: &ArchiveFinisher,
) -> anyhow::Result<Vec<NewArchive>> {
    const MAX_FINISHERS: usize = 4;
    let mut archives = Vec::new();
    let mut finishers = tokio::task::JoinSet::new();
    let archive_callback = |archive: NewArchive| {
        if finishers.len() >= MAX_FINISHERS {
            // yscope-linter: allow(errors-doc-opaque): the joined finisher's join error and errors
            runtime
                .block_on(finishers.join_next())
                .expect("a full finisher set must contain a task")
                .context("archive finisher panicked")??;
        }
        finishers.spawn_on(
            finisher
                .clone()
                .finish(archive_dir.join(archive.uuid.to_string()), archive.uuid),
            runtime,
        );
        archives.push(archive);
        Ok(())
    };
    let clp_s_result = run_clp_s(
        clp_s_bin,
        archive_dir,
        clp_s_option,
        input,
        archive_callback,
    );
    let finish_error = drain_finishers(runtime, finishers);
    clp_s_result?;
    if let Some(error) = finish_error {
        // yscope-linter: allow(errors-doc-opaque): the first error `drain_finishers` collects
        return Err(error);
    }
    Ok(archives)
}

/// Builds the `--files-from` list of S3 object URLs for clp-s.
///
/// # Returns
///
/// The newline-terminated list of object URLs, one per object key in `input_source`, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`NonEmptyString::try_from`]'s errors, replaced by a new error, if an object key in
///   `input_source` is empty.
/// * [`generate_s3_url`]'s errors.
fn build_s3_logs_list(input_source: &S3InputSource) -> anyhow::Result<String> {
    let endpoint = input_source
        .endpoint_url
        .as_ref()
        .map(NonEmptyString::as_str);
    let region = input_source
        .region_code
        .as_ref()
        .map(NonEmptyString::as_str);

    let mut list = String::new();
    for object_key in &input_source.object_keys {
        let object_key = NonEmptyString::try_from(object_key.clone())
            .map_err(|_| anyhow::anyhow!("s3 object key must not be empty"))?;
        list.push_str(&generate_s3_url(
            endpoint,
            region,
            &input_source.bucket,
            &object_key,
        )?);
        list.push('\n');
    }
    Ok(list)
}

/// Builds a list of container paths for regular files under the logs-input mount point.
///
/// # Returns
///
/// The newline-separated container paths, one per input file, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if a file entry is not a regular file.
///
/// ## Forwarded from calls
///
/// * [`LogsInputMountPoint::to_container_path`]'s errors.
fn build_fs_logs_list(
    source: &FsInputSource,
    mount_point: &LogsInputMountPoint,
) -> anyhow::Result<String> {
    let mut list = String::new();
    for file in &source.file_paths {
        let path = mount_point.to_container_path(file)?;
        if !Path::new(path.as_str()).is_file() {
            anyhow::bail!("input {} is not a regular file", path.as_str());
        }
        list.push_str(path.as_str());
        list.push('\n');
    }
    Ok(list)
}

/// Waits for all archive finishers, collecting the first execution or join error.
///
/// # Returns
///
/// The first finisher error, or `None` if all finishers succeeded.
fn drain_finishers(
    runtime: &tokio::runtime::Handle,
    mut finishers: tokio::task::JoinSet<anyhow::Result<()>>,
) -> Option<anyhow::Error> {
    runtime.block_on(async {
        let mut first_error: Option<anyhow::Error> = None;
        while let Some(joined) = finishers.join_next().await {
            let result = joined
                .map_err(|e| anyhow::anyhow!("failed to join archive finisher: {e}"))
                .inspect_err(|e| {
                    tracing::error!(
                        error = % e,
                        "Failed to join archive finisher."
                    );
                })
                .and_then(|r| r);
            if let Err(e) = result
                && first_error.is_none()
            {
                first_error = Some(e);
            }
        }
        first_error
    })
}

/// Builds the clp-s command-line arguments for a single-file-archive compression run.
///
/// Converted inputs use local files and the `timestamp` key.
///
/// # Returns
///
/// The ordered clp-s arguments.
fn build_clp_s_args(
    archive_output_dir: &Path,
    input: &ClpSInput,
    clp_s_option: &ClpSCompressionOption,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("c"),
        archive_output_dir.as_os_str().to_os_string(),
        OsString::from("--print-archive-stats"),
        OsString::from("--target-encoded-size"),
        OsString::from(clp_s_option.target_encoded_size.to_string()),
        OsString::from("--compression-level"),
        OsString::from(clp_s_option.compression_level.to_string()),
        OsString::from("--single-file-archive"),
    ];
    match input {
        ClpSInput::FilesFrom(input_list) => {
            if matches!(input_list.auth, InputAuth::S3 { .. }) {
                args.push(OsString::from("--auth"));
                args.push(OsString::from("s3"));
            }
            if let Some(timestamp_key) = &clp_s_option.timestamp_key {
                args.push(OsString::from("--timestamp-key"));
                args.push(OsString::from(timestamp_key));
            }
            args.push(OsString::from("--files-from"));
            args.push(input_list.path.as_os_str().to_os_string());
        }
        ClpSInput::Directory(path) => {
            args.push(OsString::from("--timestamp-key"));
            args.push(OsString::from("timestamp"));
            args.push(path.as_os_str().to_os_string());
        }
    }
    args
}

/// Runs clp-s, invoking `on_archive` for each archive it reports on stdout.
///
/// Attempts to stop and reap the process after a stdout or callback failure. Cleanup failures are
/// logged without replacing the original error.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if clp-s exits with a non-zero status.
///
/// ## Forwarded from calls
///
/// * `on_archive`'s errors.
/// * [`Command::spawn`]'s errors.
/// * [`parse_archive_stats`]'s errors.
/// * [`std::process::Child::wait`]'s errors.
///
/// ## Forwarded from values
///
/// * The line-reading errors of [`std::io::Lines::next`] on clp-s's stdout.
///
/// # Panics
///
/// Panics if clp-s's piped stdout or stderr is unexpectedly absent (should be unreachable).
fn run_clp_s(
    clp_s_bin: &Path,
    archive_dir: &Path,
    clp_s_option: &ClpSCompressionOption,
    input: &ClpSInput,
    mut on_archive: impl FnMut(NewArchive) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let credential_env = match input {
        ClpSInput::FilesFrom(input_list) => input_list.auth.credential_env(),
        ClpSInput::Directory(_) => &[],
    };
    let mut child = Command::new(clp_s_bin)
        .args(build_clp_s_args(archive_dir, input, clp_s_option))
        .envs(credential_env.iter().map(|(key, value)| (*key, value)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn clp-s at {}", clp_s_bin.display()))?;

    let mut stderr = child
        .stderr
        .take()
        .expect("piped stderr should always be present");
    // Drain stderr concurrently so a full pipe cannot block stdout processing.
    let stderr_reader = std::thread::spawn(move || {
        let mut buffer = String::new();
        stderr.read_to_string(&mut buffer).map(|_| buffer)
    });

    let stdout = child
        .stdout
        .take()
        .expect("piped stdout should always be present");
    for line in BufReader::new(stdout).lines() {
        let line = match line.context("failed to read a line from clp-s stdout") {
            Ok(line) => line,
            Err(e) => {
                let stderr = kill_clp_s_and_read_stderr(&mut child, stderr_reader);
                tracing::error!(
                    error = % e,
                    stderr = % stderr,
                    "Failed to read a line from clp-s stdout."
                );
                // yscope-linter: allow(errors-doc-opaque): `e` is a line-reading error of stdout
                return Err(e.context("clp-s output processing failed"));
            }
        };
        if let Err(e) = parse_archive_stats(&line).and_then(&mut on_archive) {
            let stderr = kill_clp_s_and_read_stderr(&mut child, stderr_reader);
            tracing::error!(
                error = % e,
                archive_stats = % line,
                stderr = % stderr,
                "Failed to execute per-archive callback."
            );
            return Err(e.context("clp-s output processing failed"));
        }
    }

    let status = child.wait().context("failed to wait for clp-s to exit")?;
    let stderr = match stderr_reader.join() {
        Ok(Ok(stderr)) => stderr,
        Ok(Err(error)) => {
            tracing::warn!(error = % error, "Failed to read clp-s stderr.");
            format!("failed to read clp-s stderr: {error}")
        }
        Err(_) => {
            tracing::warn!("Clp-s stderr reader panicked.");
            "clp-s stderr reader panicked".to_owned()
        }
    };
    if !status.success() {
        tracing::error!(
            status = status.code(),
            stderr = % stderr,
            "Clp-s exited on failure."
        );
        anyhow::bail!("clp-s exited with {status}");
    }
    Ok(())
}

/// Attempts to stop and reap clp-s, logging failures, then collects captured stderr.
///
/// # Returns
///
/// The captured stderr, or a diagnostic if reading it fails or its reader panics.
fn kill_clp_s_and_read_stderr(
    child: &mut std::process::Child,
    stderr_reader: std::thread::JoinHandle<std::io::Result<String>>,
) -> String {
    if let Err(error) = child.kill() {
        tracing::warn!(error = % error, "Failed to kill clp-s during cleanup.");
    }
    if let Err(error) = child.wait() {
        tracing::warn!(error = % error, "Failed to reap clp-s during cleanup.");
    }
    match stderr_reader.join() {
        Ok(Ok(stderr)) => stderr,
        Ok(Err(error)) => {
            tracing::warn!(error = % error, "Failed to read clp-s stderr.");
            format!("failed to read clp-s stderr: {error}")
        }
        Err(_) => {
            tracing::warn!("Clp-s stderr reader panicked.");
            "clp-s stderr reader panicked".to_owned()
        }
    }
}

/// Parses a single clp-s `--print-archive-stats` stdout line into a [`NewArchive`].
///
/// # Returns
///
/// The parsed [`NewArchive`] on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`serde_json::from_str`]'s errors.
/// * [`ArchiveTimestampRange::new`]'s errors.
fn parse_archive_stats(line: &str) -> anyhow::Result<NewArchive> {
    let stats: ArchiveStats = serde_json::from_str(line)
        .with_context(|| format!("failed to parse clp-s archive stats: {line}"))?;
    let timestamp_range = ArchiveTimestampRange::new(stats.begin_timestamp, stats.end_timestamp)
        .with_context(|| format!("invalid timestamp range in clp-s archive stats: {line}"))?;
    Ok(NewArchive {
        uuid: stats.uuid,
        timestamp_range,
        num_uncompressed_bytes: stats.uncompressed_size,
        num_compressed_bytes: stats.size,
    })
}

/// Builds the log-converter command-line arguments for converting unstructured logs.
///
/// # Returns
///
/// The ordered log-converter arguments.
fn build_log_converter_args(output_dir: &Path, input_list: &InputList) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--output-dir"),
        output_dir.as_os_str().to_os_string(),
        OsString::from("--inputs-from"),
        input_list.path.as_os_str().to_os_string(),
    ];
    if matches!(input_list.auth, InputAuth::S3 { .. }) {
        args.push(OsString::from("--auth"));
        args.push(OsString::from("s3"));
    }
    args
}

/// Converts the listed unstructured logs into local kv-ir files.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if log-converter exits with a non-zero status.
///
/// ## Forwarded from calls
///
/// * [`Command::spawn`]'s errors.
/// * [`std::process::Child::wait`]'s errors.
///
/// # Panics
///
/// Panics if log-converter's piped stderr is unexpectedly absent (should be unreachable).
fn run_log_converter(
    log_converter_bin: &Path,
    output_dir: &Path,
    input_list: &InputList,
) -> anyhow::Result<()> {
    let mut child = Command::new(log_converter_bin)
        .args(build_log_converter_args(output_dir, input_list))
        .envs(
            input_list
                .auth
                .credential_env()
                .iter()
                .map(|(key, value)| (*key, value)),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "failed to spawn log-converter at {}",
                log_converter_bin.display()
            )
        })?;

    let mut stderr = child
        .stderr
        .take()
        .expect("piped stderr should always be present");

    let mut captured_stderr = String::new();
    if let Err(error) = stderr.read_to_string(&mut captured_stderr) {
        tracing::warn!(error = % error, "Failed to read log-converter stderr.");
        captured_stderr = format!("failed to read log-converter stderr: {error}");
    }

    let status = child
        .wait()
        .context("failed to wait for log-converter to exit")
        .inspect_err(|e| {
            tracing::error!(
                error = % e,
                stderr = % captured_stderr,
                "Failed to wait for log-converter."
            );
        })?;
    if !status.success() {
        tracing::error!(
            status = status.code(),
            stderr = % captured_stderr,
            "Log-converter exited on failure."
        );
        anyhow::bail!("log-converter exited with {status}");
    }
    Ok(())
}

/// Builds the `indexer` command-line arguments for indexing one archive.
///
/// # Returns
///
/// The ordered `indexer` arguments.
fn build_indexer_args(
    database: &Database,
    dataset: &DatasetName,
    archive_path: &Path,
) -> Vec<OsString> {
    vec![
        OsString::from("--db-type"),
        // NOTE: clp-core's indexer only supports MySQL, regardless of the configured DB engine.
        OsString::from("mysql"),
        OsString::from("--db-host"),
        OsString::from(&database.host),
        OsString::from("--db-port"),
        OsString::from(database.port.to_string()),
        OsString::from("--db-name"),
        OsString::from(&database.names.clp),
        OsString::from("--db-table-prefix"),
        OsString::from(&database.table_prefix),
        OsString::from(dataset.as_str()),
        archive_path.as_os_str().to_os_string(),
    ]
}

/// Runs the `indexer` on one archive, blocking until it exits.
///
/// # Returns
///
/// `()` on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the indexer exits with a non-zero status.
///
/// ## Forwarded from calls
///
/// * [`Command::status`]'s errors.
fn run_indexer(
    indexer_bin: &Path,
    database: &Database,
    dataset: &DatasetName,
    archive_path: &Path,
) -> anyhow::Result<()> {
    let status = Command::new(indexer_bin)
        .args(build_indexer_args(database, dataset, archive_path))
        .status()
        .with_context(|| format!("failed to spawn indexer at {}", indexer_bin.display()))?;
    if !status.success() {
        tracing::error!(
            status = status.code(),
            archive_path = % archive_path.display(),
            "Indexer exited on failure."
        );
        anyhow::bail!(
            "indexer exited with {status} for archive {}",
            archive_path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Tests for input preparation, compression arguments, and subprocess errors.

    use std::ffi::OsString;
    use std::path::Path;
    use std::path::PathBuf;

    use clp_rust_utils::archive::ArchiveTimestampRange;
    use clp_rust_utils::archive::NewArchive;
    use clp_rust_utils::clp_config::AwsAuthentication;
    use clp_rust_utils::clp_config::package::config::FsIngestion;
    use clp_rust_utils::clp_config::package::config::LogsInput;
    use clp_rust_utils::clp_config::package::config::Package;
    use clp_rust_utils::clp_config::package::config::SpiderTaskExecutorConfig;
    use clp_rust_utils::clp_config::package::config::StorageEngine;
    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::logs_input::LogsInputMountPoint;
    use clp_rust_utils::logs_input::LogsInputPath;
    use clp_rust_utils::task_io::compression::ClpSCompressionOption;
    use clp_rust_utils::task_io::compression::FsInputSource;
    use clp_rust_utils::task_io::compression::S3InputSource;
    use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
    use non_empty_string::NonEmptyString;
    use spider_core::types::id::JobId;
    use spider_tdl::TaskContextBuilder;

    use super::ClpSInput;
    use super::Destination;
    use super::InputAuth;
    use super::InputList;
    use super::PreparedSource;
    use super::Source;
    use super::TmpFileDeleter;
    use super::build_clp_s_args;
    use super::build_fs_logs_list;
    use super::build_indexer_args;
    use super::build_log_converter_args;
    use super::build_s3_logs_list;
    use super::compress;
    use super::parse_archive_stats;

    const BASE_OPTION: ClpSCompressionOption = ClpSCompressionOption {
        target_encoded_size: 268_435_456,
        compression_level: 3,
        timestamp_key: None,
        unstructured: false,
    };

    const ARCHIVE_STATS: &str = concat!(
        r#"{"id":"018e90e5-8b2a-4a61-a2fc-cac799936caf","begin_timestamp":1000,"#,
        r#""end_timestamp":2000,"uncompressed_size":4096,"size":512,"range_index":[],"#,
        r#""is_split":false}"#,
    );

    struct FsFixture {
        root: PathBuf,
        _cleanup: TmpFileDeleter,
        mount_point: LogsInputMountPoint,
    }

    impl FsFixture {
        /// Creates a temporary input root that is removed when the fixture is dropped.
        ///
        /// # Returns
        ///
        /// The temporary fixture.
        ///
        /// # Panics
        ///
        /// Panics if the temporary root cannot be created, represented as UTF-8, or resolved.
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("clp-worker-input-{}", JobId::random()));
            std::fs::create_dir(&root).expect("temporary input root should be created");
            let mut cleanup = TmpFileDeleter::new();
            cleanup.add(root.clone());
            let mount_point = LogsInputMountPoint::resolve(
                NonEmptyString::new(root.to_str().expect("test root is UTF-8").to_owned())
                    .expect("test root is nonempty"),
            )
            .expect("test mount should resolve");
            Self {
                mount_point,
                root: root
                    .canonicalize()
                    .expect("temporary input root should resolve"),
                _cleanup: cleanup,
            }
        }

        /// # Returns
        ///
        /// A CLP-S worker configuration with a host-side input path unavailable to the worker.
        fn config() -> SpiderTaskExecutorConfig {
            SpiderTaskExecutorConfig {
                package: Package {
                    storage_engine: StorageEngine::ClpS,
                },
                logs_input: LogsInput::Fs {
                    config: FsIngestion {
                        directory: "/host-only/input/path".to_owned(),
                    },
                },
                ..SpiderTaskExecutorConfig::default()
            }
        }
    }

    #[test]
    fn s3_empty_manifest_is_rejected() {
        let source = S3InputSource {
            endpoint_url: None,
            region_code: None,
            bucket: NonEmptyString::from_static_str("logs"),
            aws_authentication: AwsAuthentication::Default,
            object_keys: vec![],
        };
        let (task_context, _child_job_submission_handle) = TaskContextBuilder::index(0)
            .build()
            .expect("a task context without graph outputs should be built");
        let error = compress(
            &task_context,
            &FsFixture::config(),
            &BASE_OPTION,
            DatasetName::default(),
            source,
        )
        .expect_err("empty input must fail before runtime or output setup");
        assert_eq!(
            error.to_string(),
            "compression source must contain at least one input"
        );
    }

    #[test]
    fn s3_preparation_preserves_urls_credentials_and_auth() {
        use clp_rust_utils::clp_config::AwsCredentials;

        crate::common::init_runtime().expect("test runtime should initialize");
        let fixture = FsFixture::new();
        let config = FsFixture::config();
        let source = S3InputSource {
            endpoint_url: Some(NonEmptyString::from_static_str("http://localhost:4566")),
            region_code: None,
            bucket: NonEmptyString::from_static_str("logs"),
            aws_authentication: AwsAuthentication::Credentials {
                credentials: AwsCredentials {
                    access_key_id: "test-access-key".to_owned(),
                    secret_access_key: "test-secret-key".to_owned(),
                    session_token: None,
                },
            },
            object_keys: vec!["input.json".to_owned()],
        };
        let prepared_source = source.prepare().expect("valid source should be prepared");
        let list_path = fixture.root.join("s3-list.txt");
        let mut cleanup = TmpFileDeleter::new();
        let input_list = InputList::new(list_path.clone(), prepared_source, &mut cleanup)
            .expect("input list should be written");
        assert_eq!(
            std::fs::read_to_string(&list_path).expect("input list should be readable"),
            "http://localhost:4566/logs/input.json\n"
        );
        let (task_context, _child_job_submission_handle) = TaskContextBuilder::index(0)
            .build()
            .expect("a task context without graph outputs should be built");
        let clp_s_input = ClpSInput::new(
            &task_context,
            &fixture.root,
            &config,
            &BASE_OPTION,
            input_list,
            &mut cleanup,
        )
        .expect("structured compressor input should be prepared");
        let ClpSInput::FilesFrom(input_list) = &clp_s_input else {
            panic!("structured compressor input should read the original list");
        };
        assert_eq!(
            input_list.auth.credential_env(),
            vec![
                ("AWS_ACCESS_KEY_ID", "test-access-key".to_owned()),
                ("AWS_SECRET_ACCESS_KEY", "test-secret-key".to_owned()),
            ]
        );
        let args = build_clp_s_args(Path::new("/archives"), &clp_s_input, &BASE_OPTION);
        assert!(
            args.windows(2)
                .any(|pair| pair == [OsString::from("--auth"), OsString::from("s3")])
        );
    }

    #[test]
    fn build_s3_logs_list_default_endpoint() {
        let input_source = S3InputSource {
            endpoint_url: None,
            region_code: Some(
                NonEmptyString::try_from("us-east-1".to_string())
                    .expect("region code is non-empty"),
            ),
            bucket: NonEmptyString::try_from("logs".to_string()).expect("bucket is non-empty"),
            aws_authentication: AwsAuthentication::Default,
            object_keys: vec!["a/b.json".to_string(), "c/d.json".to_string()],
        };

        assert_eq!(
            build_s3_logs_list(&input_source).expect("valid object keys should produce an S3 list"),
            "https://logs.s3.us-east-1.amazonaws.com/a/b.json\n\
             https://logs.s3.us-east-1.amazonaws.com/c/d.json\n"
        );
    }

    #[test]
    fn build_clp_s_args_structured_with_timestamp_key() {
        let clp_s_option = ClpSCompressionOption {
            timestamp_key: Some("ts".to_string()),
            ..BASE_OPTION
        };

        assert_eq!(
            build_clp_s_args(
                Path::new("/archives"),
                &ClpSInput::FilesFrom(InputList {
                    path: PathBuf::from("/tmp/log-paths.txt"),
                    auth: InputAuth::S3 {
                        credential_env: vec![],
                    },
                }),
                &clp_s_option,
            ),
            vec![
                OsString::from("c"),
                OsString::from("/archives"),
                OsString::from("--print-archive-stats"),
                OsString::from("--target-encoded-size"),
                OsString::from(BASE_OPTION.target_encoded_size.to_string()),
                OsString::from("--compression-level"),
                OsString::from(BASE_OPTION.compression_level.to_string()),
                OsString::from("--single-file-archive"),
                OsString::from("--auth"),
                OsString::from("s3"),
                OsString::from("--timestamp-key"),
                OsString::from("ts"),
                OsString::from("--files-from"),
                OsString::from("/tmp/log-paths.txt"),
            ]
        );
    }

    #[test]
    fn build_clp_s_args_structured_without_timestamp_key() {
        let clp_s_option = BASE_OPTION;

        assert_eq!(
            build_clp_s_args(
                Path::new("/archives"),
                &ClpSInput::FilesFrom(InputList {
                    path: PathBuf::from("/tmp/log-paths.txt"),
                    auth: InputAuth::S3 {
                        credential_env: vec![],
                    },
                }),
                &clp_s_option,
            ),
            vec![
                OsString::from("c"),
                OsString::from("/archives"),
                OsString::from("--print-archive-stats"),
                OsString::from("--target-encoded-size"),
                OsString::from(BASE_OPTION.target_encoded_size.to_string()),
                OsString::from("--compression-level"),
                OsString::from(BASE_OPTION.compression_level.to_string()),
                OsString::from("--single-file-archive"),
                OsString::from("--auth"),
                OsString::from("s3"),
                OsString::from("--files-from"),
                OsString::from("/tmp/log-paths.txt"),
            ]
        );
    }

    #[test]
    fn build_log_converter_args_expected_order() {
        assert_eq!(
            build_log_converter_args(
                Path::new("/tmp/converted"),
                &InputList {
                    path: PathBuf::from("/tmp/log-paths.txt"),
                    auth: InputAuth::S3 {
                        credential_env: vec![],
                    },
                }
            ),
            vec![
                OsString::from("--output-dir"),
                OsString::from("/tmp/converted"),
                OsString::from("--inputs-from"),
                OsString::from("/tmp/log-paths.txt"),
                OsString::from("--auth"),
                OsString::from("s3"),
            ]
        );
    }

    #[test]
    fn fs_logs_list_includes_zero_byte_files() {
        let fixture = FsFixture::new();
        let file = fixture.root.join("empty.json");
        std::fs::write(&file, []).expect("test input file should be created");
        let source = FsInputSource {
            file_paths: vec![
                LogsInputPath::try_from("/empty.json".to_owned())
                    .expect("test input path should be valid"),
            ],
        };
        let config = FsFixture::config();
        let logs_list = build_fs_logs_list(&source, &fixture.mount_point)
            .expect("valid source should be prepared");
        assert!(
            !logs_list.is_empty(),
            "a zero-byte file still requires compression"
        );
        let prepared_source = PreparedSource {
            logs_list,
            auth: InputAuth::None,
        };
        let list_path = fixture.root.join("input-list.txt");
        let mut cleanup = TmpFileDeleter::new();
        let input_list = InputList::new(list_path.clone(), prepared_source, &mut cleanup)
            .expect("input list should be written");
        assert_eq!(
            std::fs::read_to_string(&list_path).expect("input list should be readable"),
            format!("{}\n", file.display())
        );
        let (task_context, _child_job_submission_handle) = TaskContextBuilder::index(0)
            .build()
            .expect("a task context without graph outputs should be built");
        let clp_s_input = ClpSInput::new(
            &task_context,
            &fixture.root,
            &config,
            &BASE_OPTION,
            input_list,
            &mut cleanup,
        )
        .expect("structured compressor input should be prepared");
        let ClpSInput::FilesFrom(input_list) = &clp_s_input else {
            panic!("structured compressor input should read the original list");
        };
        assert_eq!(input_list.auth.credential_env(), vec![]);
        let args = build_clp_s_args(Path::new("/archives"), &clp_s_input, &BASE_OPTION);
        assert!(!args.contains(&OsString::from("--auth")));
        assert!(args.ends_with(&[
            OsString::from("--files-from"),
            list_path.as_os_str().to_owned()
        ]));
        drop(cleanup);
        assert!(!list_path.exists());
        assert!(file.exists());
    }

    #[test]
    fn fs_list_rejects_directory_in_place_of_file() {
        let fixture = FsFixture::new();
        let source = FsInputSource {
            file_paths: vec![
                LogsInputPath::try_from("/".to_owned()).expect("mount root path should be valid"),
            ],
        };
        let error = build_fs_logs_list(&source, &fixture.mount_point)
            .expect_err("a directory must not be recursively compressed");
        assert!(error.to_string().contains("not a regular file"));
    }

    #[test]
    fn fs_empty_manifest_is_rejected() {
        let source = FsInputSource { file_paths: vec![] };
        let (task_context, _child_job_submission_handle) = TaskContextBuilder::index(0)
            .build()
            .expect("a task context without graph outputs should be built");
        let error = compress(
            &task_context,
            &FsFixture::config(),
            &BASE_OPTION,
            DatasetName::default(),
            source,
        )
        .expect_err("empty input must fail before mount or output setup");
        assert_eq!(
            error.to_string(),
            "compression source must contain at least one input"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fs_list_rejects_special_files() {
        let fixture = FsFixture::new();
        let socket = fixture.root.join("socket");
        let _listener =
            std::os::unix::net::UnixListener::bind(&socket).expect("test socket should be created");
        let source = FsInputSource {
            file_paths: vec![
                LogsInputPath::try_from("/socket".to_owned())
                    .expect("test socket path should be valid"),
            ],
        };
        let error = build_fs_logs_list(&source, &fixture.mount_point)
            .expect_err("a socket must not be accepted as a regular file");
        assert!(error.to_string().contains("not a regular file"));
    }

    #[test]
    fn fs_arguments_use_explicit_lists_without_s3_auth() {
        let input_list = PathBuf::from("/tmp/local-files.txt");
        let args = build_clp_s_args(
            Path::new("/archives"),
            &ClpSInput::FilesFrom(InputList {
                path: input_list.clone(),
                auth: InputAuth::None,
            }),
            &ClpSCompressionOption {
                timestamp_key: Some("ts".to_owned()),
                ..BASE_OPTION
            },
        );
        assert_eq!(
            args,
            vec![
                OsString::from("c"),
                OsString::from("/archives"),
                OsString::from("--print-archive-stats"),
                OsString::from("--target-encoded-size"),
                OsString::from(BASE_OPTION.target_encoded_size.to_string()),
                OsString::from("--compression-level"),
                OsString::from(BASE_OPTION.compression_level.to_string()),
                OsString::from("--single-file-archive"),
                OsString::from("--timestamp-key"),
                OsString::from("ts"),
                OsString::from("--files-from"),
                OsString::from("/tmp/local-files.txt")
            ]
        );
        let input_list = InputList {
            path: input_list,
            auth: InputAuth::None,
        };
        assert_eq!(
            build_log_converter_args(Path::new("/tmp/converted"), &input_list),
            vec![
                "--output-dir",
                "/tmp/converted",
                "--inputs-from",
                "/tmp/local-files.txt"
            ]
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn fs_converter_failure_is_returned() {
        let error = super::run_log_converter(
            Path::new("/bin/false"),
            Path::new("/unused/output"),
            &InputList {
                path: PathBuf::from("/unused/inputs"),
                auth: InputAuth::None,
            },
        )
        .expect_err("a failed converter must fail the compression task");
        assert!(error.to_string().contains("log-converter exited with"));
    }

    #[test]
    fn compression_rejects_non_clp_s_engine_even_for_file_free_input() {
        let config = SpiderTaskExecutorConfig {
            package: Package {
                storage_engine: StorageEngine::Clp,
            },
            ..SpiderTaskExecutorConfig::default()
        };
        let (task_context, _child_job_submission_handle) = TaskContextBuilder::index(0)
            .build()
            .expect("a task context without graph outputs should be built");
        let error = compress(
            &task_context,
            &config,
            &BASE_OPTION,
            DatasetName::default(),
            FsInputSource { file_paths: vec![] },
        )
        .expect_err("unsupported engine must be rejected before input processing");
        assert!(error.to_string().contains("clp-s"));
    }

    #[test]
    fn build_clp_s_args_unstructured_uses_directory_and_no_s3_auth() {
        let clp_s_option = ClpSCompressionOption {
            timestamp_key: Some("ignored".to_string()),
            unstructured: true,
            ..BASE_OPTION
        };

        let expected = vec![
            OsString::from("c"),
            OsString::from("/archives"),
            OsString::from("--print-archive-stats"),
            OsString::from("--target-encoded-size"),
            OsString::from(BASE_OPTION.target_encoded_size.to_string()),
            OsString::from("--compression-level"),
            OsString::from(BASE_OPTION.compression_level.to_string()),
            OsString::from("--single-file-archive"),
            OsString::from("--timestamp-key"),
            OsString::from("timestamp"),
            OsString::from("/tmp/converted"),
        ];
        assert_eq!(
            build_clp_s_args(
                Path::new("/archives"),
                &ClpSInput::Directory(PathBuf::from("/tmp/converted")),
                &clp_s_option,
            ),
            expected
        );
    }

    #[tokio::test]
    async fn filesystem_publication_survives_staging_cleanup() {
        let fixture = FsFixture::new();
        let staging = fixture.root.join("staging");
        std::fs::create_dir(&staging).expect("archive staging should be created");
        let archive_uuid: clp_rust_utils::archive::ArchiveUuid =
            "d545842b-f959-4f2f-9c12-206b107c6713"
                .parse()
                .expect("test archive UUID should be valid");
        let staged_archive = staging.join(archive_uuid.to_string());
        std::fs::write(&staged_archive, b"archive contents")
            .expect("test archive should be written");
        std::fs::write(staging.join("unfinished"), b"partial archive")
            .expect("partial archive should be written");
        let mut cleanup = TmpFileDeleter::new();
        cleanup.add(staging.clone());
        super::Destination::finish(
            Destination::Fs {
                directory: fixture.root.clone(),
            },
            &staged_archive,
            archive_uuid,
            &DatasetName::default(),
            tokio::spawn(async { Ok(()) }),
        )
        .await
        .expect("indexed archive should be published");
        drop(cleanup);
        assert!(!staging.exists());
        assert_eq!(
            std::fs::read(fixture.root.join(archive_uuid.to_string()))
                .expect("published archive should survive scratch cleanup"),
            b"archive contents",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn filesystem_publication_requires_successful_indexing() {
        let fixture = FsFixture::new();
        let staging = fixture.root.join("staging");
        std::fs::create_dir(&staging).expect("archive staging should be created");
        let archive_uuid: clp_rust_utils::archive::ArchiveUuid =
            "d545842b-f959-4f2f-9c12-206b107c6713"
                .parse()
                .expect("test archive UUID should be valid");
        let staged_archive = staging.join(archive_uuid.to_string());
        std::fs::write(&staged_archive, b"archive contents")
            .expect("test archive should be written");
        let error = super::ArchiveFinisher {
            destination: Destination::Fs {
                directory: fixture.root.clone(),
            },
            indexer_bin: PathBuf::from("/bin/false"),
            database: super::Database::default(),
            dataset: DatasetName::default(),
        }
        .finish(staged_archive.clone(), archive_uuid)
        .await
        .expect_err("failed indexing must prevent filesystem publication");
        assert!(error.to_string().contains("indexer exited with"));
        assert!(staged_archive.is_file());
        assert!(!fixture.root.join(archive_uuid.to_string()).exists());
    }

    #[test]
    fn parse_archive_stats_reports_invalid_line() {
        let error = parse_archive_stats("not json").expect_err("malformed stats must fail");
        assert_eq!(
            error.to_string(),
            "failed to parse clp-s archive stats: not json"
        );
    }

    #[test]
    fn parse_archive_stats_converts_stats_into_new_archive() -> anyhow::Result<()> {
        assert_eq!(
            parse_archive_stats(ARCHIVE_STATS)?,
            NewArchive {
                uuid: "018e90e5-8b2a-4a61-a2fc-cac799936caf".parse()?,
                timestamp_range: ArchiveTimestampRange::new(1000, 2000)?,
                num_uncompressed_bytes: 4096,
                num_compressed_bytes: 512,
            }
        );
        Ok(())
    }

    #[test]
    fn parse_archive_stats_maps_zero_timestamps_to_range_without_timestamps() -> anyhow::Result<()>
    {
        let mut stats: serde_json::Value = serde_json::from_str(ARCHIVE_STATS)?;
        stats["begin_timestamp"] = 0.into();
        stats["end_timestamp"] = 0.into();
        assert_eq!(
            parse_archive_stats(&stats.to_string())?.timestamp_range,
            ArchiveTimestampRange::WITHOUT_TIMESTAMPS
        );
        Ok(())
    }

    #[test]
    fn parse_archive_stats_rejects_begin_after_end() -> anyhow::Result<()> {
        let mut stats: serde_json::Value = serde_json::from_str(ARCHIVE_STATS)?;
        stats["begin_timestamp"] = 2001.into();
        let line = stats.to_string();
        let error = parse_archive_stats(&line).expect_err("a begin after the end must fail");
        assert_eq!(
            error.to_string(),
            format!("invalid timestamp range in clp-s archive stats: {line}")
        );
        Ok(())
    }

    #[test]
    fn parse_archive_stats_rejects_negative_sizes() -> anyhow::Result<()> {
        for field in ["size", "uncompressed_size"] {
            let mut stats: serde_json::Value = serde_json::from_str(ARCHIVE_STATS)?;
            stats[field] = (-1).into();
            let line = stats.to_string();
            let error = parse_archive_stats(&line).expect_err("a negative size must fail");
            assert_eq!(
                error.to_string(),
                format!("failed to parse clp-s archive stats: {line}")
            );
        }
        Ok(())
    }

    #[test]
    fn build_indexer_args_uses_mysql_and_expected_order() {
        use clp_rust_utils::clp_config::package::config::ClpDbNames;
        use clp_rust_utils::clp_config::package::config::Database;

        let database = Database {
            host: "db-host".to_string(),
            port: 3306,
            names: ClpDbNames {
                clp: "clp-db".to_string(),
            },
            table_prefix: "clp_".to_string(),
        };

        assert_eq!(
            build_indexer_args(
                &database,
                &DatasetName::default(),
                Path::new("/archives/abc")
            ),
            vec![
                OsString::from("--db-type"),
                OsString::from("mysql"),
                OsString::from("--db-host"),
                OsString::from("db-host"),
                OsString::from("--db-port"),
                OsString::from("3306"),
                OsString::from("--db-name"),
                OsString::from("clp-db"),
                OsString::from("--db-table-prefix"),
                OsString::from("clp_"),
                OsString::from("default"),
                OsString::from("/archives/abc"),
            ]
        );
    }
}
