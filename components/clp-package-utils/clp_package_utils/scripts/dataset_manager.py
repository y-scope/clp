import logging
import sys

from clp_py_utils.clp_config import ClpConfig, StorageEngine

from clp_package_utils.rust_cli import run_rust_package_cli

logger = logging.getLogger(__file__)


def _validate_config(clp_config: ClpConfig) -> bool:
    """
    :param clp_config:
    :return: Whether the package's storage engine supports datasets.
    """
    storage_engine = clp_config.package.storage_engine
    if StorageEngine.CLP_S != storage_engine:
        logger.error(f"Datasets aren't supported for storage engine: {storage_engine}.")
        return False
    return True


def main(argv: list[str]) -> int:
    return run_rust_package_cli("dataset-manager", argv, _validate_config)


if "__main__" == __name__:
    sys.exit(main(sys.argv))
