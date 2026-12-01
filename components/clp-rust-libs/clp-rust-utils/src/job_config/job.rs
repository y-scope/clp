//! Tagged configuration for jobs in the query jobs table.

use serde::Deserialize;
use serde::Serialize;

use super::ExtractJobConfig;
use super::QueryJobConfig;

/// Configuration for a search or extraction job, encoded as a named `MessagePack` map.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    content = "config",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum JobConfig {
    Query(QueryJobConfig),
    Extract(ExtractJobConfig),
}

#[cfg(test)]
mod tests {
    use super::JobConfig;

    #[test]
    fn query_job_config_decodes_python_messagepack() {
        use std::num::NonZeroU32;

        use non_empty_string::NonEmptyString;

        use crate::dataset::NonEmptyDatasetNames;
        use crate::job_config::QueryJobConfig;
        use crate::job_config::QueryOutput;
        use crate::job_config::ResultsCacheOutput;
        use crate::job_config::SearchQuery;
        use crate::job_config::TimeRange;
        use crate::types::non_empty_string::ExpectedNonEmpty;

        // Generated with Python's msgpack.packb.
        const PYTHON_PAYLOAD: &[u8] =
            b"\x82\xa4type\xa5query\xa6config\x82\xa5query\x84\xa8datasets\x91\xa8app_logs\
              \xacquery_string\xaclevel: error\xaatime_range\x82\xb9begin_timestamp_millisecs\x64\
              \xb7end_timestamp_millisecs\xcc\xc8\xabignore_case\xc3\xa6output\x83\xa4type\
              \xadresults_cache\xafmax_num_results\x2a\xabaggregation\xc0";
        let config = JobConfig::Query(QueryJobConfig {
            query: SearchQuery {
                datasets: NonEmptyDatasetNames::try_from(vec![
                    "app_logs"
                        .parse()
                        .expect("the fixture dataset name is valid"),
                ])
                .expect("the fixture searches one dataset"),
                query_string: NonEmptyString::from_static_str("level: error"),
                time_range: TimeRange::new(Some(100), Some(200))
                    .expect("the fixture time range is valid"),
                ignore_case: true,
            },
            output: QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results: NonZeroU32::new(42),
                aggregation: None,
            }),
        });

        assert_eq!(
            rmp_serde::from_slice::<JobConfig>(PYTHON_PAYLOAD)
                .expect("the Python query fixture should decode"),
            config
        );
    }

    #[test]
    fn extraction_job_config_matches_python_messagepack_with_string_uuid() {
        use std::num::NonZeroU64;

        use crate::job_config::ExtractJobConfig;

        // Generated with Python's msgpack.packb.
        const PYTHON_PAYLOAD: &[u8] =
            b"\x82\xa4type\xa7extract\xa6config\x83\xa7dataset\xa8app_logs\xaaarchive_id\
              \xd9\x24018e90e5-8b2a-4a61-a2fc-cac799936caf\
              \xb1target_chunk_size\xce\x08\x00\x00\x00";
        let config = JobConfig::Extract(ExtractJobConfig {
            dataset: "app_logs"
                .parse()
                .expect("the fixture dataset name is valid"),
            archive_uuid: "018e90e5-8b2a-4a61-a2fc-cac799936caf"
                .parse()
                .expect("the fixture archive UUID is valid"),
            target_chunk_size: NonZeroU64::new(134_217_728),
        });

        assert_eq!(
            rmp_serde::from_slice::<JobConfig>(PYTHON_PAYLOAD)
                .expect("the Python extraction fixture should decode"),
            config
        );
        assert_eq!(
            rmp_serde::to_vec_named(&config).expect("the extraction fixture should encode"),
            PYTHON_PAYLOAD
        );
    }
}
