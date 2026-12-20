mod query;
mod webui;

use axum::body::Bytes;
use axum::extract::FromRef;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Sse;
use axum::response::sse::Event;
use axum::response::sse::KeepAlive;
use axum::routing::get;
use clp_rust_utils::api_server::streaming_query::StreamingQueryConfig;
use clp_rust_utils::api_server::streaming_query::StreamingQueryEventData;
use clp_rust_utils::http::Json;
use clp_rust_utils::http::JsonBodyErrors;
use clp_rust_utils::http::Path;
use clp_rust_utils::http::Problem;
use clp_rust_utils::job_config::QueryJobConfig;
use clp_rust_utils::logs_input::LogsInputError;
use clp_rust_utils::timeline::Bucket;
use futures::Stream;
use futures::StreamExt;
use serde::Deserialize;
use serde::Serialize;
use tower_http::cors::Any;
use tower_http::cors::CorsLayer;
use utoipa::IntoParams;
use utoipa::OpenApi;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use self::query::NoQueryParams;
use self::query::Query;
use crate::client::Client;
use crate::client::ClientError;
use crate::client::QueryConfig;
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
        .split_for_parts();
    let api_json = api.to_json()?;
    let public_routes = public_routes
        .route(
            "/openapi.json",
            get(|_: Query<NoQueryParams>| async { (StatusCode::OK, api_json) }),
        )
        .method_not_allowed_fallback(Problem::method_not_allowed())
        .layer(CorsLayer::new().allow_origin(Any));
    let (webui_routes, _) = webui::router().split_for_parts();
    Ok(public_routes
        .merge(webui_routes.method_not_allowed_fallback(Problem::method_not_allowed()))
        .fallback(Problem::route_not_found())
        .with_state(state))
}

// `utoipa::OpenApi` triggers `clippy::needless_for_each`
#[allow(clippy::needless_for_each)]
mod api_doc {
    // Using `super::...` can cause `super` to appear as a tag in the generated OpenAPI
    // documentation. Importing the paths directly prevents this issue.
    use super::__path_cancel_query;
    use super::__path_health;
    use super::__path_query;
    use super::__path_query_results;
    use super::__path_query_timeline;
    use super::__path_stream_query;
    use super::OpenApi;
    use super::OpenApiRouter;
    use super::webui;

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
            cancel_query
        )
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

/// Query parameters for the query results endpoint.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
struct QueryResultsParams {
    /// When `true`, each SSE event contains the raw result document from the results cache
    /// serialized as JSON (including metadata such as the timestamp and the original file path);
    /// otherwise, each event contains only the log message. Only applies to query jobs whose
    /// results are buffered in `MongoDB`.
    #[serde(default)]
    raw_docs: bool,

    /// When `true`, streams `MongoDB` results by descending timestamp and ascending event ID.
    /// Otherwise, the results are streamed without sorting.
    #[serde(default)]
    sorted: bool,
}

impl From<ClientError> for Problem {
    fn from(err: ClientError) -> Self {
        let status = match err {
            ClientError::ClpDb(
                db_error @ (clp_db::Error::DatasetNotFound | clp_db::Error::DatasetDeleted),
            ) => return Self::new(StatusCode::NOT_FOUND, db_error.to_string()),
            ClientError::QueryJobNotFound(_)
            | ClientError::LogEventNotFound { .. }
            | ClientError::LogsInput(LogsInputError::NotFound(_)) => StatusCode::NOT_FOUND,
            ClientError::QueryJobAlreadyTerminated(_) | ClientError::QueryResultsNotStored(_) => {
                StatusCode::CONFLICT
            }
            ClientError::InvalidInput(_)
            | ClientError::LogsInput(LogsInputError::OutsideMountPoint(_)) => {
                StatusCode::BAD_REQUEST
            }
            ClientError::StreamExtractionTimeout(_) => StatusCode::GATEWAY_TIMEOUT,
            ClientError::Sql(_)
            | ClientError::ClpDb(_)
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
            | ClientError::Telemetry(_) => return Self::internal_server_error(),
        };
        Self::new(status, err.to_string())
    }
}

#[utoipa::path(
    get,
    path = "/health",
    responses(
        (status = OK, body = String),
        (status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "Unknown query parameter.")
    )
)]
async fn health(_: Query<NoQueryParams>) -> String {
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
        (status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The request contains an unknown query parameter, or the body is invalid \
                JSON or could not be read."),
        JsonBodyErrors,
        (status = UNPROCESSABLE_ENTITY, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The JSON body has missing or unknown fields, or fields with invalid \
                types or values (e.g., an empty `query.datasets` or `query.query_string`, a \
                `query.time_range` whose begin timestamp exceeds its end timestamp, or a \
                non-positive `output.max_num_results`)."),
        (status = INTERNAL_SERVER_ERROR, body = Problem, content_type = Problem::CONTENT_TYPE)
    )
)]
async fn query(
    State(client): State<Client>,
    _: Query<NoQueryParams>,
    Json(query_config): Json<QueryConfig>,
) -> Result<Json<QueryResultsUri>, Problem> {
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
        (status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The request contains an unknown query parameter, or the body is invalid \
                JSON or could not be read."),
        JsonBodyErrors,
        (status = UNPROCESSABLE_ENTITY, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The JSON body has missing or unknown fields (including `output`, which \
                only `POST /query` takes), or fields with invalid types or values (e.g., an empty \
                `query.datasets` or `query.query_string`, or a `query.time_range` whose begin \
                timestamp exceeds its end timestamp)."),
        (status = INTERNAL_SERVER_ERROR, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The query's session couldn't be opened, or its job couldn't be \
                submitted.")
    )
)]
async fn stream_query(
    State(client): State<Client>,
    _: Query<NoQueryParams>,
    Json(streaming_query_config): Json<StreamingQueryConfig>,
) -> Result<SseResponse<impl Stream<Item = Result<Bytes, serde_json::Error>> + use<>>, Problem> {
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
        Problem::internal_server_error()
    })??;
    Ok(SseResponse::new(event_stream))
}

#[utoipa::path(
    get,
    path = "/query_results/{query_job_id}",
    description = "Streams the results of a previously submitted query as Server-Sent Events \
        (SSE). For results-cache queries with a limit and a timeline, final hits may arrive \
        before the timeline finishes. Receiving hits does not imply that the job succeeded. \
        Published hits remain available if the job fails or is cancelled.",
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
        (status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The query job ID is invalid, or a query parameter is unknown, repeated, \
                or has an invalid value."),
        (
            status = NOT_FOUND, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "No query job with the given ID was found."
        ),
        (
            status = CONFLICT, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The query job streamed its results to a network listener, so they \
                aren't stored."
        ),
        (status = INTERNAL_SERVER_ERROR, body = Problem, content_type = Problem::CONTENT_TYPE)
    )
)]
async fn query_results(
    State(client): State<Client>,
    Query(params): Query<QueryResultsParams>,
    Path(query_job_id): Path<u64>,
) -> Result<Sse<impl Stream<Item = Result<Event, ClientError>>>, Problem> {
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
            return Err(ClientError::MalformedData);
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
        (status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The query job ID is invalid, the request contains an unknown query \
                parameter, or the job has no timeline configuration."),
        (status = NOT_FOUND, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "No query job with the given ID was found."),
        (status = INTERNAL_SERVER_ERROR, body = Problem, content_type = Problem::CONTENT_TYPE)
    )
)]
async fn query_timeline(
    State(client): State<Client>,
    _: Query<NoQueryParams>,
    Path(query_job_id): Path<u64>,
) -> Result<Sse<impl Stream<Item = Result<Event, axum::BoxError>>>, Problem> {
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
        (status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The query job ID is invalid or a query parameter is unknown."),
        (
            status = NOT_FOUND, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "No query job with the given ID was found."
        ),
        (
            status = CONFLICT, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The query job with the given ID has terminated without being cancelled."
        ),
        (status = INTERNAL_SERVER_ERROR, body = Problem, content_type = Problem::CONTENT_TYPE)
    )
)]
async fn cancel_query(
    State(client): State<Client>,
    _: Query<NoQueryParams>,
    Path(query_job_id): Path<u64>,
) -> Result<StatusCode, Problem> {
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use axum::body::Body;
    use axum::http::HeaderValue;
    use axum::http::Method;
    use axum::http::Request;
    use axum::http::StatusCode;
    use axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN;
    use axum::http::header::ACCESS_CONTROL_REQUEST_METHOD;
    use axum::http::header::CONTENT_TYPE;
    use axum::http::header::ORIGIN;
    use axum::response::IntoResponse;
    use clp_rust_utils::clp_config::package::config::Config;
    use clp_rust_utils::clp_config::package::config::Package;
    use clp_rust_utils::clp_config::package::config::StorageEngine;
    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::job_config::QueryJobStatus;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn routes_reject_unknown_query_parameters() -> anyhow::Result<()> {
        let app = clp_s_app_with_lazy_clients().await;
        for (method, uri) in [
            (Method::GET, "/?sort=true"),
            (Method::GET, "/health?sort=true"),
            (Method::GET, "/openapi.json?sort=true"),
            (Method::POST, "/query?sort=true"),
            (Method::POST, "/query/stream?sort=true"),
            (Method::GET, "/query_results/42?sort=true"),
            (Method::GET, "/query_results/bad?sort=true"),
            (Method::GET, "/query_results/42/timeline?sort=true"),
            (Method::DELETE, "/query/42?sort=true"),
            (Method::POST, "/compression/jobs?sort=true"),
            (Method::GET, "/metadata/datasets?sort=true"),
            (
                Method::GET,
                "/metadata/time_range?datasets=default&s%6Frt=true",
            ),
            (Method::GET, "/metadata/space_savings?sort=true"),
            (Method::GET, "/metadata/ingested_time_range?sort=true"),
            (
                Method::GET,
                "/metadata/column_metadata/default/timestamp?sort=true",
            ),
            (Method::GET, "/metadata/compression_jobs?sort=true"),
            (Method::GET, "/os/ls?path=/&sort=true"),
            (Method::POST, "/stream_files/extract?sort=true"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
            let problem = get_problem(response).await;
            assert_eq!(problem.parameter.as_deref(), Some("sort"), "{uri}");
            assert_eq!(problem.title, "Unknown query parameter", "{uri}");
            assert!(
                problem.problem_type.ends_with("#unknown-query-parameter"),
                "{uri}"
            );
            assert!(problem.detail.contains("`sort`"), "{uri}");
        }
        Ok(())
    }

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
                Problem::from(error).into_response().status(),
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
    }

    #[tokio::test]
    async fn query_rejects_a_network_output_with_unprocessable_entity() -> anyhow::Result<()> {
        let app = clp_s_app_with_lazy_clients().await;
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
        let detail = get_problem(response).await.detail;
        assert!(
            detail.contains("output.type: unknown variant `network`"),
            "{detail}"
        );
        Ok(())
    }

    /// Builds the application router for the CLP-S storage engine, with clients whose `MySQL` and
    /// `MongoDB` connections are only established on first use, and a query result listener bound
    /// to a loopback port.
    async fn clp_s_app_with_lazy_clients() -> axum::Router {
        use std::net::Ipv4Addr;
        use std::net::SocketAddr;
        use std::num::NonZeroU64;
        use std::sync::Arc;

        use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
        use non_empty_string::NonEmptyString;
        use query_result_listener::listener::ListenerConfig;
        use query_result_listener::listener::ResultListener;

        let config = Config {
            package: Package {
                storage_engine: StorageEngine::ClpS,
            },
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

    async fn get_problem(response: axum::response::Response) -> Problem {
        assert_eq!(response.headers()[CONTENT_TYPE], "application/problem+json");
        let status = response.status();

        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("failed to read body")
            .to_bytes();
        let problem: Problem = serde_json::from_slice(&bytes).expect("expected problem details");
        assert_eq!(problem.status, status);
        problem
    }

    #[tokio::test]
    async fn cors_allows_any_origin_on_public_routes_but_not_on_webui_routes() -> anyhow::Result<()>
    {
        let app = clp_s_app_with_lazy_clients().await;

        let any_origin = HeaderValue::from_static("*");
        let public = Some(&any_origin);
        let webui = "/metadata/time_range";
        let unsupported = StatusCode::METHOD_NOT_ALLOWED;
        for (method, uri, status, origin) in [
            (Method::GET, "/health", StatusCode::OK, public),
            (Method::OPTIONS, "/health", StatusCode::OK, public),
            (Method::POST, "/health", unsupported, public),
            (Method::GET, webui, StatusCode::OK, None),
            (Method::OPTIONS, webui, unsupported, None),
            (Method::POST, webui, unsupported, None),
        ] {
            let mut request = Request::builder()
                .method(&method)
                .uri(uri)
                .header(ORIGIN, "https://unrelated.example");
            if method == Method::OPTIONS {
                request = request.header(ACCESS_CONTROL_REQUEST_METHOD, "GET");
            }
            let response = app.clone().oneshot(request.body(Body::empty())?).await?;
            assert_eq!(response.status(), status, "{method} {uri}");
            assert_eq!(
                response.headers().get(ACCESS_CONTROL_ALLOW_ORIGIN),
                origin,
                "{method} {uri}"
            );
            if status == unsupported {
                get_problem(response).await;
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn timestamp_column_names_route_rejects_invalid_dataset_name() -> anyhow::Result<()> {
        let app = clp_s_app_with_lazy_clients().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/metadata/column_metadata/bad-name/timestamp")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let problem = get_problem(response).await;
        let parse_error = "bad-name"
            .parse::<DatasetName>()
            .expect_err("name should be an invalid dataset name");
        assert!(
            problem.detail.contains(&parse_error.to_string()),
            "unexpected problem: {problem:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn client_errors_map_to_their_statuses() -> anyhow::Result<()> {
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
                ClientError::ClpDb(clp_db::Error::DatasetNotFound),
                StatusCode::NOT_FOUND,
            ),
            (
                ClientError::ClpDb(clp_db::Error::DatasetDeleted),
                StatusCode::NOT_FOUND,
            ),
            (
                ClientError::ClpDb(clp_db::Error::Sqlx(sqlx::Error::PoolTimedOut)),
                StatusCode::INTERNAL_SERVER_ERROR,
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
            let response = Problem::from(error).into_response();
            assert_eq!(response.status(), expected_status, "error: {description}");
            let problem = get_problem(response).await;
            if expected_status == StatusCode::INTERNAL_SERVER_ERROR {
                assert_eq!(problem.detail, "An internal server error occurred.");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn stream_file_extraction_route_rejects_an_index_above_i64_max() -> anyhow::Result<()> {
        let app = clp_s_app_with_lazy_clients().await;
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
        let response = Problem::from(ClientError::LogsInput(error)).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(get_problem(response).await.detail, expected);
    }

    #[tokio::test]
    async fn stream_extraction_timeout_maps_to_gateway_timeout_with_its_message() {
        let error = ClientError::StreamExtractionTimeout(1800);
        let expected = error.to_string();
        let response = Problem::from(error).into_response();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(get_problem(response).await.detail, expected);
    }
}
