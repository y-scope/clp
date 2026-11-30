//! The operations on the shared metadata tables.

/// The maximum number of values in an `IN` list or rows in a multi-row insert.
const MAX_BATCH_SIZE: usize = 1000;

/// The span above which an archive's timestamp range gets a `clp_long_span_archives` row: 24 hours.
const MAX_SPAN_MILLISECS: u64 = 24 * 60 * 60 * 1000;
