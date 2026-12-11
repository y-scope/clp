//! The implementations of [`DatasetLookup`], [`DatasetManagement`], and [`DatasetLocking`].

use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::num::NonZeroU32;

use async_trait::async_trait;
use clp_rust_utils::clp_config::package::config::MetadataTables;
use clp_rust_utils::dataset::DatasetConfig;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use sqlx::MySql;
use sqlx::MySqlConnection;
use sqlx::QueryBuilder;

use crate::SelectList;
use crate::client::ClpDbConnection;
use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::client::ClpDbTransaction;
use crate::error::Error;
use crate::operations::DatasetLocking;
use crate::operations::DatasetLookup;
use crate::operations::DatasetManagement;
use crate::operations::MAX_BATCH_SIZE;
use crate::types::Dataset;
use crate::types::NewDataset;

#[async_trait]
impl<HandleType: ClpDbHandle> DatasetLookup for HandleType {
    async fn get_datasets(&mut self) -> Result<Vec<Dataset>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "SELECT {} FROM `{}` WHERE `is_deleted` = FALSE ORDER BY `name`",
            DatasetRow::SELECT_LIST,
            tables.datasets()
        );
        Ok(sqlx::query_as::<_, DatasetRow>(&query)
            .fetch_all(connection)
            .await?
            .into_iter()
            .map(Dataset::try_from)
            .collect::<Result<_, _>>()?)
    }

    async fn get_dataset_by_name(&mut self, name: &DatasetName) -> Result<Option<Dataset>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "SELECT {} FROM `{}` WHERE `name` = ? AND `is_deleted` = FALSE",
            DatasetRow::SELECT_LIST,
            tables.datasets()
        );
        Ok(sqlx::query_as::<_, DatasetRow>(&query)
            .bind(name)
            .fetch_optional(connection)
            .await?
            .map(Dataset::try_from)
            .transpose()?)
    }

    async fn get_dataset_ids_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        get_dataset_ids_by_names(tables, connection, names).await
    }
}

#[async_trait]
impl DatasetManagement for ClpDbConnection<'_> {
    async fn create_or_get_dataset(&mut self, dataset: &NewDataset) -> Result<DatasetId, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let select_query = format!(
            "SELECT {} FROM `{}` WHERE `name` = ?",
            ExistingDatasetRow::SELECT_LIST,
            tables.datasets()
        );
        if let Some(existing) = sqlx::query_as::<_, ExistingDatasetRow>(&select_query)
            .bind(&dataset.name)
            .fetch_optional(&mut *connection)
            .await?
        {
            return existing.into_matching_id(&dataset.config);
        }

        let insert_query = format!(
            "INSERT INTO `{}` (`name`, `archive_storage_path`, `retention_period_minutes`) VALUES \
             (?, ?, ?)",
            tables.datasets()
        );
        let insert_error = match sqlx::query(&insert_query)
            .bind(&dataset.name)
            .bind(&dataset.config.archive_storage_path)
            .bind(dataset.config.retention_period_minutes.map(NonZeroU32::get))
            .execute(&mut *connection)
            .await
        {
            Ok(result) => {
                let raw_id = result.last_insert_id();
                return u16::try_from(raw_id).map(DatasetId::new).map_err(|_| {
                    Error::CorruptedDbState(Box::new(DatasetIdOverflowError { raw_id }))
                });
            }
            Err(e)
                if e.as_database_error()
                    .is_some_and(sqlx::error::DatabaseError::is_unique_violation) =>
            {
                e
            }
            Err(e) => return Err(e.into()),
        };

        let Some(existing) = sqlx::query_as::<_, ExistingDatasetRow>(&select_query)
            .bind(&dataset.name)
            .fetch_optional(&mut *connection)
            .await?
        else {
            return Err(insert_error.into());
        };
        existing.into_matching_id(&dataset.config)
    }

    async fn mark_dataset_deleted(&mut self, name: &DatasetName) -> Result<(), Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "UPDATE `{}` SET `is_deleted` = TRUE WHERE `name` = ?",
            tables.datasets()
        );
        let result = sqlx::query(&query).bind(name).execute(connection).await?;
        if result.rows_affected() == 0 {
            return Err(Error::DatasetNotFound);
        }
        Ok(())
    }
}

#[async_trait]
impl DatasetLocking for ClpDbTransaction<'_> {
    async fn lock_datasets_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut unique_names: Vec<&DatasetName> = names.iter().collect();
        unique_names.sort_unstable_by_key(|name| name.as_str());
        unique_names.dedup();

        // Resolved without a lock: under `REPEATABLE READ`, a locking read of a name that matches
        // no row locks the gap around it in `dataset_name`, which blocks inserting any dataset
        // whose name falls in the gap until the transaction ends.
        let mut ids = get_dataset_ids_by_names(tables, connection, &unique_names).await?;
        let mut sorted_ids: Vec<DatasetId> = ids.values().copied().collect();
        sorted_ids.sort_unstable();

        let mut locked_ids = HashSet::with_capacity(sorted_ids.len());
        for batch in sorted_ids.chunks(MAX_BATCH_SIZE) {
            // Shared locks block `mark_dataset_deleted` but not each other. Every ID is an existing
            // row's primary key, so the read takes record locks only; forcing the primary key keeps
            // the optimizer from scanning the table instead, which would next-key-lock every row
            // and the gap after the last. Locking in ascending ID order, across batches too, keeps
            // concurrent lockers and deletions from deadlocking. A locking read sees the latest
            // committed row, so `is_deleted` drops a dataset marked as deleted since the unlocked
            // read.
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT `id` FROM `{}` FORCE INDEX (PRIMARY) WHERE `is_deleted` = FALSE AND `id` \
                 IN (",
                tables.datasets()
            ));
            let mut separated_ids = query_builder.separated(", ");
            for id in batch {
                separated_ids.push_bind(*id);
            }
            query_builder.push(") ORDER BY `id` LOCK IN SHARE MODE");
            locked_ids.extend(
                query_builder
                    .build_query_scalar::<DatasetId>()
                    .fetch_all(&mut *connection)
                    .await?,
            );
        }
        ids.retain(|_, id| locked_ids.contains(id));
        Ok(ids)
    }

    async fn lock_dataset(&mut self, id: DatasetId) -> Result<(), Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        // A shared lock on the row blocks `mark_dataset_deleted` until the transaction ends, but
        // not other shared lockers. `LOCK IN SHARE MODE` rather than `FOR SHARE`, which MariaDB
        // doesn't accept.
        let query = format!(
            "SELECT `is_deleted` FROM `{}` WHERE `id` = ? LOCK IN SHARE MODE",
            tables.datasets()
        );
        let is_deleted = sqlx::query_scalar::<_, bool>(&query)
            .bind(id)
            .fetch_optional(connection)
            .await?
            .ok_or(Error::DatasetNotFound)?;
        if is_deleted {
            return Err(Error::DatasetDeleted);
        }
        Ok(())
    }
}

/// The columns of a `clp_datasets` row that describe a dataset.
#[derive(sqlx::FromRow, SelectList)]
struct DatasetRow {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    name: String,
    #[sqlx(try_from = "Vec<u8>")]
    archive_storage_path: String,
    retention_period_minutes: Option<u32>,
}

impl TryFrom<DatasetRow> for Dataset {
    type Error = Error;

    fn try_from(row: DatasetRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            name: dataset_name(row.name)?,
            config: DatasetConfig {
                archive_storage_path: row.archive_storage_path,
                retention_period_minutes: retention_period_minutes(row.retention_period_minutes)?,
            },
        })
    }
}

/// The ID and name columns of a `clp_datasets` row.
#[derive(sqlx::FromRow, SelectList)]
struct DatasetIdAndNameRow {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    name: String,
}

/// The columns of a `clp_datasets` row, live or marked as deleted, that
/// [`DatasetManagement::create_or_get_dataset`] checks against the requested dataset.
#[derive(sqlx::FromRow, SelectList)]
struct ExistingDatasetRow {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    archive_storage_path: String,
    retention_period_minutes: Option<u32>,
    is_deleted: bool,
}

impl ExistingDatasetRow {
    /// Checks the existing dataset against the requested settings.
    ///
    /// # Returns
    ///
    /// The ID of the existing dataset on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`Error::DatasetDeleted`] if the dataset is marked as deleted.
    /// * [`Error::DatasetConfigMismatch`] if the dataset's settings differ from `requested`.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`retention_period_minutes`]'s errors.
    fn into_matching_id(self, requested: &DatasetConfig) -> Result<DatasetId, Error> {
        if self.is_deleted {
            return Err(Error::DatasetDeleted);
        }
        let existing = DatasetConfig {
            archive_storage_path: self.archive_storage_path,
            retention_period_minutes: retention_period_minutes(self.retention_period_minutes)?,
        };
        if existing != *requested {
            return Err(Error::DatasetConfigMismatch { existing });
        }
        Ok(self.id)
    }
}

/// An error returned when a stored retention period is zero.
#[derive(Debug, thiserror::Error)]
#[error("the stored retention period is zero")]
struct ZeroRetentionPeriodError;

/// An error returned when the ID of a newly inserted dataset doesn't fit a [`DatasetId`].
#[derive(Debug, thiserror::Error)]
#[error("the new dataset's ID {raw_id} doesn't fit a `DatasetId`")]
struct DatasetIdOverflowError {
    raw_id: u64,
}

/// Resolves dataset names to the IDs of the live datasets, in batches of [`MAX_BATCH_SIZE`] names.
/// It takes no locks.
///
/// # Type Parameters
///
/// * `NameType` - The type of the names, owned or borrowed.
///
/// # Returns
///
/// The IDs of the live datasets among `names`, keyed by name, on success. Names that don't resolve
/// are absent.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
/// * [`dataset_name`]'s errors.
async fn get_dataset_ids_by_names<NameType: Borrow<DatasetName> + Sync>(
    tables: &MetadataTables,
    connection: &mut MySqlConnection,
    names: &[NameType],
) -> Result<HashMap<DatasetName, DatasetId>, Error> {
    let mut ids = HashMap::new();
    for batch in names.chunks(MAX_BATCH_SIZE) {
        let mut query_builder = QueryBuilder::<MySql>::new(format!(
            "SELECT {} FROM `{}` WHERE `is_deleted` = FALSE AND `name` IN (",
            DatasetIdAndNameRow::SELECT_LIST,
            tables.datasets()
        ));
        let mut separated_names = query_builder.separated(", ");
        for name in batch {
            separated_names.push_bind(name.borrow());
        }
        query_builder.push(")");
        let rows = query_builder
            .build_query_as::<DatasetIdAndNameRow>()
            .fetch_all(&mut *connection)
            .await?;
        for row in rows {
            ids.insert(dataset_name(row.name)?, row.id);
        }
    }
    Ok(ids)
}

/// Validates a stored dataset name.
///
/// # Returns
///
/// The validated dataset name on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatasetName::try_from`]'s errors, as [`Error::CorruptedDbState`].
fn dataset_name(stored: String) -> Result<DatasetName, Error> {
    DatasetName::try_from(stored).map_err(|e| Error::CorruptedDbState(Box::new(e)))
}

/// Validates a stored `retention_period_minutes` value.
///
/// # Returns
///
/// The retention period, or `None` if it's `NULL`, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`Error::CorruptedDbState`] if the retention period is zero.
fn retention_period_minutes(stored: Option<u32>) -> Result<Option<NonZeroU32>, Error> {
    stored
        .map(|minutes| {
            NonZeroU32::new(minutes)
                .ok_or_else(|| Error::CorruptedDbState(Box::new(ZeroRetentionPeriodError)))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use clp_rust_utils::dataset::DatasetConfig;
    use clp_rust_utils::dataset::DatasetId;
    use clp_rust_utils::dataset::ParseDatasetNameError;

    use super::ExistingDatasetRow;
    use super::ZeroRetentionPeriodError;
    use super::dataset_name;
    use super::retention_period_minutes;
    use crate::error::Error;

    #[test]
    fn into_matching_id_returns_the_id_if_the_settings_match() -> anyhow::Result<()> {
        const ARCHIVE_STORAGE_PATH: &str = "/archives";
        const RETENTION_PERIOD_MINUTES: Option<NonZeroU32> = NonZeroU32::new(60);

        let id = DatasetId::new(7);
        let existing = ExistingDatasetRow {
            id,
            archive_storage_path: ARCHIVE_STORAGE_PATH.to_owned(),
            retention_period_minutes: RETENTION_PERIOD_MINUTES.map(NonZeroU32::get),
            is_deleted: false,
        };
        let requested = DatasetConfig {
            archive_storage_path: ARCHIVE_STORAGE_PATH.to_owned(),
            retention_period_minutes: RETENTION_PERIOD_MINUTES,
        };
        assert_eq!(existing.into_matching_id(&requested)?, id);
        Ok(())
    }

    #[test]
    fn into_matching_id_rejects_a_dataset_marked_as_deleted() {
        let existing = ExistingDatasetRow {
            id: DatasetId::new(7),
            archive_storage_path: "/archives".to_owned(),
            retention_period_minutes: None,
            is_deleted: true,
        };
        let requested = DatasetConfig {
            archive_storage_path: "/other".to_owned(),
            retention_period_minutes: None,
        };
        let result = existing.into_matching_id(&requested);
        assert!(
            matches!(result, Err(Error::DatasetDeleted)),
            "unexpected result: {result:?}"
        );
    }

    #[test]
    fn into_matching_id_rejects_other_settings_with_the_existing_ones() {
        const EXISTING_ARCHIVE_STORAGE_PATH: &str = "/archives";
        const EXISTING_RETENTION_PERIOD_MINUTES: Option<NonZeroU32> = None;

        for (requested_path, requested_retention_period_minutes) in [
            ("/other", EXISTING_RETENTION_PERIOD_MINUTES),
            (EXISTING_ARCHIVE_STORAGE_PATH, NonZeroU32::new(60)),
        ] {
            let existing = ExistingDatasetRow {
                id: DatasetId::new(7),
                archive_storage_path: EXISTING_ARCHIVE_STORAGE_PATH.to_owned(),
                retention_period_minutes: EXISTING_RETENTION_PERIOD_MINUTES.map(NonZeroU32::get),
                is_deleted: false,
            };
            let requested = DatasetConfig {
                archive_storage_path: requested_path.to_owned(),
                retention_period_minutes: requested_retention_period_minutes,
            };
            let result = existing.into_matching_id(&requested);
            assert!(
                matches!(
                    &result,
                    Err(Error::DatasetConfigMismatch { existing: stored })
                        if *stored
                            == DatasetConfig {
                                archive_storage_path: EXISTING_ARCHIVE_STORAGE_PATH.to_owned(),
                                retention_period_minutes: EXISTING_RETENTION_PERIOD_MINUTES,
                            }
                ),
                "unexpected result for requested {requested:?}: {result:?}"
            );
        }
    }

    #[test]
    fn dataset_name_rejects_an_invalid_name_as_corrupted_db_state() {
        let result = dataset_name(String::new());
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source.downcast_ref::<ParseDatasetNameError>()
                        == Some(&ParseDatasetNameError::Empty)
            ),
            "unexpected result: {result:?}"
        );
    }

    #[test]
    fn retention_period_minutes_keeps_a_positive_value() -> anyhow::Result<()> {
        assert_eq!(retention_period_minutes(Some(60))?, NonZeroU32::new(60));
        Ok(())
    }

    #[test]
    fn retention_period_minutes_keeps_null_as_none() -> anyhow::Result<()> {
        assert_eq!(retention_period_minutes(None)?, None);
        Ok(())
    }

    #[test]
    fn retention_period_minutes_rejects_zero_as_corrupted_db_state() {
        let result = retention_period_minutes(Some(0));
        assert!(
            matches!(
                &result,
                Err(Error::CorruptedDbState(source))
                    if source.downcast_ref::<ZeroRetentionPeriodError>().is_some()
            ),
            "unexpected result: {result:?}"
        );
    }
}
