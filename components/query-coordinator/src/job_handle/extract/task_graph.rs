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
