//! Publication of completed search hits.

use anyhow::Context;
use clp_rust_utils::clp_config::package::config::ResultsCache;
use clp_rust_utils::clp_config::package::config::SpiderTaskExecutorConfig;
use clp_rust_utils::database::mysql::create_clp_db_mysql_pool;
use clp_rust_utils::job_config::QUERY_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::job_config::QueryJobStatus;
use clp_rust_utils::search_results::HITS_READY_MARKER_ID;
use const_format::formatcp;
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
use crate::task::utils::db_credentials_from_env;

/// # Returns
///
/// The query job ID carried by the sole task output on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`TdlError::ExecutionError`] if the outputs are absent or do not contain exactly one element.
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

/// Marks the search hits ready if the query is still running.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`db_credentials_from_env`]'s errors.
/// * [`create_clp_db_mysql_pool`]'s errors.
/// * [`sqlx::Pool::begin`]'s errors.
/// * [`sqlx::query::QueryScalar::fetch_one`]'s errors.
/// * [`hits_collection`]'s errors.
/// * [`Collection::replace_one`]'s errors.
/// * [`sqlx::Transaction::commit`]'s errors.
pub(super) async fn publish_hits(
    query_job_id: QueryJobId,
    config: &SpiderTaskExecutorConfig,
) -> anyhow::Result<()> {
    const QUERY: &str =
        formatcp!("SELECT status FROM `{QUERY_JOBS_TABLE_NAME}` WHERE id = ? FOR UPDATE");

    let pool = create_clp_db_mysql_pool(&config.database, &db_credentials_from_env()?, 1)
        .await
        .context("failed to create the CLP DB connection pool")?;
    let mut transaction = pool.begin().await?;
    let status: QueryJobStatus = sqlx::query_scalar(QUERY)
        .bind(query_job_id)
        .fetch_one(&mut *transaction)
        .await
        .with_context(|| format!("failed to lock CLP query job {query_job_id}"))?;
    if status == QueryJobStatus::Running {
        let collection = hits_collection(query_job_id, &config.results_cache).await?;
        let marker = doc! { "_id": HITS_READY_MARKER_ID };
        collection
            .replace_one(marker.clone(), marker)
            .upsert(true)
            .await
            .with_context(|| format!("failed to publish hits for CLP query job {query_job_id}"))?;
    }
    transaction.commit().await?;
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
///
/// # Panics
///
/// Never, since [`parse_results_cache_uri`] requires the URI to specify a database.
async fn hits_collection(
    query_job_id: QueryJobId,
    results_cache: &ResultsCache,
) -> anyhow::Result<Collection<Document>> {
    let mut options = parse_results_cache_uri(results_cache.uri().as_str()).await?;
    options.read_concern = Some(ReadConcern::local());
    options.selection_criteria = Some(SelectionCriteria::ReadPreference(ReadPreference::Primary));
    let client = Client::with_options(options)?;
    Ok(client
        .default_database()
        .expect("validated results-cache URI must specify a database")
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
