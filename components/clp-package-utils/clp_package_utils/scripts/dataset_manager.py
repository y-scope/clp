import argparse
import logging
import os
import subprocess
import sys
from pathlib import Path
from typing import Final

from clp_py_utils.clp_config import (
    CLP_DB_PASS_ENV_VAR_NAME,
    CLP_DB_USER_ENV_VAR_NAME,
    CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH,
    ClpDbUserType,
    CONTAINER_CLP_HOME,
    StorageEngine,
)
from clp_py_utils.core import resolve_host_path_in_container

from clp_package_utils.general import (
    dump_container_config,
    generate_container_name,
    get_clp_home,
    get_container_config_filename,
    load_config_file,
    validate_and_load_db_credentials_file,
)

DATASET_MANAGER_BIN_PATH: Final[Path] = CONTAINER_CLP_HOME / "bin" / "dataset-manager"
CONFIG_FREE_FLAGS: Final[frozenset[str]] = frozenset({"-h", "--help", "-V", "--version"})
HELP_SUBCOMMAND: Final[str] = "help"

logger = logging.getLogger(__file__)


def main(argv: list[str]) -> int:
    clp_home = get_clp_home()
    default_config_file_path = clp_home / CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH

    args_parser = argparse.ArgumentParser(add_help=False, allow_abbrev=False)
    args_parser.add_argument(
        "--config",
        "-c",
        default=str(default_config_file_path),
    )
    parsed_args, dataset_manager_args = args_parser.parse_known_args(argv[1:])

    args_before_separator = (
        dataset_manager_args[: dataset_manager_args.index("--")]
        if "--" in dataset_manager_args
        else dataset_manager_args
    )
    positional_args = [arg for arg in args_before_separator if not arg.startswith("-")]
    if (
        len(dataset_manager_args) == 0
        or any(arg in CONFIG_FREE_FLAGS for arg in args_before_separator)
        or (len(positional_args) > 0 and HELP_SUBCOMMAND == positional_args[0])
    ):
        proc = subprocess.run([str(DATASET_MANAGER_BIN_PATH), *dataset_manager_args], check=False)
        return proc.returncode

    # Validate and load config file
    try:
        config_file_path = Path(parsed_args.config)
        clp_config = load_config_file(resolve_host_path_in_container(config_file_path))
        clp_config.validate_logs_dir(True)

        # Validate and load necessary credentials
        validate_and_load_db_credentials_file(clp_config, clp_home, False)
    except:
        logger.exception("Failed to load config.")
        return -1

    storage_engine = clp_config.package.storage_engine
    if StorageEngine.CLP_S != storage_engine:
        logger.error(f"Datasets aren't supported for storage engine: {storage_engine}.")
        return -1

    credentials = clp_config.database.credentials[ClpDbUserType.CLP]
    env_vars = {
        **os.environ,
        CLP_DB_PASS_ENV_VAR_NAME: credentials.password,
        CLP_DB_USER_ENV_VAR_NAME: credentials.username,
    }
    try:
        _, generated_config_path_on_host = dump_container_config(
            clp_config,
            clp_config,
            get_container_config_filename(generate_container_name("dataset-manager")),
        )
    except Exception:
        logger.exception("Failed to write the container config.")
        return -1
    resolved_generated_config_path_on_host = resolve_host_path_in_container(
        generated_config_path_on_host
    )

    # fmt: off
    cmd = [
        str(DATASET_MANAGER_BIN_PATH),
        "--config", str(resolved_generated_config_path_on_host),
        *dataset_manager_args,
    ]
    # fmt: on
    try:
        proc = subprocess.run(cmd, env=env_vars, check=False)
    finally:
        # Remove generated files
        resolved_generated_config_path_on_host.unlink()

    return proc.returncode


if "__main__" == __name__:
    sys.exit(main(sys.argv))
