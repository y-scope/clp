//! The commit worker that publishes a compression job's archives to the shared clp-s metadata
//! tables.

use std::num::NonZeroU32;

use anyhow::Context;
use clp_db::ArchiveManagement;
use clp_db::ArchiveTimestampRange;
use clp_db::ClpDbClient;
use clp_db::DatasetLocking;
use clp_db::NewArchive;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::task_io::compression::ArchiveMetadata;
use spider_core::types::id::JobId;
use tokio::sync::OnceCell;

use crate::common::spider_task_executor_config;
use crate::task::compression::commit::LockedCompressionJob;
use crate::task::compression::commit::lock_compression_job;
use crate::task::compression::commit::mark_job_succeeded;
use crate::task::utils::db_credentials_from_env;

/// Publishes a compression job's archives into the existing dataset `dataset_id` and marks the job
/// succeeded.
///
/// Inserts the archives together with the job's final sizes, completed task count, and duration in
/// one transaction, which keeps the dataset from being marked as deleted until it ends. A no-op if
/// the job is already committed.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the archives' total uncompressed or compressed size exceeds [`i64::MAX`].
///
/// ## Forwarded from calls
///
/// * [`new_archive`]'s errors.
/// * [`clp_db_client`]'s errors.
/// * [`ClpDbClient::begin`]'s errors.
/// * [`lock_compression_job`]'s errors.
/// * [`DatasetLocking::lock_dataset`]'s errors, including [`clp_db::Error::DatasetNotFound`] and
///   [`clp_db::Error::DatasetDeleted`].
/// * [`ArchiveManagement::insert_archives`]'s errors.
/// * [`mark_job_succeeded`]'s errors.
/// * [`clp_db::ClpDbTransaction::commit`]'s errors.
pub(in crate::task::compression) async fn commit(
    spider_job_id: JobId,
    dataset_id: DatasetId,
    archives: &[ArchiveMetadata],
) -> anyhow::Result<()> {
    tracing::info!("CLP compression commit task started for Spider job {spider_job_id}.");
    let archives = archives
        .iter()
        .map(new_archive)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let total_uncompressed_size = total_size(
        archives
            .iter()
            .map(|archive| archive.num_uncompressed_bytes),
    )
    .ok_or_else(|| anyhow::anyhow!("the archives' total uncompressed size overflows"))?;
    let total_compressed_size =
        total_size(archives.iter().map(|archive| archive.num_compressed_bytes))
            .ok_or_else(|| anyhow::anyhow!("the archives' total compressed size overflows"))?;

    let mut transaction = clp_db_client()
        .await?
        .begin()
        .await
        .context("failed to begin the commit transaction")?;
    let id = match lock_compression_job(transaction.sqlx_transaction(), spider_job_id).await? {
        LockedCompressionJob::Running { id } => id,
        LockedCompressionJob::Succeeded { id } => {
            tracing::info!(
                "CLP compression job {id} of Spider job {spider_job_id} is already committed; \
                 nothing to do."
            );
            return Ok(());
        }
    };
    transaction
        .lock_dataset(dataset_id)
        .await
        .with_context(|| format!("failed to lock dataset {dataset_id}"))?;
    transaction
        .insert_archives(dataset_id, id, &archives)
        .await
        .with_context(|| format!("failed to insert the archives into dataset {dataset_id}"))?;
    mark_job_succeeded(
        transaction.sqlx_transaction(),
        id,
        total_uncompressed_size,
        total_compressed_size,
    )
    .await?;

    transaction
        .commit()
        .await
        .context("failed to commit the transaction")?;
    tracing::info!(
        "CLP compression commit task completed successfully: committed {} archives of CLP \
         compression job {id}.",
        archives.len()
    );
    Ok(())
}

/// Process-wide CLP database client, connected by [`clp_db_client`] on first use.
static CLP_DB_CLIENT: OnceCell<ClpDbClient> = OnceCell::const_new();

/// # Returns
///
/// The process-wide [`ClpDbClient`], connecting it on first use, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`db_credentials_from_env`]'s errors.
/// * [`ClpDbClient::connect`]'s errors.
/// * [`OnceCell::get_or_try_init`]'s errors, which are the errors above on first use.
async fn clp_db_client() -> anyhow::Result<&'static ClpDbClient> {
    // A Spider task executor runs one task at a time.
    const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

    CLP_DB_CLIENT
        .get_or_try_init(|| async {
            let credentials = db_credentials_from_env()?;
            ClpDbClient::connect(
                &spider_task_executor_config().database,
                &credentials,
                MAX_NUM_DB_CONNECTIONS,
            )
            .await
            .context("failed to connect to the CLP database")
        })
        .await
}

/// Converts the metadata that clp-s reports for an archive into the archive to insert.
///
/// # Returns
///
/// The archive to insert on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`str::parse`]'s errors, if the archive's UUID isn't a valid UUID.
/// * [`ArchiveTimestampRange::new`]'s errors.
/// * [`u64::try_from`]'s errors, if a size is negative.
fn new_archive(archive: &ArchiveMetadata) -> anyhow::Result<NewArchive> {
    let uuid = archive.uuid;
    Ok(NewArchive {
        uuid: uuid
            .to_string()
            .parse::<ArchiveUuid>()
            .with_context(|| format!("archive {uuid} has an invalid UUID"))?,
        timestamp_range: ArchiveTimestampRange::new(archive.begin_timestamp, archive.end_timestamp)
            .with_context(|| format!("archive {uuid} has an invalid timestamp range"))?,
        num_uncompressed_bytes: u64::try_from(archive.uncompressed_size).with_context(|| {
            format!(
                "archive {uuid} has a negative uncompressed size {}",
                archive.uncompressed_size
            )
        })?,
        num_compressed_bytes: u64::try_from(archive.size).with_context(|| {
            format!(
                "archive {uuid} has a negative compressed size {}",
                archive.size
            )
        })?,
    })
}

/// # Returns
///
/// The sum of `sizes`, or `None` if it exceeds [`i64::MAX`].
fn total_size(sizes: impl IntoIterator<Item = u64>) -> Option<i64> {
    let total = sizes.into_iter().try_fold(0_u64, u64::checked_add)?;
    i64::try_from(total).ok()
}

#[cfg(test)]
mod tests {
    //! Validation and totals of the archive metadata that clp-s reports, before it's committed.

    use std::num::TryFromIntError;

    use clp_db::ArchiveTimestampRange;
    use clp_db::InvalidArchiveTimestampRangeError;
    use clp_rust_utils::archive::ArchiveUuid;
    use clp_rust_utils::task_io::compression::ArchiveMetadata;

    use super::new_archive;
    use super::total_size;

    const UUID: &str = "00000000-0000-0000-0000-000000000001";

    fn base_archive() -> ArchiveMetadata {
        ArchiveMetadata {
            uuid: UUID.parse().expect("test archive UUID should be valid"),
            begin_timestamp: 1,
            end_timestamp: 2,
            size: 10,
            uncompressed_size: 100,
        }
    }

    #[test]
    fn new_archive_converts_valid_metadata() -> anyhow::Result<()> {
        for (begin_timestamp, end_timestamp, uncompressed_size, size) in [
            (1, 2, 100, 10),
            (5, 5, 0, 0),
            (-5, -1, i64::MAX, i64::MAX),
            (i64::MIN, i64::MAX, 1, 1),
        ] {
            let archive = new_archive(&ArchiveMetadata {
                begin_timestamp,
                end_timestamp,
                size,
                uncompressed_size,
                ..base_archive()
            })?;
            assert_eq!(archive.uuid, UUID.parse::<ArchiveUuid>()?);
            assert_eq!(
                archive.timestamp_range,
                ArchiveTimestampRange::new(begin_timestamp, end_timestamp)?
            );
            assert_eq!(
                archive.num_uncompressed_bytes,
                uncompressed_size.cast_unsigned()
            );
            assert_eq!(archive.num_compressed_bytes, size.cast_unsigned());
        }
        Ok(())
    }

    #[test]
    fn new_archive_rejects_a_begin_timestamp_after_the_end_timestamp() {
        let error = new_archive(&ArchiveMetadata {
            begin_timestamp: 2,
            end_timestamp: 1,
            ..base_archive()
        })
        .expect_err("an invalid timestamp range must be rejected");
        assert_eq!(
            error.to_string(),
            format!("archive {UUID} has an invalid timestamp range")
        );
        assert_eq!(
            error.downcast_ref::<InvalidArchiveTimestampRangeError>(),
            Some(&ArchiveTimestampRange::new(2, 1).expect_err("the test range should be invalid"))
        );
    }

    #[test]
    fn new_archive_rejects_negative_sizes() {
        for (uncompressed_size, size, message) in [
            (
                -1,
                10,
                format!("archive {UUID} has a negative uncompressed size -1"),
            ),
            (
                i64::MIN,
                10,
                format!(
                    "archive {UUID} has a negative uncompressed size {}",
                    i64::MIN
                ),
            ),
            (
                100,
                -1,
                format!("archive {UUID} has a negative compressed size -1"),
            ),
            (
                -1,
                -1,
                format!("archive {UUID} has a negative uncompressed size -1"),
            ),
        ] {
            let error = new_archive(&ArchiveMetadata {
                size,
                uncompressed_size,
                ..base_archive()
            })
            .expect_err("a negative size must be rejected");
            assert_eq!(error.to_string(), message);
            assert!(error.downcast_ref::<TryFromIntError>().is_some());
        }
    }

    #[test]
    fn total_size_sums_sizes_unless_the_sum_exceeds_i64_max() {
        let i64_max = i64::MAX.cast_unsigned();
        for (sizes, total) in [
            (vec![], Some(0)),
            (vec![1, 2, 3], Some(6)),
            (vec![i64_max], Some(i64::MAX)),
            (vec![i64_max - 1, 1], Some(i64::MAX)),
            (vec![i64_max, 1], None),
            (vec![i64_max + 1], None),
            (vec![u64::MAX, 1], None),
        ] {
            assert_eq!(total_size(sizes.iter().copied()), total, "sizes: {sizes:?}");
        }
    }
}
