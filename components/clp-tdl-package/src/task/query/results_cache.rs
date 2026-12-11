//! Parsing and validation of query results-cache connection options.

use mongodb::options::Acknowledgment;
use mongodb::options::ClientOptions;

/// Parsed client options and the required results-cache database name.
pub(super) struct ResultsCacheConnectionOptions {
    client_options: ClientOptions,
    database_name: String,
}

impl ResultsCacheConnectionOptions {
    /// # Returns
    ///
    /// A tuple containing:
    ///
    /// * The parsed client options.
    /// * The database name.
    pub(super) fn into_parts(self) -> (ClientOptions, String) {
        (self.client_options, self.database_name)
    }
}

/// Parses a results-cache URI and requires a database and acknowledged writes.
///
/// # Returns
///
/// Validated client options and the database name on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the URI has no database or requests unacknowledged writes.
///
/// ## Forwarded from calls
///
/// * [`ClientOptions::parse`]'s errors.
pub(super) async fn parse_results_cache_uri(
    uri: &str,
) -> anyhow::Result<ResultsCacheConnectionOptions> {
    let client_options = ClientOptions::parse(uri).await?;
    let Some(database_name) = client_options.default_database.clone() else {
        anyhow::bail!("results-cache URI must name a database");
    };
    anyhow::ensure!(
        !client_options
            .write_concern
            .as_ref()
            .is_some_and(|concern| concern.w == Some(Acknowledgment::Nodes(0))),
        "results-cache output requires acknowledged writes"
    );
    Ok(ResultsCacheConnectionOptions {
        client_options,
        database_name,
    })
}

#[cfg(test)]
mod tests {
    use super::parse_results_cache_uri;

    #[tokio::test]
    async fn parse_results_cache_uri_preserves_the_default_database() -> anyhow::Result<()> {
        let (options, database_name) = parse_results_cache_uri("mongodb://localhost/clp%2Dquery")
            .await?
            .into_parts();

        assert_eq!(database_name, "clp-query");
        assert_eq!(
            options.default_database.as_deref(),
            Some(database_name.as_str())
        );
        Ok(())
    }

    #[tokio::test]
    async fn parse_results_cache_uri_rejects_a_missing_database() {
        let result = parse_results_cache_uri("mongodb://localhost").await;
        let message = result.err().map(|error| error.to_string());
        assert_eq!(
            message.as_deref(),
            Some("results-cache URI must name a database")
        );
    }

    #[tokio::test]
    async fn parse_results_cache_uri_rejects_unacknowledged_writes() {
        let result = parse_results_cache_uri("mongodb://localhost/clp-query?w=0").await;
        let message = result.err().map(|error| error.to_string());
        assert_eq!(
            message.as_deref(),
            Some("results-cache output requires acknowledged writes")
        );
    }
}
