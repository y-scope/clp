import argparse
import logging
import shutil
import sys
import uuid
from abc import ABC, abstractmethod
from contextlib import closing
from pathlib import Path

from clp_py_utils.clp_config import (
    CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH,
    CLP_DEFAULT_DATASET_NAME,
    Database,
)
from clp_py_utils.clp_metadata_db_utils import (
    delete_archives_from_shared_metadata_tables,
    fetch_live_datasets,
    get_archives_table_name,
    SharedArchiveKey,
    SharedDataset,
)
from clp_py_utils.sql_adapter import SqlAdapter

from clp_package_utils.general import (
    ClpConfig,
    get_clp_home,
    load_config_file,
)
from clp_package_utils.scripts.archive_manager import (
    BEGIN_TS_ARG,
    DEL_BY_FILTER_SUBCOMMAND,
    DEL_BY_IDS_SUBCOMMAND,
    DEL_COMMAND,
    DRY_RUN_ARG,
    END_TS_ARG,
    FIND_COMMAND,
)

logger: logging.Logger = logging.getLogger(__file__)


class DeleteHandler(ABC):
    def __init__(self, query_params: list[int] | list[bytes]):
        self._params: list[int] | list[bytes] = query_params

    def get_params(self) -> list[int] | list[bytes]:
        return self._params

    @abstractmethod
    def get_criteria(self) -> str: ...

    @abstractmethod
    def get_not_found_message(self) -> str: ...

    @abstractmethod
    def validate_results(self, archive_uuids: list[uuid.UUID]) -> None: ...


class FilterDeleteHandler(DeleteHandler):
    def get_criteria(self) -> str:
        return "begin_timestamp_millisecs >= %s AND end_timestamp_millisecs <= %s"

    def get_not_found_message(self) -> str:
        return "No archives found within the specified time range."

    def validate_results(self, archive_uuids: list[uuid.UUID]) -> None:
        pass


class IdDeleteHandler(DeleteHandler):
    def __init__(self, archive_uuids: list[uuid.UUID]) -> None:
        super().__init__([archive_uuid.bytes for archive_uuid in archive_uuids])
        self._archive_uuids: list[uuid.UUID] = archive_uuids

    def get_criteria(self) -> str:
        placeholders: str = ",".join(["%s"] * len(self._params))
        return f"uuid in ({placeholders})"

    def get_not_found_message(self) -> str:
        return "No archives found with matching IDs."

    def validate_results(self, archive_uuids: list[uuid.UUID]) -> None:
        not_found_uuids: set[uuid.UUID] = set(self._archive_uuids) - set(archive_uuids)
        if not_found_uuids:
            logger.warning(
                f"""
                Archives with the following IDs don't exist:
                {", ".join(str(archive_uuid) for archive_uuid in not_found_uuids)}
                """
            )


def main(argv: list[str]) -> int:
    clp_home: Path = get_clp_home()
    default_config_file_path: Path = clp_home / CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH

    # Top-level parser and options
    args_parser: argparse.ArgumentParser = argparse.ArgumentParser(
        description="View list of archive IDs or delete compressed archives."
    )
    args_parser.add_argument(
        "--config",
        "-c",
        default=str(default_config_file_path),
        help="CLP configuration file.",
    )
    args_parser.add_argument(
        "--verbose",
        "-v",
        action="store_true",
        help="Enable debug logging.",
    )
    args_parser.add_argument(
        "--dataset",
        type=str,
        default=CLP_DEFAULT_DATASET_NAME,
        help="The dataset that the archives belong to.",
    )

    # Top-level commands
    subparsers: argparse._SubParsersAction[argparse.ArgumentParser] = args_parser.add_subparsers(
        dest="subcommand",
        required=True,
    )
    find_parser: argparse.ArgumentParser = subparsers.add_parser(
        FIND_COMMAND,
        help="List IDs of archives.",
    )
    del_parser: argparse.ArgumentParser = subparsers.add_parser(
        DEL_COMMAND,
        help="Delete archives from the database and file system.",
    )

    # Options for find subcommand
    find_parser.add_argument(
        BEGIN_TS_ARG,
        dest="begin_ts",
        type=int,
        help="Time-range lower-bound (inclusive) as milliseconds from the UNIX epoch.",
    )
    find_parser.add_argument(
        END_TS_ARG,
        dest="end_ts",
        type=int,
        help="Time-range upper-bound (inclusive) as milliseconds from the UNIX epoch.",
    )

    # Options for delete subcommand
    del_parser.add_argument(
        DRY_RUN_ARG,
        dest="dry_run",
        action="store_true",
        help="Preview delete without making changes. Lists errors and files to be deleted.",
    )

    # Subcommands for delete subcommands
    del_subparsers: argparse._SubParsersAction[argparse.ArgumentParser] = del_parser.add_subparsers(
        dest="del_subcommand",
        required=True,
    )

    # Delete by ID subcomand
    del_id_parser: argparse.ArgumentParser = del_subparsers.add_parser(
        DEL_BY_IDS_SUBCOMMAND,
        help="Delete archives by ID.",
    )

    # Delete by ID arguments
    del_id_parser.add_argument(
        "ids",
        nargs="+",
        type=uuid.UUID,
        help="List of archive IDs to delete",
    )

    # Delete by filter subcommand
    del_filter_parser: argparse.ArgumentParser = del_subparsers.add_parser(
        DEL_BY_FILTER_SUBCOMMAND,
        help="Deletes archives that fall within the specified time range.",
    )

    # Delete by filter arguments
    del_filter_parser.add_argument(
        "begin_ts",
        type=int,
        help="Time-range lower-bound (inclusive) as milliseconds from the UNIX epoch.",
    )
    del_filter_parser.add_argument(
        "end_ts",
        type=int,
        help="Time-range upper-bound (inclusive) as milliseconds from the UNIX epoch.",
    )

    parsed_args: argparse.Namespace = args_parser.parse_args(argv[1:])
    if parsed_args.verbose:
        logger.setLevel(logging.DEBUG)
    else:
        logger.setLevel(logging.INFO)

    # Validate and load config file
    config_file_path: Path = Path(parsed_args.config)
    try:
        clp_config: ClpConfig = load_config_file(config_file_path)
        clp_config.validate_logs_dir()
        clp_config.database.load_credentials_from_env()
    except:
        logger.exception("Failed to load config.")
        return -1

    database_config: Database = clp_config.database
    table_prefix: str = database_config.get_clp_connection_params_and_type(True)["table_prefix"]
    try:
        dataset: SharedDataset = _fetch_live_dataset(
            database_config, table_prefix, parsed_args.dataset
        )
    except Exception as e:
        logger.error(e)
        return -1

    archives_dir: Path = clp_config.archive_output.get_directory()
    if not archives_dir.exists():
        logger.error("`archive_output.directory` doesn't exist.")
        return -1

    if FIND_COMMAND == parsed_args.subcommand:
        return _find_archives(
            archives_dir,
            database_config,
            table_prefix,
            dataset,
            parsed_args.begin_ts,
            parsed_args.end_ts,
        )
    if DEL_COMMAND == parsed_args.subcommand:
        delete_handler: DeleteHandler
        if DEL_BY_IDS_SUBCOMMAND == parsed_args.del_subcommand:
            delete_handler: IdDeleteHandler = IdDeleteHandler(parsed_args.ids)
            return _delete_archives(
                archives_dir,
                database_config,
                table_prefix,
                dataset,
                delete_handler,
                parsed_args.dry_run,
            )
        if DEL_BY_FILTER_SUBCOMMAND == parsed_args.del_subcommand:
            delete_handler: FilterDeleteHandler = FilterDeleteHandler(
                [parsed_args.begin_ts, parsed_args.end_ts]
            )
            return _delete_archives(
                archives_dir,
                database_config,
                table_prefix,
                dataset,
                delete_handler,
                parsed_args.dry_run,
            )
        logger.error(f"Unsupported subcommand: `{parsed_args.del_subcommand}`.")
        return -1
    logger.error(f"Unsupported subcommand: `{parsed_args.subcommand}`.")
    return -1


def _fetch_live_dataset(database_config: Database, table_prefix: str, name: str) -> SharedDataset:
    """
    :param database_config:
    :param table_prefix:
    :param name:
    :return: The live dataset named `name`.
    :raise: ValueError if no live dataset is named `name`.
    """
    sql_adapter: SqlAdapter = SqlAdapter(database_config)
    with (
        closing(sql_adapter.create_connection(True)) as db_conn,
        closing(db_conn.cursor(dictionary=True)) as db_cursor,
    ):
        for dataset in fetch_live_datasets(db_cursor, table_prefix):
            if name == dataset.name:
                return dataset

    err_msg = f"Dataset `{name}` doesn't exist."
    raise ValueError(err_msg)


def _find_archives(
    archives_dir: Path,
    database_config: Database,
    table_prefix: str,
    dataset: SharedDataset,
    begin_ts: int,
    end_ts: int | None,
) -> int:
    """
    Lists the IDs of all the dataset's archives where `begin_ts <= archive.begin_timestamp`, and if
    `end_ts` is provided, `archive.end_timestamp <= end_ts`.

    :param archives_dir:
    :param database_config:
    :param table_prefix:
    :param dataset:
    :param begin_ts:
    :param end_ts:
    :return: 0 on success, -1 on failure.
    """
    logger.info(f"Starting to find archives of dataset `{dataset.name}` from the database.")
    try:
        sql_adapter: SqlAdapter = SqlAdapter(database_config)
        with (
            closing(sql_adapter.create_connection(True)) as db_conn,
            closing(db_conn.cursor(dictionary=True)) as db_cursor,
        ):
            query_params: list[int] = [dataset.id, begin_ts]
            query: str = f"""
                SELECT uuid FROM `{get_archives_table_name(table_prefix, None)}`
                WHERE dataset_id = %s AND begin_timestamp_millisecs >= %s
                """
            if end_ts is not None:
                query += " AND end_timestamp_millisecs <= %s"
                query_params.append(end_ts)
            query += " ORDER BY id"

            db_cursor.execute(query, query_params)
            results = db_cursor.fetchall()

            archive_ids: list[str] = [str(uuid.UUID(bytes=result["uuid"])) for result in results]
            if 0 == len(archive_ids):
                logger.info("No archives found within specified time range.")
                return 0

            logger.info(f"Found {len(archive_ids)} archives within the specified time range.")
            for archive_id in archive_ids:
                logger.info(archive_id)
                archive_path = archives_dir / dataset.name / archive_id
                if not archive_path.exists():
                    logger.warning(f"Archive {archive_id} in database not found on disk.")

    except Exception:
        logger.exception("Failed to find archives from the database.")
        return -1

    logger.info("Finished finding archives from the database.")
    return 0


def _delete_archives(
    archives_dir: Path,
    database_config: Database,
    table_prefix: str,
    dataset: SharedDataset,
    delete_handler: DeleteHandler,
    dry_run: bool = False,
) -> int:
    """
    Deletes the dataset's archives that match `delete_handler`'s criteria from both the metadata
    database and disk.

    :param archives_dir:
    :param database_config:
    :param table_prefix:
    :param dataset:
    :param delete_handler: Object to handle differences between by-filter and by-ids delete types.
    :param dry_run: If True, no changes will be made to the database or disk.
    :return: 0 on success, -1 otherwise.
    """
    archive_ids: list[str]
    logger.info(f"Starting to delete archives of dataset `{dataset.name}` from the database.")
    sql_adapter: SqlAdapter = SqlAdapter(database_config)

    try:
        with (
            closing(sql_adapter.create_connection(True)) as db_conn,
            closing(db_conn.cursor(dictionary=True)) as db_cursor,
        ):
            db_cursor.execute("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
            db_conn.commit()

            if dry_run:
                logger.info("Running in dry-run mode.")

            query_criteria: str = delete_handler.get_criteria()
            query_params: list[int | bytes] = [dataset.id, *delete_handler.get_params()]

            db_cursor.execute(
                f"""
                SELECT id, uuid, begin_timestamp_millisecs, end_timestamp_millisecs
                FROM `{get_archives_table_name(table_prefix, None)}`
                WHERE dataset_id = %s AND {query_criteria}
                ORDER BY id
                """,
                query_params,
            )
            results = db_cursor.fetchall()

            if 0 == len(results):
                logger.info(delete_handler.get_not_found_message())
                return 0

            archive_uuids: list[uuid.UUID] = [uuid.UUID(bytes=result["uuid"]) for result in results]
            delete_handler.validate_results(archive_uuids)

            delete_archives_from_shared_metadata_tables(
                db_cursor,
                table_prefix,
                dataset.id,
                [
                    SharedArchiveKey(
                        id=result["id"],
                        begin_timestamp_millisecs=result["begin_timestamp_millisecs"],
                        end_timestamp_millisecs=result["end_timestamp_millisecs"],
                    )
                    for result in results
                ],
            )
            archive_ids = [str(archive_uuid) for archive_uuid in archive_uuids]
            for archive_id in archive_ids:
                logger.info(f"Deleted archive {archive_id} from the database.")

            if dry_run:
                logger.info("Dry-run finished.")
                db_conn.rollback()
                return 0

            db_conn.commit()

    except Exception:
        logger.exception("Failed to delete archives from the database. Aborting deletion.")
        return -1

    logger.info("Finished deleting archives from the database.")

    deletion_failed = False
    for archive_id in archive_ids:
        archive_path = archives_dir / dataset.name / archive_id
        try:
            if not archive_path.exists():
                logger.warning(f"Archive {archive_id} not found on disk. Skipping deletion.")
                continue

            logger.info(f"Deleting archive {archive_id} from disk.")
            if archive_path.is_dir():
                shutil.rmtree(archive_path)
            else:
                archive_path.unlink()
        except OSError:
            logger.exception(
                "Failed to delete archive at %s from disk; its metadata has already been deleted.",
                archive_path,
            )
            deletion_failed = True

    if deletion_failed:
        return -1

    logger.info("Finished deleting archives from disk.")

    return 0


if "__main__" == __name__:
    sys.exit(main(sys.argv))
