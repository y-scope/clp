# CLP TDL Package

This component contains implementations of CLP tasks that run on Spider. These tasks are built into
a shared library that conforms to the Spider Task Definition Language (TDL) package specification.

## Tasks

This component bundles all supported CLP tasks into a single TDL package. The available tasks are
documented below.

### Compression

* `compression::clp_s_s3_compress`: Compress S3 inputs using `clp-s`.
* `compression::clp_s_fs_compress`: Compress filesystem inputs using `clp-s`.
* `compression::commit`: Commit compression task outcomes to the CLP metadata database.

### Query

* `query::clp_s_search`: Search a single archive using the `clp-s` engine.
* `query::count_timeline`: Count a single archive's matching events per time bucket into the
  query's timeline collection in the results cache. The count isn't limited by the query's result
  limit.
* `query::commit_timeline`: Merge per-archive timeline buckets in the results cache and publish
  the completed histogram after all archive tasks succeed.
* `query::clp_s_extract_json`: Extract a single archive's log events as ordered JSON chunks and
  publish them to the stream output.

#### Top-N search

A search with a result limit N can stop opening archives once it holds N hits that are all newer
than anything the remaining archives can contain. These tasks search the selected archives in
batches, newest first, and stop when no remaining archive can change the result.

* `query::launch_top_n_query_subtrees`: Start a top-N search: submit the first hit batch and, if
  the query requests a timeline, a child job that runs `query::count_timeline` on every selected
  archive.
* `query::finish_hit_batch`: Run after every search in a hit batch succeeds. Read the current
  top-N cutoff from the results cache, drop the archives that can no longer contribute, and submit
  the next hit batch if any archives remain. Return the CLP query job ID.
* `query::publish_hits`: Mark the search's hit table as complete in the results cache, so it can be
  read before the timeline finishes. It runs as the commit task of the first hit batch, after every
  batch of the hit search succeeds.
