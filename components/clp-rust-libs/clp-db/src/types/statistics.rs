//! Statistics summed over the archives that the metadata database stores.

/// The uncompressed and compressed sizes summed over a set of archives.
#[derive(Debug)]
pub struct SpaceSavings {
    pub num_uncompressed_bytes: u64,
    pub num_compressed_bytes: u64,
}
