#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <memory>
#include <optional>
#include <sstream>
#include <string>
#include <string_view>
#include <tuple>
#include <utility>
#include <variant>
#include <vector>

#include <catch2/catch_message.hpp>
#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>
#include <nlohmann/json.hpp>

#include <clp_s/ArchiveReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/InputConfig.hpp>
#include <clp_s/JsonConstructor.hpp>
#include <clp_s/OutputHandlerImpl.hpp>
#include <clp_s/SchemaReader.hpp>
#include <clp_s/search/ast/ConvertToExists.hpp>
#include <clp_s/search/ast/NarrowTypes.hpp>
#include <clp_s/search/ast/OrOfAndForm.hpp>
#include <clp_s/search/kql/kql.hpp>
#include <clp_s/search/Output.hpp>
#include <clp_s/search/SchemaMatch.hpp>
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
constexpr size_t cLargeThreshold{1'000'000'000ULL};

struct SeparateColumnStream {
    uint64_t stream_id{};
    uint64_t num_columns{};
};

struct SchemaTable {
    uint64_t stream_id{};
    uint64_t stream_offset{};
    uint64_t num_messages{};
};

struct TableMetadata {
    std::vector<uint64_t> stream_offsets;
    std::vector<SeparateColumnStream> separate_streams;
    std::vector<SchemaTable> schema_tables;
};

[[nodiscard]] auto get_test_input_local_path() -> std::string {
    std::filesystem::path const current_file_path{__FILE__};
    auto const tests_dir{current_file_path.parent_path()};
    return (tests_dir / cInputFileDirectory / cColumnFramesInputFile).string();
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
    auto const metadata_path{archive_path / cTableMetadataFileName};
    clp_s::ZstdDecompressor decompressor;
    REQUIRE((clp_s::ErrorCodeSuccess == decompressor.open(metadata_path.string())));

    TableMetadata metadata;
    auto const num_streams{read_numeric_value<uint64_t>(decompressor)};
    for (uint64_t stream_idx{0}; stream_idx < num_streams; ++stream_idx) {
        metadata.stream_offsets.push_back(read_numeric_value<uint64_t>(decompressor));
        std::ignore = read_numeric_value<uint64_t>(decompressor);  // Uncompressed size.
    }

    auto const num_separate_streams{read_numeric_value<uint64_t>(decompressor)};
    for (uint64_t stream_idx{0}; stream_idx < num_separate_streams; ++stream_idx) {
        auto const stream_id{read_numeric_value<uint64_t>(decompressor)};
        auto const num_columns{read_numeric_value<uint64_t>(decompressor)};
        for (uint64_t column_idx{0}; column_idx < num_columns; ++column_idx) {
            std::ignore = read_numeric_value<uint8_t>(decompressor);  // Frame encoding.
        }
        for (uint64_t column_idx{0}; column_idx < num_columns; ++column_idx) {
            std::ignore = read_numeric_value<uint64_t>(decompressor);  // Inflated size.
            std::ignore = read_numeric_value<uint64_t>(decompressor);  // Stored size.
        }
        metadata.separate_streams.emplace_back(
                SeparateColumnStream{.stream_id = stream_id, .num_columns = num_columns}
        );
    }

    auto const num_schema_tables{read_numeric_value<uint64_t>(decompressor)};
    for (uint64_t table_idx{0}; table_idx < num_schema_tables; ++table_idx) {
        auto const stream_id{read_numeric_value<uint64_t>(decompressor)};
        auto const stream_offset{read_numeric_value<uint64_t>(decompressor)};
        std::ignore = read_numeric_value<int32_t>(decompressor);  // Schema ID.
        auto const num_messages{read_numeric_value<uint64_t>(decompressor)};
        metadata.schema_tables.emplace_back(
                SchemaTable{
                        .stream_id = stream_id,
                        .stream_offset = stream_offset,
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
    auto const stats{compress_archive(
            get_test_input_local_path(),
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

[[nodiscard]] auto read_canonical_records(std::filesystem::path const& path)
        -> std::vector<std::string> {
    std::vector<std::string> records;
    std::ifstream input{path};
    REQUIRE((input.is_open()));
    std::string line;
    while (std::getline(input, line)) {
        if (false == line.empty()) {
            records.emplace_back(nlohmann::json::parse(line).dump());
        }
    }
    return records;
}

auto extract_archives(bool ordered) -> void {
    std::filesystem::create_directories(cOutputDirectory);
    clp_s::JsonConstructorOption option{};
    option.output_dir = cOutputDirectory;
    option.ordered = ordered;
    option.target_ordered_chunk_size = 0;
    for (auto const& archive_path : get_archive_paths(std::string{cArchiveDirectory})) {
        // Archive splitting can leave a trailing directory archive with no tables (and thus no
        // records). Such an archive is rejected by `ArchiveReader`, so skip it here.
        auto const tables_path{archive_path / cTablesFileName};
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
}

auto require_round_trip(bool ordered = false) -> void {
    extract_archives(ordered);
    auto expected{read_canonical_records(get_test_input_local_path())};
    std::vector<std::string> actual;
    size_t num_output_files{0};
    for (auto const& entry : std::filesystem::directory_iterator{cOutputDirectory}) {
        if (false == entry.is_regular_file()) {
            continue;
        }
        ++num_output_files;
        auto const records{read_canonical_records(entry.path())};
        actual.insert(actual.end(), records.begin(), records.end());
    }
    if (ordered) {
        // Ordered tests use one archive and disable chunking, so file order is unambiguous.
        REQUIRE((1 == num_output_files));
    } else {
        std::ranges::sort(expected);
        std::ranges::sort(actual);
    }
    REQUIRE((expected == actual));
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
}  // namespace

TEST_CASE("clp-s-column-frames-disabled-thresholds", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{{std::string{cArchiveDirectory}}};
    auto const threshold{GENERATE(size_t{0}, cLargeThreshold)};
    CAPTURE(threshold);
    REQUIRE(compress_fixture(threshold, true).separate_streams.empty());
}

TEST_CASE("clp-s-column-frames-size-and-column-count-trigger", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{{std::string{cArchiveDirectory}}};
    auto const record_log_order{GENERATE(false, true)};
    CAPTURE(record_log_order);
    auto const metadata{compress_fixture(1, record_log_order)};
    // Recording log order adds a column, making even the single-field tables eligible.
    REQUIRE(((record_log_order ? size_t{4} : size_t{2}) == metadata.separate_streams.size()));
    for (auto const& stream : metadata.separate_streams) {
        REQUIRE((2 <= stream.num_columns));
    }
}

TEST_CASE("clp-s-column-frames-interleave-with-shared-streams", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{{std::string{cArchiveDirectory}}};
    auto const min_table_size{GENERATE(size_t{1}, cDefaultTestMinTableSize)};
    CAPTURE(min_table_size);
    auto const metadata{compress_fixture(1, false, min_table_size)};
    auto const num_streams{size_t{1} == min_table_size ? size_t{4} : size_t{3}};
    REQUIRE((num_streams == metadata.stream_offsets.size()));
    REQUIRE((0 == metadata.stream_offsets.front()));
    for (size_t idx{1}; idx < num_streams; ++idx) {
        REQUIRE((metadata.stream_offsets.at(idx - 1) < metadata.stream_offsets.at(idx)));
    }

    // Encoded-size order: message/value, only, other, idx/a/b. The middle two tables
    // share a stream unless the minimum table size forces them into individual streams.
    REQUIRE((4 == metadata.schema_tables.size()));
    REQUIRE((8 == metadata.schema_tables.at(0).num_messages));
    REQUIRE((7 == metadata.schema_tables.at(1).num_messages));
    REQUIRE((4 == metadata.schema_tables.at(2).num_messages));
    REQUIRE((1 == metadata.schema_tables.at(3).num_messages));
    REQUIRE((0 == metadata.schema_tables.at(0).stream_id));
    REQUIRE((1 == metadata.schema_tables.at(1).stream_id));
    REQUIRE((num_streams - 2 == metadata.schema_tables.at(2).stream_id));
    REQUIRE((num_streams - 1 == metadata.schema_tables.at(3).stream_id));
    REQUIRE((0 == metadata.schema_tables.front().stream_offset));
    REQUIRE((0 == metadata.schema_tables.back().stream_offset));
    REQUIRE((2 == metadata.separate_streams.size()));
    REQUIRE((0 == metadata.separate_streams.front().stream_id));
    REQUIRE((num_streams - 1 == metadata.separate_streams.back().stream_id));
}

TEST_CASE("clp-s-column-frames-round-trip", "[clp-s][column-frames]") {
    auto const ordered{GENERATE(false, true)};
    CAPTURE(ordered);
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    // Unordered extraction switches between shared and separate streams without log order.
    // Ordered extraction records log order and reads all tables through `read_all_tables`.
    std::ignore = compress_fixture(1, ordered);
    require_round_trip(ordered);
}

TEST_CASE("clp-s-column-frames-archive-splitting", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{
            {std::string{cArchiveDirectory}, std::string{cOutputDirectory}}
    };
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(),
                    std::string{cArchiveDirectory},
                    std::nullopt,
                    false,
                    false,
                    false,
                    std::nullopt,
                    1,
                    1
            )
    );
    REQUIRE((1 < get_archive_paths(std::string{cArchiveDirectory}).size()));
    require_round_trip();
}

TEST_CASE("clp-s-column-frames-search-decompresses-only-needed-columns", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{{std::string{cArchiveDirectory}}};
    // Without log order, the largest table has message/value (8 records); the other
    // separate-column table has idx/a/b (1 record).
    auto const metadata{compress_fixture(1, false)};
    REQUIRE((2 == metadata.separate_streams.size()));
    auto const total_columns{metadata.separate_streams.front().num_columns};
    REQUIRE((2 == total_columns));
    auto const archive_paths{get_archive_paths(std::string{cArchiveDirectory})};
    REQUIRE((1 == archive_paths.size()));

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

TEST_CASE("clp-s-column-frames-load-columns-by-node-id", "[clp-s][column-frames]") {
    TestOutputCleaner const test_cleanup{{std::string{cArchiveDirectory}}};
    // Without log order, the message/value table is the only multi-record separate-column table.
    std::ignore = compress_fixture(1, false);
    auto const archive_paths{get_archive_paths(std::string{cArchiveDirectory})};
    REQUIRE((1 == archive_paths.size()));

    clp_s::ArchiveReader archive_reader{
            clp_s::Path{
                    .source = clp_s::InputSource::Filesystem,
                    .path = archive_paths.front().string()
            },
            clp_s::ArchiveReader::Options{}
    };
    REQUIRE_FALSE(archive_reader.read_metadata().has_error());
    archive_reader.open_packed_streams();

    auto const schema_tree{archive_reader.get_schema_tree()};
    auto const get_node_id = [&](std::string_view key) -> clp_s::mpt_node_id_t {
        auto const& nodes{schema_tree->get_nodes()};
        auto const it{std::ranges::find_if(nodes, [&](auto const& node) -> bool {
            return key == node.get_key_name();
        })};
        REQUIRE((nodes.end() != it));
        return it->get_id();
    };
    auto const value_node_id{get_node_id("value")};
    auto const only_node_id{get_node_id("only")};

    clp_s::SchemaReader* reader{nullptr};
    for (auto const schema_id : archive_reader.get_schema_ids()) {
        auto& candidate{archive_reader.read_schema_table(schema_id, false, true)};
        if (nullptr != candidate.get_unloaded_ordered_column(value_node_id)) {
            reader = &candidate;
            break;
        }
    }
    REQUIRE((nullptr != reader));
    REQUIRE((nullptr == reader->get_unloaded_ordered_column(only_node_id)));
    REQUIRE((0 == reader->get_num_columns_decompressed()));

    // Node IDs without a column in this table are ignored.
    reader->ensure_columns_loaded(std::array{only_node_id});
    REQUIRE((0 == reader->get_num_columns_decompressed()));

    // Only the requested column is decompressed, and requesting it again is a no-op.
    reader->ensure_columns_loaded(std::array{value_node_id});
    REQUIRE((1 == reader->get_num_columns_decompressed()));
    auto* const value_reader{reader->get_unloaded_ordered_column(value_node_id)};
    REQUIRE((1000 == std::get<int64_t>(value_reader->extract_value(0))));
    reader->ensure_columns_loaded(std::array{value_node_id});
    REQUIRE((1 == reader->get_num_columns_decompressed()));

    // Initializing the serializer loads the remaining column it reads.
    reader->initialize_serializer();
    REQUIRE((2 == reader->get_num_columns_decompressed()));
    REQUIRE(
            (nlohmann::json::parse(R"({"message": "message value 0", "value": 1000})")
             == nlohmann::json::parse(reader->generate_json_string(0)))
    );
}
