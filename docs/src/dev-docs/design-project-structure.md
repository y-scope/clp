# Project structure

CLP is currently split across a few different components in the [components] directory:

* [api-server] contains code for the API server of the CLP package.
* [clp-mcp-server] contains code for CLP MCP server.
* [clp-package-cli] contains the CLP package's Rust command-line tools (e.g., `archive-manager`,
  `dataset-manager`, and `db-table-creator`).
* [clp-package-utils] contains Python utilities for operating the CLP package.
* [clp-py-utils] contains Python utilities common to several of the other Python components.
* [clp-rust-libs] contains Rust library crates that other crates depend on and that have no
  deployable artifact of their own.
  * [clp-db] contains the client of CLP's metadata database and the operations to access it.
  * [clp-db-macros] contains the derive macros of [clp-db].
  * [clp-rust-utils] contains Rust utilities common to several of the other Rust components.
  * [query-result-listener] contains the listener that receives the results `clp-s` query tasks
    stream over TCP.
* [clp-tdl-package] contains implementations of CLP tasks running on Spider.
* [compression-coordinator] contains code to coordinate CLP compression jobs running on Spider.
* [core] contains code to compress uncompressed logs, decompress compressed logs, and search
  compressed logs.
* [job-orchestration] contains code to schedule compression and search jobs on the cluster.
* [log-ingestor] contains code to serve requests for CLP ingestion job orchestration.
* [package-template] contains the base directory structure and files of the CLP package.
* [webui] contains the web interface for the CLP package.

[api-server]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/api-server
[components]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components
[clp-mcp-server]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-mcp-server
[clp-package-cli]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-package-cli
[clp-package-utils]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-package-utils
[clp-py-utils]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-py-utils
[clp-rust-libs]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-rust-libs
[clp-db]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-rust-libs/clp-db
[clp-db-macros]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-rust-libs/clp-db-macros
[clp-rust-utils]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-rust-libs/clp-rust-utils
[query-result-listener]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-rust-libs/query-result-listener
[clp-tdl-package]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/clp-tdl-package
[compression-coordinator]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/compression-coordinator
[core]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/core
[job-orchestration]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/job-orchestration
[log-ingestor]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/log-ingestor
[package-template]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/package-template
[webui]: https://github.com/y-scope/clp/tree/DOCS_VAR_CLP_GIT_REF/components/webui
