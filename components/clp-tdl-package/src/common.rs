//! Process-global state shared by this package's tasks: the Tokio runtime, the Spider task executor
//! config, the CLP DB client, and this cdylib's `tracing` subscriber.

use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::Context;
use clp_db::ClpDbClient;
use clp_rust_utils::clp_config::package::config::SpiderTaskExecutorConfig;
use clp_rust_utils::clp_config::package::credentials;
use secrecy::SecretString;
use tokio::sync::OnceCell;

/// Initializes the process-wide Tokio runtime the compression tasks use to drive async S3 I/O.
///
/// Idempotent: a no-op once the runtime is initialized.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`tokio::runtime::Builder::build`]'s errors.
pub fn init_runtime() -> anyhow::Result<()> {
    if TOKIO_RUNTIME.get().is_some() {
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build the clp-tdl-package Tokio runtime")?;
    let _ = TOKIO_RUNTIME.set(rt);
    Ok(())
}

/// Initializes the process-wide Spider task executor config from `CLP_CONFIG_PATH`.
///
/// Idempotent: a no-op once the config is initialized.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`load_spider_task_executor_config_from_env`]'s errors.
pub fn init_config() -> anyhow::Result<()> {
    if SPIDER_TASK_EXECUTOR_CONFIG.get().is_some() {
        return Ok(());
    }
    let cfg = load_spider_task_executor_config_from_env()?;
    let _ = SPIDER_TASK_EXECUTOR_CONFIG.set(cfg);
    Ok(())
}

/// Initializes the process-wide CLP home directory from `CLP_HOME`.
///
/// Idempotent: a no-op once the directory is initialized.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`std::env::var`]'s errors.
pub fn init_clp_home() -> anyhow::Result<()> {
    if CLP_HOME.get().is_some() {
        return Ok(());
    }
    let clp_home = std::env::var(CLP_HOME_ENV_VAR)
        .with_context(|| format!("failed to read the `{CLP_HOME_ENV_VAR}` environment variable"))?;
    let _ = CLP_HOME.set(PathBuf::from(clp_home));
    Ok(())
}

/// Installs `tracing` subscriber into the cdylib's own global dispatcher writing to `stderr`.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`tracing_subscriber::fmt::SubscriberBuilder::try_init`]'s errors.
pub fn init_stderr_tracing_subscriber() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .event_format(
            tracing_subscriber::fmt::format()
                .with_level(true)
                .with_target(false)
                .with_file(true)
                .with_line_number(true)
                .json(),
        )
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init()
}

/// # Returns
///
/// A reference to the cached executor [`SpiderTaskExecutorConfig`].
///
/// # Panics
///
/// Panics if the config has not been initialized by the TDL package init hook.
#[must_use]
pub fn spider_task_executor_config() -> &'static SpiderTaskExecutorConfig {
    SPIDER_TASK_EXECUTOR_CONFIG.get().expect(
        "Spider task executor config not initialized; the TDL package init hook must run before \
         any task",
    )
}

/// # Returns
///
/// A reference to the cached CLP home directory.
///
/// # Panics
///
/// Panics if the directory has not been initialized by the TDL package init hook.
#[must_use]
pub fn clp_home() -> &'static Path {
    CLP_HOME
        .get()
        .expect("CLP home not initialized; the TDL package init hook must run before any task")
}

/// # Returns
///
/// A handle to the process-wide multithreaded Tokio runtime.
///
/// # Panics
///
/// Panics if the runtime has not been initialized by the TDL package init hook.
#[must_use]
pub fn runtime() -> tokio::runtime::Handle {
    TOKIO_RUNTIME
        .get()
        .expect("Tokio runtime not initialized; the TDL package init hook must run before any task")
        .handle()
        .clone()
}

/// # Returns
///
/// The process-wide [`ClpDbClient`], connecting it on first use, on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`db_credentials_from_env`]'s errors.
/// * [`ClpDbClient::connect`]'s errors.
/// * [`OnceCell::get_or_try_init`]'s errors, which are the errors above on first use.
pub async fn clp_db_client() -> anyhow::Result<&'static ClpDbClient> {
    // A Spider task executor runs one task at a time.
    const MAX_NUM_DB_CONNECTIONS: NonZeroU32 = NonZeroU32::new(1).expect("1 is nonzero");

    CLP_DB_CLIENT
        .get_or_try_init(|| async {
            let credentials = db_credentials_from_env()?;
            ClpDbClient::connect(
                &spider_task_executor_config().database,
                &credentials,
                MAX_NUM_DB_CONNECTIONS,
            )
            .await
            .context("failed to connect to the CLP database")
        })
        .await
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
pub fn db_credentials_from_env() -> anyhow::Result<credentials::Database> {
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

/// The env var holding the path to the Spider task executor config YAML.
const CLP_CONFIG_PATH_ENV_VAR: &str = "CLP_CONFIG_PATH";

/// The env var holding the path to the CLP installation's home directory.
const CLP_HOME_ENV_VAR: &str = "CLP_HOME";

/// Process-wide CLP home directory, initialized by [`init_clp_home`].
static CLP_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Process-wide multi-threaded Tokio runtime, initialized by [`init_runtime`].
static TOKIO_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// Process-wide cache of the Spider task executor config, initialized by [`init_config`].
static SPIDER_TASK_EXECUTOR_CONFIG: OnceLock<SpiderTaskExecutorConfig> = OnceLock::new();

/// Process-wide CLP DB client, connected by [`clp_db_client`] on first use.
static CLP_DB_CLIENT: OnceCell<ClpDbClient> = OnceCell::const_new();

/// Loads the [`SpiderTaskExecutorConfig`] from the YAML file at the path named by
/// [`CLP_CONFIG_PATH_ENV_VAR`].
///
/// # Returns
///
/// The deserialized [`SpiderTaskExecutorConfig`].
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`std::env::var`]'s errors, if failed to read the env var.
/// * [`clp_rust_utils::serde::yaml::from_path`]'s errors, if failed to load the executor config.
fn load_spider_task_executor_config_from_env() -> anyhow::Result<SpiderTaskExecutorConfig> {
    let path = std::env::var(CLP_CONFIG_PATH_ENV_VAR).with_context(|| {
        format!("failed to read the `{CLP_CONFIG_PATH_ENV_VAR}` environment variable")
    })?;
    clp_rust_utils::serde::yaml::from_path(&path)
        .with_context(|| format!("failed to load the Spider task executor config from `{path}`"))
}
