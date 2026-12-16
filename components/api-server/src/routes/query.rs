//! Query extraction with RFC 9457 errors for invalid parameters.

use std::error::Error;

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use clp_rust_utils::http::Problem;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use utoipa::IntoParams;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct NoQueryParams {}

pub(super) struct Query<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + IntoParams> FromRequestParts<S> for Query<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let error = match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(params) => return Ok(Self(params.0)),
            Err(error) => error,
        };

        // Axum's rejection doesn't expose the unknown key separately from the message.
        let names: Vec<_> = T::into_params(|| None)
            .into_iter()
            .map(|p| p.name)
            .collect();
        let query = parts.uri.query().unwrap_or_default();
        let Some((key, _)) = url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| names.iter().all(|name| name != key))
        else {
            let detail = error
                .source()
                .map_or_else(|| "Invalid query string.".to_owned(), ToString::to_string);
            return Err(Problem::new(error.status(), detail));
        };

        let detail = if names.is_empty() {
            format!("Unknown query parameter `{key}`. This endpoint accepts no query parameters.")
        } else {
            format!(
                "Unknown query parameter `{key}`. Expected one of: {}.",
                names.join(", ")
            )
        };
        Err(Problem {
            problem_type: "https://docs.yscope.com/clp/main/user-docs/\
                guides-using-the-api-server#unknown-query-parameter".to_owned(),
            title: "Unknown query parameter".to_owned(),
            status: StatusCode::BAD_REQUEST,
            detail,
            parameter: Some(key.into_owned()),
        })
    }
}
