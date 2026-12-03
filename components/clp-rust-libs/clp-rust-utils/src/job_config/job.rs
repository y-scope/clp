//! Tagged configuration for jobs in the query jobs table.

use serde::Deserialize;
use serde::Serialize;

use super::ExtractJobConfig;
use super::QueryJobConfig;

/// Configuration for a search or extraction job, encoded as a named `MessagePack` map.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    content = "config",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum JobConfig {
    Query(QueryJobConfig),
    Extract(ExtractJobConfig),
}
