import logging
import os
import pathlib
import shutil
from datetime import datetime, timezone

from bson import ObjectId
from clp_py_utils.clp_config import (
    ArchiveOutput,
    FsStorage,
    StorageEngine,
    StorageType,
)
from clp_py_utils.s3_utils import s3_delete_objects

from job_orchestration.garbage_collector.constants import ARCHIVE_GARBAGE_COLLECTOR_NAME

# Not from `get_logger`, which would add a second console handler to the collector's logger.
logger = logging.getLogger(ARCHIVE_GARBAGE_COLLECTOR_NAME)


def validate_storage_type(output_config: ArchiveOutput, storage_engine: str) -> None:
    storage_type = output_config.storage.type
    if StorageType.S3 == storage_type:
        if StorageEngine.CLP_S != storage_engine:
            raise ValueError(
                f"{storage_type} is not supported when using storage engine {storage_engine}"
            )
    elif StorageType.FS != storage_type:
        raise ValueError(f"Unsupported Storage type: {storage_type}")


def get_oid_with_expiry_time(expiry_epoch_secs: int) -> ObjectId:
    return ObjectId.from_datetime(datetime.fromtimestamp(expiry_epoch_secs, tz=timezone.utc))


def validate_storage_path(output_config: ArchiveOutput, storage_path: str) -> None:
    """
    Validates that a storage path can be passed to `execute_deletion_by_storage_paths`.

    :param output_config:
    :param storage_path:
    :raises ValueError: If the storage type is FS and `storage_path` isn't absolute.
    """
    if (
        StorageType.FS == output_config.storage.type
        and not pathlib.Path(storage_path).is_absolute()
    ):
        raise ValueError(f"Archive storage path `{storage_path}` isn't absolute.")


def execute_fs_deletion(fs_storage_config: FsStorage, candidate: str) -> None:
    """
    Deletes a candidate (either a directory or a file) from the filesystem storage. The full path
    of the candidate is constructed as `fs_storage_config.directory / candidate`. The function
    performs no action if the candidate does not exist.

    :param fs_storage_config:
    :param candidate: Relative path of the file or directory to delete.
    """
    _delete_fs_path(fs_storage_config.directory / candidate)


def execute_deletion(output_config: ArchiveOutput, deletion_candidates: set[str]) -> None:
    storage_config = output_config.storage
    storage_type = storage_config.type

    if StorageType.S3 == storage_type:
        s3_delete_objects(storage_config.s3_config, deletion_candidates)
    elif StorageType.FS == storage_type:
        for candidate in deletion_candidates:
            execute_fs_deletion(storage_config, candidate)
    else:
        raise ValueError(f"Unsupported Storage type: {storage_type}")


def execute_deletion_by_storage_paths(
    output_config: ArchiveOutput, storage_paths: set[str]
) -> None:
    """
    Deletes archives by their full storage paths. Unlike `execute_deletion`'s candidates, the paths
    aren't relative to the configured directory or key prefix.

    :param output_config:
    :param storage_paths: Absolute paths for FS, or full object keys in the configured bucket for
        S3.
    :raises ValueError: If the storage type is unsupported.
    :raises: Propagates `s3_delete_objects`'s exceptions.
    :raises: Propagates `_delete_fs_path`'s exceptions.
    """
    storage_config = output_config.storage
    storage_type = storage_config.type

    if StorageType.S3 == storage_type:
        # `s3_delete_objects` prepends `key_prefix`, which `storage_paths` already include.
        s3_config = storage_config.s3_config.model_copy(update={"key_prefix": ""})
        s3_delete_objects(s3_config, storage_paths)
    elif StorageType.FS == storage_type:
        for storage_path in storage_paths:
            _delete_fs_path(pathlib.Path(storage_path))
    else:
        raise ValueError(f"Unsupported Storage type: {storage_type}")


class DeletionCandidatesBuffer:
    """
    Represents an in-memory buffer for deletion candidates with fault-tolerance support.

    This class supports recovering from a previous failure by reading previously persisted
    candidates from a recovery file. The user is expected to explicitly call
    `persist_new_candidates` to persist any new candidates on to the disk for fault-tolerance
    purposes, before committing the deletion of their metadata.

    :param recovery_file_path: Path to the file used for recovering and persisting candidates.
    :raises ValueError: If the recovery path exists but is not a file.
    """

    def __init__(self, recovery_file_path: pathlib.Path):
        self._recovery_file_path: pathlib.Path = recovery_file_path
        self._candidates: set[str] = set()
        self._candidates_to_persist: list[str] = list()

        if not self._recovery_file_path.exists():
            return

        if not self._recovery_file_path.is_file():
            raise ValueError(f"{self._recovery_file_path} does not resolve to a file")

        self._discard_incomplete_last_line()

        with open(self._recovery_file_path, "r") as f:
            for line in f:
                self._candidates.add(line.strip())

    def add_candidate(self, candidate: str) -> None:
        if candidate not in self._candidates:
            self._candidates.add(candidate)
            self._candidates_to_persist.append(candidate)

    def get_candidates(self) -> set[str]:
        return self._candidates

    def persist_new_candidates(self) -> None:
        """
        Persists any new deletion candidates buffered in `_candidates_to_persist` by appending them
        to the recovery file, then clears `_candidates_to_persist`.
        This method returns immediately if `_candidates_to_persist` is empty.
        """
        if len(self._candidates_to_persist) == 0:
            return

        with open(self._recovery_file_path, "a") as f:
            f.writelines(f"{candidate}\n" for candidate in self._candidates_to_persist)

        self._candidates_to_persist.clear()

    def clear(self):
        """
        Clears the in-memory buffer of candidates and removes the recovery file.

        This is intended to be called after the caller finished processing all candidates (i.e.,
        when recovery is no longer needed for the candidates.)
        """
        self._candidates.clear()
        if self._recovery_file_path.exists():
            os.unlink(self._recovery_file_path)

    def _discard_incomplete_last_line(self) -> None:
        """
        Truncates the recovery file to the end of its last complete line.

        A last line without a newline is a write that didn't complete, so it may name a parent
        directory of its candidate. The candidate's metadata wasn't deleted, since that is only
        committed after the write.
        """
        content = self._recovery_file_path.read_bytes()
        complete_lines_size = content.rfind(b"\n") + 1
        if len(content) == complete_lines_size:
            return

        logger.warning(f"Discarding the incomplete last line of `{self._recovery_file_path}`.")
        os.truncate(self._recovery_file_path, complete_lines_size)


def _delete_fs_path(path: pathlib.Path) -> None:
    """
    Deletes a directory or a file. The function performs no action if `path` does not exist.

    :param path:
    :raises: Propagates `shutil.rmtree`'s exceptions.
    :raises: Propagates `os.remove`'s exceptions.
    """
    if not path.exists():
        return

    if path.is_dir():
        shutil.rmtree(path)
    else:
        os.remove(path)
