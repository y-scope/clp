//! Protocol types exchanged with the Spider (Huntsman) tasks that run CLP compression jobs.

use non_empty_string::NonEmptyString;
use serde::Deserialize;
use serde::Serialize;

use crate::archive::NewArchive;
use crate::clp_config::AwsAuthentication;
use crate::dataset::DatasetId;
use crate::dataset::DatasetName;
use crate::logs_input::LogsInputPath;

/// The dataset that a compression job compresses into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompressionDataset {
    pub id: DatasetId,
    pub name: DatasetName,
}

/// `clp-s` tuning and engine options for a compression job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClpSCompressionOption {
    pub target_encoded_size: u64,
    pub compression_level: u8,
    pub timestamp_key: Option<String>,
    pub unstructured: bool,
}

/// A task manifest containing S3 connection settings and object keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3InputSource {
    pub endpoint_url: Option<NonEmptyString>,
    pub region_code: Option<NonEmptyString>,
    pub bucket: NonEmptyString,
    pub aws_authentication: AwsAuthentication,
    pub object_keys: Vec<String>,
}

/// A task manifest containing local files identified by [`LogsInputPath`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsInputSource {
    pub file_paths: Vec<LogsInputPath>,
}

/// Output of a compression task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompressionTaskOutput {
    pub dataset_id: DatasetId,
    pub archives: Vec<NewArchive>,
}
