# Using Presto with CLP

[Presto] is a distributed SQL query engine that can be used to query data stored in CLP (using SQL).
This guide describes how to set up and use Presto with CLP.

:::{warning}
Currently, only the [clp-json](quick-start/clp-json.md) flavor of CLP supports queries through
Presto.
:::

:::{note}
This integration with Presto is under development and may change in the future. It is also being
maintained in a [fork][yscope-presto] of the Presto project. At some point, these changes will have
been merged into the main Presto repository so that you can use official Presto releases with CLP.
:::

## Deployment options

CLP supports Presto through two deployment methods:

* **[Kubernetes (Helm)](#kubernetes-helm)**: Presto is deployed as part of the CLP Helm chart. This
  is the simplest option if you are already using the [Kubernetes deployment][k8s-deployment].
* **[Docker Compose](#docker-compose)**: Presto is deployed separately using Docker Compose alongside
  a CLP package installation.

## Kubernetes (Helm)

When deploying CLP on Kubernetes using Helm, Presto can be enabled by setting `clpConfig.presto` to
a non-null configuration and `clpConfig.webui.query_engine` to `"presto"`. The `query_engine` setting controls
which search interface the Web UI displays. Presto runs alongside the existing compression pipeline;
the clp-s native query components can optionally be disabled to save resources.

### Requirements

* A running CLP Kubernetes deployment (see the [Kubernetes deployment guide][k8s-deployment])

### Set up

1. Create a values file to enable Presto:

   ```{code-block} yaml
   :caption: presto-values.yaml

   clpConfig:
     webui:
       query_engine: "presto"

     # Optional: Disable the clp-s native query pipeline to save resources.
     query_scheduler: null
     query_worker: null
     reducer: null

     # Disable results cache retention since the Presto integration doesn't yet support
     # garbage collection of search results.
     results_cache:
       retention_period: null

     presto:
       port: 30889
       coordinator:
         logging_level: "INFO"
         query_max_memory_gb: 1
         query_max_memory_per_node_gb: 1
         # See "Worker memory" below.
         max_concurrent_queries: 2
       worker:
         query_memory_gb: 4
         system_memory_gb: 8
         # See "Worker memory" below.
         max_drivers_per_task: 1
       # Split filter config for the Presto CLP connector. For each dataset, add a filter entry.
       # Replace <dataset> with the dataset name (use "default" if you didn't specify one when
       # compressing) and <timestamp-key> with the timestamp key used during compression.
       # See https://docs.yscope.com/presto/connector/clp.html#split-filter-config-file
       split_filter:
         clp.default.<dataset>:
           - columnName: "<timestamp-key>"
             customOptions:
               rangeMapping:
                 lowerBound: "begin_timestamp"
                 upperBound: "end_timestamp"
             required: false
   ```

2. Install (or upgrade) the Helm chart with the Presto values:

   ```bash
   helm install clp clp/clp DOCS_VAR_HELM_VERSION_FLAG -f presto-values.yaml
   ```

3. Verify that the Presto coordinator and worker pods are running:

   ```bash
   kubectl get pods -l "app.kubernetes.io/component in (presto-coordinator, presto-worker)"
   ```

Once the pods are ready, you can [query your logs through Presto](#querying-your-logs-through-presto)
using CLP's Web UI.

:::{note}
When using Kubernetes, Presto worker scheduling can be configured using the
`scheduling.prestoWorker` key in Helm values. Presto coordinator scheduling uses
`scheduling.prestoCoordinator`. See the [component scheduling][k8s-scheduling] section of the
Kubernetes deployment guide for details.
:::

### Worker memory

A Presto worker holds every archive that it's scanning decompressed in memory, and Presto doesn't
count this memory towards `clpConfig.presto.worker.system_memory_gb`. Each archive takes about
`clpConfig.archive_output.target_segment_size` plus
`clpConfig.archive_output.target_dictionaries_size`, which is 288 MiB by default. Unless you limit
them, a query scans as many archives at once as the worker's node has CPU cores and any number of
queries run at once, so a few concurrent queries can use more memory than the worker has and get it
killed.

Two settings limit the archives that a worker scans at once to their product, for each table that a
query scans:

* `clpConfig.presto.coordinator.max_concurrent_queries`: How many queries run at once. The rest wait
  in a queue.
* `clpConfig.presto.worker.max_drivers_per_task`: How many archives one table scan reads at once on
  a worker.

A query that ends early, at its `LIMIT` or because it's cancelled, keeps its archives until its
scans finish reading them, while the next query already runs. A worker can therefore briefly hold
more archives than the product: plan for twice as many, and for more if users may cancel several
queries in a row. With the values above, twice the product is 2 × 2 × 1 = 4 archives, which take
about 4 × 288 MiB = 1.1 GiB. The worker's memory limit (`resources.prestoWorker.limits.memory`)
must leave room for this memory in addition to the memory that Presto tracks, which
`clpConfig.presto.worker.system_memory_gb` caps. Lower values use less memory, but queries wait
longer in the queue and scan fewer archives in parallel.

### Archives on S3

When archives are stored on S3 (`global.archiveOutputStorageType: "s3"`), Presto workers read them
using the archive output's `aws_authentication` setting, whose `type` must be one of:

* `credentials`: The workers use the configured access key.
* `default`: The workers get credentials from the AWS default credential provider chain. For
  example, on Amazon EKS, you can give CLP's pods an [IAM role for their service account][irsa]
  (IRSA) by annotating it:

  ```yaml
  serviceAccount:
    annotations:
      eks.amazonaws.com/role-arn: "arn:aws:iam::<account-id>:role/<role-name>"
  ```

  The role needs permission to read the archives (`s3:GetObject`).

:::{note}
`default` authentication requires a CLP Presto connector that supports it. The chart's default
connector doesn't yet, so until it does, set `image.clpConnector` to a connector installer image
that does.
:::

### Images

The chart runs Presto coordinator and worker images that don't include CLP's connector, and installs
the [CLP Presto connector][clp-presto-connector] into them when their pods start. These images are
set using `image.prestoCoordinator`, `image.prestoWorker`, and `image.clpConnector`. Each accepts a
`tag`, a `digest`, or both; when both are set, the digest selects the image. The default images are
multi-architecture (`linux/amd64` and `linux/arm64`). The coordinator and worker must run the same
Presto version, which the connector must support.

:::{warning}
The connector must be built against the Presto sources that the coordinator and worker images were
built from. A worker that loads a connector built against other sources crashes.
:::

## Docker Compose

### Requirements

* [CLP][clp-releases] (clp-json) v0.5.0 or higher
* [Docker] v28 or higher
* [Docker Compose][docker-compose] v2.20.2 or higher
* Python
* python3-venv (for the version of Python installed)

### Set up

Using Presto with CLP via Docker Compose requires:

* [Setting up CLP](#setting-up-clp) and compressing some logs.
* [Setting up Presto](#setting-up-presto) to query CLP's metadata database and archives.

### Setting up CLP

1. Follow the [quick-start](quick-start/index.md) guide to download and extract the CLP package,
   but don't start the package just yet.
2. Before starting the package, update the package's config file (`etc/clp-config.yaml`) as follows:

    * Set the `webui.query_engine` key to `"presto"`.

      ```yaml
      webui:
        query_engine: "presto"
      ```

    * Set the `results_cache.retention_period` key to `null` since the CLP + Presto integration
      doesn't yet support garbage collection.

      ```yaml
      results_cache:
      #  host: "localhost"
      #  port: 27017
      #  db_name: "clp-query-results"
      #  stream_collection_name: "stream-files"
      #
      #  # Retention period for search results, in minutes. Set to null to disable automatic deletion.
        retention_period: null
      ```

    * Optional: Disable the native query pipeline to save resources.

      ```yaml
      query_scheduler: null
      query_worker: null
      reducer: null
      ```

    * Update the `presto` key with the host and port of the Presto cluster. If you follow the
      [Setting up Presto](#setting-up-presto) section, the host is `localhost` and the port is
      `8889`.

      ```yaml
      presto:
        host: "<ip-address>"
        port: <port>
      ```

      :::{note}
      Presto doesn't need to be running before you start CLP.
      :::

3. If you'd like to store your compressed logs on S3, follow the
   [using object storage](guides-using-object-storage/index.md) guide.

   :::{note}
   Currently, the Presto integration only supports the
   [credentials](guides-using-object-storage/aws-s3/clp-config.md#credentials) authentication type.
   :::

4. Continue following the [quick-start](./quick-start/index.md#using-clp) guide to start CLP and
   compress your logs. A sample dataset that works well with Presto is [postgresql].

### Setting up Presto

1. Clone the CLP repository:

    ```bash
    git clone --branch DOCS_VAR_CLP_GIT_REF https://github.com/y-scope/clp.git
    ```

2. Navigate to the `tools/deployment/presto-clp` directory in your terminal.
3. Generate the necessary config for Presto to work with CLP:

    ```bash
    scripts/set-up-config.sh <clp-json-dir>
    ```

    * Replace `<clp-json-dir>` with the location of the clp-json package you set up in the previous
      section.

4. Configure Presto to use CLP's metadata database as follows:

    * Open and edit `coordinator/config-template/split-filter.json`.
    * For each dataset you want to query, add a filter config of the form:

      ```json
      {
        "clp.default.<dataset>": [
          {
            "columnName": "<timestamp-key>",
            "customOptions": {
              "rangeMapping": {
                "lowerBound": "begin_timestamp",
                "upperBound": "end_timestamp"
              }
            },
            "required": false
          }
        ]
      }
      ```

      * Replace `<dataset>` with the name of the dataset you want to query. (If you didn't specify a
        dataset when compressing your logs, they would be compressed into the `default` dataset.)
      * Replace `<timestamp-key>` with the timestamp key you specified when compressing logs for
        this particular dataset.
    * The complete syntax for this file is [here][clp-connector-docs].

5. Start a Presto cluster by running:

    ```bash
    docker compose up --wait
    ```

    * To use more than one Presto worker, you can use the `--scale` option as follows:

      ```bash
      docker compose up --wait --scale presto-worker=<num-workers>
      ```

      * Replace `<num-workers>` with the number of Presto worker nodes you want to run.

### Stopping the Presto cluster

To stop the Presto cluster:

```bash
docker compose stop
```

To clean up the Presto cluster entirely:

```bash
docker compose down
```

## Querying your logs through Presto

You can query your compressed logs in your browser from [CLP's UI](#querying-from-clps-ui), or
from the command line using the [Presto CLI](#querying-from-the-presto-cli).

Each dataset in CLP shows up as a table in Presto. To show all available datasets:

```sql
SHOW TABLES;
```

:::{note}
If you didn't specify a dataset when compressing your logs in CLP, your logs will have been stored
in the `default` dataset.
:::

To show all available columns in the `default` dataset:

```sql
DESCRIBE default;
```

If you wish to show the columns of a different dataset, replace `default` above.

To query the logs in this dataset:

```sql
SELECT * FROM default LIMIT 1;
```

All kv-pairs in each log event can be queried directly using dot-notation. For example, if your logs
contain the field `foo.bar`, you can query it using:

```sql
SELECT foo.bar FROM default LIMIT 1;
```

### Querying from CLP's UI

CLP's UI should be available at [http://localhost:4000](http://localhost:4000) (if you changed
`webui.host` or `webui.port` in `etc/clp-config.yaml`, use the new values).

:::{note}
The UI can only run one query at a time, and queries must not end with a `;`.
:::

### Querying from the Presto CLI

To access the Presto CLI, navigate to the `tools/deployment/presto-clp` directory and run:

```bash
docker compose exec presto-coordinator \
  presto-cli \
    --catalog clp \
    --schema default
```

## Limitations

The Presto CLP integration has the following limitations at present:

* Nested fields containing special characters cannot be queried (see [y-scope/presto#8]). Allowed
  characters are alphanumeric characters and underscores. To get around this limitation, you'll
  need to preprocess your logs to remove any special characters.

These limitations will be addressed in a future release of the Presto integration.

[clp-connector-docs]: https://docs.yscope.com/presto/connector/clp.html#split-filter-config-file
[clp-presto-connector]: https://github.com/y-scope/clp-plugin-presto-connector
[clp-releases]: https://github.com/y-scope/clp/releases
[docker-compose]: https://docs.docker.com/compose/install/
[Docker]: https://docs.docker.com/engine/install/
[irsa]: https://docs.aws.amazon.com/eks/latest/userguide/iam-roles-for-service-accounts.html
[k8s-deployment]: guides-k8s-deployment.md
[k8s-scheduling]: guides-k8s-deployment.md#component-scheduling
[postgresql]: https://zenodo.org/records/10516401
[Presto]: https://prestodb.io/
[y-scope/presto#8]: https://github.com/y-scope/presto/issues/8
[yscope-presto]: https://github.com/y-scope/presto
