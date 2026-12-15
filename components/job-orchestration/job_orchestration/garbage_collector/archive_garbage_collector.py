import asyncio
import pathlib
import time
import uuid
from contextlib import closing

from clp_py_utils.clp_config import (
    ArchiveOutput,
    ClpConfig,
    Database,
    QUERY_JOBS_TABLE_NAME,
    StorageEngine,
)
from clp_py_utils.clp_logging import configure_logging, get_logger
from clp_py_utils.clp_metadata_db_utils import (
    delete_archives_from_metadata_db,
    delete_archives_from_shared_metadata_tables,
    fetch_shared_datasets,
    get_archives_table_name,
    SharedArchiveKey,
    SharedDataset,
)
from clp_py_utils.sql_adapter import SqlAdapter

from job_orchestration.garbage_collector.constants import (
    ARCHIVE_GARBAGE_COLLECTOR_NAME,
    EXPIRED_ARCHIVE_DELETION_BATCH_SIZE,
    MIN_TO_SECONDS,
    SECOND_TO_MILLISECOND,
)
from job_orchestration.garbage_collector.utils import (
    DeletionCandidatesBuffer,
    execute_deletion,
    execute_deletion_by_storage_paths,
    validate_storage_path,
    validate_storage_type,
)
from job_orchestration.scheduler.constants import QueryJobStatus

logger = get_logger(ARCHIVE_GARBAGE_COLLECTOR_NAME)


def _delete_expired_archives(
    db_conn,
    db_cursor,
    table_prefix: str,
    archive_expiry_epoch_secs: int,
    candidates_buffer: DeletionCandidatesBuffer,
    archive_output_config: ArchiveOutput,
) -> None:
    archives_table = get_archives_table_name(table_prefix, None)
    archive_end_ts_upper_bound = archive_expiry_epoch_secs * SECOND_TO_MILLISECOND

    db_cursor.execute(
        f"""
        SELECT id FROM `{archives_table}`
        WHERE end_timestamp < %s
        AND end_timestamp != 0
        """,
        [archive_end_ts_upper_bound],
    )

    results = db_cursor.fetchall()
    archive_ids = [result["id"] for result in results]
    if len(archive_ids) != 0:
        delete_archives_from_metadata_db(db_cursor, archive_ids, table_prefix, None)

        for candidate in archive_ids:
            candidates_buffer.add_candidate(candidate)

        candidates_buffer.persist_new_candidates()
        db_conn.commit()

    candidates_to_delete = candidates_buffer.get_candidates()
    num_candidates_to_delete = len(candidates_to_delete)
    if 0 == num_candidates_to_delete:
        logger.debug(
            f"No archives matched the expiry criteria: `end_ts < {archive_end_ts_upper_bound}`."
        )
        return

    execute_deletion(archive_output_config, candidates_to_delete)

    deleted_candidates = list(candidates_to_delete)
    candidates_buffer.clear()
    logger.info(f"Deleted {num_candidates_to_delete} archive(s): {deleted_candidates}")


def _sweep_expired_clp_s_archives(
    db_conn,
    db_cursor,
    table_prefix: str,
    archive_expiry_epoch_secs: int,
    candidates_buffer: DeletionCandidatesBuffer,
    archive_output_config: ArchiveOutput,
) -> None:
    """
    Deletes the expired archives of every clp-s dataset, including the datasets marked as deleted,
    from the shared metadata tables and storage, as well as the candidates that a previous failed
    sweep left in `candidates_buffer`.

    This commits `db_conn`'s open transaction and sets its session's isolation level to
    `READ COMMITTED`, which `delete_archives_from_shared_metadata_tables` needs.

    :param db_conn:
    :param db_cursor:
    :param table_prefix:
    :param archive_expiry_epoch_secs:
    :param candidates_buffer:
    :param archive_output_config:
    :raises ValueError: If the storage type is FS and a recovered candidate isn't an absolute path.
    :raises: Propagates `_delete_expired_clp_s_archives`'s exceptions.
    :raises: Propagates `_delete_candidates_from_storage`'s exceptions.
    """
    try:
        for candidate in candidates_buffer.get_candidates():
            validate_storage_path(archive_output_config, candidate)
    except ValueError as e:
        raise ValueError(
            "The recovery file holds an invalid path. If it was written by a release before"
            " v0.15.0, its paths are relative to the archive directory: delete the archives it"
            " lists, then delete the file."
        ) from e

    # The level only applies to transactions started after this statement, so end the open one.
    db_cursor.execute("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
    db_conn.commit()

    for dataset in fetch_shared_datasets(db_cursor, table_prefix):
        logger.debug(f"Running garbage collection on dataset `{dataset.name}`")
        _delete_expired_clp_s_archives(
            db_conn,
            db_cursor,
            table_prefix,
            archive_expiry_epoch_secs,
            candidates_buffer,
            archive_output_config,
            dataset,
        )

    # If no dataset has expired archives, the recovered candidates haven't been deleted yet.
    _delete_candidates_from_storage(candidates_buffer, archive_output_config)


def _delete_expired_clp_s_archives(
    db_conn,
    db_cursor,
    table_prefix: str,
    archive_expiry_epoch_secs: int,
    candidates_buffer: DeletionCandidatesBuffer,
    archive_output_config: ArchiveOutput,
    dataset: SharedDataset,
) -> None:
    """
    Deletes a clp-s dataset's expired archives in batches of `EXPIRED_ARCHIVE_DELETION_BATCH_SIZE`.
    Each batch is deleted from the shared metadata tables in a transaction of its own, then from
    storage together with every other candidate in `candidates_buffer`.

    :param db_conn:
    :param db_cursor:
    :param table_prefix:
    :param archive_expiry_epoch_secs:
    :param candidates_buffer:
    :param archive_output_config:
    :param dataset:
    :raises: Propagates `validate_storage_path`'s exceptions.
    :raises: Propagates `delete_archives_from_shared_metadata_tables`'s exceptions.
    :raises: Propagates `_delete_candidates_from_storage`'s exceptions.
    """
    # Once the metadata is deleted, an invalid path in the recovery file would fail every sweep.
    validate_storage_path(archive_output_config, dataset.archive_storage_path)

    archive_end_ts_upper_bound = archive_expiry_epoch_secs * SECOND_TO_MILLISECOND

    has_expired_archives = False
    while True:
        db_cursor.execute(
            f"""
            SELECT `id`, `uuid`, `begin_timestamp_millisecs`, `end_timestamp_millisecs`
            FROM `{get_archives_table_name(table_prefix, None)}`
            WHERE `dataset_id` = %s
            AND `end_timestamp_millisecs` < %s
            AND `end_timestamp_millisecs` != 0
            ORDER BY `id`
            LIMIT %s
            """,
            [dataset.id, archive_end_ts_upper_bound, EXPIRED_ARCHIVE_DELETION_BATCH_SIZE],
        )

        rows = db_cursor.fetchall()
        if 0 == len(rows):
            break
        has_expired_archives = True

        archives = [
            SharedArchiveKey(
                id=row["id"],
                begin_timestamp_millisecs=row["begin_timestamp_millisecs"],
                end_timestamp_millisecs=row["end_timestamp_millisecs"],
            )
            for row in rows
        ]
        delete_archives_from_shared_metadata_tables(db_cursor, table_prefix, dataset.id, archives)

        for row in rows:
            archive_uuid = uuid.UUID(bytes=row["uuid"])
            candidates_buffer.add_candidate(f"{dataset.archive_storage_path}/{archive_uuid}")

        candidates_buffer.persist_new_candidates()
        db_conn.commit()

        _delete_candidates_from_storage(candidates_buffer, archive_output_config)

        if len(rows) < EXPIRED_ARCHIVE_DELETION_BATCH_SIZE:
            break

    if not has_expired_archives:
        logger.debug(
            f"No archives in dataset `{dataset.name}` matched the expiry criteria:"
            f" `end_ts < {archive_end_ts_upper_bound}`."
        )


def _delete_candidates_from_storage(
    candidates_buffer: DeletionCandidatesBuffer, archive_output_config: ArchiveOutput
) -> None:
    """
    Deletes every candidate in `candidates_buffer` from storage, then clears the buffer.

    :param candidates_buffer: A buffer of archives' full storage paths.
    :param archive_output_config:
    :raises: Propagates `execute_deletion_by_storage_paths`'s exceptions.
    """
    candidates_to_delete = candidates_buffer.get_candidates()
    if 0 == len(candidates_to_delete):
        return

    execute_deletion_by_storage_paths(archive_output_config, candidates_to_delete)

    deleted_candidates = list(candidates_to_delete)
    candidates_buffer.clear()
    logger.info(f"Deleted {len(deleted_candidates)} archive(s): {deleted_candidates}")


def _get_archive_safe_expiry_epoch(
    db_cursor,
    retention_period_minutes: int,
) -> int:
    """
    Calculates a safe expiration timestamp such that archives with `end_ts` less than this value are
    guaranteed not to be searched by any running query jobs.

    If no query jobs are running, the expiry time is set to `current_time - retention_period`.
    If a query job is running and was created at `creation_time`, the query scheduler guarantees
    that it will not search any archive whose end_ts < (creation_time - retention_period).
    In this case, the expiry time can be safely adjusted to `creation_time - retention_period`.

    Note: This function does not consider query jobs that started before
    `current_time - retention_period`, as such long-running jobs are likely hanging. Including them
    would prevent the expiry time from advancing.

    :param db_cursor: Database cursor object
    :param retention_period_minutes: Retention window in minutes
    :return: Epoch timestamp indicating the safe expiration time (in seconds)
    """
    retention_period_secs = retention_period_minutes * MIN_TO_SECONDS
    current_epoch_secs = time.time()
    archive_expiry_epoch: int

    db_cursor.execute(
        f"""
        SELECT id, creation_time
        FROM `{QUERY_JOBS_TABLE_NAME}`
        WHERE {QUERY_JOBS_TABLE_NAME}.status = {QueryJobStatus.RUNNING}
        AND {QUERY_JOBS_TABLE_NAME}.creation_time < FROM_UNIXTIME(%s)
        ORDER BY creation_time ASC
        LIMIT 1
        """,
        [current_epoch_secs],
    )

    row = db_cursor.fetchone()
    if row is not None:
        job_creation_time = row.get("creation_time")
        archive_expiry_epoch = int(job_creation_time.timestamp()) - retention_period_secs
        logger.debug(f"Discovered running query job created at {job_creation_time}.")
        logger.debug(f"Using adjusted archive_expiry_epoch=`{archive_expiry_epoch}`.")
    else:
        archive_expiry_epoch = int(current_epoch_secs) - retention_period_secs
        logger.debug(f"Using archive_expiry_epoch=`{archive_expiry_epoch}`.")

    return archive_expiry_epoch


def _collect_and_sweep_expired_archives(
    archive_output_config: ArchiveOutput,
    storage_engine: str,
    database_config: Database,
    recovery_file: pathlib.Path,
) -> None:
    candidates_buffer = DeletionCandidatesBuffer(recovery_file)

    clp_connection_param = database_config.get_clp_connection_params_and_type()
    table_prefix = clp_connection_param["table_prefix"]
    sql_adapter = SqlAdapter(database_config)
    with (
        closing(sql_adapter.create_connection(True)) as db_conn,
        closing(db_conn.cursor(dictionary=True)) as db_cursor,
    ):
        archive_expiry_epoch = _get_archive_safe_expiry_epoch(
            db_cursor,
            archive_output_config.retention_period,
        )
        if StorageEngine.CLP_S == storage_engine:
            _sweep_expired_clp_s_archives(
                db_conn,
                db_cursor,
                table_prefix,
                archive_expiry_epoch,
                candidates_buffer,
                archive_output_config,
            )
        elif StorageEngine.CLP == storage_engine:
            _delete_expired_archives(
                db_conn,
                db_cursor,
                table_prefix,
                archive_expiry_epoch,
                candidates_buffer,
                archive_output_config,
            )
        else:
            raise ValueError(f"Unsupported Storage engine: {storage_engine}.")


async def archive_garbage_collector(clp_config: ClpConfig) -> None:
    configure_logging(logger, ARCHIVE_GARBAGE_COLLECTOR_NAME)

    archive_output_config = clp_config.archive_output
    storage_engine = clp_config.package.storage_engine
    validate_storage_type(archive_output_config, storage_engine)

    sweep_interval_secs = clp_config.garbage_collector.sweep_interval.archive * MIN_TO_SECONDS
    recovery_file = clp_config.tmp_directory / f"{ARCHIVE_GARBAGE_COLLECTOR_NAME}.tmp"

    logger.info(f"{ARCHIVE_GARBAGE_COLLECTOR_NAME} started.")
    try:
        while True:
            _collect_and_sweep_expired_archives(
                archive_output_config, storage_engine, clp_config.database, recovery_file
            )
            await asyncio.sleep(sweep_interval_secs)
    except Exception:
        logger.exception(f"{ARCHIVE_GARBAGE_COLLECTOR_NAME} exited with failure.")
        raise
