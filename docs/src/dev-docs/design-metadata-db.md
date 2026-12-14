# Metadata database

:::{warning}
🚧 This section is still under construction.
:::

CLP's metadata database describes the datasets and archives that `clp-json` stores. Every dataset
shares the same set of metadata tables, and each row in a per-archive table is keyed by its
dataset's ID. External tools (e.g., a CLP Presto connector) can use these tables to locate the
archives that belong to a dataset.

[Table 1](#table-1) lists the metadata tables.

(table-1)=
:::{card}

| Table name               | Description                                                                                            |
|--------------------------|--------------------------------------------------------------------------------------------------------|
| `clp_datasets`           | One row per dataset.                                                                                   |
| `clp_archives`           | One row per archive, keyed by the archive's `dataset_id`.                                              |
| `clp_long_span_archives` | One row per archive whose log events span more than 24 hours, keyed by its `dataset_id`.               |
| `clp_column_metadata`    | One row per column (name and type) that appears in any of a dataset's archives, keyed by `dataset_id`. |

+++
**Table 1**: CLP's metadata tables.
:::

## Datasets table

[Table 2](#table-2) describes the high-level schema of the datasets table.

(table-2)=
:::{card}

| Column name              | Type              | Description                                                                                                                |
|--------------------------|-------------------|----------------------------------------------------------------------------------------------------------------------------|
| id                       | SMALLINT UNSIGNED | The dataset's ID, which the other metadata tables use to refer to the dataset.                                             |
| name                     | VARCHAR(255)      | The *unique* name of the dataset.                                                                                          |
| archive_storage_path     | VARCHAR(4096)     | The directory (filesystem) or key prefix (object storage) under which the dataset's archives are stored.                   |
| retention_period_minutes | INT UNSIGNED      | The dataset's retention period. Currently always `NULL`, since `archive_output.retention_period` applies to every dataset. |
| is_deleted               | BOOLEAN           | Whether the dataset is marked as deleted.                                                                                  |

+++
**Table 2**: The high-level schema of CLP's datasets table.
:::

A dataset that is marked as deleted keeps its row, so its name can't be reused. Its archives are no
longer searchable.

## Archives table

[Table 3](#table-3) describes the high-level schema of the archives table.

(table-3)=
:::{card}

| Column name                  | Type              | Description                                                         |
|------------------------------|-------------------|---------------------------------------------------------------------|
| id                           | BIGINT UNSIGNED   | The archive's ID within the metadata database.                      |
| dataset_id                   | SMALLINT UNSIGNED | The ID of the dataset that the archive belongs to.                  |
| uuid                         | BINARY(16)        | The archive's UUID.                                                 |
| begin_timestamp_millisecs    | BIGINT            | The timestamp of the earliest log event in the archive.             |
| end_timestamp_millisecs      | BIGINT            | The timestamp of the most recent log event in the archive.          |
| num_uncompressed_bytes       | BIGINT UNSIGNED   | The total size of the log events in the archive before compression. |
| num_compressed_bytes         | BIGINT UNSIGNED   | The size of the archive.                                            |
| creation_timestamp_millisecs | BIGINT            | The time at which the archive was created.                          |
| compression_job_id           | INT               | The ID of the compression job that created the archive.             |

+++
**Table 3**: The high-level schema of CLP's archives table. All timestamps are in milliseconds since
the Unix epoch.
:::

The `clp_long_span_archives` table duplicates the timestamp range and UUID of each archive whose log
events span more than 24 hours, so that queries can find such archives efficiently.

## Locating a dataset's archives

Each archive is stored at `<archive_storage_path>/<uuid>`, where `<archive_storage_path>` is the
value in the dataset's `clp_datasets` row, and `<uuid>` is the archive's `uuid` formatted as a
canonical (lowercase, hyphenated) UUID string:

* With filesystem storage, `<archive_storage_path>/<uuid>` is the archive's path.
* With object storage, `<archive_storage_path>/<uuid>` is the archive's object key in the bucket
  configured in `archive_output.storage`.

:::{note}
CLP typically runs in containers, so when storing archives on a local filesystem,
`archive_storage_path` is the path inside the containers. For external tools to locate these
archives, they must map the path to the archive directory on the host filesystem.
:::
