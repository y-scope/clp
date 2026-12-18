"""Package tests for top-N JSON searches."""

import json
import uuid
from collections.abc import Iterator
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
_TIMESTAMPS = [1_704_067_200_000 + i * _MINUTE_MS for i in range(5)]


def _read_events(client: httpx.Client, uri: str) -> list[dict[str, Any]]:
    with connect_sse(client, "GET", uri) as stream:
        stream.response.raise_for_status()
        return [event.json() for event in stream.iter_sse()]


@pytest.fixture(scope="module")
def top_n_dataset(
    clp_package: ClpPackage, tmp_path_factory: pytest.TempPathFactory
) -> Iterator[str]:
    """Compress one event per archive for all top-N searches."""
    dataset = f"top_n_{uuid.uuid4().hex[:12]}"
    tmp_path = tmp_path_factory.mktemp(dataset)
    messages = ["needle", "needle", "needle", "other", "other"]
    clp_package.path_config.clear_archives()
    try:
        for timestamp, message in zip(_TIMESTAMPS, messages, strict=True):
            source = tmp_path / f"{timestamp}.jsonl"
            source.write_text(json.dumps({"timestamp": timestamp, "message": message}) + "\n")
            args = CompressArgs(
                script_path=clp_package.path_config.compress_path,
                config=clp_package.temp_config_file_path,
                dataset=dataset,
                timestamp_key="timestamp",
                paths=[source],
            )
            result = ClpAction.from_args(args).verify_returncode()
            assert result, result.failure_message
        yield dataset
    finally:
        clp_package.path_config.clear_archives()


@pytest.mark.search
@pytest.mark.parametrize(
    ("query", "limit", "matches", "expected_candidate_count"),
    [
        pytest.param("*", 1, _TIMESTAMPS, 1, id="pruning"),
        pytest.param('message: "needle"', 2, _TIMESTAMPS[:3], None, id="sparse"),
        pytest.param('message: "absent"', 2, [], 0, id="no-matches"),
    ],
)
def test_top_n_search(  # noqa: PLR0913
    clp_package: ClpPackage,
    top_n_dataset: str,
    query: str,
    limit: int,
    matches: list[int],
    expected_candidate_count: int | None,
) -> None:
    """Return the newest matching hits while counting all matches in the timeline."""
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
            output: dict[str, Any] = {"type": "results_cache", "max_num_results": limit}
            if with_timeline:
                output["aggregation"] = {
                    "type": "count_by_time",
                    "bucket_size_millisecs": _MINUTE_MS,
                }
            response = client.post(
                "/query",
                json={
                    "query": {"datasets": [top_n_dataset], "query_string": query},
                    "output": output,
                },
            )
            response.raise_for_status()
            results_uri = response.json()["query_results_uri"]
            hits_uri = f"{results_uri}?raw_docs=true&sorted=true"
            hits = _read_events(client, hits_uri)
            assert [hit["timestamp"] for hit in hits] == matches[-limit:][::-1]

            if with_timeline:
                assert _read_events(client, f"{results_uri}/timeline") == [
                    {"timestamp": timestamp, "count": 1} for timestamp in matches
                ]
                assert _read_events(client, hits_uri) == hits

            if expected_candidate_count is not None:
                job_id = results_uri.rsplit("/", 1)[-1]
                collection = mongo[cache.db_name][job_id]
                candidate_count = collection.count_documents(
                    {"_id.log_event_idx": {"$exists": True}}
                )
                assert candidate_count == expected_candidate_count
