//! Retrieval of buffered query results.

use std::num::NonZeroU32;
use std::pin::Pin;

use async_stream::stream;
use clp_rust_utils::aws::AWS_DEFAULT_REGION;
use clp_rust_utils::clp_config::package::config::StreamOutputStorage;
use clp_rust_utils::job_config::QueryOutput;
use clp_rust_utils::job_config::ResultsCacheOutput;
use clp_rust_utils::search_results::search_document_filter;
use futures::Stream;
use futures::StreamExt;
use mongodb::Collection;
use mongodb::bson::Document;
use pin_project_lite::pin_project;
use serde::Deserialize;

use crate::client::Client;
use crate::error::ClientError;

impl Client {
    /// Fetches the buffered results of a query job. When `early_hits` is enabled for a limited
    /// results-cache query with aggregation, its published hits are available before job success.
    ///
    /// # Returns
    ///
    /// A stream of the job's results on success. The stream variant indicates where the results are
    /// stored:
    ///
    /// * [`SearchResultStream::File`] if the job's results are stored in files.
    /// * [`SearchResultStream::Mongo`] if the job's results are stored in `MongoDB`.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`ClientError::QueryResultsNotStored`] if the job is configured to stream its results to a
    ///   network listener, which means they're not stored.
    ///
    /// ## Forwarded from calls
    ///
    /// * [`Client::wait_for_query_success`]'s errors.
    /// * [`Client::wait_for_published_hits`]'s errors.
    /// * [`Client::get_job_config`]'s errors.
    /// * [`Client::fetch_results_from_mongo`]'s errors.
    /// * [`Client::fetch_results_from_s3`]'s errors.
    pub async fn fetch_results(
        &self,
        query_job_id: u64,
        raw_docs: bool,
        sorted: bool,
        early_hits: bool,
    ) -> Result<
        SearchResultStream<
            impl Stream<Item = Result<String, ClientError>> + use<>,
            impl Stream<Item = Result<String, ClientError>> + use<>,
            impl Stream<Item = Result<String, ClientError>> + use<>,
        >,
        ClientError,
    > {
        use mongodb::options::CollectionOptions;
        use mongodb::options::ReadConcern;
        use mongodb::options::ReadPreference;
        use mongodb::options::SelectionCriteria;

        let output = self.get_job_config(query_job_id).await?.output;
        match output {
            QueryOutput::ResultsCache(ResultsCacheOutput {
                max_num_results,
                aggregation,
            }) => {
                let early_hits = early_hits && max_num_results.is_some() && aggregation.is_some();
                let options = if early_hits {
                    CollectionOptions::builder()
                        .selection_criteria(SelectionCriteria::ReadPreference(
                            ReadPreference::Primary,
                        ))
                        .read_concern(ReadConcern::local())
                        .build()
                } else {
                    CollectionOptions::default()
                };
                let collection = self
                    .mongodb_client
                    .database(&self.config.results_cache.db_name)
                    .collection_with_options(&query_job_id.to_string(), options);
                if early_hits {
                    self.wait_for_published_hits(query_job_id, &collection)
                        .await?;
                } else {
                    self.wait_for_query_success(query_job_id).await?;
                }
                Self::fetch_results_from_mongo(&collection, max_num_results, raw_docs, sorted)
                    .await
                    .map(|inner| SearchResultStream::Mongo { inner })
            }
            QueryOutput::File {} => {
                self.wait_for_query_success(query_job_id).await?;
                Ok(match &self.config.stream_output.storage {
                    StreamOutputStorage::Fs { .. } => SearchResultStream::File {
                        inner: self.fetch_results_from_file(query_job_id),
                    },
                    StreamOutputStorage::S3 { .. } => SearchResultStream::S3 {
                        inner: self.fetch_results_from_s3(query_job_id).await?,
                    },
                })
            }
            QueryOutput::Network(_) => Err(ClientError::QueryResultsNotStored(query_job_id)),
        }
    }

    /// Asynchronously fetches results of a completed query job from files.
    ///
    /// # Returns
    ///
    /// A stream of the job's results. Each item in the stream is a [`Result`] that:
    ///
    /// ## Returns
    ///
    /// The log message in string representation on success.
    ///
    /// ## Errors
    ///
    /// ### Forwarded from calls
    ///
    /// * [`std::fs::File::open`]'s errors.
    /// * [`tokio::fs::read_dir`]'s errors.
    /// * [`tokio::fs::ReadDir::next_entry`]'s errors.
    ///
    /// # Panics
    ///
    /// Panics if the stream output storage is not file system.
    fn fetch_results_from_file(
        &self,
        query_job_id: u64,
    ) -> impl Stream<Item = Result<String, ClientError>> + use<> {
        let StreamOutputStorage::Fs { directory } = &self.config.stream_output.storage else {
            unreachable!();
        };
        let query_job_output_dir = std::path::Path::new("/")
            .join(directory)
            .join(query_job_id.to_string());
        stream! {
            let mut entries = tokio::fs::read_dir(query_job_output_dir).await?;
            while let Some(entry) = entries.next_entry().await? {
                let search_result_path = entry.path();
                let reader = std::fs::File::open(search_result_path)?;
                let mut deserializer = rmp_serde::Deserializer::new(reader);
                while let Ok(event) = Deserialize::deserialize(&mut deserializer) {
                    let event: (i64, String, String, String, i64) = event;
                    yield Ok(event.1);
                }
            }
        }
    }

    /// Asynchronously fetches results of a completed query job from S3.
    ///
    /// # Returns
    ///
    /// A stream of the job's results on success. Each item in the stream is a [`Result`] that:
    ///
    /// ## Returns
    ///
    /// The log message in string representation on success.
    ///
    /// ## Errors
    ///
    /// ### Forwarded from calls
    ///
    /// * [`aws_sdk_s3::operation::get_object::builders::GetObjectFluentBuilder::send`]'s errors.
    /// * [`aws_smithy_types::byte_stream::ByteStream::collect`]'s errors.
    ///
    /// ### Forwarded from values
    ///
    /// * The pagination stream's errors returned from S3 list-object-v2 operation's paginator
    ///   (i.e., from [`aws_smithy_async::future::pagination_stream::PaginationStream::next`]).
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`ClientError::Aws`] if a region code is not provided when using the default AWS S3
    ///   endpoint.
    ///
    /// # Panics
    ///
    /// Panics if the stream output storage is not S3.
    async fn fetch_results_from_s3(
        &self,
        query_job_id: u64,
    ) -> Result<impl Stream<Item = Result<String, ClientError>> + use<>, ClientError> {
        tracing::info!("Streaming results from S3");
        let StreamOutputStorage::S3 { s3_config, .. } = &self.config.stream_output.storage else {
            unreachable!();
        };

        let s3_config = s3_config.clone();
        if s3_config.region_code.is_none() && s3_config.endpoint_url.is_none() {
            return Err(ClientError::Aws {
                description: "a region code must be given when using the default AWS S3 endpoint"
                    .to_owned(),
            });
        }

        let region_str = s3_config
            .region_code
            .as_ref()
            .map_or(AWS_DEFAULT_REGION, non_empty_string::NonEmptyString::as_str);
        let s3_client = clp_rust_utils::s3::create_new_client(
            region_str,
            s3_config.endpoint_url.as_ref(),
            &s3_config.aws_authentication,
        )
        .await;

        let key_prefix = format!("{}{}/", s3_config.key_prefix, query_job_id);
        tracing::info!("Streaming results from S3 prefix: {}", key_prefix);
        let mut object_pages = s3_client
            .list_objects_v2()
            .bucket(s3_config.bucket.as_str())
            .prefix(key_prefix)
            .into_paginator()
            .send();

        Ok(stream! {
            while let Some(object_page) = object_pages.next().await {
                tracing::debug!("Received S3 object page: {:?}", object_page);
                // yscope-linter: allow(errors-doc-opaque): the page's S3 error is documented in the
                // items' `## Errors`
                for object in object_page?.contents() {
                    let Some(key) = object.key() else {
                        tracing::info!("S3 object {:?} doesn't have a key", object);
                        continue;
                    };
                    if key.ends_with('/') {
                        tracing::info!("Skipping S3 object with key {} as it is a directory", key);
                        continue;
                    }
                    tracing::info!("Streaming results from S3 object with key: {}", key);
                    let obj = s3_client
                        .get_object()
                        .bucket(s3_config.bucket.as_str())
                        .key(key)
                        .send()
                        .await?;
                    let bytes = obj.body.collect().await?.into_bytes();
                    let mut deserializer = rmp_serde::Deserializer::from_read_ref(bytes.as_ref());
                    while let Ok(event) = Deserialize::deserialize(&mut deserializer) {
                        let event: (i64, String, String, String, i64) = event;
                        yield Ok(event.1);
                    }
                }
            }
        })
    }

    /// Fetches published search results from `MongoDB`.
    ///
    /// When `max_num_results` is set, the query is limited to at most that many documents.
    ///
    /// When `raw_docs` is `true`, each search document is serialized to JSON whole; otherwise the
    /// document's "message" field is extracted. Only search event documents are returned.
    ///
    /// When `sorted` is `true`, documents are returned sorted by `timestamp` descending (then `_id`
    /// ascending); otherwise, no sort is applied.
    ///
    /// # Returns
    ///
    /// A stream of the job's results on success. Each item in the stream is a [`Result`] that:
    ///
    /// ## Returns
    ///
    /// A parsed JSON value representing a search result on success.
    ///
    /// ## Errors
    ///
    /// ### Returned directly
    ///
    /// * [`ClientError::MalformedData`] if `raw_docs` is `false` and:
    ///   * a retrieved document does not contain a "message" field; or
    ///   * the "message" field is not a BSON string.
    ///
    /// ### Forwarded from calls
    ///
    /// * [`serde_json::to_string`]'s errors, if `raw_docs` is `true`.
    ///
    /// ### Forwarded from values
    ///
    /// * The [`mongodb::error::Error`] produced by the `MongoDB` cursor item access.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`mongodb::Collection::find`]'s errors.
    async fn fetch_results_from_mongo(
        collection: &Collection<Document>,
        max_num_results: Option<NonZeroU32>,
        raw_docs: bool,
        sorted: bool,
    ) -> Result<impl Stream<Item = Result<String, ClientError>> + use<>, ClientError> {
        let mut find_options = mongodb::options::FindOptions::default();
        if let Some(limit) = max_num_results {
            find_options.limit = Some(i64::from(limit.get()));
        }
        if sorted {
            find_options.sort = Some(mongodb::bson::doc! {
                "timestamp": -1,
                "_id": 1,
            });
        }
        let cursor = collection
            .find(search_document_filter())
            .with_options(find_options)
            .await?;

        let mapped = cursor.map(move |res| {
            // yscope-linter: allow(errors-doc-opaque): the cursor item's `MongoDB` error is
            // documented in the items' `## Errors`
            let doc = res?;
            if raw_docs {
                return Ok(serde_json::to_string(&doc)?);
            }
            let Some(msg) = doc.get("message") else {
                return Err(ClientError::MalformedData);
            };
            let mongodb::bson::Bson::String(message) = msg else {
                return Err(ClientError::MalformedData);
            };
            Ok(message.clone())
        });
        Ok(mapped)
    }
}

pin_project! {
    /// Enum for search result streams from different storage backends.
    ///
    /// # Type Parameters
    ///
    /// * `FileStream`: Streaming from file system storage.
    /// * `MongoStream`: Streaming from MongoDB storage.
    /// * `S3Stream`: Streaming from S3 storage.
    #[project = SearchResultStreamProj]
    pub enum SearchResultStream<FileStream, MongoStream, S3Stream>
    where
        FileStream: Stream<Item = Result<String, ClientError>>,
        MongoStream: Stream<Item = Result<String, ClientError>>,
        S3Stream: Stream<Item = Result<String, ClientError>>
    {
        File{#[pin] inner: FileStream},
        Mongo{#[pin] inner: MongoStream},
        S3{#[pin] inner: S3Stream},
    }
}

impl<FileStream, MongoStream, S3Stream> Stream
    for SearchResultStream<FileStream, MongoStream, S3Stream>
where
    FileStream: Stream<Item = Result<String, ClientError>>,
    MongoStream: Stream<Item = Result<String, ClientError>>,
    S3Stream: Stream<Item = Result<String, ClientError>>,
{
    type Item = Result<String, ClientError>;

    fn poll_next(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let poll = match self.project() {
            SearchResultStreamProj::File { inner } => inner.poll_next(cx),
            SearchResultStreamProj::Mongo { inner } => inner.poll_next(cx),
            SearchResultStreamProj::S3 { inner } => inner.poll_next(cx),
        };
        if let std::task::Poll::Ready(Some(Err(err))) = &poll {
            tracing::error!("An error occurred when streaming results: {}", err);
        }
        poll
    }
}
