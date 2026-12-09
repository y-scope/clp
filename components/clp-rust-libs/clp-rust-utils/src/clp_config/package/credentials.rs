//! The CLP package's credentials.

use secrecy::SecretString;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
pub struct Credentials {
    pub database: Database,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Database {
    pub password: SecretString,
    pub user: String,
}

impl Database {
    /// Factory function.
    ///
    /// Reads the database credentials from `CLP_DB_USER` and `CLP_DB_PASS`.
    ///
    /// # Returns
    ///
    /// The database credentials on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`std::env::var`]'s errors, as [`ReadEnvVarError`], if either variable is unset or not
    ///   valid Unicode.
    pub fn from_env() -> Result<Self, ReadEnvVarError> {
        let read_env_var = |name: &'static str| -> Result<String, ReadEnvVarError> {
            std::env::var(name).map_err(|source| ReadEnvVarError { name, source })
        };
        let user = read_env_var("CLP_DB_USER")?;
        let password = read_env_var("CLP_DB_PASS")?;
        Ok(Self {
            password: SecretString::from(password),
            user,
        })
    }
}

/// An error returned when an environment variable can't be read.
#[derive(Debug, thiserror::Error)]
#[error("failed to read the `{name}` environment variable: {source}")]
pub struct ReadEnvVarError {
    name: &'static str,
    source: std::env::VarError,
}
