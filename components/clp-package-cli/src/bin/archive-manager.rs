//! `archive-manager`: finds the clp-s archives of a dataset, or deletes clp-s archives from the
//! shared metadata tables and from the filesystem.

use std::collections::HashMap;
use std::collections::HashSet;
use std::hash::Hash;
use std::num::NonZeroU32;
use std::num::ParseIntError;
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
use clp_rust_utils::archive::ParseArchiveUuidError;
use clp_rust_utils::clp_config::package::config::ArchiveOutputStorage;
use clp_rust_utils::clp_config::package::config::Config;
use clp_rust_utils::clp_config::package::config::Database as DatabaseConfig;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::ReversedTimeRangeError;
use clp_rust_utils::job_config::TimeRange;
use clp_rust_utils::serde::yaml;
use tokio::io::AsyncWrite;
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
#[derive(Debug, PartialEq)]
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
    /// * [`InvalidArgsError::DatasetWithArchiveIds`] if `dataset` is given with archive IDs.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`str::parse`]'s errors, which become [`InvalidArgsError::InvalidArchiveId`] for an
    ///   archive ID that isn't an unsigned integer, and [`InvalidArgsError::InvalidArchiveUuid`]
    ///   for an invalid UUID.
    /// * [`TimeRange::new`]'s errors, as [`InvalidArgsError::ReversedTimeRange`].
    fn new(dataset: Option<DatasetName>, command: Command) -> Result<Self, InvalidArgsError> {
        let operation = match command {
            Command::Find { begin_ts, end_ts } => Self::Find {
                dataset: dataset.unwrap_or_default(),
                time_range: TimeRange::new(begin_ts, end_ts)
                    .map_err(InvalidArgsError::ReversedTimeRange)?,
            },
            Command::Del { dry_run, command } => {
                let selection = match command {
                    DelCommand::ByIds { uuid: false, ids } => {
                        if dataset.is_some() {
                            return Err(InvalidArgsError::DatasetWithArchiveIds);
                        }
                        Selection::Ids {
                            ids: ids
                                .into_iter()
                                .map(|id| match id.parse() {
                                    Ok(raw_id) => Ok(ArchiveId::new(raw_id)),
                                    Err(source) => Err(InvalidArgsError::InvalidArchiveId {
                                        value: id,
                                        source,
                                    }),
                                })
                                .collect::<Result<_, _>>()?,
                        }
                    }
                    DelCommand::ByIds { uuid: true, ids } => Selection::Uuids {
                        dataset: dataset.unwrap_or_default(),
                        uuids: ids
                            .iter()
                            .map(|uuid| uuid.parse().map_err(InvalidArgsError::InvalidArchiveUuid))
                            .collect::<Result<_, _>>()?,
                    },
                    DelCommand::ByFilter { begin_ts, end_ts } => Selection::TimeRange {
                        dataset: dataset.unwrap_or_default(),
                        time_range: TimeRange::new(Some(begin_ts), Some(end_ts))
                            .map_err(InvalidArgsError::ReversedTimeRange)?,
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
#[derive(Debug, PartialEq)]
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

/// An error returned when the command-line arguments don't request a valid operation.
#[derive(Debug, thiserror::Error)]
enum InvalidArgsError {
    #[error(
        "`--dataset` can't be used with archive IDs, which identify archives across datasets; to \
         delete the archives of a dataset by UUID, pass `--uuid`"
    )]
    DatasetWithArchiveIds,

    #[error("invalid archive ID {value:?}: {source} (to delete archives by UUID, pass `--uuid`)")]
    InvalidArchiveId {
        value: String,
        source: ParseIntError,
    },

    #[error(transparent)]
    InvalidArchiveUuid(ParseArchiveUuidError),

    #[error(transparent)]
    ReversedTimeRange(ReversedTimeRangeError),
}

/// An archive, and the path of its directory or file on the filesystem.
#[derive(Debug, PartialEq)]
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
#[derive(Debug, PartialEq)]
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
    write_archives(&mut tokio::io::stdout(), &archives).await
}

/// Writes the ID and the UUID of each of `archives` to `writer`, separated by a tab, on its own
/// line.
///
/// # Type Parameters
///
/// * `WriterType` - The writer of the archives.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`AsyncWriteExt::write_all`]'s errors.
/// * [`AsyncWriteExt::flush`]'s errors.
async fn write_archives<WriterType: AsyncWrite + Unpin>(
    writer: &mut WriterType,
    archives: &[StoredArchive],
) -> anyhow::Result<()> {
    let mut output = String::new();
    for archive in archives {
        output.push_str(&archive.id.to_string());
        output.push('\t');
        output.push_str(&archive.uuid.to_string());
        output.push('\n');
    }
    writer
        .write_all(output.as_bytes())
        .await
        .context("failed to write the archives")?;
    writer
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
/// # Type Parameters
///
/// * `ClpDbType` - The CLP database handle that the archives are found and deleted on.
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
async fn find_and_delete_archives<
    ClpDbType: ArchiveLookup + ArchiveManagement + DatasetLookup + Send,
>(
    clp_db: &mut ClpDbType,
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
/// # Type Parameters
///
/// * `ClpDbType` - The CLP database handle that the archives are found on.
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
async fn find_archives_to_delete<ClpDbType: ArchiveLookup + DatasetLookup + Send>(
    clp_db: &mut ClpDbType,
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

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use clp_db::ArchiveTimestampRange;
    use clp_db::ArchiveToQuery;
    use clp_db::NewArchive;
    use clp_rust_utils::clp_config::AwsAuthentication;
    use clp_rust_utils::clp_config::S3Config;
    use clp_rust_utils::dataset::DatasetConfig;
    use clp_rust_utils::job_config::CompressionJobId;
    use non_empty_string::NonEmptyString;

    use super::*;

    const UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";

    const LOGS_ID: DatasetId = DatasetId::new(1);
    const METRICS_ID: DatasetId = DatasetId::new(2);

    const ID_10: ArchiveId = ArchiveId::new(10);
    const ID_20: ArchiveId = ArchiveId::new(20);
    const ID_30: ArchiveId = ArchiveId::new(30);

    const UUID_10: ArchiveUuid = ArchiveUuid::from_bytes([0x10; 16]);
    const UUID_20: ArchiveUuid = ArchiveUuid::from_bytes([0x20; 16]);
    const UUID_30: ArchiveUuid = ArchiveUuid::from_bytes([0x30; 16]);

    /// A CLP database handle with canned datasets and archives that records the calls it gets.
    struct MockClpDb {
        datasets: Vec<TestDataset>,
        archives: Vec<TestArchive>,

        /// The archives that a concurrent deleter deleted first, which
        /// [`ArchiveManagement::delete_archives`] doesn't count as deleted.
        concurrently_deleted_ids: Vec<ArchiveId>,

        calls: Vec<Call>,
    }

    impl MockClpDb {
        /// Factory function.
        ///
        /// # Returns
        ///
        /// A CLP database handle with `datasets` and `archives` that hasn't got any call yet.
        fn new(datasets: Vec<TestDataset>, archives: Vec<TestArchive>) -> Self {
            Self {
                datasets,
                archives,
                concurrently_deleted_ids: Vec::new(),
                calls: Vec::new(),
            }
        }

        /// Factory function.
        ///
        /// # Returns
        ///
        /// A CLP database handle with the datasets `logs`, stored at `/data/logs`, and `metrics`,
        /// stored at the relative `var/data/metrics`; archive [`ID_10`] of `logs`; and archives
        /// [`ID_20`] and [`ID_30`] of `metrics`.
        fn with_logs_and_metrics() -> Self {
            Self::new(
                vec![
                    TestDataset {
                        id: LOGS_ID,
                        name: "logs",
                        archive_storage_path: "/data/logs",
                    },
                    TestDataset {
                        id: METRICS_ID,
                        name: "metrics",
                        archive_storage_path: "var/data/metrics",
                    },
                ],
                [
                    (ID_10, LOGS_ID, UUID_10),
                    (ID_20, METRICS_ID, UUID_20),
                    (ID_30, METRICS_ID, UUID_30),
                ]
                .map(|(id, dataset_id, uuid)| TestArchive {
                    id,
                    dataset_id,
                    uuid,
                })
                .into(),
            )
        }

        /// # Returns
        ///
        /// The canned datasets that `is_selected` selects.
        fn datasets(&self, mut is_selected: impl FnMut(&Dataset) -> bool) -> Vec<Dataset> {
            self.datasets
                .iter()
                .map(|dataset| Dataset {
                    id: dataset.id,
                    name: dataset
                        .name
                        .parse()
                        .expect("test dataset names should be valid"),
                    config: DatasetConfig {
                        archive_storage_path: dataset.archive_storage_path.to_owned(),
                        retention_period_minutes: None,
                    },
                })
                .filter(|dataset| is_selected(dataset))
                .collect()
        }

        /// # Returns
        ///
        /// The canned archives that `is_selected` selects.
        fn archives(
            &self,
            mut is_selected: impl FnMut(&ArchiveForView) -> bool,
        ) -> Vec<ArchiveForView> {
            self.archives
                .iter()
                .map(|archive| ArchiveForView {
                    id: archive.id,
                    dataset_id: archive.dataset_id,
                    uuid: archive.uuid,
                    timestamp_range: ArchiveTimestampRange::WITHOUT_TIMESTAMPS,
                })
                .filter(|archive| is_selected(archive))
                .collect()
        }
    }

    #[async_trait]
    impl DatasetLookup for MockClpDb {
        async fn get_datasets(&mut self) -> Result<Vec<Dataset>, clp_db::Error> {
            self.calls.push(Call::GetDatasets);
            Ok(self.datasets(|_| true))
        }

        async fn get_dataset_by_name(
            &mut self,
            name: &DatasetName,
        ) -> Result<Option<Dataset>, clp_db::Error> {
            self.calls
                .push(Call::GetDatasetByName { name: name.clone() });
            Ok(self.datasets(|dataset| dataset.name == *name).pop())
        }

        async fn get_dataset_ids_by_names(
            &mut self,
            _names: &[DatasetName],
        ) -> Result<HashMap<DatasetName, DatasetId>, clp_db::Error> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl ArchiveLookup for MockClpDb {
        async fn find_archives_for_query(
            &mut self,
            _dataset_id: DatasetId,
            _time_range: &TimeRange,
            _retention_cutoff_millisecs: Option<i64>,
        ) -> Result<Vec<ArchiveToQuery>, clp_db::Error> {
            unimplemented!()
        }

        async fn find_archives_by_time_range(
            &mut self,
            dataset_id: DatasetId,
            time_range: &TimeRange,
        ) -> Result<Vec<ArchiveForView>, clp_db::Error> {
            self.calls.push(Call::FindArchivesByTimeRange {
                dataset_id,
                time_range: *time_range,
            });
            Ok(self.archives(|archive| archive.dataset_id == dataset_id))
        }

        async fn find_archives_by_ids(
            &mut self,
            ids: &[ArchiveId],
        ) -> Result<HashMap<ArchiveId, ArchiveForView>, clp_db::Error> {
            self.calls
                .push(Call::FindArchivesByIds { ids: ids.to_vec() });
            Ok(self
                .archives(|archive| ids.contains(&archive.id))
                .into_iter()
                .map(|archive| (archive.id, archive))
                .collect())
        }

        async fn find_archive_ids_by_uuids(
            &mut self,
            dataset_id: DatasetId,
            uuids: &[ArchiveUuid],
        ) -> Result<HashMap<ArchiveUuid, ArchiveId>, clp_db::Error> {
            self.calls.push(Call::FindArchiveIdsByUuids {
                dataset_id,
                uuids: uuids.to_vec(),
            });
            Ok(self
                .archives(|archive| {
                    archive.dataset_id == dataset_id && uuids.contains(&archive.uuid)
                })
                .into_iter()
                .map(|archive| (archive.uuid, archive.id))
                .collect())
        }
    }

    #[async_trait]
    impl ArchiveManagement for MockClpDb {
        async fn insert_archives(
            &mut self,
            _dataset_id: DatasetId,
            _compression_job_id: CompressionJobId,
            _archives: &[NewArchive],
        ) -> Result<(), clp_db::Error> {
            unimplemented!()
        }

        async fn delete_archives(&mut self, ids: &[ArchiveId]) -> Result<u64, clp_db::Error> {
            self.calls.push(Call::DeleteArchives { ids: ids.to_vec() });
            let num_deleted = self
                .archives(|archive| {
                    ids.contains(&archive.id)
                        && !self.concurrently_deleted_ids.contains(&archive.id)
                })
                .len();
            Ok(u64::try_from(num_deleted).expect("the number of test archives should fit a `u64`"))
        }
    }

    /// A canned live dataset of [`MockClpDb`].
    struct TestDataset {
        id: DatasetId,
        name: &'static str,
        archive_storage_path: &'static str,
    }

    /// A canned archive of [`MockClpDb`].
    struct TestArchive {
        id: ArchiveId,
        dataset_id: DatasetId,
        uuid: ArchiveUuid,
    }

    /// A call that [`MockClpDb`] gets, with its arguments.
    #[derive(Debug, PartialEq)]
    enum Call {
        GetDatasets,
        GetDatasetByName {
            name: DatasetName,
        },
        FindArchivesByTimeRange {
            dataset_id: DatasetId,
            time_range: TimeRange,
        },
        FindArchivesByIds {
            ids: Vec<ArchiveId>,
        },
        FindArchiveIdsByUuids {
            dataset_id: DatasetId,
            uuids: Vec<ArchiveUuid>,
        },
        DeleteArchives {
            ids: Vec<ArchiveId>,
        },
    }

    #[test]
    fn args_are_valid() {
        Args::command().debug_assert();
    }

    #[test]
    fn operation_new_validates_the_arguments() -> anyhow::Result<()> {
        let logs: DatasetName = "logs".parse()?;
        let uuid: ArchiveUuid = UUID.parse()?;
        let cases = [
            (
                &["find"][..],
                Operation::Find {
                    dataset: DatasetName::default(),
                    time_range: TimeRange::default(),
                },
            ),
            (
                &[
                    "--dataset",
                    "logs",
                    "find",
                    "--begin-ts",
                    "-5",
                    "--end-ts",
                    "10",
                ],
                Operation::Find {
                    dataset: logs.clone(),
                    time_range: TimeRange::new(Some(-5), Some(10))?,
                },
            ),
            (
                &["del", "by-ids", "42", "1", "42"],
                Operation::Delete {
                    selection: Selection::Ids {
                        ids: [42, 1, 42].map(ArchiveId::new).to_vec(),
                    },
                    is_dry_run: false,
                },
            ),
            (
                &["del", "--dry-run", "by-ids", "--uuid", UUID],
                Operation::Delete {
                    selection: Selection::Uuids {
                        dataset: DatasetName::default(),
                        uuids: vec![uuid],
                    },
                    is_dry_run: true,
                },
            ),
            (
                &["--dataset", "logs", "del", "by-ids", "--uuid", UUID],
                Operation::Delete {
                    selection: Selection::Uuids {
                        dataset: logs.clone(),
                        uuids: vec![uuid],
                    },
                    is_dry_run: false,
                },
            ),
            (
                &["del", "by-filter", "-1", "-1"],
                Operation::Delete {
                    selection: Selection::TimeRange {
                        dataset: DatasetName::default(),
                        time_range: TimeRange::new(Some(-1), Some(-1))?,
                    },
                    is_dry_run: false,
                },
            ),
            (
                &[
                    "--dataset",
                    "logs",
                    "del",
                    "--dry-run",
                    "by-filter",
                    "0",
                    "1",
                ],
                Operation::Delete {
                    selection: Selection::TimeRange {
                        dataset: logs,
                        time_range: TimeRange::new(Some(0), Some(1))?,
                    },
                    is_dry_run: true,
                },
            ),
        ];
        for (command_line, expected) in cases {
            assert_eq!(parse(command_line)?, expected, "{command_line:?}");
        }
        Ok(())
    }

    #[test]
    fn operation_new_rejects_invalid_arguments() {
        type IsExpectedError = fn(&InvalidArgsError) -> bool;

        let cases: [(&[&str], IsExpectedError); 6] = [
            (&["--dataset", "default", "del", "by-ids", "1"], |error| {
                matches!(error, InvalidArgsError::DatasetWithArchiveIds)
            }),
            (&["--dataset", "logs", "del", "by-ids", UUID], |error| {
                matches!(error, InvalidArgsError::DatasetWithArchiveIds)
            }),
            (&["del", "by-ids", "1", UUID], |error| {
                matches!(
                    error,
                    InvalidArgsError::InvalidArchiveId { value, .. } if value == UUID
                )
            }),
            (&["del", "by-ids", "--uuid", UUID, "1"], |error| {
                matches!(error, InvalidArgsError::InvalidArchiveUuid(_))
            }),
            (&["find", "--begin-ts", "2", "--end-ts", "1"], |error| {
                matches!(error, InvalidArgsError::ReversedTimeRange(_))
            }),
            (&["del", "by-filter", "2", "1"], |error| {
                matches!(error, InvalidArgsError::ReversedTimeRange(_))
            }),
        ];
        for (command_line, is_expected_error) in cases {
            let error = parse(command_line).expect_err("the arguments should be rejected");
            assert!(is_expected_error(&error), "{command_line:?}: {error:?}");
        }
    }

    #[test]
    fn check_fs_storage_accepts_only_the_filesystem() {
        let s3_storage = ArchiveOutputStorage::S3 {
            staging_directory: "/var/data/staged-archives".to_owned(),
            s3_config: S3Config {
                bucket: NonEmptyString::new("bucket".to_owned()).expect("should be non-empty"),
                region_code: None,
                key_prefix: NonEmptyString::new("prefix/".to_owned()).expect("should be non-empty"),
                endpoint_url: None,
                aws_authentication: AwsAuthentication::Default,
            },
        };
        for (storage, is_supported) in
            [(ArchiveOutputStorage::default(), true), (s3_storage, false)]
        {
            assert_eq!(
                check_fs_storage(&storage).is_ok(),
                is_supported,
                "{storage:?}"
            );
        }
    }

    #[tokio::test]
    async fn write_archives_writes_each_archive_on_its_own_line() -> anyhow::Result<()> {
        let uuid: ArchiveUuid = UUID.parse()?;
        let other_uuid = ArchiveUuid::from_bytes([0x10; 16]);
        let cases = [
            (
                vec![(7, uuid), (8, other_uuid)],
                format!("7\t{UUID}\n8\t10101010-1010-1010-1010-101010101010\n"),
            ),
            (Vec::new(), String::new()),
        ];
        for (archives, expected) in cases {
            let archives: Vec<StoredArchive> = archives
                .into_iter()
                .map(|(raw_id, uuid)| StoredArchive {
                    id: ArchiveId::new(raw_id),
                    uuid,
                    path: PathBuf::from("/var/data/archives"),
                })
                .collect();
            let mut output = Vec::new();
            write_archives(&mut output, &archives).await?;
            assert_eq!(String::from_utf8(output)?, expected, "{archives:?}");
        }
        Ok(())
    }

    #[test]
    fn split_found_and_missing_keeps_the_first_occurrence_of_each_key() {
        let cases = [
            (
                vec![4, 1, 2, 1, 3, 4, 2],
                (vec!["one", "three"], vec![4, 2]),
            ),
            (vec![3, 1], (vec!["three", "one"], Vec::new())),
            (vec![2, 2], (Vec::new(), vec![2])),
            (Vec::new(), (Vec::new(), Vec::new())),
        ];
        for (requested, expected) in cases {
            let found = HashMap::from([(1, "one"), (3, "three"), (5, "five")]);
            assert_eq!(
                split_found_and_missing(&requested, found),
                expected,
                "{requested:?}"
            );
        }
    }

    #[test]
    fn resolve_archive_storage_path_resolves_a_relative_path_against_clp_home() {
        let clp_home = Some(Path::new("/opt/clp"));
        let cases = [
            ("/data/logs", clp_home, Some("/data/logs")),
            ("/data/logs", None, Some("/data/logs")),
            (
                "var/data/archives/default",
                clp_home,
                Some("/opt/clp/var/data/archives/default"),
            ),
            ("var/data/archives/default", None, None),
            ("var/data/archives/default", Some(Path::new("")), None),
        ];
        for (archive_storage_path, clp_home, expected) in cases {
            assert_eq!(
                resolve_archive_storage_path(archive_storage_path, clp_home).ok(),
                expected.map(PathBuf::from),
                "{archive_storage_path:?}, {clp_home:?}"
            );
        }
    }

    #[tokio::test]
    async fn find_and_delete_archives_deletes_the_selected_archives() -> anyhow::Result<()> {
        let id_99 = ArchiveId::new(99);
        let time_range = TimeRange::new(Some(0), Some(100))?;
        let stored = |id, uuid: ArchiveUuid, storage_path: &str| StoredArchive {
            id,
            uuid,
            path: Path::new(storage_path).join(uuid.to_string()),
        };
        let cases = [
            (
                Selection::Ids {
                    ids: vec![ID_20, id_99, ID_10, ID_20],
                },
                vec![
                    stored(ID_20, UUID_20, "/opt/clp/var/data/metrics"),
                    stored(ID_10, UUID_10, "/data/logs"),
                ],
                vec![
                    Call::FindArchivesByIds {
                        ids: vec![ID_20, id_99, ID_10, ID_20],
                    },
                    Call::GetDatasets,
                    Call::DeleteArchives {
                        ids: vec![ID_20, ID_10],
                    },
                ],
            ),
            (
                Selection::Uuids {
                    dataset: "logs".parse()?,
                    uuids: vec![UUID_20, UUID_10],
                },
                vec![stored(ID_10, UUID_10, "/data/logs")],
                vec![
                    Call::GetDatasetByName {
                        name: "logs".parse()?,
                    },
                    Call::FindArchiveIdsByUuids {
                        dataset_id: LOGS_ID,
                        uuids: vec![UUID_20, UUID_10],
                    },
                    Call::FindArchivesByIds { ids: vec![ID_10] },
                    Call::GetDatasets,
                    Call::DeleteArchives { ids: vec![ID_10] },
                ],
            ),
            (
                Selection::TimeRange {
                    dataset: "metrics".parse()?,
                    time_range,
                },
                vec![
                    stored(ID_20, UUID_20, "/opt/clp/var/data/metrics"),
                    stored(ID_30, UUID_30, "/opt/clp/var/data/metrics"),
                ],
                vec![
                    Call::GetDatasetByName {
                        name: "metrics".parse()?,
                    },
                    Call::FindArchivesByTimeRange {
                        dataset_id: METRICS_ID,
                        time_range,
                    },
                    Call::DeleteArchives {
                        ids: vec![ID_20, ID_30],
                    },
                ],
            ),
        ];
        for (selection, expected_archives, expected_calls) in cases {
            let case = format!("{selection:?}");
            let mut clp_db = MockClpDb::with_logs_and_metrics();
            let expected = DeletedArchives {
                num_deleted: u64::try_from(expected_archives.len())?,
                archives: expected_archives,
            };
            assert_eq!(
                find_and_delete_archives(
                    &mut clp_db,
                    selection,
                    false,
                    Some(Path::new("/opt/clp"))
                )
                .await?,
                Some(expected),
                "{case}"
            );
            assert_eq!(clp_db.calls, expected_calls, "{case}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn find_and_delete_archives_returns_the_number_of_archives_that_it_deleted()
    -> anyhow::Result<()> {
        let mut clp_db = MockClpDb {
            concurrently_deleted_ids: vec![ID_20],
            ..MockClpDb::with_logs_and_metrics()
        };
        let deleted_archives = find_and_delete_archives(
            &mut clp_db,
            Selection::Ids {
                ids: vec![ID_10, ID_20],
            },
            false,
            Some(Path::new("/opt/clp")),
        )
        .await?
        .expect("the archives should be found");
        assert_eq!(deleted_archives.num_deleted, 1);
        assert_eq!(
            deleted_archives
                .archives
                .iter()
                .map(|archive| archive.id)
                .collect::<Vec<_>>(),
            [ID_10, ID_20]
        );
        Ok(())
    }

    #[tokio::test]
    async fn find_and_delete_archives_deletes_nothing_on_a_dry_run_or_without_archives()
    -> anyhow::Result<()> {
        let [logs_id, empty_id] = [DatasetId::new(1), DatasetId::new(2)];
        let [id_10, id_99] = [10, 99].map(ArchiveId::new);
        let uuid_99 = ArchiveUuid::from_bytes([0x99; 16]);
        let cases = [
            (
                Selection::Ids { ids: vec![id_10] },
                true,
                vec![
                    Call::FindArchivesByIds { ids: vec![id_10] },
                    Call::GetDatasets,
                ],
            ),
            (
                Selection::Ids { ids: vec![id_99] },
                false,
                vec![Call::FindArchivesByIds { ids: vec![id_99] }],
            ),
            (
                Selection::Uuids {
                    dataset: "logs".parse()?,
                    uuids: vec![uuid_99],
                },
                false,
                vec![
                    Call::GetDatasetByName {
                        name: "logs".parse()?,
                    },
                    Call::FindArchiveIdsByUuids {
                        dataset_id: logs_id,
                        uuids: vec![uuid_99],
                    },
                ],
            ),
            (
                Selection::TimeRange {
                    dataset: "empty".parse()?,
                    time_range: TimeRange::default(),
                },
                false,
                vec![
                    Call::GetDatasetByName {
                        name: "empty".parse()?,
                    },
                    Call::FindArchivesByTimeRange {
                        dataset_id: empty_id,
                        time_range: TimeRange::default(),
                    },
                ],
            ),
        ];
        for (selection, is_dry_run, expected_calls) in cases {
            let case = format!("{selection:?}, dry run: {is_dry_run}");
            let mut clp_db = MockClpDb::new(
                vec![
                    TestDataset {
                        id: logs_id,
                        name: "logs",
                        archive_storage_path: "/data/logs",
                    },
                    TestDataset {
                        id: empty_id,
                        name: "empty",
                        archive_storage_path: "/data/empty",
                    },
                ],
                vec![TestArchive {
                    id: id_10,
                    dataset_id: logs_id,
                    uuid: ArchiveUuid::from_bytes([0x10; 16]),
                }],
            );
            assert_eq!(
                find_and_delete_archives(&mut clp_db, selection, is_dry_run, None).await?,
                None,
                "{case}"
            );
            assert_eq!(clp_db.calls, expected_calls, "{case}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn find_and_delete_archives_fails_before_deleting_on_a_missing_dataset_or_clp_home()
    -> anyhow::Result<()> {
        let [missing, relative]: [DatasetName; 2] = ["missing".parse()?, "relative".parse()?];
        let relative_id = DatasetId::new(2);
        let [not_live_archive_id, relative_archive_id] = [10, 20].map(ArchiveId::new);
        let relative_path_error = "the archive storage path var/data/relative is relative, but \
                                   `CLP_HOME` isn't set or is empty";
        let cases = [
            (
                Selection::Uuids {
                    dataset: missing.clone(),
                    uuids: vec![UUID.parse()?],
                },
                "dataset `missing` doesn't exist",
                vec![Call::GetDatasetByName {
                    name: missing.clone(),
                }],
            ),
            (
                Selection::TimeRange {
                    dataset: missing.clone(),
                    time_range: TimeRange::default(),
                },
                "dataset `missing` doesn't exist",
                vec![Call::GetDatasetByName { name: missing }],
            ),
            (
                Selection::Ids {
                    ids: vec![not_live_archive_id],
                },
                "archive 10's dataset 3 isn't a live dataset",
                vec![
                    Call::FindArchivesByIds {
                        ids: vec![not_live_archive_id],
                    },
                    Call::GetDatasets,
                ],
            ),
            (
                Selection::Ids {
                    ids: vec![relative_archive_id],
                },
                relative_path_error,
                vec![
                    Call::FindArchivesByIds {
                        ids: vec![relative_archive_id],
                    },
                    Call::GetDatasets,
                ],
            ),
            (
                Selection::TimeRange {
                    dataset: relative.clone(),
                    time_range: TimeRange::default(),
                },
                relative_path_error,
                vec![
                    Call::GetDatasetByName { name: relative },
                    Call::FindArchivesByTimeRange {
                        dataset_id: relative_id,
                        time_range: TimeRange::default(),
                    },
                ],
            ),
        ];
        for (selection, expected_error, expected_calls) in cases {
            let case = format!("{selection:?}");
            let mut clp_db = MockClpDb::new(
                vec![
                    TestDataset {
                        id: DatasetId::new(1),
                        name: "logs",
                        archive_storage_path: "/data/logs",
                    },
                    TestDataset {
                        id: relative_id,
                        name: "relative",
                        archive_storage_path: "var/data/relative",
                    },
                ],
                vec![
                    TestArchive {
                        id: not_live_archive_id,
                        dataset_id: DatasetId::new(3),
                        uuid: UUID.parse()?,
                    },
                    TestArchive {
                        id: relative_archive_id,
                        dataset_id: relative_id,
                        uuid: ArchiveUuid::from_bytes([0x20; 16]),
                    },
                ],
            );
            let error = find_and_delete_archives(&mut clp_db, selection, false, None)
                .await
                .expect_err("the deletion should fail");
            assert_eq!(error.to_string(), expected_error, "{case}");
            assert_eq!(clp_db.calls, expected_calls, "{case}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn remove_archives_tries_every_archive_and_fails_if_any_fails() -> anyhow::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let directory = temp_dir.path().join("directory");
        tokio::fs::create_dir_all(directory.join("nested")).await?;
        let regular_file = temp_dir.path().join("regular-file");
        tokio::fs::write(&regular_file, b"data").await?;
        let file = temp_dir.path().join("file");
        tokio::fs::write(&file, b"data").await?;
        let archives: Vec<StoredArchive> = [
            directory.clone(),
            temp_dir.path().join("missing"),
            regular_file.join("under-a-file"),
            file.clone(),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, path)| StoredArchive {
            id: ArchiveId::new(u64::try_from(index).expect("the index should fit in a `u64`")),
            uuid: ArchiveUuid::from_bytes([0x10; 16]),
            path,
        })
        .collect();

        let error = remove_archives(&archives)
            .await
            .expect_err("removing an archive under a regular file should fail");
        assert_eq!(
            error.to_string(),
            "failed to delete 1 archives from disk, whose metadata is already deleted"
        );
        for path in [&directory, &file] {
            assert!(!tokio::fs::try_exists(path).await?, "{path:?}");
        }
        assert!(tokio::fs::try_exists(&regular_file).await?);

        remove_archives(&archives[..2]).await?;
        Ok(())
    }

    #[tokio::test]
    async fn remove_archive_removes_a_directory_a_file_or_a_symlink() -> anyhow::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let directory = temp_dir.path().join("directory");
        tokio::fs::create_dir_all(directory.join("nested")).await?;
        tokio::fs::write(directory.join("nested").join("file"), b"data").await?;
        let file = temp_dir.path().join("file");
        tokio::fs::write(&file, b"data").await?;
        let target = temp_dir.path().join("target");
        tokio::fs::create_dir_all(target.join("nested")).await?;
        tokio::fs::write(target.join("nested").join("file"), b"data").await?;
        let symlink = temp_dir.path().join("symlink");
        tokio::fs::symlink(&target, &symlink).await?;
        let dangling_symlink = temp_dir.path().join("dangling-symlink");
        tokio::fs::symlink(temp_dir.path().join("missing"), &dangling_symlink).await?;

        for path in [directory, file, symlink, dangling_symlink] {
            remove_archive(&path).await?;
            assert_eq!(
                tokio::fs::symlink_metadata(&path)
                    .await
                    .map_err(|error| error.kind())
                    .err(),
                Some(std::io::ErrorKind::NotFound),
                "{path:?}"
            );
        }
        assert!(tokio::fs::try_exists(target.join("nested").join("file")).await?);

        let error = remove_archive(&temp_dir.path().join("missing"))
            .await
            .expect_err("a missing archive should fail");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        Ok(())
    }

    /// # Returns
    ///
    /// The operation that `command_line`, without the program name and `--config`, requests, or the
    /// error that rejects it.
    ///
    /// # Panics
    ///
    /// Panics if clap can't parse `command_line`.
    fn parse(command_line: &[&str]) -> Result<Operation, InvalidArgsError> {
        let args = Args::try_parse_from(
            ["archive-manager", "--config", "clp-config.yaml"]
                .into_iter()
                .chain(command_line.iter().copied()),
        )
        .expect("the command line should parse");
        Operation::new(args.dataset, args.command)
    }
}
