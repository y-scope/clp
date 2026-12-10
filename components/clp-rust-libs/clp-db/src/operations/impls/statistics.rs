//! The implementation of [`MetadataStatistics`].

use std::string::FromUtf8Error;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;
use sqlx::MySql;
use sqlx::QueryBuilder;

use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::error::Error;
use crate::operations::MAX_BATCH_SIZE;
use crate::operations::MAX_SPAN_MILLISECS;
use crate::operations::MetadataStatistics;
use crate::types::ArchiveTimestampRange;
use crate::types::ColumnType;
use crate::types::InvalidArchiveTimestampRangeError;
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
            "SELECT MIN(`begin_timestamp_millisecs`) AS `mn`, MAX(`begin_timestamp_millisecs`) AS \
             `mx` FROM `{}` WHERE `dataset_id` = ?",
            tables.archives()
        );
        let max_recent_end = format!(
            "SELECT MAX(`end_timestamp_millisecs`) FROM `{archives}` WHERE `dataset_id` = ? AND \
             `begin_timestamp_millisecs` >= GREATEST(`b`.`mx`, {max_begin_floor}) - \
             {max_span_millisecs}",
            archives = tables.archives(),
            max_begin_floor = i64::MIN.saturating_add_unsigned(MAX_SPAN_MILLISECS),
            max_span_millisecs = MAX_SPAN_MILLISECS
        );
        let max_long_span_end = format!(
            "SELECT MAX(`end_timestamp_millisecs`) FROM `{}` WHERE `dataset_id` = ?",
            tables.long_span_archives()
        );
        let timestamp_bounds_query = format!(
            "SELECT `b`.`mn` AS `min_begin`, ({max_recent_end}) AS `max_recent_end`, \
             ({max_long_span_end}) AS `max_long_span_end` FROM ({begin_bounds}) AS `b`"
        );
        let mut rows = Vec::with_capacity(live_ids.len());
        for dataset_id in live_ids {
            let row = sqlx::query_as::<_, TimestampBoundsRow>(&timestamp_bounds_query)
                .bind(dataset_id)
                .bind(dataset_id)
                .bind(dataset_id)
                .fetch_one(&mut *connection)
                .await?;
            rows.push((dataset_id, row));
        }
        merge_timestamp_bounds(rows)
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
        let row = sqlx::query_as::<_, SpaceSavingsRow>(&query)
            .fetch_one(connection)
            .await?;
        Ok(row.into())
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
struct TimestampBoundsRow {
    min_begin: Option<i64>,
    max_recent_end: Option<i64>,
    max_long_span_end: Option<i64>,
}

/// The uncompressed and compressed sizes summed over a set of `clp_archives` rows.
#[derive(sqlx::FromRow)]
struct SpaceSavingsRow {
    num_uncompressed_bytes: u64,
    num_compressed_bytes: u64,
}

impl From<SpaceSavingsRow> for SpaceSavings {
    fn from(row: SpaceSavingsRow) -> Self {
        Self {
            num_uncompressed_bytes: row.num_uncompressed_bytes,
            num_compressed_bytes: row.num_compressed_bytes,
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

/// An error returned when a dataset's stored archives have a smallest begin timestamp but no
/// largest end timestamp.
#[derive(Debug, thiserror::Error)]
#[error("dataset {dataset_id} has a smallest begin timestamp but no largest end timestamp")]
struct MissingMaxEndTimestampError {
    dataset_id: DatasetId,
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
/// The range from the smallest begin timestamp to the largest end timestamp over the datasets with
/// archives, or `None` if none has any, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::CorruptedDbState`] if a dataset's row has a smallest begin timestamp but no largest
///   end timestamp.
///
/// ## Forwarded from calls
///
/// * [`ArchiveTimestampRange::new`]'s errors, as [`Error::CorruptedDbState`].
fn merge_timestamp_bounds(
    rows: impl IntoIterator<Item = (DatasetId, TimestampBoundsRow)>,
) -> Result<Option<ArchiveTimestampRange>, Error> {
    let mut min_begin_timestamp_millisecs: Option<i64> = None;
    let mut max_end_timestamp_millisecs: Option<i64> = None;
    for (dataset_id, row) in rows {
        let TimestampBoundsRow {
            min_begin: Some(dataset_min_begin_timestamp_millisecs),
            max_recent_end,
            max_long_span_end,
        } = row
        else {
            continue;
        };
        let Some(dataset_max_end_timestamp_millisecs) = max_recent_end.max(max_long_span_end)
        else {
            return Err(Error::CorruptedDbState(Box::new(
                MissingMaxEndTimestampError { dataset_id },
            )));
        };
        min_begin_timestamp_millisecs = Some(min_begin_timestamp_millisecs.map_or(
            dataset_min_begin_timestamp_millisecs,
            |begin_timestamp_millisecs| {
                begin_timestamp_millisecs.min(dataset_min_begin_timestamp_millisecs)
            },
        ));
        max_end_timestamp_millisecs =
            max_end_timestamp_millisecs.max(Some(dataset_max_end_timestamp_millisecs));
    }

    let (Some(begin_timestamp_millisecs), Some(end_timestamp_millisecs)) =
        (min_begin_timestamp_millisecs, max_end_timestamp_millisecs)
    else {
        return Ok(None);
    };
    ArchiveTimestampRange::new(begin_timestamp_millisecs, end_timestamp_millisecs)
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
    use clp_rust_utils::dataset::DatasetId;

    use super::InvalidTimestampBoundsError;
    use super::MissingMaxEndTimestampError;
    use super::NonUtf8ColumnNameError;
    use super::SpaceSavingsRow;
    use super::TimestampBoundsRow;
    use super::column_name;
    use super::merge_timestamp_bounds;
    use crate::error::Error;
    use crate::types::ArchiveTimestampRange;
    use crate::types::SpaceSavings;

    const NO_ARCHIVES: TimestampBoundsRow = TimestampBoundsRow {
        min_begin: None,
        max_recent_end: None,
        max_long_span_end: None,
    };

    #[test]
    fn merge_timestamp_bounds_spans_the_datasets_with_archives() -> anyhow::Result<()> {
        let cases = [
            ("no rows", vec![], None),
            (
                "only datasets without archives",
                vec![
                    (DatasetId::new(1), NO_ARCHIVES),
                    (DatasetId::new(2), NO_ARCHIVES),
                ],
                None,
            ),
            (
                "the smallest begin and the largest long-span end from different datasets",
                vec![
                    (
                        DatasetId::new(1),
                        TimestampBoundsRow {
                            min_begin: Some(5),
                            max_recent_end: Some(10),
                            ..NO_ARCHIVES
                        },
                    ),
                    (
                        DatasetId::new(2),
                        TimestampBoundsRow {
                            min_begin: Some(1),
                            max_recent_end: Some(3),
                            max_long_span_end: Some(20),
                        },
                    ),
                ],
                Some(ArchiveTimestampRange::new(1, 20)?),
            ),
            (
                "the smallest begin and the largest end from the first dataset",
                vec![
                    (
                        DatasetId::new(1),
                        TimestampBoundsRow {
                            min_begin: Some(1),
                            max_recent_end: Some(30),
                            ..NO_ARCHIVES
                        },
                    ),
                    (
                        DatasetId::new(2),
                        TimestampBoundsRow {
                            min_begin: Some(5),
                            max_recent_end: Some(10),
                            ..NO_ARCHIVES
                        },
                    ),
                ],
                Some(ArchiveTimestampRange::new(1, 30)?),
            ),
            (
                "a dataset without archives next to one with archives",
                vec![
                    (DatasetId::new(1), NO_ARCHIVES),
                    (
                        DatasetId::new(2),
                        TimestampBoundsRow {
                            min_begin: Some(9),
                            max_recent_end: Some(12),
                            ..NO_ARCHIVES
                        },
                    ),
                ],
                Some(ArchiveTimestampRange::new(9, 12)?),
            ),
        ];
        for (description, rows, expected) in cases {
            assert_eq!(merge_timestamp_bounds(rows)?, expected, "{description}");
        }
        Ok(())
    }

    #[test]
    fn merge_timestamp_bounds_rejects_a_begin_after_the_end_as_corrupted_db_state() {
        let result = merge_timestamp_bounds([(
            DatasetId::new(1),
            TimestampBoundsRow {
                min_begin: Some(10),
                max_recent_end: Some(5),
                ..NO_ARCHIVES
            },
        )]);
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source.downcast_ref::<InvalidTimestampBoundsError>().is_some()
            ),
            "unexpected result: {result:?}"
        );
    }

    #[test]
    fn merge_timestamp_bounds_rejects_a_begin_without_an_end_as_corrupted_db_state() {
        let dataset_id = DatasetId::new(3);
        let result = merge_timestamp_bounds([
            (
                DatasetId::new(1),
                TimestampBoundsRow {
                    min_begin: Some(1),
                    max_recent_end: Some(2),
                    ..NO_ARCHIVES
                },
            ),
            (
                dataset_id,
                TimestampBoundsRow {
                    min_begin: Some(7),
                    ..NO_ARCHIVES
                },
            ),
        ]);
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source
                        .downcast_ref::<MissingMaxEndTimestampError>()
                        .is_some_and(|error| error.dataset_id == dataset_id)
            ),
            "unexpected result: {result:?}"
        );
    }

    #[test]
    fn space_savings_from_row_keeps_both_sizes() {
        let space_savings = SpaceSavings::from(SpaceSavingsRow {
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
        let result = column_name(vec![b'a', 0xff, b'b']);
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source.downcast_ref::<NonUtf8ColumnNameError>().is_some()
            ),
            "unexpected result: {result:?}"
        );
    }
}
