//! Spider task graphs and continuation state for bounded results-cache searches.

use std::num::NonZeroU32;
use std::num::NonZeroUsize;

use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use spider_core::task::DataTypeDescriptor;
use spider_core::task::ExecutionPolicy;
use spider_core::task::TaskDescriptor;
use spider_core::task::TaskGraph;
use spider_core::task::TdlContext;
use spider_core::task::ValueTypeDescriptor;
use spider_core::types::io::TaskGraphInput;
use spider_core::types::io::TaskGraphInputBuilder;

use crate::dataset::DatasetName;
use crate::job_config::Aggregation;
use crate::job_config::QueryJobId;
use crate::job_config::QueryOutput;
use crate::job_config::ResultsCacheOutput;
use crate::job_config::ReversedTimeRangeError;
use crate::job_config::SearchQuery;
use crate::types::ArchiveUuid;

/// An error building a top-N search graph.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot build a search graph without archives")]
    EmptySelection,

    #[error("cannot build a hit graph with no remaining batch levels")]
    ExhaustedDepth,

    #[error("hit batch budget {batches_left} exceeds the limit of {max_batches}")]
    BatchDepthExceeded {
        batches_left: usize,
        max_batches: usize,
    },

    #[error("cannot build a timeline graph without an aggregation")]
    MissingAggregation,

    #[error(transparent)]
    Graph(#[from] spider_core::task::Error),

    #[error(transparent)]
    Input(#[from] spider_core::types::io::TaskGraphInputError),

    #[error(transparent)]
    TimeRange(#[from] ReversedTimeRangeError),
}

/// An archive's identity, conservative upper timestamp bound, and execution policy.
#[derive(Debug, Deserialize, Serialize)]
pub struct SearchArchive {
    pub dataset: DatasetName,
    pub uuid: ArchiveUuid,
    pub upper_bound: i64,
    pub policy: ExecutionPolicy,
}

/// The capped progress of a hit collection after a batch.
#[derive(Debug)]
pub enum HitProgress {
    BelowLimit { count: u32 },
    AtLimit { nth_timestamp: i64 },
}

/// Frozen search inputs and state for the unopened archive suffix.
#[derive(Debug, Deserialize, Serialize)]
pub struct TopNSearch {
    job_id: QueryJobId,
    query: SearchQuery,
    #[serde(deserialize_with = "TopNSearch::deserialize_ordered_archives")]
    archives: Vec<SearchArchive>,
    limit: NonZeroU32,
    aggregation: Option<Aggregation>,
    initial_batch_size: NonZeroUsize,
    batch_size: NonZeroUsize,
    previous_hit_count: u32,
    cutoff_timestamp: Option<i64>,
    batches_left: usize,
}

impl TopNSearch {
    /// # Returns
    ///
    /// Search state with the archive selection ordered by descending upper bound.
    #[must_use]
    pub fn new(
        job_id: QueryJobId,
        query: SearchQuery,
        mut archives: Vec<SearchArchive>,
        limit: NonZeroU32,
        aggregation: Option<Aggregation>,
        initial_batch_size: NonZeroUsize,
        max_batches: NonZeroUsize,
    ) -> Self {
        use std::cmp::Reverse;

        archives.sort_unstable_by_key(|archive| Reverse(archive.upper_bound));
        Self {
            job_id,
            query,
            archives,
            limit,
            aggregation,
            initial_batch_size,
            batch_size: initial_batch_size,
            previous_hit_count: 0,
            cutoff_timestamp: None,
            batches_left: max_batches.get(),
        }
    }

    /// # Returns
    ///
    /// The CLP query job ID.
    #[must_use]
    pub const fn job_id(&self) -> QueryJobId {
        self.job_id
    }

    /// # Returns
    ///
    /// The search's positive hit limit.
    #[must_use]
    pub const fn limit(&self) -> NonZeroU32 {
        self.limit
    }

    /// # Returns
    ///
    /// The number of archives in the unopened suffix.
    #[must_use]
    pub const fn num_remaining_archives(&self) -> usize {
        self.archives.len()
    }

    /// Checks whether the hit batch budget fits below the combined root.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::BatchDepthExceeded`] if the remaining budget exceeds the combined root's limit.
    pub const fn validate_combined_root_depth(&self) -> Result<(), Error> {
        if self.batches_left > MAX_COMBINED_ROOT_BATCHES {
            return Err(Error::BatchDepthExceeded {
                batches_left: self.batches_left,
                max_batches: MAX_COMBINED_ROOT_BATCHES,
            });
        }
        Ok(())
    }

    /// Updates the eligible archive suffix and the next hit batch width from observed progress.
    pub fn adapt_batch(&mut self, progress: &HitProgress) {
        const MAX_GROWTH_MULTIPLIER: usize = 4;
        const AT_LIMIT_GROWTH_MULTIPLIER: usize = 2;

        let previous_width = self.batch_size.get();
        let growth_cap = previous_width.saturating_mul(MAX_GROWTH_MULTIPLIER);
        let (count, raw_width) = match *progress {
            HitProgress::AtLimit { nth_timestamp } => {
                let eligible = self
                    .archives
                    .partition_point(|archive| archive.upper_bound >= nth_timestamp);
                self.archives.truncate(eligible);
                self.cutoff_timestamp = Some(nth_timestamp);
                (
                    self.limit.get(),
                    previous_width.saturating_mul(AT_LIMIT_GROWTH_MULTIPLIER),
                )
            }
            HitProgress::BelowLimit { count } if count > self.previous_hit_count => {
                let deficit = self.limit.get().saturating_sub(count);
                let yield_count = count - self.previous_hit_count;
                let forecast = (u128::from(deficit) * previous_width as u128)
                    .div_ceil(u128::from(yield_count));
                (count, usize::try_from(forecast).unwrap_or(usize::MAX))
            }
            HitProgress::BelowLimit { count } => (count, growth_cap),
        };
        let requested = raw_width.max(self.initial_batch_size.get()).min(growth_cap);
        if let Some(width) = NonZeroUsize::new(requested.min(self.archives.len())) {
            self.batch_size = width;
        }
        self.previous_hit_count = count;
    }

    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The next hit batch graph.
    /// * Its positional inputs.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::EmptySelection`] if there are no remaining archives.
    /// * [`Error::ExhaustedDepth`] if there are no remaining batch levels.
    /// * [`Error::BatchDepthExceeded`] if the remaining budget exceeds the hit root's limit.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`TaskGraph::new`]'s errors.
    /// * [`crate::job_config::TimeRange::new`]'s errors.
    /// * [`Self::append_archive_tasks`]'s errors.
    /// * [`Self::append_finisher`]'s errors.
    ///
    /// # Panics
    ///
    /// Panics if a nonempty selection produces an empty batch.
    pub fn build_hit_graph(
        mut self,
        publish_hits: bool,
    ) -> Result<(TaskGraph, TaskGraphInput), Error> {
        use spider_core::task::TerminationTaskDescriptor;

        use crate::job_config::TimeRange;

        if self.archives.is_empty() {
            return Err(Error::EmptySelection);
        }
        if self.batches_left == 0 {
            return Err(Error::ExhaustedDepth);
        }
        if self.batches_left > MAX_HIT_ROOT_BATCHES {
            return Err(Error::BatchDepthExceeded {
                batches_left: self.batches_left,
                max_batches: MAX_HIT_ROOT_BATCHES,
            });
        }

        let commit = publish_hits.then(|| TerminationTaskDescriptor {
            tdl_context: tdl_context("query::publish_hits"),
            execution_policy: Some(control_execution_policy()),
        });
        let mut graph = TaskGraph::new(commit, None)?;
        let mut inputs = TaskGraphInputBuilder::new();
        let batch_len = self.batch_len();
        let adjusted_query;
        // Nonpositive cutoffs can leave zero-bound archives that cannot apply time filters.
        let query = if let Some(cutoff) = self.cutoff_timestamp.filter(|&cutoff| cutoff > 0) {
            let range = self.query.time_range;
            adjusted_query = SearchQuery {
                time_range: TimeRange::new(
                    range.begin_timestamp_millisecs().max(Some(cutoff)),
                    range.end_timestamp_millisecs(),
                )?,
                ..self.query.clone()
            };
            &adjusted_query
        } else {
            &self.query
        };
        self.append_archive_tasks(
            &mut graph,
            &mut inputs,
            &self.archives[..batch_len],
            query,
            &QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: Some(self.limit),
                aggregation: None,
            }),
            "query::clp_s_search",
        )?;

        if batch_len < self.archives.len() || publish_hits {
            self.archives.drain(..batch_len);
            self.batch_size =
                NonZeroUsize::new(batch_len).expect("a nonempty batch was dispatched");
            self.batches_left -= 1;
            self.append_finisher(&mut graph, &mut inputs)?;
        }
        Ok((graph, inputs.build()))
    }

    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The timeline graph.
    /// * Its positional inputs.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::EmptySelection`] if there are no archives.
    /// * [`Error::MissingAggregation`] if the search does not include an aggregation.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`TaskGraph::new`]'s errors.
    /// * [`Self::append_archive_tasks`]'s errors.
    pub fn build_timeline_graph(&self) -> Result<(TaskGraph, TaskGraphInput), Error> {
        if self.archives.is_empty() {
            return Err(Error::EmptySelection);
        }
        let aggregation = self.aggregation.ok_or(Error::MissingAggregation)?;
        let mut graph = TaskGraph::new(None, None)?;
        let mut inputs = TaskGraphInputBuilder::new();
        self.append_archive_tasks(
            &mut graph,
            &mut inputs,
            &self.archives,
            &self.query,
            &QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: None,
                aggregation: Some(aggregation),
            }),
            "query::count_timeline",
        )?;
        Ok((graph, inputs.build()))
    }

    /// # Returns
    ///
    /// The number of archives to dispatch in the next hit batch.
    fn batch_len(&self) -> usize {
        if self.batches_left == 1 {
            self.archives.len()
        } else {
            self.batch_size.get().min(self.archives.len())
        }
    }

    /// Appends the batch finisher and its continuation input.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ValueTypeDescriptor::struct_from_name`]'s errors.
    /// * [`TaskGraph::insert_task`]'s errors.
    /// * [`TaskGraphInputBuilder::append_task_input`]'s errors.
    fn append_finisher(
        &self,
        graph: &mut TaskGraph,
        inputs: &mut TaskGraphInputBuilder,
    ) -> Result<(), Error> {
        graph.insert_task(TaskDescriptor {
            tdl_context: tdl_context("query::finish_hit_batch"),
            execution_policy: Some(control_execution_policy()),
            inputs: vec![DataTypeDescriptor::Value(
                ValueTypeDescriptor::struct_from_name("TopNSearch")?,
            )],
            outputs: vec![DataTypeDescriptor::Value(ValueTypeDescriptor::int32())],
            input_sources: None,
            wait_for: (0..graph.get_num_tasks()).collect(),
        })?;
        inputs.append_task_input(self)?;
        Ok(())
    }

    /// Appends a regular task and positional inputs for each archive.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`TaskGraphInputBuilder::create_shared_input_payload`]'s errors.
    /// * [`ValueTypeDescriptor::struct_from_name`]'s errors.
    /// * [`TaskGraph::insert_task`]'s errors.
    /// * [`TaskGraphInputBuilder::append_shared_task_input`]'s errors.
    /// * [`TaskGraphInputBuilder::append_task_input`]'s errors.
    fn append_archive_tasks(
        &self,
        graph: &mut TaskGraph,
        inputs: &mut TaskGraphInputBuilder,
        archives: &[SearchArchive],
        query: &SearchQuery,
        output: &QueryOutput,
        task_function: &str,
    ) -> Result<(), Error> {
        use std::collections::HashMap;
        use std::collections::hash_map::Entry;

        let job_id_input = inputs.create_shared_input_payload(&self.job_id)?;
        let query_input = inputs.create_shared_input_payload(query)?;
        let output_input = inputs.create_shared_input_payload(output)?;
        let mut dataset_inputs = HashMap::new();
        for archive in archives {
            graph.insert_task(TaskDescriptor {
                tdl_context: tdl_context(task_function),
                execution_policy: Some(archive.policy.clone()),
                inputs: vec![
                    DataTypeDescriptor::Value(ValueTypeDescriptor::int32()),
                    DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name(
                        "SearchQuery",
                    )?),
                    DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name(
                        "DatasetName",
                    )?),
                    DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name(
                        "NonEmptyString",
                    )?),
                    DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name(
                        "QueryOutput",
                    )?),
                ],
                outputs: vec![],
                input_sources: None,
                wait_for: vec![],
            })?;
            let dataset_input = match dataset_inputs.entry(&archive.dataset) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let input = inputs.create_shared_input_payload(*entry.key())?;
                    *entry.insert(input)
                }
            };
            inputs.append_shared_task_input(job_id_input)?;
            inputs.append_shared_task_input(query_input)?;
            inputs.append_shared_task_input(dataset_input)?;
            inputs.append_task_input(&archive.uuid)?;
            inputs.append_shared_task_input(output_input)?;
        }
        Ok(())
    }

    /// # Type Parameters
    ///
    /// * `'input` - Lifetime of the input data.
    /// * `DeserializerType` - The input deserializer type.
    ///
    /// # Returns
    ///
    /// Archives in descending upper-bound order on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`DeserializerType::Error`](Deserializer::Error) returned from
    ///   [`serde::de::Error::custom`] if an archive precedes one with a higher bound.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Vec::deserialize`]'s errors.
    fn deserialize_ordered_archives<'input, DeserializerType: Deserializer<'input>>(
        deserializer: DeserializerType,
    ) -> Result<Vec<SearchArchive>, DeserializerType::Error> {
        let archives = Vec::<SearchArchive>::deserialize(deserializer)?;
        if !archives.is_sorted_by(|left, right| left.upper_bound >= right.upper_bound) {
            return Err(serde::de::Error::custom(
                "archives must be ordered by descending upper bound",
            ));
        }
        Ok(archives)
    }
}

const MAX_COMBINED_ROOT_BATCHES: usize = spider_core::job::submission::MAX_DEPTH as usize;
const MAX_HIT_ROOT_BATCHES: usize = MAX_COMBINED_ROOT_BATCHES + 1;

/// # Returns
///
/// The TDL context for a task function in the CLP package.
fn tdl_context(task_function: &str) -> TdlContext {
    TdlContext {
        package: "clp".to_owned(),
        task_func: task_function.to_owned(),
    }
}

/// # Returns
///
/// The execution policy for hit batch control and publication tasks.
fn control_execution_policy() -> ExecutionPolicy {
    ExecutionPolicy {
        max_num_retry: 3,
        max_num_instances: 1,
        ..ExecutionPolicy::default()
    }
}

#[cfg(test)]
mod tests {
    use std::convert::identity;
    use std::num::NonZeroU32;
    use std::num::NonZeroUsize;

    use spider_core::job::submission::MAX_DEPTH;
    use spider_core::types::io::TaskGraphInput;

    use super::HitProgress;
    use super::TopNSearch;
    use crate::job_config::SearchQuery;
    use crate::job_config::TimeRange;
    use crate::types::ArchiveUuid;

    #[test]
    fn hit_finisher_waits_for_all_archives_and_keeps_its_external_input() -> anyhow::Result<()> {
        use spider_core::task::TaskGraph;
        use spider_core::types::io::TaskGraphInputEntry;

        use crate::job_config::QueryJobId;

        let search = search(&[130, 110, 105, 104, 100, 99]);
        let (graph, inputs) = search.build_hit_graph(true)?;
        let graph = TaskGraph::from_zstd_compressed_json(&graph.to_zstd_compressed_json()?)?;
        let inputs =
            TaskGraphInput::from_zstd_compressed_bytes(&inputs.to_zstd_compressed_bytes()?)?;
        let finisher = graph
            .get_task(2)
            .expect("the finisher follows two searches");
        assert_eq!(
            finisher.get_tdl_context().task_func,
            "query::finish_hit_batch"
        );
        assert_eq!(finisher.get_parent_indices(), &[0, 1]);
        assert!(finisher.is_input_task());
        assert!(!finisher.is_entry_task());
        assert_eq!(finisher.get_input_dep_indices().len(), 1);
        assert_eq!(
            graph.get_task_graph_output_indices(),
            finisher.get_output_dep_indices()
        );
        assert_eq!(finisher.get_output_dep_indices().len(), 1);
        for (index, retries) in [2, 3].into_iter().enumerate() {
            let task = graph
                .get_task(index)
                .expect("the batch contains both archive searches");
            assert_eq!(task.get_tdl_context().task_func, "query::clp_s_search");
            assert_eq!(task.get_execution_policy().max_num_retry, retries);
            assert!(task.is_entry_task());
            assert_eq!(task.get_child_indices(), &[2]);
            assert_eq!(task.get_output_dep_indices(), &Vec::<usize>::new());
        }
        assert_eq!(
            graph
                .get_commit_task_descriptor()
                .expect("the first hit child publishes all batches")
                .tdl_context
                .task_func,
            "query::publish_hits"
        );
        assert_eq!(inputs.get_num_shared_input_payloads(), 4);
        let [
            first_job,
            first_query,
            first_dataset,
            first_uuid,
            first_output,
            second_job,
            second_query,
            second_dataset,
            second_uuid,
            second_output,
            finisher_input,
        ] = inputs.get_positional_inputs()
        else {
            anyhow::bail!("two archive searches take five inputs each and the finisher takes one");
        };
        for (first, second) in [
            (first_job, second_job),
            (first_query, second_query),
            (first_dataset, second_dataset),
            (first_output, second_output),
        ] {
            assert!(matches!(first, TaskGraphInputEntry::SharedPayload(_)));
            assert_eq!(first, second);
        }
        assert!(matches!(first_uuid, TaskGraphInputEntry::ValuePayload(_)));
        assert!(matches!(second_uuid, TaskGraphInputEntry::ValuePayload(_)));
        assert!(matches!(
            finisher_input,
            TaskGraphInputEntry::ValuePayload(_)
        ));
        let values = inputs.into_positional_inputs(identity);
        assert_eq!(graph.get_task_graph_input_indices().len(), values.len());
        assert_eq!(rmp_serde::from_slice::<QueryJobId>(&values[0])?, 42);
        assert_eq!(
            rmp_serde::from_slice::<ArchiveUuid>(&values[3])?,
            "00000000-0000-0000-0000-000000000130".parse()?
        );
        assert_eq!(
            rmp_serde::from_slice::<ArchiveUuid>(&values[8])?,
            "00000000-0000-0000-0000-000000000110".parse()?
        );
        let continuation: TopNSearch = rmp_serde::from_slice(&values[10])?;
        assert_eq!(continuation.job_id(), 42);
        assert_eq!(upper_bounds(&continuation), [105, 104, 100, 99]);
        assert_eq!(continuation.archives[0].policy.max_num_retry, 4);
        assert_eq!(continuation.initial_batch_size.get(), 2);
        assert_eq!(continuation.batch_size.get(), 2);
        assert_eq!(continuation.previous_hit_count, 0);
        assert_eq!(continuation.batches_left, 3);
        Ok(())
    }

    #[test]
    fn single_batch_publishes_and_carries_an_empty_suffix() -> anyhow::Result<()> {
        let (graph, inputs) = search(&[130]).build_hit_graph(true)?;
        let finisher = graph.get_task(1).expect("publication requires a finisher");
        assert_eq!(finisher.get_parent_indices(), &[0]);
        assert_eq!(
            graph.get_task_graph_output_indices(),
            finisher.get_output_dep_indices()
        );
        assert_eq!(finisher.get_output_dep_indices().len(), 1);
        assert_eq!(
            graph
                .get_commit_task_descriptor()
                .expect("the first hit graph has a commit")
                .tdl_context
                .task_func,
            "query::publish_hits"
        );
        let continuation: TopNSearch = continuation(inputs)?;
        assert_eq!(continuation.job_id(), 42);
        assert_eq!(upper_bounds(&continuation), Vec::<i64>::new());
        assert_eq!(continuation.batch_size.get(), 1);
        assert_eq!(continuation.initial_batch_size.get(), 2);
        Ok(())
    }

    #[test]
    fn adaptive_batches_keep_the_archive_tied_at_the_nth_timestamp() -> anyhow::Result<()> {
        let search = search(&[99, 130, 100, 110, 105, 104]);
        assert_eq!(search.batch_len(), 2);
        let (_, inputs) = search.build_hit_graph(true)?;
        let mut remaining = continuation(inputs)?;
        remaining.adapt_batch(&HitProgress::BelowLimit { count: 2 });
        assert_eq!(remaining.batch_len(), 2);
        assert_eq!(remaining.previous_hit_count, 2);
        assert_eq!(remaining.cutoff_timestamp, None);
        let (middle, inputs) = remaining.build_hit_graph(false)?;
        assert_eq!(middle.get_commit_task_descriptor(), None);
        let mut remaining = continuation(inputs)?;
        assert_eq!(upper_bounds(&remaining), [100, 99]);
        remaining.adapt_batch(&HitProgress::AtLimit { nth_timestamp: 100 });
        assert_eq!(upper_bounds(&remaining), [100]);
        assert_eq!(remaining.batch_len(), 1);
        assert_eq!(remaining.previous_hit_count, 3);
        assert_eq!(remaining.cutoff_timestamp, Some(100));
        let (last, inputs) = remaining.build_hit_graph(false)?;
        assert_eq!(last.get_num_tasks(), 1);
        assert_eq!(last.get_commit_task_descriptor(), None);
        assert_eq!(last.get_task_graph_output_indices(), Vec::<usize>::new());
        let values = inputs.into_positional_inputs(identity);
        assert_eq!(
            rmp_serde::from_slice::<ArchiveUuid>(&values[3])?,
            "00000000-0000-0000-0000-000000000100".parse()?
        );
        Ok(())
    }

    #[test]
    fn forecasts_round_up_from_the_latest_yield_and_bound_growth() -> anyhow::Result<()> {
        let mut initial_search = search(&(1..=22).collect::<Vec<_>>());
        initial_search.limit = NonZeroU32::new(15).expect("15 is positive");
        let (_, inputs) = initial_search.build_hit_graph(true)?;
        let mut search = continuation(inputs)?;
        search.previous_hit_count = 6;
        search.adapt_batch(&HitProgress::BelowLimit { count: 9 });
        assert_eq!(search.batch_len(), 4);

        search.batch_size = NonZeroUsize::new(2).expect("2 is positive");
        search.previous_hit_count = 6;
        search.adapt_batch(&HitProgress::BelowLimit { count: 8 });
        assert_eq!(search.batch_len(), 7);

        search.batch_size = NonZeroUsize::new(2).expect("2 is positive");
        search.previous_hit_count = 0;
        search.adapt_batch(&HitProgress::BelowLimit { count: 1 });
        assert_eq!(search.batch_len(), 8);
        Ok(())
    }

    #[test]
    fn zero_yield_quadruples_and_full_table_doubles_the_previous_width() -> anyhow::Result<()> {
        let (_, inputs) = search(&(1..=22).collect::<Vec<_>>()).build_hit_graph(true)?;
        let mut search = continuation(inputs)?;
        search.adapt_batch(&HitProgress::BelowLimit { count: 0 });
        assert_eq!(search.batch_len(), 8);
        search.adapt_batch(&HitProgress::AtLimit { nth_timestamp: 3 });
        assert_eq!(search.batch_len(), 16);
        assert_eq!(search.num_remaining_archives(), 18);
        search.adapt_batch(&HitProgress::AtLimit { nth_timestamp: 21 });
        assert_eq!(search.batch_len(), 0);
        Ok(())
    }

    #[test]
    fn large_growth_and_forecast_saturate_before_clipping_to_the_remainder() -> anyhow::Result<()> {
        let mut initial_search = search(&[140, 135, 130, 110, 105]);
        initial_search.limit = NonZeroU32::MAX;
        let (_, inputs) = initial_search.build_hit_graph(true)?;
        let mut search = continuation(inputs)?;
        search.batch_size = NonZeroUsize::MAX;
        search.adapt_batch(&HitProgress::BelowLimit { count: 1 });
        assert_eq!(search.batch_len(), 3);
        search.batch_size = NonZeroUsize::MAX;
        search.adapt_batch(&HitProgress::BelowLimit { count: 1 });
        assert_eq!(search.batch_len(), 3);
        search.batch_size = NonZeroUsize::MAX;
        search.adapt_batch(&HitProgress::AtLimit { nth_timestamp: 110 });
        assert_eq!(search.batch_len(), 2);
        Ok(())
    }

    #[test]
    fn last_permitted_batch_consumes_all_eligible_archives() -> anyhow::Result<()> {
        let mut search = search(&(1..=20).collect::<Vec<_>>());
        search.batches_left = 2;
        let (_, inputs) = search.build_hit_graph(true)?;
        let mut remaining = continuation(inputs)?;
        remaining.adapt_batch(&HitProgress::AtLimit { nth_timestamp: 5 });
        assert_eq!(remaining.batch_size.get(), 4);
        assert_eq!(remaining.batch_len(), 14);
        let (last, _inputs) = remaining.build_hit_graph(false)?;
        assert_eq!(last.get_num_tasks(), 14);
        assert_eq!(last.get_commit_task_descriptor(), None);
        assert_eq!(last.get_task_graph_output_indices(), Vec::<usize>::new());
        Ok(())
    }

    #[test]
    fn hit_graph_accepts_the_maximum_budget_but_rejects_one_more() -> anyhow::Result<()> {
        use super::Error;

        let max_batches = MAX_DEPTH as usize + 1;
        let mut at_limit = search(&[130, 110, 105]);
        at_limit.batches_left = max_batches;
        at_limit.build_hit_graph(false)?;

        let mut above_limit = search(&[130, 110, 105]);
        above_limit.batches_left = max_batches + 1;
        let error = above_limit
            .build_hit_graph(false)
            .expect_err("the hit-root budget exceeds the Spider depth limit");
        assert!(
            matches!(error, Error::BatchDepthExceeded { batches_left, max_batches: maximum }
            if batches_left == max_batches + 1 && maximum == max_batches),
            "unexpected error: {error:?}"
        );
        Ok(())
    }

    #[test]
    fn combined_root_accepts_the_maximum_budget_but_rejects_one_more() {
        use super::Error;

        let max_batches = MAX_DEPTH as usize;
        let mut search = search(&[130, 110, 105]);
        search.batches_left = max_batches;
        search
            .validate_combined_root_depth()
            .expect("the budget fits below the combined root");

        search.batches_left = max_batches + 1;
        let error = search
            .validate_combined_root_depth()
            .expect_err("the budget exceeds the combined-root limit");
        assert!(
            matches!(error, Error::BatchDepthExceeded { batches_left, max_batches: maximum }
            if batches_left == max_batches + 1 && maximum == max_batches),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn only_hit_searches_inherit_the_inclusive_cutoff_and_limit() -> anyhow::Result<()> {
        use crate::job_config::QueryOutput;
        use crate::job_config::ResultsCacheOutput;

        let archive_bounds = [130, 110, 105];
        for (user_start, expected_hit_start) in [(None, 100), (Some(90), 100), (Some(110), 110)] {
            let mut search = search(&archive_bounds);
            search.query.time_range = TimeRange::new(user_start, Some(150))?;
            search.adapt_batch(&HitProgress::AtLimit { nth_timestamp: 100 });
            let (timeline, inputs) = search.build_timeline_graph()?;
            assert_eq!(timeline.get_num_tasks(), archive_bounds.len());
            assert_eq!(timeline.get_commit_task_descriptor(), None);
            let values = inputs.into_positional_inputs(identity);
            let (archive_inputs, remainder) = values.as_chunks::<5>();
            assert_eq!(remainder, &[] as &[Vec<u8>]);
            assert_eq!(archive_inputs.len(), archive_bounds.len());
            for (index, inputs) in archive_inputs.iter().enumerate() {
                let task = timeline
                    .get_task(index)
                    .expect("timeline counts every selected archive");
                assert_eq!(task.get_tdl_context().task_func, "query::count_timeline");
                assert!(task.is_entry_task());
                assert_eq!(
                    rmp_serde::from_slice::<SearchQuery>(&inputs[1])?,
                    search.query
                );
                assert_eq!(
                    rmp_serde::from_slice::<QueryOutput>(&inputs[4])?,
                    QueryOutput::ResultsCache(ResultsCacheOutput {
                        max_num_results: None,
                        aggregation: search.aggregation,
                    })
                );
            }
            let limit = search.limit;
            let (_, inputs) = search.build_hit_graph(false)?;
            let values = inputs.into_positional_inputs(identity);
            let (archive_inputs, remainder) = values.as_chunks::<5>();
            assert_eq!(remainder, &[] as &[Vec<u8>]);
            assert_eq!(archive_inputs.len(), archive_bounds.len());
            for inputs in archive_inputs {
                let query: SearchQuery = rmp_serde::from_slice(&inputs[1])?;
                assert_eq!(
                    query.time_range,
                    TimeRange::new(Some(expected_hit_start), Some(150))?
                );
                assert_eq!(
                    rmp_serde::from_slice::<QueryOutput>(&inputs[4])?,
                    QueryOutput::ResultsCache(ResultsCacheOutput {
                        max_num_results: Some(limit),
                        aggregation: None,
                    })
                );
            }
        }
        Ok(())
    }

    #[test]
    fn nonpositive_cutoffs_leave_zero_bound_archives_unbounded() -> anyhow::Result<()> {
        for nth_timestamp in [0, -1] {
            let mut search = search(&[0]);
            search.adapt_batch(&HitProgress::AtLimit { nth_timestamp });
            let (_, inputs) = search.build_hit_graph(false)?;
            let values = inputs.into_positional_inputs(identity);
            let query: SearchQuery = rmp_serde::from_slice(&values[1])?;
            assert_eq!(
                query.time_range,
                TimeRange::default(),
                "cutoff {nth_timestamp}"
            );
        }
        Ok(())
    }

    #[test]
    fn decoding_search_state_rejects_an_unordered_suffix() -> anyhow::Result<()> {
        let mut search = search(&[130, 110, 99]);
        search.archives.swap(0, 1);
        let error = rmp_serde::from_slice::<TopNSearch>(&rmp_serde::to_vec(&search)?)
            .expect_err("only a descending suffix can be used for cutoff pruning");
        assert!(
            error
                .to_string()
                .contains("archives must be ordered by descending upper bound")
        );
        Ok(())
    }

    /// # Returns
    ///
    /// A combined search with archives at the supplied upper bounds.
    ///
    /// # Panics
    ///
    /// Panics if an upper bound cannot be represented as a nonnegative twelve-digit UUID suffix.
    /// Also panics if an archive index is too large for its retry count.
    fn search(upper_bounds: &[i64]) -> TopNSearch {
        use non_empty_string::NonEmptyString;
        use spider_core::task::ExecutionPolicy;

        use super::SearchArchive;
        use crate::dataset::DatasetName;
        use crate::dataset::NonEmptyDatasetNames;
        use crate::job_config::Aggregation;
        use crate::types::PositiveI64;
        use crate::types::non_empty_string::ExpectedNonEmpty;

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
            .enumerate()
            .map(|(index, &upper_bound)| SearchArchive {
                dataset: dataset.clone(),
                uuid: format!("00000000-0000-0000-0000-{upper_bound:012}")
                    .parse()
                    .expect("the upper bound must form a valid UUID suffix"),
                upper_bound,
                policy: ExecutionPolicy {
                    max_num_retry: u32::try_from(index + 2)
                        .expect("the retry count must fit in a u32"),
                    ..ExecutionPolicy::default()
                },
            })
            .collect();
        TopNSearch::new(
            42,
            query,
            archives,
            NonZeroU32::new(3).expect("3 is positive"),
            Some(Aggregation::CountByTime {
                bucket_size_millisecs: PositiveI64::new(60_000).expect("60,000 is positive"),
            }),
            NonZeroUsize::new(2).expect("2 is positive"),
            NonZeroUsize::new(4).expect("4 is positive"),
        )
    }

    /// # Returns
    ///
    /// The continuation carried by the finisher's last graph input on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`rmp_serde::from_slice`]'s errors.
    ///
    /// # Panics
    ///
    /// Panics if the graph inputs are empty.
    fn continuation(inputs: TaskGraphInput) -> anyhow::Result<TopNSearch> {
        let values = inputs.into_positional_inputs(identity);
        Ok(rmp_serde::from_slice(
            values.last().expect("a finisher has a continuation input"),
        )?)
    }

    /// # Returns
    ///
    /// The ordered upper bounds of the archives remaining in the search.
    fn upper_bounds(search: &TopNSearch) -> Vec<i64> {
        search
            .archives
            .iter()
            .map(|archive| archive.upper_bound)
            .collect()
    }
}
