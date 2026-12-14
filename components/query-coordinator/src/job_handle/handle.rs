//! A handle and planning context for jobs submitted to Spider.

use std::future::Future;
use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::time::Duration;

use clp_rust_utils::clp_config::package::config::Database;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::search_results::search_document_sort;
use mongodb::IndexModel;
use mongodb::bson::Document;
use spider_core::task::TaskGraph;
use spider_core::types::id::JobId as SpiderJobId;
use spider_core::types::id::ResourceGroupId;
use spider_core::types::io::TaskGraphInput;
use sqlx::MySqlPool;

use super::lifecycle::JobLifecycle;
use crate::Error;
use crate::spider_job_submitter::SpiderJobSubmitter;

/// The task graph and positional inputs for a job submitted to Spider.
pub struct JobPlan {
    pub(super) graph: TaskGraph,
    pub(super) input: TaskGraphInput,
}

/// Drives one job in the query jobs table to a terminal status.
///
/// # Type Parameters
///
/// * `SubmitterType` - The type of the Spider job submitter.
pub struct JobHandle<SubmitterType: SpiderJobSubmitter> {
    lifecycle: JobLifecycle,
    submitter: SubmitterType,
    resource_group_id: ResourceGroupId,
}

impl<SubmitterType: SpiderJobSubmitter> JobHandle<SubmitterType> {
    /// Creates a handle to drive the given job.
    ///
    /// # Returns
    ///
    /// A new [`JobHandle`].
    #[must_use]
    pub const fn new(
        db_pool: MySqlPool,
        poll_interval: Duration,
        job_id: QueryJobId,
        submitter: SubmitterType,
        resource_group_id: ResourceGroupId,
    ) -> Self {
        Self {
            lifecycle: JobLifecycle::new(db_pool, poll_interval, job_id),
            submitter,
            resource_group_id,
        }
    }

    /// Plans and drives a dispatched pending job to completion.
    ///
    /// A planning future that resolves to [`None`] leaves no work to submit to Spider.
    ///
    /// # Type Parameters
    ///
    /// * `PlanFutureType` - The type of the future that produces a [`JobPlan`].
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`JobLifecycle::run`]'s errors.
    pub async fn run<PlanFutureType: Future<Output = Result<Option<JobPlan>, Error>> + Send>(
        self,
        plan: PlanFutureType,
    ) -> Result<(), Error> {
        self.lifecycle
            .run(&self.submitter, self.resource_group_id, plan)
            .await
    }

    /// Resumes a job that was already submitted to Spider and drives it to completion.
    ///
    /// The Spider job ID must be the one recorded for this job.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`JobLifecycle::recover`]'s errors.
    pub async fn recover(self, spider_job_id: SpiderJobId) -> Result<(), Error> {
        self.lifecycle.recover(&self.submitter, spider_job_id).await
    }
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

/// Resources and configuration for job planning.
pub struct JobHandleContext {
    pub db_pool: MySqlPool,
    pub db_config: Database,
    pub results_cache: mongodb::Database,
    pub archive_selection_options: ArchiveSelectionOptions,
    pub top_n_initial_batch_size: NonZeroUsize,
    pub spider_option: SpiderOption,
}

impl JobHandleContext {
    /// Creates the index that serves sorted reads of a query job's search results.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`mongodb::Collection::create_index`]'s errors.
    pub(super) async fn create_search_results_index(
        &self,
        job_id: QueryJobId,
    ) -> Result<(), Error> {
        self.results_cache
            .collection::<Document>(&job_id.to_string())
            .create_index(IndexModel::builder().keys(search_document_sort()).build())
            .await?;
        Ok(())
    }
}
