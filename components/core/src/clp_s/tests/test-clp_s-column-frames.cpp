#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <catch2/catch_message.hpp>
#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>

#include <clp_s/ErrorCode.hpp>
#include <clp_s/SingleFileArchiveDefs.hpp>
#include <clp_s/ZstdDecompressor.hpp>

#include "clp_s_test_utils.hpp"
#include "TestOutputCleaner.hpp"

namespace {
constexpr std::string_view cArchiveDirectory{"test-column-frames-archive"};
constexpr std::string_view cOutputDirectory{"test-column-frames-out"};
constexpr std::string_view cInputFileDirectory{"test_log_files"};
constexpr std::string_view cTableMetadataFileName{"table_metadata"};
constexpr std::string_view cColumnFramesInputFile{"test_column_frames.jsonl"};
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
