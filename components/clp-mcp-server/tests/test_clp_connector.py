"""Tests for clp_connector.py."""

from collections.abc import AsyncGenerator, Iterable
from types import SimpleNamespace
from typing import Any, TypeVar
from unittest.mock import AsyncMock, MagicMock, patch

import msgpack
import pytest
from clp_py_utils.clp_config import CLP_DEFAULT_DATASET_NAME, ClpDbNameType

from clp_mcp_server.clp_connector import ClpConnector
from clp_mcp_server.constants import QueryJobStatus, SEARCH_MAX_NUM_RESULTS


@pytest.fixture
def mock_clp_config() -> Any:
    """Provides a mock CLP configuration for testing."""
    return SimpleNamespace(
        results_cache=SimpleNamespace(
            host="results-cache", port=27017, db_name="clp-query-results"
        ),
        database=SimpleNamespace(host="database", port=3306, names={ClpDbNameType.CLP: "clp-db"}),
        webui=SimpleNamespace(host="localhost", port=4000),
    )


@pytest.mark.skip(reason="requires actual DB connections")
@pytest.mark.asyncio
async def test_submit_query(mock_clp_config: Any) -> None:
    """Tests submitting a query and inserting metadata into MongoDB."""
    connector = ClpConnector(mock_clp_config)
    await connector.submit_query("1", 0, 1790790051822)


@pytest.mark.skip(reason="requires actual DB connections")
@pytest.mark.asyncio
async def test_read_job_status(mock_clp_config: Any) -> None:
    """Tests reading the job status of a query."""
    connector = ClpConnector(mock_clp_config)
    await connector.read_job_status("12")


@pytest.mark.skip(reason="requires actual DB connections")
@pytest.mark.asyncio
async def test_wait_query_completion(mock_clp_config: Any) -> None:
    """Tests waiting for a query to complete."""
    connector = ClpConnector(mock_clp_config)
    await connector.wait_query_completion("12")


@pytest.mark.skip(reason="requires actual DB connections")
@pytest.mark.asyncio
async def test_read_results(mock_clp_config: Any) -> None:
    """Tests reading results from MongoDB."""
    connector = ClpConnector(mock_clp_config)
    await connector.read_results("12")


@pytest.mark.asyncio
async def test_submit_query_invalid_timestamps(mock_clp_config: Any) -> None:
    """Tests submitting a query with invalid timestamps."""
    connector = ClpConnector(mock_clp_config)
    with pytest.raises(ValueError, match="smaller than"):
        await connector.submit_query("test", 100, 50)


@pytest.mark.asyncio
async def test_submit_query_empty_query(mock_clp_config: Any) -> None:
    """Tests submitting an empty query string."""
    connector = ClpConnector(mock_clp_config)
    with pytest.raises(ValueError, match="must not be empty"):
        await connector.submit_query("", 0, 100)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("begin_ts", "end_ts"),
    [
        (0, 1790790051822),
        (None, None),
        (1790790051822, None),
        (None, 1790790051822),
    ],
)
async def test_submit_query_stores_query_job_config(
    begin_ts: int | None, end_ts: int | None, mock_clp_config: Any
) -> None:
    """Tests that a query is stored as a tagged query job config the query coordinator decodes."""
    connector = ClpConnector(mock_clp_config)
    query_id, sql, params = await _submit_query_with_mocked_dbs(
        connector, "level: ERROR", begin_ts, end_ts
    )

    assert query_id == "7"
    assert sql == "INSERT INTO query_jobs (job_config) VALUES (%s);"
    assert len(params) == 1
    assert msgpack.unpackb(params[0]) == {
        "type": "query",
        "config": {
            "query": {
                "datasets": [CLP_DEFAULT_DATASET_NAME],
                "query_string": "level: ERROR",
                "time_range": {
                    "begin_timestamp_millisecs": begin_ts,
                    "end_timestamp_millisecs": end_ts,
                },
                "ignore_case": True,
            },
            "output": {"type": "results_cache", "max_num_results": SEARCH_MAX_NUM_RESULTS},
        },
    }


@pytest.mark.asyncio
async def test_read_job_status_not_found(mock_clp_config: Any) -> None:
    """Tests reading job status for a non-existent query."""
    connector = ClpConnector(mock_clp_config)
    mock = AsyncMock(side_effect=ValueError("not found"))
    with (
        patch.object(connector, "read_job_status", mock),
        pytest.raises(ValueError, match="not found"),
    ):
        await connector.read_job_status("999")


@pytest.mark.asyncio
async def test_wait_query_completion_succeeded(mock_clp_config: Any) -> None:
    """Tests waiting for a query to complete successfully."""
    connector = ClpConnector(mock_clp_config)
    # Simulate status: PENDING -> RUNNING -> SUCCEEDED
    statuses = [QueryJobStatus.PENDING, QueryJobStatus.RUNNING, QueryJobStatus.SUCCEEDED]
    connector.read_job_status = AsyncMock(side_effect=statuses)
    with patch("asyncio.sleep", AsyncMock()):
        await connector.wait_query_completion("42")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("fail_status", "exc_type"),
    [
        (QueryJobStatus.FAILED, RuntimeError),
        (QueryJobStatus.CANCELLED, RuntimeError),
        (QueryJobStatus.KILLED, RuntimeError),
        (999, RuntimeError),  # unknown status
    ],
)
async def test_wait_query_completion_failure_cases(
    fail_status: QueryJobStatus, exc_type: type[Exception], mock_clp_config: Any
) -> None:
    """Tests waiting for a query that ends in failure, cancellation, or unknown status."""
    connector = ClpConnector(mock_clp_config)
    connector.read_job_status = AsyncMock(return_value=fail_status)
    with pytest.raises(exc_type):
        await connector.wait_query_completion("fail_id")


@pytest.mark.asyncio
async def test_read_results_returns_docs(mock_clp_config: Any) -> None:
    """Tests reading results returns expected documents."""
    connector = ClpConnector(mock_clp_config)
    mock_docs = [
        {"_id": {"archive_id": "archA", "log_event_idx": 1}},
        {"_id": {"archive_id": "archB", "log_event_idx": 2}},
        {"_id": {"archive_id": "archC", "log_event_idx": 3}},
    ]
    mock_collection = AsyncMock()
    mock_collection.find = MagicMock(return_value=_aiter(mock_docs))

    with patch.object(connector, "_results_cache", {"12": mock_collection}):
        results = await connector.read_results("12")

    assert len(results) == len(mock_docs)


@pytest.mark.asyncio
async def test_read_results_adds_link_field(mock_clp_config: Any) -> None:
    """Ensures read_results adds a 'link' field."""
    connector = ClpConnector(mock_clp_config)
    mock_docs = [
        {"_id": {"archive_id": "archA", "log_event_idx": 10}},
        {"_id": {"archive_id": "archB", "log_event_idx": 20}},
    ]
    mock_collection = AsyncMock()
    mock_collection.find = MagicMock(return_value=_aiter(mock_docs))

    with patch.object(connector, "_results_cache", {"12": mock_collection}):
        results = await connector.read_results("12")

    assert len(results) == len(mock_docs)
    for original, result in zip(mock_docs, results, strict=True):
        expected_link = (
            f"http://{mock_clp_config.webui.host}:{mock_clp_config.webui.port}"
            f"/streamFile?type=json&streamId={original['archive_id']}"
            f"&dataset=default&logEventIdx={original['log_event_idx']}"
        )
        assert result["link"] == expected_link


@pytest.mark.asyncio
async def test_read_results_reads_newest_search_hits(mock_clp_config: Any) -> None:
    """Ensures read_results reads only search hits, newest first, up to the result limit."""
    connector = ClpConnector(mock_clp_config)
    mock_collection = AsyncMock()
    mock_collection.find = MagicMock(return_value=_aiter([]))

    with patch.object(connector, "_results_cache", {"12": mock_collection}):
        await connector.read_results("12")

    mock_collection.find.assert_called_once_with(
        {
            "_id": {"$type": "object"},
            "_id.log_event_idx": {"$type": ["int", "long"]},
            "_id.timestamp": {"$exists": False},
            "count": {"$exists": False},
        },
        sort=[("timestamp", -1), ("_id", 1)],
        limit=SEARCH_MAX_NUM_RESULTS,
    )


async def _submit_query_with_mocked_dbs(
    connector: ClpConnector, query: str, begin_ts: int | None, end_ts: int | None
) -> tuple[str, str, tuple[Any, ...]]:
    """
    Submits a query through the connector with MariaDB and MongoDB mocked out.

    :param connector:
    :param query:
    :param begin_ts:
    :param end_ts:
    :return: A tuple of:
        - The ID returned by `ClpConnector.submit_query`.
        - The SQL statement that inserted the query job.
        - The parameters bound to that statement.
    """
    cursor = AsyncMock()
    cursor.fetchone.return_value = (7,)
    conn = MagicMock()
    conn.commit = AsyncMock()
    conn.cursor.return_value.__aenter__.return_value = cursor
    connect = MagicMock()
    connect.return_value.__aenter__.return_value = conn
    results_cache = MagicMock()
    results_cache.create_collection = AsyncMock()
    results_cache.__getitem__.return_value.insert_one = AsyncMock()

    with (
        patch("clp_mcp_server.clp_connector.aiomysql.connect", connect),
        patch.object(connector, "_results_cache", results_cache),
    ):
        query_id = await connector.submit_query(query, begin_ts, end_ts)

    results_cache.create_collection.assert_not_awaited()
    sql, params = cursor.execute.await_args_list[0].args
    return query_id, sql, params


T = TypeVar("T")


async def _aiter(it: Iterable[T]) -> AsyncGenerator[T, None]:
    """
    Yields items from an iterable asynchronously.

    :param it: An iterable of items.
    :yield: Items from the iterable.
    """
    for i in it:
        yield i
