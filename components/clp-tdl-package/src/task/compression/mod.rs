//! The compression tasks: the `#[task]` wrappers Spider invokes and their implementations.

use clp_rust_utils::task_io::compression::ClpSCompressionOption;
use clp_rust_utils::task_io::compression::CompressionDataset;
use clp_rust_utils::task_io::compression::CompressionTaskOutput;
use clp_rust_utils::task_io::compression::FsInputSource;
use clp_rust_utils::task_io::compression::S3InputSource;
use spider_tdl::TaskContext;
use spider_tdl::TdlError;
use spider_tdl::task;

use crate::task::utils::into_tdl_error;

mod commit;
mod compress;

#[task(name = "compression::clp_s_s3_compress")]
pub(crate) fn s3_compress_task(
    ctx: TaskContext,
    clp_s_option: ClpSCompressionOption,
    dataset: CompressionDataset,
    input_source: S3InputSource,
) -> Result<CompressionTaskOutput, TdlError> {
    compress::compress(
        &ctx,
        crate::common::spider_task_executor_config(),
        &clp_s_option,
        dataset,
        input_source,
    )
    .inspect_err(|e| {
        tracing::error!(
            job_id = % ctx.job_id(),
            task_id = % ctx.task_id(),
            task_instance_id = ctx.task_instance_id(),
            error = ? e,
            "CLP compression task failed."
        );
    })
    .map_err(into_tdl_error)
}

#[task(name = "compression::clp_s_fs_compress")]
pub(crate) fn fs_compress_task(
    ctx: TaskContext,
    clp_s_option: ClpSCompressionOption,
    dataset: CompressionDataset,
    input_source: FsInputSource,
) -> Result<CompressionTaskOutput, TdlError> {
    compress::compress(
        &ctx,
        crate::common::spider_task_executor_config(),
        &clp_s_option,
        dataset,
        input_source,
    )
    .inspect_err(|e| {
        tracing::error!(
            job_id = % ctx.job_id(),
            task_id = % ctx.task_id(),
            task_instance_id = ctx.task_instance_id(),
            error = ? e,
            "CLP compression task failed."
        );
    })
    .map_err(into_tdl_error)
}

#[task(name = "compression::commit")]
pub(crate) fn commit_task(ctx: TaskContext) -> Result<(), TdlError> {
    let outputs = ctx
        .get_task_graph_outputs()?
        .ok_or_else(|| TdlError::ExecutionError("commit must run as a commit task".to_owned()))?;
    let outputs: Vec<CompressionTaskOutput> = outputs
        .iter()
        .map(|output| rmp_serde::from_slice(output))
        .collect::<Result<_, _>>()
        .map_err(|e| TdlError::DeserializationError(e.to_string()))?;
    let output = commit::combine_outputs(outputs).map_err(into_tdl_error)?;
    crate::common::runtime()
        .block_on(
            commit::commit_to_archive_tables_and_succeed_compression_job(
                ctx.job_id(),
                output.dataset_id,
                &output.archives,
            ),
        )
        .inspect_err(|e| {
            tracing::error!(spider_job_id = % ctx.job_id(), error = ? e, "CLP commit task failed.");
        })
        .map_err(into_tdl_error)
}
