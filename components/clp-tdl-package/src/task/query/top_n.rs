//! Publication of completed search hits.

use anyhow::Context;
use clp_rust_utils::clp_config::package::config::ResultsCache;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::search_results::HITS_READY_MARKER_ID;
use mongodb::Client;
use mongodb::Collection;
use mongodb::bson::Document;
use mongodb::bson::doc;
use mongodb::options::ReadConcern;
use mongodb::options::ReadPreference;
use mongodb::options::SelectionCriteria;
use spider_core::types::io::TaskOutput;
use spider_tdl::TdlError;

use crate::task::query::results_cache::parse_results_cache_uri;

/// # Returns
///
/// The query job ID carried by the sole task output on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`TdlError::ExecutionError`] if:
///   * `outputs` is `None`; or
///   * `outputs` doesn't contain exactly one element.
///
/// ## Forwarded from calls
///
/// * [`rmp_serde::from_slice`]'s errors, as [`TdlError::DeserializationError`].
pub(super) fn decode_query_job_id(outputs: Option<&[TaskOutput]>) -> Result<QueryJobId, TdlError> {
    let outputs = outputs.ok_or_else(|| {
        TdlError::ExecutionError("hit publication requires a commit task".to_owned())
    })?;
    let [output] = outputs else {
        return Err(TdlError::ExecutionError(
            "hit publication requires exactly one query job ID".to_owned(),
        ));
    };
    rmp_serde::from_slice(output).map_err(|error| TdlError::DeserializationError(error.to_string()))
}

/// Marks the completed search hits ready in the results cache.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`hits_collection`]'s errors.
/// * [`Collection::replace_one`]'s errors.
pub(super) async fn publish_hits(
    query_job_id: QueryJobId,
    results_cache: &ResultsCache,
) -> anyhow::Result<()> {
    let collection = hits_collection(query_job_id, results_cache).await?;
    let marker = doc! { "_id": HITS_READY_MARKER_ID };
    collection
        .replace_one(marker.clone(), marker)
        .upsert(true)
        .await
        .with_context(|| format!("failed to publish hits for CLP query job {query_job_id}"))?;
    Ok(())
}

/// # Returns
///
/// The query's hit collection, configured to read from the primary with local read concern, on
/// success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`parse_results_cache_uri`]'s errors.
/// * [`Client::with_options`]'s errors.
async fn hits_collection(
    query_job_id: QueryJobId,
    results_cache: &ResultsCache,
) -> anyhow::Result<Collection<Document>> {
    let (mut options, database_name) = parse_results_cache_uri(results_cache.uri().as_str())
        .await?
        .into_parts();
    options.read_concern = Some(ReadConcern::local());
    options.selection_criteria = Some(SelectionCriteria::ReadPreference(ReadPreference::Primary));
    let client = Client::with_options(options)?;
    Ok(client
        .database(&database_name)
        .collection(&query_job_id.to_string()))
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::job_config::QueryJobId;
    use spider_tdl::TdlError;

    use super::decode_query_job_id;

    #[test]
    fn decode_query_job_id_returns_the_sole_id() -> anyhow::Result<()> {
        let query_job_id: QueryJobId = 42;
        let outputs = [rmp_serde::to_vec(&query_job_id)?];
        assert_eq!(decode_query_job_id(Some(&outputs))?, query_job_id);
        Ok(())
    }

    #[test]
    fn decode_query_job_id_rejects_absent_outputs() {
        let error = decode_query_job_id(None).expect_err("publication requires commit outputs");
        let expected = "hit publication requires a commit task";
        assert!(matches!(error, TdlError::ExecutionError(message) if message == expected));
    }

    #[test]
    fn decode_query_job_id_requires_exactly_one_output() -> anyhow::Result<()> {
        let outputs = [rmp_serde::to_vec(&42_i32)?, rmp_serde::to_vec(&43_i32)?];
        let expected = "hit publication requires exactly one query job ID";
        for invalid_outputs in [outputs.as_slice(), &[]] {
            let error = decode_query_job_id(Some(invalid_outputs))
                .expect_err("publication requires one query job ID");
            assert!(matches!(error, TdlError::ExecutionError(message) if message == expected));
        }
        Ok(())
    }

    #[test]
    fn decode_query_job_id_rejects_non_integer_output() -> anyhow::Result<()> {
        let outputs = [rmp_serde::to_vec("not a query job ID")?];
        let error = decode_query_job_id(Some(&outputs))
            .expect_err("publication requires an integer query job ID");
        assert!(matches!(error, TdlError::DeserializationError(_)));
        Ok(())
    }
}
