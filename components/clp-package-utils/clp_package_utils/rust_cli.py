"""Utilities for running the package's Rust CLIs."""

import argparse
import logging
import os
import subprocess
from collections.abc import Callable
from pathlib import Path
from typing import Final

from clp_py_utils.clp_config import (
    CLP_DB_PASS_ENV_VAR_NAME,
    CLP_DB_USER_ENV_VAR_NAME,
    CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH,
    ClpConfig,
    ClpDbUserType,
    CONTAINER_CLP_HOME,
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

RUST_PACKAGE_CLI_BIN_DIR: Final[Path] = CONTAINER_CLP_HOME / "bin"
HELP_FLAGS: Final[frozenset[str]] = frozenset({"-h", "--help"})

logger = logging.getLogger(__name__)


def run_rust_package_cli(
    binary_name: str,
    argv: list[str],
    validate_config: Callable[[ClpConfig], bool] | None = None,
) -> int:
    """
    Runs the given Rust package CLI with the package's config and the CLP database credentials.

    :param binary_name: The name of the CLI's binary in the package's `bin` directory.
    :param argv: The wrapper's command-line arguments, including the program name.
    :param validate_config: An optional callback that returns whether the CLI can run with the
        loaded config.
    :return: The CLI's exit code, or -1 if the wrapper failed before running the CLI with a config.
    """
    bin_path = RUST_PACKAGE_CLI_BIN_DIR / binary_name

    clp_home = get_clp_home()
    default_config_file_path = clp_home / CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH

    args_parser = argparse.ArgumentParser(add_help=False, allow_abbrev=False, exit_on_error=False)
    args_parser.add_argument(
        "--config",
        "-c",
        default=str(default_config_file_path),
    )
    try:
        parsed_args, cli_args = args_parser.parse_known_args(argv[1:])
    except argparse.ArgumentError:
        proc = subprocess.run([str(bin_path), *argv[1:]], check=False)
        return proc.returncode

    if any(arg in HELP_FLAGS for arg in cli_args):
        proc = subprocess.run([str(bin_path), *cli_args], check=False)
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

    if validate_config is not None and not validate_config(clp_config):
        return -1

    return _run_in_current_container(binary_name, clp_config, cli_args)


def _run_in_current_container(binary_name: str, clp_config: ClpConfig, cli_args: list[str]) -> int:
    """
    Runs the given Rust package CLI as a subprocess with a dumped copy of `clp_config`.

    :param binary_name:
    :param clp_config:
    :param cli_args: The arguments to forward to the CLI.
    :return: The CLI's exit code, or -1 if the container config couldn't be written.
    """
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
            get_container_config_filename(generate_container_name(binary_name)),
        )
    except Exception:
        logger.exception("Failed to write the container config.")
        return -1
    resolved_generated_config_path_on_host = resolve_host_path_in_container(
        generated_config_path_on_host
    )

    # fmt: off
    cmd = [
        str(RUST_PACKAGE_CLI_BIN_DIR / binary_name),
        "--config", str(resolved_generated_config_path_on_host),
        *cli_args,
    ]
    # fmt: on
    try:
        proc = subprocess.run(cmd, env=env_vars, check=False)
    finally:
        # Remove generated files
        resolved_generated_config_path_on_host.unlink()

    return proc.returncode
