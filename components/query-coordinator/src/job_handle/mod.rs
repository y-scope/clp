//! Handles for driving jobs in the query jobs table to completion.

mod archive;
mod handle;
mod lifecycle;
mod query;

use self::archive::ArchiveMetadata;
pub use self::handle::ArchiveSelectionOptions;
pub use self::handle::JobHandle;
pub use self::handle::JobHandleContext;
pub use self::handle::SpiderOption;
pub use self::query::QueryJobHandle;
