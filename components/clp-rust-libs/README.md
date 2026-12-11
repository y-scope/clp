# CLP Rust Libraries

This directory contains the Rust library crates shared by CLP's Rust components.

A crate belongs here if other crates depend on it and it has no deployable artifact of its own.
Services and other deployables stay directly under `components/`.

Each crate is in its own subdirectory, and new crates must be added to the workspace `members` in
the root `Cargo.toml`.

## Crates

* [clp-db]: A client of the CLP database and the operations to access it.
* [clp-db-macros]: The derive macros of the `clp-db` crate.
* [clp-rust-utils]: Common utilities used by other Rust components in the CLP package.
* [query-result-listener]: Receives the results that `clp-s` query tasks stream over TCP.

[clp-db]: clp-db/README.md
[clp-db-macros]: clp-db-macros/README.md
[clp-rust-utils]: clp-rust-utils/README.md
[query-result-listener]: query-result-listener/README.md
