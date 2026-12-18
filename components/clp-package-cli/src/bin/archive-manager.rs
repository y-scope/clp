//! `archive-manager`: finds the clp-s archives of a dataset, or deletes clp-s archives from the
//! shared metadata tables and from the filesystem.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::fmt::Display;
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
use clp_rust_utils::archive::ArchiveTimestampRange;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::clp_config::package::config::ArchiveOutputStorage;
use clp_rust_utils::clp_config::package::config::Config;
use clp_rust_utils::clp_config::package::config::Database as DatabaseConfig;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::TimeRange;
use clp_rust_utils::serde::yaml;
use serde::Serialize;
use tokio::io::AsyncWriteExt;

/// Command-line arguments for `archive-manager`.
#[derive(Parser)]
#[command(
    name = "archive-manager",
    version,
    about = "Lists compressed archives, or deletes compressed archives, writing the archives to \
             stdout as JSON lines."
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
    /// List archives, writing each archive to stdout as a JSON object on its own line.
    ///
    /// Each object has the archive's `id`, `uuid`, `dataset`, and its `begin_ts` and `end_ts` as
    /// milliseconds from the UNIX epoch.
    Find {
        /// Time-range lower-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(long, value_name = "MILLISECS", allow_negative_numbers = true)]
        begin_ts: Option<i64>,

        /// Time-range upper-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(long, value_name = "MILLISECS", allow_negative_numbers = true)]
        end_ts: Option<i64>,
    },

    /// Delete archives from the database and the filesystem.
    ///
    /// Each archive deleted, or that would be deleted with `--dry-run`, is written to stdout in the
    /// same format as `find`.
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
    /// Delete archives by ID, or by UUID with `--uuid`.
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
        #[arg(long, value_name = "MILLISECS", allow_negative_numbers = true)]
        begin_ts: Option<i64>,

        /// Time-range upper-bound (inclusive) as milliseconds from the UNIX epoch.
        #[arg(long, value_name = "MILLISECS", allow_negative_numbers = true)]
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
    /// A missing `--dataset` argument `dataset` defaults to [`DatasetName::default`], except with
    /// archive IDs, which take none.
    ///
    /// # Returns
    ///
    /// The operation that `command` requests on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if `dataset` is given with archive IDs.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`str::parse`]'s errors, for an invalid archive ID or UUID.
    /// * [`TimeRange::new`]'s errors.
    fn new(dataset: Option<DatasetName>, command: Command) -> anyhow::Result<Self> {
        let (command, is_dry_run) = match command {
            Command::Find { begin_ts, end_ts } => {
                return Ok(Self::Find {
                    dataset: dataset.unwrap_or_default(),
                    time_range: TimeRange::new(begin_ts, end_ts)?,
                });
            }
            Command::Del { dry_run, command } => (command, dry_run),
        };
        let selection = match command {
            DelCommand::ByIds { uuid: false, ids } => {
                anyhow::ensure!(
                    dataset.is_none(),
                    "`--dataset` can't be used with archive IDs, which identify archives across \
                     datasets; to delete the archives of a dataset by UUID, pass `--uuid`"
                );
                Selection::Ids {
                    ids: ids
                        .iter()
                        .map(|id| {
                            id.parse().map(ArchiveId::new).with_context(|| {
                                format!(
                                    "invalid archive ID {id:?} (to delete archives by UUID, pass \
                                     `--uuid`)"
                                )
                            })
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
                time_range: TimeRange::new(begin_ts, Some(end_ts))?,
            },
        };
        Ok(Self::Delete {
            selection,
            is_dry_run,
        })
    }
}

/// The archives to look up.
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

/// The archives that a [`Selection`] selects.
#[derive(Debug)]
struct SelectedArchives {
    archives: Vec<StoredArchive>,

    /// The distinct archive storage directories of the archives' datasets.
    storage_dirs: Vec<ArchiveStorageDir>,
}

/// The directory that a dataset stores its archives in.
#[derive(Debug)]
struct ArchiveStorageDir {
    dataset: DatasetName,
    path: PathBuf,
}

impl ArchiveStorageDir {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The archive storage directory of `dataset` on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if the archive storage path of `dataset` isn't absolute.
    fn new(dataset: &Dataset) -> anyhow::Result<Self> {
        let path = PathBuf::from(&dataset.config.archive_storage_path);
        anyhow::ensure!(
            path.is_absolute(),
            "the archive storage path `{}` of dataset `{}` isn't absolute",
            path.display(),
            dataset.name
        );
        Ok(Self {
            dataset: dataset.name.clone(),
            path,
        })
    }

    /// Checks that the directory exists on the filesystem.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if the directory doesn't exist, or the path isn't a directory.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`tokio::fs::metadata`]'s errors.
    async fn ensure_exists(&self) -> anyhow::Result<()> {
        let path = self.path.display();
        let dataset = &self.dataset;
        let metadata = match tokio::fs::metadata(&self.path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => anyhow::bail!(
                "the archive storage directory `{path}` of dataset `{dataset}` doesn't exist"
            ),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to read the archive storage directory `{path}` of dataset \
                         `{dataset}`"
                    )
                });
            }
        };
        anyhow::ensure!(
            metadata.is_dir(),
            "the archive storage directory `{path}` of dataset `{dataset}` isn't a directory"
        );
        Ok(())
    }
}

/// An archive with its dataset's name, and the path of its directory or file on the filesystem.
#[derive(Debug)]
struct StoredArchive {
    id: ArchiveId,
    uuid: ArchiveUuid,
    dataset: DatasetName,
    timestamp_range: ArchiveTimestampRange,
    path: PathBuf,
}

impl StoredArchive {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// `archive`, stored in the archive storage directory `storage_dir` of its dataset and named
    /// after its UUID.
    fn new(archive: &ArchiveForView, storage_dir: &ArchiveStorageDir) -> Self {
        Self {
            id: archive.id,
            uuid: archive.uuid,
            dataset: storage_dir.dataset.clone(),
            timestamp_range: archive.timestamp_range,
            path: storage_dir.path.join(archive.uuid.to_string()),
        }
    }
}

/// An archive as a JSON object that `archive-manager` writes to stdout.
///
/// # Type Parameters
///
/// * `'archive` - The lifetime of the archive that the record describes.
#[derive(Serialize)]
struct ArchiveRecord<'archive> {
    id: ArchiveId,
    uuid: ArchiveUuid,
    dataset: &'archive DatasetName,
    begin_ts: i64,
    end_ts: i64,
}

impl<'archive> From<&'archive StoredArchive> for ArchiveRecord<'archive> {
    fn from(archive: &'archive StoredArchive) -> Self {
        Self {
            id: archive.id,
            uuid: archive.uuid,
            dataset: &archive.dataset,
            begin_ts: archive.timestamp_range.begin_timestamp_millisecs(),
            end_ts: archive.timestamp_range.end_timestamp_millisecs(),
        }
    }
}

/// A deletion whose transaction has deleted the archives' metadata, but isn't committed yet.
///
/// # Type Parameters
///
/// * `'client` - The lifetime of the client that started the transaction.
#[must_use = "dropping the pending deletion rolls it back"]
struct PendingDeletion<'client> {
    transaction: ClpDbTransaction<'client>,
    archives: Vec<StoredArchive>,
    num_deleted: u64,
}

impl<'client> PendingDeletion<'client> {
    /// Factory function.
    ///
    /// Finds the archives that `selection` selects and deletes their metadata, in one
    /// `READ COMMITTED` transaction on `client`. If `is_dry_run`, only logs the archives that would
    /// be deleted and writes them to stdout with [`write_archives`].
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
    /// * [`find_archives`]'s errors.
    /// * [`ArchiveStorageDir::ensure_exists`]'s errors.
    /// * [`write_archives`]'s errors.
    /// * [`ArchiveManagement::delete_archives`]'s errors.
    ///
    /// # Cancel safety
    ///
    /// Dropping the future never deletes an archive: the uncommitted transaction rolls back. If the
    /// future is dropped while [`ClpDbClient::begin_read_committed`] is still starting the
    /// transaction, the connection may stay in an open transaction until it closes. In a dry run,
    /// dropping the future while it writes to stdout may leave the output truncated.
    async fn prepare(
        client: &'client ClpDbClient,
        selection: &Selection,
        is_dry_run: bool,
    ) -> anyhow::Result<Option<Self>> {
        let mut transaction = client
            .begin_read_committed()
            .await
            .context("failed to start a database transaction")?;
        if is_dry_run {
            tracing::info!("Running in dry-run mode.");
        }
        let SelectedArchives {
            archives,
            storage_dirs,
        } = find_archives(&mut transaction, selection).await?;
        if archives.is_empty() {
            return Ok(None);
        }
        for storage_dir in &storage_dirs {
            storage_dir.ensure_exists().await?;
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
            write_archives(&archives).await?;
            tracing::info!("Dry-run finished.");
            return Ok(None);
        }
        let ids: Vec<ArchiveId> = archives.iter().map(|archive| archive.id).collect();
        let num_deleted = transaction
            .delete_archives(&ids)
            .await
            .context("failed to delete the archives from the database")?;
        Ok(Some(Self {
            transaction,
            archives,
            num_deleted,
        }))
    }

    /// Commits the deletion, then runs [`write_archives`] and [`remove_archives`] on its archives.
    /// The archives are removed even if writing them fails.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`anyhow::Error`] if both [`write_archives`] and [`remove_archives`] fail, with both of
    ///   their errors.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`ClpDbTransaction::commit`]'s errors.
    ///
    /// ## Forwarded from values
    ///
    /// * The write's errors, which are [`write_archives`]'s errors, if only the write fails.
    /// * The removal's errors, which are [`remove_archives`]'s errors, if only the removal fails.
    ///
    /// # Cancel safety
    ///
    /// This method isn't cancel safe. If the returned future is dropped after the commit, the
    /// archives that aren't removed from the filesystem yet are left there.
    async fn commit_and_remove(self) -> anyhow::Result<()> {
        self.transaction
            .commit()
            .await
            .context("failed to commit the deletion of the archives from the database")?;
        tracing::info!("Deleted {} archives from the database.", self.num_deleted);
        let write_result = write_archives(&self.archives).await;
        let remove_result = remove_archives(&self.archives).await;
        match (write_result, remove_result) {
            (Ok(()), Ok(())) => Ok(()),
            // yscope-linter: allow(errors-doc-opaque): `write_archives`'s or `remove_archives`'s
            // failure
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Err(write_error), Err(remove_error)) => {
                Err(anyhow::anyhow!("{write_error:#}; and {remove_error:#}"))
            }
        }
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
            .error(ErrorKind::ValueValidation, format!("{error:#}"))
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
/// deletion runs to completion.
///
/// # Returns
///
/// The operation's result, or `None` if a signal interrupts it, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if `config` doesn't store archives on the filesystem.
///
/// ## Forwarded from calls
///
/// * [`TerminationSignals::listen`]'s errors.
async fn run(config: &Config, operation: Operation) -> anyhow::Result<Option<anyhow::Result<()>>> {
    anyhow::ensure!(
        matches!(
            config.archive_output.storage,
            ArchiveOutputStorage::Fs { .. }
        ),
        "the archive manager doesn't support the `s3` archive storage type"
    );
    let mut signals = TerminationSignals::listen()?;
    let client = match signals.until_signal(connect(&config.database)).await {
        Some(Ok(client)) => client,
        Some(Err(error)) => return Ok(Some(Err(error))),
        None => return Ok(None),
    };
    let (selection, is_dry_run) = match operation {
        Operation::Find {
            dataset,
            time_range,
        } => {
            return Ok(signals
                .until_signal(find(&client, dataset, time_range))
                .await);
        }
        Operation::Delete {
            selection,
            is_dry_run,
        } => (selection, is_dry_run),
    };
    let deletion = match signals
        .until_signal(PendingDeletion::prepare(&client, &selection, is_dry_run))
        .await
    {
        Some(Ok(Some(deletion))) => deletion,
        Some(Ok(None)) => return Ok(Some(Ok(()))),
        Some(Err(error)) => return Ok(Some(Err(error))),
        None => return Ok(None),
    };
    Ok(Some(deletion.commit_and_remove().await))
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
/// writes them to stdout with [`write_archives`]. Logs each archive that isn't on the filesystem.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ClpDbClient::begin_read_committed`]'s errors.
/// * [`find_archives`]'s errors.
/// * [`write_archives`]'s errors.
///
/// # Cancel safety
///
/// It only reads from the database, but dropping the future while it writes to stdout may leave the
/// output truncated.
async fn find(
    client: &ClpDbClient,
    dataset: DatasetName,
    time_range: TimeRange,
) -> anyhow::Result<()> {
    let selection = Selection::TimeRange {
        dataset,
        time_range,
    };
    let archives = {
        let mut transaction = client
            .begin_read_committed()
            .await
            .context("failed to start a database transaction")?;
        find_archives(&mut transaction, &selection).await?.archives
    };
    if archives.is_empty() {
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

/// Writes each of `archives` to stdout as an [`ArchiveRecord`] JSON object on its own line.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`serde_json::to_writer`]'s errors.
/// * [`AsyncWriteExt::write_all`]'s errors.
/// * [`AsyncWriteExt::flush`]'s errors.
async fn write_archives(archives: &[StoredArchive]) -> anyhow::Result<()> {
    let mut output = Vec::new();
    for archive in archives {
        serde_json::to_writer(&mut output, &ArchiveRecord::from(archive))
            .with_context(|| format!("failed to serialize archive {}", archive.id))?;
        output.push(b'\n');
    }
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(&output)
        .await
        .context("failed to write the archives to stdout")?;
    stdout
        .flush()
        .await
        .context("failed to flush the archives to stdout")?;
    Ok(())
}

/// Finds the archives that `selection` selects on `clp_db`. Logs the archive IDs or UUIDs that
/// `selection` names but that match no archive, and whether no archive is found at all.
///
/// # Returns
///
/// The selected archives, each once, with their archive storage directories, on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if:
///   * `selection` names a dataset that isn't a live dataset; or
///   * a selected archive's dataset isn't a live dataset.
///
/// ## Forwarded from calls
///
/// * [`DatasetLookup::get_datasets`]'s errors.
/// * [`find_archives_by_ids`]'s errors.
/// * [`ArchiveLookup::find_archive_ids_by_uuids`]'s errors.
/// * [`ArchiveLookup::find_archives_by_time_range`]'s errors.
/// * [`ArchiveStorageDir::new`]'s errors.
async fn find_archives(
    clp_db: &mut ClpDbTransaction<'_>,
    selection: &Selection,
) -> anyhow::Result<SelectedArchives> {
    let datasets: HashMap<DatasetId, Dataset> = clp_db
        .get_datasets()
        .await
        .context("failed to read the datasets")?
        .into_iter()
        .map(|dataset| (dataset.id, dataset))
        .collect();
    let get_dataset = |name: &DatasetName| -> anyhow::Result<&Dataset> {
        let Some(dataset) = datasets.values().find(|dataset| dataset.name == *name) else {
            anyhow::bail!("dataset `{name}` doesn't exist");
        };
        Ok(dataset)
    };
    let (archives, not_found_message) = match selection {
        Selection::Ids { ids } => (
            find_archives_by_ids(clp_db, ids).await?,
            "No archives found with matching IDs.",
        ),
        Selection::Uuids { dataset, uuids } => {
            let dataset_id = get_dataset(dataset)?.id;
            let ids_by_uuid = clp_db
                .find_archive_ids_by_uuids(dataset_id, uuids)
                .await
                .context("failed to find the archives by UUID")?;
            let (ids, missing_uuids) = split_found_and_missing(uuids, ids_by_uuid);
            if !missing_uuids.is_empty() {
                tracing::warn!(
                    "Archives with the following UUIDs don't exist in dataset `{dataset}`: {}.",
                    missing_uuids.join(", ")
                );
            }
            (
                find_archives_by_ids(clp_db, &ids).await?,
                "No archives found with matching UUIDs.",
            )
        }
        Selection::TimeRange {
            dataset,
            time_range,
        } => (
            clp_db
                .find_archives_by_time_range(get_dataset(dataset)?.id, time_range)
                .await
                .context("failed to find the archives by time range")?,
            "No archives found within the specified time range.",
        ),
    };
    if archives.is_empty() {
        tracing::info!("{not_found_message}");
    }
    let mut storage_dirs: HashMap<DatasetId, ArchiveStorageDir> = HashMap::new();
    let mut stored_archives = Vec::with_capacity(archives.len());
    for archive in &archives {
        let storage_dir = match storage_dirs.entry(archive.dataset_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let Some(dataset) = datasets.get(&archive.dataset_id) else {
                    anyhow::bail!(
                        "archive {}'s dataset {} isn't a live dataset",
                        archive.id,
                        archive.dataset_id
                    );
                };
                entry.insert(ArchiveStorageDir::new(dataset)?)
            }
        };
        stored_archives.push(StoredArchive::new(archive, storage_dir));
    }
    let mut storage_dirs: Vec<ArchiveStorageDir> = storage_dirs.into_values().collect();
    storage_dirs.sort_by(|lhs, rhs| lhs.path.cmp(&rhs.path));
    storage_dirs.dedup_by(|lhs, rhs| lhs.path == rhs.path);
    Ok(SelectedArchives {
        archives: stored_archives,
        storage_dirs,
    })
}

/// Finds the archives with the given `ids` on `clp_db`. Logs the IDs that match no archive.
///
/// # Returns
///
/// The archives among `ids`, each once, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`ArchiveLookup::find_archives_by_ids`]'s errors.
async fn find_archives_by_ids(
    clp_db: &mut ClpDbTransaction<'_>,
    ids: &[ArchiveId],
) -> anyhow::Result<Vec<ArchiveForView>> {
    let archives_by_id = clp_db
        .find_archives_by_ids(ids)
        .await
        .context("failed to find the archives by ID")?;
    let (archives, missing_ids) = split_found_and_missing(ids, archives_by_id);
    if !missing_ids.is_empty() {
        tracing::warn!(
            "Archives with the following IDs don't exist: {}.",
            missing_ids.join(", ")
        );
    }
    Ok(archives)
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
/// * The `requested` keys that aren't in `found`, as strings, each once, in the order of their
///   first occurrence.
fn split_found_and_missing<KeyType: Display + Eq + Hash, ValueType>(
    requested: &[KeyType],
    mut found: HashMap<KeyType, ValueType>,
) -> (Vec<ValueType>, Vec<String>) {
    let mut seen_keys = HashSet::new();
    let mut values = Vec::with_capacity(found.len());
    let mut missing_keys = Vec::new();
    for key in requested {
        if !seen_keys.insert(key) {
            continue;
        }
        match found.remove(key) {
            Some(value) => values.push(value),
            None => missing_keys.push(key.to_string()),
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
