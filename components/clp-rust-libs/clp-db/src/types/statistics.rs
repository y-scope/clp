//! Statistics summed over the archives that the CLP database stores.

use serde::Serialize;
use utoipa::ToSchema;

/// The uncompressed and compressed sizes summed over a set of archives.
#[derive(Debug, Serialize, ToSchema)]
pub struct SpaceSavings {
    /// The uncompressed size summed over the archives, in bytes.
    pub num_uncompressed_bytes: u64,

    /// The compressed size summed over the archives, in bytes.
    pub num_compressed_bytes: u64,
}
