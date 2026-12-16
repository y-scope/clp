"""Utilities for running the package's Rust CLIs."""

import argparse
import logging
import os
import subprocess
from pathlib import Path
from typing import Final

from clp_py_utils.clp_config import (
    CLP_DB_PASS_ENV_VAR_NAME,
    CLP_DB_USER_ENV_VAR_NAME,
    CLP_DEFAULT_CONFIG_FILE_RELATIVE_PATH,
    ClpConfig,
    ClpDbUserType,
    CONTAINER_CLP_HOME,
    StorageEngine,
)
from clp_py_utils.core import resolve_host_path_in_container

from clp_package_utils.general import (
    DockerMount,
    DockerMountType,
    dump_container_config,
    generate_container_config,
    generate_container_name,
    generate_container_start_cmd,
    generate_docker_compose_container_config,
    get_clp_home,
    get_container_config_filename,
    load_config_file,
    validate_and_load_db_credentials_file,
)

RUST_PACKAGE_CLI_BIN_DIR: Final[Path] = CONTAINER_CLP_HOME / "bin"
HELP_FLAGS: Final[frozenset[str]] = frozenset({"-h", "--help"})

logger = logging.getLogger(__name__)


def run_rust_package_cli(
    binary_name: str, argv: list[str], *, mount_archive_output_dir: bool = False
) -> int:
    """
    Runs the given Rust package CLI with the package's config and the CLP database credentials.

    :param binary_name: The name of the CLI's binary in the package's `bin` directory.
    :param argv: The wrapper's command-line arguments, including the program name.
    :param mount_archive_output_dir: Whether to run the CLI in a new package container with the
        archive output directory mounted at the path the package's services use.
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

    if clp_config.package.storage_engine != StorageEngine.CLP_S:
        logger.error(
            "`%s` is only supported for storage engine `%s`.", binary_name, StorageEngine.CLP_S
        )
        return -1

    if mount_archive_output_dir:
        return _run_in_new_container(binary_name, clp_config, clp_home, cli_args)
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


def _run_in_new_container(
    binary_name: str, clp_config: ClpConfig, clp_home: Path, cli_args: list[str]
) -> int:
    """
    Runs the given Rust package CLI in a new package container with a dumped copy of the container's
    version of `clp_config`, the logs directory mounted, and the archive output directory mounted
    at the path the package's services use.

    :param binary_name:
    :param clp_config:
    :param clp_home:
    :param cli_args: The arguments to forward to the CLI.
    :return: The CLI's exit code, or -1 if the container config couldn't be written.
    """
    container_name = generate_container_name(binary_name)
    container_clp_config, mounts = generate_container_config(clp_config, clp_home)
    try:
        generated_config_path_on_container, generated_config_path_on_host = dump_container_config(
            container_clp_config, clp_config, get_container_config_filename(container_name)
        )
    except Exception:
        logger.exception("Failed to write the container config.")
        return -1
    resolved_generated_config_path_on_host = resolve_host_path_in_container(
        generated_config_path_on_host
    )

    necessary_mounts = [
        mounts.logs_dir,
        DockerMount(
            DockerMountType.BIND,
            clp_config.archive_output.get_directory(),
            generate_docker_compose_container_config(clp_config).archive_output.get_directory(),
        ),
    ]
    credentials = clp_config.database.credentials[ClpDbUserType.CLP]
    extra_env_vars = {
        CLP_DB_PASS_ENV_VAR_NAME: credentials.password,
        CLP_DB_USER_ENV_VAR_NAME: credentials.username,
    }
    container_start_cmd = generate_container_start_cmd(
        container_name, necessary_mounts, clp_config.container_image_ref, extra_env_vars
    )

    # fmt: off
    cmd = [
        *container_start_cmd,
        str(RUST_PACKAGE_CLI_BIN_DIR / binary_name),
        "--config", str(generated_config_path_on_container),
        *cli_args,
    ]
    # fmt: on
    try:
        proc = subprocess.run(cmd, check=False)
    finally:
        # Remove generated files
        resolved_generated_config_path_on_host.unlink()

    return proc.returncode
