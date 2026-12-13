//! The commit worker that publishes a compression job's archives to CLP's metadata store.

use anyhow::Context;
use clp_rust_utils::archive::NewArchive;
use clp_rust_utils::database::mysql::create_clp_db_mysql_pool;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::COMPRESSION_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::CompressionJobStatus;
use clp_rust_utils::task_io::compression::CompressionTaskOutput;
use const_format::formatcp;
use spider_core::types::id::JobId;

use crate::common::clp_home;
use crate::common::spider_task_executor_config;
use crate::task::utils::db_credentials_from_env;

/// Publishes a compression job's archives and marks it succeeded.
///
/// Registers the dataset and archives together with the job's final sizes, completed task count,
/// and duration in one transaction. A no-op if the job is already
/// [`CompressionJobStatus::Succeeded`].
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if no CLP compression job exists for `spider_job_id`, or its status is
///   neither [`CompressionJobStatus::Running`] nor [`CompressionJobStatus::Succeeded`].
///
/// ## Forwarded from calls
///
/// * [`total_size`]'s errors, which stand for its `None` case: the total uncompressed or compressed
///   size of `archives` exceeds `i64::MAX`.
/// * [`db_credentials_from_env`]'s errors.
/// * [`create_clp_db_mysql_pool`]'s errors.
/// * [`sqlx::Pool::begin`]'s errors.
/// * [`sqlx::query::QueryAs::fetch_optional`]'s errors.
/// * [`register_dataset`]'s errors.
/// * [`insert_archives`]'s errors.
/// * [`mark_job_succeeded`]'s errors.
/// * [`sqlx::Transaction::commit`]'s errors.
pub(super) async fn commit(
    spider_job_id: JobId,
    dataset: &DatasetName,
    archives: Vec<NewArchive>,
) -> anyhow::Result<()> {
    const QUERY: &str = formatcp!(
        "SELECT id, status FROM {COMPRESSION_JOBS_TABLE_NAME} WHERE spider_id = ? FOR UPDATE"
    );

    tracing::info!(
        spider_job_id = spider_job_id.get(),
        "CLP compression commit task started."
    );
    let total_uncompressed_size = total_size(
        archives
            .iter()
            .map(|archive| archive.num_uncompressed_bytes),
    )
    .context("the total uncompressed size of the archives exceeds i64::MAX")?;
    let total_compressed_size =
        total_size(archives.iter().map(|archive| archive.num_compressed_bytes))
            .context("the total compressed size of the archives exceeds i64::MAX")?;

    let config = spider_task_executor_config();
    // The dataset is interpolated into the table name (it cannot be bound). This is safe from SQL
    // injection because a `DatasetName` only contains underscores, letters, and numbers.
    let archives_table = config.database.archives_table_name(dataset);

    let pool = create_clp_db_mysql_pool(&config.database, &db_credentials_from_env()?, 1)
        .await
        .context("failed to create the CLP DB connection pool")?;
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin the commit transaction")?;

    let job: Option<(CompressionJobId, CompressionJobStatus)> = sqlx::query_as(QUERY)
        .bind(spider_job_id.get())
        .fetch_optional(&mut *tx)
        .await
        .context("failed to look up the CLP compression job")?;
    let Some((id, status)) = job else {
        anyhow::bail!(
            "no CLP compression job found for spider job {}",
            spider_job_id.get()
        );
    };
    if status == CompressionJobStatus::Succeeded {
        tracing::info!(
            job_id = id,
            spider_job_id = spider_job_id.get(),
            "CLP compression job already committed; nothing to do."
        );
        return Ok(());
    }
    if status != CompressionJobStatus::Running {
        anyhow::bail!("CLP compression job {id} is no longer running; refusing to commit");
    }

    register_dataset(&mut tx, config, dataset).await?;
    insert_archives(&mut tx, &archives_table, &archives).await?;
    mark_job_succeeded(&mut tx, id, total_uncompressed_size, total_compressed_size).await?;

    tx.commit()
        .await
        .context("failed to commit the transaction")?;
    tracing::info!(
        job_id = id,
        num_archives = archives.len(),
        "CLP compression commit task completed successfully."
    );
    Ok(())
}

/// Combines compression outputs belonging to one dataset.
///
/// # Returns
///
/// The combined output on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if outputs are missing or belong to different datasets.
pub(super) fn combine_outputs(
    outputs: Vec<CompressionTaskOutput>,
) -> anyhow::Result<CompressionTaskOutput> {
    let mut outputs = outputs.into_iter();
    let mut combined = outputs
        .next()
        .ok_or_else(|| anyhow::anyhow!("commit received no compression task outputs"))?;
    for output in outputs {
        if output.dataset != combined.dataset {
            anyhow::bail!("compression task outputs belong to more than one dataset");
        }
        combined.archives.extend(output.archives);
    }
    Ok(combined)
}

/// The values of an archive's row in a dataset's archives table.
struct ArchiveRow {
    id: String,
    begin_timestamp: i64,
    end_timestamp: i64,
    uncompressed_size: i64,
    size: i64,
}

impl TryFrom<&NewArchive> for ArchiveRow {
    type Error = anyhow::Error;

    fn try_from(archive: &NewArchive) -> anyhow::Result<Self> {
        let uuid = archive.uuid;
        let uncompressed_size = i64::try_from(archive.num_uncompressed_bytes)
            .with_context(|| format!("the uncompressed size of archive {uuid} exceeds i64::MAX"))?;
        let size = i64::try_from(archive.num_compressed_bytes)
            .with_context(|| format!("the compressed size of archive {uuid} exceeds i64::MAX"))?;
        Ok(Self {
            id: uuid.to_string(),
            begin_timestamp: archive.timestamp_range.begin_timestamp_millisecs(),
            end_timestamp: archive.timestamp_range.end_timestamp_millisecs(),
            uncompressed_size,
            size,
        })
    }
}

/// Idempotently registers `dataset` in the `datasets` table, recording its archive storage
/// directory.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::Query::execute`]'s errors.
async fn register_dataset(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    config: &clp_rust_utils::clp_config::package::config::SpiderTaskExecutorConfig,
    dataset: &DatasetName,
) -> anyhow::Result<()> {
    let datasets_table = config.database.datasets_table_name();
    let archive_storage_directory = config.dataset_archive_storage_directory(clp_home(), dataset);
    sqlx::query(&format!(
        "INSERT INTO `{datasets_table}` (name, archive_storage_directory) VALUES (?, ?) ON \
         DUPLICATE KEY UPDATE archive_storage_directory = VALUES(archive_storage_directory)"
    ))
    .bind(dataset)
    .bind(&archive_storage_directory)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("failed to register dataset in `{datasets_table}`"))?;
    Ok(())
}

/// Inserts every archive's metadata into `archives_table`.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ArchiveRow::try_from`]'s errors.
/// * [`sqlx::query::Query::execute`]'s errors.
async fn insert_archives(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    archives_table: &str,
    archives: &[NewArchive],
) -> anyhow::Result<()> {
    let archive_rows = archives
        .iter()
        .map(ArchiveRow::try_from)
        .collect::<anyhow::Result<Vec<_>>>()?;
    for archive_rows in archive_rows.chunks(1000) {
        let mut builder = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
            "INSERT INTO `{archives_table}` (id, begin_timestamp, end_timestamp, \
             uncompressed_size, size, creator_id, creation_ix) "
        ));
        builder.push_values(archive_rows, |mut row, archive_row| {
            // NOTE: clp-s does not set `creator_id` or `creation_ix`.
            row.push_bind(&archive_row.id)
                .push_bind(archive_row.begin_timestamp)
                .push_bind(archive_row.end_timestamp)
                .push_bind(archive_row.uncompressed_size)
                .push_bind(archive_row.size)
                .push_bind("")
                .push_bind(0_i32);
        });
        builder
            .build()
            .execute(&mut **tx)
            .await
            .with_context(|| format!("failed to insert archives into `{archives_table}`"))?;
    }
    Ok(())
}

/// Marks a running compression job succeeded with its final sizes, completed task count, and
/// duration.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the update does not affect exactly one running job.
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::Query::execute`]'s errors.
async fn mark_job_succeeded(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    id: CompressionJobId,
    total_uncompressed_size: i64,
    total_compressed_size: i64,
) -> anyhow::Result<()> {
    // NOTE: `duration` (seconds) is derived from the DB clock so it stays consistent with the DB's
    // time.
    const QUERY: &str = formatcp!(
        "UPDATE {COMPRESSION_JOBS_TABLE_NAME} SET status = ?, uncompressed_size = ?, \
         compressed_size = ?, duration = TIMESTAMPDIFF(MICROSECOND, start_time, \
         CURRENT_TIMESTAMP(3)) / 1000000 WHERE id = ? AND status = ?"
    );
    let query_result = sqlx::query(QUERY)
        .bind(CompressionJobStatus::Succeeded)
        .bind(total_uncompressed_size)
        .bind(total_compressed_size)
        .bind(id)
        .bind(CompressionJobStatus::Running)
        .execute(&mut **tx)
        .await
        .context("failed to mark the CLP compression job succeeded")?;

    if query_result.rows_affected() != 1 {
        anyhow::bail!(
            "failed to mark CLP compression job {} succeeded; expected 1 row to be updated, got {}",
            id,
            query_result.rows_affected()
        );
    }

    Ok(())
}

/// Sums archive sizes.
///
/// # Returns
///
/// The sum of `sizes`, or `None` if it exceeds `i64::MAX`.
fn total_size(sizes: impl IntoIterator<Item = u64>) -> Option<i64> {
    let total = sizes.into_iter().try_fold(0_u64, u64::checked_add)?;
    i64::try_from(total).ok()
}

#[cfg(test)]
mod tests {
    //! Validation of the compression task outputs accepted for commit, the archive size totals, and
    //! the archive rows written to a dataset's archives table.

    use clp_rust_utils::archive::ArchiveTimestampRange;
    use clp_rust_utils::archive::NewArchive;
    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::task_io::compression::CompressionTaskOutput;

    use super::ArchiveRow;
    use super::combine_outputs;
    use super::total_size;

    #[test]
    fn combine_outputs_rejects_missing_outputs() {
        let error = combine_outputs(vec![]).expect_err("missing task outputs must be rejected");
        assert!(error.to_string().contains("no compression task outputs"));
    }

    #[test]
    fn combine_outputs_rejects_mixed_datasets() {
        let archive = NewArchive {
            uuid: "00000000-0000-0000-0000-000000000001"
                .parse()
                .expect("test archive UUID should be valid"),
            timestamp_range: ArchiveTimestampRange::new(1, 2)
                .expect("test timestamp range should be valid"),
            num_uncompressed_bytes: 100,
            num_compressed_bytes: 10,
        };
        let error = combine_outputs(vec![
            CompressionTaskOutput {
                dataset: DatasetName::default(),
                archives: vec![archive.clone()],
            },
            CompressionTaskOutput {
                dataset: DatasetName::try_from("other".to_owned())
                    .expect("test dataset name should be valid"),
                archives: vec![archive],
            },
        ])
        .expect_err("task outputs from different datasets must not be committed together");
        assert!(error.to_string().contains("more than one dataset"));
    }

    #[test]
    fn total_size_sums_sizes_up_to_i64_max() {
        let i64_max = i64::MAX.cast_unsigned();
        assert_eq!(total_size([]), Some(0));
        assert_eq!(total_size([1, 2, 3]), Some(6));
        assert_eq!(total_size([i64_max - 1, 1]), Some(i64::MAX));
        assert_eq!(total_size([i64_max, 1]), None);
        assert_eq!(total_size([u64::MAX, 1]), None);
    }

    #[test]
    fn archive_row_converts_new_archive_with_text_uuid() -> anyhow::Result<()> {
        const UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";
        let archive = NewArchive {
            uuid: UUID.parse()?,
            timestamp_range: ArchiveTimestampRange::new(-1, 2)?,
            num_uncompressed_bytes: i64::MAX.cast_unsigned(),
            num_compressed_bytes: 10,
        };
        let row = ArchiveRow::try_from(&archive)?;
        assert_eq!(row.id, UUID);
        assert_eq!(row.begin_timestamp, -1);
        assert_eq!(row.end_timestamp, 2);
        assert_eq!(row.uncompressed_size, i64::MAX);
        assert_eq!(row.size, 10);

        for overflowing_archive in [
            NewArchive {
                num_uncompressed_bytes: i64::MAX.cast_unsigned() + 1,
                ..archive.clone()
            },
            NewArchive {
                num_compressed_bytes: u64::MAX,
                ..archive
            },
        ] {
            let error = ArchiveRow::try_from(&overflowing_archive)
                .err()
                .expect("a size above i64::MAX must be rejected");
            assert!(error.to_string().contains("exceeds i64::MAX"));
        }
        Ok(())
    }
}
