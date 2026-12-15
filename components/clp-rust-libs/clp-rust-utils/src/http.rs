//! HTTP problem details and request extractors shared by the API server and log ingestor.

use std::error::Error;

use axum::extract::FromRequest;
use axum::extract::FromRequestParts;
use axum::extract::path::ErrorKind;
use axum::extract::rejection::JsonRejection;
use axum::extract::rejection::PathRejection;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde::Serialize;
use serde_with::TryFromInto;
use serde_with::serde_as;
use utoipa::ToSchema;

/// An RFC 9457 problem. Clients should use `type` and `status` to identify the problem and display
/// `detail` to the user.
#[serde_as]
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct Problem {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    #[serde_as(as = "TryFromInto<u16>")]
    #[schema(value_type = u16)]
    pub status: StatusCode,
    pub detail: String,
    /// The unrecognized query parameter, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub parameter: Option<String>,
}

impl Problem {
    pub const CONTENT_TYPE: &str = "application/problem+json";

    /// # Returns
    ///
    /// A problem identified by its HTTP status, with a client-facing explanation.
    #[must_use]
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            problem_type: "about:blank".to_owned(),
            title: status.canonical_reason().unwrap_or("HTTP error").to_owned(),
            status,
            detail: detail.into(),
            parameter: None,
        }
    }

    /// # Returns
    ///
    /// A generic error that keeps internal diagnostics out of the response.
    #[must_use]
    pub fn internal_server_error() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "An internal server error occurred.",
        )
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (
            self.status,
            [(CONTENT_TYPE, Self::CONTENT_TYPE)],
            axum::Json(self),
        )
            .into_response()
    }
}

impl From<JsonRejection> for Problem {
    fn from(error: JsonRejection) -> Self {
        let status = error.status();
        let detail = match &error {
            JsonRejection::JsonSyntaxError(_) => "The request body is not valid JSON.".to_owned(),
            JsonRejection::JsonDataError(_) => error
                .source()
                .map_or_else(|| "Invalid JSON body.".to_owned(), ToString::to_string),
            JsonRejection::MissingJsonContentType(_) => {
                "Expected a JSON Content-Type header.".to_owned()
            }
            JsonRejection::BytesRejection(_) if status == StatusCode::PAYLOAD_TOO_LARGE => {
                "The request body exceeds the size limit.".to_owned()
            }
            _ => "Could not read the request body.".to_owned(),
        };
        Self::new(status, detail)
    }
}

impl From<PathRejection> for Problem {
    fn from(error: PathRejection) -> Self {
        if error.status().is_server_error() {
            tracing::error!(%error, "Failed to extract path parameters.");
            return Self::internal_server_error();
        }
        if let PathRejection::FailedToDeserializePathParams(ref params) = error
            && let ErrorKind::ParseError { value, .. } = params.kind()
        {
            return Self::new(error.status(), format!("Invalid path parameter `{value}`."));
        }
        Self::new(error.status(), error.body_text())
    }
}

/// Axum's JSON extractor with problem details for rejected requests.
///
/// # Type Parameters
///
/// * `T` - The JSON body type.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(Problem))]
pub struct Json<T>(pub T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

/// Axum's path extractor with problem details for rejected requests.
///
/// # Type Parameters
///
/// * `T` - The path parameters.
#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(Problem))]
pub struct Path<T>(pub T);

/// Errors common to all endpoints that accept a JSON body.
#[derive(utoipa::IntoResponses)]
pub enum JsonBodyErrors {
    /// The request body exceeds the configured size limit.
    #[response(status = PAYLOAD_TOO_LARGE, content_type = Problem::CONTENT_TYPE)]
    PayloadTooLarge(Problem),
    /// The Content-Type header is missing or is not a JSON media type.
    #[response(status = UNSUPPORTED_MEDIA_TYPE, content_type = Problem::CONTENT_TYPE)]
    UnsupportedMediaType(Problem),
}

/// # Type Parameters
///
/// * `S` - The router's state.
///
/// # Returns
///
/// The router with problem details for unmatched paths and unsupported methods.
pub fn with_error_fallbacks<S: Clone + Send + Sync + 'static>(
    router: axum::Router<S>,
) -> axum::Router<S> {
    router
        .fallback(async || {
            Problem::new(StatusCode::NOT_FOUND, "No route matches the request path.")
        })
        .method_not_allowed_fallback(async || {
            Problem::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "This method is not supported for the requested path.",
            )
        })
}
