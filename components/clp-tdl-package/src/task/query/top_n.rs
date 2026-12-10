//! Execution and publication of bounded search hit batches.

use std::num::NonZeroU32;

use anyhow::Context;
use clp_rust_utils::clp_config::package::config::ResultsCache;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::search_results::HITS_READY_MARKER_ID;
use clp_rust_utils::task_io::top_n::HitProgress;
use clp_rust_utils::task_io::top_n::TopNSearch;
use mongodb::Client;
use mongodb::Collection;
use mongodb::bson::Document;
use mongodb::bson::doc;
use mongodb::options::ReadConcern;
use mongodb::options::ReadPreference;
use mongodb::options::SelectionCriteria;
use spider_core::types::io::TaskOutput;
use spider_tdl::TaskContext;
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

/// Prepares the hit and timeline children of a search.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`TaskContext::create_child_job_submission`]'s errors.
/// * [`TopNSearch::build_timeline_graph`]'s errors.
/// * [`TopNSearch::build_hit_graph`]'s errors.
/// * [`TopNSearch::validate_combined_root_depth`]'s errors.
pub(super) fn start_search(ctx: &TaskContext, search: TopNSearch) -> anyhow::Result<()> {
    search.validate_combined_root_depth()?;
    let (timeline_graph, timeline_inputs) = search.build_timeline_graph()?;
    let (hit_graph, hit_inputs) = search.build_hit_graph(true)?;
    ctx.create_child_job_submission(&hit_graph, &hit_inputs)?;
    ctx.create_child_job_submission(&timeline_graph, &timeline_inputs)?;
    Ok(())
}

/// Decides whether to prepare a successor to a completed hit batch.
///
/// # Returns
///
/// The CLP query job ID on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`hits_collection`]'s errors.
/// * [`read_hit_progress`]'s errors.
/// * [`TopNSearch::build_hit_graph`]'s errors.
/// * [`TaskContext::create_child_job_submission`]'s errors.
pub(super) async fn finish_hit_batch(
    ctx: &TaskContext,
    mut search: TopNSearch,
    results_cache: &ResultsCache,
) -> anyhow::Result<QueryJobId> {
    let query_job_id = search.job_id();
    if search.num_remaining_archives() == 0 {
        return Ok(query_job_id);
    }

    let collection = hits_collection(query_job_id, results_cache).await?;
    let progress = read_hit_progress(&collection, search.limit())
        .await
        .with_context(|| format!("failed to read hits for CLP query job {query_job_id}"))?;
    search.adapt_batch(&progress);
    if search.num_remaining_archives() > 0 {
        let (graph, inputs) = search.build_hit_graph(false)?;
        ctx.create_child_job_submission(&graph, &inputs)?;
    }
    Ok(query_job_id)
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

/// # Returns
///
/// The hit collection's capped count or its Nth hit's timestamp on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`Collection::aggregate`]'s errors.
/// * [`futures::TryStreamExt::try_next`]'s errors.
async fn read_hit_progress(
    collection: &Collection<Document>,
    limit: NonZeroU32,
) -> anyhow::Result<HitProgress> {
    use clp_rust_utils::search_results::search_document_filter;
    use futures::TryStreamExt;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Statistics {
        count: u32,
        nth_timestamp: i64,
    }

    let pipeline = [
        doc! { "$match": search_document_filter() },
        doc! { "$sort": { "timestamp": -1, "_id": 1 } },
        doc! { "$limit": i64::from(limit.get()) },
        doc! { "$group": {
            "_id": null,
            "count": { "$sum": 1 },
            "nth_timestamp": { "$last": "$timestamp" },
        } },
    ];
    let mut cursor = collection
        .aggregate(pipeline)
        .with_type::<Statistics>()
        .await?;
    let Some(statistics) = cursor.try_next().await? else {
        return Ok(HitProgress::BelowLimit { count: 0 });
    };
    if statistics.count == limit.get() {
        Ok(HitProgress::AtLimit {
            nth_timestamp: statistics.nth_timestamp,
        })
    } else {
        Ok(HitProgress::BelowLimit {
            count: statistics.count,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use clp_rust_utils::task_io::top_n::TopNSearch;
    use spider_tdl::TaskContextBuilder;
    use spider_tdl::TdlError;

    use super::decode_query_job_id;
    use super::finish_hit_batch;
    use super::start_search;

    #[test]
    fn start_search_prepares_a_publishing_hit_batch_and_the_full_timeline() -> anyhow::Result<()> {
        use spider_core::task::TaskGraph;

        let (ctx, submissions) = TaskContextBuilder::index(0).build()?;
        let max_batches = NonZeroUsize::new(2).expect("2 is positive");
        start_search(&ctx, search(&[3, 2, 1], max_batches))?;

        let children = submissions.take();
        let [hits, timeline] = children.as_slice() else {
            anyhow::bail!("expected two child submissions, got {}", children.len());
        };
        let hits = TaskGraph::from_zstd_compressed_json(&hits.compressed_serialized_task_graph)?;
        let timeline =
            TaskGraph::from_zstd_compressed_json(&timeline.compressed_serialized_task_graph)?;
        assert_eq!(hits.get_num_tasks(), 2);
        assert_eq!(
            hits.get_commit_task_descriptor()
                .expect("the first hit batch publishes the hit subtree")
                .tdl_context
                .task_func,
            "query::publish_hits"
        );
        assert_eq!(timeline.get_num_tasks(), 3);
        assert_eq!(timeline.get_commit_task_descriptor(), None);
        for index in 0..timeline.get_num_tasks() {
            assert_eq!(
                timeline
                    .get_task(index)
                    .expect("the timeline has one task per archive")
                    .get_tdl_context()
                    .task_func,
                "query::count_timeline"
            );
        }
        Ok(())
    }

    #[test]
    fn start_search_rejects_an_over_budget_combined_root_before_submitting_children()
    -> anyhow::Result<()> {
        use clp_rust_utils::task_io::top_n::Error;

        let (ctx, submissions) = TaskContextBuilder::index(0).build()?;
        let error = start_search(&ctx, search(&[], NonZeroUsize::MAX))
            .expect_err("the over-budget root must be rejected before graph construction");
        assert!(
            matches!(
                error.downcast_ref::<Error>(),
                Some(Error::BatchDepthExceeded {
                    batches_left: usize::MAX,
                    ..
                })
            ),
            "unexpected error: {error:#}"
        );
        assert_eq!(submissions.take(), []);
        Ok(())
    }

    #[tokio::test]
    async fn finish_hit_batch_returns_the_query_id_without_submitting_an_empty_suffix()
    -> anyhow::Result<()> {
        use clp_rust_utils::clp_config::package::config::ResultsCache;

        let (ctx, submissions) = TaskContextBuilder::index(1).build()?;
        let max_batches = NonZeroUsize::new(2).expect("2 is positive");
        let search = search(&[], max_batches);
        let query_job_id = search.job_id();
        assert_eq!(
            finish_hit_batch(&ctx, search, &ResultsCache::default()).await?,
            query_job_id
        );
        assert_eq!(submissions.take(), []);
        Ok(())
    }

    #[test]
    fn decode_query_job_id_returns_the_sole_id() -> anyhow::Result<()> {
        use clp_rust_utils::job_config::QueryJobId;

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

    /// # Returns
    ///
    /// A combined search with archives at the supplied upper bounds.
    ///
    /// # Panics
    ///
    /// Panics if an upper bound cannot be represented as a nonnegative twelve-digit UUID suffix.
    fn search(upper_bounds: &[i64], max_batches: NonZeroUsize) -> TopNSearch {
        use std::num::NonZeroU32;

        use clp_rust_utils::dataset::DatasetName;
        use clp_rust_utils::dataset::NonEmptyDatasetNames;
        use clp_rust_utils::job_config::Aggregation;
        use clp_rust_utils::job_config::SearchQuery;
        use clp_rust_utils::job_config::TimeRange;
        use clp_rust_utils::task_io::top_n::SearchArchive;
        use clp_rust_utils::types::PositiveI64;
        use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
        use non_empty_string::NonEmptyString;
        use spider_core::task::ExecutionPolicy;

        let dataset = DatasetName::default();
        let query = SearchQuery {
            datasets: NonEmptyDatasetNames::try_from(vec![dataset.clone()])
                .expect("the fixture contains one dataset"),
            query_string: NonEmptyString::from_static_str("*"),
            time_range: TimeRange::default(),
            ignore_case: false,
        };
        let archives = upper_bounds
            .iter()
            .map(|&upper_bound| SearchArchive {
                dataset: dataset.clone(),
                uuid: format!("00000000-0000-0000-0000-{upper_bound:012}")
                    .parse()
                    .expect("the upper bound must form a valid UUID suffix"),
                upper_bound,
                policy: ExecutionPolicy::default(),
            })
            .collect();
        TopNSearch::new(
            42,
            query,
            archives,
            NonZeroU32::MIN,
            Some(Aggregation::CountByTime {
                bucket_size_millisecs: PositiveI64::new(60_000).expect("60,000 is positive"),
            }),
            NonZeroUsize::MIN,
            max_batches,
        )
    }
}
