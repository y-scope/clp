//! The implementations of [`DatasetLookup`] and [`DatasetManagement`].

use std::collections::HashMap;
use std::num::NonZeroU32;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetConfig;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use sqlx::MySql;

use crate::SelectList;
use crate::client::ClpDbConnection;
use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::error::Error;
use crate::operations::DatasetLookup;
use crate::operations::DatasetManagement;
use crate::types::Dataset;
use crate::types::NewDataset;

#[async_trait]
impl<HandleType: ClpDbHandle> DatasetLookup for HandleType {
    async fn get_datasets(&mut self) -> Result<Vec<Dataset>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "SELECT {} FROM `{}` WHERE `is_deleted` = FALSE ORDER BY `name`",
            DatasetMetadata::SELECT_LIST,
            tables.datasets()
        );
        Ok(sqlx::query_as::<_, DatasetMetadata>(&query)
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
            DatasetMetadata::SELECT_LIST,
            tables.datasets()
        );
        Ok(sqlx::query_as::<_, DatasetMetadata>(&query)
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
        use sqlx::QueryBuilder;

        use crate::operations::MAX_BATCH_SIZE;

        let ClpDbHandleParts { tables, connection } = self.parts();
        let mut ids = HashMap::new();
        for batch in names.chunks(MAX_BATCH_SIZE) {
            let mut query_builder = QueryBuilder::<MySql>::new(format!(
                "SELECT {} FROM `{}` WHERE `is_deleted` = FALSE AND `name` IN (",
                DatasetIdAndName::SELECT_LIST,
                tables.datasets()
            ));
            let mut separated_names = query_builder.separated(", ");
            for name in batch {
                separated_names.push_bind(name);
            }
            query_builder.push(")");
            let ids_and_names = query_builder
                .build_query_as::<DatasetIdAndName>()
                .fetch_all(&mut *connection)
                .await?;
            for id_and_name in ids_and_names {
                ids.insert(dataset_name(id_and_name.name)?, id_and_name.id);
            }
        }
        Ok(ids)
    }
}

#[async_trait]
impl DatasetManagement for ClpDbConnection<'_> {
    async fn create_or_get_dataset(&mut self, dataset: &NewDataset) -> Result<DatasetId, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let select_query = format!(
            "SELECT {} FROM `{}` WHERE `name` = ?",
            ExistingDataset::SELECT_LIST,
            tables.datasets()
        );
        if let Some(existing) = sqlx::query_as::<_, ExistingDataset>(&select_query)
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

        let Some(existing) = sqlx::query_as::<_, ExistingDataset>(&select_query)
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

/// The columns of a `clp_datasets` row that describe a dataset.
#[derive(sqlx::FromRow, SelectList)]
struct DatasetMetadata {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    name: String,
    #[sqlx(try_from = "Vec<u8>")]
    archive_storage_path: String,
    retention_period_minutes: Option<u32>,
}

impl TryFrom<DatasetMetadata> for Dataset {
    type Error = Error;

    fn try_from(metadata: DatasetMetadata) -> Result<Self, Self::Error> {
        Ok(Self {
            id: metadata.id,
            name: dataset_name(metadata.name)?,
            config: DatasetConfig {
                archive_storage_path: metadata.archive_storage_path,
                retention_period_minutes: retention_period_minutes(
                    metadata.retention_period_minutes,
                )?,
            },
        })
    }
}

/// The ID and name columns of a `clp_datasets` row.
#[derive(sqlx::FromRow, SelectList)]
struct DatasetIdAndName {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    name: String,
}

/// The columns of a `clp_datasets` row, live or marked as deleted, that
/// [`DatasetManagement::create_or_get_dataset`] checks against the requested dataset.
#[derive(sqlx::FromRow, SelectList)]
struct ExistingDataset {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    archive_storage_path: String,
    retention_period_minutes: Option<u32>,
    is_deleted: bool,
}

impl ExistingDataset {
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

    use super::ExistingDataset;
    use super::ZeroRetentionPeriodError;
    use super::dataset_name;
    use super::retention_period_minutes;
    use crate::error::Error;

    #[test]
    fn into_matching_id_returns_the_id_if_the_settings_match() -> anyhow::Result<()> {
        const ARCHIVE_STORAGE_PATH: &str = "/archives";
        const RETENTION_PERIOD_MINUTES: Option<NonZeroU32> = NonZeroU32::new(60);

        let id = DatasetId::new(7);
        let existing = ExistingDataset {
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
        let existing = ExistingDataset {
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
            let existing = ExistingDataset {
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
