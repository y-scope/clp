//! `dataset-manager`: lists the datasets of the CLP database, or marks datasets as deleted.

use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use clap::Subcommand;
use clp_db::ClpDbClient;
use clp_db::DatasetLookup;
use clp_db::DatasetManagement;
use clp_package_cli::INTERRUPTED_EXIT_CODE;
use clp_package_cli::TerminationSignals;
use clp_package_cli::resolve_config_path;
use clp_package_cli::resolve_package_path;
use clp_package_cli::run_on_runtime;
use clp_package_cli::set_up_logging;
use clp_rust_utils::clp_config::package::DEFAULT_CREDENTIALS_FILE_PATH;
use clp_rust_utils::clp_config::package::config::Database;
use clp_rust_utils::clp_config::package::credentials::Credentials;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::serde::yaml;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;

/// Command-line arguments for `dataset-manager`.
#[derive(Parser)]
#[command(
    name = "dataset-manager",
    version,
    about = "Lists the datasets, or marks datasets as deleted."
)]
struct Args {
    /// The CLP package's config, as a path on the host. Defaults to
    /// `$CLP_HOME/etc/clp-config.yaml`.
    #[arg(long, short, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Enable debug logging.
    #[arg(long, short)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

/// The subcommands of `dataset-manager`.
#[derive(Subcommand)]
enum Command {
    /// List the datasets, writing each name to stdout on its own line.
    List,

    /// Mark datasets as deleted. Their archives are kept until the garbage collector deletes them
    /// under the retention period (indefinitely if none is configured), and their names can't be
    /// reused.
    Del {
        /// The datasets to mark as deleted.
        #[arg(
            value_name = "DATASET",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        datasets: Vec<DatasetName>,

        /// Mark every dataset as deleted.
        #[arg(long, short)]
        all: bool,
    },
}

/// Mirror of `clp_py_utils.clp_config.ClpConfig`, limited to the CLP database's access. Must be
/// kept in sync.
///
/// # NOTE
///
/// * This type is partially defined: unused fields are omitted and discarded through
///   deserialization.
/// * The default values must be kept in sync with the Python definition.
#[derive(Deserialize)]
#[serde(default)]
struct PackageConfig {
    database: Database,
    credentials_file_path: PathBuf,
}

impl Default for PackageConfig {
    fn default() -> Self {
        Self {
            database: Database::default(),
            credentials_file_path: PathBuf::from(DEFAULT_CREDENTIALS_FILE_PATH),
        }
    }
}

/// The datasets to mark as deleted.
#[derive(Debug)]
enum DatasetSelection {
    /// Every live dataset.
    All,

    /// The named datasets, which must be live.
    Named(Vec<DatasetName>),
}

impl DatasetSelection {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// [`DatasetSelection::All`] if `all`, and [`DatasetSelection::Named`] with `datasets`
    /// otherwise.
    fn new(datasets: Vec<DatasetName>, all: bool) -> Self {
        if all {
            Self::All
        } else {
            Self::Named(datasets)
        }
    }

    /// # Returns
    ///
    /// The datasets among `live_datasets` that the selection selects, in `live_datasets`' order and
    /// without duplicates, on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if the selection names datasets that aren't among `live_datasets`.
    fn select(self, live_datasets: Vec<DatasetName>) -> anyhow::Result<Vec<DatasetName>> {
        let Self::Named(requested_names) = self else {
            return Ok(live_datasets);
        };
        let selected_names: Vec<DatasetName> = live_datasets
            .into_iter()
            .filter(|name| requested_names.contains(name))
            .collect();
        let mut unknown_names = Vec::new();
        for name in requested_names {
            if !selected_names.contains(&name) && !unknown_names.contains(&name) {
                unknown_names.push(name);
            }
        }
        if !unknown_names.is_empty() {
            let names = unknown_names
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!("these datasets don't exist or are marked as deleted: {names}");
        }
        Ok(selected_names)
    }
}

/// # Returns
///
/// The exit code of the dataset manager: 0 if it succeeds, 1 if it fails, and
/// [`INTERRUPTED_EXIT_CODE`] if a signal interrupts it. Invalid arguments exit with code 2.
fn main() -> ExitCode {
    let args = Args::parse();
    set_up_logging(env!("CARGO_CRATE_NAME"), args.verbose);
    let failure_message = match args.command {
        Command::List => "Failed to list the datasets.",
        Command::Del { .. } => "Failed to mark the datasets as deleted.",
    };
    let outcome = read_package_config(args.config).and_then(|config| {
        let credentials = read_database_credentials(&config.credentials_file_path)?;
        run_on_runtime(run(&config.database, &credentials, args.command))
    });
    match outcome {
        Ok(Ok(Some(Ok(())))) => ExitCode::SUCCESS,
        Ok(Ok(None)) => {
            tracing::warn!("The dataset manager was interrupted.");
            ExitCode::from(INTERRUPTED_EXIT_CODE)
        }
        Ok(Ok(Some(Err(error))) | Err(error)) | Err(error) => {
            tracing::error!(error = % format_args!("{error:#}"), "{failure_message}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the package config at `host_config_path`, or the default package config. An empty config
/// is the default config.
///
/// # Returns
///
/// The package config on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`resolve_config_path`]'s errors.
/// * [`yaml::from_path`]'s errors.
fn read_package_config(host_config_path: Option<PathBuf>) -> anyhow::Result<PackageConfig> {
    let config_path = resolve_config_path(host_config_path)?;
    let config: Option<PackageConfig> = yaml::from_path(&config_path)
        .with_context(|| format!("failed to read {}", config_path.display()))?;
    Ok(config.unwrap_or_default())
}

/// Reads the CLP database's credentials from the package's credentials file at
/// `host_credentials_file_path`.
///
/// # Returns
///
/// The CLP database's credentials on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`resolve_package_path`]'s errors.
/// * [`yaml::from_path`]'s errors.
fn read_database_credentials(
    host_credentials_file_path: &Path,
) -> anyhow::Result<DatabaseCredentials> {
    let credentials_file_path = resolve_package_path(host_credentials_file_path)?;
    let credentials: Credentials = yaml::from_path(&credentials_file_path)
        .with_context(|| format!("failed to read {}", credentials_file_path.display()))?;
    Ok(credentials.database)
}

/// Runs [`manage_datasets`] on the CLP database that `database` configures, with `credentials`, for
/// `command`, until it ends or SIGINT or SIGTERM interrupts it.
///
/// # Returns
///
/// [`manage_datasets`]'s result, or `None` if a signal interrupts it, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`TerminationSignals::listen`]'s errors.
async fn run(
    database: &Database,
    credentials: &DatabaseCredentials,
    command: Command,
) -> anyhow::Result<Option<anyhow::Result<()>>> {
    let mut signals = TerminationSignals::listen()?;
    Ok(signals
        .until_signal(manage_datasets(database, credentials, command))
        .await)
}

/// Runs `command` on the live datasets of the CLP database that `database` configures, with
/// `credentials`: `list` writes their names to stdout, and `del` marks the selected ones as
/// deleted.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ClpDbClient::connect`]'s errors.
/// * [`ClpDbClient::acquire`]'s errors.
/// * [`DatasetLookup::get_datasets`]'s errors.
/// * [`write_dataset_names`]'s errors.
/// * [`mark_datasets_deleted`]'s errors.
///
/// # Cancel safety
///
/// Dropping the future keeps the datasets that are already marked as deleted: each `UPDATE` that
/// marks a dataset is a statement of its own that commits on its own. A statement in flight may
/// still complete on the server. A rerun with `--all`, or with the datasets that aren't marked yet,
/// marks the rest.
async fn manage_datasets(
    database: &Database,
    credentials: &DatabaseCredentials,
    command: Command,
) -> anyhow::Result<()> {
    const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

    let client = ClpDbClient::connect(database, credentials, MAX_NUM_DB_CONNECTIONS)
        .await
        .context("failed to connect to the CLP database")?;
    let mut connection = client
        .acquire()
        .await
        .context("failed to acquire a database connection")?;
    let live_datasets: Vec<DatasetName> = connection
        .get_datasets()
        .await
        .context("failed to read the datasets")?
        .into_iter()
        .map(|dataset| dataset.name)
        .collect();

    match command {
        Command::List => {
            tracing::info!("Found {} datasets.", live_datasets.len());
            write_dataset_names(&live_datasets).await
        }
        Command::Del { datasets, all } => {
            mark_datasets_deleted(
                &mut connection,
                DatasetSelection::new(datasets, all),
                live_datasets,
            )
            .await
        }
    }
}

/// Writes each of `names` to stdout on its own line.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`AsyncWriteExt::write_all`]'s errors.
/// * [`AsyncWriteExt::flush`]'s errors.
async fn write_dataset_names(names: &[DatasetName]) -> anyhow::Result<()> {
    let mut output = String::new();
    for name in names {
        output.push_str(name.as_str());
        output.push('\n');
    }
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(output.as_bytes())
        .await
        .context("failed to write the datasets")?;
    stdout
        .flush()
        .await
        .context("failed to flush the datasets")?;
    Ok(())
}

/// Marks the datasets that `selection` selects among `live_datasets` as deleted, on `connection`.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatasetSelection::select`]'s errors.
/// * [`DatasetManagement::mark_dataset_deleted`]'s errors.
async fn mark_datasets_deleted(
    connection: &mut clp_db::ClpDbConnection<'_>,
    selection: DatasetSelection,
    live_datasets: Vec<DatasetName>,
) -> anyhow::Result<()> {
    let names = selection.select(live_datasets)?;
    if names.is_empty() {
        tracing::warn!("No datasets exist.");
        return Ok(());
    }
    for name in &names {
        connection
            .mark_dataset_deleted(name)
            .await
            .with_context(|| format!("failed to mark dataset `{name}` as deleted"))?;
        tracing::info!("Marked dataset `{name}` as deleted.");
    }
    Ok(())
}
