//! The interface and context shared by job handles.

use std::future::Future;
use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::time::Duration;

use clp_rust_utils::clp_config::package::config::Database;
use spider_core::types::id::JobId as SpiderJobId;
use sqlx::MySqlPool;

use crate::Error;

/// Drives one job in the query jobs table to a terminal status.
pub trait JobHandle: Send + 'static {
    /// Plans and drives a dispatched pending job to completion.
    ///
    /// # Returns
    ///
    /// A future that resolves successfully once the job's terminal status has been persisted.
    ///
    /// ## Errors
    ///
    /// The future resolves to an error if the handle cannot drive the job to completion. The handle
    /// logs the error and attempts to persist a terminal status before returning it.
    fn run(self) -> impl Future<Output = Result<(), Error>> + Send;

    /// Resumes a job that was already submitted to Spider and drives it to completion.
    ///
    /// # Parameters
    ///
    /// * `spider_job_id` - The Spider job ID persisted for this job by a previous coordinator.
    ///
    /// # Returns
    ///
    /// A future that resolves successfully once the job's terminal status has been persisted.
    ///
    /// ## Errors
    ///
    /// The future resolves to an error if the handle cannot recover the job or persist its outcome.
    /// The handle logs the error and attempts to persist a terminal status before returning it.
    fn recover(self, spider_job_id: SpiderJobId) -> impl Future<Output = Result<(), Error>> + Send;
}

/// Options for a job running in Spider.
pub struct SpiderOption {
    pub poll_interval: Duration,
    pub query_task_max_retry: u32,
}

/// Options for selecting archives.
pub struct ArchiveSelectionOptions {
    pub archive_retention_period_millisecs: Option<NonZeroU64>,
    pub max_datasets_per_query: Option<NonZeroUsize>,
}

/// Resources shared by job handles created by the coordinator.
pub struct JobHandleContext {
    pub db_pool: MySqlPool,
    pub db_config: Database,
    pub archive_selection_options: ArchiveSelectionOptions,
    pub spider_option: SpiderOption,
}
