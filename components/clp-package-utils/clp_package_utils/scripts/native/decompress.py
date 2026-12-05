import argparse
import http.client
import json
import logging
import os
import pathlib
import subprocess
import sys
import urllib.error
import uuid

import yaml
from clp_py_utils.clp_config import (
    ApiServer,
    CLP_DB_PASS_ENV_VAR_NAME,
    CLP_DB_USER_ENV_VAR_NAME,
    CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH,
    CLP_DEFAULT_DATASET_NAME,
    ClpConfig,
    ClpDbNameType,
    ClpDbUserType,
    Database,
    StorageEngine,
)

from clp_package_utils.general import (
    EXTRACT_FILE_CMD,
    EXTRACT_JSON_CMD,
    get_clp_home,
    http_request,
    load_config_file,
)

logger = logging.getLogger(__file__)


def extract_json(
    config_file_path: pathlib.Path,
    dataset: str | None,
    archive_id: str,
    target_chunk_size: int | None,
) -> int:
    """
    Runs a JSON extraction job through the API server.
    :param config_file_path:
    :param dataset: The dataset containing the archive, or None to use the default dataset.
    :param archive_id: The ID of the archive to extract.
    :param target_chunk_size: The target chunk size in bytes, or None for one chunk.
    :return: 0 on success, -1 otherwise.
    """
    try:
        clp_config = load_config_file(config_file_path)
        storage_engine = clp_config.package.storage_engine
        if StorageEngine.CLP_S != storage_engine:
            logger.error(
                "JSON extraction is not supported for storage engine `%s`.", storage_engine
            )
            return -1
        if clp_config.api_server is None:
            logger.error("JSON extraction requires a configured API server.")
            return -1

        job_id = _submit_extraction_request(
            clp_config.api_server,
            CLP_DEFAULT_DATASET_NAME if dataset is None else dataset,
            archive_id,
            target_chunk_size,
        )
    except (http.client.HTTPException, OSError, ValueError, yaml.YAMLError) as error:
        logger.log(
            logging.ERROR,
            "JSON extraction failed: %s",
            error,
            exc_info=logger.isEnabledFor(logging.DEBUG),
        )
        return -1
    except KeyboardInterrupt:
        logger.info("Stopped waiting for JSON extraction.")
        return -1

    logger.info("Finished extraction job %s.", job_id)
    return 0


def validate_and_load_config_file(
    clp_home: pathlib.Path,
    config_file_path: pathlib.Path,
    default_config_file_path: pathlib.Path,
) -> ClpConfig | None:
    """
    Validates and loads the config file.
    :param clp_home:
    :param config_file_path:
    :param default_config_file_path:
    :return: clp_config on success, None otherwise.
    """
    try:
        clp_config = load_config_file(config_file_path)
        clp_config.validate_archive_output_config()
        clp_config.validate_logs_dir()
        clp_config.database.load_credentials_from_env()
        return clp_config
    except Exception:
        logger.exception("Failed to load config.")
        return None


def handle_extract_file_cmd(
    parsed_args: argparse.Namespace, clp_home: pathlib.Path, default_config_file_path: pathlib.Path
) -> int:
    """
    Handles the file extraction command.
    :param parsed_args:
    :param clp_home:
    :param default_config_file_path:
    :return: 0 on success, -1 otherwise.
    """
    # Validate paths were specified using only one method
    if len(parsed_args.paths) > 0 and parsed_args.files_from is not None:
        logger.error("Paths cannot be specified both on the command line and through a file.")
        return -1

    # Validate extraction directory
    extraction_dir = pathlib.Path(parsed_args.extraction_dir)
    if not extraction_dir.is_dir():
        logger.error(f"extraction-dir ({extraction_dir}) is not a valid directory.")
        return -1

    # Validate and load config file
    clp_config = validate_and_load_config_file(
        clp_home, pathlib.Path(parsed_args.config), default_config_file_path
    )
    if clp_config is None:
        return -1

    paths = parsed_args.paths
    list_path = parsed_args.files_from

    logs_dir = clp_config.logs_directory
    archives_dir = clp_config.archive_output.get_directory()

    # Configure CLP metadata DB connection params.
    clp_db_connection_params = clp_config.database.get_clp_connection_params_and_type(True)
    # fmt: off
    extract_cmd = [
        str(clp_home / "bin" / "clp"),
        "x", str(archives_dir), str(extraction_dir),
        "--db-type", clp_db_connection_params["type"],
        "--db-host", clp_db_connection_params["host"],
        "--db-port", str(clp_db_connection_params["port"]),
        "--db-name", clp_db_connection_params["names"][ClpDbNameType.CLP],
        "--db-table-prefix", clp_db_connection_params["table_prefix"],
    ]
    # fmt: on
    credentials = Database.model_validate(clp_db_connection_params).credentials
    extract_env = {
        **os.environ,
        CLP_DB_USER_ENV_VAR_NAME: credentials[ClpDbUserType.CLP].username,
        CLP_DB_PASS_ENV_VAR_NAME: credentials[ClpDbUserType.CLP].password,
    }

    files_to_extract_list_path = None
    if list_path is not None:
        extract_cmd.append("-f")
        extract_cmd.append(str(list_path))
    elif len(paths) > 0:
        # Write paths to file
        files_to_extract_list_path = logs_dir / f"paths-to-extract-{uuid.uuid4()}.txt"
        with open(files_to_extract_list_path, "w") as stream:
            stream.writelines(path + "\n" for path in paths)

        extract_cmd.append("-f")
        extract_cmd.append(str(files_to_extract_list_path))

    proc = subprocess.Popen(extract_cmd, env=extract_env)
    return_code = proc.wait()
    if 0 != return_code:
        logger.error(f"File extraction failed, return_code={return_code}")
        return return_code

    # Remove generated files
    if files_to_extract_list_path is not None:
        files_to_extract_list_path.unlink()

    return 0


def main(argv: list[str]) -> int:
    clp_home = get_clp_home()
    default_config_file_path = clp_home / CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH

    args_parser = argparse.ArgumentParser(description="Decompresses logs.")
    args_parser.add_argument(
        "--config",
        "-c",
        required=True,
        default=str(default_config_file_path),
        help="CLP configuration file.",
    )
    args_parser.add_argument(
        "--verbose",
        "-v",
        action="store_true",
        help="Enable debug logging.",
    )
    command_args_parser = args_parser.add_subparsers(dest="command", required=True)

    # File extraction command parser
    file_extraction_parser = command_args_parser.add_parser(EXTRACT_FILE_CMD)
    file_extraction_parser.add_argument(
        "paths", metavar="PATH", nargs="*", help="Files to extract."
    )
    file_extraction_parser.add_argument(
        "-f", "--files-from", help="A file listing all files to extract."
    )
    file_extraction_parser.add_argument(
        "-d", "--extraction-dir", metavar="DIR", default=".", help="Extract files into DIR."
    )

    # JSON extraction command parser
    json_extraction_parser = command_args_parser.add_parser(EXTRACT_JSON_CMD)
    json_extraction_parser.add_argument("archive_id", type=str, help="Archive ID")
    json_extraction_parser.add_argument(
        "--dataset",
        type=str,
        default=None,
        help="The dataset that the archives belong to.",
    )
    json_extraction_parser.add_argument(
        "--target-chunk-size",
        type=int,
        help="Target chunk size in bytes. Write one chunk if omitted.",
    )

    parsed_args = args_parser.parse_args(argv[1:])
    if parsed_args.verbose:
        logger.setLevel(logging.DEBUG)
    else:
        logger.setLevel(logging.INFO)

    command = parsed_args.command
    if EXTRACT_FILE_CMD == command:
        return handle_extract_file_cmd(parsed_args, clp_home, default_config_file_path)
    if EXTRACT_JSON_CMD == command:
        logging.basicConfig(level=logger.level)
        return extract_json(
            pathlib.Path(parsed_args.config),
            parsed_args.dataset,
            parsed_args.archive_id,
            parsed_args.target_chunk_size,
        )
    logger.exception(f"Unexpected command: {command}")
    return -1


def _submit_extraction_request(
    api_server: ApiServer,
    dataset: str,
    archive_id: str,
    target_chunk_size: int | None,
) -> int:
    """
    Sends an extraction request and waits for the API server to return the completed job's ID.
    :param api_server:
    :param dataset:
    :param archive_id:
    :param target_chunk_size:
    :return: The completed extraction job's ID.
    :raise ValueError: If the server returns an HTTP error or an invalid extraction job ID.
    """
    host = api_server.host
    if ":" in host and not host.startswith("["):
        host = f"[{host}]"
    request_body = {
        "dataset": dataset,
        "archive_id": archive_id,
        "target_chunk_size": target_chunk_size,
    }
    try:
        with http_request(
            f"http://{host}:{api_server.port}/extract",
            data=json.dumps(request_body).encode(),
            headers={"Content-Type": "application/json"},
            method="POST",
            max_attempts=1,
            timeout=None,
        ) as response:
            result = json.load(response)
    except urllib.error.HTTPError as e:
        with e:
            message = e.read().decode(errors="replace").strip() or e.reason
        err_msg = f"API server returned HTTP {e.code}: {message}"
        raise ValueError(err_msg) from e

    job_id = result.get("job_id") if isinstance(result, dict) else None
    if not isinstance(job_id, int) or isinstance(job_id, bool) or job_id <= 0:
        err_msg = "The API server returned an invalid extraction job ID."
        raise ValueError(err_msg)
    return job_id


if "__main__" == __name__:
    sys.exit(main(sys.argv))
