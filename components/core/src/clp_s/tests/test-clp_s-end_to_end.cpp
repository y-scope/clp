#include <sys/wait.h>

#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <filesystem>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <catch2/catch_message.hpp>
#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>
#include <fmt/format.h>

#include <clp_s/Defs.hpp>

#include "../src/clp_s/archive_constants.hpp"
#include "../src/clp_s/ArchiveReader.hpp"
#include "../src/clp_s/InputConfig.hpp"
#include "../src/clp_s/JsonConstructor.hpp"
#include "../src/clp_s/SchemaTree.hpp"
#include "../src/clp_s/SingleFileArchiveDefs.hpp"
#include "clp_s_test_utils.hpp"
#include "TestOutputCleaner.hpp"

constexpr std::string_view cTestEndToEndArchiveDirectory{"test-end-to-end-archive"};
constexpr std::string_view cTestEndToEndOutputDirectory{"test-end-to-end-out"};
constexpr std::string_view cTestEndToEndOutputSortedJson{"test-end-to-end_sorted.jsonl"};
constexpr std::string_view cTestEndToEndInputFileDirectory{"test_log_files"};
constexpr std::string_view cTestEndToEndInputFile{"test_no_floats_sorted.jsonl"};
constexpr std::string_view cTestEndToEndExpectedOutputSortedFile{
        "test-end-to-end_expected_output_sorted.jsonl"
};
constexpr std::string_view cTestEndToEndValidFormattedFloatInputFile{
        "test_valid_formatted_float.jsonl"
};
constexpr std::string_view cTestEndToEndInvalidFormattedFloatInputFile{
        "test_invalid_formatted_float.jsonl"
};
constexpr std::string_view cTestEndToEndTimestampInputFile{"test_timestamp.jsonl"};
constexpr std::string_view cTestEndToEndEmptyContainersInputFile{"test_empty_containers.jsonl"};
constexpr std::string_view cTestEndToEndTextInArraysInputFile{"test_text_in_arrays.jsonl"};
constexpr std::string_view cTestEndToEndNestedParentRulesInputFile{
        "test_clpp_nested_parent_rules.jsonl"
};
constexpr std::string_view cTestEndToEndNestedParentRulesSpecFile{
        "test_clpp_nested_parent_rules_spec.txt"
};

namespace {
auto get_test_input_path_relative_to_tests_dir(std::string_view const test_input_path)
        -> std::filesystem::path;
auto get_test_input_local_path(std::string_view const test_input_path) -> std::string;
auto extract() -> std::filesystem::path;
void compare(std::filesystem::path const& extracted_json_path);
void compare_with_input(
        std::string const& input_file_path,
        std::filesystem::path const& extracted_json_path
);
void literallyCompare(
        std::filesystem::path const& expected_output_json_path,
        std::filesystem::path const& extracted_json_path
);
void check_all_leaf_nodes_match_types(std::set<clp_s::NodeType> const& types);

/**
 * Requires that every archive's schema tree represents each occurrence of the nested `memory`
 * parent rule as a single scope shared by its `used` and `total` child rules. The fixture has two
 * `memory` occurrences in one message, so the `memory` node must be counted exactly as often as
 * each child rule (twice), rather than once per child-rule subtree.
 */
auto check_nested_parent_rule_schema() -> void;

/**
 * Requires that every archive in the test archive directory contains a `StructurizedText` node
 * nested under a `StructurizedArray` node.
 */
auto check_structurized_text_nested_in_structurized_array() -> void;

/**
 * Compresses a test input file, validates the archive header, and extracts the archive.
 * @param input_file The input file's name within `test_log_files`.
 * @param flavour The flavour to compress with.
 * @param structurize_arrays
 * @param single_file_archive
 * @param separate_column_min_size The separate-column-frame threshold, or the default threshold if
 * empty.
 * @return The path of the extracted JSON file.
 */
auto compress_and_extract(
        std::string_view input_file,
        clp_s::ClpFlavour flavour,
        bool structurize_arrays,
        bool single_file_archive,
        std::optional<size_t> separate_column_min_size
) -> std::filesystem::path;

/**
 * Validates the header of every archive in the test archive directory.
 * @param expected_flavour The flavour each archive is expected to report.
 */
auto validate_archive_header(clp_s::ClpFlavour expected_flavour = clp_s::ClpFlavour::Clps) -> void;

auto get_test_input_path_relative_to_tests_dir(std::string_view const test_input_path)
        -> std::filesystem::path {
    return std::filesystem::path{cTestEndToEndInputFileDirectory} / test_input_path;
}

auto get_test_input_local_path(std::string_view const test_input_path) -> std::string {
    std::filesystem::path const current_file_path{__FILE__};
    auto const tests_dir{current_file_path.parent_path()};
    return (tests_dir / get_test_input_path_relative_to_tests_dir(test_input_path)).string();
}

void check_all_leaf_nodes_match_types(std::set<clp_s::NodeType> const& types) {
    for (auto const& entry : std::filesystem::directory_iterator(cTestEndToEndArchiveDirectory)) {
        clp_s::ArchiveReader const archive_reader{
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = entry.path().string()
                },
                clp_s::ArchiveReader::Options{}
        };
        auto const schema_tree{archive_reader.get_schema_tree()};
        REQUIRE(nullptr != schema_tree);
        auto const root{schema_tree->get_object_subtree_node_id_for_namespace(
                clp_s::constants::cDefaultNamespace
        )};
        REQUIRE(-1 != root);
        std::vector<int32_t> node_id_stack = {root};
        while (false == node_id_stack.empty()) {
            auto const cur_node_id{node_id_stack.back()};
            node_id_stack.pop_back();
            auto const& cur_node{schema_tree->get_node(cur_node_id)};

            if (false == cur_node.get_children_ids().empty()) {
                for (auto const child_id : cur_node.get_children_ids()) {
                    node_id_stack.emplace_back(child_id);
                }
                continue;
            }
            REQUIRE(0 != types.count(cur_node.get_type()));
        }
    }
}

auto check_nested_parent_rule_schema() -> void {
    for (auto const& entry : std::filesystem::directory_iterator(cTestEndToEndArchiveDirectory)) {
        clp_s::ArchiveReader const archive_reader{
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = entry.path().string()
                },
                clp_s::ArchiveReader::Options{}
        };
        auto const schema_tree{archive_reader.get_schema_tree()};
        REQUIRE(nullptr != schema_tree);
        std::optional<uint32_t> memory_count;
        std::optional<uint32_t> used_count;
        std::optional<uint32_t> total_count;
        for (auto const& node : schema_tree->get_nodes()) {
            if (clp_s::NodeType::ParentRule != node.get_type()) {
                continue;
            }
            auto const key_name{node.get_key_name()};
            if ("memory" == key_name) {
                REQUIRE(false == memory_count.has_value());
                memory_count = node.get_count();
                std::set<std::string> child_names;
                for (auto const child_id : node.get_children_ids()) {
                    child_names.emplace(schema_tree->get_node(child_id).get_key_name());
                }
                REQUIRE(std::set<std::string>{"used", "total"} == child_names);
            } else if ("used" == key_name) {
                REQUIRE(false == used_count.has_value());
                used_count = node.get_count();
            } else if ("total" == key_name) {
                REQUIRE(false == total_count.has_value());
                total_count = node.get_count();
            }
        }
        REQUIRE(memory_count.has_value());
        REQUIRE(used_count.has_value());
        REQUIRE(total_count.has_value());
        REQUIRE(std::optional<uint32_t>{2} == memory_count);
        REQUIRE(memory_count == used_count);
        REQUIRE(memory_count == total_count);
    }
}

auto check_structurized_text_nested_in_structurized_array() -> void {
    for (auto const& entry : std::filesystem::directory_iterator(cTestEndToEndArchiveDirectory)) {
        clp_s::ArchiveReader archive_reader{
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = entry.path().string()
                },
                clp_s::ArchiveReader::Options{}
        };
        auto const schema_tree{archive_reader.get_schema_tree()};
        REQUIRE(nullptr != schema_tree);
        auto const root{schema_tree->get_object_subtree_node_id_for_namespace(
                clp_s::constants::cDefaultNamespace
        )};
        REQUIRE(clp_s::constants::cRootNodeId != root);
        bool found{false};
        std::vector<std::pair<int32_t, bool>> node_id_stack{{root, false}};
        while (false == node_id_stack.empty()) {
            auto const [cur_node_id, under_structurized_array]{node_id_stack.back()};
            node_id_stack.pop_back();
            auto const& cur_node{schema_tree->get_node(cur_node_id)};
            bool const cur_under_structurized_array{
                    under_structurized_array
                    || clp_s::NodeType::StructurizedArray == cur_node.get_type()
            };
            if (cur_under_structurized_array
                && clp_s::NodeType::StructurizedText == cur_node.get_type())
            {
                found = true;
                break;
            }
            for (auto const child_id : cur_node.get_children_ids()) {
                node_id_stack.emplace_back(child_id, cur_under_structurized_array);
            }
        }
        REQUIRE(found);
    }
}

auto compress_and_extract(
        std::string_view input_file,
        clp_s::ClpFlavour flavour,
        bool structurize_arrays,
        bool single_file_archive,
        std::optional<size_t> separate_column_min_size
) -> std::filesystem::path {
    auto const parsing_spec_path{
            clp_s::ClpFlavour::Clpp == flavour
                    ? std::make_optional(get_heuristic_parsing_spec_path())
                    : std::nullopt
    };
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(input_file),
                    std::string{cTestEndToEndArchiveDirectory},
                    std::nullopt,
                    false,
                    single_file_archive,
                    structurize_arrays,
                    parsing_spec_path,
                    std::nullopt,
                    separate_column_min_size
            )
    );
    validate_archive_header(flavour);
    return extract();
}

auto validate_archive_header(clp_s::ClpFlavour expected_flavour) -> void {
    for (auto const& entry : std::filesystem::directory_iterator(cTestEndToEndArchiveDirectory)) {
        clp_s::ArchiveReader const archive_reader{
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = entry.path().string()
                },
                clp_s::ArchiveReader::Options{}
        };
        REQUIRE(expected_flavour == archive_reader.flavour());
        auto const& archive_header{archive_reader.get_header()};
        REQUIRE(clp_s::cArchiveVersion == archive_header.version);
        auto const [major_version, minor_version, patch_version]
                = clp_s::decompose_archive_version(archive_header.version);
        REQUIRE(clp_s::cArchiveMajorVersion == major_version);
        REQUIRE(clp_s::cArchiveMinorVersion == minor_version);
        REQUIRE(clp_s::cArchivePatchVersion == patch_version);
        REQUIRE(archive_header.compressed_size > 0);
        REQUIRE(archive_header.uncompressed_size > 0);
        REQUIRE(0 == archive_header.padding);
        constexpr auto cReservedPaddingLength{
                sizeof(archive_header.reserved_padding) / sizeof(archive_header.reserved_padding[0])
        };
        for (size_t i{0}; i < cReservedPaddingLength; ++i) {
            REQUIRE(0ULL == archive_header.reserved_padding[i]);
        }

        std::vector<std::string_view> expected_sections;
        expected_sections.emplace_back(clp_s::constants::cArchiveSchemaTreeFile);
        expected_sections.emplace_back(clp_s::constants::cArchiveSchemaMapFile);
        expected_sections.emplace_back(clp_s::constants::cArchiveTableMetadataFile);
        if (clp_s::ClpFlavour::Clpp == expected_flavour) {
            expected_sections.emplace_back(clp_s::constants::cArchiveParsingSpecFile);
        }
        expected_sections.emplace_back(clp_s::constants::cArchiveVarDictFile);
        expected_sections.emplace_back(clp_s::constants::cArchiveLogDictFile);
        expected_sections.emplace_back(clp_s::constants::cArchiveArrayDictFile);
        if (clp_s::ClpFlavour::Clpp == expected_flavour) {
            expected_sections.emplace_back(clp_s::constants::cArchiveParentRuleShapesFile);
            expected_sections.emplace_back(clp_s::constants::cArchiveLogShapeStatsFile);
        }
        expected_sections.emplace_back(clp_s::constants::cArchiveTablesFile);
        REQUIRE(expected_sections == archive_reader.get_sections());
    }
}

auto extract() -> std::filesystem::path {
    constexpr auto cDefaultOrdered = false;
    constexpr auto cDefaultTargetOrderedChunkSize = 0;

    std::filesystem::create_directory(cTestEndToEndOutputDirectory);
    REQUIRE(std::filesystem::is_directory(cTestEndToEndOutputDirectory));

    clp_s::JsonConstructorOption constructor_option{};
    constructor_option.output_dir = cTestEndToEndOutputDirectory;
    constructor_option.ordered = cDefaultOrdered;
    constructor_option.target_ordered_chunk_size = cDefaultTargetOrderedChunkSize;
    for (auto const& entry : std::filesystem::directory_iterator(cTestEndToEndArchiveDirectory)) {
        constructor_option.archive_path = clp_s::Path{
                .source{clp_s::InputSource::Filesystem},
                .path{entry.path().string()}
        };
        clp_s::JsonConstructor constructor{constructor_option};
        constructor.store();
    }
    std::filesystem::path extracted_json_path{cTestEndToEndOutputDirectory};
    extracted_json_path /= "original";
    REQUIRE(std::filesystem::exists(extracted_json_path));
    return extracted_json_path;
}

// Silence the checks below since our use of `std::system` is safe in the context of testing.
// NOLINTBEGIN(cert-env33-c,concurrency-mt-unsafe)
void compare(std::filesystem::path const& extracted_json_path) {
    int result{std::system("command -v jq >/dev/null 2>&1")};
    REQUIRE((0 == result));
    auto command = fmt::format(
            "jq --sort-keys --compact-output '.' {} | sort > {}",
            extracted_json_path.string(),
            cTestEndToEndOutputSortedJson
    );
    result = std::system(command.c_str());
    REQUIRE((0 == result));

    REQUIRE((false == std::filesystem::is_empty(cTestEndToEndOutputSortedJson)));

    result = std::system("command -v diff >/dev/null 2>&1");
    REQUIRE((0 == result));
    command = fmt::format(
            "diff --unified {} {}  > /dev/null",
            cTestEndToEndOutputSortedJson,
            get_test_input_local_path(cTestEndToEndInputFile)
    );
    result = std::system(command.c_str());
    REQUIRE((true == WIFEXITED(result)));
    REQUIRE((0 == WEXITSTATUS(result)));
}

void literallyCompare(
        std::filesystem::path const& expected_output_json_path,
        std::filesystem::path const& extracted_json_path
) {
    auto command = fmt::format(
            "cat {} | awk 'NF' | tr -d ' ' | sort > {}",
            expected_output_json_path.string(),
            cTestEndToEndExpectedOutputSortedFile
    );
    auto result = std::system(command.c_str());
    REQUIRE((0 == result));
    REQUIRE((false == std::filesystem::is_empty(cTestEndToEndExpectedOutputSortedFile)));

    command = fmt::format(
            "cat {} | awk 'NF' | tr -d ' ' | sort > {}",
            extracted_json_path.string(),
            cTestEndToEndOutputSortedJson
    );
    result = std::system(command.c_str());
    REQUIRE((0 == result));
    REQUIRE((false == std::filesystem::is_empty(cTestEndToEndOutputSortedJson)));

    result = std::system("command -v diff >/dev/null 2>&1");
    REQUIRE((0 == result));
    command = fmt::format(
            "diff --unified {} {}  > /dev/null",
            cTestEndToEndExpectedOutputSortedFile,
            cTestEndToEndOutputSortedJson
    );
    result = std::system(command.c_str());
    REQUIRE((true == WIFEXITED(result)));
    REQUIRE((0 == WEXITSTATUS(result)));
}

void compare_with_input(
        std::string const& input_file_path,
        std::filesystem::path const& extracted_json_path
) {
    int result{std::system("command -v jq >/dev/null 2>&1")};
    REQUIRE((0 == result));
    result = std::system("command -v diff >/dev/null 2>&1");
    REQUIRE((0 == result));

    // Canonicalize both sides identically: sorted keys, one compact object per line, lines sorted.
    // `--slurp` makes `jq` parse the whole file before emitting anything, so a malformed record
    // fails the command instead of silently truncating its output.
    constexpr std::string_view cCanonicalizeCommandFormat{
            "jq --sort-keys --compact-output --slurp 'sort | .[]' '{}' > '{}'"
    };
    auto command = fmt::format(
            cCanonicalizeCommandFormat,
            input_file_path,
            cTestEndToEndExpectedOutputSortedFile
    );
    result = std::system(command.c_str());
    REQUIRE((0 == result));
    REQUIRE_FALSE(std::filesystem::is_empty(cTestEndToEndExpectedOutputSortedFile));

    command = fmt::format(
            cCanonicalizeCommandFormat,
            extracted_json_path.string(),
            cTestEndToEndOutputSortedJson
    );
    result = std::system(command.c_str());
    REQUIRE((0 == result));
    REQUIRE_FALSE(std::filesystem::is_empty(cTestEndToEndOutputSortedJson));

    command = fmt::format(
            "diff --unified '{}' '{}' > /dev/null",
            cTestEndToEndExpectedOutputSortedFile,
            cTestEndToEndOutputSortedJson
    );
    result = std::system(command.c_str());
    REQUIRE((true == WIFEXITED(result)));
    REQUIRE((0 == WEXITSTATUS(result)));
}

// NOLINTEND(cert-env33-c,concurrency-mt-unsafe)
}  // namespace

TEST_CASE("clp-s-compress-extract-no-floats", "[clp-s][end-to-end]") {
    auto const flavour{GENERATE(clp_s::ClpFlavour::Clps, clp_s::ClpFlavour::Clpp)};
    auto const structurize_arrays{GENERATE(true, false)};
    auto const single_file_archive{GENERATE(true, false)};
    auto const separate_column_min_size{
            GENERATE(std::optional<size_t>{}, std::optional<size_t>{1})
    };
    CAPTURE(flavour);
    CAPTURE(structurize_arrays);
    CAPTURE(single_file_archive);
    CAPTURE(separate_column_min_size);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson}}
    };

    auto const extracted_json_path{compress_and_extract(
            cTestEndToEndInputFile,
            flavour,
            structurize_arrays,
            single_file_archive,
            separate_column_min_size
    )};
    compare(extracted_json_path);
}

/**
 * Tests that floats that can be represented as a `FormattedFloat` are retained accurately.
 */
TEST_CASE("clp-s-compress-extract-valid-formatted-floats", "[clp-s][end-to-end]") {
    auto structurize_arrays = GENERATE(true, false);
    auto single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson},
             std::string{cTestEndToEndExpectedOutputSortedFile}}
    };

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestEndToEndValidFormattedFloatInputFile),
                    std::string{cTestEndToEndArchiveDirectory},
                    std::nullopt,
                    true,
                    single_file_archive,
                    structurize_arrays
            )
    );
    validate_archive_header();

    auto const expected_matching_types{
            structurize_arrays ? std::set<clp_s::NodeType>{clp_s::NodeType::FormattedFloat}
                               : std::set<clp_s::NodeType>{
                                         clp_s::NodeType::FormattedFloat,
                                         clp_s::NodeType::UnstructuredArray
                                 }
    };
    check_all_leaf_nodes_match_types(expected_matching_types);

    auto extracted_json_path{extract()};
    literallyCompare(
            get_test_input_local_path(cTestEndToEndValidFormattedFloatInputFile),
            extracted_json_path
    );
}

/**
 * Test that floats that are over 17 digits of precision, or are 17 digits of precision or less
 * but do not exactly represent the nearest decimal value for any ieee-754 binary64 at the given
 * precision, can be retained accurately.
 */
TEST_CASE("clp-s-compress-extract-invalid-formatted-floats", "[clp-s][end-to-end]") {
    auto structurize_arrays = GENERATE(true, false);
    auto single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson},
             std::string{cTestEndToEndExpectedOutputSortedFile}}
    };

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestEndToEndInvalidFormattedFloatInputFile),
                    std::string{cTestEndToEndArchiveDirectory},
                    std::nullopt,
                    true,
                    single_file_archive,
                    structurize_arrays
            )
    );
    validate_archive_header();

    auto const expected_matching_types{
            structurize_arrays ? std::set<clp_s::NodeType>{clp_s::NodeType::DictionaryFloat}
                               : std::set<clp_s::NodeType>{
                                         clp_s::NodeType::DictionaryFloat,
                                         clp_s::NodeType::UnstructuredArray
                                 }
    };
    check_all_leaf_nodes_match_types(expected_matching_types);

    auto extracted_json_path{extract()};
    literallyCompare(
            get_test_input_local_path(cTestEndToEndInvalidFormattedFloatInputFile),
            extracted_json_path
    );
}

/**
 * Tests that empty arrays and objects round-trip correctly under both array-structurization modes.
 */
TEST_CASE("clp-s-compress-extract-empty-containers", "[clp-s][end-to-end]") {
    auto const structurize_arrays{GENERATE(true, false)};
    auto const single_file_archive{GENERATE(true, false)};
    CAPTURE(structurize_arrays);
    CAPTURE(single_file_archive);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson},
             std::string{cTestEndToEndExpectedOutputSortedFile}}
    };

    auto const extracted_json_path{compress_and_extract(
            cTestEndToEndEmptyContainersInputFile,
            clp_s::ClpFlavour::Clps,
            structurize_arrays,
            single_file_archive,
            std::nullopt
    )};
    compare_with_input(
            get_test_input_local_path(cTestEndToEndEmptyContainersInputFile),
            extracted_json_path
    );
}

/**
 * Tests that strings nested inside arrays (directly, in nested arrays, and in objects nested in
 * arrays) round-trip correctly under both flavours and array-structurization modes.
 */
TEST_CASE("clp-s-compress-extract-text-in-arrays", "[clp-s][end-to-end]") {
    auto const flavour{GENERATE(clp_s::ClpFlavour::Clps, clp_s::ClpFlavour::Clpp)};
    auto const structurize_arrays{GENERATE(true, false)};
    auto const single_file_archive{GENERATE(true, false)};
    auto const separate_column_min_size{
            GENERATE(std::optional<size_t>{}, std::optional<size_t>{1})
    };
    CAPTURE(flavour);
    CAPTURE(structurize_arrays);
    CAPTURE(single_file_archive);
    CAPTURE(separate_column_min_size);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson},
             std::string{cTestEndToEndExpectedOutputSortedFile}}
    };

    auto const extracted_json_path{compress_and_extract(
            cTestEndToEndTextInArraysInputFile,
            flavour,
            structurize_arrays,
            single_file_archive,
            separate_column_min_size
    )};

    if (clp_s::ClpFlavour::Clpp == flavour && structurize_arrays) {
        check_structurized_text_nested_in_structurized_array();
    }

    compare_with_input(
            get_test_input_local_path(cTestEndToEndTextInArraysInputFile),
            extracted_json_path
    );
}

/**
 * Tests that a parent rule containing multiple child parent rules keeps one schema scope per
 * occurrence: consecutive leaf subtrees must not close their shared parent's scope, and separate
 * occurrences in the same message must still produce separate scopes.
 */
TEST_CASE("clp-s-compress-clpp-nested-parent-rules", "[clp-s][end-to-end]") {
    auto const single_file_archive{GENERATE(true, false)};
    CAPTURE(single_file_archive);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson},
             std::string{cTestEndToEndExpectedOutputSortedFile}}
    };

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestEndToEndNestedParentRulesInputFile),
                    std::string{cTestEndToEndArchiveDirectory},
                    std::nullopt,
                    false,
                    single_file_archive,
                    false,
                    std::filesystem::path{
                            get_test_input_local_path(cTestEndToEndNestedParentRulesSpecFile)
                    }
            )
    );
    validate_archive_header(clp_s::ClpFlavour::Clpp);
    check_nested_parent_rule_schema();

    auto const extracted_json_path{extract()};
    compare_with_input(
            get_test_input_local_path(cTestEndToEndNestedParentRulesInputFile),
            extracted_json_path
    );
}

TEST_CASE("clp-s-compress-extract-timestamps", "[clp-s][end-to-end]") {
    constexpr std::string_view cTimestampColumn{"timestamp"};
    auto single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{
            {std::string{cTestEndToEndArchiveDirectory},
             std::string{cTestEndToEndOutputDirectory},
             std::string{cTestEndToEndOutputSortedJson},
             std::string{cTestEndToEndExpectedOutputSortedFile}}
    };

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestEndToEndTimestampInputFile),
                    std::string{cTestEndToEndArchiveDirectory},
                    std::string{cTimestampColumn},
                    true,
                    single_file_archive,
                    false
            )
    );
    validate_archive_header();

    std::set<clp_s::NodeType> const expected_matching_types{clp_s::NodeType::Timestamp};
    check_all_leaf_nodes_match_types(expected_matching_types);

    auto extracted_json_path{extract()};
    literallyCompare(
            get_test_input_local_path(cTestEndToEndTimestampInputFile),
            extracted_json_path
    );
}
