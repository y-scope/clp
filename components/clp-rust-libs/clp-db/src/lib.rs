//! A client of the CLP database and the operations to access it.
//!
//! A [`ClpDbClient`] wraps a component's connection pool and hands out [`ClpDbConnection`]s and
//! [`ClpDbTransaction`]s, which the operation traits run on.

// Lets the `::clp_db` paths that the derives of `clp-db-macros` generate resolve inside this crate.
extern crate self as clp_db;

#[expect(
    dead_code,
    reason = "the operation impls that use `ClpDbHandle` have not landed yet"
)]
mod client;
mod error;
#[expect(
    dead_code,
    reason = "the operation implementations that use `MAX_BATCH_SIZE` and `MAX_SPAN_MILLISECS` \
              have not landed yet"
)]
mod operations;
mod schema;
mod select_list;
mod types;

pub use client::ClpDbClient;
pub use client::ClpDbConnection;
pub use client::ClpDbTransaction;
pub use clp_db_macros::SelectList;
pub use error::Error;
pub use operations::ArchiveLookup;
pub use operations::ArchiveManagement;
pub use operations::DatasetLocking;
pub use operations::DatasetLookup;
pub use operations::DatasetManagement;
pub use operations::MetadataStatistics;
pub use select_list::SelectList;
pub use types::ArchiveForQuery;
pub use types::ArchiveForView;
pub use types::ArchiveTimestampRange;
pub use types::ColumnType;
pub use types::Dataset;
pub use types::InvalidArchiveTimestampRangeError;
pub use types::NewArchive;
pub use types::NewDataset;
pub use types::SpaceSavings;
