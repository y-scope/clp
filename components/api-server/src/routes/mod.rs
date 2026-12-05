mod webui;

use std::num::NonZeroU64;

use axum::Json;
use axum::body::Bytes;
use axum::extract::FromRef;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::response::Sse;
use axum::response::sse::Event;
use axum::response::sse::KeepAlive;
use axum::routing::get;
use clp_rust_utils::api_server::streaming_query::StreamingQueryConfig;
use clp_rust_utils::api_server::streaming_query::StreamingQueryEventData;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::ExtractJobConfig;
use clp_rust_utils::job_config::QueryJobConfig;
use clp_rust_utils::logs_input::LogsInputError;
use clp_rust_utils::timeline::Bucket;
use clp_rust_utils::types::ArchiveUuid;
use futures::Stream;
use futures::StreamExt;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use thiserror::Error;
use tower_http::cors::Any;
use tower_http::cors::CorsLayer;
use utoipa::IntoParams;
use utoipa::OpenApi;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::client::Client;
use crate::client::ClientError;
use crate::client::CompressionUsage;
use crate::client::CompressionUsageParams;
use crate::client::QueryConfig;
use crate::client::ValidatedCompressionUsageParams;
use crate::extraction_job;
use crate::extraction_job::ExtractionFailureStatus;
pub use crate::sse::SseEncoding;
use crate::sse::SseResponse;
use crate::webui_client::WebuiClient;

/// Shared application state passed to all route handlers.
#[derive(Clone)]
pub struct AppState {
    /// Client for the public API routes.
    pub client: Client,
    /// Client for the `WebUI`'s routes.
    pub webui_client: WebuiClient,
}

impl FromRef<AppState> for Client {
    fn from_ref(state: &AppState) -> Self {
        state.client.clone()
    }
}

impl FromRef<AppState> for WebuiClient {
    fn from_ref(state: &AppState) -> Self {
        state.webui_client.clone()
    }
}

/// Factory method to create an Axum router configured with all API routes.
///
/// # Returns
///
/// A newly created [`axum::Router`] instance configured with all application routes.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`utoipa::openapi::OpenApi::to_json`]'s errors.
pub fn from_app_state(state: AppState) -> Result<axum::Router, serde_json::Error> {
    let (public_routes, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .route("/", get(health))
        .routes(routes!(health))
        .routes(routes!(query))
        .routes(routes!(stream_query))
        .routes(routes!(query_results))
        .routes(routes!(query_timeline))
        .routes(routes!(cancel_query))
        .routes(routes!(extract_archive))
        .routes(routes!(compression_usage))
        .split_for_parts();
    let api_json = api.to_json()?;
    let public_routes = public_routes
        .route(
            "/openapi.json",
            get(|| async { (StatusCode::OK, api_json) }),
        )
        .layer(CorsLayer::new().allow_origin(Any));
    let (webui_routes, _) = webui::router().split_for_parts();
    Ok(public_routes.merge(webui_routes).with_state(state))
}

// `utoipa::OpenApi` triggers `clippy::needless_for_each`
#[allow(clippy::needless_for_each)]
mod api_doc {
    // Using `super::...` can cause `super` to appear as a tag in the generated OpenAPI
    // documentation. Importing the paths directly prevents this issue.
    use super::__path_cancel_query;
    use super::__path_compression_usage;
    use super::__path_extract_archive;
    use super::__path_health;
    use super::__path_query;
    use super::__path_query_results;
    use super::__path_query_timeline;
    use super::__path_stream_query;
    use super::CompressionUsage;
    use super::OpenApi;
    use super::OpenApiRouter;
    use super::webui;
    use crate::client::CompressionJobStatus;

    #[derive(utoipa::OpenApi)]
    #[openapi(
        info(
            title = "API Server",
            description = "API Server for CLP",
            contact(name = "YScope")
        ),
        paths(
            health,
            query,
            stream_query,
            query_results,
            query_timeline,
            cancel_query,
            extract_archive,
            compression_usage
        ),
        components(schemas(CompressionUsage, CompressionJobStatus))
    )]
    pub struct ApiDoc;

    /// The `WebUI`'s `OpenAPI` document: [`ApiDoc`] extended with the routes that back the `WebUI`.
    pub struct WebUiApiDoc;

    impl OpenApi for WebUiApiDoc {
        fn openapi() -> utoipa::openapi::OpenApi {
            let (_, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
                .merge(webui::router())
                .split_for_parts();
            api
        }
    }
}
pub use api_doc::*;

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct QueryResultsUri {
    /// The uri to get the query results.
    query_results_uri: String,
}

/// Request body for the archive extraction endpoint.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ArchiveExtraction {
    /// The dataset containing the archive.
    #[serde(deserialize_with = "deserialize_required_dataset")]
    #[schema(value_type = String)]
    dataset: DatasetName,

    /// The UUID of the archive to extract.
    #[schema(value_type = String, format = "uuid")]
    archive_id: ArchiveUuid,

    /// The target uncompressed chunk size in bytes. Omit or set to `null` to extract one chunk.
    #[schema(value_type = Option<u64>, minimum = 1)]
    target_chunk_size: Option<NonZeroU64>,
}

impl From<ArchiveExtraction> for ExtractJobConfig {
    fn from(extraction: ArchiveExtraction) -> Self {
        Self {
            dataset: extraction.dataset,
            archive_uuid: extraction.archive_id,
            target_chunk_size: extraction.target_chunk_size,
        }
    }
}

/// The result of a successful archive extraction.
#[derive(Serialize, ToSchema)]
struct ArchiveExtractionResult {
    /// The ID of the successful extraction job.
    job_id: u64,
}

/// The result of an unsuccessful archive extraction.
#[derive(Serialize, ToSchema)]
struct ArchiveExtractionFailure {
    /// The ID of the unsuccessful extraction job.
    job_id: u64,

    /// The terminal status of the extraction job.
    status: ExtractionFailureStatus,
}

impl IntoResponse for extraction_job::Outcome {
    fn into_response(self) -> Response {
        match self {
            Self::Succeeded { job_id } => Json(ArchiveExtractionResult { job_id }).into_response(),
            Self::Unsuccessful { job_id, status } => {
                let status_code = match status {
                    ExtractionFailureStatus::Cancelled => StatusCode::CONFLICT,
                    ExtractionFailureStatus::Failed | ExtractionFailureStatus::Killed => {
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                };
                (
                    status_code,
                    Json(ArchiveExtractionFailure { job_id, status }),
                )
                    .into_response()
            }
        }
    }
}

/// Query parameters for the query results endpoint.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct QueryResultsParams {
    /// When `true`, each SSE event contains the raw result document from the results cache
    /// serialized as JSON (including metadata such as the timestamp and the original file path);
    /// otherwise, each event contains only the log message. Only applies to query jobs whose
    /// results are buffered in `MongoDB`.
    #[serde(default)]
    raw_docs: bool,

    /// When `true`, results buffered in `MongoDB` are streamed sorted by timestamp descending;
    /// otherwise, they're streamed in insertion order. Only applies to query jobs with results
    /// buffered in `MongoDB`.
    #[serde(default)]
    sorted: bool,
}

/// Generic errors for request handlers.
#[derive(Error, Debug)]
enum HandlerError {
    #[error("Internal server error")]
    InternalServer,
    #[error("Not found")]
    NotFound,
    #[error("Conflict")]
    Conflict,
    #[error("Bad request: {0}")]
    BadRequest(String),
    #[error("Gateway timeout: {0}")]
    GatewayTimeout(String),
}

impl From<axum::Error> for HandlerError {
    fn from(_: axum::Error) -> Self {
        Self::InternalServer
    }
}

impl From<ClientError> for HandlerError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::QueryJobNotFound(_)
            | ClientError::DatasetNotFound(_)
            | ClientError::LogEventNotFound { .. }
            | ClientError::LogsInput(LogsInputError::NotFound(_)) => Self::NotFound,
            ClientError::QueryJobAlreadyTerminated(_) | ClientError::QueryResultsNotStored(_) => {
                Self::Conflict
            }
            ClientError::InvalidInput(_)
            | ClientError::LogsInput(LogsInputError::OutsideMountPoint(_)) => {
                Self::BadRequest(format!("{err}"))
            }
            ClientError::StreamExtractionTimeout(_) => Self::GatewayTimeout(format!("{err}")),
            ClientError::Sql(_)
            | ClientError::Mongo(_)
            | ClientError::QueryNotSucceeded
            | ClientError::Io(_)
            | ClientError::MalformedData
            | ClientError::TimelineNotCommitted(_)
            | ClientError::Timeline(_)
            | ClientError::QueryResultSession(_)
            | ClientError::TaskJoin(_)
            | ClientError::Aws { .. }
            | ClientError::ExtractionJobFailed { .. }
            | ClientError::ExtractionJobNotFound(_)
            | ClientError::LogsInput(
                LogsInputError::MountPointUnavailable(_)
                | LogsInputError::RelativeContainerPath(_)
                | LogsInputError::UnsupportedName(_)
                | LogsInputError::Unresolvable { .. },
            )
            | ClientError::CompressionJobIdOutOfRange(_)
            | ClientError::Telemetry(_) => Self::InternalServer,
        }
    }
}

/// Converts [`HandlerError`] into an HTTP response.
impl IntoResponse for HandlerError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::NotFound => StatusCode::NOT_FOUND.into_response(),
            Self::Conflict => StatusCode::CONFLICT.into_response(),
            Self::InternalServer => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
            Self::GatewayTimeout(msg) => (StatusCode::GATEWAY_TIMEOUT, msg).into_response(),
        }
    }
}

#[utoipa::path(
    get,
    path = "/health",
    responses((status = OK, body = String))
)]
async fn health() -> String {
    "API server is running".to_owned()
}

#[utoipa::path(
    post,
    path = "/query",
    description = "Submits a new query job.",
    request_body(
        content= QueryConfig,
        example = json!({
            "query": {
                "datasets": ["default"],
                "query_string": "*",
                "time_range": {
                    "begin_timestamp_millisecs": 0,
                    "end_timestamp_millisecs": 17_356_896
                },
                "ignore_case": true
            },
            "output": {"type": "results_cache", "max_num_results": 100}
        })),
    responses(
        (
            status = OK,
            body = QueryResultsUri,
            description = "The URI to fetch the results of the submitted query.",
            example = json!({"query_results_uri":"query_results/1"})
        ),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "The request body is not valid JSON or could not be read."),
        (status = PAYLOAD_TOO_LARGE, body = String, content_type = "text/plain",
            description = "The request body exceeds the configured size limit."),
        (status = UNSUPPORTED_MEDIA_TYPE, body = String, content_type = "text/plain",
            description = "The Content-Type header is missing or is not a JSON media type."),
        (status = UNPROCESSABLE_ENTITY, body = String, content_type = "text/plain",
            description = "The JSON body has missing or unknown fields, or fields with invalid \
                types or values (e.g., an empty `query.datasets` or `query.query_string`, a \
                `query.time_range` whose begin timestamp exceeds its end timestamp, or a \
                non-positive `output.max_num_results`)."),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn query(
    State(client): State<Client>,
    Json(query_config): Json<QueryConfig>,
) -> Result<Json<QueryResultsUri>, HandlerError> {
    tracing::info!("Submitting query: {:?}", query_config);
    let query_job_config = QueryJobConfig::from(query_config);
    let query_job_id = match client.submit_query(query_job_config).await {
        Ok(id) => {
            tracing::info!("Submitted query job ID: {}", id);
            id
        }
        Err(err) => {
            tracing::error!("Failed to submit query: {:?}", err);
            return Err(err.into());
        }
    };
    let uri = format!("query_results/{query_job_id}");
    Ok(Json(QueryResultsUri {
        query_results_uri: uri,
    }))
}

#[utoipa::path(
    post,
    path = "/extract",
    description = "Extracts an archive's ordered JSON stream to the configured stream output and \
        waits for the extraction job to finish. Only the clp-s storage engine is supported. A \
        client disconnect does not cancel a submitted job.",
    request_body(content = ArchiveExtraction),
    responses(
        (status = OK, body = ArchiveExtractionResult),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "The request body isn't valid JSON or couldn't be read, or the storage \
                engine isn't clp-s."),
        (status = CONFLICT, body = ArchiveExtractionFailure,
            description = "The extraction job was cancelled."),
        (status = PAYLOAD_TOO_LARGE, body = String, content_type = "text/plain",
            description = "The request body exceeds the configured size limit."),
        (status = UNSUPPORTED_MEDIA_TYPE, body = String, content_type = "text/plain",
            description = "The Content-Type header is missing or isn't a JSON media type."),
        (status = UNPROCESSABLE_ENTITY, body = String, content_type = "text/plain",
            description = "The JSON body has missing or unknown fields, or invalid values such as \
                an invalid dataset name, a non-UUID archive ID, or a non-positive chunk size."),
        (status = INTERNAL_SERVER_ERROR, body = ArchiveExtractionFailure,
            description = "The extraction job failed or was killed. If submission or polling \
                failed, the response body is empty."),
    )
)]
async fn extract_archive(
    State(client): State<Client>,
    Json(extraction): Json<ArchiveExtraction>,
) -> Result<Response, HandlerError> {
    let archive_uuid = extraction.archive_id;
    let outcome = client
        .extract_archive(extraction.into())
        .await
        .inspect_err(|error| {
            tracing::error!(
                archive_uuid = % archive_uuid,
                error = % error,
                "Archive extraction failed."
            );
        })?;
    Ok(outcome.into_response())
}

/// Deserializes a dataset name without accepting the default from a `null` value.
///
/// # Type Parameters
///
/// * `'deserializer` - The lifetime of data borrowed by the deserializer.
/// * `DeserializerType` - The deserializer type.
///
/// # Returns
///
/// The validated dataset name on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`String::deserialize`]'s errors.
/// * [`DatasetName::try_from`]'s errors, as [`serde::de::Error::custom`].
fn deserialize_required_dataset<'deserializer, DeserializerType: Deserializer<'deserializer>>(
    deserializer: DeserializerType,
) -> Result<DatasetName, DeserializerType::Error> {
    DatasetName::try_from(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

#[utoipa::path(
    post,
    path = "/query/stream",
    description = "Submits a new query job and streams its results back as Server-Sent Events \
        (SSE) in the same response while the job runs. If the client disconnects before the query \
        job terminates, the job's cancellation is requested.",
    request_body(
        content = StreamingQueryConfig,
        example = json!({
            "query": {
                "datasets": ["default"],
                "query_string": "*",
                "time_range": {
                    "begin_timestamp_millisecs": 0,
                    "end_timestamp_millisecs": 17_356_896
                },
                "ignore_case": true
            }
        })),
    responses(
        (
            status = OK,
            body = StreamingQueryEventData,
            content_type = "text/event-stream",
            description = "The API server streams query results using Server-Sent Events. The \
                schema describes the `data` field of each event.\n\n\
                - `job` is the first event. Its `StreamingQueryJobEvent` payload identifies the \
                query job.\n\
                - Each unnamed event carries one result in a `StreamingQueryResultEvent` payload. \
                Results from different archives can arrive in any order.\n\
                - `end` closes the stream and reports the job's terminal status in a \
                `StreamingQueryEndEvent` payload. If the job failed, the status is `Failed`.\n\
                - `error` closes the stream in place of `end` if the API server encounters an \
                error after job submission, such as a failure to read the job's status. The \
                `StreamingQueryErrorEvent` payload reports the server error. The server requests \
                cancellation, but the job may still be running when you receive the event.",
            example = "event: job\ndata: {\"query_job_id\":1}\n\ndata: \
                {\"archive_id\":\"018e90e5-8b2a-4a61-a2fc-cac799936caf\",\
                \"timestamp_millisecs\":1633036800000,\"message\":\"Example log message\"}\n\n\
                event: end\ndata: {\"status\":\"Succeeded\",\"num_results_emitted\":1}\n\n"
        ),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "The request body is not valid JSON or could not be read."),
        (status = PAYLOAD_TOO_LARGE, body = String, content_type = "text/plain",
            description = "The request body exceeds the configured size limit."),
        (status = UNSUPPORTED_MEDIA_TYPE, body = String, content_type = "text/plain",
            description = "The Content-Type header is missing or is not a JSON media type."),
        (status = UNPROCESSABLE_ENTITY, body = String, content_type = "text/plain",
            description = "The JSON body has missing or unknown fields (including `output`, which \
                only `POST /query` takes), or fields with invalid types or values (e.g., an empty \
                `query.datasets` or `query.query_string`, or a `query.time_range` whose begin \
                timestamp exceeds its end timestamp)."),
        (status = INTERNAL_SERVER_ERROR,
            description = "The query's session couldn't be opened, or its job couldn't be \
                submitted.")
    )
)]
async fn stream_query(
    State(client): State<Client>,
    Json(streaming_query_config): Json<StreamingQueryConfig>,
) -> Result<SseResponse<impl Stream<Item = Result<Bytes, serde_json::Error>> + use<>>, HandlerError>
{
    tracing::info!(
        query = ? streaming_query_config.query,
        "Submitting a streaming query."
    );
    // Spawned so that the submission runs to completion even if the client disconnects meanwhile,
    // which drops this handler: the task's output, including the stream of the submitted job's
    // events, is then dropped, which requests the job's cancellation. The task logs its own outcome
    // for the same reason.
    let submission = tokio::spawn(async move {
        client
            .submit_streaming_query(streaming_query_config.query)
            .await
            .inspect_err(|error| {
                tracing::error!(error = % error, "Failed to submit a streaming query.");
            })
    });
    let event_stream = submission.await.map_err(|error| {
        tracing::error!(error = % error, "The task submitting a streaming query failed.");
        HandlerError::InternalServer
    })??;
    Ok(SseResponse::new(event_stream))
}

#[utoipa::path(
    get,
    path = "/query_results/{query_job_id}",
    description = "Streams the results of a previously submitted query as Server-Sent Events \
        (SSE).",
    params(QueryResultsParams),
    responses(
        (
            status = OK,
            body = String,
            content_type = "text/event-stream",
            description = "Server-Sent Events stream of query results. Each event contains a \
                single line of the query result in JSON format.",
            example = r#"data: {"timestamp": 1633036800, "message": "Example log message"}\n"#
        ),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "The query job ID or query parameters are invalid."),
        (
            status = NOT_FOUND,
            description = "No query job with the given ID was found."
        ),
        (
            status = CONFLICT,
            description = "The query job streamed its results to a network listener, so they \
                aren't stored."
        ),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn query_results(
    State(client): State<Client>,
    Path(query_job_id): Path<u64>,
    Query(params): Query<QueryResultsParams>,
) -> Result<Sse<impl Stream<Item = Result<Event, HandlerError>>>, HandlerError> {
    tracing::info!("Fetching results for query job ID: {}", query_job_id);
    let results_stream = match client
        .fetch_results(query_job_id, params.raw_docs, params.sorted)
        .await
    {
        Ok(stream) => {
            tracing::info!(
                "Successfully initiated result stream for query job ID {}",
                query_job_id
            );
            stream
        }
        Err(err) => {
            tracing::error!(
                "Failed to fetch results for query job ID {}: {:?}",
                query_job_id,
                err
            );
            return Err(err.into());
        }
    };
    let event_stream = results_stream.map(|res| {
        let message = res?;
        let trimmed_message = message.trim();
        if trimmed_message.lines().count() != 1 {
            tracing::error!("Received malformed log line:\n{}", trimmed_message);
            return Err(HandlerError::InternalServer);
        }
        Ok(Event::default().data(trimmed_message))
    });
    Ok(Sse::new(event_stream).keep_alive(KeepAlive::default()))
}

#[utoipa::path(
    get,
    path = "/query_results/{query_job_id}/timeline",
    description = "Streams committed timeline buckets as Server-Sent Events (SSE).",
    responses(
        (
            status = OK,
            body = Bucket,
            content_type = "text/event-stream",
            description = "Each event contains one timeline bucket in JSON format.",
            example = r#"data: {"timestamp": 1633036800000, "count": 42}\n"#
        ),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "The query job ID is invalid or the job has no timeline configuration."),
        (status = NOT_FOUND, description = "No query job with the given ID was found."),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn query_timeline(
    State(client): State<Client>,
    Path(query_job_id): Path<u64>,
) -> Result<Sse<impl Stream<Item = Result<Event, HandlerError>>>, HandlerError> {
    let buckets = client
        .fetch_timeline(query_job_id)
        .await
        .inspect_err(|error| {
            tracing::error!(query_job_id, error = ? error, "Failed to fetch timeline.");
        })?;
    let events = buckets.map(|bucket| Ok(Event::default().json_data(bucket?)?));
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

#[utoipa::path(
    delete,
    path = "/query/{query_job_id}",
    description = "Cancels a previously submitted query job.",
    responses(
        (
            status = OK,
            description = "The cancellation request was submitted successfully."
        ),
        (
            status = NOT_FOUND,
            description = "No query job with the given ID was found."
        ),
        (
            status = CONFLICT,
            description = "The query job with the given ID has terminated without being cancelled."
        ),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "The query job ID is invalid."),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn cancel_query(
    State(client): State<Client>,
    Path(query_job_id): Path<u64>,
) -> Result<StatusCode, HandlerError> {
    tracing::info!("Cancelling query job ID: {}", query_job_id);
    match client.cancel_query_job(query_job_id).await {
        Ok(()) => {
            tracing::info!(
                "Successfully submitted cancellation request for query job ID: {}",
                query_job_id
            );
            Ok(StatusCode::OK)
        }
        Err(err) => {
            tracing::error!("Failed to cancel query job ID {}: {:?}", query_job_id, err);
            Err(err.into())
        }
    }
}

#[utoipa::path(
    get,
    path = "/usage/compression",
    description = "Gets resource usage statistics for compression jobs \
        within the given time range.",
    params(CompressionUsageParams),
    responses(
        (status = OK, body = Vec<CompressionUsage>),
        (status = BAD_REQUEST, body = String, content_type = "text/plain",
            description = "Invalid query parameters \
            (e.g., time_range_begin_millisecs > time_range_end_millisecs, \
            missing required fields)"),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn compression_usage(
    State(client): State<Client>,
    Query(params): Query<CompressionUsageParams>,
) -> Result<Json<Vec<CompressionUsage>>, HandlerError> {
    let validated = ValidatedCompressionUsageParams::try_from(params)?;
    tracing::info!(
        "Fetching compression usage: begin={}, end={}, job_statuses={:?}",
        validated.time_range_begin.timestamp_millis(),
        validated.time_range_end.timestamp_millis(),
        validated.job_statuses,
    );
    Ok(Json(
        client
            .get_compression_usage(&validated)
            .await
            .inspect_err(|err| {
                tracing::error!("Failed to fetch compression usage: {:?}", err);
            })?,
    ))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use axum::body::Body;
    use axum::http::HeaderValue;
    use axum::http::Method;
    use axum::http::Request;
    use axum::http::StatusCode;
    use axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN;
    use axum::http::header::CONTENT_TYPE;
    use axum::http::header::ORIGIN;
    use axum::routing::get;
    use clp_rust_utils::clp_config::package::config::Config;
    use clp_rust_utils::clp_config::package::config::Package;
    use clp_rust_utils::clp_config::package::config::StorageEngine;
    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::job_config::QueryJobStatus;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn timeline_errors_preserve_details_and_map_to_internal_server_error() {
        let error = ClientError::from(clp_rust_utils::timeline::Error::NegativeCount { count: -1 });
        assert!(matches!(
            error,
            ClientError::Timeline(clp_rust_utils::timeline::Error::NegativeCount { count: -1 })
        ));
        assert!(
            error
                .to_string()
                .contains("timeline count must be nonnegative, got -1")
        );
        for error in [error, ClientError::TimelineNotCommitted(42)] {
            assert_eq!(
                HandlerError::from(error).into_response().status(),
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
    }

    #[tokio::test]
    async fn query_rejects_a_network_output_with_unprocessable_entity() -> anyhow::Result<()> {
        let app = app_with_lazy_clients(StorageEngine::ClpS).await;
        let body = serde_json::json!({
            "query": {"datasets": ["default"], "query_string": "*"},
            "output": {
                "type": "network",
                "host": "localhost",
                "port": 8080,
                "session_token": "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11",
            },
        });

        let response = app
            .oneshot(
                Request::post("/query")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))?,
            )
            .await?;

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response.headers()["content-type"],
            "text/plain; charset=utf-8"
        );
        let response_body = get_body(response).await;
        assert!(
            response_body.contains("output.type: unknown variant `network`"),
            "{response_body}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn archive_extraction_rejects_the_clp_storage_engine() -> anyhow::Result<()> {
        let app = app_with_lazy_clients(StorageEngine::Clp).await;
        let body = serde_json::json!({
            "dataset": "default",
            "archive_id": "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11",
            "target_chunk_size": 1,
        });
        let response = app
            .oneshot(
                Request::post("/extract")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))?,
            )
            .await?;

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            get_body(response).await,
            "Invalid input: stream extraction requires the clp-s storage engine"
        );
        Ok(())
    }

    #[tokio::test]
    async fn archive_extraction_rejects_nonpositive_chunk_sizes() -> anyhow::Result<()> {
        let app = app_with_lazy_clients(StorageEngine::ClpS).await;
        for target_chunk_size in [0, -1] {
            let body = serde_json::json!({
                "dataset": "default",
                "archive_id": "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11",
                "target_chunk_size": target_chunk_size,
            });
            let response = app
                .clone()
                .oneshot(
                    Request::post("/extract")
                        .header(CONTENT_TYPE, "application/json")
                        .body(Body::from(body.to_string()))?,
                )
                .await?;
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            let response_body = get_body(response).await;
            assert!(
                response_body.contains("target_chunk_size:"),
                "{response_body}"
            );
        }
        Ok(())
    }

    #[test]
    fn archive_extraction_converts_to_job_config() -> anyhow::Result<()> {
        let dataset: DatasetName = "logs".parse()?;
        let archive_id: ArchiveUuid = "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11".parse()?;

        for target_chunk_size in [None, NonZeroU64::new(256)] {
            let config = ExtractJobConfig::from(ArchiveExtraction {
                dataset: dataset.clone(),
                archive_id,
                target_chunk_size,
            });
            assert_eq!(config.dataset, dataset);
            assert_eq!(config.archive_uuid, archive_id);
            assert_eq!(config.target_chunk_size, target_chunk_size);
        }
        Ok(())
    }

    #[tokio::test]
    async fn archive_extraction_reports_terminal_outcomes_distinct_from_service_errors()
    -> anyhow::Result<()> {
        const JOB_ID: u64 = 42;

        let response = extraction_job::Outcome::Succeeded { job_id: JOB_ID }.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&get_body(response).await)?,
            serde_json::json!({"job_id": JOB_ID}),
        );

        for (status, status_code, status_name) in [
            (
                ExtractionFailureStatus::Cancelled,
                StatusCode::CONFLICT,
                "cancelled",
            ),
            (
                ExtractionFailureStatus::Failed,
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed",
            ),
            (
                ExtractionFailureStatus::Killed,
                StatusCode::INTERNAL_SERVER_ERROR,
                "killed",
            ),
        ] {
            let response = extraction_job::Outcome::Unsuccessful {
                job_id: JOB_ID,
                status,
            }
            .into_response();
            assert_eq!(response.status(), status_code);
            assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&get_body(response).await)?,
                serde_json::json!({"job_id": JOB_ID, "status": status_name}),
            );
        }

        let response =
            HandlerError::from(ClientError::ExtractionJobNotFound(JOB_ID)).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(get_body(response).await, "");
        Ok(())
    }

    /// Builds a minimal Axum app that validates compression usage params via
    /// [`TryFrom<CompressionUsageParams>`] and returns the resolved status integer codes on
    /// success. No real database is needed.
    fn compression_usage_test_app() -> axum::Router {
        axum::Router::new().route(
            "/usage/compression",
            get(|Query(params): Query<CompressionUsageParams>| async move {
                let validated = ValidatedCompressionUsageParams::try_from(params)?;
                let codes: Vec<i32> = validated.job_statuses.into_iter().map(i32::from).collect();
                Ok::<_, HandlerError>(axum::Json(codes))
            }),
        )
    }

    /// Builds the application router for the given storage engine, with clients whose `MySQL` and
    /// `MongoDB` connections are only established on first use, and a query result listener bound
    /// to a loopback port.
    async fn app_with_lazy_clients(storage_engine: StorageEngine) -> axum::Router {
        use std::net::Ipv4Addr;
        use std::net::SocketAddr;
        use std::num::NonZeroU64;
        use std::sync::Arc;

        use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
        use non_empty_string::NonEmptyString;
        use query_result_listener::listener::ListenerConfig;
        use query_result_listener::listener::ResultListener;

        let config = Config {
            package: Package { storage_engine },
            ..Config::default()
        };
        let mongodb_client = mongodb::Client::with_uri_str("mongodb://localhost:27017")
            .await
            .expect("the MongoDB URI should be valid");
        let sql_pool = sqlx::mysql::MySqlPoolOptions::new()
            .connect_lazy("mysql://localhost/clp-db")
            .expect("the MySQL URI should be valid");
        let query_result_listener = ResultListener::bind(ListenerConfig {
            bind_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            advertised_host: NonEmptyString::from_static_str("127.0.0.1"),
            handshake_timeout_sec: NonZeroU64::MIN,
        })
        .expect("binding a loopback listener should succeed");
        from_app_state(AppState {
            client: Client::new(
                config.clone(),
                mongodb_client.clone(),
                sql_pool.clone(),
                Arc::new(query_result_listener),
            ),
            webui_client: WebuiClient::new(config, sql_pool, mongodb_client).await,
        })
        .expect("the OpenAPI document should serialize")
    }

    async fn get_body(response: axum::response::Response) -> String {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        String::from_utf8(bytes.to_vec()).expect("body is not utf-8")
    }

    #[tokio::test]
    async fn cors_allows_any_origin_on_public_routes_but_not_on_webui_routes() -> anyhow::Result<()>
    {
        let app = app_with_lazy_clients(StorageEngine::ClpS).await;

        let public_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .header(ORIGIN, "https://unrelated.example")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(public_response.status(), StatusCode::OK);
        assert_eq!(
            public_response.headers().get(ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&HeaderValue::from_static("*"))
        );

        let webui_response = app
            .oneshot(
                Request::builder()
                    .uri("/metadata/time_range")
                    .header(ORIGIN, "https://unrelated.example")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(webui_response.status(), StatusCode::OK);
        assert_eq!(
            webui_response.headers().get(ACCESS_CONTROL_ALLOW_ORIGIN),
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn timestamp_column_names_route_rejects_invalid_dataset_name() -> anyhow::Result<()> {
        let app = app_with_lazy_clients(StorageEngine::ClpS).await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/metadata/column_metadata/bad-name/timestamp")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        let parse_error = "bad-name"
            .parse::<DatasetName>()
            .expect_err("name should be an invalid dataset name");
        assert!(
            body.contains(&parse_error.to_string()),
            "unexpected body: {body}"
        );
        Ok(())
    }

    #[test]
    fn client_errors_map_to_their_statuses() -> anyhow::Result<()> {
        use clp_rust_utils::types::SessionToken;
        use query_result_listener::SessionError;

        for (error, expected_status) in [
            (ClientError::QueryJobNotFound(1), StatusCode::NOT_FOUND),
            (
                ClientError::QueryJobAlreadyTerminated(1),
                StatusCode::CONFLICT,
            ),
            (ClientError::QueryResultsNotStored(1), StatusCode::CONFLICT),
            (
                ClientError::QueryResultSession(SessionError::TokenCollision(
                    SessionToken::generate(),
                )),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                ClientError::DatasetNotFound("logs".parse()?),
                StatusCode::NOT_FOUND,
            ),
            (
                ClientError::LogEventNotFound {
                    archive_id: "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11".parse()?,
                    log_event_idx: 42,
                },
                StatusCode::NOT_FOUND,
            ),
            (
                ClientError::MalformedData,
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                ClientError::ExtractionJobFailed {
                    job_id: 1,
                    status: QueryJobStatus::Failed,
                },
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                ClientError::ExtractionJobNotFound(1),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                ClientError::LogsInput(LogsInputError::NotFound(PathBuf::from("/app.log"))),
                StatusCode::NOT_FOUND,
            ),
            (
                ClientError::LogsInput(LogsInputError::Unresolvable {
                    path: PathBuf::from("/loop-link"),
                    source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
                }),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                ClientError::LogsInput(LogsInputError::MountPointUnavailable(
                    std::io::Error::from(std::io::ErrorKind::NotFound),
                )),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                ClientError::CompressionJobIdOutOfRange(u64::MAX),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ] {
            let description = format!("{error:?}");
            assert_eq!(
                HandlerError::from(error).into_response().status(),
                expected_status,
                "error: {description}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn stream_file_extraction_route_rejects_an_index_above_i64_max() -> anyhow::Result<()> {
        let app = app_with_lazy_clients(StorageEngine::ClpS).await;
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/stream_files/extract")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "archive_id": "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11",
                            "log_event_idx": i64::MAX.unsigned_abs() + 1,
                        })
                        .to_string(),
                    ))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[tokio::test]
    async fn logs_input_path_outside_mount_point_maps_to_bad_request_with_its_message() {
        let error = LogsInputError::OutsideMountPoint(PathBuf::from("/outside-link"));
        let expected = error.to_string();
        let response = HandlerError::from(ClientError::LogsInput(error)).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(get_body(response).await, expected);
    }

    #[tokio::test]
    async fn stream_extraction_timeout_maps_to_gateway_timeout_with_its_message() {
        let error = ClientError::StreamExtractionTimeout(1800);
        let expected = error.to_string();
        let response = HandlerError::from(error).into_response();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(get_body(response).await, expected);
    }

    #[tokio::test]
    async fn reject_begin_greater_than_end() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=200&\
                         time_range_end_millisecs=100",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(body.contains("time_range_begin_millisecs must be <= time_range_end_millisecs"));
        Ok(())
    }

    #[tokio::test]
    async fn reject_unknown_job_status() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=UNKNOWN",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(body.contains("Unknown job_status: UNKNOWN"));
        Ok(())
    }

    #[tokio::test]
    async fn accept_lowercase_job_status() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=succeeded",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = get_body(response).await;
        assert_eq!(body, "[2]"); // succeeded → 2
        Ok(())
    }

    #[tokio::test]
    async fn accept_valid_params_with_defaults() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = get_body(response).await;
        assert_eq!(body, "[2,3]"); // SUCCEEDED, FAILED
        Ok(())
    }

    #[tokio::test]
    async fn accept_comma_separated_job_status() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=SUCCEEDED,RUNNING",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = get_body(response).await;
        assert_eq!(body, "[2,1]"); // SUCCEEDED, RUNNING
        Ok(())
    }

    #[tokio::test]
    async fn accept_spaces_around_commas() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=SUCCEEDED%2C+FAILED",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = get_body(response).await;
        assert_eq!(body, "[2,3]"); // SUCCEEDED, FAILED
        Ok(())
    }

    #[tokio::test]
    async fn accept_trailing_comma() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=SUCCEEDED,",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = get_body(response).await;
        assert_eq!(body, "[2]"); // trailing comma ignored
        Ok(())
    }

    #[tokio::test]
    async fn accept_single_job_status() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=FAILED",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = get_body(response).await;
        assert_eq!(body, "[3]");
        Ok(())
    }

    #[tokio::test]
    async fn reject_missing_time_range_begin_millisecs() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/usage/compression?time_range_end_millisecs=100")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(
            body.contains("time_range_begin_millisecs") || body.contains("deserialize"),
            "expected error about missing time_range_begin_millisecs, got: {body}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn reject_empty_job_status() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(
            body.contains("at least one valid status"),
            "expected error about empty job_status, got: {body}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn reject_zero_limit() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&limit=0",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(
            body.contains("limit must be > 0"),
            "expected error about limit, got: {body}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn reject_negative_limit() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&limit=-1",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(
            body.contains("limit must be > 0"),
            "expected error about limit, got: {body}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn reject_duplicate_job_status() -> anyhow::Result<()> {
        let app = compression_usage_test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/usage/compression?time_range_begin_millisecs=0&\
                         time_range_end_millisecs=100&job_status=SUCCEEDED,SUCCEEDED",
                    )
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = get_body(response).await;
        assert!(
            body.contains("Duplicate job_status"),
            "expected error about duplicate job_status, got: {body}"
        );
        Ok(())
    }
}
