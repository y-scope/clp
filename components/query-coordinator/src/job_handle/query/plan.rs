//! Archive selection and task graph construction for search queries.

use std::num::NonZeroUsize;

use clp_rust_utils::job_config::QueryJobConfig;
use clp_rust_utils::job_config::QueryJobId;
use clp_rust_utils::job_config::QueryOutput;
use clp_rust_utils::task_io::top_n::ArchiveToSearch;
use clp_rust_utils::task_io::top_n::HitBatchConfig;
use clp_rust_utils::task_io::top_n::TopNSearch;
use mongodb::IndexModel;
use mongodb::bson::Document;
use mongodb::bson::doc;
use spider_core::task::ExecutionPolicy;

use super::archive_selector::ArchiveSelector;
use super::task_graph::build_query_task_graph;
use crate::Error;
use crate::job_handle::ArchiveMetadata;
use crate::job_handle::JobHandleContext;
use crate::job_handle::JobPlan;

/// Selects the archives to search and builds the query task graph.
///
/// # Returns
///
/// A [`JobPlan`] on success, or [`None`] if no archives matched and no timeline was requested.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ArchiveSelector::select`]'s errors.
/// * [`build_top_n_plan`]'s errors.
/// * [`mongodb::Collection::create_index`]'s errors.
/// * [`build_query_task_graph`]'s errors.
pub async fn plan(
    context: &JobHandleContext,
    job_id: QueryJobId,
    query_job_config: QueryJobConfig,
    job_creation_timestamp_millisecs: i64,
    top_n_initial_batch_size: NonZeroUsize,
) -> Result<Option<JobPlan>, Error> {
    let archives_to_search = ArchiveSelector::new(
        &context.db_pool,
        &context.db_config,
        &context.archive_selection_options,
    )
    .select(
        &query_job_config.query,
        job_creation_timestamp_millisecs,
        context.spider_option.query_task_max_retry,
    )
    .await?;

    // A timeline still needs a commit task to publish an empty result.
    if archives_to_search.is_empty() && !query_job_config.output.has_timeline() {
        return Ok(None);
    }

    if let Some(plan) = build_top_n_plan(
        job_id,
        &query_job_config,
        &archives_to_search,
        top_n_initial_batch_size,
        context.spider_option.query_task_max_retry,
    )? {
        context
            .results_cache
            .collection::<Document>(&job_id.to_string())
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"timestamp": -1, "_id": 1})
                    .build(),
            )
            .await?;
        return Ok(Some(plan));
    }

    let (graph, input) = build_query_task_graph(
        job_id,
        &query_job_config.query,
        &query_job_config.output,
        &archives_to_search,
    )?;
    Ok(Some(JobPlan {
        num_tasks_to_record: graph.get_num_tasks(),
        graph,
        input,
    }))
}

/// # Returns
///
/// A tree job plan for an eligible query, or `None` if the query should use a flat graph.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`TopNSearch::build_root_graph`]'s errors.
fn build_top_n_plan(
    job_id: QueryJobId,
    config: &QueryJobConfig,
    archives: &[(ArchiveMetadata, ExecutionPolicy)],
    initial_batch_size: NonZeroUsize,
    archive_task_max_num_retry: u32,
) -> Result<Option<JobPlan>, Error> {
    const MAX_ARCHIVES: usize = 32_768;

    let QueryOutput::ResultsCache(output) = &config.output else {
        return Ok(None);
    };
    let Some(limit) = output.max_num_results else {
        return Ok(None);
    };
    let archive_count = archives.len();
    if archive_count == 0
        || archive_count > MAX_ARCHIVES
        || (archive_count <= initial_batch_size.get() && output.aggregation.is_none())
    {
        return Ok(None);
    }

    // Archive selection varies only the timeout policy per archive; retries are shared.
    let archives = archives
        .iter()
        .map(|(archive, policy)| ArchiveToSearch {
            dataset: archive.dataset.clone(),
            uuid: archive.uuid,
            timestamp_upper_bound_millisecs: archive.end_timestamp.max(0),
            timeout_policy: policy.timeout_policy.clone(),
        })
        .collect();
    let search = TopNSearch::new(
        job_id,
        config.query.clone(),
        archives,
        archive_task_max_num_retry,
        limit,
        &HitBatchConfig::for_root(initial_batch_size, output.aggregation.is_some()),
    );
    let (graph, input) = search.build_root_graph(output.aggregation)?;
    Ok(Some(JobPlan {
        graph,
        input,
        num_tasks_to_record: archive_count,
    }))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;
    use std::num::NonZeroU32;
    use std::num::NonZeroUsize;

    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::dataset::NonEmptyDatasetNames;
    use clp_rust_utils::job_config::Aggregation;
    use clp_rust_utils::job_config::NetworkOutput;
    use clp_rust_utils::job_config::QueryJobConfig;
    use clp_rust_utils::job_config::QueryOutput;
    use clp_rust_utils::job_config::ResultsCacheOutput;
    use clp_rust_utils::job_config::SearchQuery;
    use clp_rust_utils::job_config::TimeRange;
    use clp_rust_utils::task_io::top_n::TopNSearch;
    use clp_rust_utils::types::PositiveI64;
    use clp_rust_utils::types::SessionToken;
    use clp_rust_utils::types::non_empty_string::ExpectedNonEmpty;
    use non_empty_string::NonEmptyString;
    use spider_core::task::ExecutionPolicy;
    use spider_core::types::io::TaskGraphInputEntry;

    use super::build_top_n_plan;
    use crate::job_handle::ArchiveMetadata;

    const INITIAL_BATCH_SIZE: NonZeroUsize = NonZeroUsize::new(2).expect("2 is positive");

    #[test]
    fn hit_only_tree_starts_with_first_batch_and_records_selection() -> anyhow::Result<()> {
        let archives = archives(4);
        let config = search_config(None);
        assert!(build_top_n_plan(42, &config, &archives[..0], INITIAL_BATCH_SIZE, 3)?.is_none());
        assert!(build_top_n_plan(42, &config, &archives[..2], INITIAL_BATCH_SIZE, 3)?.is_none());
        assert!(build_top_n_plan(42, &config, &archives[..3], INITIAL_BATCH_SIZE, 3)?.is_some());
        let plan = build_top_n_plan(42, &config, &archives, INITIAL_BATCH_SIZE, 3)?
            .expect("four hit-only archives exceed a width of two");
        assert_eq!(plan.num_tasks_to_record, 4);
        assert_eq!(plan.graph.get_num_tasks(), 3);
        assert_eq!(
            plan.graph
                .get_task(0)
                .expect("the first batch contains an archive")
                .get_tdl_context()
                .task_func,
            "query::clp_s_search"
        );
        assert_eq!(
            plan.graph
                .get_task(2)
                .expect("the finisher follows the two archive searches")
                .get_parent_indices(),
            &[0, 1]
        );
        assert_eq!(
            plan.graph
                .get_commit_task_descriptor()
                .expect("hit-only tree publishes hits on root completion")
                .tdl_context
                .task_func,
            "query::publish_hits"
        );
        Ok(())
    }

    #[test]
    fn combined_tree_launches_children_and_commits_the_timeline() -> anyhow::Result<()> {
        let archives = archives(2);
        let aggregation = Some(Aggregation::CountByTime {
            bucket_size_millisecs: PositiveI64::new(60_000).expect("60,000 is positive"),
        });
        let config = search_config(aggregation);
        assert!(build_top_n_plan(42, &config, &archives[..0], INITIAL_BATCH_SIZE, 3)?.is_none());
        let plan = build_top_n_plan(42, &config, &archives, INITIAL_BATCH_SIZE, 3)?
            .expect("the combined search needs separate branches at the initial width");
        assert_eq!(plan.num_tasks_to_record, 2);
        assert_eq!(plan.graph.get_num_tasks(), 1);
        assert_eq!(
            plan.graph
                .get_task(0)
                .expect("the root contains the launcher")
                .get_tdl_context()
                .task_func,
            "query::launch_top_n_query_subtrees"
        );
        assert_eq!(
            plan.graph
                .get_commit_task_descriptor()
                .expect("the combined root publishes the merged timeline")
                .tdl_context
                .task_func,
            "query::commit_timeline"
        );
        let [
            TaskGraphInputEntry::ValuePayload(search_input),
            TaskGraphInputEntry::ValuePayload(aggregation_input),
        ] = plan.input.get_positional_inputs()
        else {
            anyhow::bail!("expected search state and aggregation as positional values");
        };
        let search = rmp_serde::from_slice::<TopNSearch>(search_input)?;
        assert_eq!(search.job_id(), 42);
        assert_eq!(search.num_remaining_archives(), 2);
        assert_eq!(
            rmp_serde::from_slice::<Option<Aggregation>>(aggregation_input)?,
            aggregation
        );
        Ok(())
    }

    #[test]
    fn non_cache_or_unlimited_queries_are_ineligible_for_trees() -> anyhow::Result<()> {
        let archives = archives(3);
        let mut config = search_config(None);
        for output in [
            QueryOutput::File {},
            QueryOutput::Network(NetworkOutput {
                host: NonEmptyString::from_static_str("localhost"),
                port: NonZeroU16::new(1_234).expect("1,234 is positive"),
                session_token: SessionToken::from(uuid::Uuid::nil()),
            }),
            QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: None,
                aggregation: None,
            }),
        ] {
            config.output = output;
            assert!(build_top_n_plan(42, &config, &archives, INITIAL_BATCH_SIZE, 3)?.is_none());
        }
        Ok(())
    }

    #[test]
    fn archive_count_bounds_tree_admission() -> anyhow::Result<()> {
        let archives = archives(32_769);
        let config = search_config(None);
        assert!(
            build_top_n_plan(42, &config, &archives[..32_768], INITIAL_BATCH_SIZE, 3)?.is_some()
        );
        assert!(build_top_n_plan(42, &config, &archives, INITIAL_BATCH_SIZE, 3)?.is_none());
        Ok(())
    }

    fn search_config(aggregation: Option<Aggregation>) -> QueryJobConfig {
        QueryJobConfig {
            query: SearchQuery {
                datasets: NonEmptyDatasetNames::try_from(vec![DatasetName::default()])
                    .expect("the query should specify a dataset"),
                query_string: NonEmptyString::from_static_str("*"),
                time_range: TimeRange::default(),
                ignore_case: false,
            },
            output: QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: Some(NonZeroU32::MIN),
                aggregation,
            }),
        }
    }

    fn archives(count: u32) -> Vec<(ArchiveMetadata, ExecutionPolicy)> {
        (0..count)
            .map(|index| {
                (
                    ArchiveMetadata {
                        uuid: format!("00000000-0000-0000-0000-{index:012x}")
                            .parse()
                            .expect("fixture archive UUID should be valid"),
                        dataset: DatasetName::default(),
                        uncompressed_size: 1,
                        end_timestamp: i64::from(index),
                    },
                    ExecutionPolicy::default(),
                )
            })
            .collect()
    }
}
