//! The interface of the clp-s metadata tables that every dataset shares.
//!
//! A [`ClpDbClient`] wraps a component's connection pool and hands out [`ClpDbConnection`]s for
//! reads and [`ClpDbTransaction`]s for writes.

#[expect(
    dead_code,
    reason = "the operation impls that run on the handles through `Handle` have not landed yet"
)]
mod client;
mod error;
#[expect(
    dead_code,
    reason = "the operation impls that use these constants have not landed yet"
)]
mod operations;
mod schema;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the row projections of the operation impls that use these decoders have not \
                  landed yet"
    )
)]
mod stored;
mod types;

pub use client::ClpDbClient;
pub use client::ClpDbConnection;
pub use client::ClpDbTransaction;
pub use error::Error;
pub use types::ArchiveDescriptor;
pub use types::ArchiveMetadata;
pub use types::ArchiveTimestampRange;
pub use types::ColumnType;
pub use types::Dataset;
pub use types::DatasetConfig;
pub use types::DatasetDescriptor;
pub use types::InvalidArchiveTimestampRangeError;
pub use types::QueryArchive;
pub use types::SpaceSavings;
