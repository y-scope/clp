//! The implementation of [`ArchiveManagement`].

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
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
        if archives.is_empty() {
            return Ok(());
        }
        let ClpDbHandleParts { tables, connection } = self.parts();
        let creation_timestamp_millisecs =
            sqlx::query_scalar::<_, chrono::NaiveDateTime>("SELECT UTC_TIMESTAMP(3)")
                .fetch_one(&mut *connection)
                .await?
                .and_utc()
                .timestamp_millis();

        let insert_prefix = format!(
            "INSERT INTO `{}` (`dataset_id`, `uuid`, `begin_timestamp_millisecs`, \
             `end_timestamp_millisecs`, `num_uncompressed_bytes`, `num_compressed_bytes`, \
             `creation_timestamp_millisecs`, `compression_job_id`) ",
            tables.archives()
        );
        let build_insert_query = |batch: &[&NewArchive]| {
            let mut query_builder = QueryBuilder::<MySql>::new(&insert_prefix);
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
            query_builder
        };

        let (long_span_archives, regular_archives): (Vec<&NewArchive>, Vec<&NewArchive>) = archives
            .iter()
            .partition(|archive| is_long_span(archive.timestamp_range.span_millisecs()));
        for batch in regular_archives.chunks(MAX_BATCH_SIZE) {
            build_insert_query(batch)
                .build()
                .execute(&mut *connection)
                .await?;
        }
        if long_span_archives.is_empty() {
            return Ok(());
        }

        let mut long_span_archives_with_ids = Vec::with_capacity(long_span_archives.len());
        for batch in long_span_archives.chunks(MAX_BATCH_SIZE) {
            let first_id = build_insert_query(batch)
                .build()
                .execute(&mut *connection)
                .await?
                .last_insert_id();
            long_span_archives_with_ids.extend(
                find_inserted_archive_ids(
                    tables,
                    connection,
                    dataset_id,
                    compression_job_id,
                    batch,
                    first_id,
                )
                .await?,
            );
        }

        insert_long_span_archives(tables, connection, dataset_id, &long_span_archives_with_ids)
            .await
    }

    async fn delete_archives(&mut self, ids: &[ArchiveId]) -> Result<u64, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut num_deleted_archives = 0;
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
            if rows.is_empty() {
                continue;
            }

            // Index hints need the multi-table DELETE syntax. Forcing the primary key keeps each
            // DELETE a point lookup, so it doesn't gap-lock through `auto_inc` or scan the table.
            let mut long_span_row_statements = Vec::new();
            let mut long_span_archive_statements = Vec::new();
            let mut regular_archive_statements = Vec::with_capacity(rows.len());
            for row in rows {
                let archive_statement = format!(
                    "DELETE `{0}` FROM `{0}` FORCE INDEX (PRIMARY) WHERE `dataset_id` = {1} AND \
                     `begin_timestamp_millisecs` = {2} AND `id` = {3}",
                    tables.archives(),
                    row.dataset_id,
                    row.begin_timestamp_millisecs,
                    row.id
                );
                if is_long_span(
                    row.end_timestamp_millisecs
                        .abs_diff(row.begin_timestamp_millisecs),
                ) {
                    long_span_row_statements.push(format!(
                        "DELETE `{0}` FROM `{0}` FORCE INDEX (PRIMARY) WHERE `dataset_id` = {1} \
                         AND `end_timestamp_millisecs` = {2} AND `archive_id` = {3}",
                        tables.long_span_archives(),
                        row.dataset_id,
                        row.end_timestamp_millisecs,
                        row.id
                    ));
                    long_span_archive_statements.push(archive_statement);
                } else {
                    regular_archive_statements.push(archive_statement);
                }
            }
            if !long_span_archive_statements.is_empty() {
                let num_deleted_long_span_rows = sqlx::Executor::execute(
                    &mut *connection,
                    sqlx::raw_sql(&long_span_row_statements.join("; ")),
                )
                .await?
                .rows_affected();
                let num_deleted_long_span_archives = sqlx::Executor::execute(
                    &mut *connection,
                    sqlx::raw_sql(&long_span_archive_statements.join("; ")),
                )
                .await?
                .rows_affected();
                if num_deleted_long_span_rows != num_deleted_long_span_archives {
                    return Err(Error::CorruptedDbState(Box::new(
                        MismatchedDeletedLongSpanArchiveRowsError {
                            num_deleted_long_span_rows,
                            num_deleted_long_span_archives,
                        },
                    )));
                }
                num_deleted_archives += num_deleted_long_span_archives;
            }
            if !regular_archive_statements.is_empty() {
                num_deleted_archives += sqlx::Executor::execute(
                    &mut *connection,
                    sqlx::raw_sql(&regular_archive_statements.join("; ")),
                )
                .await?
                .rows_affected();
            }
        }
        Ok(num_deleted_archives)
    }
}

/// An error returned when the stored `clp_archives` rows of a batch of inserted archives don't give
/// each archive exactly one ID.
#[derive(Debug, thiserror::Error)]
#[error("the stored archive rows don't match the inserted archives one to one")]
struct MismatchedInsertedArchiveRowsError;

/// An error returned when the `clp_long_span_archives` rows deleted for a batch of long-span
/// archives don't match their deleted `clp_archives` rows in number.
#[derive(Debug, thiserror::Error)]
#[error(
    "the deleted long-span archive rows ({num_deleted_long_span_rows}) don't match the deleted \
     archive rows ({num_deleted_long_span_archives}) in number"
)]
struct MismatchedDeletedLongSpanArchiveRowsError {
    num_deleted_long_span_rows: u64,
    num_deleted_long_span_archives: u64,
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

/// The ID and UUID columns of a `clp_archives` row.
#[derive(sqlx::FromRow, SelectList)]
struct IdAndUuidRow {
    id: ArchiveId,
    uuid: clp_rust_utils::archive::ArchiveUuid,
}

/// Finds the IDs of a batch of archives that one multi-row INSERT into `clp_archives` has just
/// inserted, given the ID of its first row.
///
/// It assumes that the INSERT assigned increasing IDs to its rows in `VALUES` order, so the IDs are
/// in batch order:
///
/// * If the IDs are consecutive, they're `first_id + i`, which is confirmed by reading the batch's
///   dataset and compression job rows in that range: they must be exactly the batch's rows, by ID
///   and UUID, in batch order.
/// * Otherwise, the IDs are read back by the batch's UUIDs, in ID order. `InnoDB` only documents
///   consecutive IDs for a multi-row INSERT with `innodb_autoinc_lock_mode` 0 or 1 (MariaDB's
///   default, while MySQL 8.0+ defaults to 2), and every server spaces IDs
///   `auto_increment_increment` apart when it's above 1 (e.g., in a Galera cluster).
///
/// # Type Parameters
///
/// * `'archive` - The lifetime of the batch's archives.
///
/// # Returns
///
/// The batch's archives paired with their IDs, in batch order, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::CorruptedDbState`] if the stored rows don't give each archive of the batch exactly
///   one ID.
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
/// * [`sqlx::query::QueryScalar::fetch_all`]'s errors.
async fn find_inserted_archive_ids<'archive>(
    tables: &MetadataTables,
    connection: &mut MySqlConnection,
    dataset_id: DatasetId,
    compression_job_id: CompressionJobId,
    batch: &[&'archive NewArchive],
    first_id: u64,
) -> Result<Vec<(ArchiveId, &'archive NewArchive)>, Error> {
    let derived_archives_with_ids = derive_archive_ids(batch, first_id);
    let (Some((first_derived_id, _)), Some((last_derived_id, _))) = (
        derived_archives_with_ids.first(),
        derived_archives_with_ids.last(),
    ) else {
        unreachable!("derived archive ID(s) must not be empty");
    };
    let range_statement = format!(
        "SELECT {} FROM `{}` WHERE `dataset_id` = ? AND `compression_job_id` = ? AND `id` BETWEEN \
         ? AND ? ORDER BY `id`",
        IdAndUuidRow::SELECT_LIST,
        tables.archives()
    );
    let rows_in_range = sqlx::query_as::<_, IdAndUuidRow>(&range_statement)
        .bind(dataset_id)
        .bind(compression_job_id)
        .bind(*first_derived_id)
        .bind(*last_derived_id)
        .fetch_all(&mut *connection)
        .await?;
    if rows_match_derived_ids(&rows_in_range, &derived_archives_with_ids) {
        return Ok(derived_archives_with_ids);
    }

    let mut query_builder = QueryBuilder::<MySql>::new(format!(
        "SELECT `id` FROM `{}` WHERE `dataset_id` = ",
        tables.archives()
    ));
    query_builder.push_bind(dataset_id);
    query_builder.push(" AND `compression_job_id` = ");
    query_builder.push_bind(compression_job_id);
    query_builder.push(" AND `id` >= ");
    query_builder.push_bind(*first_derived_id);
    query_builder.push(" AND `uuid` IN (");
    let mut separated_uuids = query_builder.separated(", ");
    for archive in batch {
        separated_uuids.push_bind(archive.uuid);
    }
    query_builder.push(") ORDER BY `id`");
    let ids = query_builder
        .build_query_scalar::<ArchiveId>()
        .fetch_all(&mut *connection)
        .await?;
    if ids.len() != batch.len() {
        return Err(Error::CorruptedDbState(Box::new(
            MismatchedInsertedArchiveRowsError,
        )));
    }
    Ok(ids.into_iter().zip(batch.iter().copied()).collect())
}

/// Inserts the `clp_long_span_archives` rows of the given long-span archives with their IDs.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::Query::execute`]'s errors.
async fn insert_long_span_archives(
    tables: &MetadataTables,
    connection: &mut MySqlConnection,
    dataset_id: DatasetId,
    long_span_archives_with_ids: &[(ArchiveId, &NewArchive)],
) -> Result<(), Error> {
    let insert_prefix = format!(
        "INSERT INTO `{}` (`dataset_id`, `begin_timestamp_millisecs`, `end_timestamp_millisecs`, \
         `archive_id`, `uuid`, `num_uncompressed_bytes`) ",
        tables.long_span_archives()
    );
    for batch in long_span_archives_with_ids.chunks(MAX_BATCH_SIZE) {
        let mut query_builder = QueryBuilder::<MySql>::new(&insert_prefix);
        query_builder.push_values(batch, |mut separated_values, (archive_id, archive)| {
            separated_values
                .push_bind(dataset_id)
                .push_bind(archive.timestamp_range.begin_timestamp_millisecs())
                .push_bind(archive.timestamp_range.end_timestamp_millisecs())
                .push_bind(*archive_id)
                .push_bind(archive.uuid)
                .push_bind(archive.num_uncompressed_bytes);
        });
        query_builder.build().execute(&mut *connection).await?;
    }
    Ok(())
}

/// # Type Parameters
///
/// * `'archive` - The lifetime of the batch's archives.
///
/// # Returns
///
/// The archives of a batch that one multi-row INSERT has inserted, in batch order, each paired with
/// the ID it has if the INSERT assigned consecutive IDs starting from `first_id`.
fn derive_archive_ids<'archive>(
    batch: &[&'archive NewArchive],
    first_id: u64,
) -> Vec<(ArchiveId, &'archive NewArchive)> {
    (0_u64..)
        .zip(batch)
        .map(|(index, archive)| (ArchiveId::new(first_id + index), *archive))
        .collect()
}

/// # Returns
///
/// Whether `rows_in_range` are exactly the rows of `derived_archives_with_ids`, one to one and in
/// order, by ID and UUID.
fn rows_match_derived_ids(
    rows_in_range: &[IdAndUuidRow],
    derived_archives_with_ids: &[(ArchiveId, &NewArchive)],
) -> bool {
    rows_in_range
        .iter()
        .map(|row| (row.id, row.uuid))
        .eq(derived_archives_with_ids
            .iter()
            .map(|(id, archive)| (*id, archive.uuid)))
}

/// # Returns
///
/// Whether an archive whose timestamp range spans `span_millisecs` has a `clp_long_span_archives`
/// row.
const fn is_long_span(span_millisecs: u64) -> bool {
    span_millisecs > crate::operations::MAX_SPAN_MILLISECS
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::archive::ArchiveId;
    use clp_rust_utils::archive::ArchiveUuid;

    use super::IdAndUuidRow;
    use super::derive_archive_ids;
    use super::is_long_span;
    use super::rows_match_derived_ids;
    use crate::operations::MAX_SPAN_MILLISECS;
    use crate::types::ArchiveTimestampRange;
    use crate::types::NewArchive;

    const BASE_ARCHIVE: NewArchive = NewArchive {
        uuid: ArchiveUuid::from_bytes([0xa; 16]),
        timestamp_range: ArchiveTimestampRange::WITHOUT_TIMESTAMPS,
        num_uncompressed_bytes: 0,
        num_compressed_bytes: 0,
    };

    /// # Returns
    ///
    /// The IDs of the given pairs, each with its archive's `num_uncompressed_bytes`, which the
    /// tests use to tell archives with the same UUID apart.
    fn ids_and_num_uncompressed_bytes(
        archives_with_ids: &[(ArchiveId, &NewArchive)],
    ) -> Vec<(ArchiveId, u64)> {
        archives_with_ids
            .iter()
            .map(|(id, archive)| (*id, archive.num_uncompressed_bytes))
            .collect()
    }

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

    #[test]
    fn derive_archive_ids_counts_up_from_the_first_id() {
        let archives = [
            NewArchive {
                num_uncompressed_bytes: 1,
                ..BASE_ARCHIVE
            },
            NewArchive {
                num_uncompressed_bytes: 2,
                ..BASE_ARCHIVE
            },
            NewArchive {
                num_uncompressed_bytes: 3,
                ..BASE_ARCHIVE
            },
        ];
        let batch: Vec<&NewArchive> = archives.iter().collect();
        assert_eq!(
            ids_and_num_uncompressed_bytes(&derive_archive_ids(&batch, 10)),
            [
                (ArchiveId::new(10), 1),
                (ArchiveId::new(11), 2),
                (ArchiveId::new(12), 3)
            ]
        );
    }

    #[test]
    fn rows_match_derived_ids_only_for_exactly_the_batch_rows_in_order() {
        let archives = [
            NewArchive {
                uuid: ArchiveUuid::from_bytes([0x1; 16]),
                ..BASE_ARCHIVE
            },
            NewArchive {
                uuid: ArchiveUuid::from_bytes([0x2; 16]),
                ..BASE_ARCHIVE
            },
            NewArchive {
                uuid: ArchiveUuid::from_bytes([0x3; 16]),
                ..BASE_ARCHIVE
            },
        ];
        let batch: Vec<&NewArchive> = archives.iter().collect();
        let derived_archives_with_ids = derive_archive_ids(&batch, 10);
        let foreign_uuid = ArchiveUuid::from_bytes([0xf; 16]);
        let row = |id: u64, uuid| IdAndUuidRow {
            id: ArchiveId::new(id),
            uuid,
        };

        let cases = [
            (
                "the batch's rows in order",
                vec![
                    row(10, archives[0].uuid),
                    row(11, archives[1].uuid),
                    row(12, archives[2].uuid),
                ],
                true,
            ),
            (
                "a foreign UUID at a derived ID",
                vec![
                    row(10, archives[0].uuid),
                    row(11, foreign_uuid),
                    row(12, archives[2].uuid),
                ],
                false,
            ),
            (
                "the batch's rows out of order",
                vec![
                    row(11, archives[1].uuid),
                    row(10, archives[0].uuid),
                    row(12, archives[2].uuid),
                ],
                false,
            ),
            (
                "an extra row",
                vec![
                    row(10, archives[0].uuid),
                    row(11, archives[1].uuid),
                    row(12, archives[2].uuid),
                    row(13, foreign_uuid),
                ],
                false,
            ),
            (
                "a missing row",
                vec![row(10, archives[0].uuid), row(11, archives[1].uuid)],
                false,
            ),
        ];
        for (description, rows_in_range, expected) in cases {
            assert_eq!(
                rows_match_derived_ids(&rows_in_range, &derived_archives_with_ids),
                expected,
                "{description}"
            );
        }
    }
}
