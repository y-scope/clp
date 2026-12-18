//! Routes that serve read-only metadata about the CLP package's datasets, archives, and jobs.

use std::collections::HashSet;

use axum::Json;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use clp_db::SpaceSavings;
use clp_rust_utils::archive::ArchiveTimestampRange;
use clp_rust_utils::dataset::DatasetName;
use serde::Deserialize;
use serde::Deserializer;
use serde::de::Error as _;
use utoipa::IntoParams;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::routes::AppState;
use crate::routes::HandlerError;
use crate::routes::webui::log_unexpected_error;
use crate::webui_client::CompressionBatchPage;
use crate::webui_client::CompressionMetadata;
use crate::webui_client::IngestionMetadata;
use crate::webui_client::WebuiClient;

/// Factory function.
///
/// # Returns
///
/// A newly created [`OpenApiRouter`] with all metadata routes registered.
pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(datasets))
        .routes(routes!(time_range))
        .routes(routes!(space_savings))
        .routes(routes!(ingested_time_range))
        .routes(routes!(timestamp_column_names))
        .routes(routes!(compression_metadata))
        .routes(routes!(ingestion_metadata))
        .routes(routes!(compression_batches))
}

/// Query parameters for the time range endpoint.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
struct TimeRangeParams {
    /// Comma-separated list of dataset names.
    #[serde(default, deserialize_with = "deserialize_datasets")]
    #[param(value_type = Option<String>)]
    datasets: Vec<DatasetName>,
}

/// Path parameters for the timestamp column names endpoint.
///
/// # NOTE
///
/// * [`DatasetName`] deserializes through `Option<String>`, and axum's top-level path deserializer
///   doesn't support optional values, so extracting `Path<DatasetName>` directly fails for every
///   request. Deserializing the dataset name as a struct field avoids this.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Path)]
struct TimestampColumnNamesPath {
    /// The name of the dataset whose timestamp column names to get.
    #[param(value_type = String)]
    dataset_name: DatasetName,
}

/// Query parameters for paging through an ingestion job's compression jobs.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
struct CompressionBatchParams {
    /// Return only compression jobs with IDs lower than this one.
    before_id: Option<i32>,
}

#[utoipa::path(
    get,
    path = "/metadata/datasets",
    description = "Gets the names of all live datasets.",
    responses(
        (status = OK, body = Vec<String>),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn datasets(
    State(client): State<WebuiClient>,
) -> Result<Json<Vec<DatasetName>>, HandlerError> {
    let names = client
        .get_dataset_names()
        .await
        .inspect_err(|err| log_unexpected_error("datasets", err))?;
    Ok(Json(names))
}

#[utoipa::path(
    get,
    path = "/metadata/time_range",
    description = "Gets the earliest and latest log entry timestamps across the given datasets.",
    params(TimeRangeParams),
    responses(
        (
            status = OK,
            body = Option<ArchiveTimestampRange>,
            description = "The time range, or `null` when the datasets have no archives, including \
                when no datasets are given."
        ),
        (status = BAD_REQUEST, description = "Invalid dataset name, or unknown query parameter"),
        (status = NOT_FOUND, description = "Dataset not found or marked as deleted"),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn time_range(
    State(client): State<WebuiClient>,
    Query(params): Query<TimeRangeParams>,
) -> Result<Json<Option<ArchiveTimestampRange>>, HandlerError> {
    let time_range = client
        .get_time_range(&params.datasets)
        .await
        .inspect_err(|err| log_unexpected_error("time_range", err))?;
    Ok(Json(time_range))
}

#[utoipa::path(
    get,
    path = "/metadata/space_savings",
    description = "Gets aggregated space-savings statistics (total uncompressed and compressed \
        sizes) across all live datasets.",
    responses(
        (status = OK, body = SpaceSavings),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn space_savings(
    State(client): State<WebuiClient>,
) -> Result<Json<SpaceSavings>, HandlerError> {
    let space_savings = client
        .get_space_savings()
        .await
        .inspect_err(|err| log_unexpected_error("space_savings", err))?;
    Ok(Json(space_savings))
}

#[utoipa::path(
    get,
    path = "/metadata/ingested_time_range",
    description = "Gets the earliest and latest log entry timestamps across all live datasets.",
    responses(
        (
            status = OK,
            body = Option<ArchiveTimestampRange>,
            description = "The time range, or `null` when no data has been ingested yet."
        ),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn ingested_time_range(
    State(client): State<WebuiClient>,
) -> Result<Json<Option<ArchiveTimestampRange>>, HandlerError> {
    let ingested_time_range = client
        .get_ingested_time_range()
        .await
        .inspect_err(|err| log_unexpected_error("ingested_time_range", err))?;
    Ok(Json(ingested_time_range))
}

#[utoipa::path(
    get,
    path = "/metadata/column_metadata/{dataset_name}/timestamp",
    description = "Gets the timestamp column names for a given dataset.",
    params(TimestampColumnNamesPath),
    responses(
        (status = OK, body = Vec<String>),
        (status = BAD_REQUEST, description = "Invalid dataset name"),
        (status = NOT_FOUND, description = "Dataset not found or marked as deleted"),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn timestamp_column_names(
    State(client): State<WebuiClient>,
    Path(TimestampColumnNamesPath { dataset_name }): Path<TimestampColumnNamesPath>,
) -> Result<Json<Vec<String>>, HandlerError> {
    let names = client
        .get_timestamp_column_names(&dataset_name)
        .await
        .inspect_err(|err| log_unexpected_error("timestamp_column_names", err))?;
    Ok(Json(names))
}

#[utoipa::path(
    get,
    path = "/metadata/ingestion_jobs",
    description = "Lists ingestion jobs with buffered files and failed compression batch counts.",
    responses(
        (status = OK, body = Vec<IngestionMetadata>),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn ingestion_metadata(
    State(client): State<WebuiClient>,
) -> Result<Json<Vec<IngestionMetadata>>, HandlerError> {
    let jobs = client
        .get_ingestion_metadata()
        .await
        .inspect_err(|err| log_unexpected_error("ingestion_metadata", err))?;
    Ok(Json(jobs))
}

#[utoipa::path(
    get,
    path = "/metadata/ingestion_jobs/{job_id}/compression_jobs",
    description = "Lists one ingestion job's compression jobs, newest first.",
    params(("job_id" = u64, Path, description = "Ingestion job ID"), CompressionBatchParams),
    responses(
        (status = OK, body = CompressionBatchPage),
        (status = BAD_REQUEST, description = "Invalid job ID or query parameters"),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn compression_batches(
    State(client): State<WebuiClient>,
    Path(job_id): Path<u64>,
    Query(params): Query<CompressionBatchParams>,
) -> Result<Json<CompressionBatchPage>, HandlerError> {
    let page = client
        .get_compression_batches(job_id, params.before_id)
        .await
        .inspect_err(|err| log_unexpected_error("compression_batches", err))?;
    Ok(Json(page))
}

#[utoipa::path(
    get,
    path = "/metadata/compression_jobs",
    description = "Gets the metadata of the 1000 most recent compression jobs (most recent first), \
        with the display fields of each job's config. Display fields stored as `null` are omitted. \
        Returns 500 if any of the jobs' stored configs can't be decoded, including when the \
        config, one of its sections, or one of its display fields has an unexpected type.",
    responses(
        (status = OK, body = Vec<CompressionMetadata>),
        (status = INTERNAL_SERVER_ERROR)
    )
)]
async fn compression_metadata(
    State(client): State<WebuiClient>,
) -> Result<Json<Vec<CompressionMetadata>>, HandlerError> {
    let compression_metadata = client
        .get_compression_metadata()
        .await
        .inspect_err(|err| log_unexpected_error("compression_metadata", err))?;
    Ok(Json(compression_metadata))
}

/// Deserializes a comma-separated list of dataset names.
///
/// # Type Parameters
///
/// * `'de` - The lifetime of the input data that the deserializer borrows from.
/// * `DeserializerType` - The type of the deserializer to read the list from.
///
/// # Returns
///
/// The trimmed, non-empty dataset names in first-seen order, without duplicates, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`String::deserialize`]'s errors.
/// * [`str::parse`]'s errors, as [`DeserializerType::Error`](Deserializer::Error), if any name
///   isn't a valid dataset name.
fn deserialize_datasets<'de, DeserializerType: Deserializer<'de>>(
    deserializer: DeserializerType,
) -> Result<Vec<DatasetName>, DeserializerType::Error> {
    let datasets = String::deserialize(deserializer)?;
    let mut seen = HashSet::new();
    datasets
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter(|name| seen.insert(*name))
        .map(|name| name.parse().map_err(DeserializerType::Error::custom))
        .collect()
}

#[cfg(test)]
mod tests {
    use axum::extract::Query;
    use axum::extract::rejection::QueryRejection;
    use axum::http::Uri;
    use clp_rust_utils::dataset::DatasetName;
    use serde::de::IntoDeserializer;
    use serde::de::value::StrDeserializer;

    use super::CompressionBatchParams;
    use super::TimeRangeParams;
    use super::deserialize_datasets;

    #[test]
    fn compression_batches_reject_unknown_paging_parameters() {
        let uri = Uri::from_static("/metadata/ingestion_jobs/1/compression_jobs?beforeId=50");
        assert!(Query::<CompressionBatchParams>::try_from_uri(&uri).is_err());
    }

    fn extract_datasets(uri: &'static str) -> Result<Vec<DatasetName>, QueryRejection> {
        let Query(params) = Query::<TimeRangeParams>::try_from_uri(&Uri::from_static(uri))?;
        Ok(params.datasets)
    }

    #[test]
    fn empty_or_comma_only_datasets_give_no_dataset_names() -> anyhow::Result<()> {
        for uri in [
            "/metadata/time_range?datasets=",
            "/metadata/time_range?datasets=,%20,,",
        ] {
            assert_eq!(
                extract_datasets(uri)?,
                Vec::<DatasetName>::new(),
                "uri: {uri}"
            );
        }
        Ok(())
    }

    #[test]
    fn dataset_names_are_trimmed_deduplicated_and_kept_in_first_seen_order() -> anyhow::Result<()> {
        let expected: Vec<DatasetName> = vec!["logs".parse()?, "other".parse()?];
        assert_eq!(
            extract_datasets("/metadata/time_range?datasets=%20logs,%20other,logs,%20,other%20")?,
            expected
        );
        Ok(())
    }

    #[test]
    fn invalid_dataset_names_are_rejected() {
        let parse_error = "invalid-name"
            .parse::<DatasetName>()
            .expect_err("name should be an invalid dataset name");
        let deserializer: StrDeserializer<'_, serde::de::value::Error> =
            "logs,invalid-name".into_deserializer();
        let error = deserialize_datasets(deserializer)
            .expect_err("an invalid dataset name should be rejected");
        assert_eq!(error.to_string(), parse_error.to_string());
    }
}
