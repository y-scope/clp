//! Shared helpers for CLP tasks.

use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use aws_config::BehaviorVersion;
use aws_sdk_s3::config::ProvideCredentials;
use clp_rust_utils::aws::AWS_DEFAULT_REGION;
use clp_rust_utils::clp_config::AwsAuthentication;
use clp_rust_utils::clp_config::S3Config;
use clp_rust_utils::clp_config::package::credentials;
use clp_rust_utils::s3::create_new_client;
use non_empty_string::NonEmptyString;
use secrecy::SecretString;
use spider_tdl::TdlError;

/// Attempts to remove registered temporary paths on drop, logging cleanup failures.
pub(super) struct TmpFileDeleter {
    paths: Vec<PathBuf>,
}

impl TmpFileDeleter {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// An empty [`TmpFileDeleter`].
    pub(super) const fn new() -> Self {
        Self { paths: Vec::new() }
    }

    /// Registers `path` for deletion when this deleter is dropped.
    pub(super) fn add(&mut self, path: PathBuf) {
        self.paths.push(path);
    }
}

impl Drop for TmpFileDeleter {
    fn drop(&mut self) {
        for path in &self.paths {
            let result = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            if let Err(e) = result {
                tracing::warn!(
                    error = % e,
                    path = % path.display(),
                    "Failed to delete tmp path."
                );
            }
        }
    }
}

/// Resolves the path of a CLP binary under `clp_home`, joining `bin/{binary}`.
///
/// # Returns
///
/// The path to the named binary under the CLP installation.
pub(super) fn clp_binary_path(clp_home: &Path, binary: &str) -> PathBuf {
    clp_home.join("bin").join(binary)
}

/// Resolves the AWS credential env vars clp-s needs to access the S3 objects.
///
/// # Returns
///
/// The env-var name-value pairs with the following environment variables set:
///
/// * `AWS_ACCESS_KEY_ID`
/// * `AWS_SECRET_ACCESS_KEY`
/// * `AWS_SESSION_TOKEN` (if any)
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`aws_config::SdkConfig::credentials_provider`]'s errors, which stand for its `None` case:
///   `auth` relies on the default AWS SDK credential provider chain, but the chain has no provider.
/// * [`ProvideCredentials::provide_credentials`]'s errors.
pub(super) fn s3_credential_env(
    runtime: &tokio::runtime::Handle,
    region: &str,
    auth: &AwsAuthentication,
) -> anyhow::Result<Vec<(&'static str, String)>> {
    /// The env var holding the AWS access key ID.
    const AWS_ACCESS_KEY_ID_ENV_VAR: &str = "AWS_ACCESS_KEY_ID";

    /// The env var holding the AWS secret access key.
    const AWS_SECRET_ACCESS_KEY_ENV_VAR: &str = "AWS_SECRET_ACCESS_KEY";

    /// The env var holding the AWS session token.
    const AWS_SESSION_TOKEN_ENV_VAR: &str = "AWS_SESSION_TOKEN";

    let provider = match auth.credentials_provider() {
        Some(provider) => provider,
        None => runtime
            .block_on(
                aws_config::defaults(BehaviorVersion::latest())
                    .region(aws_sdk_s3::config::Region::new(region.to_string()))
                    .load(),
            )
            .credentials_provider()
            .context("default AWS SDK credential provider is unavailable")?,
    };
    let credentials = runtime
        .block_on(provider.provide_credentials())
        .context("failed to resolve AWS credentials")?;

    let mut env = vec![
        (
            AWS_ACCESS_KEY_ID_ENV_VAR,
            credentials.access_key_id().to_owned(),
        ),
        (
            AWS_SECRET_ACCESS_KEY_ENV_VAR,
            credentials.secret_access_key().to_owned(),
        ),
    ];
    if let Some(session_token) = credentials.session_token() {
        env.push((AWS_SESSION_TOKEN_ENV_VAR, session_token.to_owned()));
    }
    Ok(env)
}

/// Builds an S3 client for the bucket in `s3_config`, resolving the region to
/// [`AWS_DEFAULT_REGION`] when the config omits it.
///
/// # Returns
///
/// The S3 client for the configured bucket.
pub(super) fn build_s3_client(
    runtime: &tokio::runtime::Handle,
    s3_config: &S3Config,
) -> aws_sdk_s3::Client {
    let region = s3_config
        .region_code
        .as_ref()
        .map_or(AWS_DEFAULT_REGION, NonEmptyString::as_str);
    runtime.block_on(create_new_client(
        region,
        s3_config.endpoint_url.as_ref(),
        &s3_config.aws_authentication,
    ))
}

/// Uploads a local file to S3 through `PutObject`.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`aws_sdk_s3::primitives::ByteStream::from_path`]'s errors.
/// * [`aws_sdk_s3::operation::put_object::builders::PutObjectFluentBuilder::send`]'s errors.
pub(super) async fn upload_file_to_s3(
    client: &aws_sdk_s3::Client,
    bucket: &str,
    key: &str,
    src: &Path,
) -> anyhow::Result<()> {
    let body = aws_sdk_s3::primitives::ByteStream::from_path(src)
        .await
        .with_context(|| format!("failed to read {} for upload", src.display()))?;
    client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(body)
        .send()
        .await
        .with_context(|| format!("failed to upload to s3://{bucket}/{key}"))?;
    Ok(())
}

/// Reads the CLP DB credentials from `CLP_DB_USER` and `CLP_DB_PASS` environment variables.
///
/// # Returns
///
/// The CLP DB credentials on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`std::env::var`]'s errors, if either variable is unset or not valid Unicode.
pub(super) fn db_credentials_from_env() -> anyhow::Result<credentials::Database> {
    const CLP_DB_USER_ENV_VAR: &str = "CLP_DB_USER";
    const CLP_DB_PASS_ENV_VAR: &str = "CLP_DB_PASS";
    let user = std::env::var(CLP_DB_USER_ENV_VAR).with_context(|| {
        format!("failed to read the `{CLP_DB_USER_ENV_VAR}` environment variable")
    })?;
    let password = std::env::var(CLP_DB_PASS_ENV_VAR).with_context(|| {
        format!("failed to read the `{CLP_DB_PASS_ENV_VAR}` environment variable")
    })?;
    Ok(credentials::Database {
        user,
        password: SecretString::from(password),
    })
}

/// # Returns
///
/// The original [`TdlError`], if present, or an execution error with the full error chain.
pub(super) fn into_tdl_error(error: anyhow::Error) -> TdlError {
    match error.downcast::<TdlError>() {
        Ok(error) => error,
        Err(error) => TdlError::ExecutionError(format!("{error:#}")),
    }
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::clp_config::AwsAuthentication;
    use clp_rust_utils::clp_config::AwsCredentials;

    use super::s3_credential_env;

    #[test]
    fn s3_credential_env_credentials() {
        let runtime = tokio::runtime::Runtime::new().expect("failed to create Tokio runtime");
        let auth = AwsAuthentication::Credentials {
            credentials: AwsCredentials {
                access_key_id: "the-access-key".to_string(),
                secret_access_key: "the-secret-key".to_string(),
                session_token: Some("the-session-token".to_string()),
            },
        };

        assert_eq!(
            s3_credential_env(runtime.handle(), "us-east-1", &auth)
                .expect("failed to resolve credentials"),
            vec![
                ("AWS_ACCESS_KEY_ID", "the-access-key".to_string()),
                ("AWS_SECRET_ACCESS_KEY", "the-secret-key".to_string()),
                ("AWS_SESSION_TOKEN", "the-session-token".to_string()),
            ]
        );
    }
}
