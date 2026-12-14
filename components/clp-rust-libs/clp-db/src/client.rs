//! The CLP database client and the connection and transaction handles it hands out.

use std::num::NonZeroU32;
use std::sync::Arc;

use clp_rust_utils::clp_config::package::config::Database as DatabaseConfig;
use clp_rust_utils::clp_config::package::config::MetadataTables;
use clp_rust_utils::clp_config::package::credentials::Database as DatabaseCredentials;
use secrecy::ExposeSecret;
use sqlx::MySql;
use sqlx::MySqlConnection;
use sqlx::MySqlPool;
use sqlx::mysql::MySqlConnectOptions;
use sqlx::mysql::MySqlPoolOptions;
use sqlx::pool::PoolConnection;

use crate::error::Error;
use crate::schema::create_archives_table_statement;
use crate::schema::create_column_metadata_table_statement;
use crate::schema::create_compression_jobs_table_statement;
use crate::schema::create_datasets_table_statement;
use crate::schema::create_long_span_archives_table_statement;
use crate::schema::create_query_jobs_table_statement;

/// A client of the CLP database. It holds the component's connection pool, and hands out connection
/// and transaction handles that implement the operation traits.
#[derive(Clone)]
pub struct ClpDbClient {
    inner: Arc<ClientInner>,
}

impl ClpDbClient {
    /// Factory function.
    ///
    /// Wraps the component's existing pool. Doesn't create or check any table.
    ///
    /// # Returns
    ///
    /// A client that runs its operations on `pool`.
    #[must_use]
    pub fn new(pool: MySqlPool, config: &DatabaseConfig) -> Self {
        Self {
            inner: Arc::new(ClientInner {
                pool,
                tables: config.metadata_tables(),
            }),
        }
    }

    /// Factory function.
    ///
    /// Connects to the CLP database that `config` configures with `credentials`, through a new pool
    /// of at most `max_connections` connections.
    ///
    /// # Returns
    ///
    /// A client that runs its operations on the new pool on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`MySqlPoolOptions::connect_with`]'s errors.
    pub async fn connect(
        config: &DatabaseConfig,
        credentials: &DatabaseCredentials,
        max_connections: NonZeroU32,
    ) -> Result<Self, Error> {
        let connect_options = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .database(&config.names.clp)
            .username(&credentials.user)
            .password(credentials.password.expose_secret());
        let pool = MySqlPoolOptions::new()
            .max_connections(max_connections.get())
            .connect_with(connect_options)
            .await?;
        Ok(Self::new(pool, config))
    }

    /// Creates the shared metadata tables and the job tables that don't exist yet. Only the table
    /// creator calls it.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::query::Query::execute`]'s errors.
    pub async fn create_tables(&self) -> Result<(), Error> {
        for statement in [
            create_datasets_table_statement(&self.inner.tables),
            create_archives_table_statement(&self.inner.tables),
            create_long_span_archives_table_statement(&self.inner.tables),
            create_column_metadata_table_statement(&self.inner.tables),
            create_compression_jobs_table_statement(&self.inner.tables),
            create_query_jobs_table_statement(&self.inner.tables),
        ] {
            sqlx::query(&statement).execute(&self.inner.pool).await?;
        }
        Ok(())
    }

    /// # Returns
    ///
    /// A connection from the pool on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::Pool::acquire`]'s errors.
    pub async fn acquire(&self) -> Result<ClpDbConnection<'_>, Error> {
        Ok(ClpDbConnection {
            tables: &self.inner.tables,
            connection: self.inner.pool.acquire().await?,
        })
    }

    /// Acquires a raw `sqlx` connection, for statements on tables outside this library (e.g. the
    /// job tables).
    ///
    /// # Returns
    ///
    /// A connection from the pool on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::Pool::acquire`]'s errors.
    pub async fn acquire_sqlx_connection(&self) -> Result<PoolConnection<MySql>, Error> {
        Ok(self.inner.pool.acquire().await?)
    }

    /// Starts a transaction at the default isolation level.
    ///
    /// # Returns
    ///
    /// A newly started transaction on a connection from the pool on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::Pool::begin`]'s errors.
    ///
    /// # Cancel safety
    ///
    /// This method isn't cancel safe. If the returned future is dropped before it completes, the
    /// connection may stay in an open transaction.
    pub async fn begin(&self) -> Result<ClpDbTransaction<'_>, Error> {
        Ok(ClpDbTransaction {
            tables: &self.inner.tables,
            transaction: self.inner.pool.begin().await?,
        })
    }

    /// Starts a transaction at the `READ COMMITTED` isolation level.
    ///
    /// Writes in the transaction require the server's `binlog_format` not to be `STATEMENT`.
    ///
    /// # Returns
    ///
    /// A newly started `READ COMMITTED` transaction on a connection from the pool on success. The
    /// isolation level applies only to this transaction; the connection keeps its default level for
    /// later use.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::Pool::begin_with`]'s errors.
    ///
    /// # Cancel safety
    ///
    /// This method isn't cancel safe. If the returned future is dropped before it completes, the
    /// connection may stay in an open transaction. On MySQL, the connection's next transaction may
    /// also run at `READ COMMITTED`.
    pub async fn begin_read_committed(&self) -> Result<ClpDbTransaction<'_>, Error> {
        Ok(ClpDbTransaction {
            tables: &self.inner.tables,
            transaction: self
                .inner
                .pool
                .begin_with("SET TRANSACTION ISOLATION LEVEL READ COMMITTED; START TRANSACTION")
                .await?,
        })
    }
}

/// A pooled connection. Each operation on it runs on its own (autocommit).
///
/// # Type Parameters
///
/// * `'client` - The lifetime of the client that handed out the connection.
pub struct ClpDbConnection<'client> {
    tables: &'client MetadataTables,
    connection: PoolConnection<MySql>,
}

impl ClpDbHandle for ClpDbConnection<'_> {
    fn parts(&mut self) -> ClpDbHandleParts<'_> {
        ClpDbHandleParts {
            tables: self.tables,
            connection: &mut self.connection,
        }
    }
}

/// A transaction. Operations run in it, and nothing is visible to others until [`Self::commit`].
///
/// The locks its operations take, and the guarantees that rely on them, last until it commits or
/// rolls back. Dropping the transaction rolls it back.
///
/// # Type Parameters
///
/// * `'client` - The lifetime of the client that started the transaction.
pub struct ClpDbTransaction<'client> {
    tables: &'client MetadataTables,
    transaction: sqlx::Transaction<'static, MySql>,
}

impl ClpDbTransaction<'_> {
    /// Commits the transaction.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::Transaction::commit`]'s errors.
    pub async fn commit(self) -> Result<(), Error> {
        Ok(self.transaction.commit().await?)
    }

    /// Rolls the transaction back.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`sqlx::Transaction::rollback`]'s errors.
    pub async fn rollback(self) -> Result<(), Error> {
        Ok(self.transaction.rollback().await?)
    }

    /// An interim accessor, until the job tables move into this library and their statements become
    /// library operations.
    ///
    /// Take locks on rows outside this library before calling library operations in this
    /// transaction, so that every transaction locks job rows before dataset rows.
    ///
    /// # Returns
    ///
    /// The underlying `sqlx` transaction, for statements on tables outside this library (e.g. the
    /// job tables) that must commit or roll back together with the metadata operations.
    pub const fn sqlx_transaction(&mut self) -> &mut sqlx::Transaction<'static, MySql> {
        &mut self.transaction
    }
}

impl ClpDbHandle for ClpDbTransaction<'_> {
    fn parts(&mut self) -> ClpDbHandleParts<'_> {
        ClpDbHandleParts {
            tables: self.tables,
            connection: &mut self.transaction,
        }
    }
}

/// A handle's table names and connection, borrowed for one operation.
///
/// # Type Parameters
///
/// * `'handle` - The lifetime of the borrowed handle.
pub struct ClpDbHandleParts<'handle> {
    pub tables: &'handle MetadataTables,
    pub connection: &'handle mut MySqlConnection,
}

/// A connection or transaction handle that the operations run on.
pub trait ClpDbHandle: Send {
    /// # Returns
    ///
    /// The handle's table names and connection.
    fn parts(&mut self) -> ClpDbHandleParts<'_>;
}

/// The state that the clones of a [`ClpDbClient`] share.
struct ClientInner {
    pool: MySqlPool,
    tables: MetadataTables,
}
