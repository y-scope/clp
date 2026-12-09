//! Utilities that the CLP package's command-line tools share.

use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use clp_db::ClpDbClient;
use clp_rust_utils::clp_config::package::DEFAULT_CONFIG_FILE_PATH;
use clp_rust_utils::clp_config::package::config::Config;
use clp_rust_utils::clp_config::package::config::Database as DatabaseConfig;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;

/// The exit code of a command that a signal interrupted.
pub const INTERRUPTED_EXIT_CODE: u8 = 130;

/// SIGINT and SIGTERM, which interrupt a command.
///
/// As a container's PID 1, the process has no default action for these signals, so it listens for
/// them itself.
pub struct TerminationSignals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

impl TerminationSignals {
    /// Starts listening for SIGINT and SIGTERM.
    ///
    /// # Returns
    ///
    /// The signals on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`tokio::signal::unix::signal`]'s errors.
    pub fn listen() -> anyhow::Result<Self> {
        use tokio::signal::unix::SignalKind;
        use tokio::signal::unix::signal;

        Ok(Self {
            interrupt: signal(SignalKind::interrupt()).context("failed to listen for SIGINT")?,
            terminate: signal(SignalKind::terminate()).context("failed to listen for SIGTERM")?,
        })
    }

    /// Runs `future` to completion, unless SIGINT or SIGTERM interrupts it first, in which case
    /// `future` is dropped.
    ///
    /// # Type Parameters
    ///
    /// * `FutureType` - The future to run.
    ///
    /// # Returns
    ///
    /// `future`'s output, or `None` if a signal interrupts it.
    pub async fn until_signal<FutureType: Future>(
        &mut self,
        future: FutureType,
    ) -> Option<FutureType::Output> {
        tokio::select! {
            output = future => Some(output),
            _ = self.interrupt.recv() => None,
            _ = self.terminate.recv() => None,
        }
    }
}

/// Sets up logging to stderr, at the debug level for `target`'s events if `is_verbose`, and at the
/// info level otherwise.
pub fn set_up_logging(target: &str, is_verbose: bool) {
    use std::io::IsTerminal;

    let filter = if is_verbose {
        format!("info,{target}=debug")
    } else {
        "info".to_owned()
    };
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(false)
        .init();
}

/// Runs `future` to completion on a current-thread runtime.
///
/// The runtime is shut down without waiting for its blocking tasks, e.g., a write to stdout that an
/// idle pager blocks.
///
/// # Type Parameters
///
/// * `FutureType` - The future to run.
///
/// # Returns
///
/// `future`'s output on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`tokio::runtime::Builder::build`]'s errors.
pub fn run_on_runtime<FutureType: Future>(
    future: FutureType,
) -> anyhow::Result<FutureType::Output> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to create the runtime")?;
    let output = runtime.block_on(future);
    runtime.shutdown_background();
    Ok(output)
}

/// Resolves the path at which the container reads the package config.
///
/// The package config's path on the host is `host_config_path`, or by default,
/// [`DEFAULT_CONFIG_FILE_PATH`] joined onto `CLP_HOME`. A leading `~` component of it is replaced
/// with `HOME`, and a relative path is joined onto `CLP_PWD_HOST`. The resulting absolute path is
/// then resolved by [`resolve_host_path`].
///
/// # Returns
///
/// The path of the package config in the container on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the path on the host is still relative once it's joined onto
///   `CLP_PWD_HOST`.
///
/// ## Forwarded from calls
///
/// * [`std::env::var_os`]'s errors, which stand for its `None` case: an environment variable that
///   the resolution needs isn't set.
/// * [`resolve_host_path`]'s errors.
pub fn resolve_config_path(host_config_path: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    use std::env::var_os;

    let host_config_path = if let Some(host_config_path) = host_config_path {
        host_config_path
    } else {
        let clp_home = var_os("CLP_HOME").context("`CLP_HOME` isn't set")?;
        Path::new(&clp_home).join(DEFAULT_CONFIG_FILE_PATH)
    };
    let host_config_path = match host_config_path.strip_prefix("~") {
        Ok(path_in_home) => {
            let home = var_os("HOME").context("`HOME` isn't set")?;
            Path::new(&home).join(path_in_home)
        }
        Err(_) => host_config_path,
    };
    let host_config_path = if host_config_path.is_relative() {
        let pwd_host = var_os("CLP_PWD_HOST").context("`CLP_PWD_HOST` isn't set")?;
        Path::new(&pwd_host).join(host_config_path)
    } else {
        host_config_path
    };
    anyhow::ensure!(
        host_config_path.is_absolute(),
        "the host path {} is relative",
        host_config_path.display()
    );
    resolve_host_path(&host_config_path)
}

/// Loads the package config at `path`, which must configure a clp-s package.
///
/// # Returns
///
/// The package config on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the package's storage engine isn't clp-s.
///
/// ## Forwarded from calls
///
/// * [`clp_rust_utils::serde::yaml::from_path`]'s errors.
pub fn load_clp_s_config(path: &Path) -> anyhow::Result<Config> {
    use clp_rust_utils::clp_config::package::config::StorageEngine;
    use clp_rust_utils::serde::yaml;

    let config: Config = yaml::from_path(path)
        .with_context(|| format!("failed to load the package config {}", path.display()))?;
    match config.package.storage_engine {
        StorageEngine::ClpS => Ok(config),
        StorageEngine::Clp => {
            anyhow::bail!("the package's storage engine is `clp`, but only `clp-s` is supported")
        }
    }
}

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
/// * [`std::env::var`]'s errors, if either variable is unset or not valid Unicode.
pub fn read_database_credentials_from_env() -> anyhow::Result<DatabaseCredentials> {
    use secrecy::SecretString;

    let user = std::env::var("CLP_DB_USER")
        .context("failed to read the `CLP_DB_USER` environment variable")?;
    let password = std::env::var("CLP_DB_PASS")
        .context("failed to read the `CLP_DB_PASS` environment variable")?;
    Ok(DatabaseCredentials {
        password: SecretString::from(password),
        user,
    })
}

/// Creates a client of the CLP database that `config` configures, connecting with `credentials`.
///
/// # Returns
///
/// The newly created client on success.
///
/// # Errors
///
/// ## Forwarded from calls
///
/// * [`clp_rust_utils::database::mysql::create_clp_db_mysql_pool`]'s errors.
pub async fn create_clp_db_client(
    config: &DatabaseConfig,
    credentials: &DatabaseCredentials,
) -> anyhow::Result<ClpDbClient> {
    use clp_rust_utils::database::mysql::create_clp_db_mysql_pool;

    const MAX_CONNECTIONS: u32 = 1;

    let pool = create_clp_db_mysql_pool(config, credentials, MAX_CONNECTIONS)
        .await
        .context("failed to connect to the CLP database")?;
    Ok(ClpDbClient::new(pool, config))
}

/// The directory at which the container mounts the host's root directory.
const CONTAINER_HOST_ROOT: &str = "/mnt/host";

/// The most symlinks that [`resolve_host_path`] follows in a path, the same as Linux's limit.
const MAX_NUM_SYMLINKS_FOLLOWED: usize = 40;

/// Resolves `host_path`, an absolute path on the host, into the path at which the container reaches
/// it under [`CONTAINER_HOST_ROOT`].
///
/// The path is resolved one component at a time, the way the host resolves it: a `..` component
/// moves up a directory, but never above the host's root directory, and a symlink is replaced with
/// its target, which starts again from the host's root directory if it's absolute. Once a component
/// can't be resolved (e.g., it doesn't exist, or a `..` follows a file), the remaining components
/// are kept as they are, so that opening the path fails the way it would on the host.
///
/// # Returns
///
/// The path in the container on success.
///
/// # Errors
///
/// ## Returned directly
///
/// * [`anyhow::Error`] if the path has more than [`MAX_NUM_SYMLINKS_FOLLOWED`] symlinks to follow
///   (e.g., in a symlink loop).
fn resolve_host_path(host_path: &Path) -> anyhow::Result<PathBuf> {
    let container_host_root = Path::new(CONTAINER_HOST_ROOT);
    let mut path = container_host_root.to_path_buf();
    // The components that are left to resolve, with the next one last.
    let mut components = reversed_components(host_path);
    let mut num_symlinks_followed = 0;
    while let Some(component) = components.pop() {
        if component == ".." && path.is_dir() {
            if path != container_host_root {
                path.pop();
            }
            continue;
        }
        path.push(component);
        let target = match std::fs::read_link(&path) {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => continue,
            // E.g., the component doesn't exist, or it's a `..` after a file.
            Err(_) => {
                path.extend(components.iter().rev());
                break;
            }
        };
        num_symlinks_followed += 1;
        anyhow::ensure!(
            num_symlinks_followed <= MAX_NUM_SYMLINKS_FOLLOWED,
            "too many levels of symbolic links in the host path {}",
            host_path.display()
        );
        if target.is_absolute() {
            container_host_root.clone_into(&mut path);
        } else {
            path.pop();
        }
        components.extend(reversed_components(&target));
    }
    Ok(path)
}

/// # Returns
///
/// The normal and `..` components of `path`, in reverse order.
fn reversed_components(path: &Path) -> Vec<std::ffi::OsString> {
    use std::path::Component;

    path.components()
        .rev()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some("..".into()),
            Component::Prefix(_) | Component::RootDir | Component::CurDir => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::clp_config::package::config::StorageEngine;

    use super::load_clp_s_config;

    #[test]
    fn load_clp_s_config_accepts_only_clp_s_packages() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("clp-config.yaml");

        std::fs::write(&path, "package:\n  storage_engine: \"clp-s\"\n")?;
        assert_eq!(
            load_clp_s_config(&path)?.package.storage_engine,
            StorageEngine::ClpS
        );

        std::fs::write(&path, "package:\n  storage_engine: \"clp\"\n")?;
        let error = load_clp_s_config(&path).expect_err("a clp package should be rejected");
        assert_eq!(
            error.to_string(),
            "the package's storage engine is `clp`, but only `clp-s` is supported"
        );
        Ok(())
    }
}
