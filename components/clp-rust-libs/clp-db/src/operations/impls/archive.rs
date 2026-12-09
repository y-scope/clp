//! The implementations of [`ArchiveLookup`] and [`ArchiveManagement`].

use std::cmp::Reverse;
use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::clp_config::package::config::MetadataTables;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::TimeRange;
use sqlx::Executor;
use sqlx::MySql;
use sqlx::MySqlConnection;
use sqlx::QueryBuilder;

use crate::SelectList;
use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::operations::ArchiveLookup;
use crate::operations::ArchiveManagement;
use crate::operations::MAX_BATCH_SIZE;
use crate::operations::MAX_SPAN_MILLISECS;
use crate::types::ArchiveForQuery;
use crate::types::ArchiveForView;
use crate::types::ArchiveTimestampRange;
use crate::types::InvalidArchiveTimestampRangeError;
use crate::types::NewArchive;

#[async_trait]
impl<HandleType: ClpDbHandle> ArchiveLookup for HandleType {
    async fn find_archives_for_query(
        &mut self,
        dataset_id: DatasetId,
        time_range: &TimeRange,
        retention_cutoff_millisecs: Option<i64>,
    ) -> Result<Vec<ArchiveForQuery>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let live_dataset_condition = live_dataset_condition(tables);
        let mut query_builder = QueryBuilder::<MySql>::new(format!(
            "SELECT {} FROM `{}` WHERE `dataset_id` = ",
            ArchiveToQuery::SELECT_LIST,
            tables.archives()
        ));
        query_builder.push_bind(dataset_id);
        query_builder.push(" AND ");
        query_builder.push(&live_dataset_condition);
        if let Some(end_timestamp_millisecs) = time_range.end_timestamp_millisecs() {
            query_builder.push(" AND `begin_timestamp_millisecs` <= ");
            query_builder.push_bind(end_timestamp_millisecs);
        }
        if let Some(begin_timestamp_millisecs) = time_range.begin_timestamp_millisecs() {
            // Only an archive spanning more than `MAX_SPAN_MILLISECS` can begin before this bound
            // and still overlap the range. Those archives are selected from
            // `clp_long_span_archives` below.
            query_builder.push(" AND `end_timestamp_millisecs` >= ");
            query_builder.push_bind(begin_timestamp_millisecs);
            query_builder.push(" AND `begin_timestamp_millisecs` >= ");
            query_builder
                .push_bind(begin_timestamp_millisecs.saturating_sub_unsigned(MAX_SPAN_MILLISECS));
        }
        if let Some(retention_cutoff_millisecs) = retention_cutoff_millisecs {
            query_builder.push(" AND (`end_timestamp_millisecs` >= ");
            query_builder.push_bind(retention_cutoff_millisecs);
            query_builder.push(" OR (`begin_timestamp_millisecs` = ");
            query_builder
                .push_bind(ArchiveTimestampRange::WITHOUT_TIMESTAMPS.begin_timestamp_millisecs());
            query_builder.push(" AND `end_timestamp_millisecs` = ");
            query_builder
                .push_bind(ArchiveTimestampRange::WITHOUT_TIMESTAMPS.end_timestamp_millisecs());
            query_builder.push("))");
        }
        let mut archives_to_query = query_builder
            .build_query_as::<ArchiveToQuery>()
            .fetch_all(&mut *connection)
            .await?;

        let Some(begin_timestamp_millisecs) = time_range.begin_timestamp_millisecs() else {
            return into_query_order(archives_to_query);
        };
        // The long-span rows carry the columns that a query needs, so this doesn't join
        // `clp_archives`, whose partitions on the begin timestamp it couldn't prune.
        let mut query_builder = QueryBuilder::<MySql>::new(format!(
            "SELECT {} FROM `{}` WHERE `dataset_id` = ",
            LongSpanArchiveForQueryRow::SELECT_LIST,
            tables.long_span_archives()
        ));
        query_builder.push_bind(dataset_id);
        query_builder.push(" AND ");
        query_builder.push(&live_dataset_condition);
        query_builder.push(" AND `end_timestamp_millisecs` >= ");
        query_builder.push_bind(
            retention_cutoff_millisecs.map_or(begin_timestamp_millisecs, |cutoff| {
                cutoff.max(begin_timestamp_millisecs)
            }),
        );
        query_builder.push(" AND `begin_timestamp_millisecs` < ");
        query_builder
            .push_bind(begin_timestamp_millisecs.saturating_sub_unsigned(MAX_SPAN_MILLISECS));
        if let Some(end_timestamp_millisecs) = time_range.end_timestamp_millisecs() {
            query_builder.push(" AND `begin_timestamp_millisecs` <= ");
            query_builder.push_bind(end_timestamp_millisecs);
        }
        archives_to_query.extend(
            query_builder
                .build_query_as::<LongSpanArchiveForQueryRow>()
                .fetch_all(&mut *connection)
                .await?
                .into_iter()
                .map(ArchiveToQuery::from),
        );
        into_query_order(archives_to_query)
    }

    async fn find_archives_by_time_range(
        &mut self,
        dataset_id: DatasetId,
        time_range: &TimeRange,
    ) -> Result<Vec<ArchiveForView>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut query_builder = QueryBuilder::<MySql>::new(format!(
            "SELECT {} FROM `{}` WHERE `dataset_id` = ",
            ArchiveForViewRow::SELECT_LIST,
            tables.archives()
        ));
        query_builder.push_bind(dataset_id);
        query_builder.push(" AND ");
        query_builder.push(live_dataset_condition(tables));
        if let Some(begin_timestamp_millisecs) = time_range.begin_timestamp_millisecs() {
            query_builder.push(" AND `begin_timestamp_millisecs` >= ");
            query_builder.push_bind(begin_timestamp_millisecs);
        }
        if let Some(end_timestamp_millisecs) = time_range.end_timestamp_millisecs() {
            // An archive never begins after it ends, so bounding the begin timestamp too bounds the
            // primary key's range scan.
            query_builder.push(" AND `begin_timestamp_millisecs` <= ");
            query_builder.push_bind(end_timestamp_millisecs);
            query_builder.push(" AND `end_timestamp_millisecs` <= ");
            query_builder.push_bind(end_timestamp_millisecs);
        }
        query_builder.push(" ORDER BY `begin_timestamp_millisecs`, `id`");
        query_builder
            .build_query_as::<ArchiveForViewRow>()
            .fetch_all(connection)
            .await?
            .into_iter()
            .map(ArchiveForView::try_from)
            .collect()
    }

    async fn find_archives_by_ids(
        &mut self,
        ids: &[ArchiveId],
    ) -> Result<HashMap<ArchiveId, ArchiveForView>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let live_dataset_condition = live_dataset_condition(tables);
        let mut archives = HashMap::new();
        for batch in ids.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT {} FROM `{}` WHERE {live_dataset_condition} AND `id` IN (",
                ArchiveForViewRow::SELECT_LIST,
                tables.archives()
            ));
            let mut separated_ids = query_builder.separated(", ");
            for id in batch {
                separated_ids.push_bind(*id);
            }
            query_builder.push(")");
            for row in query_builder
                .build_query_as::<ArchiveForViewRow>()
                .fetch_all(&mut *connection)
                .await?
            {
                let archive = ArchiveForView::try_from(row)?;
                archives.insert(archive.id, archive);
            }
        }
        Ok(archives)
    }

    async fn find_archive_ids_by_uuids(
        &mut self,
        dataset_id: DatasetId,
        uuids: &[ArchiveUuid],
    ) -> Result<HashMap<ArchiveUuid, ArchiveId>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let live_dataset_condition = live_dataset_condition(tables);
        let mut ids = HashMap::new();
        for batch in uuids.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT {} FROM `{}` WHERE `dataset_id` = ",
                ArchiveIdAndUuid::SELECT_LIST,
                tables.archives()
            ));
            query_builder.push_bind(dataset_id);
            query_builder.push(format!(" AND {live_dataset_condition} AND `uuid` IN ("));
            let mut separated_uuids = query_builder.separated(", ");
            for uuid in batch {
                separated_uuids.push_bind(*uuid);
            }
            query_builder.push(")");
            for row in query_builder
                .build_query_as::<ArchiveIdAndUuid>()
                .fetch_all(&mut *connection)
                .await?
            {
                // The same row comes back again when `uuids` repeats a UUID across batches.
                if ids
                    .insert(row.uuid, row.id)
                    .is_some_and(|other_id| other_id != row.id)
                {
                    return Err(Error::AmbiguousArchiveUuid { uuid: row.uuid });
                }
            }
        }
        Ok(ids)
    }
}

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
        let mut sorted_ids = ids.to_vec();
        sorted_ids.sort_unstable();
        sorted_ids.dedup();

        let mut num_deleted_archives = 0;
        let mut delete_long_span_archive_stmts = Vec::new();
        for batch in sorted_ids.chunks(MAX_BATCH_SIZE) {
            // No `FOR UPDATE`: it would next-key-lock the gap after each row in `auto_inc` and
            // block concurrent inserts. The DELETEs below lock the rows they remove by primary key
            // (and, under `REPEATABLE READ`, possibly the gap at the end of an index page).
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT {} FROM `{}` WHERE `id` IN (",
                ArchiveToDelete::SELECT_LIST,
                tables.archives()
            ));
            let mut separated_ids = query_builder.separated(", ");
            for id in batch {
                separated_ids.push_bind(*id);
            }
            query_builder.push(") ORDER BY `id`");
            let archives_to_delete = query_builder
                .build_query_as::<ArchiveToDelete>()
                .fetch_all(&mut *connection)
                .await?;
            if archives_to_delete.is_empty() {
                continue;
            }

            // Index hints need the multi-table DELETE syntax. Forcing the primary key keeps each
            // DELETE a point lookup, so it doesn't gap-lock through `auto_inc` or scan the table.
            let mut delete_archive_stmts = Vec::with_capacity(archives_to_delete.len());
            for archive_to_delete in archives_to_delete {
                delete_archive_stmts.push(format!(
                    "DELETE `{table}` FROM `{table}` FORCE INDEX (PRIMARY) WHERE `dataset_id` = \
                     {dataset_id} AND `begin_timestamp_millisecs` = {begin_timestamp_millisecs} \
                     AND `id` = {id}",
                    table = tables.archives(),
                    dataset_id = archive_to_delete.dataset_id,
                    begin_timestamp_millisecs = archive_to_delete.begin_timestamp_millisecs,
                    id = archive_to_delete.id
                ));
                if is_long_span(
                    archive_to_delete
                        .end_timestamp_millisecs
                        .abs_diff(archive_to_delete.begin_timestamp_millisecs),
                ) {
                    delete_long_span_archive_stmts.push(format!(
                        "DELETE `{table}` FROM `{table}` FORCE INDEX (PRIMARY) WHERE `dataset_id` \
                         = {dataset_id} AND `end_timestamp_millisecs` = {end_timestamp_millisecs} \
                         AND `archive_id` = {archive_id}",
                        table = tables.long_span_archives(),
                        dataset_id = archive_to_delete.dataset_id,
                        end_timestamp_millisecs = archive_to_delete.end_timestamp_millisecs,
                        archive_id = archive_to_delete.id
                    ));
                }
            }
            num_deleted_archives += connection
                .execute(sqlx::raw_sql(&delete_archive_stmts.join("; ")))
                .await?
                .rows_affected();
        }

        let mut num_deleted_long_span_rows = 0;
        for batch in delete_long_span_archive_stmts.chunks(MAX_BATCH_SIZE) {
            num_deleted_long_span_rows += connection
                .execute(sqlx::raw_sql(&batch.join("; ")))
                .await?
                .rows_affected();
        }
        let num_long_span_rows_to_delete = delete_long_span_archive_stmts.len();
        if u64::try_from(num_long_span_rows_to_delete) != Ok(num_deleted_long_span_rows) {
            tracing::warn!(
                num_deleted_long_span_rows,
                num_long_span_rows_to_delete,
                "Deleted a different number of `clp_long_span_archives` rows than expected."
            );
        }
        Ok(num_deleted_archives)
    }
}

/// The columns of a `clp_archives` row that a query selects, and its begin timestamp, which
/// [`into_query_order`] needs to validate the row's timestamp range and to order the archives
/// without timestamps last.
#[derive(sqlx::FromRow, SelectList)]
struct ArchiveToQuery {
    id: ArchiveId,
    uuid: ArchiveUuid,
    num_uncompressed_bytes: u64,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

impl ArchiveToQuery {
    /// # Returns
    ///
    /// A tuple on success, containing:
    ///
    /// * The archive's validated timestamp range.
    /// * The archive as an [`ArchiveForQuery`].
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`stored_timestamp_range`]'s errors.
    fn into_parsed(self) -> Result<(ArchiveTimestampRange, ArchiveForQuery), Error> {
        let timestamp_range = stored_timestamp_range(
            self.id,
            self.begin_timestamp_millisecs,
            self.end_timestamp_millisecs,
        )?;
        Ok((
            timestamp_range,
            ArchiveForQuery {
                id: self.id,
                uuid: self.uuid,
                num_uncompressed_bytes: self.num_uncompressed_bytes,
                end_timestamp_millisecs: self.end_timestamp_millisecs,
            },
        ))
    }
}

impl From<LongSpanArchiveForQueryRow> for ArchiveToQuery {
    fn from(row: LongSpanArchiveForQueryRow) -> Self {
        Self {
            id: row.archive_id,
            uuid: row.uuid,
            num_uncompressed_bytes: row.num_uncompressed_bytes,
            begin_timestamp_millisecs: row.begin_timestamp_millisecs,
            end_timestamp_millisecs: row.end_timestamp_millisecs,
        }
    }
}

/// The columns of a `clp_long_span_archives` row that [`ArchiveToQuery`] holds.
#[derive(sqlx::FromRow, SelectList)]
struct LongSpanArchiveForQueryRow {
    archive_id: ArchiveId,
    uuid: ArchiveUuid,
    num_uncompressed_bytes: u64,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

/// The columns of a `clp_archives` row that the archive manager selects.
#[derive(sqlx::FromRow, SelectList)]
struct ArchiveForViewRow {
    id: ArchiveId,
    dataset_id: DatasetId,
    uuid: ArchiveUuid,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

impl TryFrom<ArchiveForViewRow> for ArchiveForView {
    type Error = Error;

    fn try_from(row: ArchiveForViewRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            dataset_id: row.dataset_id,
            uuid: row.uuid,
            timestamp_range: stored_timestamp_range(
                row.id,
                row.begin_timestamp_millisecs,
                row.end_timestamp_millisecs,
            )?,
        })
    }
}

/// An error returned when the stored `clp_archives` rows of a batch of inserted archives don't give
/// each archive exactly one ID.
#[derive(Debug, thiserror::Error)]
#[error("the stored archive rows don't match the inserted archives one to one")]
struct MismatchedInsertedArchiveRowsError;

/// An error returned when a stored archive's begin timestamp is after its end timestamp.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("archive {id}: {source}")]
struct InvalidStoredArchiveTimestampRangeError {
    id: ArchiveId,
    source: InvalidArchiveTimestampRangeError,
}

/// The columns of a `clp_archives` row to delete that locate it and its `clp_long_span_archives`
/// row by primary key.
#[derive(sqlx::FromRow, SelectList)]
struct ArchiveToDelete {
    id: ArchiveId,
    dataset_id: DatasetId,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

/// The ID and UUID columns of a `clp_archives` row.
#[derive(sqlx::FromRow, SelectList)]
struct ArchiveIdAndUuid {
    id: ArchiveId,
    uuid: ArchiveUuid,
}

/// # Returns
///
/// The condition that a row's `dataset_id` is the ID of a dataset that isn't marked as deleted.
fn live_dataset_condition(tables: &MetadataTables) -> String {
    format!(
        "`dataset_id` IN (SELECT `id` FROM `{}` WHERE `is_deleted` = FALSE)",
        tables.datasets()
    )
}

/// Validates a stored archive's timestamp range.
///
/// # Returns
///
/// The validated timestamp range on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ArchiveTimestampRange::new`]'s errors, as [`Error::CorruptedDbState`].
fn stored_timestamp_range(
    id: ArchiveId,
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
) -> Result<ArchiveTimestampRange, Error> {
    ArchiveTimestampRange::new(begin_timestamp_millisecs, end_timestamp_millisecs).map_err(
        |source| {
            Error::CorruptedDbState(Box::new(InvalidStoredArchiveTimestampRangeError {
                id,
                source,
            }))
        },
    )
}

/// # Returns
///
/// The archives of `archives_to_query`, ordered by descending end timestamp, with the archives
/// without timestamps last, and then by ascending ID, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ArchiveToQuery::into_parsed`]'s errors.
fn into_query_order(archives_to_query: Vec<ArchiveToQuery>) -> Result<Vec<ArchiveForQuery>, Error> {
    let mut parsed_archives_to_query = archives_to_query
        .into_iter()
        .map(ArchiveToQuery::into_parsed)
        .collect::<Result<Vec<_>, _>>()?;
    parsed_archives_to_query.sort_unstable_by_key(|(timestamp_range, archive)| {
        (
            !timestamp_range.has_timestamps(),
            Reverse(timestamp_range.end_timestamp_millisecs()),
            archive.id,
        )
    });
    Ok(parsed_archives_to_query
        .into_iter()
        .map(|(_, archive)| archive)
        .collect())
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
        ArchiveIdAndUuid::SELECT_LIST,
        tables.archives()
    );
    let rows_in_range = sqlx::query_as::<_, ArchiveIdAndUuid>(&range_statement)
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
    rows_in_range: &[ArchiveIdAndUuid],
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
    span_millisecs > MAX_SPAN_MILLISECS
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::archive::ArchiveId;
    use clp_rust_utils::archive::ArchiveUuid;
    use clp_rust_utils::dataset::DatasetId;

    use super::ArchiveForViewRow;
    use super::ArchiveIdAndUuid;
    use super::ArchiveToQuery;
    use super::InvalidStoredArchiveTimestampRangeError;
    use super::LongSpanArchiveForQueryRow;
    use super::derive_archive_ids;
    use super::into_query_order;
    use super::is_long_span;
    use super::rows_match_derived_ids;
    use crate::error::Error;
    use crate::operations::MAX_SPAN_MILLISECS;
    use crate::types::ArchiveForView;
    use crate::types::ArchiveTimestampRange;
    use crate::types::NewArchive;

    const BASE_ARCHIVE: NewArchive = NewArchive {
        uuid: ArchiveUuid::from_bytes([0xa; 16]),
        timestamp_range: ArchiveTimestampRange::WITHOUT_TIMESTAMPS,
        num_uncompressed_bytes: 0,
        num_compressed_bytes: 0,
    };

    const BASE_ARCHIVE_TO_QUERY: ArchiveToQuery = ArchiveToQuery {
        id: ArchiveId::new(0),
        uuid: BASE_ARCHIVE.uuid,
        num_uncompressed_bytes: 0,
        begin_timestamp_millisecs: 0,
        end_timestamp_millisecs: 0,
    };

    const BASE_VIEW_ROW: ArchiveForViewRow = ArchiveForViewRow {
        id: ArchiveId::new(1),
        dataset_id: DatasetId::new(2),
        uuid: BASE_ARCHIVE.uuid,
        begin_timestamp_millisecs: 0,
        end_timestamp_millisecs: 0,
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

    /// # Type Parameters
    ///
    /// * `ValueType` - The type of `result`'s value.
    ///
    /// # Returns
    ///
    /// Whether `result` is an [`Error::CorruptedDbState`] whose source is an
    /// [`InvalidStoredArchiveTimestampRangeError`] of the archive `id` with the timestamp range
    /// from `begin_timestamp_millisecs` to `end_timestamp_millisecs`.
    ///
    /// # Panics
    ///
    /// Panics if the given timestamp range is valid.
    fn is_invalid_stored_timestamp_range<ValueType>(
        result: &Result<ValueType, Error>,
        id: ArchiveId,
        begin_timestamp_millisecs: i64,
        end_timestamp_millisecs: i64,
    ) -> bool {
        let expected_source = InvalidStoredArchiveTimestampRangeError {
            id,
            source: ArchiveTimestampRange::new(begin_timestamp_millisecs, end_timestamp_millisecs)
                .expect_err("the timestamp range should be invalid"),
        };
        matches!(
            result,
            Err(Error::CorruptedDbState(source))
                if source.downcast_ref::<InvalidStoredArchiveTimestampRangeError>()
                    == Some(&expected_source)
        )
    }

    #[test]
    fn archive_to_query_from_long_span_row_keeps_every_field() {
        let uuid = ArchiveUuid::from_bytes([0xb; 16]);
        let archive_to_query = ArchiveToQuery::from(LongSpanArchiveForQueryRow {
            archive_id: ArchiveId::new(3),
            uuid,
            num_uncompressed_bytes: 7,
            begin_timestamp_millisecs: -5,
            end_timestamp_millisecs: 9,
        });
        assert_eq!(archive_to_query.id, ArchiveId::new(3));
        assert_eq!(archive_to_query.uuid, uuid);
        assert_eq!(archive_to_query.num_uncompressed_bytes, 7);
        assert_eq!(archive_to_query.begin_timestamp_millisecs, -5);
        assert_eq!(archive_to_query.end_timestamp_millisecs, 9);
    }

    #[test]
    fn into_query_order_orders_by_descending_end_with_archives_without_timestamps_last()
    -> anyhow::Result<()> {
        let archives_to_query = vec![
            ArchiveToQuery {
                id: ArchiveId::new(7),
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(1),
                begin_timestamp_millisecs: -10,
                end_timestamp_millisecs: -5,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(6),
                begin_timestamp_millisecs: 50,
                end_timestamp_millisecs: 100,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(2),
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(8),
                begin_timestamp_millisecs: i64::MIN,
                end_timestamp_millisecs: i64::MIN,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(5),
                begin_timestamp_millisecs: -20,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(3),
                begin_timestamp_millisecs: 5,
                end_timestamp_millisecs: 100,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(9),
                begin_timestamp_millisecs: i64::MAX,
                end_timestamp_millisecs: i64::MAX,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(4),
                end_timestamp_millisecs: 10,
                ..BASE_ARCHIVE_TO_QUERY
            },
        ];
        let ordered: Vec<(ArchiveId, i64)> = into_query_order(archives_to_query)?
            .into_iter()
            .map(|archive| (archive.id, archive.end_timestamp_millisecs))
            .collect();
        assert_eq!(
            ordered,
            [
                (ArchiveId::new(9), i64::MAX),
                (ArchiveId::new(3), 100),
                (ArchiveId::new(6), 100),
                (ArchiveId::new(4), 10),
                (ArchiveId::new(5), 0),
                (ArchiveId::new(1), -5),
                (ArchiveId::new(8), i64::MIN),
                (ArchiveId::new(2), 0),
                (ArchiveId::new(7), 0),
            ]
        );
        Ok(())
    }

    #[test]
    fn into_query_order_keeps_the_row_fields() -> anyhow::Result<()> {
        let uuid = ArchiveUuid::from_bytes([0xb; 16]);
        let archives: Vec<(ArchiveId, ArchiveUuid, u64, i64)> =
            into_query_order(vec![ArchiveToQuery {
                id: ArchiveId::new(3),
                uuid,
                num_uncompressed_bytes: 7,
                begin_timestamp_millisecs: -5,
                end_timestamp_millisecs: 9,
            }])?
            .into_iter()
            .map(|archive| {
                (
                    archive.id,
                    archive.uuid,
                    archive.num_uncompressed_bytes,
                    archive.end_timestamp_millisecs,
                )
            })
            .collect();
        assert_eq!(archives, [(ArchiveId::new(3), uuid, 7, 9)]);
        Ok(())
    }

    #[test]
    fn into_query_order_rejects_a_begin_after_the_end_as_corrupted_db_state() {
        let result = into_query_order(vec![
            ArchiveToQuery {
                id: ArchiveId::new(1),
                end_timestamp_millisecs: 10,
                ..BASE_ARCHIVE_TO_QUERY
            },
            ArchiveToQuery {
                id: ArchiveId::new(2),
                begin_timestamp_millisecs: 1,
                ..BASE_ARCHIVE_TO_QUERY
            },
        ]);
        assert!(
            is_invalid_stored_timestamp_range(&result, ArchiveId::new(2), 1, 0),
            "unexpected result: {result:?}"
        );
    }

    #[test]
    fn archive_for_view_try_from_keeps_the_row_fields() -> anyhow::Result<()> {
        let archive = ArchiveForView::try_from(ArchiveForViewRow {
            begin_timestamp_millisecs: -1,
            end_timestamp_millisecs: 1,
            ..BASE_VIEW_ROW
        })?;
        assert_eq!(archive.id, BASE_VIEW_ROW.id);
        assert_eq!(archive.dataset_id, BASE_VIEW_ROW.dataset_id);
        assert_eq!(archive.uuid, BASE_VIEW_ROW.uuid);
        assert_eq!(archive.timestamp_range, ArchiveTimestampRange::new(-1, 1)?);
        Ok(())
    }

    #[test]
    fn archive_for_view_try_from_rejects_a_begin_after_the_end_as_corrupted_db_state() {
        let result = ArchiveForView::try_from(ArchiveForViewRow {
            begin_timestamp_millisecs: 1,
            end_timestamp_millisecs: 0,
            ..BASE_VIEW_ROW
        });
        assert!(
            is_invalid_stored_timestamp_range(&result, BASE_VIEW_ROW.id, 1, 0),
            "unexpected result: {result:?}"
        );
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
        let row = |id: u64, uuid| ArchiveIdAndUuid {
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
