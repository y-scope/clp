# Metadata database

:::{warning}
🚧 This section is still under construction.
:::

CLP stores the metadata of every `clp-json` dataset in a single set of tables, where each row refers
to its dataset by the dataset's ID. External tools (e.g., a CLP Presto connector) can use these
tables to [locate the archives](#locating-a-datasets-archives) that belong to a dataset. The tables
are:

* `clp_datasets` has a row for each [dataset](#datasets-table).
* `clp_archives` has a row for each archive, with the archive's UUID, time range, and sizes.
* `clp_long_span_archives` has an additional row for each archive whose log events span more than 24
  hours, which CLP uses to find archives by time range.
* `clp_column_metadata` has the names and types of the columns in each dataset.

## Datasets table

The datasets table, `clp_datasets`, describes each dataset stored in CLP. [Table 1](#table-1)
describes the columns that external tools need.

(table-1)=
:::{card}

| Column name          | Type              | Description                                                       |
|----------------------|-------------------|-------------------------------------------------------------------|
| id                   | SMALLINT UNSIGNED | The dataset's ID, which the other metadata tables refer to it by. |
| name                 | VARCHAR(255)      | The *unique* name of the dataset.                                 |
| archive_storage_path | VARCHAR(4096)     | The path where the dataset's archives are stored.                 |
| is_deleted           | BOOLEAN           | Whether the dataset is marked as deleted.                         |

+++
**Table 1**: The high-level schema of CLP's datasets table.
:::

A dataset's `archive_storage_path` is fixed when the dataset is created.

Deleting a dataset only marks it as deleted. The dataset keeps its row, so its name can't be reused,
and its archives are no longer searchable. External tools should ignore datasets that are marked as
deleted.

## Locating a dataset's archives

To locate the archives of a dataset:

1. Find the dataset's row in `clp_datasets` by its `name`, and get its `id` and
   `archive_storage_path`.
2. Get the `uuid` of each row in `clp_archives` whose `dataset_id` is the dataset's `id`. UUIDs are
   stored as 16 bytes (`BINARY(16)`).
3. Each archive is stored at `<archive_storage_path>/<uuid>`, where `<uuid>` is the UUID's
   lowercase, hyphenated string (e.g., `018e90e5-8b2a-4a61-a2fc-cac799936caf`).

How to interpret `archive_storage_path` depends on the type of archive storage:

* **Filesystem**: It's the absolute path *inside CLP's containers*, i.e.,
  `/var/data/archives/<dataset>`, rather than the path on the host. In Docker Compose deployments,
  `/var/data/archives` is where the host directory configured by `archive_output.storage.directory`
  is mounted. An external tool that runs outside CLP's containers must either mount that directory
  at the same path, or replace `/var/data/archives` with the directory's path.
* **Object storage**: It's the configured `key_prefix` joined with the dataset's name (e.g.,
  `archives/<dataset>`), so the path of an archive is its object key. The metadata database doesn't
  store the bucket, which is configured by `archive_output.storage.s3_config.bucket`.
