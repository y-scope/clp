//! Read-only metadata about the CLP package's datasets, archives, and jobs.

use chrono::DateTime;
use chrono::Utc;
use clp_db::ColumnType;
use clp_db::DatasetLookup;
use clp_db::MetadataStatistics;
use clp_db::SpaceSavings;
use clp_rust_utils::archive::ArchiveTimestampRange;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::COMPRESSION_JOBS_TABLE_NAME;
use clp_rust_utils::job_config::CompressionJobId;
use clp_rust_utils::job_config::CompressionJobStatus;
use clp_rust_utils::job_config::ingestion::INGESTED_S3_OBJECT_METADATA_TABLE_NAME;
use clp_rust_utils::job_config::ingestion::INGESTION_JOB_TABLE_NAME;
use clp_rust_utils::job_config::ingestion::JobId as IngestionJobId;
use clp_rust_utils::serde::ZstdMsgpack;
use serde::Deserialize;
use serde::Serialize;
use utoipa::ToSchema;

use crate::error::ClientError;
use crate::webui_client::WebuiClient;

/// The source fields displayed for an ingestion job.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct IngestionSource {
    pub bucket_name: String,
    pub key_prefix: String,
    #[serde(default)]
    #[schema(value_type = String, required = true)]
    pub dataset: DatasetName,
}

/// Display fields of the stored S3 ingestion config.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub enum IngestionDisplayConfig {
    S3Scanner(IngestionSource),
    SqsListener(IngestionSource),
}

/// An ingestion job and the state of the files and compression jobs it has produced.
#[derive(Debug, Serialize, ToSchema, sqlx::FromRow)]
pub struct IngestionMetadata {
    #[schema(value_type = u64)]
    pub id: IngestionJobId,
    #[sqlx(json)]
    pub config: IngestionDisplayConfig,
    pub status: String,
    pub status_msg: Option<String>,
    pub num_files_compressed: u64,
    pub num_files_buffered: i64,
    pub oldest_buffered_ts: Option<DateTime<Utc>>,
    pub num_failed_batches: i64,
    pub has_compression_jobs: bool,
}

/// One compression job submitted by an ingestion job.
#[derive(Debug, Serialize, ToSchema, sqlx::FromRow)]
pub struct CompressionBatch {
    #[schema(value_type = i32)]
    pub id: CompressionJobId,
    pub status: i32,
    pub status_msg: String,
    pub start_time: Option<DateTime<Utc>>,
    pub duration: Option<f32>,
    pub uncompressed_size: i64,
    pub compressed_size: i64,
}

/// A page of compression jobs, newest first.
#[derive(Debug, Serialize, ToSchema)]
pub struct CompressionBatchPage {
    pub jobs: Vec<CompressionBatch>,
    pub has_more: bool,
}

/// The metadata of a compression job, with the display fields of its config.
#[derive(Debug, Serialize, ToSchema)]
pub struct CompressionMetadata {
    /// The compression job's ID. Named `_id` to match the `WebUI`'s existing JSON contract.
    #[serde(rename = "_id")]
    #[schema(value_type = i32)]
    pub id: CompressionJobId,
    /// Current status of the job, as the integer value of a
    /// [`clp_rust_utils::job_config::CompressionJobStatus`].
    pub status: i32,
    /// Status message for the job.
    pub status_msg: String,
    /// Time the job started executing (RFC 3339). `null` if the job hasn't started.
    pub start_time: Option<DateTime<Utc>>,
    /// Time the job was last updated (RFC 3339).
    pub update_time: DateTime<Utc>,
    /// Wall-clock duration the job ran, in seconds. `null` if the job hasn't finished or never
    /// started.
    pub duration: Option<f32>,
    /// Total uncompressed size of input files, in bytes.
    pub uncompressed_size: i64,
    /// Total compressed archive size, in bytes.
    pub compressed_size: i64,
    /// The display fields of the job's stored config. All other fields, including storage
    /// credentials, are dropped.
    pub clp_config: CompressionMetadataDisplayConfig,
}

impl TryFrom<CompressionMetadataRowProjection> for CompressionMetadata {
    type Error = ClientError;

    fn try_from(row: CompressionMetadataRowProjection) -> Result<Self, Self::Error> {
        let clp_config = ZstdMsgpack::deserialize(&row.clp_config)?;
        Ok(Self {
            id: row.id,
            status: row.status,
            status_msg: row.status_msg,
            start_time: row.start_time,
            update_time: row.update_time,
            duration: row.duration,
            uncompressed_size: row.uncompressed_size,
            compressed_size: row.compressed_size,
            clp_config,
        })
    }
}

/// The display subset of a stored compression job config, as returned in
/// [`CompressionMetadata::clp_config`].
///
/// Decoding a stored config into this type keeps only the display fields: all other fields,
/// including storage credentials, are dropped.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CompressionMetadataDisplayConfig {
    /// The display fields of the config's `input` section. Empty if the stored config has no
    /// `input` section.
    #[serde(default)]
    #[schema(required = true)]
    pub input: CompressionMetadataDisplayInput,
    /// The display fields of the config's `output` section. Empty if the stored config has no
    /// `output` section.
    #[serde(default)]
    #[schema(required = true)]
    pub output: CompressionMetadataDisplayOutput,
}

/// The display fields of a stored config's `input` section. Older compression jobs may have stored
/// only some of them, and a field stored as `null` is omitted.
#[derive(Debug, Default, Deserialize, Serialize, ToSchema)]
pub struct CompressionMetadataDisplayInput {
    /// The input type (e.g., `fs` or `s3`).
    // The `WebUI`'s `ClpIoPartialConfigSchema` accepts a missing key but rejects `null` for most
    // display fields, so every display field here and in `CompressionMetadataDisplayOutput` omits
    // `None` instead of serializing it as `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
    /// The dataset the logs were compressed into.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    /// The filesystem paths to compress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths_to_compress: Option<Vec<String>>,
    /// The prefix removed from the compressed file paths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_prefix_to_remove: Option<String>,
    /// The S3 object keys to compress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// The key of the log events' timestamp field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_key: Option<String>,
    /// Whether the logs are unstructured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unstructured: Option<bool>,
}

/// The display fields of a stored config's `output` section. Older compression jobs may have stored
/// only some of them, and a field stored as `null` is omitted.
#[derive(Debug, Default, Deserialize, Serialize, ToSchema)]
pub struct CompressionMetadataDisplayOutput {
    /// The compression level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compression_level: Option<u8>,
    /// The target archive size, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_archive_size: Option<u64>,
    /// The target dictionaries size, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_dictionaries_size: Option<u64>,
    /// The target encoded file size, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_encoded_file_size: Option<u64>,
    /// The target segment size, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_segment_size: Option<u64>,
}

impl WebuiClient {
    /// Fetches the names of all live datasets.
    ///
    /// # Returns
    ///
    /// The dataset names, ordered by name, on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`clp_db::ClpDbClient::acquire`]'s errors.
    /// * [`DatasetLookup::get_datasets`]'s errors.
    pub async fn get_dataset_names(&self) -> Result<Vec<DatasetName>, ClientError> {
        let mut connection = self.clp_db.acquire().await?;
        Ok(connection
            .get_datasets()
            .await?
            .into_iter()
            .map(|dataset| dataset.name)
            .collect())
    }

    /// Fetches the earliest and latest log entry timestamps across the given datasets.
    ///
    /// # Returns
    ///
    /// The earliest and latest log entry timestamps on success, or `None` when the datasets have no
    /// archives, including when `datasets` is empty.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`clp_db::ClpDbClient::begin`]'s errors.
    /// * [`resolve_dataset_ids`]'s errors.
    /// * [`MetadataStatistics::get_timestamp_bounds`]'s errors.
    /// * [`clp_db::ClpDbTransaction::commit`]'s errors.
    pub async fn get_time_range(
        &self,
        datasets: &[DatasetName],
    ) -> Result<Option<ArchiveTimestampRange>, ClientError> {
        if datasets.is_empty() {
            return Ok(None);
        }
        let mut transaction = self.clp_db.begin().await?;
        let dataset_ids = resolve_dataset_ids(&mut transaction, datasets).await?;
        let time_range = transaction.get_timestamp_bounds(&dataset_ids).await?;
        transaction.commit().await?;
        Ok(time_range)
    }

    /// Fetches the space savings across all live datasets.
    ///
    /// # Returns
    ///
    /// The uncompressed and compressed sizes summed over the archives of all live datasets on
    /// success; both are `0` when no data has been ingested yet.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`clp_db::ClpDbClient::acquire`]'s errors.
    /// * [`MetadataStatistics::get_space_savings`]'s errors.
    pub async fn get_space_savings(&self) -> Result<SpaceSavings, ClientError> {
        let mut connection = self.clp_db.acquire().await?;
        Ok(connection.get_space_savings().await?)
    }

    /// Fetches the earliest and latest log entry timestamps across all live datasets.
    ///
    /// # Returns
    ///
    /// The earliest and latest log entry timestamps on success, or `None` when no data has been
    /// ingested yet.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`clp_db::ClpDbClient::begin`]'s errors.
    /// * [`DatasetLookup::get_datasets`]'s errors.
    /// * [`MetadataStatistics::get_timestamp_bounds`]'s errors.
    /// * [`clp_db::ClpDbTransaction::commit`]'s errors.
    pub async fn get_ingested_time_range(
        &self,
    ) -> Result<Option<ArchiveTimestampRange>, ClientError> {
        let mut transaction = self.clp_db.begin().await?;
        let dataset_ids: Vec<DatasetId> = transaction
            .get_datasets()
            .await?
            .into_iter()
            .map(|dataset| dataset.id)
            .collect();
        let time_range = transaction.get_timestamp_bounds(&dataset_ids).await?;
        transaction.commit().await?;
        Ok(time_range)
    }

    /// Fetches the timestamp column names of a given live dataset.
    ///
    /// # Returns
    ///
    /// The distinct timestamp column names, ordered by name, on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`ClientError::ClpDb`] if no live dataset is named `dataset`.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`clp_db::ClpDbClient::begin`]'s errors.
    /// * [`DatasetLookup::get_dataset_by_name`]'s errors.
    /// * [`MetadataStatistics::get_column_names_by_types`]'s errors.
    /// * [`clp_db::ClpDbTransaction::commit`]'s errors.
    pub async fn get_timestamp_column_names(
        &self,
        dataset: &DatasetName,
    ) -> Result<Vec<String>, ClientError> {
        let mut transaction = self.clp_db.begin().await?;
        let Some(stored_dataset) = transaction.get_dataset_by_name(dataset).await? else {
            return Err(ClientError::ClpDb(clp_db::Error::DatasetNotFound));
        };
        let column_names = transaction
            .get_column_names_by_types(
                stored_dataset.id,
                &[ColumnType::Timestamp, ColumnType::DeprecatedDateString],
            )
            .await?;
        transaction.commit().await?;
        Ok(column_names)
    }

    /// # Returns
    ///
    /// Ingestion jobs in descending ID order, including those without compression jobs.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    pub async fn get_ingestion_metadata(&self) -> Result<Vec<IngestionMetadata>, ClientError> {
        let rows = sqlx::query_as(&format!(
            "SELECT j.id, j.config, j.status, j.status_msg, j.num_files_compressed,
                    COALESCE(b.num_files, 0) AS num_files_buffered, b.oldest_buffered_ts,
                    COALESCE(f.num_failed_batches, 0) AS num_failed_batches,
                    EXISTS (SELECT 1 FROM {INGESTED_S3_OBJECT_METADATA_TABLE_NAME} o
                            WHERE o.ingestion_job_id = j.id AND o.compression_job_id IS NOT NULL)
                        AS has_compression_jobs
             FROM {INGESTION_JOB_TABLE_NAME} j
             LEFT JOIN (
                 SELECT ingestion_job_id, COUNT(*) AS num_files,
                        MIN(creation_ts) AS oldest_buffered_ts
                 FROM {INGESTED_S3_OBJECT_METADATA_TABLE_NAME}
                 WHERE compression_job_id IS NULL AND status = 'buffered'
                 GROUP BY ingestion_job_id
             ) b ON b.ingestion_job_id = j.id
             LEFT JOIN (
                 SELECT o.ingestion_job_id, COUNT(DISTINCT c.id) AS num_failed_batches
                 FROM {COMPRESSION_JOBS_TABLE_NAME} c
                 JOIN {INGESTED_S3_OBJECT_METADATA_TABLE_NAME} o ON o.compression_job_id = c.id
                 WHERE c.status = ?
                 GROUP BY o.ingestion_job_id
             ) f ON f.ingestion_job_id = j.id
             ORDER BY j.id DESC"
        ))
        .bind(CompressionJobStatus::Failed)
        .fetch_all(&self.sql_pool)
        .await?;
        Ok(rows)
    }

    /// # Returns
    ///
    /// The next page of compression jobs for `ingestion_job_id`, strictly before `before_id` when
    /// supplied.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    pub async fn get_compression_batches(
        &self,
        ingestion_job_id: IngestionJobId,
        before_id: Option<CompressionJobId>,
    ) -> Result<CompressionBatchPage, ClientError> {
        const PAGE_SIZE: usize = 50;
        let mut jobs = sqlx::query_as(&format!(
            "SELECT c.id, c.status, c.status_msg, c.start_time, c.duration, c.uncompressed_size,
                    c.compressed_size
             FROM {COMPRESSION_JOBS_TABLE_NAME} c
             JOIN (
                 SELECT DISTINCT compression_job_id FROM {INGESTED_S3_OBJECT_METADATA_TABLE_NAME}
                 WHERE ingestion_job_id = ? AND compression_job_id IS NOT NULL
                       AND (? IS NULL OR compression_job_id < ?)
                 ORDER BY compression_job_id DESC LIMIT ?
             ) batches ON batches.compression_job_id = c.id
             ORDER BY c.id DESC"
        ))
        .bind(ingestion_job_id)
        .bind(before_id)
        .bind(before_id)
        .bind((PAGE_SIZE + 1) as u64)
        .fetch_all(&self.sql_pool)
        .await?;
        let has_more = jobs.len() > PAGE_SIZE;
        jobs.truncate(PAGE_SIZE);
        Ok(CompressionBatchPage { jobs, has_more })
    }

    /// Fetches the metadata of the most recent compression jobs, with the display fields of each
    /// job's config.
    ///
    /// # Returns
    ///
    /// The metadata of the 1000 most recent compression jobs, most recent first, on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`tokio::task::JoinError`] if the task decoding the rows panics, converted into
    ///   [`ClientError::TaskJoin`].
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::QueryAs::fetch_all`]'s errors.
    /// * [`CompressionMetadata::try_from`]'s errors, so the whole call fails if any of the jobs'
    ///   stored configs can't be decoded into a [`CompressionMetadataDisplayConfig`].
    pub async fn get_compression_metadata(&self) -> Result<Vec<CompressionMetadata>, ClientError> {
        const QUERY_LIMIT: i64 = 1000;

        let rows = sqlx::query_as::<_, CompressionMetadataRowProjection>(&format!(
            "SELECT id, status, status_msg, start_time, update_time, duration, uncompressed_size, \
             compressed_size, clp_config FROM `{COMPRESSION_JOBS_TABLE_NAME}` ORDER BY id DESC \
             LIMIT ?"
        ))
        .bind(QUERY_LIMIT)
        .fetch_all(&self.sql_pool)
        .await?;
        tokio::task::spawn_blocking(move || {
            rows.into_iter()
                .map(CompressionMetadata::try_from)
                .collect()
        })
        .await?
    }
}

/// A projection of a compression job row, with its config still serialized.
#[derive(Debug, sqlx::FromRow)]
struct CompressionMetadataRowProjection {
    id: CompressionJobId,
    status: i32,
    status_msg: String,
    start_time: Option<DateTime<Utc>>,
    update_time: DateTime<Utc>,
    duration: Option<f32>,
    uncompressed_size: i64,
    compressed_size: i64,
    clp_config: Vec<u8>,
}

/// Resolves the names of live datasets to their IDs.
///
/// # Type Parameters
///
/// * `ClpDbType` - The type of the CLP database handle that the datasets are read from.
///
/// # Returns
///
/// The IDs of `datasets`, in the same order, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`clp_db::Error::DatasetNotFound`] if any of `datasets` isn't a live dataset.
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_dataset_ids_by_names`]'s errors.
async fn resolve_dataset_ids<ClpDbType: DatasetLookup>(
    clp_db: &mut ClpDbType,
    datasets: &[DatasetName],
) -> Result<Vec<DatasetId>, clp_db::Error> {
    let dataset_ids = clp_db.get_dataset_ids_by_names(datasets).await?;
    datasets
        .iter()
        .map(|dataset| {
            dataset_ids
                .get(dataset)
                .copied()
                .ok_or(clp_db::Error::DatasetNotFound)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use async_trait::async_trait;
    use chrono::DateTime;
    use clp_db::Dataset;
    use clp_db::DatasetLookup;
    use clp_rust_utils::clp_config::AwsAuthentication;
    use clp_rust_utils::clp_config::AwsCredentials;
    use clp_rust_utils::clp_config::S3Config;
    use clp_rust_utils::clp_config::package::config::Config;
    use clp_rust_utils::dataset::DatasetId;
    use clp_rust_utils::dataset::DatasetName;
    use clp_rust_utils::job_config::ClpIoConfig;
    use clp_rust_utils::job_config::FsInputConfig;
    use clp_rust_utils::job_config::InputConfig;
    use clp_rust_utils::job_config::OutputConfig;
    use clp_rust_utils::job_config::S3InputConfig;
    use clp_rust_utils::serde::ZstdMsgpack;
    use non_empty_string::NonEmptyString;

    use super::CompressionMetadata;
    use super::CompressionMetadataRowProjection;
    use super::IngestionDisplayConfig;
    use super::resolve_dataset_ids;
    use crate::webui_client::WebuiClient;

    /// A CLP database handle that resolves names against canned live datasets.
    struct MockClpDb {
        dataset_ids: HashMap<DatasetName, DatasetId>,
    }

    #[async_trait]
    impl DatasetLookup for MockClpDb {
        async fn get_datasets(&mut self) -> Result<Vec<Dataset>, clp_db::Error> {
            unimplemented!()
        }

        async fn get_dataset_by_name(
            &mut self,
            _name: &DatasetName,
        ) -> Result<Option<Dataset>, clp_db::Error> {
            unimplemented!()
        }

        async fn get_dataset_ids_by_names(
            &mut self,
            names: &[DatasetName],
        ) -> Result<HashMap<DatasetName, DatasetId>, clp_db::Error> {
            let mut dataset_ids = self.dataset_ids.clone();
            dataset_ids.retain(|name, _| names.contains(name));
            Ok(dataset_ids)
        }
    }

    fn non_empty(value: &str) -> NonEmptyString {
        NonEmptyString::new(value.to_owned()).expect("the test value should be non-empty")
    }

    #[tokio::test]
    async fn time_range_without_datasets_is_none() -> anyhow::Result<()> {
        let sql_pool = sqlx::mysql::MySqlPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(1))
            .connect_lazy("mysql://localhost:1/clp-db")?;
        let mongodb_client = mongodb::Client::with_uri_str("mongodb://localhost:1").await?;
        let client = WebuiClient::new(Config::default(), sql_pool, mongodb_client).await;
        assert_eq!(client.get_time_range(&[]).await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn resolve_dataset_ids_returns_only_the_requested_ids_in_request_order()
    -> anyhow::Result<()> {
        let [logs, metrics, traces]: [DatasetName; 3] =
            ["logs".parse()?, "metrics".parse()?, "traces".parse()?];
        let [logs_id, metrics_id, traces_id] = [1, 2, 3].map(DatasetId::new);
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([
                (logs.clone(), logs_id),
                (metrics, metrics_id),
                (traces.clone(), traces_id),
            ]),
        };

        assert_eq!(
            resolve_dataset_ids(&mut clp_db, &[traces, logs]).await?,
            [traces_id, logs_id]
        );
        Ok(())
    }

    #[tokio::test]
    async fn resolve_dataset_ids_fails_if_any_dataset_is_missing() -> anyhow::Result<()> {
        let [logs, missing]: [DatasetName; 2] = ["logs".parse()?, "missing".parse()?];
        let mut clp_db = MockClpDb {
            dataset_ids: HashMap::from([(logs.clone(), DatasetId::new(1))]),
        };

        let result = resolve_dataset_ids(&mut clp_db, &[logs, missing]).await;
        assert!(
            matches!(result, Err(clp_db::Error::DatasetNotFound)),
            "unexpected result: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn ingestion_metadata_uses_the_default_dataset_when_unspecified() -> anyhow::Result<()> {
        for source in [
            serde_json::json!({"bucket_name": "logs", "key_prefix": "app/", "dataset": null}),
            serde_json::json!({"bucket_name": "logs", "key_prefix": "app/"}),
        ] {
            let displayed: IngestionDisplayConfig =
                serde_json::from_value(serde_json::json!({"S3Scanner": source}))?;
            assert_eq!(
                serde_json::to_value(displayed)?["S3Scanner"]["dataset"],
                DatasetName::default_name()
            );
        }
        Ok(())
    }

    #[test]
    fn ingestion_metadata_exposes_only_the_source_and_dataset() -> anyhow::Result<()> {
        let source = serde_json::json!({
            "bucket_name": "logs",
            "key_prefix": "app/",
            "dataset": "prod",
        });
        for kind in ["S3Scanner", "SqsListener"] {
            let mut config = source.clone();
            config["region"] = "us-east-1".into();
            if kind == "SqsListener" {
                config["queue_url"] = "https://example.com/queue".into();
            }
            let stored: clp_rust_utils::job_config::ingestion::s3::S3IngestionJobConfig =
                serde_json::from_value(serde_json::json!({kind: config}))?;
            let displayed: IngestionDisplayConfig =
                serde_json::from_value(serde_json::to_value(stored)?)?;
            assert_eq!(
                serde_json::to_value(displayed)?,
                serde_json::json!({kind: source})
            );
        }
        Ok(())
    }

    #[test]
    fn compression_metadata_keeps_display_fields_and_omits_storage_credentials()
    -> anyhow::Result<()> {
        let config = ClpIoConfig {
            input: InputConfig::S3InputConfig {
                config: S3InputConfig {
                    s3_config: S3Config {
                        bucket: non_empty("the-bucket"),
                        region_code: Some(non_empty("us-east-2")),
                        key_prefix: non_empty("logs/"),
                        endpoint_url: None,
                        aws_authentication: AwsAuthentication::Credentials {
                            credentials: AwsCredentials {
                                access_key_id: "the-access-key".to_owned(),
                                secret_access_key: "the-secret-key".to_owned(),
                                session_token: Some("the-session-token".to_owned()),
                            },
                        },
                    },
                    keys: Some(vec![non_empty("logs/app.log")]),
                    dataset: "logs".parse()?,
                    timestamp_key: Some(non_empty("ts")),
                    unstructured: false,
                },
            },
            output: OutputConfig {
                target_archive_size: 1,
                target_dictionaries_size: 2,
                target_encoded_file_size: 3,
                target_segment_size: 4,
                compression_level: 5,
            },
        };
        let row = CompressionMetadataRowProjection {
            id: 7,
            status: 2,
            status_msg: "done".to_owned(),
            start_time: Some(DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp")),
            update_time: DateTime::from_timestamp(1_700_000_060, 0).expect("valid timestamp"),
            duration: Some(60.0),
            uncompressed_size: 100,
            compressed_size: 10,
            clp_config: ZstdMsgpack::serialize(&config)?,
        };

        let metadata = CompressionMetadata::try_from(row)?;

        assert_eq!(metadata.id, 7);
        assert_eq!(metadata.status, 2);
        assert_eq!(metadata.status_msg, "done");
        assert_eq!(
            metadata.start_time,
            Some(DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp"))
        );
        assert_eq!(
            metadata.update_time,
            DateTime::from_timestamp(1_700_000_060, 0).expect("valid timestamp")
        );
        assert_eq!(metadata.duration, Some(60.0));
        assert_eq!(metadata.uncompressed_size, 100);
        assert_eq!(metadata.compressed_size, 10);
        assert_eq!(
            serde_json::to_value(metadata.clp_config)?,
            serde_json::json!({
                "input": {
                    "type": "s3",
                    "dataset": "logs",
                    "keys": ["logs/app.log"],
                    "timestamp_key": "ts",
                    "unstructured": false
                },
                "output": {
                    "target_archive_size": 1,
                    "target_dictionaries_size": 2,
                    "target_encoded_file_size": 3,
                    "target_segment_size": 4,
                    "compression_level": 5
                }
            })
        );
        Ok(())
    }

    #[test]
    fn compression_metadata_keeps_filesystem_display_fields() -> anyhow::Result<()> {
        let config = ClpIoConfig {
            input: InputConfig::FsInputConfig {
                config: FsInputConfig {
                    dataset: "logs".parse()?,
                    paths_to_compress: vec![non_empty("/mnt/logs/app.log")],
                    path_prefix_to_remove: Some(non_empty("/mnt/logs")),
                    timestamp_key: None,
                    unstructured: true,
                },
            },
            output: OutputConfig {
                target_archive_size: 1,
                target_dictionaries_size: 2,
                target_encoded_file_size: 3,
                target_segment_size: 4,
                compression_level: 5,
            },
        };
        let row = CompressionMetadataRowProjection {
            id: 7,
            status: 0,
            status_msg: String::new(),
            start_time: None,
            update_time: DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp"),
            duration: None,
            uncompressed_size: 0,
            compressed_size: 0,
            clp_config: ZstdMsgpack::serialize(&config)?,
        };

        assert_eq!(
            serde_json::to_value(CompressionMetadata::try_from(row)?.clp_config)?,
            serde_json::json!({
                "input": {
                    "type": "fs",
                    "dataset": "logs",
                    "paths_to_compress": ["/mnt/logs/app.log"],
                    "path_prefix_to_remove": "/mnt/logs",
                    "unstructured": true
                },
                "output": {
                    "target_archive_size": 1,
                    "target_dictionaries_size": 2,
                    "target_encoded_file_size": 3,
                    "target_segment_size": 4,
                    "compression_level": 5
                }
            })
        );
        Ok(())
    }
}
