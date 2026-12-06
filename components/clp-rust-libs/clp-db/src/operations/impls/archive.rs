//! The implementation of [`ArchiveManagement`].

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::clp_config::package::config::MetadataTables;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use sqlx::MySql;
use sqlx::MySqlConnection;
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

        insert_long_span_archives(tables, connection, dataset_id, compression_job_id, archives)
            .await
    }

    async fn delete_archives(&mut self, ids: &[ArchiveId]) -> Result<Vec<ArchiveId>, Error> {
        use std::collections::HashSet;

        let ClpDbHandleParts { tables, connection } = self.parts();
        // Index hints need the multi-table DELETE syntax. Forcing the primary key keeps each DELETE
        // a point lookup, so it doesn't gap-lock through `auto_inc` or scan the table.
        let delete_long_span_archive_statement = format!(
            "DELETE `{0}` FROM `{0}` FORCE INDEX (PRIMARY) WHERE `dataset_id` = ? AND \
             `end_timestamp_millisecs` = ? AND `archive_id` = ?",
            tables.long_span_archives()
        );
        let delete_archive_statement = format!(
            "DELETE `{0}` FROM `{0}` FORCE INDEX (PRIMARY) WHERE `dataset_id` = ? AND \
             `begin_timestamp_millisecs` = ? AND `id` = ?",
            tables.archives()
        );
        let mut deleted_ids = HashSet::new();
        for batch in ids.chunks(MAX_BATCH_SIZE) {
            // No `FOR UPDATE`: it would next-key-lock the gap after each row in `auto_inc` and
            // block concurrent inserts. The DELETEs below lock only the rows they remove.
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT {} FROM `{}` WHERE `id` IN (",
                RowToDelete::SELECT_LIST,
                tables.archives()
            ));
            let mut separated_ids = query_builder.separated(", ");
            for id in batch {
                separated_ids.push_bind(*id);
            }
            query_builder.push(")");
            let rows = query_builder
                .build_query_as::<RowToDelete>()
                .fetch_all(&mut *connection)
                .await?;

            for row in rows {
                if is_long_span(
                    row.end_timestamp_millisecs
                        .abs_diff(row.begin_timestamp_millisecs),
                ) {
                    sqlx::query(&delete_long_span_archive_statement)
                        .bind(row.dataset_id)
                        .bind(row.end_timestamp_millisecs)
                        .bind(row.id)
                        .execute(&mut *connection)
                        .await?;
                }
                let result = sqlx::query(&delete_archive_statement)
                    .bind(row.dataset_id)
                    .bind(row.begin_timestamp_millisecs)
                    .bind(row.id)
                    .execute(&mut *connection)
                    .await?;
                if result.rows_affected() > 0 {
                    deleted_ids.insert(row.id);
                }
            }
        }
        Ok(ids
            .iter()
            .copied()
            .filter(|id| !deleted_ids.contains(id))
            .collect())
    }
}

/// The columns of a `clp_archives` row that its `clp_long_span_archives` row copies.
#[derive(sqlx::FromRow, SelectList)]
struct LongSpanSource {
    id: ArchiveId,
    uuid: ArchiveUuid,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
    num_uncompressed_bytes: u64,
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

/// Inserts the `clp_long_span_archives` rows of the given archives that are long-span.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
/// * [`sqlx::query::Query::execute`]'s errors.
async fn insert_long_span_archives(
    tables: &MetadataTables,
    connection: &mut MySqlConnection,
    dataset_id: DatasetId,
    compression_job_id: CompressionJobId,
    archives: &[NewArchive],
) -> Result<(), Error> {
    let long_span_uuids: Vec<ArchiveUuid> = archives
        .iter()
        .filter(|archive| is_long_span(archive.timestamp_range.span_millisecs()))
        .map(|archive| archive.uuid)
        .collect();
    // A plain SELECT then INSERT ... VALUES: INSERT ... SELECT would share-lock the gap after the
    // job's newest UUID in `archive_uuid` and block concurrent archive inserts.
    let select_prefix = format!(
        "SELECT {} FROM `{}` WHERE `dataset_id` = ",
        LongSpanSource::SELECT_LIST,
        tables.archives()
    );
    let insert_prefix = format!(
        "INSERT INTO `{}` (`dataset_id`, `begin_timestamp_millisecs`, `end_timestamp_millisecs`, \
         `archive_id`, `uuid`, `num_uncompressed_bytes`) ",
        tables.long_span_archives()
    );
    for batch in long_span_uuids.chunks(MAX_BATCH_SIZE) {
        let mut query_builder = QueryBuilder::<MySql>::new(&select_prefix);
        query_builder.push_bind(dataset_id);
        query_builder.push(" AND `compression_job_id` = ");
        query_builder.push_bind(compression_job_id);
        query_builder.push(" AND `uuid` IN (");
        let mut separated_uuids = query_builder.separated(", ");
        for uuid in batch {
            separated_uuids.push_bind(*uuid);
        }
        query_builder.push(")");
        let mut sources = query_builder
            .build_query_as::<LongSpanSource>()
            .fetch_all(&mut *connection)
            .await?;
        sources.retain(|source| {
            is_long_span(
                source
                    .end_timestamp_millisecs
                    .abs_diff(source.begin_timestamp_millisecs),
            )
        });
        if sources.is_empty() {
            continue;
        }

        let mut query_builder = QueryBuilder::<MySql>::new(&insert_prefix);
        query_builder.push_values(sources, |mut separated_values, source| {
            separated_values
                .push_bind(dataset_id)
                .push_bind(source.begin_timestamp_millisecs)
                .push_bind(source.end_timestamp_millisecs)
                .push_bind(source.id)
                .push_bind(source.uuid)
                .push_bind(source.num_uncompressed_bytes);
        });
        query_builder.build().execute(&mut *connection).await?;
    }
    Ok(())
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
