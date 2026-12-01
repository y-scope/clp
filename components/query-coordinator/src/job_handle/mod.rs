//! Handles for driving jobs in the query jobs table to completion.

mod archive;
pub mod extract;
mod handle;
mod lifecycle;
pub(crate) mod query;

use self::archive::ArchiveMetadata;
pub use self::handle::ArchiveSelectionOptions;
pub(crate) use self::handle::JobHandle;
pub use self::handle::JobHandleContext;
pub use self::handle::JobPlan;
pub use self::handle::SpiderOption;
