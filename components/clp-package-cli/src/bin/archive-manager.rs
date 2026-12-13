//! `archive-manager`: finds the clp-s archives of a dataset, or deletes clp-s archives from the
//! shared metadata tables and from the filesystem.

use std::collections::HashMap;
use std::collections::HashSet;
use std::hash::Hash;
use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::CommandFactory;
use clap::Parser;
use clap::Subcommand;
use clap::error::ErrorKind;
use clp_db::ArchiveForView;
use clp_db::ArchiveLookup;
use clp_db::ArchiveManagement;
use clp_db::ClpDbClient;
use clp_db::ClpDbTransaction;
use clp_db::Dataset;
use clp_db::DatasetLookup;
use clp_package_cli::INTERRUPTED_EXIT_CODE;
use clp_package_cli::TerminationSignals;
use clp_package_cli::run_on_runtime;
use clp_package_cli::set_up_logging;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::clp_config::package::config::ArchiveOutputStorage;
use clp_rust_utils::clp_config::package::config::Config;
use clp_rust_utils::clp_config::package::config::Database as DatabaseConfig;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::TimeRange;
use clp_rust_utils::serde::yaml;
use tokio::io::AsyncWriteExt;

/// Command-line arguments for `archive-manager`.
#[derive(Parser)]
#[command(
    name = "archive-manager",
    version,
    about = "Lists the IDs of compressed archives, or deletes compressed archives."
)]
struct Args {
    /// The CLP package's config.
    #[arg(long, short, value_name = "PATH")]
    config: PathBuf,

    /// Enable debug logging.
    #[arg(long, short)]
    verbose: bool,

    /// The dataset that the archives belong to [default: default]. Not allowed with archive IDs,
    /// which identify archives across datasets.
    #[arg(long, value_name = "NAME")]
    dataset: Option<DatasetName>,

    #[command(subcommand)]
    command: Command,
}

/// The subcommands of `archive-manager`.
#[derive(Subcommand)]
enum Command {
    /// List the IDs and UUIDs of archives, writing each archive to stdout on its own line.
    Find {
        /// Time-range lower-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(long, value_name = "MILLISECS", allow_negative_numbers = true)]
        begin_ts: Option<i64>,

        /// Time-range upper-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(long, value_name = "MILLISECS", allow_negative_numbers = true)]
        end_ts: Option<i64>,
    },

    /// Delete archives from the database and the filesystem.
    Del {
        /// Only list the archives to delete, without deleting them.
        #[arg(long)]
        dry_run: bool,

        #[command(subcommand)]
        command: DelCommand,
    },
}

/// The subcommands of `archive-manager del`.
#[derive(Subcommand)]
enum DelCommand {
    /// Delete archives by ID.
    ByIds {
        /// Take the arguments as the UUIDs of archives of the dataset, instead of archive IDs.
        #[arg(long)]
        uuid: bool,

        /// The IDs of the archives to delete, or their UUIDs with `--uuid`.
        #[arg(value_name = "ID", required = true)]
        ids: Vec<String>,
    },

    /// Delete the archives that fall within the specified time range.
    ByFilter {
        /// Time-range lower-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(value_name = "BEGIN_TS", allow_negative_numbers = true)]
        begin_ts: i64,

        /// Time-range upper-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(value_name = "END_TS", allow_negative_numbers = true)]
        end_ts: i64,
    },
}

/// The operation that the command-line arguments request, validated.
#[derive(Debug)]
enum Operation {
    /// List the archives of `dataset` whose timestamp ranges lie within `time_range`.
    Find {
        dataset: DatasetName,
        time_range: TimeRange,
    },

    /// Delete the archives that `selection` selects, or only list them if `is_dry_run`.
    Delete {
        selection: Selection,
        is_dry_run: bool,
    },
}

impl Operation {
    /// Factory function.
    ///
    /// Validates `command` with the `--dataset` argument `dataset`. A missing dataset defaults to
    /// [`DatasetName::default`], except with archive IDs, which take none.
    ///
    /// # Returns
    ///
    /// The validated operation on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if:
    ///   * `dataset` is given with archive IDs; or
    ///   * an archive ID isn't a valid unsigned integer.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`str::parse`]'s errors, for an invalid UUID.
    /// * [`TimeRange::new`]'s errors.
    fn new(dataset: Option<DatasetName>, command: Command) -> anyhow::Result<Self> {
        let operation = match command {
            Command::Find { begin_ts, end_ts } => Self::Find {
                dataset: dataset.unwrap_or_default(),
                time_range: TimeRange::new(begin_ts, end_ts)?,
            },
            Command::Del { dry_run, command } => {
                let selection = match command {
                    DelCommand::ByIds { uuid: false, ids } => {
                        if dataset.is_some() {
                            anyhow::bail!(
                                "`--dataset` can't be used with archive IDs, which identify \
                                 archives across datasets; to delete the archives of a dataset by \
                                 UUID, pass `--uuid`"
                            );
                        }
                        Selection::Ids {
                            ids: ids
                                .into_iter()
                                .map(|id| match id.parse() {
                                    Ok(raw_id) => Ok(ArchiveId::new(raw_id)),
                                    Err(error) => Err(anyhow::anyhow!(
                                        "invalid archive ID {id:?}: {error} (to delete archives \
                                         by UUID, pass `--uuid`)"
                                    )),
                                })
                                .collect::<Result<_, _>>()?,
                        }
                    }
                    DelCommand::ByIds { uuid: true, ids } => Selection::Uuids {
                        dataset: dataset.unwrap_or_default(),
                        uuids: ids
                            .iter()
                            .map(|uuid| uuid.parse())
                            .collect::<Result<_, _>>()?,
                    },
                    DelCommand::ByFilter { begin_ts, end_ts } => Selection::TimeRange {
                        dataset: dataset.unwrap_or_default(),
                        time_range: TimeRange::new(Some(begin_ts), Some(end_ts))?,
                    },
                };
                Self::Delete {
                    selection,
                    is_dry_run: dry_run,
                }
            }
        };
        Ok(operation)
    }
}

/// The archives that a deletion selects.
#[derive(Debug)]
enum Selection {
    /// The archives with the given IDs, across datasets.
    Ids { ids: Vec<ArchiveId> },

    /// The archives of `dataset` with the given UUIDs.
    Uuids {
        dataset: DatasetName,
        uuids: Vec<ArchiveUuid>,
    },

    /// The archives of `dataset` whose timestamp ranges lie within `time_range`.
    TimeRange {
        dataset: DatasetName,
        time_range: TimeRange,
    },
}

/// An archive, and the path of its directory or file on the filesystem.
#[derive(Debug)]
struct StoredArchive {
    id: ArchiveId,
    uuid: ArchiveUuid,
    path: PathBuf,
}

impl StoredArchive {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// `archive`, stored under its dataset's resolved archive storage path `storage_path` and named
    /// after its UUID.
    fn new(archive: &ArchiveForView, storage_path: &Path) -> Self {
        Self {
            id: archive.id,
            uuid: archive.uuid,
            path: storage_path.join(archive.uuid.to_string()),
        }
    }
}

/// The archives whose metadata a deletion deleted.
#[derive(Debug)]
struct DeletedArchives {
    /// The archives found to delete.
    archives: Vec<StoredArchive>,

    /// The number of `archives` that the deletion deleted, which is lower than their number if a
    /// concurrent deleter deleted the others first.
    num_deleted: u64,
}

/// A deletion whose transaction has deleted the archives' metadata, but isn't committed yet.
///
/// # Type Parameters
///
/// * `'client` - The lifetime of the client that started the transaction.
#[must_use = "dropping the pending deletion rolls it back"]
struct PendingDeletion<'client> {
    transaction: ClpDbTransaction<'client>,
    deleted_archives: DeletedArchives,
}

impl<'client> PendingDeletion<'client> {
    /// Factory function.
    ///
    /// Starts a `READ COMMITTED` transaction, and runs [`find_and_delete_archives`] in it.
    ///
    /// # Returns
    ///
    /// The pending deletion, or `None` if there's nothing to commit, on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbClient::begin_read_committed`]'s errors.
    /// * [`find_and_delete_archives`]'s errors.
    ///
    /// # Cancel safety
    ///
    /// Dropping the future never deletes an archive: the uncommitted transaction rolls back. If the
    /// future is dropped while [`ClpDbClient::begin_read_committed`] is still starting the
    /// transaction, the connection may stay in an open transaction until it closes.
    async fn prepare(
        client: &'client ClpDbClient,
        selection: Selection,
        is_dry_run: bool,
        clp_home: Option<&Path>,
    ) -> anyhow::Result<Option<Self>> {
        let mut transaction = client
            .begin_read_committed()
            .await
            .context("failed to start a database transaction")?;
        let deleted_archives =
            find_and_delete_archives(&mut transaction, selection, is_dry_run, clp_home).await?;
        Ok(deleted_archives.map(|deleted_archives| Self {
            transaction,
            deleted_archives,
        }))
    }

    /// Commits the deletion, then runs [`remove_archives`] on its archives. Warns if a concurrent
    /// deleter deleted some of the archives first.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbTransaction::commit`]'s errors.
    /// * [`remove_archives`]'s errors.
    ///
    /// # Panics
    ///
    /// Panics if the number of archives doesn't fit in a `u64`.
    ///
    /// # Cancel safety
    ///
    /// This method isn't cancel safe. If the returned future is dropped after the commit, the
    /// archives that aren't removed from the filesystem yet are left there.
    async fn commit_and_remove(self) -> anyhow::Result<()> {
        let Self {
            transaction,
            deleted_archives:
                DeletedArchives {
                    archives,
                    num_deleted,
                },
        } = self;
        transaction
            .commit()
            .await
            .context("failed to commit the deletion of the archives from the database")?;
        tracing::info!("Deleted {num_deleted} archives from the database.");
        let num_found = u64::try_from(archives.len()).expect("a `usize` should fit in a `u64`");
        if num_deleted < num_found {
            tracing::warn!(
                "{} of the {num_found} archives found were already deleted from the database, \
                 likely by a concurrent deleter.",
                num_found - num_deleted
            );
        }
        remove_archives(&archives).await
    }
}

/// # Returns
///
/// The exit code of the archive manager: 0 if it succeeds, 1 if it fails, and
/// [`INTERRUPTED_EXIT_CODE`] if a signal interrupts it. Invalid arguments exit with code 2.
fn main() -> ExitCode {
    let Args {
        config,
        verbose,
        dataset,
        command,
    } = Args::parse();
    let operation = Operation::new(dataset, command).unwrap_or_else(|error| {
        Args::command()
            .error(ErrorKind::ValueValidation, error)
            .exit()
    });
    set_up_logging(env!("CARGO_CRATE_NAME"), verbose);
    let failure_message = match operation {
        Operation::Find { .. } => "Failed to find the archives.",
        Operation::Delete { .. } => "Failed to delete the archives.",
    };
    let outcome = yaml::from_path(&config)
        .with_context(|| format!("failed to read {}", config.display()))
        .and_then(|config| run_on_runtime(run(&config, operation)));
    match outcome {
        Ok(Ok(Some(Ok(())))) => ExitCode::SUCCESS,
        Ok(Ok(None)) => {
            tracing::warn!("The archive manager was interrupted.");
            ExitCode::from(INTERRUPTED_EXIT_CODE)
        }
        Ok(Ok(Some(Err(error))) | Err(error)) | Err(error) => {
            tracing::error!(error = % format_args!("{error:#}"), "{failure_message}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `operation` on the CLP database that the package config `config` configures.
///
/// SIGINT or SIGTERM interrupts the operation while it hasn't changed anything: while connecting,
/// during `find`, and during a deletion until its transaction commits. From the commit on, a
/// deletion runs to completion. Relative archive storage paths are resolved against `CLP_HOME`.
///
/// # Returns
///
/// The operation's result, or `None` if a signal interrupts it, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`check_fs_storage`]'s errors.
/// * [`TerminationSignals::listen`]'s errors.
async fn run(config: &Config, operation: Operation) -> anyhow::Result<Option<anyhow::Result<()>>> {
    check_fs_storage(&config.archive_output.storage)?;
    let clp_home = std::env::var_os("CLP_HOME").map(PathBuf::from);
    let mut signals = TerminationSignals::listen()?;
    let client = match signals.until_signal(connect(&config.database)).await {
        Some(Ok(client)) => client,
        Some(Err(error)) => return Ok(Some(Err(error))),
        None => return Ok(None),
    };
    match operation {
        Operation::Find {
            dataset,
            time_range,
        } => Ok(signals
            .until_signal(find(&client, &dataset, &time_range, clp_home.as_deref()))
            .await),
        Operation::Delete {
            selection,
            is_dry_run,
        } => {
            let deletion = match signals
                .until_signal(PendingDeletion::prepare(
                    &client,
                    selection,
                    is_dry_run,
                    clp_home.as_deref(),
                ))
                .await
            {
                Some(Ok(deletion)) => deletion,
                Some(Err(error)) => return Ok(Some(Err(error))),
                None => return Ok(None),
            };
            Ok(Some(match deletion {
                Some(deletion) => deletion.commit_and_remove().await,
                None => Ok(()),
            }))
        }
    }
}

/// Checks that `storage` stores archives on the filesystem, the only storage that the archive
/// manager supports.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if `storage` stores archives on S3.
fn check_fs_storage(storage: &ArchiveOutputStorage) -> anyhow::Result<()> {
    match storage {
        ArchiveOutputStorage::Fs { .. } => Ok(()),
        ArchiveOutputStorage::S3 { .. } => {
            anyhow::bail!("the archive manager doesn't support the `s3` archive storage type")
        }
    }
}

/// Connects to the CLP database that `database` configures, with the credentials from the
/// environment.
///
/// # Returns
///
/// A client of the CLP database on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`DatabaseCredentials::from_env`]'s errors.
/// * [`ClpDbClient::connect`]'s errors.
///
/// # Cancel safety
///
/// Dropping the future loses only the connections that it opened.
async fn connect(database: &DatabaseConfig) -> anyhow::Result<ClpDbClient> {
    const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

    let credentials =
        DatabaseCredentials::from_env().context("failed to read the database credentials")?;
    ClpDbClient::connect(database, &credentials, MAX_NUM_DB_CONNECTIONS)
        .await
        .context("failed to connect to the CLP database")
}

/// Finds the archives of `dataset` whose timestamp ranges lie within `time_range`, on `client`, and
/// writes them to stdout. Logs each archive that isn't on the filesystem, under its archive storage
/// path resolved against `clp_home`.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ClpDbClient::acquire`]'s errors.
/// * [`find_archives_by_time_range`]'s errors.
/// * [`write_archives`]'s errors.
///
/// # Cancel safety
///
/// It only reads from the database, but dropping the future while it writes to stdout may leave the
/// output truncated.
async fn find(
    client: &ClpDbClient,
    dataset: &DatasetName,
    time_range: &TimeRange,
    clp_home: Option<&Path>,
) -> anyhow::Result<()> {
    let mut connection = client
        .acquire()
        .await
        .context("failed to acquire a database connection")?;
    let archives =
        find_archives_by_time_range(&mut connection, dataset, time_range, clp_home).await?;
    if archives.is_empty() {
        tracing::info!("No archives found within the specified time range.");
        return Ok(());
    }
    tracing::info!(
        "Found {} archives within the specified time range.",
        archives.len()
    );
    for archive in &archives {
        let path = archive.path.display();
        match tokio::fs::try_exists(&archive.path).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                "Archive {} in the database not found on disk at {path}.",
                archive.id
            ),
            Err(error) => tracing::warn!(
                "Failed to check whether archive {} is on disk at {path}: {error}.",
                archive.id
            ),
        }
    }
    write_archives(&archives).await
}

/// Writes the ID and the UUID of each of `archives` to stdout, separated by a tab, on its own line.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`AsyncWriteExt::write_all`]'s errors.
/// * [`AsyncWriteExt::flush`]'s errors.
async fn write_archives(archives: &[StoredArchive]) -> anyhow::Result<()> {
    let mut output = String::new();
    for archive in archives {
        output.push_str(&archive.id.to_string());
        output.push('\t');
        output.push_str(&archive.uuid.to_string());
        output.push('\n');
    }
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(output.as_bytes())
        .await
        .context("failed to write the archives")?;
    stdout
        .flush()
        .await
        .context("failed to flush the archives")?;
    Ok(())
}

/// Finds the archives that `selection` selects on `clp_db`, with their archive storage paths
/// resolved against `clp_home`, and deletes their metadata unless `is_dry_run`. Logs the archive
/// IDs or UUIDs that `selection` names but that match no archive, and with `is_dry_run`, the
/// archives that would be deleted.
///
/// # Returns
///
/// The archives whose metadata is deleted, or `None` if `is_dry_run` or if no archive is found, on
/// success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`find_archives_to_delete`]'s errors.
/// * [`ArchiveManagement::delete_archives`]'s errors.
async fn find_and_delete_archives(
    clp_db: &mut ClpDbTransaction<'_>,
    selection: Selection,
    is_dry_run: bool,
    clp_home: Option<&Path>,
) -> anyhow::Result<Option<DeletedArchives>> {
    if is_dry_run {
        tracing::info!("Running in dry-run mode.");
    }
    let not_found_message = match selection {
        Selection::Ids { .. } => "No archives found with matching IDs.",
        Selection::Uuids { .. } => "No archives found with matching UUIDs.",
        Selection::TimeRange { .. } => "No archives found within the specified time range.",
    };
    let archives = find_archives_to_delete(clp_db, selection, clp_home).await?;
    if archives.is_empty() {
        tracing::info!("{not_found_message}");
        return Ok(None);
    }
    if is_dry_run {
        for archive in &archives {
            tracing::info!(
                "Would delete archive {} ({}) at {}.",
                archive.id,
                archive.uuid,
                archive.path.display()
            );
        }
        tracing::info!("Dry-run finished.");
        return Ok(None);
    }
    let ids: Vec<ArchiveId> = archives.iter().map(|archive| archive.id).collect();
    let num_deleted = clp_db
        .delete_archives(&ids)
        .await
        .context("failed to delete the archives from the database")?;
    Ok(Some(DeletedArchives {
        archives,
        num_deleted,
    }))
}

/// Finds the archives that `selection` selects on `clp_db`, with their archive storage paths
/// resolved against `clp_home`. Logs the archive IDs or UUIDs that `selection` names but that match
/// no archive.
///
/// # Returns
///
/// The selected archives, each once, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if a selected archive's dataset isn't among the live datasets.
///
/// ## Forwarded from calls
///
/// * [`find_archives_by_time_range`]'s errors.
/// * [`get_dataset`]'s errors.
/// * [`resolve_archive_storage_path`]'s errors.
/// * [`ArchiveLookup::find_archive_ids_by_uuids`]'s errors.
/// * [`ArchiveLookup::find_archives_by_ids`]'s errors.
/// * [`DatasetLookup::get_datasets`]'s errors.
async fn find_archives_to_delete(
    clp_db: &mut ClpDbTransaction<'_>,
    selection: Selection,
    clp_home: Option<&Path>,
) -> anyhow::Result<Vec<StoredArchive>> {
    let ids = match selection {
        Selection::Ids { ids } => ids,
        Selection::Uuids { dataset, uuids } => {
            let dataset = get_dataset(clp_db, &dataset).await?;
            let ids_by_uuid = clp_db
                .find_archive_ids_by_uuids(dataset.id, &uuids)
                .await
                .context("failed to find the archives by UUID")?;
            let (ids, missing_uuids) = split_found_and_missing(&uuids, ids_by_uuid);
            if !missing_uuids.is_empty() {
                let missing_uuids: Vec<String> =
                    missing_uuids.iter().map(ToString::to_string).collect();
                tracing::warn!(
                    "Archives with the following UUIDs don't exist in dataset `{}`: {}.",
                    dataset.name,
                    missing_uuids.join(", ")
                );
            }
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            ids
        }
        Selection::TimeRange {
            dataset,
            time_range,
        } => return find_archives_by_time_range(clp_db, &dataset, &time_range, clp_home).await,
    };

    let archives_by_id = clp_db
        .find_archives_by_ids(&ids)
        .await
        .context("failed to find the archives by ID")?;
    let (archives, missing_ids) = split_found_and_missing(&ids, archives_by_id);
    if !missing_ids.is_empty() {
        let missing_ids: Vec<String> = missing_ids.iter().map(ToString::to_string).collect();
        tracing::warn!(
            "Archives with the following IDs don't exist: {}.",
            missing_ids.join(", ")
        );
    }
    if archives.is_empty() {
        return Ok(Vec::new());
    }
    let datasets: HashMap<DatasetId, Dataset> = clp_db
        .get_datasets()
        .await
        .context("failed to read the datasets")?
        .into_iter()
        .map(|dataset| (dataset.id, dataset))
        .collect();
    archives
        .iter()
        .map(|archive| {
            let dataset = datasets.get(&archive.dataset_id).with_context(|| {
                format!(
                    "archive {}'s dataset {} isn't a live dataset",
                    archive.id, archive.dataset_id
                )
            })?;
            let storage_path =
                resolve_archive_storage_path(&dataset.config.archive_storage_path, clp_home)?;
            Ok(StoredArchive::new(archive, &storage_path))
        })
        .collect()
}

/// # Type Parameters
///
/// * `ClpDbType` - The CLP database handle that the archives are found on.
///
/// # Returns
///
/// The archives of the live dataset named `dataset` whose timestamp ranges lie within `time_range`,
/// with the dataset's archive storage path resolved against `clp_home`, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`get_dataset`]'s errors.
/// * [`resolve_archive_storage_path`]'s errors.
/// * [`ArchiveLookup::find_archives_by_time_range`]'s errors.
async fn find_archives_by_time_range<ClpDbType: ArchiveLookup + DatasetLookup + Send>(
    clp_db: &mut ClpDbType,
    dataset: &DatasetName,
    time_range: &TimeRange,
    clp_home: Option<&Path>,
) -> anyhow::Result<Vec<StoredArchive>> {
    let dataset = get_dataset(clp_db, dataset).await?;
    let archives = clp_db
        .find_archives_by_time_range(dataset.id, time_range)
        .await
        .context("failed to find the archives by time range")?;
    let storage_path =
        resolve_archive_storage_path(&dataset.config.archive_storage_path, clp_home)?;
    Ok(archives
        .iter()
        .map(|archive| StoredArchive::new(archive, &storage_path))
        .collect())
}

/// # Type Parameters
///
/// * `ClpDbType` - The CLP database handle that the dataset is read on.
///
/// # Returns
///
/// The live dataset named `name` on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if no live dataset is named `name`.
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_dataset_by_name`]'s errors.
async fn get_dataset<ClpDbType: DatasetLookup + Send>(
    clp_db: &mut ClpDbType,
    name: &DatasetName,
) -> anyhow::Result<Dataset> {
    let Some(dataset) = clp_db
        .get_dataset_by_name(name)
        .await
        .with_context(|| format!("failed to read dataset `{name}`"))?
    else {
        anyhow::bail!("dataset `{name}` doesn't exist");
    };
    Ok(dataset)
}

/// Resolves a dataset's `archive_storage_path` against `clp_home`, the package's home directory, if
/// it's relative.
///
/// # Returns
///
/// The resolved archive storage path on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if `archive_storage_path` is relative and `clp_home` is `None` or empty.
fn resolve_archive_storage_path(
    archive_storage_path: &str,
    clp_home: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    let path = Path::new(archive_storage_path);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let Some(clp_home) = clp_home.filter(|clp_home| !clp_home.as_os_str().is_empty()) else {
        anyhow::bail!(
            "the archive storage path {archive_storage_path} is relative, but `CLP_HOME` isn't \
             set or is empty"
        );
    };
    Ok(clp_home.join(path))
}

/// Splits the `requested` keys of a lookup by whether the lookup found a value for them.
///
/// # Type Parameters
///
/// * `KeyType` - The key that the lookup looks values up by.
/// * `ValueType` - The value that the lookup finds.
///
/// # Returns
///
/// A tuple containing:
///
/// * The values of `found` for the `requested` keys, each once, in the order of their keys' first
///   occurrence.
/// * The `requested` keys that aren't in `found`, each once, in the order of their first
///   occurrence.
fn split_found_and_missing<KeyType: Copy + Eq + Hash, ValueType>(
    requested: &[KeyType],
    mut found: HashMap<KeyType, ValueType>,
) -> (Vec<ValueType>, Vec<KeyType>) {
    let mut seen_keys = HashSet::new();
    let mut values = Vec::with_capacity(found.len());
    let mut missing_keys = Vec::new();
    for key in requested {
        if !seen_keys.insert(*key) {
            continue;
        }
        match found.remove(key) {
            Some(value) => values.push(value),
            None => missing_keys.push(*key),
        }
    }
    (values, missing_keys)
}

/// Removes each of `archives` from the filesystem with [`remove_archive`]. An archive that's not on
/// the filesystem is skipped, and a failure to remove one doesn't stop the others.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if an archive can't be removed from the filesystem.
async fn remove_archives(archives: &[StoredArchive]) -> anyhow::Result<()> {
    let mut num_failures = 0_usize;
    for archive in archives {
        let path = archive.path.display();
        match remove_archive(&archive.path).await {
            Ok(()) => tracing::info!("Deleted archive {} from disk at {path}.", archive.id),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => tracing::warn!(
                "Archive {} not found on disk at {path}. Skipping deletion.",
                archive.id
            ),
            Err(error) => {
                tracing::error!(
                    "Failed to delete archive {} from disk at {path}; its metadata has already \
                     been deleted: {error}.",
                    archive.id
                );
                num_failures += 1;
            }
        }
    }
    anyhow::ensure!(
        num_failures == 0,
        "failed to delete {num_failures} archives from disk, whose metadata is already deleted"
    );
    tracing::info!("Finished deleting archives from disk.");
    Ok(())
}

/// Removes the archive at `path` from the filesystem: a directory with everything in it, or a file.
/// A symlink is removed without following it.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`tokio::fs::symlink_metadata`]'s errors.
/// * [`tokio::fs::remove_dir_all`]'s errors.
/// * [`tokio::fs::remove_file`]'s errors.
async fn remove_archive(path: &Path) -> std::io::Result<()> {
    if tokio::fs::symlink_metadata(path).await?.is_dir() {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    }
}
