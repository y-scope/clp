//! Handle for driving a single query job to completion.

use std::sync::Arc;

use clp_rust_utils::job_config::QueryJobConfig;
use clp_rust_utils::job_config::QueryJobId;
use spider_core::task::TaskGraph;
use spider_core::types::id::JobId as SpiderJobId;
use spider_core::types::id::ResourceGroupId;
use spider_core::types::io::TaskGraphInput;

use super::archive_selector::ArchiveSelector;
use super::task_graph::build_query_task_graph;
use crate::Error;
use crate::job_handle::JobHandle;
use crate::job_handle::JobHandleContext;
use crate::job_handle::lifecycle::JobLifecycle;
use crate::spider_job_submitter::SpiderJobSubmitter;

/// Plans a search query and drives its job to completion.
///
/// # Type Parameters
///
/// * `SubmitterType` - The type of the job submitter for Spider job submission.
pub struct QueryJobHandle<SubmitterType: SpiderJobSubmitter> {
    context: Arc<JobHandleContext>,
    lifecycle: JobLifecycle,
    job_submitter: SubmitterType,
    resource_group_id: ResourceGroupId,
    query_job_config: QueryJobConfig,
    job_creation_timestamp_millisecs: i64,
}

impl<SubmitterType: SpiderJobSubmitter> QueryJobHandle<SubmitterType> {
    /// Creates a handle for the given query job.
    ///
    /// # Returns
    ///
    /// A newly created [`QueryJobHandle`].
    #[must_use]
    pub fn new(
        context: Arc<JobHandleContext>,
        query_job_id: QueryJobId,
        job_submitter: SubmitterType,
        resource_group_id: ResourceGroupId,
        query_job_config: QueryJobConfig,
        job_creation_timestamp_millisecs: i64,
    ) -> Self {
        let lifecycle = JobLifecycle::new(
            context.db_pool.clone(),
            context.spider_option.poll_interval,
            query_job_id,
        );
        Self {
            context,
            lifecycle,
            job_submitter,
            resource_group_id,
            query_job_config,
            job_creation_timestamp_millisecs,
        }
    }

    /// Selects the archives to search and builds the query task graph.
    ///
    /// # Returns
    ///
    /// On success, [`None`] if no archives match and no timeline was requested. Otherwise, a tuple
    /// containing:
    ///
    /// * The query task graph.
    /// * The task graph's positional input.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * Forwards [`ArchiveSelector::select`]'s return values on failure.
    /// * Forwards [`build_query_task_graph`]'s return values on failure.
    async fn plan(&self) -> Result<Option<(TaskGraph, TaskGraphInput)>, Error> {
        let archives_to_search = ArchiveSelector::new(
            &self.context.db_pool,
            &self.context.db_config,
            &self.context.archive_selection_options,
        )
        .select(
            &self.query_job_config.query,
            self.job_creation_timestamp_millisecs,
            self.context.spider_option.query_task_max_retry,
        )
        .await?;

        // A timeline still needs a commit task to publish an empty result.
        if archives_to_search.is_empty() && !self.query_job_config.output.has_timeline() {
            return Ok(None);
        }

        build_query_task_graph(
            self.lifecycle.job_id(),
            &self.query_job_config.query,
            &self.query_job_config.output,
            archives_to_search,
        )
        .map(Some)
    }
}

impl<SubmitterType: SpiderJobSubmitter> JobHandle for QueryJobHandle<SubmitterType> {
    async fn run(self) -> Result<(), Error> {
        self.lifecycle
            .run(&self.job_submitter, self.resource_group_id, self.plan())
            .await
    }

    async fn recover(self, spider_job_id: SpiderJobId) -> Result<(), Error> {
        self.lifecycle
            .recover(&self.job_submitter, spider_job_id)
            .await
    }
}
