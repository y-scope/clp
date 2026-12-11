//! Submission, cancellation and status of query jobs.

use std::num::NonZeroU32;
use std::ops::ControlFlow;

use clp_rust_utils::database::mysql::query_job;
use clp_rust_utils::job_config::Aggregation;
use clp_rust_utils::job_config::Cancellability;
use clp_rust_utils::job_config::JobConfig;
use clp_rust_utils::job_config::QUERY_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::QueryJobConfig;
use clp_rust_utils::job_config::QueryJobStatus;
use clp_rust_utils::job_config::QueryOutput;
use clp_rust_utils::job_config::ResultsCacheOutput;
use clp_rust_utils::job_config::SearchQuery;
use mongodb::Collection;
use mongodb::bson::Document;
use serde::Deserialize;
use serde::Serialize;
use sqlx::Row;
use utoipa::ToSchema;

use crate::client::Client;
use crate::error::ClientError;
use crate::job_polling;

/// Defines the request configuration for submitting a query job.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryConfig {
    /// The query to run.
    pub query: SearchQuery,

    /// Where to store the query results.
    pub output: QueryOutputConfig,
}

impl From<QueryConfig> for QueryJobConfig {
    fn from(config: QueryConfig) -> Self {
        Self {
            query: config.query,
            output: config.output.into(),
        }
    }
}

/// Defines where a submitted query job's results are buffered.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "snake_case")]
pub enum QueryOutputConfig {
    /// Buffers the results in the results cache (backed by `MongoDB`).
    ResultsCache {
        /// The maximum number of results to keep. Omit for no limit.
        #[serde(default)]
        #[schema(value_type = Option<u32>, minimum = 1)]
        max_num_results: Option<NonZeroU32>,

        /// The aggregation to compute over all matching results, regardless of `max_num_results`.
        #[serde(default)]
        aggregation: Option<Aggregation>,
    },

    /// Buffers the results in files stored in the stream output storage.
    File {},
}

impl From<QueryOutputConfig> for QueryOutput {
    fn from(output: QueryOutputConfig) -> Self {
        match output {
            QueryOutputConfig::ResultsCache {
                max_num_results,
                aggregation,
            } => Self::ResultsCache(ResultsCacheOutput {
                max_num_results,
                aggregation,
            }),
            QueryOutputConfig::File {} => Self::File {},
        }
    }
}

impl Client {
    /// Submits a search or aggregation query as a job.
    ///
    /// # Returns
    ///
    /// The unique ID of the newly created query job on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`query_job::submit`]'s errors.
    pub async fn submit_query(&self, query_job_config: QueryJobConfig) -> Result<u64, ClientError> {
        Ok(query_job::submit(&self.sql_pool, &JobConfig::Query(query_job_config)).await?)
    }

    /// Submits a cancellation request for a query job.
    ///
    /// This method is idempotent: if a cancellation has already been requested for the job, it's a
    /// no-op that returns `Ok(())`.
    ///
    /// # Returns
    ///
    /// `Ok(())` on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`ClientError::QueryJobNotFound`] if the job doesn't exist.
    /// * [`ClientError::QueryJobAlreadyTerminated`] if the job has already succeeded, failed, or
    ///   been killed.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::get_job_config`]'s errors, including [`ClientError::QueryJobNotFound`] if the job
    ///   doesn't exist or is an extraction job.
    /// * [`query_job::request_cancellation`]'s errors.
    pub async fn cancel_query_job(&self, query_job_id: u64) -> Result<(), ClientError> {
        self.get_job_config(query_job_id).await?;
        match query_job::request_cancellation(&self.sql_pool, query_job_id).await? {
            None => Err(ClientError::QueryJobNotFound(query_job_id)),
            Some(Cancellability::Cancellable | Cancellability::CancellationRequested) => Ok(()),
            Some(Cancellability::NotCancellable) => {
                Err(ClientError::QueryJobAlreadyTerminated(query_job_id))
            }
        }
    }

    /// Retrieves the status of a previously submitted query job.
    ///
    /// # Returns
    ///
    /// The current status of the job on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`ClientError::QueryJobNotFound`] if the job doesn't exist.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`query_job::get_status`]'s errors.
    pub async fn get_status(&self, query_job_id: u64) -> Result<QueryJobStatus, ClientError> {
        query_job::get_status(&self.sql_pool, query_job_id)
            .await?
            .ok_or(ClientError::QueryJobNotFound(query_job_id))
    }

    /// Waits for a query job to reach a terminal status.
    ///
    /// # Returns
    ///
    /// The terminal status of the job on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`job_polling::wait_for_status`]'s errors, including [`ClientError::QueryJobNotFound`] if
    ///   the job doesn't exist.
    /// * [`query_job::get_status`]'s errors.
    pub(super) async fn wait_for_query_job_termination(
        &self,
        query_job_id: u64,
    ) -> Result<QueryJobStatus, ClientError> {
        let sql_pool = self.sql_pool.clone();
        job_polling::wait_for_status(
            &self.get_api_server_config().query_job_polling,
            async move || query_job::get_status(&sql_pool, query_job_id).await,
            || ClientError::QueryJobNotFound(query_job_id),
            query_termination_poll_result,
        )
        .await
    }

    /// Waits until a query job finishes or cancellation is requested.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`job_polling::wait_for_status`]'s errors, including:
    ///   * [`ClientError::QueryJobNotFound`] if the job doesn't exist.
    ///   * [`ClientError::QueryNotSucceeded`] if the query terminates unsuccessfully or
    ///     cancellation has been requested.
    /// * [`query_job::get_status`]'s errors.
    pub(super) async fn wait_for_query_success(
        &self,
        query_job_id: u64,
    ) -> Result<(), ClientError> {
        let sql_pool = self.sql_pool.clone();
        job_polling::wait_for_status(
            &self.get_api_server_config().query_job_polling,
            async move || query_job::get_status(&sql_pool, query_job_id).await,
            || ClientError::QueryJobNotFound(query_job_id),
            query_success_poll_result,
        )
        .await
        .map(|_| ())
    }

    /// Waits for hit publication or query success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`job_polling::wait_for_status`]'s errors, including [`ClientError::QueryJobNotFound`] if
    ///   the job doesn't exist and [`ClientError::QueryNotSucceeded`] if the job fails or is
    ///   cancelled without published hits.
    /// * [`query_job::get_status`]'s errors.
    /// * [`Collection::find_one`]'s errors.
    /// * [`published_hits_poll_result`]'s errors.
    pub(super) async fn wait_for_published_hits(
        &self,
        query_job_id: u64,
        collection: &Collection<Document>,
    ) -> Result<(), ClientError> {
        use std::sync::Arc;
        use std::sync::OnceLock;

        use clp_rust_utils::search_results::HITS_READY_MARKER_ID;
        use mongodb::bson::doc;

        let sql_pool = self.sql_pool.clone();
        let collection = collection.clone();
        let publication = Arc::new(OnceLock::new());
        let publication_slot = Arc::clone(&publication);
        job_polling::wait_for_status(
            &self.get_api_server_config().query_job_polling,
            async move || {
                let status = query_job::get_status(&sql_pool, query_job_id).await?;
                if let Some(status) = status
                    && let Some(outcome) = check_hit_publication(status, async {
                        let marker = collection
                            .find_one(doc! { "_id": HITS_READY_MARKER_ID })
                            .await?;
                        Ok(marker.is_some())
                    })
                    .await
                {
                    publication_slot
                        .set(outcome)
                        .expect("polling stops after a publication outcome is set");
                }
                Ok(status)
            },
            || ClientError::QueryJobNotFound(query_job_id),
            |status| published_hits_poll_result(status, publication.get()),
        )
        .await
        .map(|_| ())
    }

    /// Loads the configuration of a previously submitted query job.
    ///
    /// # Returns
    ///
    /// The stored configuration decoded as [`QueryJobConfig`] on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`ClientError::QueryJobNotFound`] if the job doesn't exist or is an extraction job.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::Query::fetch_optional`]'s errors.
    /// * [`sqlx::Row::try_get`]'s errors.
    /// * [`rmp_serde::from_slice`]'s errors.
    pub(super) async fn get_job_config(
        &self,
        query_job_id: u64,
    ) -> Result<QueryJobConfig, ClientError> {
        let row = sqlx::query(&format!(
            "SELECT job_config FROM `{QUERY_JOBS_TABLE_NAME}` WHERE id = ?"
        ))
        .bind(query_job_id)
        .fetch_optional(&self.sql_pool)
        .await?
        .ok_or(ClientError::QueryJobNotFound(query_job_id))?;
        let msgpack: &[u8] = row.try_get("job_config")?;
        match rmp_serde::from_slice(msgpack)? {
            JobConfig::Query(config) => Ok(config),
            JobConfig::Extract(_) => Err(ClientError::QueryJobNotFound(query_job_id)),
        }
    }

    /// # Returns
    ///
    /// A reference to the API server configuration.
    ///
    /// # Panics
    ///
    /// Panics if `self.config.api_server` is `None`.
    const fn get_api_server_config(
        &self,
    ) -> &clp_rust_utils::clp_config::package::config::ApiServer {
        self.config
            .api_server
            .as_ref()
            .expect("api_server configuration is missing")
    }
}

/// # Returns
///
/// [`ControlFlow::Break`] with `Ok(())` if the status is terminal, or [`ControlFlow::Continue`]
/// otherwise.
const fn query_termination_poll_result(
    status: QueryJobStatus,
) -> ControlFlow<Result<(), ClientError>> {
    if status.is_terminal() {
        ControlFlow::Break(Ok(()))
    } else {
        ControlFlow::Continue(())
    }
}

/// # Returns
///
/// [`ControlFlow::Break`] with `Ok(())` on success, or [`ControlFlow::Continue`] if the query is
/// pending or running.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`ClientError::QueryNotSucceeded`] if the query terminates unsuccessfully or cancellation has
///   been requested. The error is returned as [`Err`] inside [`ControlFlow::Break`].
const fn query_success_poll_result(status: QueryJobStatus) -> ControlFlow<Result<(), ClientError>> {
    match status {
        QueryJobStatus::Succeeded => ControlFlow::Break(Ok(())),
        QueryJobStatus::Failed
        | QueryJobStatus::CancelRequested
        | QueryJobStatus::Cancelling
        | QueryJobStatus::Cancelled
        | QueryJobStatus::Killed => ControlFlow::Break(Err(ClientError::QueryNotSucceeded)),
        QueryJobStatus::Running | QueryJobStatus::Pending => ControlFlow::Continue(()),
    }
}

/// # Returns
///
/// A publication outcome for a found marker or a lookup error. Returns `None` when the job already
/// succeeded or the marker is absent.
async fn check_hit_publication(
    status: QueryJobStatus,
    marker_lookup: impl Future<Output = Result<bool, mongodb::error::Error>> + Send,
) -> Option<Result<(), mongodb::error::Error>> {
    if status == QueryJobStatus::Succeeded {
        return None;
    }
    match marker_lookup.await {
        Ok(true) => Some(Ok(())),
        Ok(false) => None,
        Err(error) => Some(Err(error)),
    }
}

/// # Returns
///
/// [`ControlFlow::Break`] with the publication outcome when it is available. Otherwise, uses the
/// query status to decide when to stop polling.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`query_success_poll_result`]'s errors.
///
/// ## Forwarded from values
///
/// * The error in `publication`, as [`ClientError::Mongo`].
fn published_hits_poll_result(
    status: QueryJobStatus,
    publication: Option<&Result<(), mongodb::error::Error>>,
) -> ControlFlow<Result<(), ClientError>> {
    publication.cloned().map_or_else(
        || query_success_poll_result(status),
        |outcome| ControlFlow::Break(outcome.map_err(ClientError::Mongo)),
    )
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::ops::ControlFlow;

    use clp_rust_utils::job_config::Aggregation;
    use clp_rust_utils::job_config::QueryJobStatus as Status;
    use clp_rust_utils::job_config::QueryOutput;
    use clp_rust_utils::job_config::ResultsCacheOutput;

    use super::QueryOutputConfig;
    use super::check_hit_publication;
    use super::published_hits_poll_result;
    use super::query_success_poll_result;
    use super::query_termination_poll_result;
    use crate::error::ClientError;

    #[test]
    fn query_output_config_converts_to_the_matching_query_output() {
        use clp_rust_utils::types::PositiveI64;

        let max_num_results = NonZeroU32::new(7);
        let aggregation = Some(Aggregation::CountByTime {
            bucket_size_millisecs: PositiveI64::new(60_000).expect("60,000 is positive"),
        });
        for (output, expected) in [
            (
                QueryOutputConfig::ResultsCache {
                    max_num_results,
                    aggregation,
                },
                QueryOutput::ResultsCache(ResultsCacheOutput {
                    max_num_results,
                    aggregation,
                }),
            ),
            (QueryOutputConfig::File {}, QueryOutput::File {}),
        ] {
            assert_eq!(
                QueryOutput::from(output.clone()),
                expected,
                "output: {output:?}"
            );
        }
    }

    #[test]
    fn query_termination_poll_result_maps_every_status() {
        for (status, expected) in [
            (Status::Pending, ControlFlow::Continue(())),
            (Status::Running, ControlFlow::Continue(())),
            (Status::Succeeded, ControlFlow::Break(())),
            (Status::Failed, ControlFlow::Break(())),
            (Status::CancelRequested, ControlFlow::Continue(())),
            (Status::Cancelling, ControlFlow::Continue(())),
            (Status::Cancelled, ControlFlow::Break(())),
            (Status::Killed, ControlFlow::Break(())),
        ] {
            assert_eq!(
                query_termination_poll_result(status)
                    .map_break(|result| result.expect("the policy should not return an error")),
                expected,
                "status: {status:?}"
            );
        }
    }

    #[test]
    fn query_success_poll_result_maps_every_status() {
        let not_succeeded = ControlFlow::Break(Err(()));
        for (status, expected) in [
            (Status::Pending, ControlFlow::Continue(())),
            (Status::Running, ControlFlow::Continue(())),
            (Status::Succeeded, ControlFlow::Break(Ok(()))),
            (Status::Failed, not_succeeded),
            (Status::CancelRequested, not_succeeded),
            (Status::Cancelling, not_succeeded),
            (Status::Cancelled, not_succeeded),
            (Status::Killed, not_succeeded),
        ] {
            let result = query_success_poll_result(status).map_break(|result| {
                result.map_err(|error| {
                    assert!(
                        matches!(error, ClientError::QueryNotSucceeded),
                        "status {status:?} returned {error:?}"
                    );
                })
            });
            assert_eq!(result, expected, "status: {status:?}");
        }
    }

    #[tokio::test]
    async fn published_hits_accepts_query_success_without_looking_for_the_marker() {
        let outcome = check_hit_publication(Status::Succeeded, async {
            panic!("a successful flat query does not need a marker lookup")
        })
        .await;
        assert!(matches!(
            published_hits_poll_result(Status::Succeeded, outcome.as_ref()),
            ControlFlow::Break(Ok(()))
        ));
    }

    #[tokio::test]
    async fn published_hits_waits_for_the_marker_while_the_query_is_active() {
        for status in [Status::Pending, Status::Running] {
            let unpublished = check_hit_publication(status, async { Ok(false) }).await;
            let published = check_hit_publication(status, async { Ok(true) }).await;
            assert!(matches!(
                published_hits_poll_result(status, unpublished.as_ref()),
                ControlFlow::Continue(())
            ));
            assert!(matches!(
                published_hits_poll_result(status, published.as_ref()),
                ControlFlow::Break(Ok(()))
            ));
        }
    }

    #[tokio::test]
    async fn published_hits_remains_readable_after_failure_or_cancellation() {
        for status in [
            Status::Failed,
            Status::CancelRequested,
            Status::Cancelling,
            Status::Cancelled,
            Status::Killed,
        ] {
            let unpublished = check_hit_publication(status, async { Ok(false) }).await;
            assert!(matches!(
                published_hits_poll_result(status, unpublished.as_ref()),
                ControlFlow::Break(Err(ClientError::QueryNotSucceeded))
            ));
            let published = check_hit_publication(status, async { Ok(true) }).await;
            assert!(matches!(
                published_hits_poll_result(status, published.as_ref()),
                ControlFlow::Break(Ok(()))
            ));
        }
    }

    #[tokio::test]
    async fn published_hits_preserves_marker_lookup_errors_after_query_failure() {
        let outcome = check_hit_publication(Status::Failed, async {
            Err(mongodb::error::Error::custom("marker lookup failed"))
        })
        .await;
        let result = published_hits_poll_result(Status::Failed, outcome.as_ref());
        assert!(
            matches!(result, ControlFlow::Break(Err(ClientError::Mongo(error)))
            if error.get_custom::<&str>().copied() == Some("marker lookup failed"))
        );
    }
}
