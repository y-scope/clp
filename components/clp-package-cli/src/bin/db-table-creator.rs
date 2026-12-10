//! `db-table-creator`: creates the shared metadata tables of the CLP database, and the `default`
//! dataset with the package-wide defaults, if they don't exist yet.

use std::env::var;
use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use clp_db::ClpDbClient;
use clp_db::DatasetManagement;
use clp_db::NewDataset;
use clp_package_cli::INTERRUPTED_EXIT_CODE;
use clp_package_cli::TerminationSignals;
use clp_package_cli::run_on_runtime;
use clp_package_cli::set_up_logging;
use clp_rust_utils::clp_config::package::config::ArchiveOutput;
use clp_rust_utils::clp_config::package::config::Config;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use clp_rust_utils::dataset::DatasetConfig;
use clp_rust_utils::dataset::DatasetName;

/// The most connections in the database connection pool.
const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

/// Command-line arguments for `db-table-creator`.
#[derive(Parser)]
#[command(
    name = "db-table-creator",
    version,
    about = "Creates the shared metadata tables of the CLP database, and the `default` dataset, \
             if they don't exist yet."
)]
struct Args {
    /// The CLP package's config.
    #[arg(long, short, value_name = "PATH")]
    config: PathBuf,
}

/// # Returns
///
/// The exit code of the table creator: 0 if it succeeds, 1 if it fails, and
/// [`INTERRUPTED_EXIT_CODE`] if a signal interrupts it. Invalid arguments exit with code 2.
fn main() -> ExitCode {
    let args = Args::parse();
    set_up_logging(env!("CARGO_CRATE_NAME"), false);
    let outcome = clp_rust_utils::serde::yaml::from_path(&args.config)
        .with_context(|| format!("failed to read {}", args.config.display()))
        .and_then(|config| run_on_runtime(run(&config)));
    match outcome {
        Ok(Ok(Some(Ok(())))) => ExitCode::SUCCESS,
        Ok(Ok(None)) => {
            tracing::warn!("The table creator was interrupted.");
            ExitCode::from(INTERRUPTED_EXIT_CODE)
        }
        Ok(Ok(Some(Err(error))) | Err(error)) | Err(error) => {
            tracing::error!(
                error = % format_args!("{error:#}"),
                "Failed to create the metadata tables and the `default` dataset."
            );
            ExitCode::FAILURE
        }
    }
}

/// Runs [`create_tables_and_default_dataset`] on the package config `config`, until it ends or
/// SIGINT or SIGTERM interrupts it.
///
/// # Returns
///
/// [`create_tables_and_default_dataset`]'s result, or `None` if a signal interrupts it, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`TerminationSignals::listen`]'s errors.
async fn run(config: &Config) -> anyhow::Result<Option<anyhow::Result<()>>> {
    let mut signals = TerminationSignals::listen()?;
    Ok(signals
        .until_signal(create_tables_and_default_dataset(config))
        .await)
}

/// Creates the shared metadata tables, and the `default` dataset with the package-wide defaults, in
/// the CLP database that the package config `config` configures, if they don't exist yet.
///
/// A `default` dataset that is marked as deleted, or that exists with other settings, is logged as
/// a warning instead of failing.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatabaseCredentials::from_env`]'s errors.
/// * [`std::env::var`]'s errors, which mean that `CLP_HOME` isn't set or isn't valid Unicode.
/// * [`ClpDbClient::connect`]'s errors.
/// * [`ClpDbClient::create_tables`]'s errors.
/// * [`ClpDbClient::acquire`]'s errors.
/// * [`DatasetManagement::create_or_get_dataset`]'s errors, except the ones that
///   [`tolerate_default_dataset_error`] tolerates.
///
/// # Cancel safety
///
/// Dropping the future keeps the tables and the `default` dataset that are already created: each
/// `CREATE TABLE IF NOT EXISTS`, and the `INSERT` that creates the dataset, is a statement of its
/// own that commits on its own. A statement in flight may still complete on the server. A rerun
/// creates only the rest.
async fn create_tables_and_default_dataset(config: &Config) -> anyhow::Result<()> {
    let credentials =
        DatabaseCredentials::from_env().context("failed to read the database credentials")?;
    let clp_home = var("CLP_HOME").context("failed to read `CLP_HOME`")?;
    let client = ClpDbClient::connect(&config.database, &credentials, MAX_NUM_DB_CONNECTIONS)
        .await
        .context("failed to connect to the CLP database")?;

    client
        .create_tables()
        .await
        .context("failed to create the metadata tables")?;
    tracing::info!("The metadata tables exist.");

    let dataset = default_dataset(&config.archive_output, Path::new(&clp_home));
    let mut connection = client
        .acquire()
        .await
        .context("failed to acquire a database connection")?;
    match connection.create_or_get_dataset(&dataset).await {
        Ok(dataset_id) => {
            tracing::info!(dataset_id = % dataset_id, "The `default` dataset exists.");
        }
        Err(error) => {
            if !tolerate_default_dataset_error(&error, &dataset.config) {
                return Err(error).context("failed to create or get the `default` dataset");
            }
        }
    }
    Ok(())
}

/// Logs `error`, returned by creating or getting the `default` dataset with the `configured`
/// settings, as a warning if it only fails compression into the dataset: the dataset is marked as
/// deleted, or it exists with other settings.
///
/// # Returns
///
/// Whether `error` is tolerated, i.e., logged as a warning.
fn tolerate_default_dataset_error(error: &clp_db::Error, configured: &DatasetConfig) -> bool {
    match error {
        clp_db::Error::DatasetDeleted => {
            tracing::warn!(
                "The `default` dataset is marked as deleted, so compression into it will fail."
            );
            true
        }
        clp_db::Error::DatasetConfigMismatch { existing } => {
            tracing::warn!(
                stored_archive_storage_path = % existing.archive_storage_path,
                configured_archive_storage_path = % configured.archive_storage_path,
                stored_retention_period_minutes = ? existing.retention_period_minutes,
                configured_retention_period_minutes = ? configured.retention_period_minutes,
                "The `default` dataset exists with other settings than the configured ones, so \
                 compression into it will fail."
            );
            true
        }
        clp_db::Error::DatasetNotFound
        | clp_db::Error::AmbiguousArchiveUuid { .. }
        | clp_db::Error::CorruptedDbState(_)
        | clp_db::Error::Sqlx(_) => false,
    }
}

/// # Returns
///
/// The `default` dataset with the package-wide defaults: its archives are stored in
/// `archive_output`'s storage directory for it, with a filesystem directory resolved against
/// `clp_home`, and it has no retention period of its own.
fn default_dataset(archive_output: &ArchiveOutput, clp_home: &Path) -> NewDataset {
    let name = DatasetName::default();
    NewDataset {
        config: DatasetConfig {
            archive_storage_path: archive_output
                .abs_dataset_archive_storage_directory(clp_home, &name),
            retention_period_minutes: None,
        },
        name,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::path::Path;

    use clp_rust_utils::archive::ArchiveUuid;
    use clp_rust_utils::clp_config::AwsAuthentication;
    use clp_rust_utils::clp_config::S3Config;
    use clp_rust_utils::clp_config::package::config::ArchiveOutput;
    use clp_rust_utils::clp_config::package::config::ArchiveOutputStorage;
    use clp_rust_utils::dataset::DatasetConfig;
    use clp_rust_utils::dataset::DatasetName;
    use non_empty_string::NonEmptyString;

    use super::default_dataset;
    use super::tolerate_default_dataset_error;

    #[test]
    fn tolerate_default_dataset_error_tolerates_a_deleted_or_mismatched_dataset() {
        let configured = DatasetConfig {
            archive_storage_path: "/var/data/archives/default".to_owned(),
            retention_period_minutes: None,
        };
        let cases = [
            ("a deleted dataset", clp_db::Error::DatasetDeleted),
            (
                "a dataset with another retention period",
                clp_db::Error::DatasetConfigMismatch {
                    existing: DatasetConfig {
                        archive_storage_path: "/var/data/archives/default".to_owned(),
                        retention_period_minutes: NonZeroU32::new(60),
                    },
                },
            ),
        ];
        for (description, error) in cases {
            assert!(
                tolerate_default_dataset_error(&error, &configured),
                "{description} should be tolerated"
            );
        }
    }

    #[test]
    fn tolerate_default_dataset_error_rejects_another_error() {
        let configured = DatasetConfig {
            archive_storage_path: "/var/data/archives/default".to_owned(),
            retention_period_minutes: None,
        };
        let cases = [
            ("a missing dataset", clp_db::Error::DatasetNotFound),
            (
                "an ambiguous archive UUID",
                clp_db::Error::AmbiguousArchiveUuid {
                    uuid: ArchiveUuid::from_bytes([0xa; 16]),
                },
            ),
            (
                "a corrupted database state",
                clp_db::Error::CorruptedDbState(Box::from("invalid stored settings")),
            ),
            (
                "an sqlx error",
                clp_db::Error::Sqlx(sqlx::Error::PoolTimedOut),
            ),
        ];
        for (description, error) in cases {
            assert!(
                !tolerate_default_dataset_error(&error, &configured),
                "{description} should be rejected"
            );
        }
    }

    #[test]
    fn default_dataset_stores_fs_archives_in_the_dataset_directory_under_clp_home() {
        let cases = [
            ("var/data/archives", "/opt/clp/var/data/archives/default"),
            ("/var/data/archives", "/var/data/archives/default"),
        ];
        for (directory, expected_archive_storage_path) in cases {
            let dataset = default_dataset(
                &ArchiveOutput {
                    storage: ArchiveOutputStorage::Fs {
                        directory: directory.to_owned(),
                    },
                    ..ArchiveOutput::default()
                },
                Path::new("/opt/clp"),
            );
            assert_eq!(dataset.name, DatasetName::default());
            assert_eq!(
                dataset.config,
                DatasetConfig {
                    archive_storage_path: expected_archive_storage_path.to_owned(),
                    retention_period_minutes: None,
                },
                "directory: {directory}"
            );
        }
    }

    #[test]
    fn default_dataset_stores_s3_archives_under_the_dataset_key_prefix() {
        let dataset = default_dataset(
            &ArchiveOutput {
                storage: ArchiveOutputStorage::S3 {
                    staging_directory: "/var/data/staged-archives".to_owned(),
                    s3_config: S3Config {
                        bucket: NonEmptyString::new("bucket".to_owned())
                            .expect("bucket should be non-empty"),
                        region_code: None,
                        key_prefix: NonEmptyString::new("prefix".to_owned())
                            .expect("key prefix should be non-empty"),
                        endpoint_url: None,
                        aws_authentication: AwsAuthentication::Default,
                    },
                },
                ..ArchiveOutput::default()
            },
            Path::new("/opt/clp"),
        );
        assert_eq!(dataset.name, DatasetName::default());
        assert_eq!(
            dataset.config,
            DatasetConfig {
                archive_storage_path: "prefix/default".to_owned(),
                retention_period_minutes: None,
            }
        );
    }
}
