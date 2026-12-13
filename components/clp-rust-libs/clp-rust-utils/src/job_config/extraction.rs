//! Configuration for stream extraction jobs.

use std::num::NonZeroU64;

use serde::Deserialize;
use serde::Serialize;
use serde_with::DisplayFromStr;
use serde_with::serde_as;

use crate::archive::ArchiveUuid;
use crate::dataset::DatasetName;

/// Config of a job that extracts an archive's JSON stream as ordered chunks.
#[serde_as]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractJobConfig {
    #[serde_as(deserialize_as = "DisplayFromStr")]
    pub dataset: DatasetName,
    #[serde(rename = "archive_id")]
    #[serde_as(as = "DisplayFromStr")]
    pub archive_uuid: ArchiveUuid,

    /// The target uncompressed size in bytes, or `None` to extract the stream as one chunk.
    pub target_chunk_size: Option<NonZeroU64>,
}
