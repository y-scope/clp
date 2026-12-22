"""Provides definitions of the clp-json operating modes."""

from clp_py_utils.clp_config import (
    ClpConfig,
    Package,
    QueryCoordinator,
    QueryEngine,
    StorageEngine,
    Telemetry,
    WebUi,
)

from tests.package_tests.classes import ClpPackageModeConfig

CLP_JSON_MODE = ClpPackageModeConfig(
    mode_name="clp-json",
    clp_config=ClpConfig(
        package=Package(storage_engine=StorageEngine.CLP_S),
        webui=WebUi(query_engine=QueryEngine.CLP_S),
        telemetry=Telemetry(disable=True),
    ),
    component_list=(
        "database",
        "results-cache",
        "compression-coordinator",
        "query-coordinator",
        "spider-database",
        "spider-storage",
        "spider-scheduler",
        "spider-worker",
        "spider-worker-compression",
        "spider-worker-query",
        "webui",
        "garbage-collector",
        "api-server",
    ),
)

CLP_JSON_TOP_N_MODE = ClpPackageModeConfig(
    mode_name="clp-json-top-n",
    clp_config=CLP_JSON_MODE.clp_config.model_copy(
        deep=True,
        update={"query_coordinator": QueryCoordinator(top_n_initial_batch_size=1)},
    ),
    component_list=CLP_JSON_MODE.component_list,
)
