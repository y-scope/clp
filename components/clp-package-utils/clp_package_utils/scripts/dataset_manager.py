import sys

from clp_package_utils.rust_cli import run_rust_package_cli


def main(argv: list[str]) -> int:
    return run_rust_package_cli("dataset-manager", argv)


if "__main__" == __name__:
    sys.exit(main(sys.argv))
