#include "MySQLIndexStorage.hpp"

#include <string>
#include <variant>

#include <fmt/base.h>
#include <fmt/format.h>
#include <spdlog/spdlog.h>

#include <clp_s/indexer/DatasetIdentifier.hpp>

#include "../../clp/database_utils.hpp"
#include "../../clp/type_utils.hpp"

enum class TableMetadataFieldIndexes : uint16_t {
    Name = 0,
    Type,
    DatasetId,
};

namespace clp_s::indexer {
void MySQLIndexStorage::open() {
    if (m_is_open) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }

    m_db.open(m_host, m_port, m_username, m_password, m_database_name);
    m_is_open = true;
}

auto MySQLIndexStorage::init(DatasetIdentifier const& dataset, bool should_create_table) -> void {
    if (false == m_is_open) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }

    auto const* const dataset_id{std::get_if<DatasetId>(&dataset)};
    std::string table_name;
    if (nullptr == dataset_id) {
        table_name = fmt::format(
                "{}{}_{}",
                m_table_prefix,
                std::get<std::string>(dataset),
                cColumnMetadataTableSuffix
        );
    } else {
        if (should_create_table) {
            throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
        }
        table_name = fmt::format("{}{}", m_table_prefix, cColumnMetadataTableSuffix);
    }
    if (should_create_table) {
        m_db.execute_query(
                fmt::format(
                        "CREATE TABLE IF NOT EXISTS {} ("
                        "name VARCHAR(512) NOT NULL, "
                        "type TINYINT NOT NULL,"
                        "PRIMARY KEY (name, type)"
                        ")",
                        table_name
                )
        );
    }

    m_insert_field_statement.reset();

    std::vector<std::string> table_metadata_field_names{"name", "type"};
    if (nullptr != dataset_id) {
        table_metadata_field_names.emplace_back("dataset_id");
    }
    fmt::memory_buffer statement_buffer;
    auto statement_buffer_ix = std::back_inserter(statement_buffer);

    fmt::format_to(
            statement_buffer_ix,
            "INSERT IGNORE INTO {} ({}) VALUES ({})",
            table_name,
            clp::get_field_names_sql(table_metadata_field_names),
            clp::get_placeholders_sql(table_metadata_field_names.size())
    );
    SPDLOG_DEBUG("{:.{}}", statement_buffer.data(), statement_buffer.size());
    m_insert_field_statement = std::make_unique<clp::MySQLPreparedStatement>(
            m_db.prepare_statement(statement_buffer.data(), statement_buffer.size())
    );
    if (nullptr != dataset_id) {
        m_dataset_id = *dataset_id;
        m_insert_field_statement->get_statement_bindings().bind_uint64(
                clp::enum_to_underlying_type(TableMetadataFieldIndexes::DatasetId),
                m_dataset_id
        );
    }

    m_is_init = true;
}

void MySQLIndexStorage::add_field(std::string const& field_name, NodeType field_type) {
    if (false == m_is_init) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }

    auto& statement_bindings = m_insert_field_statement->get_statement_bindings();
    statement_bindings.bind_varchar(
            clp::enum_to_underlying_type(TableMetadataFieldIndexes::Name),
            field_name.c_str(),
            field_name.length()
    );

    auto field_type_value = static_cast<uint8_t>(field_type);
    statement_bindings.bind_uint8(
            clp::enum_to_underlying_type(TableMetadataFieldIndexes::Type),
            field_type_value
    );

    if (false == m_insert_field_statement->execute()) {
        throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }
}

void MySQLIndexStorage::close() {
    m_insert_field_statement.reset();
    m_db.close();
    m_is_open = false;
    m_is_init = false;
}
}  // namespace clp_s::indexer
