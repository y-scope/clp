//! Spider task graphs and continuation state for bounded results-cache searches.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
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
use spider_core::task::TerminationTaskDescriptor;
use spider_core::task::ValueTypeDescriptor;
use spider_core::types::io::TaskGraphInput;
use spider_core::types::io::TaskGraphInputBuilder;

use crate::job_config::Aggregation;
use crate::job_config::QueryJobId;
use crate::job_config::QueryOutput;
use crate::job_config::ResultsCacheOutput;
use crate::job_config::ReversedTimeRangeError;
use crate::job_config::SearchQuery;
use crate::task_io::query::SelectedArchive;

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

    #[error(transparent)]
    Graph(#[from] spider_core::task::Error),

    #[error(transparent)]
    Input(#[from] spider_core::types::io::TaskGraphInputError),

    #[error(transparent)]
    TimeRange(#[from] ReversedTimeRangeError),
}

/// The capped progress of a hit collection after a batch.
#[derive(Debug)]
pub enum HitProgress {
    /// The hit collection holds `count` distinct search hits, fewer than N.
    BelowLimit { count: u32 },

    /// The hit collection holds at least N distinct search hits. `nth_timestamp_millisecs` is the
    /// timestamp of the Nth hit in the API's sort order (timestamp descending, then `_id`
    /// ascending): the cutoff below which an unopened archive can't contribute.
    AtLimit { nth_timestamp_millisecs: i64 },
}

/// Validated settings of a search's hit-batch chain.
#[derive(Debug, PartialEq, Eq)]
pub struct HitBatchConfig {
    /// The initial batch width W: the first batch's width and the floor of every later width.
    initial_batch_size: NonZeroUsize,

    /// The number of hit-batch levels the chain may use.
    max_batches: NonZeroUsize,
}

impl HitBatchConfig {
    /// # Returns
    ///
    /// The batch settings for a root search, using as many levels as Spider permits.
    ///
    /// # Panics
    ///
    /// Panics if Spider's depth limit does not allow any hit batches.
    #[must_use]
    pub const fn for_root(initial_batch_size: NonZeroUsize, has_timeline: bool) -> Self {
        let max_batches = if has_timeline {
            MAX_LAUNCHER_ROOT_BATCHES
        } else {
            MAX_HIT_ROOT_BATCHES
        };
        Self {
            initial_batch_size,
            max_batches: NonZeroUsize::new(max_batches)
                .expect("Spider permits at least one level of hit batches"),
        }
    }

    /// Factory function.
    ///
    /// # Returns
    ///
    /// The validated hit-batch settings on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::BatchDepthExceeded`] if `max_batches` exceeds the hit root's limit.
    pub const fn new(
        initial_batch_size: NonZeroUsize,
        max_batches: NonZeroUsize,
    ) -> Result<Self, Error> {
        if max_batches.get() > MAX_HIT_ROOT_BATCHES {
            return Err(Error::BatchDepthExceeded {
                batches_left: max_batches.get(),
                max_batches: MAX_HIT_ROOT_BATCHES,
            });
        }
        Ok(Self {
            initial_batch_size,
            max_batches,
        })
    }
}

/// Frozen search inputs and state for the unopened archive suffix.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TopNSearch {
    job_id: QueryJobId,
    query: SearchQuery,
    #[serde(deserialize_with = "TopNSearch::deserialize_ordered_archives")]
    archives: Vec<SelectedArchive>,
    archive_task_max_num_retry: u32,
    limit: NonZeroU32,
    initial_batch_size: NonZeroUsize,
    current_batch_size: NonZeroUsize,
    previous_hit_count: u32,
    cutoff_timestamp_millisecs: Option<i64>,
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
        mut archives: Vec<SelectedArchive>,
        archive_task_max_num_retry: u32,
        limit: NonZeroU32,
        batch_config: &HitBatchConfig,
    ) -> Self {
        archives.sort_unstable_by_key(|archive| {
            std::cmp::Reverse(timestamp_upper_bound_millisecs(
                archive.end_timestamp_millisecs,
            ))
        });
        Self {
            job_id,
            query,
            archives,
            archive_task_max_num_retry,
            limit,
            initial_batch_size: batch_config.initial_batch_size,
            current_batch_size: batch_config.initial_batch_size,
            previous_hit_count: 0,
            cutoff_timestamp_millisecs: None,
            batches_left: batch_config.max_batches.get(),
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

    /// Checks whether the hit batch budget fits below the launcher root.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::BatchDepthExceeded`] if the remaining budget exceeds the launcher root's limit.
    pub const fn validate_launcher_root_depth(&self) -> Result<(), Error> {
        if self.batches_left > MAX_LAUNCHER_ROOT_BATCHES {
            return Err(Error::BatchDepthExceeded {
                batches_left: self.batches_left,
                max_batches: MAX_LAUNCHER_ROOT_BATCHES,
            });
        }
        Ok(())
    }

    /// Builds the root graph for this search.
    ///
    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The root task graph.
    /// * Its positional inputs.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::EmptySelection`] if there are no archives.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::build_first_hit_graph`]'s errors.
    /// * [`Self::validate_launcher_root_depth`]'s errors.
    /// * [`TaskGraph::new`]'s errors.
    /// * [`ValueTypeDescriptor::struct_from_name`]'s errors.
    /// * [`TaskGraph::insert_task`]'s errors.
    /// * [`TaskGraphInputBuilder::append_task_input`]'s errors.
    pub fn build_root_graph(
        self,
        aggregation: Option<Aggregation>,
    ) -> Result<(TaskGraph, TaskGraphInput), Error> {
        let Some(aggregation) = aggregation else {
            return self.build_first_hit_graph(true);
        };
        if self.archives.is_empty() {
            return Err(Error::EmptySelection);
        }
        self.validate_launcher_root_depth()?;
        let mut graph = TaskGraph::new(Some(timeline_commit_task()), None)?;
        graph.insert_task(TaskDescriptor {
            tdl_context: tdl_context("query::launch_top_n_query_subtrees"),
            execution_policy: Some(control_execution_policy()),
            inputs: vec![
                DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name("TopNSearch")?),
                DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name(
                    "Option<Aggregation>",
                )?),
            ],
            outputs: vec![],
            input_sources: None,
            wait_for: vec![],
        })?;
        let mut inputs = TaskGraphInputBuilder::new();
        inputs.append_task_input(&self)?;
        inputs.append_task_input(&Some(aggregation))?;
        Ok((graph, inputs.build()))
    }

    /// Builds the first hit batch of a chain.
    ///
    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The hit batch graph.
    /// * Its positional inputs.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::build_batch_graph`]'s errors.
    pub fn build_first_hit_graph(
        self,
        publish_hits: bool,
    ) -> Result<(TaskGraph, TaskGraphInput), Error> {
        self.build_batch_graph(publish_hits)
    }

    /// Applies the hit collection's progress after the latest batch, as [`Self::adapt_batch`]
    /// describes, then builds the next hit batch, which doesn't publish the hits.
    ///
    /// # Returns
    ///
    /// On success, `None` if no eligible archive remains after applying `progress`, or a tuple
    /// containing:
    ///
    /// * The next hit batch graph.
    /// * Its positional inputs.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::EmptySelection`] if there are no remaining archives before applying `progress`.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Self::build_batch_graph`]'s errors.
    pub fn build_next_hit_graph(
        mut self,
        progress: &HitProgress,
    ) -> Result<Option<(TaskGraph, TaskGraphInput)>, Error> {
        if self.archives.is_empty() {
            return Err(Error::EmptySelection);
        }
        self.adapt_batch(progress);
        if self.archives.is_empty() {
            return Ok(None);
        }
        self.build_batch_graph(false).map(Some)
    }

    /// Builds the timeline child, which counts every selected archive's events by `aggregation`
    /// under the original query.
    ///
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
    ///
    /// ## Forwarded from calls
    ///
    /// * [`TaskGraph::new`]'s errors.
    /// * [`append_archive_tasks`]'s errors.
    pub fn build_timeline_graph(
        &self,
        aggregation: Aggregation,
    ) -> Result<(TaskGraph, TaskGraphInput), Error> {
        if self.archives.is_empty() {
            return Err(Error::EmptySelection);
        }
        let (graph, inputs) = append_archive_tasks(
            TaskGraph::new(None, None)?,
            self.job_id,
            &self.query,
            &QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: None,
                aggregation: Some(aggregation),
            }),
            "query::count_timeline",
            &self.archives,
            self.archive_task_max_num_retry,
        )?;
        Ok((graph, inputs.build()))
    }

    /// Updates the eligible archive suffix and the next hit batch width from observed progress.
    ///
    /// `progress` is the hit collection's state after the batch just dispatched. The algorithm uses
    /// these symbols:
    ///
    /// * N: the hit limit.
    /// * W: the initial batch size, the minimum width of every batch.
    /// * H: the number of archives in the batch just dispatched (`current_batch_size`).
    /// * C: the capped hit count in `progress`.
    /// * P: the capped hit count after the previous batch (`previous_hit_count`).
    /// * T: the Nth hit's timestamp in `progress`, once the hit collection holds N hits.
    ///
    /// The next width is requested as follows:
    ///
    /// * Below N ([`HitProgress::BelowLimit`]) with new hits (C > P): forecast the archives needed
    ///   to reach N at the latest batch's yield, `ceil((N - C) * H / (C - P))`.
    /// * Below N without new hits (C <= P): there's no yield to extrapolate from, so request 4H.
    /// * At N ([`HitProgress::AtLimit`]):
    ///   * Drop every remaining archive whose timestamp upper bound is below T, since none of its
    ///     events can enter the top N. An archive whose upper bound equals T stays eligible, since
    ///     an event at T can still win the tie on `_id`.
    ///   * Record T as the cutoff. Later hit searches use a positive cutoff as an inclusive lower
    ///     timestamp bound.
    ///   * Request 2H.
    ///
    /// The request is then raised to at least W and capped at 4H (the cap wins if W exceeds 4H),
    /// and limited to the eligible archives that remain. At the last permitted batch level,
    /// [`Self::build_next_hit_graph`] dispatches every remaining archive regardless of this width.
    /// Finally, C (N at the limit) becomes P for the next call.
    fn adapt_batch(&mut self, progress: &HitProgress) {
        const MAX_GROWTH_MULTIPLIER: usize = 4;
        const AT_LIMIT_GROWTH_MULTIPLIER: usize = 2;

        let previous_width = self.current_batch_size.get();
        let growth_cap = previous_width.saturating_mul(MAX_GROWTH_MULTIPLIER);
        let (count, raw_width) = match *progress {
            HitProgress::AtLimit {
                nth_timestamp_millisecs,
            } => {
                let eligible = self.archives.partition_point(|archive| {
                    timestamp_upper_bound_millisecs(archive.end_timestamp_millisecs)
                        >= nth_timestamp_millisecs
                });
                self.archives.truncate(eligible);
                self.cutoff_timestamp_millisecs = Some(nth_timestamp_millisecs);
                (
                    self.limit.get(),
                    previous_width.saturating_mul(AT_LIMIT_GROWTH_MULTIPLIER),
                )
            }
            HitProgress::BelowLimit { count } if count > self.previous_hit_count => {
                let deficit = self.limit.get().saturating_sub(count);
                let yield_count = count - self.previous_hit_count;
                let widened_previous_width =
                    u128::try_from(previous_width).expect("a `usize` always fits in a `u128`");
                let forecast = (u128::from(deficit) * widened_previous_width)
                    .div_ceil(u128::from(yield_count));
                (count, usize::try_from(forecast).unwrap_or(usize::MAX))
            }
            HitProgress::BelowLimit { count } => (count, growth_cap),
        };
        let requested = raw_width.max(self.initial_batch_size.get()).min(growth_cap);
        if let Some(width) = NonZeroUsize::new(requested.min(self.archives.len())) {
            self.current_batch_size = width;
        }
        self.previous_hit_count = count;
    }

    /// Builds a hit batch from the head of the remaining archives, with a commit that publishes the
    /// hits if `publish_hits` is set.
    ///
    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The hit batch graph.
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
    /// * [`append_archive_search_tasks`]'s errors.
    /// * [`Self::append_finisher`]'s errors.
    ///
    /// # Panics
    ///
    /// Panics if a nonempty selection produces an empty batch.
    fn build_batch_graph(
        mut self,
        publish_hits: bool,
    ) -> Result<(TaskGraph, TaskGraphInput), Error> {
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
        let graph = TaskGraph::new(commit, None)?;
        let batch_len = self.batch_len();
        let adjusted_query;
        // Nonpositive cutoffs can leave zero-bound archives that cannot apply time filters.
        let query = if let Some(cutoff_timestamp_millisecs) = self
            .cutoff_timestamp_millisecs
            .filter(|&cutoff_timestamp_millisecs| cutoff_timestamp_millisecs > 0)
        {
            let range = self.query.time_range;
            adjusted_query = SearchQuery {
                time_range: crate::job_config::TimeRange::new(
                    range
                        .begin_timestamp_millisecs()
                        .max(Some(cutoff_timestamp_millisecs)),
                    range.end_timestamp_millisecs(),
                )?,
                ..self.query.clone()
            };
            &adjusted_query
        } else {
            &self.query
        };
        let (mut graph, mut inputs) = append_archive_search_tasks(
            graph,
            self.job_id,
            query,
            &QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: Some(self.limit),
                aggregation: None,
            }),
            &self.archives[..batch_len],
            self.archive_task_max_num_retry,
        )?;

        if batch_len < self.archives.len() || publish_hits {
            self.archives.drain(..batch_len);
            self.current_batch_size =
                NonZeroUsize::new(batch_len).expect("a nonempty batch was dispatched");
            self.batches_left -= 1;
            self.append_finisher(&mut graph, &mut inputs)?;
        }
        Ok((graph, inputs.build()))
    }

    /// # Returns
    ///
    /// The number of archives to dispatch in the next hit batch.
    fn batch_len(&self) -> usize {
        if self.batches_left == 1 {
            self.archives.len()
        } else {
            self.current_batch_size.get().min(self.archives.len())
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
    ) -> Result<Vec<SelectedArchive>, DeserializerType::Error> {
        let archives = Vec::<SelectedArchive>::deserialize(deserializer)?;
        if !archives.is_sorted_by(|left, right| {
            timestamp_upper_bound_millisecs(left.end_timestamp_millisecs)
                >= timestamp_upper_bound_millisecs(right.end_timestamp_millisecs)
        }) {
            return Err(serde::de::Error::custom(
                "archives must be ordered by descending upper bound",
            ));
        }
        Ok(archives)
    }
}

/// Appends a search task and positional inputs for each archive.
///
/// # Returns
///
/// A tuple on success, containing:
///
/// * The graph with the new archive tasks.
/// * The builder with the corresponding positional inputs.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`append_archive_tasks`]'s errors.
pub fn append_archive_search_tasks(
    graph: TaskGraph,
    job_id: QueryJobId,
    query: &SearchQuery,
    output: &QueryOutput,
    archives: &[SelectedArchive],
    max_num_retry: u32,
) -> Result<(TaskGraph, TaskGraphInputBuilder), Error> {
    append_archive_tasks(
        graph,
        job_id,
        query,
        output,
        "query::clp_s_search",
        archives,
        max_num_retry,
    )
}

/// # Returns
///
/// The commit task that publishes the query's completed timeline.
#[must_use]
pub fn timeline_commit_task() -> TerminationTaskDescriptor {
    TerminationTaskDescriptor {
        tdl_context: tdl_context("query::commit_timeline"),
        execution_policy: Some(control_execution_policy()),
    }
}

const MAX_LAUNCHER_ROOT_BATCHES: usize = spider_core::job::submission::MAX_DEPTH as usize;
const MAX_HIT_ROOT_BATCHES: usize = MAX_LAUNCHER_ROOT_BATCHES + 1;

/// Appends a regular task and positional inputs for each archive.
///
/// # Returns
///
/// A tuple on success, containing:
///
/// * The graph with the new archive tasks.
/// * The builder with the corresponding positional inputs.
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
    mut graph: TaskGraph,
    job_id: QueryJobId,
    query: &SearchQuery,
    output: &QueryOutput,
    task_function: &str,
    archives: &[SelectedArchive],
    max_num_retry: u32,
) -> Result<(TaskGraph, TaskGraphInputBuilder), Error> {
    let mut inputs = TaskGraphInputBuilder::new();
    // Keep task names and positional input order in sync with the TDL package.
    let job_id_input = inputs.create_shared_input_payload(&job_id)?;
    let query_input = inputs.create_shared_input_payload(query)?;
    let output_input = inputs.create_shared_input_payload(output)?;
    let mut dataset_inputs = HashMap::new();
    for archive in archives {
        graph.insert_task(TaskDescriptor {
            tdl_context: tdl_context(task_function),
            execution_policy: Some(ExecutionPolicy {
                max_num_retry,
                timeout_policy: archive.timeout_policy.clone(),
                ..ExecutionPolicy::default()
            }),
            inputs: vec![
                DataTypeDescriptor::Value(ValueTypeDescriptor::int32()),
                DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name("SearchQuery")?),
                DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name("DatasetName")?),
                DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name("NonEmptyString")?),
                DataTypeDescriptor::Value(ValueTypeDescriptor::struct_from_name("QueryOutput")?),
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
    Ok((graph, inputs))
}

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
/// The execution policy for top-N control tasks and result publication tasks.
fn control_execution_policy() -> ExecutionPolicy {
    ExecutionPolicy {
        max_num_retry: 3,
        max_num_instances: 1,
        ..ExecutionPolicy::default()
    }
}

/// # Returns
///
/// The timestamp upper bound of an archive that ends at `end_timestamp_millisecs`: the end
/// timestamp, or 0 if it's negative.
fn timestamp_upper_bound_millisecs(end_timestamp_millisecs: i64) -> i64 {
    end_timestamp_millisecs.max(0)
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
    use crate::archive::ArchiveUuid;
    use crate::job_config::SearchQuery;
    use crate::job_config::TimeRange;

    #[test]
    fn root_with_aggregation_launches_subtrees_and_commits_timeline() -> anyhow::Result<()> {
        use spider_core::types::io::TaskGraphInputEntry;

        use crate::job_config::Aggregation;
        use crate::types::PositiveI64;

        let end_timestamps_millisecs = [130, 110];
        let search = search(&end_timestamps_millisecs);
        let job_id = search.job_id();
        let aggregation = Some(Aggregation::CountByTime {
            bucket_size_millisecs: PositiveI64::new(60_000).expect("60,000 is positive"),
        });
        let (graph, inputs) = search.build_root_graph(aggregation)?;
        assert_eq!(graph.get_num_tasks(), 1);
        assert_eq!(
            graph
                .get_task(0)
                .expect("the root contains the launcher")
                .get_tdl_context()
                .task_func,
            "query::launch_top_n_query_subtrees"
        );
        assert_eq!(
            graph
                .get_commit_task_descriptor()
                .expect("the root publishes the merged timeline")
                .tdl_context
                .task_func,
            "query::commit_timeline"
        );
        let [
            TaskGraphInputEntry::ValuePayload(search_input),
            TaskGraphInputEntry::ValuePayload(aggregation_input),
        ] = inputs.get_positional_inputs()
        else {
            anyhow::bail!("expected search state and aggregation as positional values");
        };
        let search = rmp_serde::from_slice::<TopNSearch>(search_input)?;
        assert_eq!(search.job_id(), job_id);
        assert_eq!(
            search.num_remaining_archives(),
            end_timestamps_millisecs.len()
        );
        assert_eq!(
            rmp_serde::from_slice::<Option<Aggregation>>(aggregation_input)?,
            aggregation
        );
        Ok(())
    }

    #[test]
    fn hit_finisher_waits_for_all_archives_and_keeps_its_external_input() -> anyhow::Result<()> {
        use spider_core::types::io::TaskGraphInputEntry;

        let search = search(&[130, 110, 105, 104, 100, 99]);
        let (graph, inputs) = search.build_first_hit_graph(true)?;
        let graph = super::TaskGraph::from_zstd_compressed_json(&graph.to_zstd_compressed_json()?)?;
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
        for (index, hard_timeout_ms) in [300_000, 300_001].into_iter().enumerate() {
            let task = graph
                .get_task(index)
                .expect("the batch contains both archive searches");
            assert_eq!(task.get_tdl_context().task_func, "query::clp_s_search");
            let policy = task.get_execution_policy();
            assert_eq!(policy.max_num_retry, 2);
            assert_eq!(policy.timeout_policy.hard_timeout_ms, hard_timeout_ms);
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
        assert_eq!(rmp_serde::from_slice::<super::QueryJobId>(&values[0])?, 42);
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
        assert_eq!(
            timestamp_upper_bounds_millisecs(&continuation),
            [105, 104, 100, 99]
        );
        assert_eq!(continuation.archive_task_max_num_retry, 2);
        assert_eq!(continuation.initial_batch_size.get(), 2);
        assert_eq!(continuation.current_batch_size.get(), 2);
        assert_eq!(continuation.previous_hit_count, 0);
        assert_eq!(continuation.batches_left, 3);
        Ok(())
    }

    #[test]
    fn single_batch_publishes_and_carries_an_empty_suffix() -> anyhow::Result<()> {
        let (graph, inputs) = search(&[130]).build_first_hit_graph(true)?;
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
        assert_eq!(
            timestamp_upper_bounds_millisecs(&continuation),
            Vec::<i64>::new()
        );
        assert_eq!(continuation.current_batch_size.get(), 1);
        assert_eq!(continuation.initial_batch_size.get(), 2);
        Ok(())
    }

    #[test]
    fn adaptive_batches_keep_the_archive_tied_at_the_nth_timestamp() -> anyhow::Result<()> {
        let search = search(&[99, 130, 100, 110, 105, 104]);
        assert_eq!(search.batch_len(), 2);
        let (_, inputs) = search.build_first_hit_graph(true)?;
        let (middle, inputs) = continuation(inputs)?
            .build_next_hit_graph(&HitProgress::BelowLimit { count: 2 })?
            .expect("archives remain below the hit limit");
        assert_eq!(middle.get_num_tasks(), 3);
        assert_eq!(middle.get_commit_task_descriptor(), None);
        let remaining = continuation(inputs)?;
        assert_eq!(remaining.current_batch_size.get(), 2);
        assert_eq!(remaining.previous_hit_count, 2);
        assert_eq!(remaining.cutoff_timestamp_millisecs, None);
        assert_eq!(timestamp_upper_bounds_millisecs(&remaining), [100, 99]);
        let (last, inputs) = remaining
            .build_next_hit_graph(&HitProgress::AtLimit {
                nth_timestamp_millisecs: 100,
            })?
            .expect("the archive tied at the Nth timestamp remains");
        assert_eq!(last.get_num_tasks(), 1);
        assert_eq!(last.get_commit_task_descriptor(), None);
        assert_eq!(last.get_task_graph_output_indices(), Vec::<usize>::new());
        let values = inputs.into_positional_inputs(identity);
        assert_eq!(
            rmp_serde::from_slice::<SearchQuery>(&values[1])?.time_range,
            TimeRange::new(Some(100), None)?
        );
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
        let (_, inputs) = initial_search.build_first_hit_graph(true)?;
        let mut search = continuation(inputs)?;
        search.previous_hit_count = 6;
        search.adapt_batch(&HitProgress::BelowLimit { count: 9 });
        assert_eq!(search.batch_len(), 4);

        search.current_batch_size = NonZeroUsize::new(2).expect("2 is positive");
        search.previous_hit_count = 6;
        search.adapt_batch(&HitProgress::BelowLimit { count: 8 });
        assert_eq!(search.batch_len(), 7);

        search.current_batch_size = NonZeroUsize::new(2).expect("2 is positive");
        search.previous_hit_count = 0;
        search.adapt_batch(&HitProgress::BelowLimit { count: 1 });
        assert_eq!(search.batch_len(), 8);
        Ok(())
    }

    #[test]
    fn zero_yield_quadruples_and_full_table_doubles_the_previous_width() -> anyhow::Result<()> {
        let (_, inputs) = search(&(1..=22).collect::<Vec<_>>()).build_first_hit_graph(true)?;
        let mut search = continuation(inputs)?;
        search.adapt_batch(&HitProgress::BelowLimit { count: 0 });
        assert_eq!(search.batch_len(), 8);
        search.adapt_batch(&HitProgress::AtLimit {
            nth_timestamp_millisecs: 3,
        });
        assert_eq!(search.batch_len(), 16);
        assert_eq!(search.num_remaining_archives(), 18);
        search.adapt_batch(&HitProgress::AtLimit {
            nth_timestamp_millisecs: 21,
        });
        assert_eq!(search.batch_len(), 0);
        Ok(())
    }

    #[test]
    fn large_growth_and_forecast_saturate_before_clipping_to_the_remainder() -> anyhow::Result<()> {
        let mut initial_search = search(&[140, 135, 130, 110, 105]);
        initial_search.limit = NonZeroU32::MAX;
        let (_, inputs) = initial_search.build_first_hit_graph(true)?;
        let mut search = continuation(inputs)?;
        search.current_batch_size = NonZeroUsize::MAX;
        search.adapt_batch(&HitProgress::BelowLimit { count: 1 });
        assert_eq!(search.batch_len(), 3);
        search.current_batch_size = NonZeroUsize::MAX;
        search.adapt_batch(&HitProgress::BelowLimit { count: 1 });
        assert_eq!(search.batch_len(), 3);
        search.current_batch_size = NonZeroUsize::MAX;
        search.adapt_batch(&HitProgress::AtLimit {
            nth_timestamp_millisecs: 110,
        });
        assert_eq!(search.batch_len(), 2);
        Ok(())
    }

    #[test]
    fn next_hit_graph_is_absent_when_the_cutoff_trims_every_archive() -> anyhow::Result<()> {
        let (_, inputs) = search(&[130, 110, 105]).build_first_hit_graph(true)?;
        let remaining = continuation(inputs)?;
        assert_eq!(timestamp_upper_bounds_millisecs(&remaining), [105]);
        assert_eq!(
            remaining.build_next_hit_graph(&HitProgress::AtLimit {
                nth_timestamp_millisecs: 106,
            })?,
            None
        );
        Ok(())
    }

    #[test]
    fn last_permitted_batch_consumes_all_eligible_archives() -> anyhow::Result<()> {
        let mut search = search(&(1..=20).collect::<Vec<_>>());
        search.batches_left = 2;
        let (_, inputs) = search.build_first_hit_graph(true)?;
        let (last, _inputs) = continuation(inputs)?
            .build_next_hit_graph(&HitProgress::AtLimit {
                nth_timestamp_millisecs: 5,
            })?
            .expect("archives at or above the cutoff remain");
        assert_eq!(last.get_num_tasks(), 14);
        assert_eq!(last.get_commit_task_descriptor(), None);
        assert_eq!(last.get_task_graph_output_indices(), Vec::<usize>::new());
        Ok(())
    }

    #[test]
    fn hit_graph_accepts_the_maximum_budget_but_rejects_one_more() -> anyhow::Result<()> {
        let max_batches = MAX_DEPTH as usize + 1;
        let mut at_limit = search(&[130, 110, 105]);
        at_limit.batches_left = max_batches;
        at_limit.build_first_hit_graph(false)?;

        let mut above_limit = search(&[130, 110, 105]);
        above_limit.batches_left = max_batches + 1;
        let error = above_limit
            .build_first_hit_graph(false)
            .expect_err("the hit-root budget exceeds the Spider depth limit");
        assert!(
            matches!(error, super::Error::BatchDepthExceeded { batches_left, max_batches: maximum }
            if batches_left == max_batches + 1 && maximum == max_batches),
            "unexpected error: {error:?}"
        );
        Ok(())
    }

    #[test]
    fn hit_batch_config_accepts_the_maximum_budget_but_rejects_one_more() -> anyhow::Result<()> {
        use super::HitBatchConfig;

        let max_batches = MAX_DEPTH as usize + 1;
        let initial_batch_size = NonZeroUsize::MIN;
        let at_limit = NonZeroUsize::new(max_batches).expect("the hit-root limit is positive");
        assert_eq!(
            HitBatchConfig::new(initial_batch_size, at_limit)?,
            HitBatchConfig {
                initial_batch_size,
                max_batches: at_limit,
            }
        );

        let above_limit = at_limit.saturating_add(1);
        let error = HitBatchConfig::new(initial_batch_size, above_limit)
            .expect_err("the budget exceeds the hit-root limit");
        assert!(
            matches!(error, super::Error::BatchDepthExceeded { batches_left, max_batches: maximum }
            if batches_left == max_batches + 1 && maximum == max_batches),
            "unexpected error: {error:?}"
        );
        Ok(())
    }

    #[test]
    fn launcher_root_accepts_the_maximum_budget_but_rejects_one_more() {
        let max_batches = MAX_DEPTH as usize;
        let mut search = search(&[130, 110, 105]);
        search.batches_left = max_batches;
        search
            .validate_launcher_root_depth()
            .expect("the budget fits below the launcher root");

        search.batches_left = max_batches + 1;
        let error = search
            .validate_launcher_root_depth()
            .expect_err("the budget exceeds the launcher-root limit");
        assert!(
            matches!(error, super::Error::BatchDepthExceeded { batches_left, max_batches: maximum }
            if batches_left == max_batches + 1 && maximum == max_batches),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn only_hit_searches_inherit_the_inclusive_cutoff_and_limit() -> anyhow::Result<()> {
        use crate::job_config::QueryOutput;
        use crate::job_config::ResultsCacheOutput;

        let aggregation = crate::job_config::Aggregation::CountByTime {
            bucket_size_millisecs: crate::types::PositiveI64::new(60_000)
                .expect("60,000 is positive"),
        };
        let end_timestamps_millisecs = [130, 110, 105];
        for (user_begin_timestamp_millisecs, expected_hit_begin_timestamp_millisecs) in
            [(None, 100), (Some(90), 100), (Some(110), 110)]
        {
            let mut search = search(&end_timestamps_millisecs);
            search.query.time_range = TimeRange::new(user_begin_timestamp_millisecs, Some(150))?;
            search.adapt_batch(&HitProgress::AtLimit {
                nth_timestamp_millisecs: 100,
            });
            let (timeline, inputs) = search.build_timeline_graph(aggregation)?;
            assert_eq!(timeline.get_num_tasks(), end_timestamps_millisecs.len());
            assert_eq!(timeline.get_commit_task_descriptor(), None);
            let values = inputs.into_positional_inputs(identity);
            let (archive_inputs, remainder) = values.as_chunks::<5>();
            assert_eq!(remainder, &[] as &[Vec<u8>]);
            assert_eq!(archive_inputs.len(), end_timestamps_millisecs.len());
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
                        aggregation: Some(aggregation),
                    })
                );
            }
            let limit = search.limit;
            let (_, inputs) = search.build_batch_graph(false)?;
            let values = inputs.into_positional_inputs(identity);
            let (archive_inputs, remainder) = values.as_chunks::<5>();
            assert_eq!(remainder, &[] as &[Vec<u8>]);
            assert_eq!(archive_inputs.len(), end_timestamps_millisecs.len());
            for inputs in archive_inputs {
                let query: SearchQuery = rmp_serde::from_slice(&inputs[1])?;
                assert_eq!(
                    query.time_range,
                    TimeRange::new(Some(expected_hit_begin_timestamp_millisecs), Some(150))?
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
        for nth_timestamp_millisecs in [0, -1] {
            let (_, inputs) = search(&[0])
                .build_next_hit_graph(&HitProgress::AtLimit {
                    nth_timestamp_millisecs,
                })?
                .expect("a zero-bound archive stays eligible at a nonpositive cutoff");
            let values = inputs.into_positional_inputs(identity);
            let query: SearchQuery = rmp_serde::from_slice(&values[1])?;
            assert_eq!(
                query.time_range,
                TimeRange::default(),
                "cutoff {nth_timestamp_millisecs}"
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

    #[test]
    fn negative_end_timestamps_bound_archives_at_zero() -> anyhow::Result<()> {
        let mut search = search(&[10, 0, 0]);
        search.archives[1].end_timestamp_millisecs = -5;
        let mut search = rmp_serde::from_slice::<TopNSearch>(&rmp_serde::to_vec(&search)?)?;
        assert_eq!(timestamp_upper_bounds_millisecs(&search), [10, 0, 0]);
        search.adapt_batch(&HitProgress::AtLimit {
            nth_timestamp_millisecs: 0,
        });
        assert_eq!(search.num_remaining_archives(), 3);
        Ok(())
    }

    /// # Returns
    ///
    /// A search with archives at the supplied end timestamps.
    ///
    /// # Panics
    ///
    /// Panics if an end timestamp cannot be represented as a nonnegative twelve-digit UUID suffix.
    /// Also panics if an archive index is too large for its hard timeout.
    fn search(end_timestamps_millisecs: &[i64]) -> TopNSearch {
        use crate::types::non_empty_string::ExpectedNonEmpty;

        let dataset = crate::dataset::DatasetName::default();
        let query = SearchQuery {
            datasets: crate::dataset::NonEmptyDatasetNames::try_from(vec![dataset.clone()])
                .expect("the fixture contains one dataset"),
            query_string: non_empty_string::NonEmptyString::from_static_str("*"),
            time_range: TimeRange::default(),
            ignore_case: false,
        };
        let archives = end_timestamps_millisecs
            .iter()
            .enumerate()
            .map(|(index, &end_timestamp_millisecs)| super::SelectedArchive {
                dataset: dataset.clone(),
                uuid: format!("00000000-0000-0000-0000-{end_timestamp_millisecs:012}")
                    .parse()
                    .expect("the end timestamp must form a valid UUID suffix"),
                end_timestamp_millisecs,
                timeout_policy: spider_core::task::TimeoutPolicy {
                    soft_timeout_ms: 150_000,
                    hard_timeout_ms: 300_000
                        + u64::try_from(index).expect("the archive index must fit in a u64"),
                },
            })
            .collect();
        TopNSearch::new(
            42,
            query,
            archives,
            2,
            NonZeroU32::new(3).expect("3 is positive"),
            &super::HitBatchConfig::new(
                NonZeroUsize::new(2).expect("2 is positive"),
                NonZeroUsize::new(4).expect("4 is positive"),
            )
            .expect("4 batches fit below the hit root"),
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
    /// The ordered timestamp upper bounds of the archives remaining in the search.
    fn timestamp_upper_bounds_millisecs(search: &TopNSearch) -> Vec<i64> {
        search
            .archives
            .iter()
            .map(|archive| super::timestamp_upper_bound_millisecs(archive.end_timestamp_millisecs))
            .collect()
    }
}
