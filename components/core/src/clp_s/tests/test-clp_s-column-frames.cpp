#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <optional>
#include <set>
#include <sstream>
#include <string>
#include <string_view>
#include <tuple>
#include <utility>
#include <vector>

#include <catch2/catch_message.hpp>
#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>
#include <nlohmann/json.hpp>

#include <clp_s/ArchiveReader.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/FileWriter.hpp>
#include <clp_s/InputConfig.hpp>
#include <clp_s/JsonConstructor.hpp>
#include <clp_s/OutputHandlerImpl.hpp>
#include <clp_s/search/ast/ConvertToExists.hpp>
#include <clp_s/search/ast/NarrowTypes.hpp>
#include <clp_s/search/ast/OrOfAndForm.hpp>
#include <clp_s/search/kql/kql.hpp>
#include <clp_s/search/Output.hpp>
#include <clp_s/search/SchemaMatch.hpp>
#include <clp_s/SingleFileArchiveDefs.hpp>
#include <clp_s/ZstdCompressor.hpp>
#include <clp_s/ZstdDecompressor.hpp>

#include "clp_s_test_utils.hpp"
#include "TestOutputCleaner.hpp"

namespace {
constexpr std::string_view cArchiveDirectory{"test-column-frames-archive"};
constexpr std::string_view cOutputDirectory{"test-column-frames-out"};
constexpr std::string_view cInputFileDirectory{"test_log_files"};
constexpr std::string_view cTableMetadataFileName{"table_metadata"};
constexpr std::string_view cTablesFileName{"0"};
constexpr std::string_view cColumnFramesInputFile{"test_column_frames.jsonl"};
constexpr std::string_view cNestedInputFile{"test_no_floats_sorted.jsonl"};
constexpr size_t cLargeThreshold{1'000'000'000ULL};

struct PackedStream {
    uint64_t file_offset{};
    uint64_t uncompressed_size{};
};

struct ColumnFrame {
    uint8_t encoding{};
    uint64_t inflated_size{};
    uint64_t stored_size{};
};

struct SeparateColumnStream {
    uint64_t stream_id{};
    std::vector<ColumnFrame> frames;
};

struct SchemaTable {
    uint64_t stream_id{};
    uint64_t stream_offset{};
    int32_t schema_id{};
    uint64_t num_messages{};
};

struct TableMetadata {
    std::vector<PackedStream> streams;
    std::vector<SeparateColumnStream> separate_streams;
    std::vector<SchemaTable> schema_tables;
};

[[nodiscard]] auto get_test_input_local_path(std::string_view input_file) -> std::string {
    std::filesystem::path const current_file_path{__FILE__};
    auto const tests_dir{current_file_path.parent_path()};
    return (tests_dir / cInputFileDirectory / input_file).string();
}

[[nodiscard]] auto get_archive_paths(std::string const& archives_dir)
        -> std::vector<std::filesystem::path> {
    std::vector<std::filesystem::path> paths;
    for (auto const& entry : std::filesystem::directory_iterator(archives_dir)) {
        paths.emplace_back(entry.path());
    }
    std::ranges::sort(paths);
    return paths;
}

template <typename ValueType>
[[nodiscard]] auto read_numeric_value(clp_s::ZstdDecompressor& decompressor) -> ValueType {
    ValueType value{};
    auto const error{decompressor.try_read_numeric_value(value)};
    REQUIRE((clp_s::ErrorCodeSuccess == error));
    return value;
}

[[nodiscard]] auto read_table_metadata(std::filesystem::path const& archive_path) -> TableMetadata {
    auto const metadata_path{archive_path / std::string{cTableMetadataFileName}};

    clp_s::ZstdDecompressor decompressor;
    REQUIRE((clp_s::ErrorCodeSuccess == decompressor.open(metadata_path.string())));

    TableMetadata metadata;

    auto const num_streams{read_numeric_value<uint64_t>(decompressor)};
    metadata.streams.reserve(num_streams);
    for (uint64_t stream_idx{0}; stream_idx < num_streams; ++stream_idx) {
        auto const file_offset{read_numeric_value<uint64_t>(decompressor)};
        auto const uncompressed_size{read_numeric_value<uint64_t>(decompressor)};
        metadata.streams.emplace_back(
                PackedStream{.file_offset = file_offset, .uncompressed_size = uncompressed_size}
        );
    }

    auto const num_separate_streams{read_numeric_value<uint64_t>(decompressor)};
    metadata.separate_streams.reserve(num_separate_streams);
    for (uint64_t separate_idx{0}; separate_idx < num_separate_streams; ++separate_idx) {
        auto const stream_id{read_numeric_value<uint64_t>(decompressor)};
        auto const num_frames{read_numeric_value<uint64_t>(decompressor)};
        std::vector<uint8_t> encodings;
        encodings.reserve(num_frames);
        for (uint64_t frame_idx{0}; frame_idx < num_frames; ++frame_idx) {
            encodings.push_back(read_numeric_value<uint8_t>(decompressor));
        }
        std::vector<ColumnFrame> frames;
        frames.reserve(num_frames);
        for (uint64_t frame_idx{0}; frame_idx < num_frames; ++frame_idx) {
            auto const inflated_size{read_numeric_value<uint64_t>(decompressor)};
            auto const stored_size{read_numeric_value<uint64_t>(decompressor)};
            frames.emplace_back(
                    ColumnFrame{
                            .encoding = encodings.at(frame_idx),
                            .inflated_size = inflated_size,
                            .stored_size = stored_size
                    }
            );
        }
        metadata.separate_streams.emplace_back(
                SeparateColumnStream{.stream_id = stream_id, .frames = std::move(frames)}
        );
    }

    auto const num_schema_tables{read_numeric_value<uint64_t>(decompressor)};
    metadata.schema_tables.reserve(num_schema_tables);
    for (uint64_t table_idx{0}; table_idx < num_schema_tables; ++table_idx) {
        auto const stream_id{read_numeric_value<uint64_t>(decompressor)};
        auto const stream_offset{read_numeric_value<uint64_t>(decompressor)};
        auto const schema_id{read_numeric_value<int32_t>(decompressor)};
        auto const num_messages{read_numeric_value<uint64_t>(decompressor)};
        metadata.schema_tables.emplace_back(
                SchemaTable{
                        .stream_id = stream_id,
                        .stream_offset = stream_offset,
                        .schema_id = schema_id,
                        .num_messages = num_messages
                }
        );
    }

    decompressor.close();
    return metadata;
}

[[nodiscard]] auto compress_fixture(
        size_t separate_column_min_size,
        bool record_log_order,
        size_t min_table_size = cDefaultTestMinTableSize
) -> TableMetadata {
    // `compress_archive` does not wipe existing archives, so reset the directory between calls.
    std::filesystem::remove_all(std::string{cArchiveDirectory});
    auto const input_file{get_test_input_local_path(cColumnFramesInputFile)};
    auto const stats{compress_archive(
            input_file,
            std::string{cArchiveDirectory},
            std::nullopt,
            false,
            false,
            false,
            std::nullopt,
            std::nullopt,
            separate_column_min_size,
            min_table_size,
            record_log_order
    )};
    REQUIRE((1 == stats.size()));

    auto const archive_paths{get_archive_paths(std::string{cArchiveDirectory})};
    REQUIRE((1 == archive_paths.size()));
    return read_table_metadata(archive_paths.front());
}

/**
 * Asserts every format invariant of the separate-column section that the reader also enforces.
 *
 * @param metadata
 */
auto require_valid_separate_streams(TableMetadata const& metadata) -> void {
    bool has_prev_stream_id{false};
    uint64_t prev_stream_id{0};
    for (auto const& separate_stream : metadata.separate_streams) {
        CAPTURE(separate_stream.stream_id);
        if (has_prev_stream_id) {
            REQUIRE((separate_stream.stream_id > prev_stream_id));
        }
        prev_stream_id = separate_stream.stream_id;
        has_prev_stream_id = true;

        REQUIRE((separate_stream.stream_id < metadata.streams.size()));
        REQUIRE((2 <= separate_stream.frames.size()));

        size_t num_tables_in_stream{0};
        for (auto const& table : metadata.schema_tables) {
            if (separate_stream.stream_id == table.stream_id) {
                ++num_tables_in_stream;
                REQUIRE((0 == table.stream_offset));
            }
        }
        REQUIRE((1 == num_tables_in_stream));

        uint64_t total_inflated_size{0};
        uint64_t total_stored_size{0};
        for (auto const& frame : separate_stream.frames) {
            REQUIRE(
                    (static_cast<uint8_t>(clp_s::ColumnFrameEncoding::ArchiveDefault)
                     == frame.encoding)
            );
            REQUIRE(((0 == frame.inflated_size) == (0 == frame.stored_size)));
            total_inflated_size += frame.inflated_size;
            total_stored_size += frame.stored_size;
        }
        REQUIRE(
                (total_inflated_size
                 == metadata.streams.at(separate_stream.stream_id).uncompressed_size)
        );
        if (separate_stream.stream_id + 1 < metadata.streams.size()) {
            REQUIRE(
                    (total_stored_size
                     == metadata.streams.at(separate_stream.stream_id + 1).file_offset
                                - metadata.streams.at(separate_stream.stream_id).file_offset)
            );
        }
    }
}

[[nodiscard]] auto read_canonical_records(std::filesystem::path const& path)
        -> std::multiset<std::string> {
    std::multiset<std::string> records;
    std::ifstream input{path};
    REQUIRE((input.is_open()));
    std::string line;
    while (std::getline(input, line)) {
        if (line.empty()) {
            continue;
        }
        records.emplace(nlohmann::json::parse(line).dump());
    }
    return records;
}

[[nodiscard]] auto read_canonical_records_from_directory(std::filesystem::path const& directory)
        -> std::multiset<std::string> {
    std::multiset<std::string> records;
    for (auto const& entry : std::filesystem::directory_iterator{directory}) {
        if (false == entry.is_regular_file()) {
            continue;
        }
        auto const file_records{read_canonical_records(entry.path())};
        records.insert(file_records.begin(), file_records.end());
    }
    return records;
}

[[nodiscard]] auto
extract_archives(std::string const& archives_dir, std::string const& output_dir, bool ordered)
        -> std::filesystem::path {
    std::filesystem::create_directories(output_dir);

    clp_s::JsonConstructorOption option{};
    option.output_dir = output_dir;
    option.ordered = ordered;
    option.target_ordered_chunk_size = 0;
    for (auto const& archive_path : get_archive_paths(archives_dir)) {
        // Archive splitting can leave a trailing directory archive with no tables (and thus no
        // records). Such an archive is rejected by `ArchiveReader`, so skip it here.
        auto const tables_path{archive_path / std::string{cTablesFileName}};
        if (std::filesystem::is_regular_file(tables_path)
            && 0 == std::filesystem::file_size(tables_path))
        {
            continue;
        }
        option.archive_path = clp_s::Path{
                .source = clp_s::InputSource::Filesystem,
                .path = archive_path.string()
        };
        clp_s::JsonConstructor constructor{option};
        constructor.store();
    }
    return output_dir;
}

auto require_round_trip(
        std::string const& input_file,
        std::string const& archives_dir,
        std::string const& output_dir,
        bool ordered = false
) -> void {
    auto const extracted_dir{extract_archives(archives_dir, output_dir, ordered)};
    auto const expected{read_canonical_records(input_file)};
    auto const actual{read_canonical_records_from_directory(extracted_dir)};
    REQUIRE((expected.size() == actual.size()));
    REQUIRE((expected == actual));
}

/**
 * Re-serializes the table metadata in the format described by `ArchiveWriter::store_tables`.
 *
 * @param archive_path
 * @param metadata
 */
auto write_table_metadata(std::filesystem::path const& archive_path, TableMetadata const& metadata)
        -> void {
    auto const metadata_path{archive_path / std::string{cTableMetadataFileName}};
    clp_s::FileWriter file_writer;
    file_writer.open(metadata_path.string(), clp_s::FileWriter::OpenMode::CreateForWriting);
    clp_s::ZstdCompressor compressor;
    compressor.open(file_writer);

    compressor.write_numeric_value(static_cast<uint64_t>(metadata.streams.size()));
    for (auto const& stream : metadata.streams) {
        compressor.write_numeric_value(stream.file_offset);
        compressor.write_numeric_value(stream.uncompressed_size);
    }

    compressor.write_numeric_value(static_cast<uint64_t>(metadata.separate_streams.size()));
    for (auto const& separate_stream : metadata.separate_streams) {
        compressor.write_numeric_value(separate_stream.stream_id);
        compressor.write_numeric_value(static_cast<uint64_t>(separate_stream.frames.size()));
        for (auto const& frame : separate_stream.frames) {
            compressor.write_numeric_value(frame.encoding);
        }
        for (auto const& frame : separate_stream.frames) {
            compressor.write_numeric_value(frame.inflated_size);
            compressor.write_numeric_value(frame.stored_size);
        }
    }

    compressor.write_numeric_value(static_cast<uint64_t>(metadata.schema_tables.size()));
    for (auto const& table : metadata.schema_tables) {
        compressor.write_numeric_value(table.stream_id);
        compressor.write_numeric_value(table.stream_offset);
        compressor.write_numeric_value(table.schema_id);
        compressor.write_numeric_value(table.num_messages);
    }

    compressor.close();
    file_writer.close();
}

/**
 * Opens an archive and reads its dictionaries and metadata, throwing if the archive is rejected.
 *
 * @param archive_path
 */
auto read_dictionaries_and_metadata(std::filesystem::path const& archive_path) -> void {
    clp_s::ArchiveReader archive_reader{
            clp_s::Path{.source = clp_s::InputSource::Filesystem, .path = archive_path.string()},
            clp_s::ArchiveReader::Options{}
    };
    archive_reader.read_dictionaries_and_metadata();
}

/**
 * Runs a KQL query against a freshly opened archive and returns the search-result metrics.
 * @param archive_path
 * @param query
 * @param results Returns the matching records.
 * @return The search-result metrics.
 */
[[nodiscard]] auto run_query(
        std::filesystem::path const& archive_path,
        std::string const& query,
        std::vector<clp_s::VectorOutputHandler::QueryResult>& results
) -> clp_s::search::SearchResultMetrics {
    std::istringstream query_stream{query};
    auto expr{clp_s::search::kql::parse_kql_expression(query_stream)};
    REQUIRE((nullptr != expr));

    clp_s::search::ast::OrOfAndForm standardize_pass;
    expr = standardize_pass.run(expr);
    REQUIRE((nullptr != expr));
    clp_s::search::ast::NarrowTypes narrow_pass;
    expr = narrow_pass.run(expr);
    REQUIRE((nullptr != expr));
    clp_s::search::ast::ConvertToExists convert_pass;
    expr = convert_pass.run(expr);
    REQUIRE((nullptr != expr));

    auto archive_reader{std::make_shared<clp_s::ArchiveReader>(
            clp_s::Path{.source = clp_s::InputSource::Filesystem, .path = archive_path.string()},
            clp_s::ArchiveReader::Options{}
    )};
    auto match{std::make_shared<clp_s::search::SchemaMatch>(archive_reader, true)};
    expr = match->run(expr);
    REQUIRE((nullptr != expr));

    auto output_handler{std::make_unique<clp_s::VectorOutputHandler>(results)};
    clp_s::search::Output output{match, expr, archive_reader, std::move(output_handler), false};
    REQUIRE(output.filter());
    return output.get_result_metrics();
}

/**
 * A corruption applied to the separate-column section of valid table metadata.
 */
enum class MetadataCorruption : uint8_t {
    InflatedSumMismatch,
    StoredSumMismatch,
    EmptyFrameMismatch,
    StreamIdOutOfRange,
    StreamIdsNotAscending,
    NonZeroTableOffset,
    SharedTableInSeparateStream,
    DuplicateSchemaIdInSeparateStream,
    SeparateStreamWithoutTable,
    StreamOffsetsNotAscending,
    UnknownFrameEncoding,
};
}  // namespace

TEST_CASE("clp-s-column-frames-default-threshold-writes-shared-streams", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    // The fixture is far below 1 MiB.
    auto const metadata{compress_fixture(cDefaultTestSeparateColumnMinSize, true)};
    REQUIRE(metadata.separate_streams.empty());
}

TEST_CASE("clp-s-column-frames-disabled-thresholds", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    auto const threshold{GENERATE(size_t{0}, cLargeThreshold)};
    CAPTURE(threshold);
    REQUIRE(compress_fixture(threshold, true).separate_streams.empty());
}

TEST_CASE(
        "clp-s-column-frames-size-trigger-excludes-single-column-tables",
        "[clp-s][column-frames]"
) {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    // Without log order the fixture has 2 multi-column and 2 single-column tables.
    auto const metadata{compress_fixture(1, false)};
    REQUIRE((2 == metadata.separate_streams.size()));
    require_valid_separate_streams(metadata);
}

TEST_CASE("clp-s-column-frames-log-order-column-counts-toward-trigger", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    auto const metadata{compress_fixture(1, true)};
    REQUIRE((4 == metadata.separate_streams.size()));
    REQUIRE((4 == metadata.streams.size()));
    require_valid_separate_streams(metadata);
}

TEST_CASE("clp-s-column-frames-threshold-boundary-is-inclusive", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    // Find the exact encoded size of the largest table, then show `>=` semantics at that boundary.
    auto const probe{compress_fixture(1, false)};
    REQUIRE_FALSE(probe.separate_streams.empty());
    auto const largest_size{
            probe.streams.at(probe.separate_streams.front().stream_id).uncompressed_size
    };
    CAPTURE(largest_size);
    // This test relies on the fixture's multi-column tables having distinct sizes: the first
    // separate stream holds the largest table and every other separate stream holds a strictly
    // smaller table.
    for (size_t idx{1}; idx < probe.separate_streams.size(); ++idx) {
        auto const& separate_stream{probe.separate_streams.at(idx)};
        REQUIRE((probe.streams.at(separate_stream.stream_id).uncompressed_size < largest_size));
    }
    REQUIRE((1 == compress_fixture(largest_size, false).separate_streams.size()));
    REQUIRE(compress_fixture(largest_size + 1, false).separate_streams.empty());
}

TEST_CASE("clp-s-column-frames-interleave-with-shared-streams", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    // `min_table_size == 1` closes every shared stream after one table, so each table owns a
    // stream.
    auto const metadata{compress_fixture(1, false, 1)};
    REQUIRE((metadata.schema_tables.size() == metadata.streams.size()));
    REQUIRE((4 == metadata.streams.size()));
    REQUIRE((2 == metadata.separate_streams.size()));
    REQUIRE((0 == metadata.streams.front().file_offset));
    for (size_t idx{1}; idx < metadata.streams.size(); ++idx) {
        REQUIRE((metadata.streams.at(idx - 1).file_offset < metadata.streams.at(idx).file_offset));
    }
    require_valid_separate_streams(metadata);
}

TEST_CASE("clp-s-column-frames-round-trip", "[clp-s][column-frames]") {
    auto const threshold{GENERATE(size_t{0}, size_t{1})};
    auto const record_log_order{GENERATE(true, false)};
    auto const single_file_archive{GENERATE(true, false)};
    auto const structurize_arrays{GENERATE(true, false)};
    auto const min_table_size{GENERATE(size_t{1}, cDefaultTestMinTableSize)};
    // Ordered extraction reads every table through `ArchiveReader::read_all_tables`.
    auto const ordered{GENERATE(true, false)};
    CAPTURE(threshold,
            record_log_order,
            single_file_archive,
            structurize_arrays,
            min_table_size,
            ordered);

    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    auto const input_file{get_test_input_local_path(cColumnFramesInputFile)};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    input_file,
                    std::string{cArchiveDirectory},
                    std::nullopt,
                    false,
                    single_file_archive,
                    structurize_arrays,
                    std::nullopt,
                    std::nullopt,
                    threshold,
                    min_table_size,
                    record_log_order
            )
    );
    require_round_trip(
            input_file,
            std::string{cArchiveDirectory},
            std::string{cOutputDirectory},
            ordered
    );
}

TEST_CASE("clp-s-column-frames-archive-splitting", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    auto const input_file{get_test_input_local_path(cColumnFramesInputFile)};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    input_file,
                    std::string{cArchiveDirectory},
                    std::nullopt,
                    false,
                    false,
                    false,
                    std::nullopt,
                    512,
                    1
            )
    );
    REQUIRE((1 < get_archive_paths(std::string{cArchiveDirectory}).size()));
    require_round_trip(input_file, std::string{cArchiveDirectory}, std::string{cOutputDirectory});
}

TEST_CASE("clp-s-column-frames-nested-input", "[clp-s][column-frames]") {
    auto const structurize_arrays{GENERATE(true, false)};
    CAPTURE(structurize_arrays);

    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    auto const input_file{get_test_input_local_path(cNestedInputFile)};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    input_file,
                    std::string{cArchiveDirectory},
                    std::nullopt,
                    false,
                    false,
                    structurize_arrays,
                    std::nullopt,
                    std::nullopt,
                    1
            )
    );
    auto const archive_paths{get_archive_paths(std::string{cArchiveDirectory})};
    REQUIRE((1 == archive_paths.size()));
    auto const metadata{read_table_metadata(archive_paths.front())};
    REQUIRE_FALSE(metadata.separate_streams.empty());
    require_valid_separate_streams(metadata);
    require_round_trip(input_file, std::string{cArchiveDirectory}, std::string{cOutputDirectory});
}

TEST_CASE("clp-s-column-frames-reader-rejects-invalid-metadata", "[clp-s][column-frames]") {
    auto const corruption{GENERATE(
            MetadataCorruption::InflatedSumMismatch,
            MetadataCorruption::StoredSumMismatch,
            MetadataCorruption::EmptyFrameMismatch,
            MetadataCorruption::StreamIdOutOfRange,
            MetadataCorruption::StreamIdsNotAscending,
            MetadataCorruption::NonZeroTableOffset,
            MetadataCorruption::SharedTableInSeparateStream,
            MetadataCorruption::DuplicateSchemaIdInSeparateStream,
            MetadataCorruption::SeparateStreamWithoutTable,
            MetadataCorruption::StreamOffsetsNotAscending,
            MetadataCorruption::UnknownFrameEncoding
    )};
    CAPTURE(static_cast<int>(corruption));

    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    auto const input_file{get_test_input_local_path(cColumnFramesInputFile)};
    // Disabling log order leaves the fixture with two multi-column tables (the separate-column
    // streams) and a shared stream holding the single-column tables, interleaved between them.
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    input_file,
                    std::string{cArchiveDirectory},
                    std::nullopt,
                    false,
                    false,
                    false,
                    std::nullopt,
                    std::nullopt,
                    1,
                    std::nullopt,
                    false
            )
    );
    auto const archive_paths{get_archive_paths(std::string{cArchiveDirectory})};
    REQUIRE((1 == archive_paths.size()));
    auto const& archive_path{archive_paths.front()};
    auto metadata{read_table_metadata(archive_path)};
    REQUIRE((2 == metadata.separate_streams.size()));
    REQUIRE((2 <= metadata.separate_streams.at(0).frames.size()));

    // Sanity check: re-serializing unmodified metadata must not change how the archive reads. This
    // ensures the corruption cases below fail because of the corruption rather than the serializer.
    write_table_metadata(archive_path, metadata);
    REQUIRE_NOTHROW(read_dictionaries_and_metadata(archive_path));

    auto& separate_stream{metadata.separate_streams.at(0)};
    auto const is_separate_stream = [&](uint64_t stream_id) {
        return std::ranges::any_of(metadata.separate_streams, [&](auto const& candidate) {
            return candidate.stream_id == stream_id;
        });
    };
    switch (corruption) {
        case MetadataCorruption::InflatedSumMismatch:
            REQUIRE((0 < separate_stream.frames.at(0).inflated_size));
            ++separate_stream.frames.at(0).inflated_size;
            break;
        case MetadataCorruption::StoredSumMismatch:
            REQUIRE((0 < separate_stream.frames.at(0).stored_size));
            REQUIRE((separate_stream.stream_id + 1 < metadata.streams.size()));
            ++separate_stream.frames.at(0).stored_size;
            break;
        case MetadataCorruption::EmptyFrameMismatch: {
            REQUIRE((0 < separate_stream.frames.at(0).inflated_size));
            REQUIRE((0 != separate_stream.frames.at(0).stored_size));
            auto const removed_inflated_size{separate_stream.frames.at(0).inflated_size};
            separate_stream.frames.at(0).inflated_size = 0;
            separate_stream.frames.at(1).inflated_size += removed_inflated_size;
            break;
        }
        case MetadataCorruption::StreamIdOutOfRange:
            separate_stream.stream_id = metadata.streams.size();
            break;
        case MetadataCorruption::StreamIdsNotAscending:
            REQUIRE((2 == metadata.separate_streams.size()));
            std::swap(metadata.separate_streams.at(0), metadata.separate_streams.at(1));
            break;
        case MetadataCorruption::NonZeroTableOffset: {
            auto const table_it{
                    std::ranges::find_if(metadata.schema_tables, [&](auto const& table) {
                        return table.stream_id == separate_stream.stream_id;
                    })
            };
            REQUIRE((metadata.schema_tables.end() != table_it));
            table_it->stream_offset = 1;
            break;
        }
        case MetadataCorruption::SharedTableInSeparateStream: {
            auto const table_it{
                    std::ranges::find_if(metadata.schema_tables, [&](auto const& table) {
                        return false == is_separate_stream(table.stream_id)
                               && 0 == table.stream_offset;
                    })
            };
            REQUIRE((metadata.schema_tables.end() != table_it));
            table_it->stream_id = separate_stream.stream_id;
            break;
        }
        case MetadataCorruption::DuplicateSchemaIdInSeparateStream: {
            // Duplicate a table in the first separate-column stream so that two tables share a
            // schema ID. A check run over the schema-ID-keyed metadata map would miss this.
            auto const duplicate_it{
                    std::ranges::find_if(metadata.schema_tables, [&](auto const& table) {
                        return table.stream_id == separate_stream.stream_id;
                    })
            };
            REQUIRE((metadata.schema_tables.end() != duplicate_it));
            metadata.schema_tables.emplace_back(*duplicate_it);
            break;
        }
        case MetadataCorruption::SeparateStreamWithoutTable: {
            auto const& separate_stream_to_empty{metadata.separate_streams.at(1)};
            auto const table_it{
                    std::ranges::find_if(metadata.schema_tables, [&](auto const& table) {
                        return table.stream_id == separate_stream_to_empty.stream_id;
                    })
            };
            REQUIRE((metadata.schema_tables.end() != table_it));
            // Move the table to the end of a shared stream so it stays in ascending offset order
            // and within the stream's bounds, leaving the separate-column stream with no table.
            size_t shared_stream_id{0};
            while (is_separate_stream(shared_stream_id)) {
                ++shared_stream_id;
            }
            REQUIRE((shared_stream_id < metadata.streams.size()));
            table_it->stream_id = shared_stream_id;
            table_it->stream_offset = metadata.streams.at(shared_stream_id).uncompressed_size;
            break;
        }
        case MetadataCorruption::StreamOffsetsNotAscending: {
            // The first stream begins at file offset zero, so raise it above the next stream
            // instead of lowering the next stream below zero. This makes the next stream appear to
            // start before the current one.
            auto const stream_id{separate_stream.stream_id};
            REQUIRE((stream_id + 1 < metadata.streams.size()));
            metadata.streams.at(stream_id).file_offset
                    = metadata.streams.at(stream_id + 1).file_offset + 1;
            break;
        }
        case MetadataCorruption::UnknownFrameEncoding:
            separate_stream.frames.at(0).encoding = 1;
            break;
    }

    write_table_metadata(archive_path, metadata);
    REQUIRE_THROWS_AS(
            read_dictionaries_and_metadata(archive_path),
            clp_s::ArchiveReader::OperationFailed
    );
}

TEST_CASE("clp-s-column-frames-search-decompresses-only-needed-columns", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{{std::string{cArchiveDirectory}}};
    // Without log order the fixture has two separate-column tables: `message`/`value` (200
    // records) and `a`/`b`/`idx` (2 records).
    auto const metadata{compress_fixture(1, false)};
    auto const archive_paths{get_archive_paths(std::string{cArchiveDirectory})};
    REQUIRE((1 == archive_paths.size()));

    std::set<uint64_t> separate_stream_ids;
    for (auto const& separate_stream : metadata.separate_streams) {
        separate_stream_ids.insert(separate_stream.stream_id);
    }
    uint64_t max_num_messages{0};
    uint64_t scanned_stream_id{0};
    for (auto const& table : metadata.schema_tables) {
        if (separate_stream_ids.contains(table.stream_id) && table.num_messages > max_num_messages)
        {
            max_num_messages = table.num_messages;
            scanned_stream_id = table.stream_id;
        }
    }
    size_t total_columns{0};
    for (auto const& separate_stream : metadata.separate_streams) {
        if (separate_stream.stream_id == scanned_stream_id) {
            total_columns = separate_stream.frames.size();
        }
    }
    REQUIRE((2 == total_columns));

    // A numeric filter only needs the filtered column, and a non-matching query never initializes
    // the serializer.
    std::vector<clp_s::VectorOutputHandler::QueryResult> results;
    auto const no_match_metrics{run_query(archive_paths.front(), R"aa(value: -1)aa", results)};
    REQUIRE(results.empty());
    REQUIRE((1 == no_match_metrics.num_columns_decompressed));
    REQUIRE((no_match_metrics.num_columns_decompressed < total_columns));
    REQUIRE((0 < no_match_metrics.num_bytes_decompressed));

    // A matching query marshals a record, which requires every projected column.
    results.clear();
    auto const match_metrics{run_query(archive_paths.front(), R"aa(value: 1000)aa", results)};
    REQUIRE((1 == results.size()));
    REQUIRE((total_columns == match_metrics.num_columns_decompressed));
}
