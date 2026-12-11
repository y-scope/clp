//! The `CREATE TABLE` statements of the shared metadata tables.

use clp_rust_utils::clp_config::package::config::MetadataTables;

/// # Returns
///
/// The statement that creates the datasets table, named as in `tables`, if it doesn't exist yet.
pub fn create_datasets_table_statement(tables: &MetadataTables) -> String {
    let datasets = tables.datasets();
    format!(
        "CREATE TABLE IF NOT EXISTS `{datasets}` (
            `id` SMALLINT UNSIGNED NOT NULL AUTO_INCREMENT,
            `name` VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
            `archive_storage_path` VARCHAR(4096) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT \
         NULL,
            `is_deleted` BOOLEAN NOT NULL DEFAULT FALSE,
            `retention_period_minutes` INT UNSIGNED DEFAULT NULL,
            PRIMARY KEY (`id`),
            UNIQUE KEY `dataset_name` (`name`) USING BTREE
        )"
    )
}

/// # Returns
///
/// The statement that creates the archives table, named as in `tables`, if it doesn't exist yet.
pub fn create_archives_table_statement(tables: &MetadataTables) -> String {
    let archives = tables.archives();
    format!(
        "CREATE TABLE IF NOT EXISTS `{archives}` (
            `id` BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
            `dataset_id` SMALLINT UNSIGNED NOT NULL,
            `uuid` BINARY(16) NOT NULL,
            `begin_timestamp_millisecs` BIGINT NOT NULL,
            `end_timestamp_millisecs` BIGINT NOT NULL,
            `num_uncompressed_bytes` BIGINT UNSIGNED NOT NULL,
            `num_compressed_bytes` BIGINT UNSIGNED NOT NULL,
            `creation_timestamp_millisecs` BIGINT NOT NULL,
            `compression_job_id` INT NOT NULL,
            `pack_id` BIGINT UNSIGNED DEFAULT NULL,
            PRIMARY KEY (`dataset_id`, `begin_timestamp_millisecs`, `id`),
            KEY `auto_inc` (`id`),
            KEY `archive_uuid` (`dataset_id`, `uuid`),
            KEY `archives_gc_order` (`dataset_id`, `creation_timestamp_millisecs`)
        ) ENGINE=InnoDB ROW_FORMAT=COMPRESSED KEY_BLOCK_SIZE=8
        PARTITION BY RANGE (`begin_timestamp_millisecs`) (
            PARTITION `p_future` VALUES LESS THAN MAXVALUE
        )"
    )
}

/// # Returns
///
/// The statement that creates the long-span archives table, named as in `tables`, if it doesn't
/// exist yet.
pub fn create_long_span_archives_table_statement(tables: &MetadataTables) -> String {
    let long_span_archives = tables.long_span_archives();
    format!(
        "CREATE TABLE IF NOT EXISTS `{long_span_archives}` (
            `dataset_id` SMALLINT UNSIGNED NOT NULL,
            `begin_timestamp_millisecs` BIGINT NOT NULL,
            `end_timestamp_millisecs` BIGINT NOT NULL,
            `archive_id` BIGINT UNSIGNED NOT NULL,
            `uuid` BINARY(16) NOT NULL,
            `num_uncompressed_bytes` BIGINT UNSIGNED NOT NULL,
            PRIMARY KEY (`dataset_id`, `end_timestamp_millisecs`, `archive_id`),
            KEY `by_begin` (`dataset_id`, `begin_timestamp_millisecs`)
        ) ENGINE=InnoDB"
    )
}

/// # Returns
///
/// The statement that creates the column metadata table, named as in `tables`, if it doesn't exist
/// yet.
pub fn create_column_metadata_table_statement(tables: &MetadataTables) -> String {
    let column_metadata = tables.column_metadata();
    format!(
        "CREATE TABLE IF NOT EXISTS `{column_metadata}` (
            `dataset_id` SMALLINT UNSIGNED NOT NULL,
            `name` VARBINARY(2048) NOT NULL,
            `type` TINYINT UNSIGNED NOT NULL,
            PRIMARY KEY (`dataset_id`, `name`, `type`)
        )"
    )
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::clp_config::package::config::Database;

    use super::create_archives_table_statement;
    use super::create_column_metadata_table_statement;
    use super::create_datasets_table_statement;
    use super::create_long_span_archives_table_statement;

    #[test]
    fn create_table_statements_create_their_own_tables() {
        let tables = Database::default().metadata_tables();
        for (statement, table_name) in [
            (create_datasets_table_statement(&tables), tables.datasets()),
            (create_archives_table_statement(&tables), tables.archives()),
            (
                create_long_span_archives_table_statement(&tables),
                tables.long_span_archives(),
            ),
            (
                create_column_metadata_table_statement(&tables),
                tables.column_metadata(),
            ),
        ] {
            let header = format!("CREATE TABLE IF NOT EXISTS `{table_name}` (");
            assert!(
                statement.starts_with(&header),
                "statement should start with {header:?}: {statement:?}"
            );
        }
    }
}
