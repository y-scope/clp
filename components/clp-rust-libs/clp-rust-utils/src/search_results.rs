//! Document contracts for search hits in the results cache.

use mongodb::bson::Document;
use mongodb::bson::doc;

/// Reserved document identity indicating that the search hit table has been published.
pub const HITS_READY_MARKER_ID: &str = "__clp_hits_ready";

/// # Returns
///
/// The MongoDB filter selecting stored search events.
#[must_use]
pub fn search_document_filter() -> Document {
    doc! {
        "_id": { "$type": "object" },
        "_id.log_event_idx": { "$type": ["int", "long"] },
        "_id.timestamp": { "$exists": false },
        "count": { "$exists": false },
    }
}

/// # Returns
///
/// The search result order with `timestamp` descending and `_id` ascending.
#[must_use]
pub fn search_document_sort() -> Document {
    doc! { "timestamp": -1, "_id": 1 }
}
