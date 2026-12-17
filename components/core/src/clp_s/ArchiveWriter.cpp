#include "ArchiveWriter.hpp"

#include <algorithm>
#include <concepts>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <limits>
#include <memory>
#include <sstream>
#include <string_view>
#include <utility>
#include <vector>

#include <nlohmann/json.hpp>
#include <spdlog/spdlog.h>
#include <ystdlib/error_handling/Result.hpp>

#include <clp/EncodedVariableInterpreter.hpp>
#include <clp_s/archive_constants.hpp>
#include <clp_s/ColumnWriter.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/DictionaryEntry.hpp>
#include <clp_s/DictionaryWriter.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/FileWriter.hpp>
#include <clp_s/ParsedMessage.hpp>
#include <clp_s/Schema.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/SingleFileArchiveDefs.hpp>
#include <clp_s/TraceableException.hpp>
#include <clpp/Defs.hpp>
#include <clpp/ErrorCode.hpp>
#include <clpp/LogShapeStats.hpp>
#include <clpp/ParentRuleShapes.hpp>
#include <clpp/TextShape.hpp>

namespace clp_s {
void ArchiveWriter::open(ArchiveWriterOption const& option) {
    m_id = boost::uuids::to_string(option.id);
    m_compression_level = option.compression_level;
    m_print_archive_stats = option.print_archive_stats;
    m_single_file_archive = option.single_file_archive;
    m_min_table_size = option.min_table_size;
    m_separate_column_min_size = option.separate_column_min_size;
    m_archives_dir = option.archives_dir;
    m_authoritative_timestamp = option.authoritative_timestamp;
    m_authoritative_timestamp_namespace = option.authoritative_timestamp_namespace;
    std::string working_dir_name = m_id;
    if (option.single_file_archive) {
        working_dir_name += constants::cTmpPostfix;
    }
    auto archive_path = std::filesystem::path(option.archives_dir) / working_dir_name;

    std::error_code ec;
    if (std::filesystem::exists(archive_path, ec)) {
        SPDLOG_ERROR("Archive path already exists: {}", archive_path.c_str());
        throw OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
    }

    m_archive_path = archive_path.string();
    if (false == std::filesystem::create_directory(m_archive_path, ec)) {
        SPDLOG_ERROR(
                "Failed to create archive directory \"{}\" - ({}) {}",
                m_archive_path,
                ec.value(),
                ec.message()
        );
        throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }

    std::string var_dict_path = m_archive_path + constants::cArchiveVarDictFile;
    m_var_dict = std::make_shared<VariableDictionaryWriter>();
    m_var_dict->open(var_dict_path, m_compression_level, UINT64_MAX);

    std::string log_dict_path = m_archive_path + constants::cArchiveLogDictFile;
    if (ClpFlavour::Clpp == option.flavour) {
        if (option.parsing_spec.empty()) {
            SPDLOG_ERROR("A non-empty parsing specification is required for CLP+ archives.");
            throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
        }
        m_clpp.emplace(std::make_shared<VariableDictionaryWriter>(), option.parsing_spec);
        m_clpp->log_shape_dict->open(log_dict_path, m_compression_level, UINT64_MAX);
    } else {
        m_log_dict = std::make_shared<LogTypeDictionaryWriter>();
        m_log_dict->open(log_dict_path, m_compression_level, UINT64_MAX);
    }

    std::string array_dict_path = m_archive_path + constants::cArchiveArrayDictFile;
    m_array_dict = std::make_shared<LogTypeDictionaryWriter>();
    m_array_dict->open(array_dict_path, m_compression_level, UINT64_MAX);
}

auto ArchiveWriter::close(bool is_split) -> ArchiveStats {
    if (m_range_open) {
        if (auto const rc = close_current_range(); ErrorCodeSuccess != rc) {
            throw OperationFailed(rc, __FILENAME__, __LINE__);
        }
    }
    auto var_dict_compressed_size = m_var_dict->close();
    size_t log_dict_compressed_size{};
    if (m_clpp.has_value()) {
        log_dict_compressed_size = m_clpp->log_shape_dict->close();
    } else {
        log_dict_compressed_size = m_log_dict->close();
    }
    auto array_dict_compressed_size = m_array_dict->close();
    auto schema_tree_compressed_size = m_schema_tree.store(m_archive_path, m_compression_level);
    auto schema_map_compressed_size = m_schema_map.store(m_archive_path, m_compression_level);
    auto [table_metadata_compressed_size, table_compressed_size] = store_tables();

    std::vector<ArchiveFileInfo> files{
            {constants::cArchiveSchemaTreeFile, schema_tree_compressed_size},
            {constants::cArchiveSchemaMapFile, schema_map_compressed_size},
            {constants::cArchiveTableMetadataFile, table_metadata_compressed_size},
    };

    if (m_clpp.has_value()) {
        files.emplace_back(
                std::string(constants::cArchiveParsingSpecFile),
                store_parsing_spec(m_clpp->parsing_spec)
        );
    }

    files.emplace_back(constants::cArchiveVarDictFile, var_dict_compressed_size);
    files.emplace_back(constants::cArchiveLogDictFile, log_dict_compressed_size);
    files.emplace_back(constants::cArchiveArrayDictFile, array_dict_compressed_size);

    if (m_clpp.has_value()) {
        auto& clpp{m_clpp.value()};
        files.emplace_back(
                std::string(constants::cArchiveParentRuleShapesFile),
                close_parent_rule_shapes(clpp)
        );
        files.emplace_back(
                std::string(constants::cArchiveLogShapeStatsFile),
                close_log_shape_stats(clpp)
        );
    }

    files.emplace_back(constants::cArchiveTablesFile, table_compressed_size);

    uint64_t total_files_size{0};
    for (auto& file : files) {
        uint64_t const file_size{file.o};
        file.o = total_files_size;
        total_files_size += file_size;
    }

    nlohmann::json archive_range_index;
    if (m_single_file_archive) {
        archive_range_index = write_single_file_archive(files);
    } else {
        FileWriter header_and_metadata_writer;
        header_and_metadata_writer.open(
                m_archive_path + constants::cArchiveHeaderFile,
                FileWriter::OpenMode::CreateForWriting
        );
        archive_range_index = write_archive_metadata(header_and_metadata_writer, files);
        size_t metadata_size = header_and_metadata_writer.get_pos() - sizeof(ArchiveHeader);

        m_compressed_size = total_files_size + metadata_size + sizeof(ArchiveHeader);

        write_archive_header(header_and_metadata_writer, metadata_size);
        header_and_metadata_writer.close();
    }

    ArchiveStats archive_stats{
            m_id,
            m_timestamp_dict.get_begin_timestamp(),
            m_timestamp_dict.get_end_timestamp(),
            m_uncompressed_size,
            m_compressed_size,
            static_cast<size_t>(m_next_log_event_id),
            archive_range_index,
            is_split
    };
    if (m_print_archive_stats) {
        std::cout << archive_stats.as_string() << '\n';
        std::cout << std::flush;
    }

    m_id_to_schema_writer.clear();
    m_schema_tree.clear();
    m_schema_map.clear();
    m_timestamp_dict.clear();
    m_encoded_message_size = 0UL;
    m_uncompressed_size = 0UL;
    m_compressed_size = 0UL;
    m_next_log_event_id = 0;
    m_authoritative_timestamp.clear();
    m_authoritative_timestamp_namespace.clear();
    m_matched_timestamp_prefix_length = 0ULL;
    m_matched_timestamp_prefix_node_id = constants::cRootNodeId;
    return archive_stats;
}

auto ArchiveWriter::write_single_file_archive(std::vector<ArchiveFileInfo> const& files)
        -> nlohmann::json {
    std::string single_file_archive_path = (std::filesystem::path(m_archives_dir) / m_id).string();
    FileWriter archive_writer;
    archive_writer.open(single_file_archive_path, FileWriter::OpenMode::CreateForWriting);

    // Avoid brace initialization to avoid wrapping nlohmann::json return value in a JSON array
    auto archive_range_index(write_archive_metadata(archive_writer, files));
    size_t metadata_section_size = archive_writer.get_pos() - sizeof(ArchiveHeader);
    write_archive_files(archive_writer, files);
    m_compressed_size = archive_writer.get_pos();
    write_archive_header(archive_writer, metadata_section_size);

    archive_writer.close();
    std::error_code ec;
    if (false == std::filesystem::remove(m_archive_path, ec)) {
        throw OperationFailed(ErrorCodeFileExists, __FILENAME__, __LINE__);
    }
    return archive_range_index;
}

auto ArchiveWriter::write_archive_metadata(
        FileWriter& archive_writer,
        std::vector<ArchiveFileInfo> const& files
) -> nlohmann::json {
    archive_writer.seek_from_begin(sizeof(ArchiveHeader));

    ZstdCompressor compressor;
    compressor.open(archive_writer, m_compression_level);
    uint8_t num_optional_packets{0ULL};
    if (false == m_range_index_writer.empty()) {
        ++num_optional_packets;
    }
    uint8_t const num_constant_packets{3U};
    compressor.write_numeric_value<uint8_t>(num_constant_packets + num_optional_packets);

    // Write archive info
    ArchiveInfoPacket archive_info{
            .num_segments = 1,
            .flavour = m_clpp.has_value() ? ClpFlavour::Clpp : ClpFlavour::Clps
    };
    std::stringstream msgpack_buffer;
    msgpack::pack(msgpack_buffer, archive_info);
    std::string archive_info_str = msgpack_buffer.str();
    compressor.write_numeric_value(ArchiveMetadataPacketType::ArchiveInfo);
    compressor.write_numeric_value(static_cast<uint32_t>(archive_info_str.size()));
    compressor.write_string(archive_info_str);

    ArchiveFileInfoPacket archive_file_info{.files{files}};
    msgpack_buffer = std::stringstream{};
    msgpack::pack(msgpack_buffer, archive_file_info);
    std::string archive_file_info_str = msgpack_buffer.str();
    compressor.write_numeric_value(ArchiveMetadataPacketType::ArchiveFileInfo);
    compressor.write_numeric_value(static_cast<uint32_t>(archive_file_info_str.size()));
    compressor.write_string(archive_file_info_str);

    // Write timestamp dictionary
    compressor.write_numeric_value(ArchiveMetadataPacketType::TimestampDictionary);
    std::stringstream timestamp_dict_stream;
    m_timestamp_dict.write(timestamp_dict_stream);
    std::string encoded_timestamp_dict = timestamp_dict_stream.str();
    compressor.write_numeric_value(static_cast<uint32_t>(encoded_timestamp_dict.size()));
    compressor.write(encoded_timestamp_dict.data(), encoded_timestamp_dict.size());

    // Write range index
    nlohmann::json archive_range_index;
    if (auto rc = m_range_index_writer.write(compressor, archive_range_index);
        ErrorCodeSuccess != rc)
    {
        throw OperationFailed(rc, __FILENAME__, __LINE__);
    }

    compressor.close();
    return archive_range_index;
}

void ArchiveWriter::write_archive_files(
        FileWriter& archive_writer,
        std::vector<ArchiveFileInfo> const& files
) {
    FileReader reader;
    for (auto const& file : files) {
        std::string file_path = m_archive_path + file.n;
        reader.open(file_path);
        char read_buffer[cReadBlockSize];
        while (true) {
            size_t num_bytes_read{0};
            ErrorCode const error_code
                    = reader.try_read(read_buffer, cReadBlockSize, num_bytes_read);
            if (ErrorCodeEndOfFile == error_code) {
                break;
            } else if (ErrorCodeSuccess != error_code) {
                throw OperationFailed(error_code, __FILENAME__, __LINE__);
            }
            archive_writer.write(read_buffer, num_bytes_read);
        }
        reader.close();
        if (false == std::filesystem::remove(file_path)) {
            throw OperationFailed(ErrorCodeFileExists, __FILENAME__, __LINE__);
        }
    }
}

void ArchiveWriter::write_archive_header(FileWriter& archive_writer, size_t metadata_section_size) {
    ArchiveHeader header{
            cArchiveVersion,
            m_uncompressed_size,
            m_compressed_size,
            static_cast<uint32_t>(metadata_section_size),
            static_cast<uint16_t>(ArchiveCompressionType::Zstd)
    };
    archive_writer.seek_from_begin(0);
    archive_writer.write(reinterpret_cast<char const*>(&header), sizeof(header));
}

void
ArchiveWriter::append_message(int32_t schema_id, Schema const& schema, ParsedMessage& message) {
    auto it = m_id_to_schema_writer.find(schema_id);
    if (it == m_id_to_schema_writer.end()) {
        auto schema_writer = std::make_unique<SchemaWriter>();
        initialize_schema_writer(schema_writer.get(), schema);
        it = m_id_to_schema_writer.emplace(schema_id, std::move(schema_writer)).first;
    }

    m_encoded_message_size += it->second->append_message(message);
    ++m_next_log_event_id;
}

mpt_node_id_t
ArchiveWriter::add_node(mpt_node_id_t parent_node_id, NodeType type, std::string_view key) {
    auto const node_id{m_schema_tree.add_node(parent_node_id, type, key)};
    if (NodeType::Object == type && m_matched_timestamp_prefix_node_id == parent_node_id) {
        if (false == m_authoritative_timestamp.empty() && constants::cRootNodeId == parent_node_id)
        {
            if (m_authoritative_timestamp_namespace == key) {
                m_matched_timestamp_prefix_node_id = node_id;
            }
        } else if (m_authoritative_timestamp.size() > (m_matched_timestamp_prefix_length + 1)
                   && m_authoritative_timestamp.at(m_matched_timestamp_prefix_length) == key)
        {
            m_matched_timestamp_prefix_length += 1;
            m_matched_timestamp_prefix_node_id = node_id;
        }
    }
    return node_id;
}

bool ArchiveWriter::matches_timestamp(int parent_node_id, std::string_view key) {
    if (m_matched_timestamp_prefix_node_id == parent_node_id) {
        if (1 == (m_authoritative_timestamp.size() - m_matched_timestamp_prefix_length)
            && m_authoritative_timestamp.back() == key)
        {
            return true;
        }
    }
    return false;
}

auto ArchiveWriter::get_data_size() const -> size_t {
    size_t log_dict_size{};
    size_t clpp_size{};
    if (m_clpp.has_value()) {
        log_dict_size = m_clpp->log_shape_dict->get_data_size();
        clpp_size = m_clpp->log_shape_stats_array.get_data_size()
                    + m_clpp->parent_rule_shapes_array.get_data_size() + sizeof(uint64_t)
                    + m_clpp->parsing_spec.size();
    } else {
        log_dict_size = m_log_dict->get_data_size();
    }
    return log_dict_size + clpp_size + m_var_dict->get_data_size() + m_array_dict->get_data_size()
           + m_encoded_message_size;
}

void ArchiveWriter::initialize_schema_writer(SchemaWriter* writer, Schema const& schema) {
    schema.get_view().for_each_node_id([&](mpt_node_id_t id) -> void {
        auto const& node = m_schema_tree.get_node(id);
        switch (node.get_type()) {
            case NodeType::Integer:
                writer->append_column(std::make_unique<Int64ColumnWriter>());
                break;
            case NodeType::Float:
                writer->append_column(std::make_unique<FloatColumnWriter>());
                break;
            case NodeType::FormattedFloat:
                writer->append_column(std::make_unique<FormattedFloatColumnWriter>());
                break;
            case NodeType::DictionaryFloat:
                writer->append_column(std::make_unique<DictionaryFloatColumnWriter>(m_var_dict));
                break;
            case NodeType::ClpString:
                writer->append_column(
                        std::make_unique<ClpStringColumnWriter>(m_var_dict, m_log_dict)
                );
                break;
            case NodeType::VarString:
            case NodeType::UnstructurizedText:
                writer->append_column(std::make_unique<VariableStringColumnWriter>(m_var_dict));
                break;
            case NodeType::Boolean:
                writer->append_column(std::make_unique<BooleanColumnWriter>());
                break;
            case NodeType::UnstructuredArray:
                writer->append_column(
                        std::make_unique<ClpStringColumnWriter>(m_var_dict, m_array_dict)
                );
                break;
            case NodeType::DeltaInteger:
                writer->append_column(std::make_unique<DeltaEncodedInt64ColumnWriter>());
                break;
            case NodeType::Timestamp:
                writer->append_column(std::make_unique<TimestampColumnWriter>());
                break;
            case NodeType::DeprecatedDateString:
            case NodeType::Metadata:
            case NodeType::NullValue:
            case NodeType::Object:
            case NodeType::StructurizedArray:
            case NodeType::StructurizedText:
            case NodeType::ParentRule:
            case NodeType::Unknown:
                break;
        }
    });
}

std::pair<size_t, size_t> ArchiveWriter::store_tables() {
    m_tables_file_writer.open(
            m_archive_path + constants::cArchiveTablesFile,
            FileWriter::OpenMode::CreateForWriting
    );
    m_table_metadata_file_writer.open(
            m_archive_path + constants::cArchiveTableMetadataFile,
            FileWriter::OpenMode::CreateForWriting
    );
    m_table_metadata_compressor.open(m_table_metadata_file_writer, m_compression_level);

    /**
     * Packed stream metadata schema
     * ------------------------------
     * Schema tables are packed into a series of compression streams. Each of those compression
     * streams is identified by a 64 bit stream id. In the first half of the metadata we identify
     * how many streams there are, and the offset into the file where each compression stream can
     * be found. In the second half of the metadata we record how many schema tables there are,
     * which compression stream they belong to, the offset into that compression stream where
     * they can be found, and how many messages that schema table contains.
     *
     * Section 1: Compression Streams Metadata
     * - Contains metadata about each compression stream.
     * - Structure:
     *   - Number of packed streams: <64-bit integer>
     *   - For each stream:
     *     - Offset into the file: <64-bit integer>
     *     - Uncompressed size: <64-bit integer>
     *   - Number of separate column streams: <64-bit integer>
     *   - For each separate column stream:
     *     - Stream ID: <64-bit integer> (strictly ascending and less than the number of streams)
     *     - Number of frames: <32-bit integer> (one per column, in schema column order)
     *     - Encoding of each frame: <8-bit integer> (one per column, in schema column order)
     *     - Size of each frame: <64-bit inflated size, 64-bit stored size> (one per column, in
     *       schema column order)
     *
     * A separate-column stream holds exactly one schema table, at offset zero, stored as one
     * independent compression frame per column in schema order. Concatenating the decoded frames
     * yields exactly the bytes the table would occupy in a shared stream, so the stream's
     * uncompressed size is the sum of its frames' inflated sizes. A column that stores no bytes is
     * recorded as a frame with zero inflated and stored size.
     *
     * Each frame's encoding is a `ColumnFrameEncoding` tag. `ArchiveDefault` means the frame is
     * encoded with the archive-level compression type (`ArchiveHeader::compression_type`). Other
     * tag values are reserved for future per-frame encodings, such as pass-through; this writer
     * always emits `ArchiveDefault`.
     *
     * Section 2: Schema Tables Metadata
     * - Contains metadata about schema tables associated with each compression stream.
     * - Structure:
     *   - Number of schema tables: <64-bit integer>
     *   - For each schema table:
     *     - Stream ID: <64-bit integer>
     *     - Offset into the stream: <64-bit integer>
     *     - Schema ID: <32-bit integer>
     *     - Number of messages: <64-bit integer>
     *
     * We buffer the first half of the metadata in the "stream_metadata" and
     * "separate_column_stream_metadata" vectors, and the second half of the metadata in the
     * "schema_metadata" vector as we compress the tables. The metadata is flushed once all of the
     * schema tables have been compressed.
     */
    using schema_map_it = decltype(m_id_to_schema_writer)::iterator;
    std::vector<schema_map_it> schemas;
    std::vector<StreamMetadata> stream_metadata;
    std::vector<SchemaMetadata> schema_metadata;

    schema_metadata.reserve(m_id_to_schema_writer.size());
    schemas.reserve(m_id_to_schema_writer.size());
    for (auto it = m_id_to_schema_writer.begin(); it != m_id_to_schema_writer.end(); ++it) {
        schemas.push_back(it);
    }
    auto comp = [](schema_map_it const& lhs, schema_map_it const& rhs) -> bool {
        return lhs->second->get_total_uncompressed_size()
               > rhs->second->get_total_uncompressed_size();
    };
    std::sort(schemas.begin(), schemas.end(), comp);

    std::vector<SeparateColumnStreamMetadata> separate_column_stream_metadata;

    uint64_t current_stream_id{0};
    uint64_t current_stream_offset{0};
    uint64_t current_table_file_offset{0};
    bool is_shared_stream_open{false};
    auto const close_shared_stream = [&]() -> void {
        if (false == is_shared_stream_open) {
            return;
        }
        stream_metadata.emplace_back(current_table_file_offset, current_stream_offset);
        m_tables_compressor.close();
        is_shared_stream_open = false;
        current_stream_offset = 0;
        ++current_stream_id;
    };

    for (auto it : schemas) {
        auto const schema_id{it->first};
        auto& schema_writer{*it->second};

        if (is_separate_column_table(schema_writer)) {
            close_shared_stream();
            auto const stream_file_offset{m_tables_file_writer.get_pos()};
            separate_column_stream_metadata.emplace_back(
                    current_stream_id,
                    store_separate_column_table(schema_writer)
            );
            stream_metadata.emplace_back(
                    stream_file_offset,
                    schema_writer.get_total_uncompressed_size()
            );
            schema_metadata.emplace_back(
                    current_stream_id,
                    0,
                    schema_id,
                    schema_writer.get_num_messages()
            );
            ++current_stream_id;
            continue;
        }

        if (false == is_shared_stream_open) {
            current_table_file_offset = m_tables_file_writer.get_pos();
            m_tables_compressor.open(m_tables_file_writer, m_compression_level);
            is_shared_stream_open = true;
        }
        schema_writer.store(m_tables_compressor);
        schema_metadata.emplace_back(
                current_stream_id,
                current_stream_offset,
                schema_id,
                schema_writer.get_num_messages()
        );
        current_stream_offset += schema_writer.get_total_uncompressed_size();
        if (current_stream_offset > m_min_table_size) {
            close_shared_stream();
        }
    }
    close_shared_stream();

    m_table_metadata_compressor.write_numeric_value(static_cast<uint64_t>(stream_metadata.size()));
    for (auto& stream : stream_metadata) {
        m_table_metadata_compressor.write_numeric_value(stream.file_offset);
        m_table_metadata_compressor.write_numeric_value(stream.uncompressed_size);
    }

    m_table_metadata_compressor.write_numeric_value(
            static_cast<uint64_t>(separate_column_stream_metadata.size())
    );
    for (auto const& [stream_id, frames] : separate_column_stream_metadata) {
        m_table_metadata_compressor.write_numeric_value(stream_id);
        m_table_metadata_compressor.write_numeric_value(static_cast<uint32_t>(frames.size()));
        for (size_t frame_idx{0}; frame_idx < frames.size(); ++frame_idx) {
            m_table_metadata_compressor.write_numeric_value(
                    static_cast<uint8_t>(ColumnFrameEncoding::ArchiveDefault)
            );
        }
        for (auto const& [inflated_size, stored_size] : frames) {
            m_table_metadata_compressor.write_numeric_value(inflated_size);
            m_table_metadata_compressor.write_numeric_value(stored_size);
        }
    }

    m_table_metadata_compressor.write_numeric_value(static_cast<uint64_t>(schema_metadata.size()));
    for (auto& schema : schema_metadata) {
        m_table_metadata_compressor.write_numeric_value(schema.stream_id);
        m_table_metadata_compressor.write_numeric_value(schema.stream_offset);
        m_table_metadata_compressor.write_numeric_value(schema.schema_id);
        m_table_metadata_compressor.write_numeric_value(schema.num_messages);
    }
    m_table_metadata_compressor.close();

    auto table_metadata_compressed_size = m_table_metadata_file_writer.get_pos();
    auto table_compressed_size = m_tables_file_writer.get_pos();

    m_table_metadata_file_writer.close();
    m_tables_file_writer.close();

    return {table_metadata_compressed_size, table_compressed_size};
}

auto ArchiveWriter::is_separate_column_table(SchemaWriter const& schema_writer) const -> bool {
    return 0 != m_separate_column_min_size && 1 < schema_writer.get_num_columns()
           && schema_writer.get_total_uncompressed_size() >= m_separate_column_min_size;
}

auto ArchiveWriter::store_separate_column_table(SchemaWriter& schema_writer)
        -> std::vector<ColumnFrameMetadata> {
    auto const num_columns{schema_writer.get_num_columns()};
    if (std::numeric_limits<uint32_t>::max() < num_columns) {
        throw OperationFailed(ErrorCodeOutOfBounds, __FILENAME__, __LINE__);
    }
    std::vector<ColumnFrameMetadata> frames;
    frames.reserve(num_columns);
    for (size_t column_idx{0}; column_idx < num_columns; ++column_idx) {
        auto const frame_file_offset{m_tables_file_writer.get_pos()};
        m_tables_compressor.open(m_tables_file_writer, m_compression_level);
        schema_writer.store_column(column_idx, m_tables_compressor);
        auto const inflated_size{m_tables_compressor.get_uncompressed_stream_pos()};
        m_tables_compressor.close();
        auto const stored_size{m_tables_file_writer.get_pos() - frame_file_offset};
        frames.emplace_back(inflated_size, stored_size);
    }
    return frames;
}

auto ArchiveWriter::update_parent_rule_shapes(clpp::ParentRuleShapes shapes)
        -> ystdlib::error_handling::Result<void> {
    if (false == m_clpp.has_value()) {
        return clpp::ClppErrorCode{clpp::ClppErrorCodeEnum::Unsupported};
    }

    m_clpp->parent_rule_shapes_array.add_log_shape(std::move(shapes));
    return ystdlib::error_handling::success();
}

auto ArchiveWriter::update_log_shape_dict(clpp::TextShape<std::string> const& log_shape)
        -> ystdlib::error_handling::Result<std::pair<clpp::log_shape_id_t, bool>> {
    if (false == m_clpp.has_value()) {
        return clpp::ClppErrorCode{clpp::ClppErrorCodeEnum::Unsupported};
    }

    clp_s::variable_dictionary_id_t dict_id{};
    bool new_entry{m_clpp->log_shape_dict->add_entry(log_shape.view(), dict_id)};
    if (dict_id >= clpp::cMaxLogShapeId) {
        return clpp::ClppErrorCode{clpp::ClppErrorCodeEnum::Failure};
    }
    auto const id{static_cast<clpp::log_shape_id_t>(dict_id)};
    if (new_entry) {
        m_clpp->log_shape_stats_array.add_log_shape();
    }
    m_clpp->log_shape_stats_array.increment_count(id);
    return {id, new_entry};
}

template <std::invocable<ZstdCompressor&> WriteContentsFn>
auto ArchiveWriter::store_compressed_file(
        std::string_view file_name,
        WriteContentsFn const& write_contents
) -> size_t {
    FileWriter writer{};
    writer.open(m_archive_path + std::string{file_name}, FileWriter::OpenMode::CreateForWriting);

    ZstdCompressor compressor{};
    compressor.open(writer, m_compression_level);
    write_contents(compressor);
    compressor.close();

    auto const compressed_size{writer.get_pos()};
    writer.close();
    return compressed_size;
}

auto ArchiveWriter::close_parent_rule_shapes(Clpp& clpp) -> size_t {
    auto const compressed_size{store_compressed_file(
            constants::cArchiveParentRuleShapesFile,
            [&](ZstdCompressor& compressor) -> void {
                clpp.parent_rule_shapes_array.compress(compressor);
            }
    )};
    clpp.parent_rule_shapes_array.clear();
    return compressed_size;
}

auto ArchiveWriter::close_log_shape_stats(Clpp& clpp) -> size_t {
    auto const compressed_size{store_compressed_file(
            constants::cArchiveLogShapeStatsFile,
            [&](ZstdCompressor& compressor) -> void {
                clpp.log_shape_stats_array.compress(compressor);
            }
    )};
    clpp.log_shape_stats_array.clear();
    return compressed_size;
}

auto ArchiveWriter::store_parsing_spec(std::string_view parsing_spec) -> size_t {
    return store_compressed_file(
            constants::cArchiveParsingSpecFile,
            [&](ZstdCompressor& compressor) -> void {
                compressor.write_numeric_value(static_cast<uint64_t>(parsing_spec.size()));
                compressor.write(parsing_spec.data(), parsing_spec.size());
            }
    );
}
}  // namespace clp_s
