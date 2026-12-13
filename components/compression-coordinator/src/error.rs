//! The crate-level error type for the compression coordinator.

use std::path::PathBuf;

use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::ingestion::JobId as IngestionJobId;
use clp_rust_utils::logs_input::LogsInputError;
use clp_rust_utils::s3::S3ObjectMetadataId;
use spider_core::types::resource_group::ExternalResourceGroupCredentialsError;

/// Errors returned by the compression coordinator.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("compression job {0} not found")]
    CompressionJobNotFound(CompressionJobId),

    #[error("failed to create or get dataset `{dataset}`: {source}")]
    DatasetCreation {
        dataset: DatasetName,
        #[source]
        source: clp_db::Error,
    },

    #[error(
        "duplicate S3 object metadata IDs {ids:?} requested for ingestion job {ingestion_job_id}"
    )]
    DuplicateS3ObjectMetadata {
        ingestion_job_id: IngestionJobId,
        ids: Vec<S3ObjectMetadataId>,
    },

    #[error("S3 object metadata {id} has an empty `{field}`")]
    EmptyS3ObjectMetadataField {
        id: S3ObjectMetadataId,
        field: &'static str,
    },

    #[error("failed to join filesystem input discovery: {0}")]
    FsDiscoveryJoin(#[from] tokio::task::JoinError),

    #[error("failed to traverse filesystem input: {0}")]
    FsTraversal(#[from] walkdir::Error),

    #[error("invalid configuration: {0}")]
    InvalidConfiguration(String),

    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),

    #[error("logs-input error: {0}")]
    LogsInput(#[from] LogsInputError),

    #[error("failed to create metadata table `{table}`: {source}")]
    MetadataTableCreation {
        table: String,
        #[source]
        source: sqlx::Error,
    },

    #[error("missing S3 object metadata {id} for ingestion job {ingestion_job_id}")]
    MissingS3ObjectMetadata {
        ingestion_job_id: IngestionJobId,
        id: S3ObjectMetadataId,
    },

    #[error("no filesystem input paths were requested")]
    NoFsInputPaths,

    #[error("no S3 object metadata was requested for ingestion job {0}")]
    NoS3ObjectMetadata(IngestionJobId),

    #[error("no files or S3 objects were partitioned into compression task inputs")]
    NoTaskInputs,

    #[error("failed to load the resource group credentials: {0}")]
    ResourceGroupCredentials(#[from] ExternalResourceGroupCredentialsError),

    #[error("S3 bucket mismatch: expected `{0}`, but got `{1}`")]
    S3BucketMismatch(String, String),

    #[error("S3 key prefix mismatch: expected key to start with `{0}`, but got `{1}`")]
    S3KeyPrefixMismatch(String, String),

    #[error("spider request failure: {0}")]
    SpiderClient(#[from] spider_client::error::ClientError),

    #[error("sqlx error: {0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("semaphore error: {0}")]
    Semaphore(String),

    /// Failed to build or serialize the compression task graph.
    #[error("failed to build the compression task graph: {0}")]
    TaskGraph(#[from] spider_core::task::Error),

    /// Failed to msgpack-serialize a task input.
    #[error("failed to serialize a task input: {0}")]
    TaskInputSerialization(#[from] spider_core::types::io::TaskGraphInputError),

    #[error("number of compression tasks {0} exceeds `i32::MAX`")]
    TooManyCompressionTasks(usize),

    #[error("filesystem input is not a regular file or directory: {}", .0.display())]
    UnsupportedFsInput(PathBuf),

    #[error("unsupported input config")]
    UnsupportedInputConfig,
}
