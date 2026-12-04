//! The implementation of [`DatasetLookup`].

use std::collections::HashMap;
use std::num::NonZeroU32;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use sqlx::MySql;

use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::error::Error;
use crate::operations::DatasetLookup;
use crate::types::Dataset;

#[async_trait]
impl<HandleType: ClpDbHandle> DatasetLookup for HandleType {
    async fn get_datasets(&mut self) -> Result<Vec<Dataset>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "SELECT {DATASET_COLUMNS} FROM `{}` WHERE `is_deleted` = FALSE ORDER BY `name`",
            tables.datasets()
        );
        Ok(sqlx::query_as::<_, Row>(&query)
            .fetch_all(connection)
            .await?
            .into_iter()
            .map(Dataset::try_from)
            .collect::<Result<_, _>>()?)
    }

    async fn get_dataset_by_name(&mut self, name: &DatasetName) -> Result<Option<Dataset>, Error> {
        let ClpDbHandleParts { tables, connection } = self.parts();
        let query = format!(
            "SELECT {DATASET_COLUMNS} FROM `{}` WHERE `name` = ? AND `is_deleted` = FALSE",
            tables.datasets()
        );
        Ok(sqlx::query_as::<_, Row>(&query)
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
                "SELECT `id`, `name` FROM `{}` WHERE `is_deleted` = FALSE AND `name` IN (",
                tables.datasets()
            ));
            let mut separated_names = query_builder.separated(", ");
            for name in batch {
                separated_names.push_bind(name);
            }
            query_builder.push(")");
            let rows = query_builder
                .build_query_as::<IdRow>()
                .fetch_all(&mut *connection)
                .await?;
            for row in rows {
                ids.insert(dataset_name(row.name)?, row.id);
            }
        }
        Ok(ids)
    }
}

/// The columns that [`Row`] projects, in a `SELECT` list.
// TODO: Generate the `SELECT` lists of `Row` and `IdRow` with a `SelectList` derive, which will be
// added in its own PR, and remove this constant.
const DATASET_COLUMNS: &str = "`id`, `name`, `archive_storage_path`, `retention_period_minutes`";

/// The columns of a `clp_datasets` row that describe a dataset.
#[derive(sqlx::FromRow)]
struct Row {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    name: String,
    #[sqlx(try_from = "Vec<u8>")]
    archive_storage_path: String,
    retention_period_minutes: Option<u32>,
}

impl TryFrom<Row> for Dataset {
    type Error = Error;

    fn try_from(row: Row) -> Result<Self, Self::Error> {
        use clp_rust_utils::dataset::DatasetConfig;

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
#[derive(sqlx::FromRow)]
struct IdRow {
    id: DatasetId,
    #[sqlx(try_from = "Vec<u8>")]
    name: String,
}

/// An error returned when a stored retention period is zero.
#[derive(Debug, thiserror::Error)]
#[error("the stored retention period is zero")]
struct ZeroRetentionPeriodError;

/// Validates a stored dataset name.
///
/// # Returns
///
/// The validated dataset name on success.
///
/// # Errors
///
/// Returns an error if:
///
/// * [`Error::CorruptedDbState`] if [`DatasetName::try_from`] rejects the name.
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
/// Returns an error if:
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

    use clp_rust_utils::dataset::ParseDatasetNameError;

    use super::ZeroRetentionPeriodError;
    use super::dataset_name;
    use super::retention_period_minutes;
    use crate::error::Error;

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
