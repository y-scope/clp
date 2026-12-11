//! Planning of search queries.

mod archive_selector;
mod plan;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the query planner selects archives from the per-dataset tables until it \
                  switches to the shared metadata tables"
    )
)]
mod shared_table_archive_selector;
mod task_graph;

pub use self::plan::plan;
