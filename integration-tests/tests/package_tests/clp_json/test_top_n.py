"""Package tests for top-N JSON searches."""

import json
import uuid
from pathlib import Path
from typing import Any

import httpx
import pytest
from httpx_sse import connect_sse
from pymongo import MongoClient

from tests.package_tests.classes import ClpPackage
from tests.package_tests.clp_json.utils.mode import CLP_JSON_TOP_N_MODE
from tests.package_tests.utils.compress import CompressArgs
from tests.utils.classes import ClpAction, DEFAULT_CMD_TIMEOUT_SECONDS

pytestmark = [
    pytest.mark.package,
    pytest.mark.clp_json,
    pytest.mark.parametrize(
        "clp_package", [CLP_JSON_TOP_N_MODE], indirect=True, ids=[CLP_JSON_TOP_N_MODE.mode_name]
    ),
]

_MINUTE_MS = 60_000
_TIMESTAMPS = [1_704_067_200_000 + i * _MINUTE_MS for i in range(3)]


def _read_events(client: httpx.Client, uri: str) -> list[dict[str, Any]]:
    with connect_sse(client, "GET", uri) as stream:
        stream.response.raise_for_status()
        return [event.json() for event in stream.iter_sse()]


@pytest.mark.search
@pytest.mark.usefixtures("clear_package_archives")
def test_top_n_search(clp_package: ClpPackage, tmp_path: Path) -> None:
    """Prune older hits while counting every matching event in the timeline."""
    dataset = f"top_n_{uuid.uuid4().hex[:12]}"
    for timestamp in _TIMESTAMPS:
        source = tmp_path / f"{timestamp}.jsonl"
        source.write_text(json.dumps({"timestamp": timestamp, "message": "match"}) + "\n")
        args = CompressArgs(
            script_path=clp_package.path_config.compress_path,
            config=clp_package.temp_config_file_path,
            dataset=dataset,
            timestamp_key="timestamp",
            paths=[source],
        )
        result = ClpAction.from_args(args).verify_returncode()
        assert result, result.failure_message

    api = clp_package.clp_config.api_server
    assert api is not None
    cache = clp_package.clp_config.results_cache
    with (
        httpx.Client(
            base_url=f"http://{api.host}:{api.port}", timeout=DEFAULT_CMD_TIMEOUT_SECONDS
        ) as client,
        MongoClient[dict[str, Any]](cache.host, cache.port, directConnection=True) as mongo,
    ):
        for with_timeline in (False, True):
            output: dict[str, Any] = {"type": "results_cache", "max_num_results": 1}
            if with_timeline:
                output["aggregation"] = {
                    "type": "count_by_time",
                    "bucket_size_millisecs": _MINUTE_MS,
                }
            response = client.post(
                "/query",
                json={
                    "query": {"datasets": [dataset], "query_string": "*"},
                    "output": output,
                },
            )
            response.raise_for_status()
            results_uri = response.json()["query_results_uri"]
            hits_uri = f"{results_uri}?raw_docs=true&sorted=true"
            hits = _read_events(
                client, f"{hits_uri}&early_hits=true" if with_timeline else hits_uri
            )
            assert [hit["timestamp"] for hit in hits] == [_TIMESTAMPS[-1]]

            if with_timeline:
                assert _read_events(client, f"{results_uri}/timeline") == [
                    {"timestamp": timestamp, "count": 1} for timestamp in _TIMESTAMPS
                ]
                assert _read_events(client, hits_uri) == hits

            job_id = results_uri.rsplit("/", 1)[-1]
            collection = mongo[cache.db_name][job_id]
            assert collection.count_documents({"_id.log_event_idx": {"$exists": True}}) == 1
