//! The implementation of [`DatasetLookup`].

use std::collections::HashMap;
use std::num::NonZeroU32;

use async_trait::async_trait;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;

use crate::client::ClpDbHandle;
use crate::client::ClpDbHandleParts;
use crate::error::Error;
use crate::operations::DatasetLookup;
use crate::types::Dataset;

/// The columns that [`Row`] projects, in a `SELECT` list.
const DATASET_COLUMNS: &str = "`id`, `name`, `archive_storage_path`, `retention_period_minutes`";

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
            .map(Dataset::from)
            .collect())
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
            .map(Dataset::from))
    }

    async fn get_dataset_ids_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error> {
        use sqlx::MySql;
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
                .build_query_as::<(DatasetId, DatasetName)>()
                .fetch_all(&mut *connection)
                .await?;
            ids.extend(rows.into_iter().map(|(id, name)| (name, id)));
        }
        Ok(ids)
    }
}

/// The columns of a `clp_datasets` row that describe a dataset.
#[derive(sqlx::FromRow)]
struct Row {
    id: DatasetId,
    name: DatasetName,
    #[sqlx(try_from = "Vec<u8>")]
    archive_storage_path: String,
    #[sqlx(try_from = "Option<u32>")]
    retention_period_minutes: RetentionPeriodColumn,
}

impl From<Row> for Dataset {
    fn from(row: Row) -> Self {
        use clp_rust_utils::dataset::DatasetConfig;

        Self {
            id: row.id,
            name: row.name,
            config: DatasetConfig {
                archive_storage_path: row.archive_storage_path,
                retention_period_minutes: row.retention_period_minutes.minutes,
            },
        }
    }
}

/// A stored `retention_period_minutes` value, which is positive if set.
struct RetentionPeriodColumn {
    minutes: Option<NonZeroU32>,
}

impl TryFrom<Option<u32>> for RetentionPeriodColumn {
    type Error = ZeroRetentionPeriodError;

    fn try_from(value: Option<u32>) -> Result<Self, Self::Error> {
        let minutes = value
            .map(|minutes| NonZeroU32::new(minutes).ok_or(ZeroRetentionPeriodError))
            .transpose()?;
        Ok(Self { minutes })
    }
}

/// An error returned when a stored retention period is zero.
#[derive(Debug, thiserror::Error)]
#[error("the stored retention period is zero")]
struct ZeroRetentionPeriodError;

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::RetentionPeriodColumn;
    use super::ZeroRetentionPeriodError;

    #[test]
    fn retention_period_column_keeps_a_missing_or_positive_value() -> anyhow::Result<()> {
        assert_eq!(RetentionPeriodColumn::try_from(None)?.minutes, None);
        assert_eq!(
            RetentionPeriodColumn::try_from(Some(60))?.minutes,
            Some(NonZeroU32::new(60).expect("60 is non-zero"))
        );
        Ok(())
    }

    #[test]
    fn retention_period_column_rejects_zero() {
        let result = RetentionPeriodColumn::try_from(Some(0)).map(|column| column.minutes);
        assert!(
            matches!(result, Err(ZeroRetentionPeriodError)),
            "unexpected result: {result:?}"
        );
    }
}
