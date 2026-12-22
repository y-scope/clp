"""Tests for the CLP package's Docker Compose restart policies."""

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.package_tests.classes import ClpPackageTestPathConfig
from tests.utils.utils import get_binary_path


@pytest.mark.package
@pytest.mark.startstop
@pytest.mark.parametrize(
    ("restart_policy", "expected_policy"),
    [(None, "on-failure"), ("on-failure:3", "on-failure:3")],
)
def test_restart_policy(
    clp_package_test_path_config: ClpPackageTestPathConfig,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    restart_policy: str | None,
    expected_policy: str,
) -> None:
    """Check the restart policies that Compose resolves after package setup."""
    package_dir = shutil.copytree(
        clp_package_test_path_config.clp_package_dir,
        tmp_path / "clp-package",
        ignore=shutil.ignore_patterns("var", ".env"),
    )
    monkeypatch.setenv("CLP_HOME", str(package_dir))
    monkeypatch.delenv("CLP_RESTART_POLICY", raising=False)
    monkeypatch.delenv("SPIDER_RESTART_POLICY", raising=False)

    command = [str(package_dir / "sbin" / "start-clp.sh"), "--setup-only"]
    if restart_policy is not None:
        command.extend(["--restart-policy", restart_policy])
    subprocess.run(command, cwd=package_dir, check=True)

    config = subprocess.run(
        [get_binary_path("docker"), "compose", "config", "--format", "json"],
        cwd=package_dir,
        capture_output=True,
        check=True,
    )
    services = json.loads(config.stdout)["services"]
    assert services["compression-coordinator"]["restart"] == expected_policy
    assert services["query-coordinator"]["restart"] == expected_policy
    assert services["api-server"]["restart"] == expected_policy
    assert services["spider-storage"]["restart"] == expected_policy
    assert services["db-table-creator"]["restart"] == "on-failure:3"
    assert services["results-cache-indices-creator"]["restart"] == "on-failure:3"
