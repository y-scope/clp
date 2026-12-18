#ifndef CLP_S_JSONPARSER_HPP
#define CLP_S_JSONPARSER_HPP
#include <cstddef>
#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <absl/container/flat_hash_map.h>
#include <boost/uuid/time_generator_v7.hpp>
#include <log_surgeon/log_surgeon.hpp>
#include <simdjson.h>
#include <ystdlib/error_handling/Result.hpp>

#include <clp/ffi/KeyValuePairLogEvent.hpp>
#include <clp/ffi/SchemaTree.hpp>
#include <clp/ffi/Value.hpp>
#include <clp/ReaderInterface.hpp>
#include <clp_s/ArchiveWriter.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/DictionaryEntry.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/InputConfig.hpp>
#include <clp_s/ParsedMessage.hpp>
#include <clp_s/Schema.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/TraceableException.hpp>
#include <clpp/ParsingSpec.hpp>

namespace clp_s {
/**
 * Options for `JsonParser`.
 *
 * `retain_float_format` is treated as `true` whenever `flavour` is `ClpFlavour::Clpp`, since the
 * clpp flavour must reconstruct unstructured text exactly.
 */
struct JsonParserOption {
    std::vector<std::pair<Path, std::string>> input_paths_and_canonical_filenames;
    std::string timestamp_key;
    std::string archives_dir;
    size_t target_encoded_size{};
    size_t max_document_size{};
    size_t min_table_size{};
    size_t separate_column_min_size{};
    int compression_level{};
    bool print_archive_stats{};
    bool structurize_arrays{};
    bool record_log_order{true};
    bool retain_float_format{false};
    bool single_file_archive{false};
    NetworkAuthOption network_auth{};
    ClpFlavour flavour{ClpFlavour::Clps};
    std::optional<Path> parsing_spec_path;
};

class JsonParser {
public:
    class OperationFailed : public TraceableException {
    public:
        // Constructors
        OperationFailed(ErrorCode error_code, char const* const filename, int line_number)
                : TraceableException(error_code, filename, line_number) {}
    };

    /**
     * @param option
     * @throw OperationFailed (ErrorCodeBadParam) if `option.timestamp_key` contains wildcards, or
     * if the flavour is clpp and the parsing specification is missing or can't be built.
     */
    explicit JsonParser(JsonParserOption const& option);

    /**
     * Ingests the input described by `JsonParserOption`.
     * @return Whether the input was ingested successfully.
     */
    [[nodiscard]] auto ingest() -> bool;

    /**
     * Writes the metadata and archive data to disk.
     * @return Statistics for every archive that was written without encountering an error.
     */
    [[nodiscard]] auto store() -> std::vector<ArchiveStats>;

private:
    // Methods
    /**
     * Parses JSON input and ingests it into the current archive, splitting the archive if it grows
     * beyond the target encoded size.
     * @param reader
     * @param path
     * @param file_name_in_metadata
     * @param archive_creator_id
     * @return Whether ingestion was successful or not.
     */
    [[nodiscard]] auto ingest_json(
            std::shared_ptr<clp::ReaderInterface> reader,
            Path const& path,
            std::string const& file_name_in_metadata,
            std::string const& archive_creator_id
    ) -> bool;

    /**
     * Parses KV-IR input and ingests it into the current archive, splitting the archive if it grows
     * beyond the target encoded size. KV-IR ingestion is unsupported for the clpp flavour.
     * @param reader
     * @param path
     * @param file_name_in_metadata
     * @param archive_creator_id
     * @return Whether ingestion was successful or not.
     */
    [[nodiscard]] auto ingest_kvir(
            std::shared_ptr<clp::ReaderInterface> reader,
            Path const& path,
            std::string const& file_name_in_metadata,
            std::string const& archive_creator_id
    ) -> bool;

    /**
     * Parses a JSON line.
     * @param line
     * @param parent_node_id
     * @param parent_key
     * @throw simdjson::simdjson_error when encountering invalid fields while parsing line
     */
    auto parse_line(
            simdjson::ondemand::value line,
            mpt_node_id_t parent_node_id,
            std::string const& parent_key
    ) -> void;

    /**
     * Determines the archive node type based on the IR node type and value.
     * @param ir_node_type schema node type from the IR stream
     * @param node_has_value Boolean that says whether or not the node has value.
     * @param node_value The IR schema node value if the node has value
     * @return The NodeType that should be used for the archive node
     */
    static auto get_archive_node_type(
            clp::ffi::SchemaTree const& tree,
            std::pair<clp::ffi::SchemaTree::Node::id_t, std::optional<clp::ffi::Value>> const&
                    kv_pair
    ) -> NodeType;

    /**
     * Adjusts the node type used to represent an IR node in an archive based on whether it is a
     * timestamp as well as its original type.
     * @param node_type
     * @param matches_timestamp
     * @return The NodeType that should be used to represent the original IR node in the archive.
     */
    static auto adjust_archive_node_type_for_timestamp(NodeType node_type, bool matches_timestamp)
            -> NodeType;

    /**
     * Adds new schema node to archive and adds translation for IR node ID and NodeType to mapping
     * @param ir_node_id ID of the IR node
     * @param ir_node_to_add IR Schema Node that is being translated to archive
     * @param archive_node_type Type of the archive node
     * @param parent_node_id ID of the parent of the IR node
     * @param matches_timestamp
     * @tparam autogen whether this node is being added in the auto-generated subtree or not
     * @return The ID of the node added to the archive's Schema Tree
     */
    template <bool autogen>
    auto add_node_to_archive_and_translations(
            uint32_t ir_node_id,
            clp::ffi::SchemaTree::Node const& ir_node_to_add,
            NodeType archive_node_type,
            int32_t parent_node_id,
            bool matches_timestamp
    ) -> int32_t;

    /**
     * Gets the archive node ID for an IR node.
     * @param ir_node_id ID of the IR node
     * @param archive_node_type Type of the archive node
     * @param ir_tree The IR schema tree
     * @tparam autogen whether this node is being added in the auto-generated subtree or not
     * @return The ID of the corresponding node in the archive's schema tree and a flag indicating
     * whether the field should be treated as a timestamp.
     */
    template <bool autogen>
    auto get_archive_node_id_and_check_timestamp(
            uint32_t ir_node_id,
            NodeType archive_node_type,
            clp::ffi::SchemaTree const& ir_tree
    ) -> std::pair<int32_t, bool>;

    /**
     * Parses a subtree (user-gen or auto-gen) of a Key Value Log Event.
     * @param kv_pairs
     * @param tree
     * @tparam autogen whether this node is being added in the auto-generated subtree or not
     */
    template <bool autogen>
    auto parse_kv_log_event_subtree(
            clp::ffi::KeyValuePairLogEvent::NodeIdValuePairs const& kv_pairs,
            clp::ffi::SchemaTree const& tree
    ) -> void;

    /**
     * Parses a Key Value Log Event.
     * @param kv the Key Value Log Event
     */
    auto parse_kv_log_event(clp::ffi::KeyValuePairLogEvent const& kv) -> void;

    /**
     * Parses an array within a JSON line
     * @param line the JSON array
     * @param parent_node_id the parent node id
     */
    auto parse_array(simdjson::ondemand::array line, int32_t parent_node_id) -> void;

    /**
     * Parses an object within an array in a JSON line
     * @param line the JSON object
     * @param parent_node_id the parent node id
     */
    auto parse_obj_in_array(simdjson::ondemand::object line, int32_t parent_node_id) -> void;

    /**
     * Splits the archive if the size of the archive exceeds the maximum size
     */
    auto split_archive() -> void;

    /**
     * Adds an internal field to the MPT and get its Id.
     *
     * Note: this method should be called before parsing a record so that internal fields come first
     * in each table. This isn't strictly necessary, but it is a nice convention.
     */
    auto add_metadata_field(std::string_view field_name, NodeType type) -> mpt_node_id_t;

    /**
     * Adds a string value to the current parsed message and schema. In the clpp flavour, the value
     * is handed to `parse_unstructured_text`. In the clp-s flavour, a value containing a space is
     * stored as a `ClpString` and any other value as a `VarString`.
     * @tparam ordered Whether the field is a top-level field (added to the ordered region of the
     * schema) or nested in an array (added to the unordered region).
     * @param parent_node_id
     * @param field_key
     * @param field_value
     * @throw std::runtime_error if `parse_unstructured_text` fails.
     */
    template <bool ordered>
    auto add_string_value(
            mpt_node_id_t parent_node_id,
            std::string_view field_key,
            std::string_view field_value
    ) -> void;

    /**
     * Adds a string value in the clpp flavour. If the parsing spec decides to structurize the value
     * (`clpp::ParsingSpec::should_structurize`), it is parsed with log-surgeon and stored as a
     * `StructurizedText` with its structurized components; otherwise it is stored whole as an
     * `UnstructurizedText`.
     * @tparam ordered Whether an `UnstructurizedText` is added to the ordered region of the schema
     * (top-level fields) or to the unordered region (fields nested in arrays). A `StructurizedText`
     * is always an unordered object.
     * @param parent_node_id
     * @param field_key
     * @param field_value
     * @return A void result on success, or an error code indicating the failure:
     * - ClppErrorCodeEnum::Unsupported if the parsing spec or parser don't exist.
     * - ClppErrorCodeEnum::Failure if log-surgeon fails to parse the value.
     * - Forwards `m_archive_writer->update_log_shape_dict`'s return values on failure.
     * - Forwards `m_archive_writer->update_parent_rule_shapes`'s return values on failure.
     */
    template <bool ordered>
    auto parse_unstructured_text(
            mpt_node_id_t parent_node_id,
            std::string_view field_key,
            std::string_view field_value
    ) -> ystdlib::error_handling::Result<void>;

    /**
     * Attempts to parse a string lexeme as a float and add it to the current parsed message,
     * retaining the lexeme's original format. Adds a `FormattedFloat` node when the format can be
     * encoded losslessly and a `DictionaryFloat` node otherwise.
     * @param lexeme The string to parse as a float.
     * @param parent_node_id The parent schema tree node ID.
     * @param rule_name The rule name for the schema tree node key.
     * @return The schema node ID of the added float node.
     * @return std::nullopt if the lexeme cannot be parsed as a float.
     */
    auto try_add_float_value(
            std::string_view lexeme,
            mpt_node_id_t parent_node_id,
            std::string_view rule_name
    ) -> std::optional<mpt_node_id_t>;

    // Data members
    std::vector<std::pair<Path, std::string>> m_input_paths_and_canonical_filenames;
    NetworkAuthOption m_network_auth{};

    Schema m_current_schema;
    ParsedMessage m_current_parsed_message;

    std::string m_timestamp_key;
    std::vector<std::string> m_timestamp_column;
    std::string m_timestamp_namespace;

    boost::uuids::time_generator_v7 m_generator;
    std::unique_ptr<ArchiveWriter> m_archive_writer;
    ArchiveWriterOption m_archive_options{};
    size_t m_target_encoded_size;
    size_t m_max_document_size;
    bool m_structurize_arrays{false};
    bool m_record_log_order{true};
    bool m_retain_float_format{false};
    std::optional<std::string> m_path_prefix_to_remove;

    absl::flat_hash_map<std::pair<uint32_t, NodeType>, std::pair<int32_t, bool>>
            m_ir_node_to_archive_node_id_mapping;
    absl::flat_hash_map<std::pair<uint32_t, NodeType>, std::pair<int32_t, bool>>
            m_autogen_ir_node_to_archive_node_id_mapping;

    std::vector<ArchiveStats> m_archive_stats;

    // Both are set iff the flavour is clpp.
    std::optional<clpp::ParsingSpec> m_parsing_spec;
    std::optional<log_surgeon::Parser> m_log_surgeon_parser;
};
}  // namespace clp_s

#endif  // CLP_S_JSONPARSER_HPP
