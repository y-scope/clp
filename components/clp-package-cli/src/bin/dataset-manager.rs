//! `dataset-manager`: lists the datasets of the CLP database, or marks datasets as deleted.

use std::fmt::Display;
use std::fmt::Formatter;
use std::num::NonZeroU32;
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
use clp_package_cli::run_on_runtime;
use clp_package_cli::set_up_logging;
use clp_rust_utils::clp_config::package::config::Config;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::serde::yaml;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;

/// Command-line arguments for `dataset-manager`.
#[derive(Parser)]
#[command(
    name = "dataset-manager",
    version,
    about = "Lists the datasets, or marks datasets as deleted."
)]
struct Args {
    /// The CLP package's config.
    #[arg(long, short, value_name = "PATH")]
    config: PathBuf,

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

    /// Mark datasets as deleted. Their archives are kept, and their names can't be reused.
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
    /// * [`UnknownDatasetsError`] if the selection names datasets that aren't among
    ///   `live_datasets`.
    fn select(
        self,
        live_datasets: Vec<DatasetName>,
    ) -> Result<Vec<DatasetName>, UnknownDatasetsError> {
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
            return Err(UnknownDatasetsError {
                names: unknown_names,
            });
        }
        Ok(selected_names)
    }
}

/// An error for requested dataset names that match no live dataset.
#[derive(Debug)]
struct UnknownDatasetsError {
    names: Vec<DatasetName>,
}

impl Display for UnknownDatasetsError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        let names = self
            .names
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        write!(
            formatter,
            "these datasets don't exist or are marked as deleted: {names}"
        )
    }
}

impl std::error::Error for UnknownDatasetsError {}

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
    let outcome = yaml::from_path(&args.config)
        .with_context(|| format!("failed to read {}", args.config.display()))
        .and_then(|config| run_on_runtime(run(&config, args.command)));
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

/// Runs [`manage_datasets`] on the package config `config` for `command`, until it ends or SIGINT
/// or SIGTERM interrupts it.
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
async fn run(config: &Config, command: Command) -> anyhow::Result<Option<anyhow::Result<()>>> {
    let mut signals = TerminationSignals::listen()?;
    Ok(signals.until_signal(manage_datasets(config, command)).await)
}

/// Runs `command` on the live datasets of the CLP database that the package config `config`
/// configures: `list` writes their names to stdout, and `del` marks the selected ones as deleted.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatabaseCredentials::from_env`]'s errors.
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
async fn manage_datasets(config: &Config, command: Command) -> anyhow::Result<()> {
    const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

    let credentials =
        DatabaseCredentials::from_env().context("failed to read the database credentials")?;
    let client = ClpDbClient::connect(&config.database, &credentials, MAX_NUM_DB_CONNECTIONS)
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
            write_dataset_names(&mut tokio::io::stdout(), &live_datasets).await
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

/// Writes each of `names` to `writer` on its own line.
///
/// # Type Parameters
///
/// * `WriterType` - The writer of the names.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`AsyncWriteExt::write_all`]'s errors.
/// * [`AsyncWriteExt::flush`]'s errors.
async fn write_dataset_names<WriterType: AsyncWrite + Unpin>(
    writer: &mut WriterType,
    names: &[DatasetName],
) -> anyhow::Result<()> {
    let mut output = String::new();
    for name in names {
        output.push_str(name.as_str());
        output.push('\n');
    }
    writer
        .write_all(output.as_bytes())
        .await
        .context("failed to write the datasets")?;
    writer
        .flush()
        .await
        .context("failed to flush the datasets")?;
    Ok(())
}

/// Marks the datasets that `selection` selects among `live_datasets` as deleted, on `connection`.
///
/// # Type Parameters
///
/// * `ConnectionType` - The connection that marks the datasets.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatasetSelection::select`]'s errors.
/// * [`DatasetManagement::mark_dataset_deleted`]'s errors.
async fn mark_datasets_deleted<ConnectionType: DatasetManagement>(
    connection: &mut ConnectionType,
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

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use clap::CommandFactory;
    use clp_db::NewDataset;
    use clp_rust_utils::dataset::DatasetId;

    use super::*;

    /// A CLP database handle that records the names of the datasets it marks as deleted.
    #[derive(Default)]
    struct MockClpDb {
        marked_names: Vec<DatasetName>,
    }

    #[async_trait]
    impl DatasetManagement for MockClpDb {
        async fn create_or_get_dataset(
            &mut self,
            _dataset: &NewDataset,
        ) -> Result<DatasetId, clp_db::Error> {
            unimplemented!()
        }

        async fn mark_dataset_deleted(&mut self, name: &DatasetName) -> Result<(), clp_db::Error> {
            self.marked_names.push(name.clone());
            Ok(())
        }
    }

    #[test]
    fn args_are_valid() {
        Args::command().debug_assert();
    }

    #[tokio::test]
    async fn write_dataset_names_writes_each_name_on_its_own_line() -> anyhow::Result<()> {
        for (dataset_names, expected) in
            [(names(&["a", "b"]), &b"a\nb\n"[..]), (Vec::new(), &b""[..])]
        {
            let mut output = Vec::new();
            write_dataset_names(&mut output, &dataset_names).await?;
            assert_eq!(output, expected, "names: {dataset_names:?}");
        }
        Ok(())
    }

    #[test]
    fn dataset_selection_select_selects_live_datasets_or_rejects_unknown_ones() {
        let cases = [
            (
                DatasetSelection::All,
                names(&["a", "b"]),
                Ok(names(&["a", "b"])),
            ),
            (DatasetSelection::All, Vec::new(), Ok(Vec::new())),
            (
                DatasetSelection::Named(names(&["b"])),
                names(&["a", "b", "c"]),
                Ok(names(&["b"])),
            ),
            (
                DatasetSelection::Named(names(&["c", "a", "c"])),
                names(&["a", "b", "c"]),
                Ok(names(&["a", "c"])),
            ),
            (
                DatasetSelection::Named(names(&["x", "a", "y", "x"])),
                names(&["a", "b"]),
                Err(names(&["x", "y"])),
            ),
            (
                DatasetSelection::Named(names(&["a"])),
                Vec::new(),
                Err(names(&["a"])),
            ),
        ];
        for (selection, live_datasets, expected) in cases {
            let case = format!("selection: {selection:?}, live datasets: {live_datasets:?}");
            assert_eq!(
                selection.select(live_datasets).map_err(|error| error.names),
                expected,
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn mark_datasets_deleted_marks_nothing_if_a_dataset_is_unknown() -> anyhow::Result<()> {
        let mut clp_db = MockClpDb::default();
        let error = mark_datasets_deleted(
            &mut clp_db,
            DatasetSelection::Named(names(&["a", "x"])),
            names(&["a", "b"]),
        )
        .await
        .expect_err("marking an unknown dataset should fail");
        assert_eq!(
            error.downcast::<UnknownDatasetsError>()?.names,
            names(&["x"])
        );
        assert_eq!(clp_db.marked_names, names(&[]));
        Ok(())
    }

    #[tokio::test]
    async fn mark_datasets_deleted_marks_only_the_selected_datasets_once_in_live_order()
    -> anyhow::Result<()> {
        let mut clp_db = MockClpDb::default();
        mark_datasets_deleted(
            &mut clp_db,
            DatasetSelection::Named(names(&["c", "a", "c"])),
            names(&["a", "b", "c"]),
        )
        .await?;
        assert_eq!(clp_db.marked_names, names(&["a", "c"]));
        Ok(())
    }

    fn names(values: &[&str]) -> Vec<DatasetName> {
        values
            .iter()
            .map(|value| value.parse().expect("test dataset names should be valid"))
            .collect()
    }
}
