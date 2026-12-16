//! The commit worker that publishes a compression job's archives to CLP's metadata store.

use anyhow::Context;
use clp_db::ArchiveManagement;
use clp_db::DatasetLocking;
use clp_rust_utils::archive::NewArchive;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::job_config::COMPRESSION_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::CompressionJobStatus;
use clp_rust_utils::task_io::compression::CompressionTaskOutput;
use const_format::formatcp;
use spider_core::types::id::JobId;

use crate::common::clp_db_client;

/// Publishes a compression job's archives into the existing dataset `dataset_id` and marks the job
/// succeeded.
///
/// Inserts the archives together with the job's final sizes and duration in one transaction, which
/// keeps the dataset from being marked as deleted until it ends. A no-op if the job is already
/// committed.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`total_size`]'s errors, which stand for its `None` case: the total uncompressed or compressed
///   size of `archives` exceeds `i64::MAX`.
/// * [`clp_db_client`]'s errors.
/// * [`clp_db::ClpDbClient::begin`]'s errors.
/// * [`lock_compression_job`]'s errors.
/// * [`DatasetLocking::lock_dataset`]'s errors, including [`clp_db::Error::DatasetNotFound`] and
///   [`clp_db::Error::DatasetDeleted`].
/// * [`ArchiveManagement::insert_archives`]'s errors.
/// * [`mark_job_succeeded`]'s errors.
/// * [`clp_db::ClpDbTransaction::commit`]'s errors.
pub(super) async fn commit_to_archive_tables_and_succeed_compression_job(
    spider_job_id: JobId,
    dataset_id: DatasetId,
    archives: &[NewArchive],
) -> anyhow::Result<()> {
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

    let mut tx = clp_db_client()
        .await?
        .begin()
        .await
        .context("failed to begin the commit transaction")?;
    let id = match lock_compression_job(tx.sqlx_transaction(), spider_job_id).await? {
        LockedCompressionJob::Running { id } => id,
        LockedCompressionJob::Succeeded { id } => {
            tracing::info!(
                job_id = id,
                spider_job_id = spider_job_id.get(),
                "CLP compression job already committed; nothing to do."
            );
            return Ok(());
        }
    };
    tx.lock_dataset(dataset_id)
        .await
        .with_context(|| format!("failed to lock dataset {dataset_id}"))?;
    tx.insert_archives(dataset_id, id, archives)
        .await
        .with_context(|| format!("failed to insert the archives into dataset {dataset_id}"))?;
    mark_job_succeeded(
        tx.sqlx_transaction(),
        id,
        total_uncompressed_size,
        total_compressed_size,
    )
    .await?;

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
        if output.dataset_id != combined.dataset_id {
            anyhow::bail!("compression task outputs belong to more than one dataset");
        }
        combined.archives.extend(output.archives);
    }
    Ok(combined)
}

/// A CLP compression job that [`lock_compression_job`] locked, in a status that a commit accepts.
#[derive(Debug, Eq, PartialEq)]
enum LockedCompressionJob {
    /// The job is [`CompressionJobStatus::Running`], so its archives can be committed.
    Running { id: CompressionJobId },

    /// The job is [`CompressionJobStatus::Succeeded`]: its archives are already committed.
    Succeeded { id: CompressionJobId },
}

impl LockedCompressionJob {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The locked job `id` with `status` on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if `status` is neither [`CompressionJobStatus::Running`] nor
    ///   [`CompressionJobStatus::Succeeded`].
    fn new(id: CompressionJobId, status: CompressionJobStatus) -> anyhow::Result<Self> {
        match status {
            CompressionJobStatus::Running => Ok(Self::Running { id }),
            CompressionJobStatus::Succeeded => Ok(Self::Succeeded { id }),
            CompressionJobStatus::Pending | CompressionJobStatus::Failed => {
                anyhow::bail!("CLP compression job {id} is no longer running; refusing to commit")
            }
        }
    }
}

/// Locks the CLP compression job of `spider_job_id` until `tx` ends.
///
/// # Returns
///
/// The locked job on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if no CLP compression job exists for `spider_job_id`.
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::QueryAs::fetch_optional`]'s errors.
/// * [`LockedCompressionJob::new`]'s errors.
async fn lock_compression_job(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    spider_job_id: JobId,
) -> anyhow::Result<LockedCompressionJob> {
    const QUERY: &str = formatcp!(
        "SELECT id, status FROM {COMPRESSION_JOBS_TABLE_NAME} WHERE spider_id = ? FOR UPDATE"
    );

    let job: Option<(CompressionJobId, CompressionJobStatus)> = sqlx::query_as(QUERY)
        .bind(spider_job_id.get())
        .fetch_optional(&mut **tx)
        .await
        .context("failed to look up the CLP compression job")?;
    let Some((id, status)) = job else {
        anyhow::bail!(
            "no CLP compression job found for spider job {}",
            spider_job_id.get()
        );
    };
    LockedCompressionJob::new(id, status)
}

/// Marks a running compression job succeeded with its final sizes and duration.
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
    //! Validation of the compression task outputs and the compression job statuses accepted for
    //! commit, and the archive size totals.

    use clp_rust_utils::archive::ArchiveTimestampRange;
    use clp_rust_utils::archive::NewArchive;
    use clp_rust_utils::dataset::DatasetId;
    use clp_rust_utils::job_config::CompressionJobId;
    use clp_rust_utils::job_config::CompressionJobStatus;
    use clp_rust_utils::task_io::compression::CompressionTaskOutput;

    use super::LockedCompressionJob;
    use super::combine_outputs;
    use super::total_size;

    #[test]
    fn locked_compression_job_accepts_only_running_and_succeeded_jobs() -> anyhow::Result<()> {
        const ID: CompressionJobId = 7;

        assert_eq!(
            LockedCompressionJob::new(ID, CompressionJobStatus::Running)?,
            LockedCompressionJob::Running { id: ID }
        );
        assert_eq!(
            LockedCompressionJob::new(ID, CompressionJobStatus::Succeeded)?,
            LockedCompressionJob::Succeeded { id: ID }
        );
        for status in [CompressionJobStatus::Pending, CompressionJobStatus::Failed] {
            let error = LockedCompressionJob::new(ID, status)
                .expect_err("a job that isn't running or succeeded must not be committed");
            assert_eq!(
                error.to_string(),
                format!("CLP compression job {ID} is no longer running; refusing to commit")
            );
        }
        Ok(())
    }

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
            num_log_events: 5,
        };
        let error = combine_outputs(vec![
            CompressionTaskOutput {
                dataset_id: DatasetId::new(1),
                archives: vec![archive.clone()],
            },
            CompressionTaskOutput {
                dataset_id: DatasetId::new(2),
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
}
