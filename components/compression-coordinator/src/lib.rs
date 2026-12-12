//! Compression-job submission and input partitioning for a Spider cluster.

pub mod compression_job_submitter;
pub mod coordination;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the coordinator calls it once it switches to the shared metadata tables"
    )
)]
mod dataset;
mod error;
mod input;
pub mod job_handle;
pub mod partition;

pub use error::Error;
