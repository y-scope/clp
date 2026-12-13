//! `db-table-creator`: creates the shared metadata tables of the CLP database, and the `default`
//! dataset with the package-wide defaults, if they don't exist yet.

use std::num::NonZeroU32;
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
/// * [`ClpDbClient::connect`]'s errors.
/// * [`ClpDbClient::create_tables`]'s errors.
/// * [`ClpDbClient::acquire`]'s errors.
/// * [`DatasetManagement::create_or_get_dataset`]'s errors, except
///   [`clp_db::Error::DatasetDeleted`] and [`clp_db::Error::DatasetConfigMismatch`].
///
/// # Cancel safety
///
/// Dropping the future keeps the tables and the `default` dataset that are already created: each
/// `CREATE TABLE IF NOT EXISTS`, and the `INSERT` that creates the dataset, is a statement of its
/// own that commits on its own. A statement in flight may still complete on the server. A rerun
/// creates only the rest.
async fn create_tables_and_default_dataset(config: &Config) -> anyhow::Result<()> {
    const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

    let credentials =
        DatabaseCredentials::from_env().context("failed to read the database credentials")?;
    let client = ClpDbClient::connect(&config.database, &credentials, MAX_NUM_DB_CONNECTIONS)
        .await
        .context("failed to connect to the CLP database")?;

    client
        .create_tables()
        .await
        .context("failed to create the metadata tables")?;
    tracing::info!("Ensured the metadata tables exist.");

    let mut connection = client
        .acquire()
        .await
        .context("failed to acquire a database connection")?;
    match connection
        .create_or_get_dataset(&default_dataset(&config.archive_output))
        .await
    {
        Ok(dataset_id) => tracing::info!("The `default` dataset exists with ID {dataset_id}."),
        Err(clp_db::Error::DatasetDeleted) => tracing::warn!(
            "The `default` dataset is marked as deleted, so compression into it will fail."
        ),
        Err(clp_db::Error::DatasetConfigMismatch { .. }) => tracing::warn!(
            "The `default` dataset exists with other settings than the configured ones, so \
             compression into it will fail."
        ),
        Err(error) => return Err(error).context("failed to create or get the `default` dataset"),
    }
    Ok(())
}

/// # Returns
///
/// The `default` dataset with the package-wide defaults: its archives are stored in
/// `archive_output`'s storage directory for it, and it has no retention period of its own.
fn default_dataset(archive_output: &ArchiveOutput) -> NewDataset {
    let name = DatasetName::default();
    NewDataset {
        config: DatasetConfig {
            archive_storage_path: archive_output.dataset_archive_storage_directory(&name),
            retention_period_minutes: None,
        },
        name,
    }
}
