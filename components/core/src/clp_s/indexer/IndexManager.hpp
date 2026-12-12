#ifndef CLP_S_INDEXER_INDEXMANAGER_HPP
#define CLP_S_INDEXER_INDEXMANAGER_HPP

#include <cstdint>
#include <functional>
#include <memory>
#include <optional>
#include <string>
#include <string_view>

#include <clp/GlobalMetadataDBConfig.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/indexer/DatasetIdentifier.hpp>
#include <clp_s/InputConfig.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/TimestampDictionaryReader.hpp>
#include <clp_s/TraceableException.hpp>

#include "MySQLIndexStorage.hpp"

namespace clp_s::indexer {
/**
 * This class updates field names (e.g., JSON full paths) and data types for a specified archive.
 * It traverses the schema tree from root to leaf, concatenating escaped key names using the
 * delimiter `.` at each level.
 *
 * Currently, only leaf nodes with primitive types are indexed. Object nodes and subtrees of
 * structurized arrays are not indexed. The results are stored in a database to enable efficient
 * querying.
 *
 * Multiple archives related to the same topic can form a table that can be queried using a SQL
 * query engine. When indexing, the table's dataset name or ID must be specified. This table is then
 * used by the SQL engine to resolve column metadata.
 */
class IndexManager {
public:
    // Types
    class OperationFailed : public TraceableException {
    public:
        // Constructors
        OperationFailed(ErrorCode error_code, char const* const filename, int line_number)
                : TraceableException(error_code, filename, line_number) {}
    };

    enum class OutputType : uint8_t {
        Database
    };

    // Constructors
    /**
     * @param optional_db_config
     * @param should_create_table
     * @throw OperationFailed if `optional_db_config` is invalid.
     */
    IndexManager(
            std::optional<clp::GlobalMetadataDBConfig> const& optional_db_config,
            bool should_create_table = false
    );

    // Delete copy constructor and assignment operator
    IndexManager(IndexManager const&) = delete;
    auto operator=(IndexManager const&) -> IndexManager& = delete;

    // Delete move constructor and assignment operator
    IndexManager(IndexManager&&) = delete;
    auto operator=(IndexManager&&) -> IndexManager& = delete;

    // Destructor
    ~IndexManager();

    // Methods
    /**
     * Updates the metadata for a given archive
     * @param dataset
     * @param archive_path
     * @throw OperationFailed with `ErrorCodeUnsupported` if the archive is a clpp-flavour archive.
     */
    auto update_metadata(DatasetIdentifier const& dataset, Path const& archive_path) -> void;

private:
    /**
     * Escapes a key name
     * @param key_name
     * @return the escaped key name
     */
    static auto escape_key_name(std::string_view key_name) -> std::string;

    /**
     * Traverses the schema tree and updates the metadata
     * @param schema_tree
     * @param timestamp_dict
     */
    auto traverse_schema_tree_and_update_metadata(
            std::shared_ptr<SchemaTree> const& schema_tree,
            std::shared_ptr<TimestampDictionaryReader> const& timestamp_dict
    ) -> void;

    OutputType m_output_type{OutputType::Database};
    std::shared_ptr<MySQLIndexStorage> m_mysql_index_storage;
    bool m_should_create_table{false};
    std::function<void(std::string&, NodeType)> m_field_update_callback;
};
}  // namespace clp_s::indexer
#endif  // CLP_S_INDEXER_INDEXMANAGER_HPP
