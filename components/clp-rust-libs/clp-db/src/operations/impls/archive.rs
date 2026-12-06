//! The implementation of [`ArchiveManagement`].

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use sqlx::MySql;
use sqlx::QueryBuilder;

use crate::SelectList;
use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::operations::ArchiveManagement;
use crate::operations::MAX_BATCH_SIZE;
use crate::types::NewArchive;

#[async_trait]
impl ArchiveManagement for ClpDbTransaction<'_> {
    async fn insert_archives(
        &mut self,
        dataset_id: DatasetId,
        compression_job_id: CompressionJobId,
        archives: &[NewArchive],
    ) -> Result<(), Error> {
        use chrono::NaiveDateTime;
        use clp_rust_utils::archive::ArchiveUuid;

        if archives.is_empty() {
            return Ok(());
        }
        let ClpDbHandleParts { tables, connection } = self.parts();
        let creation_timestamp_millisecs =
            sqlx::query_scalar::<_, NaiveDateTime>("SELECT UTC_TIMESTAMP(3)")
                .fetch_one(&mut *connection)
                .await?
                .and_utc()
                .timestamp_millis();

        for batch in archives.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "INSERT INTO `{}` (`dataset_id`, `uuid`, `begin_timestamp_millisecs`, \
                 `end_timestamp_millisecs`, `num_uncompressed_bytes`, `num_compressed_bytes`, \
                 `creation_timestamp_millisecs`, `compression_job_id`) ",
                tables.archives()
            ));
            query_builder.push_values(batch, |mut separated_values, archive| {
                separated_values
                    .push_bind(dataset_id)
                    .push_bind(archive.uuid)
                    .push_bind(archive.timestamp_range.begin_timestamp_millisecs())
                    .push_bind(archive.timestamp_range.end_timestamp_millisecs())
                    .push_bind(archive.num_uncompressed_bytes)
                    .push_bind(archive.num_compressed_bytes)
                    .push_bind(creation_timestamp_millisecs)
                    .push_bind(compression_job_id);
            });
            query_builder.build().execute(&mut *connection).await?;
        }

        let long_span_uuids: Vec<ArchiveUuid> = archives
            .iter()
            .filter(|archive| is_long_span(archive.timestamp_range.span_millisecs()))
            .map(|archive| archive.uuid)
            .collect();
        for batch in long_span_uuids.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "INSERT INTO `{}` (`dataset_id`, `begin_timestamp_millisecs`, \
                 `end_timestamp_millisecs`, `archive_id`, `uuid`, `num_uncompressed_bytes`) \
                 SELECT `dataset_id`, `begin_timestamp_millisecs`, `end_timestamp_millisecs`, \
                 `id`, `uuid`, `num_uncompressed_bytes` FROM `{}` WHERE `dataset_id` = ",
                tables.long_span_archives(),
                tables.archives()
            ));
            query_builder.push_bind(dataset_id);
            query_builder.push(" AND `compression_job_id` = ");
            query_builder.push_bind(compression_job_id);
            query_builder.push(" AND `uuid` IN (");
            let mut separated_uuids = query_builder.separated(", ");
            for uuid in batch {
                separated_uuids.push_bind(*uuid);
            }
            query_builder.push(")");
            query_builder.build().execute(&mut *connection).await?;
        }
        Ok(())
    }

    async fn delete_archives(&mut self, ids: &[ArchiveId]) -> Result<Vec<ArchiveId>, Error> {
        use std::collections::HashSet;

        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut found_ids = HashSet::new();
        for batch in ids.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT {} FROM `{}` WHERE `id` IN (",
                RowToDelete::SELECT_LIST,
                tables.archives()
            ));
            let mut separated_ids = query_builder.separated(", ");
            for id in batch {
                separated_ids.push_bind(*id);
            }
            query_builder.push(") FOR UPDATE");
            let rows = query_builder
                .build_query_as::<RowToDelete>()
                .fetch_all(&mut *connection)
                .await?;

            let long_span_rows: Vec<&RowToDelete> = rows
                .iter()
                .filter(|row| {
                    is_long_span(
                        row.end_timestamp_millisecs
                            .abs_diff(row.begin_timestamp_millisecs),
                    )
                })
                .collect();
            if !long_span_rows.is_empty() {
                let mut query_builder = QueryBuilder::<MySql>::new(format!(
                    "DELETE FROM `{}` WHERE (`dataset_id`, `end_timestamp_millisecs`, \
                     `archive_id`) IN",
                    tables.long_span_archives()
                ));
                query_builder.push_tuples(long_span_rows, |mut separated_values, row| {
                    separated_values
                        .push_bind(row.dataset_id)
                        .push_bind(row.end_timestamp_millisecs)
                        .push_bind(row.id);
                });
                query_builder.build().execute(&mut *connection).await?;
            }

            if !rows.is_empty() {
                let mut query_builder = QueryBuilder::<MySql>::new(format!(
                    "DELETE FROM `{}` WHERE (`dataset_id`, `begin_timestamp_millisecs`, `id`) IN",
                    tables.archives()
                ));
                query_builder.push_tuples(&rows, |mut separated_values, row| {
                    separated_values
                        .push_bind(row.dataset_id)
                        .push_bind(row.begin_timestamp_millisecs)
                        .push_bind(row.id);
                });
                query_builder.build().execute(&mut *connection).await?;
            }
            found_ids.extend(rows.into_iter().map(|row| row.id));
        }
        Ok(ids
            .iter()
            .copied()
            .filter(|id| !found_ids.contains(id))
            .collect())
    }
}

/// The columns of a `clp_archives` row to delete that locate it and its `clp_long_span_archives`
/// row by primary key.
#[derive(sqlx::FromRow, SelectList)]
struct RowToDelete {
    id: ArchiveId,
    dataset_id: DatasetId,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

/// # Returns
///
/// Whether an archive whose timestamp range spans `span_millisecs` has a `clp_long_span_archives`
/// row.
const fn is_long_span(span_millisecs: u64) -> bool {
    use crate::operations::MAX_SPAN_MILLISECS;

    span_millisecs > MAX_SPAN_MILLISECS
}

#[cfg(test)]
mod tests {
    use super::is_long_span;
    use crate::operations::MAX_SPAN_MILLISECS;

    #[test]
    fn is_long_span_is_true_only_for_a_span_over_the_max_span() {
        for span_millisecs in [0, MAX_SPAN_MILLISECS] {
            assert!(
                !is_long_span(span_millisecs),
                "{span_millisecs} ms shouldn't be long-span"
            );
        }
        for span_millisecs in [MAX_SPAN_MILLISECS + 1, u64::MAX] {
            assert!(
                is_long_span(span_millisecs),
                "{span_millisecs} ms should be long-span"
            );
        }
    }
}
