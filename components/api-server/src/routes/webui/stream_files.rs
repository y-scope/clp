//! Routes that extract stream files for the `WebUI`'s log viewer.

use axum::extract::State;
use clp_rust_utils::http::Json;
use clp_rust_utils::http::JsonBodyErrors;
use clp_rust_utils::http::Problem;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::routes::AppState;
use crate::routes::NoQueryParams;
use crate::routes::Query;
use crate::routes::webui::log_unexpected_error;
use crate::webui_client::StreamFileExtraction;
use crate::webui_client::StreamFileMetadata;
use crate::webui_client::WebuiClient;

/// Factory function.
///
/// # Returns
///
/// A newly created [`OpenApiRouter`] with all stream-file routes registered.
pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(extract_stream_file))
}

#[utoipa::path(
    post,
    path = "/stream_files/extract",
    description = "Extracts a JSON stream file that contains the log event at `log_event_idx` in \
        the archive with ID `archive_id`. Only the clp-s storage engine is supported. If the \
        results cache already has such a stream file, returns its metadata directly; otherwise \
        submits an extraction job, waits for it to finish, and returns the metadata of the stream \
        file it extracted. The wait is bounded by \
        `api_server.stream_file_extraction_timeout_secs`; the job keeps running when the timeout \
        is reached.",
    request_body(content = StreamFileExtraction),
    responses(
        (status = OK, body = StreamFileMetadata),
        (
            status = BAD_REQUEST, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The request contains an unknown query parameter, the body is not valid \
                JSON or could not be read, the storage engine isn't clp-s, or `log_event_idx` \
                exceeds `i64::MAX`."
        ),
        (
            status = NOT_FOUND, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The extraction job succeeded, but none of the archive's stream files \
                contains the log event"
        ),
        JsonBodyErrors,
        (
            status = UNPROCESSABLE_ENTITY, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The request body doesn't match the schema, including when a field has \
                the wrong JSON type, `archive_id` isn't a UUID, `log_event_idx` is negative, \
                `dataset` isn't a valid dataset name, or the body has an unknown field (e.g., \
                `extract_job_type`)"
        ),
        (
            status = INTERNAL_SERVER_ERROR, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The extraction job failed, was killed, was cancelled, or disappeared \
                from the query jobs table before it finished; or a database, results-cache, or S3 \
                request failed"
        ),
        (
            status = GATEWAY_TIMEOUT, body = Problem, content_type = Problem::CONTENT_TYPE,
            description = "The extraction job didn't finish within \
                `api_server.stream_file_extraction_timeout_secs`"
        )
    )
)]
async fn extract_stream_file(
    State(client): State<WebuiClient>,
    _: Query<NoQueryParams>,
    Json(extraction): Json<StreamFileExtraction>,
) -> Result<Json<StreamFileMetadata>, Problem> {
    let metadata = client
        .extract_stream_file(extraction)
        .await
        .inspect_err(|err| log_unexpected_error("extract_stream_file", err))?;
    Ok(Json(metadata))
}
