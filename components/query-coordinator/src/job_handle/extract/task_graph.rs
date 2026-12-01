//! Construction of the ordered JSON extraction task graph.

use clp_rust_utils::task_io::extraction::ExtractTaskInput;
use spider_core::task::DataTypeDescriptor;
use spider_core::task::ExecutionPolicy;
use spider_core::task::TaskDescriptor;
use spider_core::task::TaskGraph;
use spider_core::task::TdlContext;
use spider_core::task::ValueTypeDescriptor;
use spider_core::types::io::TaskGraphInputBuilder;

use crate::Error;
use crate::job_handle::JobPlan;

/// Builds the task graph and inputs for extracting one archive.
///
/// # Returns
///
/// The extraction [`JobPlan`] on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * Forwards [`TaskGraph::insert_task`]'s return values on failure.
/// * Forwards [`TaskGraphInputBuilder::append_task_input`]'s return values on failure.
pub(super) fn build_extract_task_graph(
    policy: ExecutionPolicy,
    input: &ExtractTaskInput,
) -> Result<JobPlan, Error> {
    let mut graph = TaskGraph::default();
    graph.insert_task(TaskDescriptor {
        tdl_context: TdlContext {
            package: "clp".to_owned(),
            task_func: "query::clp_s_extract_json".to_owned(),
        },
        execution_policy: Some(policy),
        inputs: vec![DataTypeDescriptor::Value(
            ValueTypeDescriptor::struct_from_name(stringify!(ExtractTaskInput))
                .expect("the extraction input type name cannot be empty"),
        )],
        outputs: vec![],
        input_sources: None,
    })?;

    let mut inputs = TaskGraphInputBuilder::new();
    inputs.append_task_input(input)?;
    Ok(JobPlan {
        graph,
        input: inputs.build(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn extraction_graph_contains_one_task_with_a_positional_input_and_no_outputs() {
        use std::convert::identity;
        use std::num::NonZeroU64;

        use clp_rust_utils::dataset::DatasetName;
        use clp_rust_utils::job_config::QueryJobId;
        use clp_rust_utils::task_io::extraction::ExtractTaskInput;
        use clp_rust_utils::types::ArchiveUuid;
        use spider_core::task::DataTypeDescriptor;
        use spider_core::task::ExecutionPolicy;
        use spider_core::task::TaskInputOutputIndex;
        use spider_core::task::TimeoutPolicy;
        use spider_core::task::ValueTypeDescriptor;

        use super::build_extract_task_graph;
        use crate::job_handle::JobPlan;

        let input = ExtractTaskInput {
            job_id: 42,
            dataset: "app_logs"
                .parse()
                .expect("the fixture dataset name is valid"),
            archive_uuid: "018e90e5-8b2a-4a61-a2fc-cac799936caf"
                .parse()
                .expect("the fixture archive UUID is valid"),
            target_chunk_size: NonZeroU64::new(134_217_728),
        };
        let policy = ExecutionPolicy {
            max_num_retry: 4,
            timeout_policy: TimeoutPolicy {
                soft_timeout_ms: 50_000,
                hard_timeout_ms: 200_000,
            },
            ..ExecutionPolicy::default()
        };
        let JobPlan {
            graph,
            input: graph_input,
        } = build_extract_task_graph(policy.clone(), &input)
            .expect("the extraction fixture should produce a valid graph");

        assert_eq!(graph.get_num_tasks(), 1);
        assert_eq!(graph.get_commit_task_descriptor(), None);
        assert_eq!(graph.get_cleanup_task_descriptor(), None);
        let task = graph.get_task(0).expect("the extraction task should exist");
        assert_eq!(task.get_tdl_context().package, "clp");
        assert_eq!(
            task.get_tdl_context().task_func,
            "query::clp_s_extract_json"
        );
        assert_eq!(task.get_execution_policy(), &policy);
        assert_eq!(task.get_input_dep_indices().len(), 1);
        let first_port = TaskInputOutputIndex {
            task_idx: 0,
            position: 0,
        };
        assert_eq!(graph.get_task_output(first_port), None);
        let descriptor = graph
            .get_task_input(first_port)
            .expect("the task input descriptor should exist")
            .get_type_descriptor();
        assert_eq!(
            descriptor,
            &DataTypeDescriptor::Value(
                ValueTypeDescriptor::struct_from_name("ExtractTaskInput")
                    .expect("the input type name is valid")
            )
        );

        let payloads = graph_input.into_positional_inputs(identity);
        let [payload] = payloads.as_slice() else {
            panic!("expected one positional task input, got {}", payloads.len());
        };
        assert_eq!(
            rmp_serde::from_slice::<(QueryJobId, DatasetName, ArchiveUuid, Option<NonZeroU64>)>(
                payload
            )
            .expect("the positional extraction input should decode"),
            (
                input.job_id,
                input.dataset,
                input.archive_uuid,
                input.target_chunk_size,
            )
        );
    }
}
