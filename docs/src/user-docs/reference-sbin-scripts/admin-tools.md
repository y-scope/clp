# Admin tools

CLP provides a set of scripts that allow system administrators to manage their compressed logs. The
scripts are located in the `sbin/admin-tools/` directory within the CLP package.

Available scripts:

* [archive-manager.sh](#archive-managersh) for listing and deleting archives.
* [dataset-manager.sh](#dataset-managersh) for listing datasets and marking them as deleted (only
  for `clp-json`).

:::{note}
The admin scripts can only be used after CLP starts. For help using CLP, see
[clp-json quick start](../quick-start/clp-json.md) or [clp-text quick start](../quick-start/clp-text.md)
for details.
:::

:::{warning}
The admin scripts **should not** be run while users are compressing or searching logs with CLP.
Doing so may result in undefined behavior.
:::

---

## archive-manager.sh

`sbin/admin-tools/archive-manager.sh` allows users to list and delete archives. For complete usage
information, run:

```bash
sbin/admin-tools/archive-manager.sh --help
```

The script reads the CLP package's configuration file from `etc/clp-config.yaml` by default. To use
another file, specify `--config <path>` (or `-c <path>`).

:::{note}
`clp-json` groups archives into different datasets, whereas `clp-text` currently does not. When
using `archive-manager.sh` with `clp-json`, you should specify a specific dataset using
`--dataset <dataset>` before the subcommand (e.g., `--dataset <dataset> find`). Otherwise,
`archive-manager.sh` will only operate on archives in the dataset named `default`.

The exception is deleting archives by ID. Archive IDs identify archives across datasets, so
`--dataset` isn't allowed with them.
:::

`archive-manager.sh` doesn't list or delete the archives of datasets that are marked as deleted.

### Output

`find` and `del` write each archive that they list or delete to `stdout`, as a JSON object on its
own line:

```json
{"id":42,"uuid":"018e90e5-8b2a-4a61-a2fc-cac799936caf","dataset":"default","begin_ts":1700000000000,"end_ts":1700000600000}
```

* `id` is the archive's ID, and `uuid` is its UUID.
* `dataset` is the name of the dataset that the archive belongs to.
* `begin_ts` and `end_ts` are the timestamps of the archive's earliest and latest log events (in
  milliseconds since the Unix epoch). Both are `0` if the archive has no timestamps.

Logs are written to `stderr`.

### Examples

1. List all archives:

    ```bash
    sbin/admin-tools/archive-manager.sh find
    ```

2. List only archives whose log events fall entirely within a specified time range:

    ```bash
    sbin/admin-tools/archive-manager.sh find \
      --begin-ts <begin-epoch-time-millis> \
      --end-ts <end-epoch-time-millis>
    ```

    * Replace `<begin-epoch-time-millis>` with the timestamp of the time range's beginning (in
      milliseconds since the Unix epoch).
    * Replace `<end-epoch-time-millis>` with the timestamp of time range's end (in milliseconds
      since the Unix epoch).

3. Delete archives by ID:

    ```bash
    sbin/admin-tools/archive-manager.sh del by-ids <archive_id_0> <archive_id_1>
    ```

    * Replace `<archive_id_0>`, `<archive_id_1>`, etc. with the IDs of the archives to delete (the
      `id` values that `find` outputs).

4. Delete archives from a dataset by UUID:

    ```bash
    sbin/admin-tools/archive-manager.sh --dataset <dataset> \
      del by-ids --uuid <archive_uuid_0> <archive_uuid_1>
    ```

    * Replace `<dataset>` with the name of the dataset that the archives belong to. If you omit
      `--dataset`, the script uses the `default` dataset.
    * Replace `<archive_uuid_0>`, `<archive_uuid_1>`, etc. with the UUIDs of the archives to delete.

5. Delete archives whose log events fall entirely within a specified time range:

    :::{note}
    Only archives whose log events fall entirely within the specified time range will be deleted.
    Archives whose log events fall outside the specified time range will not be deleted, even if
    those archives also contain log events that fall inside the specified time range.

    `--begin-ts` is optional. Without it, the time range has no beginning. Archives without
    timestamps are treated as if all their log events were at timestamp `0`, so they're deleted if
    the time range includes `0`.
    :::

    ```bash
    sbin/admin-tools/archive-manager.sh del by-filter \
      --begin-ts <begin-epoch-time-millis> \
      --end-ts <end-epoch-time-millis>
    ```

    * Replace `<begin-epoch-time-millis>` with the timestamp of the time range's beginning (in
      milliseconds since the Unix epoch).
    * Replace `<end-epoch-time-millis>` with the timestamp of time range's end (in milliseconds
      since the Unix epoch).

6. List the archives that a `del` command would delete, without deleting them, by adding
   `--dry-run` after `del`:

    ```bash
    sbin/admin-tools/archive-manager.sh del --dry-run by-filter --end-ts <end-epoch-time-millis>
    ```

    * Replace `<end-epoch-time-millis>` with the timestamp of time range's end (in milliseconds
      since the Unix epoch).

### Limitations

* `archive-manager.sh` is not supported for Kubernetes (Helm) deployments when using filesystem
  storage (`archive_output.storage.type: "fs"`). The script relies on bind-mounting the archive
  directory into a Docker container, which is not possible when archives are backed by
  PersistentVolumeClaims inside the cluster.

* `archive-manager.sh` doesn't support managing archives stored on object storage.

* `archive-manager.sh` assumes that archive timestamps and the timestamps specified by the user
  are in the **UTC** time zone. (This is because CLP currently doesn't support parsing time zone
  information from log events that have it.) Using the script on archives with non-UTC timestamps
  can lead to an effective time range that is different from the intended value.

  To avoid this issue, you can adjust the given timestamps to account for the offset (in
  milliseconds):

  ```cpp
  adjusted_epoch_timestamp_millis = epoch_timestamp_millis - signed_utc_offset_millis
  ```

---

## dataset-manager.sh

`dataset-manager.sh` allows users to list datasets and mark them as deleted. For complete usage
information, run:

```bash
sbin/admin-tools/dataset-manager.sh --help
```

The script reads the CLP package's configuration file from `etc/clp-config.yaml` by default. To use
another file, specify `--config <path>` (or `-c <path>`).

:::{note}
Currently, `dataset-manager.sh` is only supported for `clp-json` (not `clp-text`).
:::

Deleting a dataset only marks it as deleted, without removing any files:

* The dataset's archives are no longer searchable. They remain in storage until the garbage
  collector deletes them according to the [archive retention period][archive-retention]
  (`archive_output.retention_period`). If no retention period is set, or if an archive has no
  timestamps, the archive remains in storage indefinitely.
* The dataset's name can't be reused, so compressing logs into it fails.

If you only want to delete some archives from the dataset, use
[archive-manager.sh](#archive-managersh) instead. `archive-manager.sh` can't access the archives of
a deleted dataset, so if you want to use it to remove the dataset's archives from storage, do so
before deleting the dataset.

:::{warning}
Deleting a dataset is permanent, including the `default` dataset, which `del --all` also deletes.
After `default` is deleted, compressing logs without specifying `--dataset` fails.
:::

### Examples

1. List all datasets that aren't marked as deleted:

    ```bash
    sbin/admin-tools/dataset-manager.sh list
    ```

2. Delete datasets by name:

    ```bash
    sbin/admin-tools/dataset-manager.sh del <dataset_0> <dataset_1> ... <dataset_n>
    ```

    * Replace `<dataset_0>`, `<dataset_1>`, etc. with the names of the datasets to delete.

3. Delete all datasets, including `default`:

    ```bash
    sbin/admin-tools/dataset-manager.sh del --all
    ```

[archive-retention]: ../guides-retention.md#archive-retention-period
