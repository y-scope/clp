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
    #[serde(rename = "username")]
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
    /// * [`std::env::var`]'s errors, which become:
    ///   * Its [`VarError::NotPresent`](std::env::VarError::NotPresent) case as
    ///     [`ReadEnvVarError::NotPresent`]: either variable isn't set.
    ///   * Its [`VarError::NotUnicode`](std::env::VarError::NotUnicode) case as
    ///     [`ReadEnvVarError::NotUnicode`]: either variable isn't valid Unicode.
    pub fn from_env() -> Result<Self, ReadEnvVarError> {
        use std::env::VarError;

        let read_env_var = |name: &'static str| -> Result<String, ReadEnvVarError> {
            std::env::var(name).map_err(|error| match error {
                VarError::NotPresent => ReadEnvVarError::NotPresent(name),
                VarError::NotUnicode(_) => ReadEnvVarError::NotUnicode(name),
            })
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
pub enum ReadEnvVarError {
    #[error("the `{0}` environment variable is not set")]
    NotPresent(&'static str),

    #[error("the `{0}` environment variable is not valid Unicode")]
    NotUnicode(&'static str),
}
