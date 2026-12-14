//! The implementation of [`MetadataStatistics`].

use std::string::FromUtf8Error;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveTimestampRange;
use clp_rust_utils::archive::InvalidArchiveTimestampRangeError;
use clp_rust_utils::dataset::DatasetId;
use sqlx::MySql;
use sqlx::QueryBuilder;

use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::error::Error;
use crate::operations::MAX_BATCH_SIZE;
use crate::operations::MAX_SPAN_MILLISECS;
use crate::operations::MetadataStatistics;
use crate::types::ColumnType;
use crate::types::SpaceSavings;

#[async_trait]
impl<HandleType: ClpDbHandle> MetadataStatistics for HandleType {
    async fn get_timestamp_bounds(
        &mut self,
        dataset_ids: &[DatasetId],
    ) -> Result<Option<ArchiveTimestampRange>, Error> {
        if dataset_ids.is_empty() {
            return Ok(None);
        }
        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut sorted_ids = dataset_ids.to_vec();
        sorted_ids.sort_unstable();
        sorted_ids.dedup();

        let mut live_ids = Vec::with_capacity(sorted_ids.len());
        for batch in sorted_ids.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT `id` FROM `{}` WHERE `is_deleted` = FALSE AND `id` IN (",
                tables.datasets()
            ));
            let mut separated_ids = query_builder.separated(", ");
            for id in batch {
                separated_ids.push_bind(*id);
            }
            query_builder.push(")");
            live_ids.extend(
                query_builder
                    .build_query_scalar::<DatasetId>()
                    .fetch_all(&mut *connection)
                    .await?,
            );
        }

        let begin_bounds = format!(
            "SELECT MIN(`begin_timestamp_millisecs`) AS `min_begin`, \
             MAX(`begin_timestamp_millisecs`) AS `max_begin` FROM `{}` WHERE `dataset_id` = ?",
            tables.archives()
        );
        let max_recent_end = format!(
            "SELECT MAX(`end_timestamp_millisecs`) FROM `{archives}` WHERE `dataset_id` = ? AND \
             `begin_timestamp_millisecs` >= GREATEST(`begin_bounds`.`max_begin`, \
             {max_begin_floor}) - {max_span_millisecs}",
            archives = tables.archives(),
            max_begin_floor = i64::MIN.saturating_add_unsigned(MAX_SPAN_MILLISECS),
            max_span_millisecs = MAX_SPAN_MILLISECS
        );
        let max_long_span_end = format!(
            "SELECT MAX(`end_timestamp_millisecs`) FROM `{}` WHERE `dataset_id` = ?",
            tables.long_span_archives()
        );
        let timestamp_bounds_query = format!(
            "SELECT `begin_bounds`.`min_begin`, ({max_recent_end}) AS `max_recent_end`, \
             ({max_long_span_end}) AS `max_long_span_end` FROM ({begin_bounds}) AS `begin_bounds` \
             WHERE `begin_bounds`.`min_begin` IS NOT NULL"
        );
        let mut dataset_timestamp_bounds = Vec::with_capacity(live_ids.len());
        for dataset_id in live_ids {
            let timestamp_bounds =
                sqlx::query_as::<_, DatasetTimestampBounds>(&timestamp_bounds_query)
                    .bind(dataset_id)
                    .bind(dataset_id)
                    .bind(dataset_id)
                    .fetch_optional(&mut *connection)
                    .await?;
            if let Some(timestamp_bounds) = timestamp_bounds {
                dataset_timestamp_bounds.push(timestamp_bounds);
            }
        }
        merge_timestamp_bounds(&dataset_timestamp_bounds)
    }

    async fn get_space_savings(&mut self) -> Result<SpaceSavings, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "SELECT CAST(COALESCE(SUM(`num_uncompressed_bytes`), 0) AS UNSIGNED) AS \
             `num_uncompressed_bytes`, CAST(COALESCE(SUM(`num_compressed_bytes`), 0) AS UNSIGNED) \
             AS `num_compressed_bytes` FROM `{}` WHERE `dataset_id` IN (SELECT `id` FROM `{}` \
             WHERE `is_deleted` = FALSE)",
            tables.archives(),
            tables.datasets()
        );
        let sums = sqlx::query_as::<_, ArchiveSizeSums>(&query)
            .fetch_one(connection)
            .await?;
        Ok(sums.into())
    }

    async fn get_column_names_by_types(
        &mut self,
        dataset_id: DatasetId,
        types: &[ColumnType],
    ) -> Result<Vec<String>, Error> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut query_builder = QueryBuilder::<MySql>::new(format!(
            "SELECT DISTINCT `name` FROM `{}` WHERE `dataset_id` = ",
            tables.column_metadata()
        ));
        query_builder.push_bind(dataset_id);
        query_builder.push(format!(
            " AND `dataset_id` IN (SELECT `id` FROM `{}` WHERE `is_deleted` = FALSE) AND `type` \
             IN (",
            tables.datasets()
        ));
        let mut separated_types = query_builder.separated(", ");
        for column_type in types {
            separated_types.push_bind(column_type);
        }
        query_builder.push(") ORDER BY `name`");
        query_builder
            .build_query_scalar::<Vec<u8>>()
            .fetch_all(connection)
            .await?
            .into_iter()
            .map(column_name)
            .collect()
    }
}

/// The smallest begin timestamp over a dataset's `clp_archives` rows, and the largest end
/// timestamps over its recently beginning `clp_archives` rows and over its `clp_long_span_archives`
/// rows, in Unix epoch milliseconds.
#[derive(sqlx::FromRow)]
struct DatasetTimestampBounds {
    min_begin: i64,
    max_recent_end: i64,
    max_long_span_end: Option<i64>,
}

/// The uncompressed and compressed sizes summed over a set of `clp_archives` rows.
#[derive(sqlx::FromRow)]
struct ArchiveSizeSums {
    num_uncompressed_bytes: u64,
    num_compressed_bytes: u64,
}

impl From<ArchiveSizeSums> for SpaceSavings {
    fn from(sums: ArchiveSizeSums) -> Self {
        Self {
            num_uncompressed_bytes: sums.num_uncompressed_bytes,
            num_compressed_bytes: sums.num_compressed_bytes,
        }
    }
}

/// An error returned when the smallest begin timestamp over the stored archives of a set of
/// datasets exceeds their largest end timestamp.
#[derive(Debug, thiserror::Error)]
#[error("the archives' smallest begin timestamp exceeds their largest end timestamp: {source}")]
struct InvalidTimestampBoundsError {
    source: InvalidArchiveTimestampRangeError,
}

/// An error returned when a stored column name isn't valid UTF-8.
#[derive(Debug, thiserror::Error)]
#[error("a stored column name isn't valid UTF-8: {source}")]
struct NonUtf8ColumnNameError {
    source: FromUtf8Error,
}

/// Merges the timestamp bounds of the given datasets into one range.
///
/// # Returns
///
/// The range from the smallest begin timestamp to the largest end timestamp over the datasets, or
/// `None` if there are none, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ArchiveTimestampRange::new`]'s errors, as [`Error::CorruptedDbState`].
fn merge_timestamp_bounds(
    dataset_timestamp_bounds: &[DatasetTimestampBounds],
) -> Result<Option<ArchiveTimestampRange>, Error> {
    if dataset_timestamp_bounds.is_empty() {
        return Ok(None);
    }
    let mut min_begin_timestamp_millisecs = i64::MAX;
    let mut max_end_timestamp_millisecs = i64::MIN;
    for timestamp_bounds in dataset_timestamp_bounds {
        min_begin_timestamp_millisecs =
            min_begin_timestamp_millisecs.min(timestamp_bounds.min_begin);
        max_end_timestamp_millisecs = max_end_timestamp_millisecs
            .max(timestamp_bounds.max_recent_end)
            .max(timestamp_bounds.max_long_span_end.unwrap_or(i64::MIN));
    }
    ArchiveTimestampRange::new(min_begin_timestamp_millisecs, max_end_timestamp_millisecs)
        .map(Some)
        .map_err(|source| Error::CorruptedDbState(Box::new(InvalidTimestampBoundsError { source })))
}

/// Validates a stored column name.
///
/// # Returns
///
/// The column name on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`String::from_utf8`]'s errors, as [`Error::CorruptedDbState`].
fn column_name(stored: Vec<u8>) -> Result<String, Error> {
    String::from_utf8(stored)
        .map_err(|source| Error::CorruptedDbState(Box::new(NonUtf8ColumnNameError { source })))
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::archive::ArchiveTimestampRange;

    use super::ArchiveSizeSums;
    use super::DatasetTimestampBounds;
    use super::InvalidTimestampBoundsError;
    use super::NonUtf8ColumnNameError;
    use super::column_name;
    use super::merge_timestamp_bounds;
    use crate::error::Error;
    use crate::types::SpaceSavings;

    #[test]
    fn merge_timestamp_bounds_spans_the_datasets_with_archives() -> anyhow::Result<()> {
        let cases = [
            ("no datasets", vec![], None),
            (
                "the smallest begin and the largest long-span end from different datasets",
                vec![
                    DatasetTimestampBounds {
                        min_begin: 5,
                        max_recent_end: 10,
                        max_long_span_end: None,
                    },
                    DatasetTimestampBounds {
                        min_begin: 1,
                        max_recent_end: 3,
                        max_long_span_end: Some(20),
                    },
                ],
                Some(ArchiveTimestampRange::new(1, 20)?),
            ),
            (
                "the smallest begin and the largest end from the first dataset",
                vec![
                    DatasetTimestampBounds {
                        min_begin: 1,
                        max_recent_end: 30,
                        max_long_span_end: None,
                    },
                    DatasetTimestampBounds {
                        min_begin: 5,
                        max_recent_end: 10,
                        max_long_span_end: None,
                    },
                ],
                Some(ArchiveTimestampRange::new(1, 30)?),
            ),
        ];
        for (description, dataset_timestamp_bounds, expected) in cases {
            assert_eq!(
                merge_timestamp_bounds(&dataset_timestamp_bounds)?,
                expected,
                "{description}"
            );
        }
        Ok(())
    }

    #[test]
    fn merge_timestamp_bounds_rejects_a_begin_after_the_end_as_corrupted_db_state() {
        let expected_source =
            ArchiveTimestampRange::new(10, 5).expect_err("the timestamp range should be invalid");
        let result = merge_timestamp_bounds(&[DatasetTimestampBounds {
            min_begin: 10,
            max_recent_end: 5,
            max_long_span_end: None,
        }]);
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source
                        .downcast_ref::<InvalidTimestampBoundsError>()
                        .is_some_and(|error| error.source == expected_source)
            ),
            "unexpected result: {result:?}"
        );
    }

    #[test]
    fn space_savings_from_archive_size_sums_keeps_both_sizes() {
        let space_savings = SpaceSavings::from(ArchiveSizeSums {
            num_uncompressed_bytes: 10,
            num_compressed_bytes: 3,
        });
        assert_eq!(space_savings.num_uncompressed_bytes, 10);
        assert_eq!(space_savings.num_compressed_bytes, 3);
    }

    #[test]
    fn column_name_keeps_a_valid_utf8_name() -> anyhow::Result<()> {
        let name = "a.b\u{e9}\u{4e2d}";
        assert_eq!(column_name(name.as_bytes().to_vec())?, name);
        Ok(())
    }

    #[test]
    fn column_name_rejects_an_invalid_utf8_name_as_corrupted_db_state() {
        let expected_source = String::from_utf8(vec![b'a', 0xff, b'b'])
            .expect_err("the name should be invalid UTF-8");
        let result = column_name(vec![b'a', 0xff, b'b']);
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source
                        .downcast_ref::<NonUtf8ColumnNameError>()
                        .is_some_and(|error| error.source == expected_source)
            ),
            "unexpected result: {result:?}"
        );
    }
}
