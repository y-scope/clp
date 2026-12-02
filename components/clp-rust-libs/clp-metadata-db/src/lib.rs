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
mod types;

pub use client::ClpDbClient;
pub use client::ClpDbConnection;
pub use client::ClpDbTransaction;
pub use error::Error;
pub use types::ArchiveForQuery;
pub use types::ArchiveForView;
pub use types::ArchiveTimestampRange;
pub use types::ColumnType;
pub use types::Dataset;
pub use types::InvalidArchiveTimestampRangeError;
pub use types::NewArchive;
pub use types::NewDataset;
pub use types::SpaceSavings;
