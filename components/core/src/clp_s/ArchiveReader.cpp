#include "ArchiveReader.hpp"

#include <cstddef>
#include <cstdint>
#include <exception>
#include <limits>
#include <memory>
#include <optional>
#include <set>
#include <string_view>
#include <system_error>
#include <utility>
#include <variant>
#include <vector>

#include <fmt/core.h>
#include <spdlog/spdlog.h>
#include <ystdlib/error_handling/Result.hpp>

#include <clp/ir/types.hpp>
#include <clp/TraceableException.hpp>
#include <clp/type_utils.hpp>
#include <clp_s/archive_constants.hpp>
#include <clp_s/ArchiveReaderAdaptor.hpp>
#include <clp_s/ColumnReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/DictionaryEntry.hpp>
#include <clp_s/DictionaryReader.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/InputConfig.hpp>
#include <clp_s/ReaderUtils.hpp>
#include <clp_s/Schema.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/TraceableException.hpp>
#include <clpp/Defs.hpp>
#include <clpp/ErrorCode.hpp>
#include <clpp/LogShapeStats.hpp>
#include <clpp/ParentRuleShapes.hpp>

namespace clp_s {
namespace {
/**
 * Loads a dictionary's entries, translating reader exceptions into
 * `ArchiveReader::OperationFailed`.
 * @param dictionary The dictionary to load.
 * @param lazy Whether to defer entry decoding.
 * @throws ArchiveReader::OperationFailed if the dictionary can't be read.
 */
template <typename DictionaryReaderType>
auto load_dictionary(std::shared_ptr<DictionaryReaderType> const& dictionary, bool lazy) -> void;

template <typename DictionaryReaderType>
auto load_dictionary(std::shared_ptr<DictionaryReaderType> const& dictionary, bool lazy) -> void {
    try {
        dictionary->read_entries(lazy);
    } catch (TraceableException const& e) {
        throw ArchiveReader::OperationFailed(e.get_error_code(), __FILENAME__, __LINE__);
    } catch (clp::TraceableException const& e) {
        throw ArchiveReader::OperationFailed(
                static_cast<ErrorCode>(e.get_error_code()),
                __FILENAME__,
                __LINE__
        );
    }
}
}  // namespace

ArchiveReader::ArchiveReader(Path const& archive_path, Options const& options)
        : m_options{options} {
    if (false == get_archive_id_from_path(archive_path, m_archive_id)) {
        throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }

    m_archive_reader_adaptor
            = std::make_shared<ArchiveReaderAdaptor>(archive_path, options.network_auth);
    initialize_archive_reader();
}

ArchiveReader::ArchiveReader(
        std::shared_ptr<clp::ReaderInterface> single_file_archive_reader,
        std::string_view archive_id,
        Options const& options
)
        : m_archive_id{archive_id},
          m_options{options} {
    if (nullptr == single_file_archive_reader || archive_id.empty()) {
        throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }

    m_archive_reader_adaptor
            = std::make_shared<ArchiveReaderAdaptor>(std::move(single_file_archive_reader));
    initialize_archive_reader();
}

ArchiveReader::~ArchiveReader() {
    try {
        m_stream_reader.close();
    } catch (std::exception const& e) {
        SPDLOG_ERROR("Failed to close packed streams for archive {} - {}", m_archive_id, e.what());
    }
}

auto ArchiveReader::initialize_archive_reader() -> void {
    if (auto const rc = m_archive_reader_adaptor->load_archive_metadata(); ErrorCodeSuccess != rc) {
        throw OperationFailed(rc, __FILENAME__, __LINE__);
    }

    m_schema_tree = ReaderUtils::read_schema_tree(*m_archive_reader_adaptor);
    m_schema_map = ReaderUtils::read_schemas(*m_archive_reader_adaptor);

    m_log_event_idx_column_id = m_schema_tree->get_metadata_field_id(constants::cLogEventIdxName);

    m_var_dict = std::make_shared<VariableDictionaryReader>(
            *m_archive_reader_adaptor,
            std::string{static_cast<char const*>(constants::cArchiveVarDictFile)}
    );
    if (ClpFlavour::Clpp == m_archive_reader_adaptor->flavour()) {
        m_clpp.emplace();
        m_clpp->log_shape_dict = std::make_shared<LogShapeDictionaryReader>(
                *m_archive_reader_adaptor,
                std::string{static_cast<char const*>(constants::cArchiveLogDictFile)}
        );
    } else {
        m_log_dict = std::make_shared<LogTypeDictionaryReader>(
                *m_archive_reader_adaptor,
                std::string{static_cast<char const*>(constants::cArchiveLogDictFile)}
        );
    }
    m_array_dict = std::make_shared<LogTypeDictionaryReader>(
            *m_archive_reader_adaptor,
            std::string{static_cast<char const*>(constants::cArchiveArrayDictFile)}
    );
}

auto ArchiveReader::read_single_schema_metadata()
        -> ystdlib::error_handling::Result<std::pair<int32_t, SchemaReader::SchemaMetadata>> {
    uint64_t stream_id_u64{0};
    uint64_t stream_offset_u64{0};
    int32_t schema_id{0};
    uint64_t num_messages{0};

    if (auto const error{m_table_metadata_decompressor.try_read_numeric_value(stream_id_u64)};
        ErrorCodeSuccess != error)
    {
        return std::errc::io_error;
    }
    auto const stream_id{
            YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(stream_id_u64))
    };

    if (auto const error{m_table_metadata_decompressor.try_read_numeric_value(stream_offset_u64)};
        ErrorCodeSuccess != error)
    {
        return std::errc::io_error;
    }
    auto const stream_offset{
            YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(stream_offset_u64))
    };

    if (stream_offset > m_stream_reader.get_uncompressed_stream_size(stream_id)) {
        return std::errc::illegal_byte_sequence;
    }

    if (auto const error{m_table_metadata_decompressor.try_read_numeric_value(schema_id)};
        ErrorCodeSuccess != error)
    {
        return std::errc::io_error;
    }

    if (auto const error{m_table_metadata_decompressor.try_read_numeric_value(num_messages)};
        ErrorCodeSuccess != error)
    {
        return std::errc::io_error;
    }

    return std::make_pair(
            schema_id,
            SchemaReader::SchemaMetadata{stream_id, stream_offset, num_messages}
    );
}

auto ArchiveReader::read_metadata() -> ystdlib::error_handling::Result<void> {
    if (m_has_read_metadata) {
        return ystdlib::error_handling::success();
    }

    constexpr size_t cDecompressorFileReadBufferCapacity{64 * 1024};  // 64 KiB
    auto table_metadata_reader = m_archive_reader_adaptor->checkout_reader_for_section(
            constants::cArchiveTableMetadataFile
    );
    m_table_metadata_decompressor.open(*table_metadata_reader, cDecompressorFileReadBufferCapacity);

    YSTDLIB_ERROR_HANDLING_TRYV(m_stream_reader.read_metadata(m_table_metadata_decompressor));

    uint64_t num_schemas{0};
    if (auto const error{m_table_metadata_decompressor.try_read_numeric_value(num_schemas)};
        ErrorCodeSuccess != error)
    {
        throw OperationFailed(error, __FILENAME__, __LINE__);
    }
    if (0 == num_schemas) {
        throw OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
    }

    auto [prev_schema_id,
          prev_metadata]{YSTDLIB_ERROR_HANDLING_TRYX(read_single_schema_metadata())};

    // Each separate-column stream must hold exactly one schema table, at offset zero.
    std::set<size_t> separate_column_streams_with_tables;
    auto const validate_separate_column_stream_table{
            [&](
                    SchemaReader::SchemaMetadata const& metadata
            ) -> ystdlib::error_handling::Result<void> {
                if (false == m_stream_reader.is_separate_column_stream(metadata.stream_id())) {
                    return ystdlib::error_handling::success();
                }
                if (0 != metadata.stream_offset()) {
                    return std::errc::illegal_byte_sequence;
                }
                if (false
                    == separate_column_streams_with_tables.insert(metadata.stream_id()).second) {
                    return std::errc::illegal_byte_sequence;
                }
                return ystdlib::error_handling::success();
            }
    };
    YSTDLIB_ERROR_HANDLING_TRYV(validate_separate_column_stream_table(prev_metadata));

    m_schema_ids.push_back(prev_schema_id);
    for (uint64_t i{1}; i < num_schemas; ++i) {
        auto const [schema_id, metadata]{
                YSTDLIB_ERROR_HANDLING_TRYX(read_single_schema_metadata())
        };
        YSTDLIB_ERROR_HANDLING_TRYV(validate_separate_column_stream_table(metadata));
        m_schema_ids.push_back(schema_id);

        if (metadata.stream_id() != prev_metadata.stream_id()) {
            prev_metadata.set_uncompressed_size(
                    m_stream_reader.get_uncompressed_stream_size(prev_metadata.stream_id())
                    - prev_metadata.stream_offset()
            );
        } else if (metadata.stream_offset() < prev_metadata.stream_offset()) {
            throw OperationFailed(ErrorCodeCorrupt, __FILENAME__, __LINE__);
        } else {
            prev_metadata.set_uncompressed_size(
                    metadata.stream_offset() - prev_metadata.stream_offset()
            );
        }
        m_id_to_schema_metadata[prev_schema_id] = prev_metadata;

        prev_schema_id = schema_id;
        prev_metadata = metadata;
    }
    prev_metadata.set_uncompressed_size(
            m_stream_reader.get_uncompressed_stream_size(prev_metadata.stream_id())
            - prev_metadata.stream_offset()
    );
    m_id_to_schema_metadata[prev_schema_id] = prev_metadata;

    if (separate_column_streams_with_tables.size()
        != m_stream_reader.get_num_separate_column_streams())
    {
        return std::errc::illegal_byte_sequence;
    }

    m_table_metadata_decompressor.close();

    m_archive_reader_adaptor->checkin_reader_for_section(constants::cArchiveTableMetadataFile);
    m_has_read_metadata = true;

    return ystdlib::error_handling::success();
}

auto ArchiveReader::read_dictionaries_and_metadata() -> void {
    if (auto const result{read_metadata()}; result.has_error()) {
        throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }
    load_dictionary(m_var_dict, false);
    if (m_clpp.has_value()) {
        load_dictionary(m_clpp->log_shape_dict, false);
    } else {
        load_dictionary(m_log_dict, false);
    }
    load_dictionary(m_array_dict, false);
}

auto ArchiveReader::get_variable_dictionary() -> std::shared_ptr<VariableDictionaryReader> {
    load_dictionary(m_var_dict, true);
    return m_var_dict;
}

auto ArchiveReader::get_log_type_dictionary() -> std::shared_ptr<LogTypeDictionaryReader> {
    if (m_clpp.has_value()) {
        return nullptr;
    }
    load_dictionary(m_log_dict, true);
    return m_log_dict;
}

auto ArchiveReader::get_log_shape_dictionary() -> std::shared_ptr<LogShapeDictionaryReader> {
    if (false == m_clpp.has_value()) {
        return nullptr;
    }
    load_dictionary(m_clpp->log_shape_dict, true);
    return m_clpp->log_shape_dict;
}

auto ArchiveReader::get_array_dictionary() -> std::shared_ptr<LogTypeDictionaryReader> {
    load_dictionary(m_array_dict, true);
    return m_array_dict;
}

auto ArchiveReader::get_read_dictionaries() const -> ReadDictionaries {
    return ReadDictionaries{
            .var_dict = m_var_dict->has_read_entries(),
            .log_type_dict = nullptr != m_log_dict && m_log_dict->has_read_entries(),
            .array_dict = m_array_dict->has_read_entries(),
            .log_shape_dict = m_clpp.has_value() && m_clpp->log_shape_dict->has_read_entries(),
            .parent_rule_shapes
            = m_clpp.has_value() && m_clpp->parent_rule_shapes_array.has_value(),
    };
}

auto ArchiveReader::get_log_shape_stats_array() -> clpp::LogShapeStatsArray const& {
    if (false == m_clpp.has_value()) {
        throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }
    if (false == m_clpp->log_shape_stats_array.has_value()) {
        auto result{read_log_shape_stats_array()};
        if (result.has_error()) {
            throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
        }
        m_clpp->log_shape_stats_array = result.value();
    }
    return m_clpp->log_shape_stats_array.value();
}

auto ArchiveReader::get_parent_rule_shapes_array() -> clpp::ParentRuleShapesArray const& {
    if (false == m_clpp.has_value()) {
        throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }
    if (false == m_clpp->parent_rule_shapes_array.has_value()) {
        auto result{read_parent_rule_shapes_array()};
        if (result.has_error()) {
            throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
        }
        m_clpp->parent_rule_shapes_array = result.value();
    }
    return m_clpp->parent_rule_shapes_array.value();
}

auto ArchiveReader::open_packed_streams() -> void {
    m_stream_reader.open_packed_streams(m_archive_reader_adaptor);
}

SchemaReader& ArchiveReader::read_schema_table(
        int32_t schema_id,
        bool should_extract_timestamp,
        bool should_marshal_records
) {
    if (m_id_to_schema_metadata.count(schema_id) == 0) {
        throw OperationFailed(ErrorCodeFileNotFound, __FILENAME__, __LINE__);
    }

    initialize_schema_reader(
            m_schema_reader,
            schema_id,
            should_extract_timestamp,
            should_marshal_records
    );

    auto const& schema_metadata = m_id_to_schema_metadata[schema_id];
    if (m_stream_reader.is_separate_column_stream(schema_metadata.stream_id())) {
        auto const stream_id{schema_metadata.stream_id()};
        m_stream_reader.read_separate_column_stream(
                stream_id,
                m_compressed_stream_buffer,
                m_compressed_stream_buffer_size
        );

        auto const& packed_frames{m_stream_reader.get_separate_column_stream_frames(stream_id)};

        if (m_stream_buffer_size < schema_metadata.uncompressed_size()) {
            m_stream_buffer
                    = std::make_unique_for_overwrite<char[]>(schema_metadata.uncompressed_size());
            m_stream_buffer_size = schema_metadata.uncompressed_size();
        }
        // The decompressed buffer no longer caches a shared stream, so invalidate the shared-stream
        // cache.
        m_cur_stream_id = std::numeric_limits<size_t>::max();
        m_schema_reader.load_lazy(
                m_stream_buffer,
                m_compressed_stream_buffer,
                packed_frames,
                m_column_frame_decompressor
        );
        return m_schema_reader;
    }

    auto stream_buffer = read_stream(schema_metadata.stream_id(), true);
    m_schema_reader.load(
            stream_buffer,
            schema_metadata.stream_offset(),
            schema_metadata.uncompressed_size()
    );
    return m_schema_reader;
}

std::vector<std::shared_ptr<SchemaReader>> ArchiveReader::read_all_tables() {
    std::vector<std::shared_ptr<SchemaReader>> readers;
    readers.reserve(m_id_to_schema_metadata.size());
    for (auto schema_id : m_schema_ids) {
        auto schema_reader = std::make_shared<SchemaReader>();
        initialize_schema_reader(*schema_reader, schema_id, true, true);
        auto const& schema_metadata = m_id_to_schema_metadata[schema_id];
        auto stream_buffer = read_stream(schema_metadata.stream_id(), false);
        schema_reader->load(
                stream_buffer,
                schema_metadata.stream_offset(),
                schema_metadata.uncompressed_size()
        );
        readers.push_back(std::move(schema_reader));
    }
    return readers;
}

auto ArchiveReader::make_column_reader(int32_t column_id, bool is_unordered_object)
        -> std::unique_ptr<BaseColumnReader> {
    auto const& node = m_schema_tree->get_node(column_id);
    switch (node.get_type()) {
        case NodeType::Integer:
            return std::make_unique<Int64ColumnReader>(column_id);
        case NodeType::DeltaInteger:
            return std::make_unique<DeltaEncodedInt64ColumnReader>(column_id);
        case NodeType::Float:
            return std::make_unique<FloatColumnReader>(column_id);
        case NodeType::FormattedFloat:
            return std::make_unique<FormattedFloatColumnReader>(column_id);
        case NodeType::DictionaryFloat:
            return std::make_unique<DictionaryFloatColumnReader>(
                    column_id,
                    get_variable_dictionary()
            );
        case NodeType::ClpString:
            return std::make_unique<ClpStringColumnReader>(
                    column_id,
                    get_variable_dictionary(),
                    get_log_type_dictionary()
            );
        case NodeType::VarString:
        case NodeType::UnstructurizedText:
            return std::make_unique<VariableStringColumnReader>(
                    column_id,
                    get_variable_dictionary(),
                    node.get_type()
            );
        case NodeType::Boolean:
            return std::make_unique<BooleanColumnReader>(column_id);
        case NodeType::UnstructuredArray:
            if (is_unordered_object) {
                return nullptr;
            }
            return std::make_unique<ClpStringColumnReader>(
                    column_id,
                    get_variable_dictionary(),
                    get_array_dictionary(),
                    true
            );
        case NodeType::DeprecatedDateString:
            if (is_unordered_object) {
                return nullptr;
            }
            return std::make_unique<DeprecatedDateStringColumnReader>(
                    column_id,
                    get_timestamp_dictionary()
            );
        case NodeType::Timestamp:
            if (is_unordered_object) {
                return nullptr;
            }
            return std::make_unique<TimestampColumnReader>(column_id, get_timestamp_dictionary());
        // No need to create readers for columns without associated object readers.
        case NodeType::Metadata:
        case NodeType::NullValue:
        case NodeType::Object:
        case NodeType::StructurizedArray:
        case NodeType::StructurizedText:
        case NodeType::ParentRule:
        case NodeType::Unknown:
            return nullptr;
    }
    return nullptr;
}

auto ArchiveReader::append_reader_column(SchemaReader& reader, int32_t column_id)
        -> BaseColumnReader* {
    auto column_reader{make_column_reader(column_id, false)};
    if (nullptr == column_reader) {
        return nullptr;
    }
    auto* const column_reader_ptr{column_reader.get()};
    reader.append_column(column_reader.release());
    return column_reader_ptr;
}

auto
ArchiveReader::resolve_unordered_object_root(UnorderedObject const& obj, int32_t search_root_id)
        -> int32_t {
    if (obj.node_id.has_value()) {
        return obj.node_id.value();
    }
    auto const first_node_id{obj.sub_schema.first_node_id()};
    if (false == first_node_id.has_value()) {
        throw OperationFailed(ErrorCodeCorrupt, __FILENAME__, __LINE__);
    }
    return m_schema_tree->find_matching_subtree_root_in_subtree(
            search_root_id,
            first_node_id.value(),
            obj.type
    );
}

auto ArchiveReader::append_unordered_reader_columns(
        SchemaReader& reader,
        mpt_node_id_t subtree_root_id,
        SchemaView sub_schema,
        std::optional<clpp::log_shape_id_t> log_shape_id,
        bool should_marshal_records
) -> void {
    size_t const object_begin_pos{reader.get_column_size()};
    for (auto const& entry : sub_schema) {
        if (auto const* obj{std::get_if<UnorderedObject>(&entry)}) {
            append_unordered_reader_columns(
                    reader,
                    resolve_unordered_object_root(*obj, subtree_root_id),
                    obj->sub_schema,
                    obj->log_shape_id,
                    should_marshal_records
            );
            continue;
        }
        auto const node_id{std::get<mpt_node_id_t>(entry)};
        auto column_reader{make_column_reader(node_id, true)};
        if (nullptr == column_reader) {
            auto const node_type{m_schema_tree->get_node(node_id).get_type()};
            if (unordered_node_type_consumes_column(node_type)) {
                throw OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
            }
            continue;
        }
        reader.append_unordered_column(std::move(column_reader));
    }

    // Recorded after the object's columns are appended so that the range's end is known.
    auto const subtree_root_type{m_schema_tree->get_node(subtree_root_id).get_type()};
    if (NodeType::StructurizedText == subtree_root_type) {
        reader.append_structurized_text_column_range(
                subtree_root_id,
                object_begin_pos,
                reader.get_column_size()
        );
    }
    if (should_marshal_records) {
        if (NodeType::StructurizedText == subtree_root_type) {
            reader.set_log_shape_dictionary(get_log_shape_dictionary().get());
        } else if (NodeType::ParentRule == subtree_root_type) {
            reader.set_parent_rule_shapes_array(&get_parent_rule_shapes_array());
        }
        reader.mark_unordered_object(object_begin_pos, subtree_root_id, sub_schema, log_shape_id);
    }
}

void ArchiveReader::initialize_schema_reader(
        SchemaReader& reader,
        int32_t schema_id,
        bool should_extract_timestamp,
        bool should_marshal_records
) {
    auto& schema = (*m_schema_map)[schema_id];
    reader.reset(
            m_schema_tree,
            m_projection,
            schema_id,
            schema.get_ordered_schema_view(),
            m_id_to_schema_metadata[schema_id].num_messages(),
            should_marshal_records,
            m_options.m_extract_mode
    );
    auto timestamp_column_ids
            = get_timestamp_dictionary()->get_authoritative_timestamp_column_ids();

    for (auto const node_id : schema.get_ordered_schema_view()) {
        auto* column_reader{append_reader_column(reader, node_id)};
        if (node_id == m_log_event_idx_column_id) {
            reader.mark_column_as_log_event_idx(column_reader);
        }

        if (should_extract_timestamp && nullptr != column_reader
            && timestamp_column_ids.contains(node_id))
        {
            reader.mark_column_as_timestamp(column_reader);
        }
    }

    for (auto const& entry : schema.get_unordered_schema_view()) {
        if (auto const* obj{std::get_if<UnorderedObject>(&entry)}) {
            append_unordered_reader_columns(
                    reader,
                    resolve_unordered_object_root(*obj, -1),
                    obj->sub_schema,
                    obj->log_shape_id,
                    should_marshal_records
            );
            continue;
        }
        // A lone MPT node ID entry in the unordered region is only allowed when the ID is the root
        // of the unordered object, so we can pass it directly to append_unordered_reader_columns
        // with an empty sub-schema.
        append_unordered_reader_columns(
                reader,
                std::get<mpt_node_id_t>(entry),
                SchemaView{{}},
                std::nullopt,
                should_marshal_records
        );
    }
}

void ArchiveReader::store(FileWriter& writer) {
    std::string message;
    for (auto schema_id : m_schema_ids) {
        auto& schema_reader = read_schema_table(schema_id, false, true);
        while (schema_reader.get_next_message(message)) {
            writer.write(message.c_str(), message.length());
        }
    }
}

std::shared_ptr<char[]> ArchiveReader::read_stream(size_t stream_id, bool reuse_buffer) {
    if (nullptr != m_stream_buffer && m_cur_stream_id == stream_id) {
        return m_stream_buffer;
    }

    if (false == reuse_buffer) {
        m_stream_buffer.reset();
        m_stream_buffer_size = 0;
    }

    m_stream_reader.read_stream(stream_id, m_stream_buffer, m_stream_buffer_size);
    m_cur_stream_id = stream_id;
    return m_stream_buffer;
}

template <SectionReaderReq ReadContentsFn>
auto ArchiveReader::read_compressed_section(
        std::string_view section_name,
        ReadContentsFn const& read_contents
) -> ystdlib::error_handling::Result<void> {
    constexpr size_t cDecompressorFileReadBufferCapacity{64UL * 1024};
    auto reader{m_archive_reader_adaptor->checkout_reader_for_section(section_name)};
    ZstdDecompressor decompressor{};
    decompressor.open(*reader, cDecompressorFileReadBufferCapacity);

    auto const result{read_contents(decompressor)};

    decompressor.close();
    m_archive_reader_adaptor->checkin_reader_for_section(section_name);
    return result;
}

auto ArchiveReader::read_log_shape_stats_array()
        -> ystdlib::error_handling::Result<clpp::LogShapeStatsArray> {
    clpp::LogShapeStatsArray stats_array;
    YSTDLIB_ERROR_HANDLING_TRYV(read_compressed_section(
            constants::cArchiveLogShapeStatsFile,
            [&](ZstdDecompressor& decompressor) -> ystdlib::error_handling::Result<void> {
                return stats_array.decompress(decompressor);
            }
    ));
    return stats_array;
}

auto ArchiveReader::read_parsing_spec() -> ystdlib::error_handling::Result<std::string_view> {
    if (false == m_clpp.has_value()) {
        return clpp::ClppErrorCode{clpp::ClppErrorCodeEnum::BadParam};
    }
    auto& parsing_spec{m_clpp.value().parsing_spec};
    if (false == parsing_spec.has_value()) {
        parsing_spec = ReaderUtils::read_parsing_spec(*m_archive_reader_adaptor);
    }
    return std::string_view{parsing_spec.value()};
}

auto ArchiveReader::read_parent_rule_shapes_array()
        -> ystdlib::error_handling::Result<clpp::ParentRuleShapesArray> {
    clpp::ParentRuleShapesArray shapes_array;
    YSTDLIB_ERROR_HANDLING_TRYV(read_compressed_section(
            constants::cArchiveParentRuleShapesFile,
            [&](ZstdDecompressor& decompressor) -> ystdlib::error_handling::Result<void> {
                return shapes_array.decompress(decompressor);
            }
    ));
    return shapes_array;
}
}  // namespace clp_s
