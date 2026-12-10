use std::num::NonZeroU16;
use std::num::NonZeroU32;
use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::path::Path;
use std::path::PathBuf;

use non_empty_string::NonEmptyString;
use serde::Deserialize;

use crate::clp_config::AwsAuthentication;
use crate::clp_config::S3Config;
use crate::dataset::DatasetName;
use crate::types::ArchiveUuid;
use crate::types::non_empty_string::ExpectedNonEmpty;

/// Mirror of `clp_py_utils.clp_config.CLP_METADATA_TABLE_PREFIX`. Must be kept in sync.
pub const CLP_METADATA_TABLE_PREFIX: &str = "clp_";

/// The directory where the package mounts the logs input in its containers.
pub const LOGS_INPUT_MOUNT_POINT: &str = "/mnt/logs";

/// Mirror of `clp_py_utils.clp_config.ClpConfig`.
///
/// # NOTE
///
/// * This type is partially defined: unused fields are omitted and discarded through
///   deserialization.
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct Config {
    pub package: Package,
    pub database: Database,
    pub results_cache: ResultsCache,
    pub api_server: Option<ApiServer>,
    pub log_ingestor: Option<LogIngestor>,
    pub logs_directory: String,
    pub stream_output: StreamOutput,
    pub logs_input: LogsInput,
    pub archive_output: ArchiveOutput,
    pub telemetry: Telemetry,
    pub spider: Option<Spider>,
    pub compression_coordinator: Option<CompressionCoordinator>,
    pub query_coordinator: Option<QueryCoordinator>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            package: Package::default(),
            database: Database::default(),
            results_cache: ResultsCache::default(),
            api_server: None,
            log_ingestor: None,
            logs_directory: "var/log".to_owned(),
            stream_output: StreamOutput::default(),
            logs_input: LogsInput::Fs {
                config: FsIngestion::default(),
            },
            archive_output: ArchiveOutput::default(),
            telemetry: Telemetry::default(),
            spider: Some(Spider::default()),
            compression_coordinator: Some(CompressionCoordinator::default()),
            query_coordinator: Some(QueryCoordinator::default()),
        }
    }
}

/// Configuration for the Spider task executor.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct SpiderTaskExecutorConfig {
    pub package: Package,
    pub logs_input: LogsInput,
    pub archive_output: ArchiveOutput,
    pub stream_output: StreamOutput,
    pub tmp_directory: String,
    pub database: Database,
    pub results_cache: ResultsCache,
}

impl SpiderTaskExecutorConfig {
    /// Resolves `tmp_directory` against `clp_home`.
    ///
    /// # Returns
    ///
    /// `tmp_directory` unchanged if it is already absolute; otherwise, it is joined with
    /// `clp_home`.
    #[must_use]
    pub fn abs_tmp_directory(&self, clp_home: &Path) -> PathBuf {
        make_config_path_absolute(clp_home, &self.tmp_directory)
    }

    /// Resolves the archive-output storage's local directory against `clp_home`.
    ///
    /// # Returns
    ///
    /// The storage's local directory (`directory` for `Fs`, `staging_directory` for `S3`) unchanged
    /// if it is already absolute; otherwise, it is joined with `clp_home`.
    #[must_use]
    pub fn abs_archive_output_staging(&self, clp_home: &Path) -> PathBuf {
        let directory = match &self.archive_output.storage {
            ArchiveOutputStorage::Fs { directory } => directory,
            ArchiveOutputStorage::S3 {
                staging_directory, ..
            } => staging_directory,
        };
        make_config_path_absolute(clp_home, directory)
    }

    /// Resolves the stream-output storage's local directory against `clp_home`.
    ///
    /// # Returns
    ///
    /// The storage's local directory (`directory` for `Fs`, `staging_directory` for `S3`) unchanged
    /// if it is already absolute; otherwise, it is joined with `clp_home`.
    #[must_use]
    pub fn abs_stream_output_staging(&self, clp_home: &Path) -> PathBuf {
        let directory = match &self.stream_output.storage {
            StreamOutputStorage::Fs { directory } => directory,
            StreamOutputStorage::S3 {
                staging_directory, ..
            } => staging_directory,
        };
        make_config_path_absolute(clp_home, directory)
    }

    /// Derives the archive storage directory for a dataset.
    ///
    /// # Returns
    ///
    /// The filesystem directory resolved against `clp_home`, or the S3 key prefix, joined with
    /// `dataset`.
    #[must_use]
    pub fn dataset_archive_storage_directory(
        &self,
        clp_home: &Path,
        dataset: &DatasetName,
    ) -> String {
        self.archive_output
            .abs_dataset_archive_storage_directory(clp_home, dataset)
    }
}

impl Default for SpiderTaskExecutorConfig {
    fn default() -> Self {
        Self {
            package: Package::default(),
            logs_input: LogsInput::Fs {
                config: FsIngestion::default(),
            },
            database: Database::default(),
            results_cache: ResultsCache::default(),
            archive_output: ArchiveOutput::default(),
            stream_output: StreamOutput::default(),
            tmp_directory: "var/tmp".to_owned(),
        }
    }
}

/// Database names for CLP components.
///
/// # NOTE
///
///
/// This struct mirrors all allowed DB names from `clp_py_utils.clp_config.ClpDbNameType`. Instead
/// of storing them in a map, we use a struct to ensure all expected names are always present and
/// reject all unknown fields.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClpDbNames {
    pub clp: String,
}

impl Default for ClpDbNames {
    fn default() -> Self {
        Self {
            clp: "clp-db".to_owned(),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.Database`.
///
/// # NOTE
///
/// * This type is partially defined: unused fields are omitted and discarded through
///   deserialization.
/// * The default values must be kept in sync with the Python definition.
/// * `table_prefix` is fixed to [`CLP_METADATA_TABLE_PREFIX`] and is excluded from
///   (de)serialization.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct Database {
    pub host: String,
    pub port: u16,
    pub names: ClpDbNames,

    #[serde(skip)]
    pub table_prefix: String,
}

impl Database {
    /// # Returns
    ///
    /// The archives table name (`<prefix><dataset>_archives`).
    #[must_use]
    pub fn archives_table_name(&self, dataset: &DatasetName) -> String {
        format!("{}{dataset}_archives", self.table_prefix)
    }

    /// # Returns
    ///
    /// The column-metadata table name (`<prefix><dataset>_column_metadata`).
    #[must_use]
    pub fn column_metadata_table_name(&self, dataset: &DatasetName) -> String {
        format!("{}{dataset}_column_metadata", self.table_prefix)
    }

    /// # Returns
    ///
    /// The datasets table name `<prefix>datasets`.
    #[must_use]
    pub fn datasets_table_name(&self) -> String {
        format!("{}datasets", self.table_prefix)
    }

    /// # Returns
    ///
    /// The files table name (`<prefix><dataset>_files`).
    #[must_use]
    pub fn files_table_name(&self, dataset: &DatasetName) -> String {
        format!("{}{dataset}_files", self.table_prefix)
    }

    /// # Returns
    ///
    /// The names of the shared clp-s metadata tables, using this config's table prefix.
    #[must_use]
    pub fn metadata_tables(&self) -> MetadataTables {
        MetadataTables {
            datasets: format!("{}datasets", self.table_prefix),
            archives: format!("{}archives", self.table_prefix),
            long_span_archives: format!("{}long_span_archives", self.table_prefix),
            column_metadata: format!("{}column_metadata", self.table_prefix),
        }
    }

    /// # Returns
    ///
    /// The archives table name without a dataset (`<prefix>archives`), used by the CLP storage
    /// engine.
    #[must_use]
    pub fn unscoped_archives_table_name(&self) -> String {
        format!("{}archives", self.table_prefix)
    }

    /// # Returns
    ///
    /// The files table name without a dataset (`<prefix>files`), used by the CLP storage engine.
    #[must_use]
    pub fn unscoped_files_table_name(&self) -> String {
        format!("{}files", self.table_prefix)
    }
}

impl Default for Database {
    fn default() -> Self {
        Self {
            host: "localhost".to_owned(),
            port: 3306,
            names: ClpDbNames::default(),
            table_prefix: CLP_METADATA_TABLE_PREFIX.to_owned(),
        }
    }
}

/// The clp-s metadata tables that every dataset shares, identified by their names.
#[derive(Debug)]
pub struct MetadataTables {
    datasets: String,
    archives: String,
    long_span_archives: String,
    column_metadata: String,
}

impl MetadataTables {
    /// # Returns
    ///
    /// The name of the datasets table (`<prefix>datasets`).
    #[must_use]
    pub const fn datasets(&self) -> &str {
        self.datasets.as_str()
    }

    /// # Returns
    ///
    /// The name of the archives table (`<prefix>archives`).
    #[must_use]
    pub const fn archives(&self) -> &str {
        self.archives.as_str()
    }

    /// # Returns
    ///
    /// The name of the long-span archives table (`<prefix>long_span_archives`).
    #[must_use]
    pub const fn long_span_archives(&self) -> &str {
        self.long_span_archives.as_str()
    }

    /// # Returns
    ///
    /// The name of the column metadata table (`<prefix>column_metadata`).
    #[must_use]
    pub const fn column_metadata(&self) -> &str {
        self.column_metadata.as_str()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct ApiServer {
    pub host: String,
    pub port: u16,
    pub query_job_polling: QueryJobPollingConfig,
    pub stream_file_extraction_timeout_secs: NonZeroU64,

    /// The listener that the tasks of streaming queries' jobs stream their results to.
    pub query_result_listener: QueryResultListener,
}

impl Default for ApiServer {
    fn default() -> Self {
        Self {
            host: "localhost".to_owned(),
            port: 3001,
            query_job_polling: QueryJobPollingConfig::default(),
            stream_file_extraction_timeout_secs: NonZeroU64::new(270)
                .expect("default stream file extraction timeout should not be zero"),
            query_result_listener: QueryResultListener::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct QueryJobPollingConfig {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for QueryJobPollingConfig {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 16,
            max_backoff_ms: 256,
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.QueryResultListener`.
///
/// Configuration of the API server's query result listener, which receives the results that the
/// tasks of streaming queries' jobs stream to the API server.
///
/// # NOTE
///
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct QueryResultListener {
    /// The port that the listener binds to on every interface.
    pub port: NonZeroU16,

    /// How long a query task's connection may take to send its handshake, in seconds.
    pub handshake_timeout_secs: NonZeroU64,
}

impl Default for QueryResultListener {
    fn default() -> Self {
        Self {
            port: NonZeroU16::new(3003).expect("default port should not be zero"),
            handshake_timeout_secs: NonZeroU64::new(10)
                .expect("default handshake timeout should not be zero"),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.Package`.
///
/// # NOTE
///
/// * This type is partially defined: unused fields are omitted and discarded through
///   deserialization.
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct Package {
    pub storage_engine: StorageEngine,
}

impl Default for Package {
    fn default() -> Self {
        Self {
            storage_engine: StorageEngine::ClpS,
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.StorageEngine`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub enum StorageEngine {
    #[serde(rename = "clp")]
    Clp,
    #[serde(rename = "clp-s")]
    ClpS,
}

/// Mirror of `clp_py_utils.clp_config.ResultsCache`.
///
/// # NOTE
///
/// * This type is partially defined: unused fields are omitted and discarded through
///   deserialization.
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct ResultsCache {
    pub host: String,
    pub port: u16,
    pub db_name: String,
    pub stream_collection_name: String,
}

impl ResultsCache {
    /// Returns the MongoDB URI for the results cache database.
    #[must_use]
    pub fn uri(&self) -> NonEmptyString {
        NonEmptyString::from_string(format!(
            "mongodb://{}:{}/{}",
            self.host, self.port, self.db_name
        ))
    }
}

impl Default for ResultsCache {
    fn default() -> Self {
        Self {
            host: "localhost".to_owned(),
            port: 27017,
            db_name: "clp-query-results".to_owned(),
            stream_collection_name: "stream-files".to_owned(),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.StreamOutput`.
///
/// # NOTE
///
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct StreamOutput {
    pub storage: StreamOutputStorage,
    pub target_uncompressed_size: NonZeroU64,
}

impl Default for StreamOutput {
    fn default() -> Self {
        Self {
            storage: StreamOutputStorage::default(),
            target_uncompressed_size: NonZeroU64::new(128 * 1024 * 1024)
                .expect("default target uncompressed size should not be zero"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "type")]
pub enum StreamOutputStorage {
    #[serde(rename = "fs")]
    Fs { directory: String },

    #[serde(rename = "s3")]
    S3 {
        #[serde(default = "default_stream_staging_directory")]
        staging_directory: String,
        s3_config: S3Config,
    },
}

impl Default for StreamOutputStorage {
    fn default() -> Self {
        Self::Fs {
            directory: "var/data/streams".to_owned(),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.LogIngestor`.
///
/// # NOTE
///
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct LogIngestor {
    pub host: String,
    pub port: u16,
    pub logging_level: String,
    pub database_connection_pool_size: NonZeroU32,
}

impl Default for LogIngestor {
    fn default() -> Self {
        Self {
            host: "localhost".to_owned(),
            port: 3002,
            logging_level: "INFO".to_owned(),
            database_connection_pool_size: NonZeroU32::new(10)
                .expect("default database connection pool size should not be zero"),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.ArchiveOutput`.
///
/// # NOTE
///
/// * This type is partially defined: unused fields are omitted and discarded through
///   deserialization.
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct ArchiveOutput {
    pub storage: ArchiveOutputStorage,
    pub target_archive_size: u64,
    pub target_dictionaries_size: u64,
    pub target_encoded_file_size: u64,
    pub target_segment_size: u64,
    pub compression_level: u8,
    pub retention_period: Option<NonZeroU64>,
}

impl ArchiveOutput {
    /// Derives the archive storage directory for a dataset.
    ///
    /// # Returns
    ///
    /// The dataset's storage base (`s3_config.key_prefix` for S3, `directory` for `Fs`) joined with
    /// `dataset`.
    #[must_use]
    pub fn dataset_archive_storage_directory(&self, dataset: &DatasetName) -> String {
        let base = match &self.storage {
            ArchiveOutputStorage::Fs { directory } => directory.as_str(),
            ArchiveOutputStorage::S3 { s3_config, .. } => s3_config.key_prefix.as_str(),
        };
        Path::new(base)
            .join(dataset.as_str())
            .to_string_lossy()
            .into_owned()
    }

    /// Derives the archive storage directory for a dataset, with a filesystem `directory` resolved
    /// against `clp_home`.
    ///
    /// # Returns
    ///
    /// The filesystem `directory` resolved against `clp_home` (unchanged if it is already absolute;
    /// otherwise, joined with `clp_home`), or the S3 key prefix, joined with `dataset`.
    #[must_use]
    pub fn abs_dataset_archive_storage_directory(
        &self,
        clp_home: &Path,
        dataset: &DatasetName,
    ) -> String {
        match &self.storage {
            ArchiveOutputStorage::Fs { directory } => {
                make_config_path_absolute(clp_home, directory)
                    .join(dataset.as_str())
                    .to_string_lossy()
                    .into_owned()
            }
            ArchiveOutputStorage::S3 { .. } => self.dataset_archive_storage_directory(dataset),
        }
    }

    /// Derives the S3 object key of an archive in a dataset.
    ///
    /// # Returns
    ///
    /// The dataset's archive storage directory joined with `archive_uuid`.
    #[must_use]
    pub fn dataset_archive_object_key(
        &self,
        dataset: &DatasetName,
        archive_uuid: &ArchiveUuid,
    ) -> NonEmptyString {
        NonEmptyString::from_string(format!(
            "{}/{archive_uuid}",
            self.dataset_archive_storage_directory(dataset)
        ))
    }
}

impl Default for ArchiveOutput {
    fn default() -> Self {
        Self {
            storage: ArchiveOutputStorage::default(),
            target_archive_size: 256 * 1024 * 1024,
            target_dictionaries_size: 32 * 1024 * 1024,
            target_encoded_file_size: 256 * 1024 * 1024,
            target_segment_size: 256 * 1024 * 1024,
            compression_level: 3,
            retention_period: None,
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.ArchiveFsStorage` | `ArchiveS3Storage`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "type")]
pub enum ArchiveOutputStorage {
    #[serde(rename = "fs")]
    Fs { directory: String },

    #[serde(rename = "s3")]
    S3 {
        #[serde(default = "default_archive_staging_directory")]
        staging_directory: String,
        s3_config: S3Config,
    },
}

impl Default for ArchiveOutputStorage {
    fn default() -> Self {
        Self::Fs {
            directory: "var/data/archives".to_owned(),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.S3IngestionConfig`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct S3Ingestion {
    pub aws_authentication: AwsAuthentication,
}

/// Mirror of `clp_py_utils.clp_config.FsIngestionConfig`.
///
/// # NOTE
///
/// * The default values must be kept in sync with the Python definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct FsIngestion {
    pub directory: String,
}

impl Default for FsIngestion {
    fn default() -> Self {
        Self {
            directory: "/".to_owned(),
        }
    }
}

/// Mirror of `clp_py_utils.clp_config.ClpConfig.logs_input`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type")]
pub enum LogsInput {
    #[serde(rename = "fs")]
    Fs {
        #[serde(flatten)]
        config: FsIngestion,
    },

    #[serde(rename = "s3")]
    S3 {
        #[serde(flatten)]
        config: S3Ingestion,
    },
}

/// Mirror of `clp_py_utils.clp_config.Telemetry`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct Telemetry {
    pub disable: bool,
    pub endpoint: String,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            disable: false,
            endpoint: "https://telemetry.yscope.io".to_owned(),
        }
    }
}

/// Query coordinator configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct QueryCoordinator {
    pub database_connection_pool_size: NonZeroU32,
    pub job_polling_interval_millisecs: NonZeroU64,
    pub max_concurrent_jobs: NonZeroUsize,
    pub max_datasets_per_query: Option<NonZeroUsize>,
    pub query_task_max_retry: u32,
    pub result_polling_interval_millisecs: NonZeroU64,
    pub termination_timeout_secs: NonZeroU64,
}

impl Default for QueryCoordinator {
    fn default() -> Self {
        Self {
            database_connection_pool_size: NonZeroU32::new(10)
                .expect("default database connection pool size should not be zero"),
            job_polling_interval_millisecs: NonZeroU64::new(100)
                .expect("default jobs poll delay should not be zero"),
            max_concurrent_jobs: NonZeroUsize::new(1000)
                .expect("default maximum number of concurrent jobs should not be zero"),
            max_datasets_per_query: NonZeroUsize::new(10),
            query_task_max_retry: 1,
            result_polling_interval_millisecs: NonZeroU64::new(100)
                .expect("default result polling interval should not be zero"),
            termination_timeout_secs: NonZeroU64::new(30)
                .expect("default termination timeout should not be zero"),
        }
    }
}

/// Compression coordinator configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct CompressionCoordinator {
    pub job_polling_interval_millisecs: NonZeroU64,
    pub max_concurrent_jobs: NonZeroUsize,
    pub result_polling: PollingBackoff,
    pub compression_task_max_retry: u32,
    pub commit_task_max_retry: u32,
    pub database_connection_pool_size: NonZeroU32,
    pub termination_timeout_secs: NonZeroU64,
    pub commit_task_soft_timeout_secs: NonZeroU64,
    pub commit_task_hard_timeout_secs: NonZeroU64,
}

impl Default for CompressionCoordinator {
    fn default() -> Self {
        Self {
            job_polling_interval_millisecs: NonZeroU64::new(100)
                .expect("default jobs poll delay should not be zero"),
            max_concurrent_jobs: NonZeroUsize::new(1000)
                .expect("default maximum number of concurrent jobs should not be zero"),
            result_polling: PollingBackoff {
                init_backoff_millisecs: NonZeroU64::new(100)
                    .expect("default result polling init backoff should not be zero"),
                max_backoff_millisecs: NonZeroU64::new(1000)
                    .expect("default result polling max backoff should not be zero"),
            },
            compression_task_max_retry: 1,
            commit_task_max_retry: 1,
            database_connection_pool_size: NonZeroU32::new(10)
                .expect("default database connection pool size should not be zero"),
            termination_timeout_secs: NonZeroU64::new(30)
                .expect("default termination timeout should not be zero"),
            commit_task_soft_timeout_secs: NonZeroU64::new(45)
                .expect("default commit task soft timeout should not be zero"),
            commit_task_hard_timeout_secs: NonZeroU64::new(60)
                .expect("default commit task hard timeout should not be zero"),
        }
    }
}

/// Spider configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default)]
pub struct Spider {
    pub host: NonEmptyString,
    pub port: u16,
}

impl Default for Spider {
    fn default() -> Self {
        Self {
            host: NonEmptyString::from_static_str("localhost"),
            port: 50051,
        }
    }
}

/// Polling backoff configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct PollingBackoff {
    pub init_backoff_millisecs: NonZeroU64,
    pub max_backoff_millisecs: NonZeroU64,
}

/// # Returns
///
/// `path` unchanged if it is already absolute, otherwise joined with `root`.
fn make_config_path_absolute(root: &Path, path: &str) -> PathBuf {
    if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    }
}

fn default_archive_staging_directory() -> String {
    "var/data/staged-archives".to_owned()
}

fn default_stream_staging_directory() -> String {
    "var/data/staged-streams".to_owned()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::ArchiveOutput;
    use super::ArchiveOutputStorage;
    use super::Database;
    use super::LogsInput;
    use super::SpiderTaskExecutorConfig;
    use super::StreamOutput;
    use super::StreamOutputStorage;
    use crate::dataset::DatasetName;

    #[test]
    fn deserialize_logs_input_s3_config() {
        const ACCESS_KEY_ID: &str = "YSCOPE";
        const SECRET_ACCESS_KEY: &str = "IamSecret";
        let logs_input_config_json = serde_json::json!({
            "type": "s3",
            "aws_authentication": {
                "type": "credentials",
                "credentials": {
                    "access_key_id": ACCESS_KEY_ID,
                    "secret_access_key": SECRET_ACCESS_KEY,
                }
            }
        });

        let deserialized =
            serde_json::from_str::<LogsInput>(logs_input_config_json.to_string().as_str())
                .expect("failed to deserialize `LogsInput` from JSON");

        match deserialized {
            LogsInput::S3 { config } => match config.aws_authentication {
                crate::clp_config::AwsAuthentication::Credentials { credentials } => {
                    assert_eq!(credentials.access_key_id, ACCESS_KEY_ID);
                    assert_eq!(credentials.secret_access_key, SECRET_ACCESS_KEY);
                }
                crate::clp_config::AwsAuthentication::Default => {
                    panic!("Expected credentials, got `default`")
                }
            },
            LogsInput::Fs { .. } => panic!("Expected S3"),
        }
    }

    #[test]
    fn deserialize_logs_input_s3_default_config() {
        let logs_input_config_json = serde_json::json!({
            "type": "s3",
            "aws_authentication": {
                "type": "default",
            }
        });

        let deserialized =
            serde_json::from_str::<LogsInput>(logs_input_config_json.to_string().as_str())
                .expect("failed to deserialize `LogsInput` from JSON");

        match deserialized {
            LogsInput::S3 { config } => {
                assert_eq!(
                    config.aws_authentication,
                    crate::clp_config::AwsAuthentication::Default
                );
            }
            LogsInput::Fs { .. } => panic!("Expected S3"),
        }
    }

    #[test]
    fn deserialize_logs_input_fs_config() {
        const DIRECTORY: &str = "/var/logs";

        let logs_input_config_json = serde_json::json!({
            "type": "fs",
            "directory": DIRECTORY,
        });

        let deserialized =
            serde_json::from_str::<LogsInput>(logs_input_config_json.to_string().as_str())
                .expect("failed to deserialize `LogsInput` from JSON");

        match deserialized {
            LogsInput::Fs { config } => {
                assert_eq!(config.directory, DIRECTORY);
            }
            LogsInput::S3 { .. } => panic!("Expected Fs"),
        }
    }

    #[test]
    fn dataset_archive_storage_directory_fs() {
        let archive_output = ArchiveOutput {
            storage: ArchiveOutputStorage::Fs {
                directory: "/var/data/archives".to_owned(),
            },
            ..ArchiveOutput::default()
        };
        let dataset: DatasetName = "mydataset"
            .parse()
            .expect("name should be a valid dataset name");

        assert_eq!(
            archive_output.dataset_archive_storage_directory(&dataset),
            "/var/data/archives/mydataset"
        );
        assert_eq!(
            archive_output.dataset_archive_storage_directory(&DatasetName::default()),
            "/var/data/archives/default"
        );
    }

    #[test]
    fn dataset_archive_storage_directory_s3() {
        use non_empty_string::NonEmptyString;

        use crate::clp_config::AwsAuthentication;
        use crate::clp_config::S3Config;

        let archive_output = ArchiveOutput {
            storage: ArchiveOutputStorage::S3 {
                staging_directory: "var/data/staged-archives".to_owned(),
                s3_config: S3Config {
                    bucket: NonEmptyString::try_from("bucket".to_string())
                        .expect("bucket is non-empty"),
                    region_code: None,
                    key_prefix: NonEmptyString::try_from("prefix".to_string())
                        .expect("key prefix is non-empty"),
                    endpoint_url: None,
                    aws_authentication: AwsAuthentication::Default,
                },
            },
            ..ArchiveOutput::default()
        };
        let dataset: DatasetName = "mydataset"
            .parse()
            .expect("name should be a valid dataset name");

        assert_eq!(
            archive_output.dataset_archive_storage_directory(&dataset),
            "prefix/mydataset"
        );
        assert_eq!(
            archive_output.dataset_archive_storage_directory(&DatasetName::default()),
            "prefix/default"
        );
    }

    #[test]
    fn abs_dataset_archive_storage_directory_joins_relative_fs_directory() {
        let archive_output = ArchiveOutput {
            storage: ArchiveOutputStorage::Fs {
                directory: "var/data/archives".to_owned(),
            },
            ..ArchiveOutput::default()
        };
        let dataset = DatasetName::try_from("logs".to_owned()).expect("valid dataset name");

        assert_eq!(
            archive_output.abs_dataset_archive_storage_directory(Path::new("/opt/clp"), &dataset),
            "/opt/clp/var/data/archives/logs"
        );
    }

    #[test]
    fn abs_dataset_archive_storage_directory_leaves_absolute_fs_directory_unchanged() {
        let archive_output = ArchiveOutput {
            storage: ArchiveOutputStorage::Fs {
                directory: "/var/data/archives".to_owned(),
            },
            ..ArchiveOutput::default()
        };
        let dataset = DatasetName::try_from("logs".to_owned()).expect("valid dataset name");

        assert_eq!(
            archive_output.abs_dataset_archive_storage_directory(Path::new("/opt/clp"), &dataset),
            "/var/data/archives/logs"
        );
    }

    #[test]
    fn abs_dataset_archive_storage_directory_leaves_s3_key_prefix_unresolved() {
        let archive_output = s3_config_with_staging_directory("var/staged-archives").archive_output;
        let dataset = DatasetName::try_from("logs".to_owned()).expect("valid dataset name");

        for clp_home in ["/opt/clp", "/home/clp"] {
            assert_eq!(
                archive_output.abs_dataset_archive_storage_directory(Path::new(clp_home), &dataset),
                "prefix/logs",
                "the key prefix should not be resolved against {clp_home}"
            );
        }
    }

    #[test]
    fn dataset_archive_object_key_joins_prefix_dataset_and_id() {
        use non_empty_string::NonEmptyString;

        use crate::clp_config::AwsAuthentication;
        use crate::clp_config::S3Config;
        use crate::types::ArchiveUuid;
        use crate::types::non_empty_string::ExpectedNonEmpty;

        const ARCHIVE_UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";

        let archive_uuid = ARCHIVE_UUID
            .parse::<ArchiveUuid>()
            .expect("valid archive UUID");
        let archive_output = ArchiveOutput {
            storage: ArchiveOutputStorage::S3 {
                staging_directory: "var/data/staged-archives".to_owned(),
                s3_config: S3Config {
                    bucket: NonEmptyString::from_static_str("bucket"),
                    region_code: None,
                    key_prefix: NonEmptyString::from_static_str("LIB1/"),
                    endpoint_url: None,
                    aws_authentication: AwsAuthentication::Default,
                },
            },
            ..ArchiveOutput::default()
        };
        let dataset: DatasetName = "mydataset"
            .parse()
            .expect("name should be a valid dataset name");

        assert_eq!(
            archive_output
                .dataset_archive_object_key(&DatasetName::default(), &archive_uuid)
                .as_str(),
            format!("LIB1/default/{ARCHIVE_UUID}")
        );
        assert_eq!(
            archive_output
                .dataset_archive_object_key(&dataset, &archive_uuid)
                .as_str(),
            format!("LIB1/mydataset/{ARCHIVE_UUID}")
        );
    }

    #[test]
    fn deserialize_database_ignores_provided_table_prefix() {
        let database_json = serde_json::json!({
            "host": "h",
            "port": 3306,
            "names": {
                "clp": "clp-db",
            },
            "table_prefix": "custom_"
        });

        let db = serde_json::from_str::<Database>(database_json.to_string().as_str())
            .expect("failed to deserialize `Database` from JSON");

        assert_eq!(db.table_prefix, "clp_");
    }

    #[test]
    fn executor_config_reads_results_cache_destination() -> anyhow::Result<()> {
        let config: SpiderTaskExecutorConfig = serde_json::from_value(serde_json::json!({
            "results_cache": {
                "host": "results-cache",
                "port": 27018,
                "db_name": "timeline-results",
            },
        }))?;
        assert_eq!(
            config.results_cache.uri().as_str(),
            "mongodb://results-cache:27018/timeline-results"
        );
        Ok(())
    }

    #[test]
    fn abs_tmp_directory_joins_relative_path() {
        let config = SpiderTaskExecutorConfig {
            tmp_directory: "var/tmp".to_owned(),
            ..SpiderTaskExecutorConfig::default()
        };

        assert_eq!(
            config.abs_tmp_directory(Path::new("/opt/clp")),
            Path::new("/opt/clp/var/tmp")
        );
    }

    #[test]
    fn abs_tmp_directory_leaves_absolute_path_unchanged() {
        let config = SpiderTaskExecutorConfig {
            tmp_directory: "/abs/tmp".to_owned(),
            ..SpiderTaskExecutorConfig::default()
        };

        assert_eq!(
            config.abs_tmp_directory(Path::new("/opt/clp")),
            Path::new("/abs/tmp")
        );
    }

    #[test]
    fn abs_archive_output_staging_joins_relative_s3_path() {
        let config = s3_config_with_staging_directory("var/staged-archives");

        assert_eq!(
            config.abs_archive_output_staging(Path::new("/opt/clp")),
            Path::new("/opt/clp/var/staged-archives")
        );
    }

    #[test]
    fn abs_archive_output_staging_leaves_absolute_s3_path_unchanged() {
        let config = s3_config_with_staging_directory("/abs/staged-archives");

        assert_eq!(
            config.abs_archive_output_staging(Path::new("/opt/clp")),
            Path::new("/abs/staged-archives")
        );
    }

    #[test]
    fn abs_stream_output_staging_joins_relative_fs_directory() {
        let config = SpiderTaskExecutorConfig {
            stream_output: StreamOutput {
                storage: StreamOutputStorage::Fs {
                    directory: "var/data/streams".to_owned(),
                },
                ..StreamOutput::default()
            },
            ..SpiderTaskExecutorConfig::default()
        };

        assert_eq!(
            config.abs_stream_output_staging(Path::new("/opt/clp")),
            Path::new("/opt/clp/var/data/streams")
        );
    }

    #[test]
    fn abs_stream_output_staging_uses_s3_staging_directory() {
        use non_empty_string::NonEmptyString;

        use crate::clp_config::AwsAuthentication;
        use crate::clp_config::S3Config;
        use crate::types::non_empty_string::ExpectedNonEmpty;

        let config = SpiderTaskExecutorConfig {
            stream_output: StreamOutput {
                storage: StreamOutputStorage::S3 {
                    staging_directory: "/abs/staged-streams".to_owned(),
                    s3_config: S3Config {
                        bucket: NonEmptyString::from_static_str("bucket"),
                        region_code: None,
                        key_prefix: NonEmptyString::from_static_str("streams/"),
                        endpoint_url: None,
                        aws_authentication: AwsAuthentication::Default,
                    },
                },
                ..StreamOutput::default()
            },
            ..SpiderTaskExecutorConfig::default()
        };

        assert_eq!(
            config.abs_stream_output_staging(Path::new("/opt/clp")),
            Path::new("/abs/staged-streams")
        );
    }

    #[test]
    fn executor_dataset_archive_storage_directory_resolves_relative_fs_path() {
        let config = SpiderTaskExecutorConfig {
            archive_output: ArchiveOutput {
                storage: ArchiveOutputStorage::Fs {
                    directory: "var/data/archives".to_owned(),
                },
                ..ArchiveOutput::default()
            },
            ..SpiderTaskExecutorConfig::default()
        };
        let dataset = DatasetName::try_from("logs".to_owned()).expect("valid dataset name");

        assert_eq!(
            config.dataset_archive_storage_directory(Path::new("/opt/clp"), &dataset),
            "/opt/clp/var/data/archives/logs"
        );
    }

    #[test]
    fn executor_dataset_archive_storage_directory_preserves_absolute_fs_path() {
        let config = SpiderTaskExecutorConfig {
            archive_output: ArchiveOutput {
                storage: ArchiveOutputStorage::Fs {
                    directory: "/var/data/archives".to_owned(),
                },
                ..ArchiveOutput::default()
            },
            ..SpiderTaskExecutorConfig::default()
        };
        let dataset = DatasetName::try_from("logs".to_owned()).expect("valid dataset name");

        assert_eq!(
            config.dataset_archive_storage_directory(Path::new("/opt/clp"), &dataset),
            "/var/data/archives/logs"
        );
    }

    #[test]
    fn executor_dataset_archive_storage_directory_preserves_s3_prefix() {
        let config = s3_config_with_staging_directory("var/staged-archives");
        let dataset = DatasetName::try_from("logs".to_owned()).expect("valid dataset name");

        assert_eq!(
            config.dataset_archive_storage_directory(Path::new("/opt/clp"), &dataset),
            "prefix/logs"
        );
    }

    /// # Returns
    ///
    /// A [`SpiderTaskExecutorConfig`] whose archive output is S3-backed with `staging_directory`.
    fn s3_config_with_staging_directory(staging_directory: &str) -> SpiderTaskExecutorConfig {
        use non_empty_string::NonEmptyString;

        use crate::clp_config::AwsAuthentication;
        use crate::clp_config::S3Config;

        SpiderTaskExecutorConfig {
            archive_output: ArchiveOutput {
                storage: ArchiveOutputStorage::S3 {
                    staging_directory: staging_directory.to_owned(),
                    s3_config: S3Config {
                        bucket: NonEmptyString::try_from("bucket".to_string())
                            .expect("bucket is non-empty"),
                        region_code: None,
                        key_prefix: NonEmptyString::try_from("prefix/".to_string())
                            .expect("key prefix is non-empty"),
                        endpoint_url: None,
                        aws_authentication: AwsAuthentication::Default,
                    },
                },
                ..ArchiveOutput::default()
            },
            ..SpiderTaskExecutorConfig::default()
        }
    }
}
