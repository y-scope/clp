#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <exception>
#include <filesystem>
#include <fstream>
#include <memory>
#include <optional>
#include <set>
#include <sstream>
#include <string>
#include <string_view>
#include <tuple>
#include <utility>
#include <vector>

#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>
#include <catch2/matchers/catch_matchers_string.hpp>
#include <fmt/format.h>
#include <nlohmann/json.hpp>

#include <clp/ReaderInterface.hpp>
#include <clp_s/archive_constants.hpp>
#include <clp_s/ArchiveReaderAdaptor.hpp>
#include <clp_s/ArchiveWriter.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/search/ast/FilterOperation.hpp>
#include <clp_s/search/ast/Literal.hpp>
#include <clp_s/search/ast/SearchUtils.hpp>
#include <clp_s/search/ast/TimestampLiteral.hpp>
#include <clp_s/search/ClppMatcher.hpp>
#include <clp_s/TraceableException.hpp>
#include <clpp/Interpretation.hpp>

#include "../src/clp_s/ArchiveReader.hpp"
#include "../src/clp_s/InputConfig.hpp"
#include "../src/clp_s/OutputHandlerImpl.hpp"
#include "../src/clp_s/search/ast/ColumnDescriptor.hpp"
#include "../src/clp_s/search/ast/ConvertToExists.hpp"
#include "../src/clp_s/search/ast/EmptyExpr.hpp"
#include "../src/clp_s/search/ast/Expression.hpp"
#include "../src/clp_s/search/ast/FilterExpr.hpp"
#include "../src/clp_s/search/ast/NarrowTypes.hpp"
#include "../src/clp_s/search/ast/NegationNormalForm.hpp"
#include "../src/clp_s/search/ast/OrExpr.hpp"
#include "../src/clp_s/search/ast/ValueLiteral.hpp"
#include "../src/clp_s/search/EvaluateRangeIndexFilters.hpp"
#include "../src/clp_s/search/EvaluateTimestampIndex.hpp"
#include "../src/clp_s/search/kql/kql.hpp"
#include "../src/clp_s/search/Output.hpp"
#include "../src/clp_s/search/Projection.hpp"
#include "../src/clp_s/search/SchemaMatch.hpp"
#include "../src/clp_s/Utils.hpp"
#include "clp_s_test_utils.hpp"
#include "TestOutputCleaner.hpp"

constexpr std::string_view cTestSearchArchiveDirectory{"test-clp-s-search-archive"};
constexpr std::string_view cTestInputFileDirectory{"test_log_files"};
constexpr std::string_view cTestSearchInputFile{"test_search.jsonl"};
constexpr std::string_view cTestSearchMixedTypesFile{"test_search_mixed_types.jsonl"};
constexpr std::string_view cTestSearchPureWildcardFile{"test_search_pure_wildcard.jsonl"};
constexpr std::string_view cTestSearchNoStringsFile{"test_search_no_strings.jsonl"};
constexpr std::string_view cTestSearchClppOccurrencesFile{"test_search_clpp_occurrences.jsonl"};
constexpr std::string_view cTestSearchFormattedFloatFile{"test_search_formatted_float.jsonl"};
constexpr std::string_view cTestSearchFloatTimestampFile{"test_search_float_timestamp.jsonl"};
constexpr std::string_view cTestSearchIntTimestampFile{"test_search_int_timestamp.jsonl"};
constexpr std::string_view cTestIdxKey{"idx"};
constexpr std::string_view cTestTimestampKey{"timestamp"};

namespace {
auto get_test_input_path_relative_to_tests_dir(std::string_view test_input_path)
        -> std::filesystem::path;
auto get_test_input_local_path(std::string_view test_input_path) -> std::string;
auto create_first_record_match_metadata_query() -> std::shared_ptr<clp_s::search::ast::Expression>;
auto
search(std::string const& query, bool ignore_case, std::vector<int64_t> const& expected_results)
        -> void;
auto search(
        std::shared_ptr<clp_s::search::ast::Expression> expr,
        bool ignore_case,
        std::vector<int64_t> const& expected_results
) -> void;
void validate_results(
        std::vector<clp_s::VectorOutputHandler::QueryResult> const& results,
        std::vector<int64_t> const& expected_results
);
auto parse_query(std::string const& query) -> std::shared_ptr<clp_s::search::ast::Expression>;
auto standardize_query(std::shared_ptr<clp_s::search::ast::Expression> expr)
        -> std::shared_ptr<clp_s::search::ast::Expression>;
auto open_archive_reader(std::filesystem::path const& archive_path)
        -> std::shared_ptr<clp_s::ArchiveReader>;
auto search_archive(
        std::shared_ptr<clp_s::search::ast::Expression> const& expr,
        bool ignore_case,
        std::shared_ptr<clp_s::ArchiveReader> const& archive_reader,
        std::vector<clp_s::VectorOutputHandler::QueryResult>& results
) -> void;

/**
 * Runs the archive-level search passes on a standardized query, up to and including schema
 * matching.
 * @param expr The standardized query.
 * @param ignore_case
 * @param archive_reader
 * @return A pair of the schema matching pass and the expression it returned.
 */
[[nodiscard]] auto run_schema_match(
        std::shared_ptr<clp_s::search::ast::Expression> const& expr,
        bool ignore_case,
        std::shared_ptr<clp_s::ArchiveReader> const& archive_reader
) -> std::
        pair<std::shared_ptr<clp_s::search::SchemaMatch>,
             std::shared_ptr<clp_s::search::ast::Expression>>;

/**
 * @param expr
 * @return Every filter in `expr`.
 */
[[nodiscard]] auto collect_filters(std::shared_ptr<clp_s::search::ast::Expression> const& expr)
        -> std::vector<std::shared_ptr<clp_s::search::ast::FilterExpr>>;

/**
 * Runs schema matching for `query` on every archive in `cTestSearchArchiveDirectory`, and checks
 * that, for every matched schema:
 * - every filter pinned to a leaf position is bound to the node the schema stores at that position;
 * - every filter bound to a node is bound to one the schema contains.
 * @param query
 */
auto check_decomposed_leaf_bindings(std::string const& query) -> void;

/**
 * Captures the IDs of the column readers a `SchemaReader` initializes a filter with, in column
 * order.
 */
class ColumnIdCollector : public clp_s::FilterClass {
public:
    // Methods
    using clp_s::FilterClass::init;

    auto init(
            clp_s::SchemaReader* /*reader*/,
            std::vector<clp_s::BaseColumnReader*> const& column_readers
    ) -> void override {
        m_column_ids.clear();
        for (auto const* column_reader : column_readers) {
            m_column_ids.push_back(column_reader->get_id());
        }
    }

    auto filter(uint64_t /*cur_message*/) -> bool override { return false; }

    [[nodiscard]] auto get_column_ids() const -> std::vector<int32_t> const& {
        return m_column_ids;
    }

private:
    // Variables
    std::vector<int32_t> m_column_ids;
};

/**
 * Runs searches against clpp archives, asserting the decomposed queries fail with
 * `UnsupportedDecomposition` when this build doesn't support decomposition.
 * @param queries_and_results
 * @param decomposed_queries_and_results
 */
auto search_clpp(
        std::vector<std::pair<std::string, std::vector<int64_t>>> const& queries_and_results,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const&
                decomposed_queries_and_results
) -> void;

/**
 * Compresses a JSONL input into a clpp archive with the heuristic parsing spec and runs the
 * query sets against it.
 * @param input_file The JSONL file to compress.
 * @param single_file_archive Whether to compress into a single-file archive.
 * @param queries_and_results Queries to run, paired with their expected record indices.
 * @param decomposed_queries_and_results Queries that require decomposition support, paired
 * with their expected record indices.
 * @param structurize_arrays Whether to compress with `--structurize-arrays`.
 */
auto compress_and_search_clpp(
        std::string const& input_file,
        bool single_file_archive,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const& queries_and_results,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const&
                decomposed_queries_and_results,
        bool structurize_arrays = false
) -> void;

/**
 * Compresses the formatted-float test input and runs the queries against the resulting archive.
 * @param retain_float_format Whether the archive retains the original float text.
 * @param single_file_archive Whether to compress into a single-file archive.
 * @param queries_and_results Queries to run, paired with their expected record indices.
 */
auto compress_and_search_float(
        bool retain_float_format,
        bool single_file_archive,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const& queries_and_results
) -> void;

/**
 * Collects the node types of every MPT node (excluding the subtree roots) across all archives in
 * `archive_directory`.
 * @param archive_directory
 * @return The set of node types.
 */
auto collect_node_types(std::string_view archive_directory) -> std::set<clp_s::NodeType>;

auto get_test_input_path_relative_to_tests_dir(std::string_view test_input_path)
        -> std::filesystem::path {
    return std::filesystem::path{cTestInputFileDirectory} / test_input_path;
}

auto get_test_input_local_path(std::string_view test_input_path) -> std::string {
    std::filesystem::path const current_file_path{__FILE__};
    auto const tests_dir{current_file_path.parent_path()};
    return (tests_dir / get_test_input_path_relative_to_tests_dir(test_input_path)).string();
}

auto create_first_record_match_metadata_query() -> std::shared_ptr<clp_s::search::ast::Expression> {
    auto zero_literal = clp_s::search::ast::ValueLiteral::create_from_int(int64_t{0});
    auto one_literal = clp_s::search::ast::ValueLiteral::create_from_int(int64_t{1});
    auto column_with_no_subtree_type
            = clp_s::search::ast::ColumnDescriptor::create_from_escaped_tokens(
                    {std::string{clp_s::constants::cLogEventIdxName}},
                    std::string{clp_s::constants::cDefaultNamespace}
            );
    auto column_with_object_subtree_type = column_with_no_subtree_type->copy();
    column_with_object_subtree_type->set_subtree_type(
            std::string{clp_s::constants::cObjectSubtreeType}
    );
    auto column_with_metadata_subtree_type = column_with_no_subtree_type->copy();
    column_with_metadata_subtree_type->set_subtree_type(
            std::string{clp_s::constants::cMetadataSubtreeType}
    );
    auto const op = clp_s::search::ast::FilterOperation::EQ;
    auto matching_filter = clp_s::search::ast::FilterExpr::create(
            column_with_metadata_subtree_type,
            op,
            zero_literal
    );
    auto non_matching_filter
            = clp_s::search::ast::FilterExpr::create(column_with_no_subtree_type, op, one_literal);
    auto object_subtree_non_matching_filter = clp_s::search::ast::FilterExpr::create(
            column_with_object_subtree_type,
            op,
            one_literal
    );
    auto expr = clp_s::search::ast::OrExpr::create(matching_filter, non_matching_filter);
    expr->add_operand(object_subtree_non_matching_filter);
    return expr;
}

auto collect_node_types(std::string_view archive_directory) -> std::set<clp_s::NodeType> {
    std::set<clp_s::NodeType> node_types;
    for (auto const& entry : std::filesystem::directory_iterator(archive_directory)) {
        clp_s::ArchiveReader archive_reader{
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = entry.path().string()
                },
                clp_s::ArchiveReader::Options{}
        };
        REQUIRE(false == archive_reader.read_metadata().has_error());
        for (auto const& node : archive_reader.get_schema_tree()->get_nodes()) {
            if (node.get_id() >= 0 && node.get_parent_id() >= 0) {
                node_types.insert(node.get_type());
            }
        }
    }
    return node_types;
}

void validate_results(
        std::vector<clp_s::VectorOutputHandler::QueryResult> const& results,
        std::vector<int64_t> const& expected_results
) {
    std::set<int64_t> results_set;
    bool results_are_valid_json = true;
    for (auto const& result : results) {
        try {
            auto json = nlohmann::json::parse(result.message);
            results_set.insert(json[cTestIdxKey].template get<int64_t>());
        } catch (std::exception const& e) {
            FAIL(fmt::format("Invalid JSON in result: {}", result.message));
            return;
        }
    }
    std::set<int64_t> expected_results_set{expected_results.begin(), expected_results.end()};
    REQUIRE(results_set == expected_results_set);
    REQUIRE(results.size() == expected_results.size());
}

auto parse_query(std::string const& query) -> std::shared_ptr<clp_s::search::ast::Expression> {
    auto query_stream = std::istringstream{query};
    return clp_s::search::kql::parse_kql_expression(query_stream);
}

auto standardize_query(std::shared_ptr<clp_s::search::ast::Expression> expr)
        -> std::shared_ptr<clp_s::search::ast::Expression> {
    REQUIRE(nullptr != expr);
    REQUIRE(nullptr == std::dynamic_pointer_cast<clp_s::search::ast::EmptyExpr>(expr));

    clp_s::search::ast::NegationNormalForm standardize_pass;
    expr = standardize_pass.run(expr);
    REQUIRE(nullptr != expr);

    clp_s::search::ast::NarrowTypes narrow_pass;
    expr = narrow_pass.run(expr);
    REQUIRE(nullptr != expr);

    clp_s::search::ast::ConvertToExists convert_pass;
    expr = convert_pass.run(expr);
    REQUIRE(nullptr != expr);
    return expr;
}

auto open_archive_reader(std::filesystem::path const& archive_path)
        -> std::shared_ptr<clp_s::ArchiveReader> {
    return std::make_shared<clp_s::ArchiveReader>(
            clp_s::Path{.source = clp_s::InputSource::Filesystem, .path = archive_path.string()},
            clp_s::ArchiveReader::Options{}
    );
}

[[nodiscard]] auto run_schema_match(
        std::shared_ptr<clp_s::search::ast::Expression> const& expr,
        bool ignore_case,
        std::shared_ptr<clp_s::ArchiveReader> const& archive_reader
) -> std::
        pair<std::shared_ptr<clp_s::search::SchemaMatch>,
             std::shared_ptr<clp_s::search::ast::Expression>> {
    auto archive_expr{expr->copy()};

    clp_s::search::EvaluateRangeIndexFilters metadata_filter_pass{
            archive_reader->get_range_index(),
            false == ignore_case
    };
    archive_expr = metadata_filter_pass.run(archive_expr);
    REQUIRE(nullptr != archive_expr);
    REQUIRE(nullptr == std::dynamic_pointer_cast<clp_s::search::ast::EmptyExpr>(archive_expr));

    auto timestamp_dict = archive_reader->get_timestamp_dictionary();
    clp_s::search::EvaluateTimestampIndex timestamp_index_pass(timestamp_dict);
    REQUIRE(clp_s::EvaluatedValue::False != timestamp_index_pass.run(archive_expr));

    auto match_pass = std::make_shared<clp_s::search::SchemaMatch>(archive_reader, !ignore_case);
    archive_expr = match_pass->run(archive_expr);
    REQUIRE(nullptr != archive_expr);
    return {std::move(match_pass), std::move(archive_expr)};
}

[[nodiscard]] auto collect_filters(std::shared_ptr<clp_s::search::ast::Expression> const& expr)
        -> std::vector<std::shared_ptr<clp_s::search::ast::FilterExpr>> {
    std::vector<std::shared_ptr<clp_s::search::ast::FilterExpr>> filters;
    std::vector<std::shared_ptr<clp_s::search::ast::Expression>> pending{expr};
    while (false == pending.empty()) {
        auto const cur{pending.back()};
        pending.pop_back();
        if (auto filter{std::dynamic_pointer_cast<clp_s::search::ast::FilterExpr>(cur)};
            nullptr != filter)
        {
            filters.push_back(std::move(filter));
            continue;
        }
        for (auto it{cur->op_begin()}; cur->op_end() != it; ++it) {
            if (auto sub_expr{std::dynamic_pointer_cast<clp_s::search::ast::Expression>(*it)};
                nullptr != sub_expr)
            {
                pending.push_back(std::move(sub_expr));
            }
        }
    }
    return filters;
}

auto check_decomposed_leaf_bindings(std::string const& query) -> void {
    CAPTURE(query);
    auto const expr{standardize_query(parse_query(query))};
    size_t num_positional_filters{0};
    for (auto const& entry : std::filesystem::directory_iterator(cTestSearchArchiveDirectory)) {
        auto const archive_reader{open_archive_reader(entry.path())};
        auto const match_pass{run_schema_match(expr, false, archive_reader).first};
        REQUIRE(false == archive_reader->read_metadata().has_error());
        archive_reader->open_packed_streams();
        auto const schema_tree{archive_reader->get_schema_tree()};
        auto const& schemas{*archive_reader->get_schema_map()};
        for (auto const& [schema_id, schema_expr] : match_pass->release_schema_expressions()) {
            CAPTURE(schema_id);
            std::set<clp_s::mpt_node_id_t> schema_node_ids;
            schemas.at(schema_id).get_view().for_each_node_id(
                    [&](clp_s::mpt_node_id_t const node_id) -> void {
                        schema_node_ids.insert(node_id);
                    }
            );
            for (auto const& filter : collect_filters(schema_expr)) {
                auto const& column{*filter->get_column()};
                if (column.is_bound()) {
                    CAPTURE(column.get_bound_node_id());
                    CHECK(schema_node_ids.contains(column.get_bound_node_id()));
                }
            }

            auto& schema_reader{archive_reader->read_schema_table(schema_id, false, false)};
            ColumnIdCollector column_id_collector;
            schema_reader.initialize_filter(column_id_collector);
            auto const& column_ids{column_id_collector.get_column_ids()};
            for (auto const& filter : collect_filters(schema_expr)) {
                auto const& column{*filter->get_column()};
                auto const leaf_position{column.get_leaf_position()};
                if (false == leaf_position.has_value()) {
                    continue;
                }
                ++num_positional_filters;
                auto const node_id{column.get_bound_node_id()};
                auto const occurrence_idx{column.get_structurized_text_occurrence_idx()};
                CAPTURE(node_id, leaf_position.value());
                REQUIRE(occurrence_idx.has_value());
                auto const range{schema_reader.get_structurized_text_column_range(
                        schema_tree->find_matching_subtree_root_in_subtree(
                                clp_s::constants::cRootNodeId,
                                node_id,
                                clp_s::NodeType::StructurizedText
                        ),
                        occurrence_idx.value()
                )};
                REQUIRE(range.has_value());
                auto const column_idx{range->begin + leaf_position.value()};
                REQUIRE(column_idx < range->end);
                REQUIRE(column_idx < column_ids.size());
                CHECK(node_id == column_ids.at(column_idx));
            }
        }
    }
    REQUIRE(0 < num_positional_filters);
}

auto search_archive(
        std::shared_ptr<clp_s::search::ast::Expression> const& expr,
        bool ignore_case,
        std::shared_ptr<clp_s::ArchiveReader> const& archive_reader,
        std::vector<clp_s::VectorOutputHandler::QueryResult>& results
) -> void {
    auto [match_pass, archive_expr]{run_schema_match(expr, ignore_case, archive_reader)};

    auto output_handler = std::make_unique<clp_s::VectorOutputHandler>(results);
    clp_s::search::Output
            output_pass(match_pass, archive_reader, std::move(output_handler), ignore_case);
    output_pass.filter();
}

auto
search(std::string const& query, bool ignore_case, std::vector<int64_t> const& expected_results)
        -> void {
    search(parse_query(query), ignore_case, expected_results);
}

auto search(
        std::shared_ptr<clp_s::search::ast::Expression> expr,
        bool ignore_case,
        std::vector<int64_t> const& expected_results
) -> void {
    expr = standardize_query(std::move(expr));

    // Open every archive before searching any of them so that all readers are alive at once.
    std::vector<std::shared_ptr<clp_s::ArchiveReader>> archive_readers;
    for (auto const& entry : std::filesystem::directory_iterator(cTestSearchArchiveDirectory)) {
        archive_readers.push_back(open_archive_reader(entry.path()));
    }

    std::vector<clp_s::VectorOutputHandler::QueryResult> results;
    for (auto const& archive_reader : archive_readers) {
        search_archive(expr, ignore_case, archive_reader, results);
    }
    validate_results(results, expected_results);
}

auto search_clpp(
        std::vector<std::pair<std::string, std::vector<int64_t>>> const& queries_and_results,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const&
                decomposed_queries_and_results
) -> void {
    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }

    for (auto const& [query, expected_results] : decomposed_queries_and_results) {
        CAPTURE(query);
        if (clpp::supports_decomposition()) {
            REQUIRE_NOTHROW(search(query, false, expected_results));
        } else {
            REQUIRE_THROWS_WITH(
                    search(query, false, expected_results),
                    Catch::Matchers::ContainsSubstring("-DCLP_BUILD_CLPP_DECOMPOSITION=ON")
            );
        }
    }
}

auto compress_and_search_clpp(
        std::string const& input_file,
        bool single_file_archive,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const& queries_and_results,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const&
                decomposed_queries_and_results,
        bool structurize_arrays
) -> void {
    CAPTURE(single_file_archive, structurize_arrays);
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    input_file,
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    structurize_arrays,
                    get_heuristic_parsing_spec_path()
            )
    );

    search_clpp(queries_and_results, decomposed_queries_and_results);
}

auto compress_and_search_float(
        bool retain_float_format,
        bool single_file_archive,
        std::vector<std::pair<std::string, std::vector<int64_t>>> const& queries_and_results
) -> void {
    CAPTURE(retain_float_format, single_file_archive);
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchFormattedFloatFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::nullopt,
                    retain_float_format,
                    single_file_archive,
                    false
            )
    );

    search_clpp(queries_and_results, {});
}
}  // namespace

TEST_CASE("clp-s-search-value-literal-typed-factories", "[clp-s][search]") {
    using namespace clp_s::search::ast;

    for (auto const value : {int64_t{-42}, int64_t{0}, int64_t{42}}) {
        CAPTURE(value);
        auto const literal{ValueLiteral::create_from_int(value)};
        Literal const& operand = *literal;
        REQUIRE_FALSE(operand.has_wildcard());
        REQUIRE(operand.can_match_op(LiteralType::IntegerT, FilterOperation::EQ));
        int64_t result{};
        REQUIRE(literal->as_int(result, FilterOperation::EQ));
        REQUIRE(result == value);
    }
    for (auto const value : {-1.5, 0.0, 2.5}) {
        CAPTURE(value);
        auto const literal{ValueLiteral::create_from_float(value)};
        Literal const& operand = *literal;
        REQUIRE_FALSE(operand.has_wildcard());
        REQUIRE(operand.can_match_op(LiteralType::FloatT, FilterOperation::EQ));
        double result{};
        REQUIRE(literal->as_float(result, FilterOperation::EQ));
        REQUIRE(result == value);
    }
    for (auto const value : {false, true}) {
        CAPTURE(value);
        auto const literal{ValueLiteral::create_from_bool(value)};
        Literal const& operand = *literal;
        REQUIRE_FALSE(operand.has_wildcard());
        REQUIRE(operand.can_match_op(LiteralType::BooleanT, FilterOperation::EQ));
        REQUIRE_FALSE(operand.can_match_op(LiteralType::IntegerT, FilterOperation::EQ));
        bool result{};
        REQUIRE(literal->as_bool(result, FilterOperation::EQ));
        REQUIRE(result == value);
    }
}

TEST_CASE("clp-s-search-value-literal-wildcards", "[clp-s][search]") {
    using namespace clp_s::search::ast;

    auto const [value, wildcard, matches_int, matches_float] = GENERATE(
            std::tuple{"12", false, true, true},
            std::tuple{"12*", true, true, true},
            std::tuple{"-?2", true, true, true},
            std::tuple{"1.*", true, false, true},
            std::tuple{"1e+?", true, false, true},
            std::tuple{"abc*", true, false, false},
            std::tuple{R"(12\*)", false, false, false},
            std::tuple{R"(12\?)", false, false, false},
            std::tuple{R"(12\\*)", true, false, false},
            std::tuple{R"(12\*?)", true, false, false},
            std::tuple{R"(1\.5*)", true, false, true},
            std::tuple{R"(1\-2*)", true, true, true}
    );

    CAPTURE(value);
    auto const literal{ValueLiteral::create_from_string(value)};
    REQUIRE(literal->has_wildcard() == wildcard);
    for (auto const op : {FilterOperation::EQ, FilterOperation::NEQ}) {
        CAPTURE(op);
        REQUIRE(literal->can_match_op(LiteralType::IntegerT, op) == matches_int);
        REQUIRE(literal->can_match_op(LiteralType::FloatT, op) == matches_float);
    }
    if (wildcard) {
        for (auto const op :
             {FilterOperation::LT, FilterOperation::LTE, FilterOperation::GT, FilterOperation::GTE})
        {
            CAPTURE(op);
            REQUIRE_FALSE(literal->can_match_op(LiteralType::IntegerT, op));
            REQUIRE_FALSE(literal->can_match_op(LiteralType::FloatT, op));
        }
    }
}

TEST_CASE("clp-s-search-literal-operation-compatibility", "[clp-s][search]") {
    using namespace clp_s::search::ast;

    auto const [description, literal, type, matches_eq_ops, matches_ordering_ops] = GENERATE(
            std::tuple{
                    "float 1.5 as IntegerT",
                    ValueLiteral::create_from_float(1.5),
                    LiteralType::IntegerT,
                    false,
                    true
            },
            std::tuple{
                    "string -1.5 as IntegerT",
                    ValueLiteral::create_from_string("-1.5"),
                    LiteralType::IntegerT,
                    false,
                    true
            },
            std::tuple{
                    "float 2.0 as IntegerT",
                    ValueLiteral::create_from_float(2.0),
                    LiteralType::IntegerT,
                    true,
                    true
            },
            std::tuple{
                    "string word as ArrayT",
                    ValueLiteral::create_from_string("word"),
                    LiteralType::ArrayT,
                    true,
                    false
            },
            std::tuple{
                    "bool false as BooleanT",
                    ValueLiteral::create_from_bool(false),
                    LiteralType::BooleanT,
                    true,
                    false
            },
            std::tuple{
                    "string true as BooleanT",
                    ValueLiteral::create_from_string("true"),
                    LiteralType::BooleanT,
                    true,
                    false
            },
            std::tuple{
                    "string null as NullT",
                    ValueLiteral::create_from_string("null"),
                    LiteralType::NullT,
                    true,
                    false
            },
            std::tuple{
                    "string word as NullT",
                    ValueLiteral::create_from_string("word"),
                    LiteralType::NullT,
                    false,
                    false
            },
            std::tuple{
                    "int 1 as UnknownT",
                    ValueLiteral::create_from_int(1),
                    LiteralType::UnknownT,
                    false,
                    false
            },
            std::tuple{
                    "string word as StringT",
                    ValueLiteral::create_from_string("word"),
                    LiteralType::StringT,
                    true,
                    false
            },
            std::tuple{
                    "string two words as StringT",
                    ValueLiteral::create_from_string("two words"),
                    LiteralType::StringT,
                    true,
                    false
            },
            std::tuple{
                    "int 1 as StringT",
                    ValueLiteral::create_from_int(1),
                    LiteralType::StringT,
                    true,
                    false
            },
            std::tuple{
                    "float 1.5 as StringT",
                    ValueLiteral::create_from_float(1.5),
                    LiteralType::StringT,
                    true,
                    false
            },
            std::tuple{
                    "bool true as StringT",
                    ValueLiteral::create_from_bool(true),
                    LiteralType::StringT,
                    true,
                    false
            }
    );

    CAPTURE(description, type);

    for (auto const op : {FilterOperation::EQ, FilterOperation::NEQ}) {
        CAPTURE(op);
        REQUIRE(literal->can_match_op(type, op) == matches_eq_ops);
    }
    for (auto const op :
         {FilterOperation::LT, FilterOperation::LTE, FilterOperation::GT, FilterOperation::GTE})
    {
        CAPTURE(op);
        REQUIRE(literal->can_match_op(type, op) == matches_ordering_ops);
    }
}

TEST_CASE("clp-s-search-non-value-literal-operation-compatibility", "[clp-s][search]") {
    using namespace clp_s::search::ast;
    std::shared_ptr<Literal const> const timestamp{TimestampLiteral::create(1'234'567'890)};
    std::shared_ptr<Literal const> const column{
            ColumnDescriptor::create_from_escaped_tokens({"value"}, "")
    };
    for (auto const type :
         {LiteralType::IntegerT,
          LiteralType::FloatT,
          LiteralType::TimestampT,
          LiteralType::BooleanT,
          LiteralType::ArrayT,
          LiteralType::NullT,
          LiteralType::StringT,
          LiteralType::UnknownT})
    {
        auto const expected{
                LiteralType::IntegerT == type || LiteralType::FloatT == type
                || LiteralType::TimestampT == type
        };
        for (auto const op :
             {FilterOperation::EQ,
              FilterOperation::NEQ,
              FilterOperation::LT,
              FilterOperation::LTE,
              FilterOperation::GT,
              FilterOperation::GTE})
        {
            CAPTURE(type, op);
            REQUIRE(timestamp->can_match_op(type, op) == expected);
            REQUIRE_FALSE(column->can_match_op(type, op));
        }
    }
}

// Tests that query preprocessing reduces a query to an empty expression when no column type can
// satisfy a filter, so that the search terminates before any archive is opened. In particular, a
// filter whose operand can't be interpreted as a string must also rule out StructurizedText and
// ParentRule columns, since matching against those requires a string operand.
TEST_CASE("clp-s-search-preprocess-logically-false", "[clp-s][search]") {
    auto const [query, is_logically_false] = GENERATE(
            std::pair{R"aa(pid < abcdef)aa", true},
            std::pair{R"aa(NOT pid < abcdef)aa", true},
            std::pair{R"aa(pid >= "12 34")aa", true},
            std::pair{R"aa(msg > "foo")aa", true},
            std::pair{R"aa(pid < abcdef AND pid > 1000)aa", true},
            std::pair{R"aa(pid: abcdef)aa", false},
            std::pair{R"aa(pid: "ab cd")aa", false},
            std::pair{R"aa(pid > 1000)aa", false},
            std::pair{R"aa(pid < abcdef OR pid > 1000)aa", false}
    );
    CAPTURE(query);

    auto query_stream{std::istringstream{query}};
    auto expr{clp_s::search::kql::parse_kql_expression(query_stream)};
    REQUIRE(nullptr != expr);
    expr = clp_s::search::ast::preprocess_query(expr);
    REQUIRE(is_logically_false
            == (nullptr != std::dynamic_pointer_cast<clp_s::search::ast::EmptyExpr>(expr)));
}

TEST_CASE("clp-s-search-narrow-numeric-wildcards", "[clp-s][search]") {
    auto const [query, matches_int, matches_float, narrows_to_empty] = GENERATE(
            std::tuple{R"aa(pid: "*xyz*")aa", false, false, false},
            std::tuple{R"aa(pid: "1*")aa", true, true, false},
            std::tuple{R"aa(pid: "?")aa", true, true, false},
            std::tuple{R"aa(pid: "-1?")aa", true, true, false},
            std::tuple{R"aa(pid: "1.*")aa", false, true, false},
            std::tuple{R"aa(pid: "1e*")aa", false, true, false},
            std::tuple{R"aa(pid: "*E3")aa", false, true, false},
            std::tuple{R"aa(pid: "*E+3")aa", false, true, false},
            std::tuple{R"aa(pid: "1\**")aa", false, false, false},
            std::tuple{R"aa(NOT pid: "1*")aa", true, true, false},
            std::tuple{R"aa(NOT pid: "*xyz*")aa", false, false, false},
            std::tuple{R"aa(pid > "1*")aa", false, false, true},
            std::tuple{R"aa(pid: "12")aa", true, true, false},
            std::tuple{R"aa(pid: "1.5")aa", false, true, false}
    );
    CAPTURE(query);

    auto query_stream{std::istringstream{query}};
    auto expr{clp_s::search::kql::parse_kql_expression(query_stream)};
    REQUIRE(nullptr != expr);
    clp_s::search::ast::NarrowTypes narrow_pass;
    expr = narrow_pass.run(expr);
    auto const filter{std::dynamic_pointer_cast<clp_s::search::ast::FilterExpr>(expr)};
    if (narrows_to_empty) {
        REQUIRE(nullptr == filter);
        REQUIRE(nullptr != std::dynamic_pointer_cast<clp_s::search::ast::EmptyExpr>(expr));
        return;
    }
    REQUIRE(nullptr != filter);
    auto const column{filter->get_column()};
    REQUIRE(matches_int == column->matches_type(clp_s::search::ast::LiteralType::IntegerT));
    REQUIRE(matches_float == column->matches_type(clp_s::search::ast::LiteralType::FloatT));
}

// A filter's definition set doesn't depend on its polarity: `!=` keeps the numeric types iff `=`
// with the same wildcard operand does. KQL cannot express `!=` directly, so it is pinned through
// programmatically constructed filters here.
TEST_CASE("clp-s-search-narrow-numeric-wildcards-neq", "[clp-s][search]") {
    using namespace clp_s::search::ast;

    auto const [value, matches_numeric] = GENERATE(
            std::pair{std::string_view{"*xyz*"}, false},
            std::pair{std::string_view{"1*"}, true}
    );
    CAPTURE(value);

    auto column{ColumnDescriptor::create_from_escaped_tokens({"pid"}, "")};
    auto operand{ValueLiteral::create_from_string(value)};
    auto expr{FilterExpr::create(column, FilterOperation::NEQ, operand)};
    NarrowTypes narrow_pass;
    expr = narrow_pass.run(expr);
    auto const filter{std::dynamic_pointer_cast<FilterExpr>(expr)};
    REQUIRE(nullptr != filter);
    REQUIRE(matches_numeric == filter->get_column()->matches_type(LiteralType::IntegerT));
    REQUIRE(matches_numeric == filter->get_column()->matches_type(LiteralType::FloatT));
}

TEST_CASE("clp-s-search", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> queries_and_results{
            {R"aa(NOT a: b)aa", {0}},
            {R"aa(NOT a: 42)aa", {0}},
            {R"aa(NOT var_string: "a b")aa", {9}},
            {R"aa(msg: "Msg 1: \"Abc123\"")aa", {1}},
            {R"aa(msg: "Msg 2: 'Abc123'")aa", {2}},
            {R"aa(msg: "Msg 3: \nAbc123")aa", {3}},
            {R"aa(msg: "Msg 4: \\Abc123")aa", {4}},
            {R"aa(msg: "Msg 5: \rAbc123")aa", {5}},
            {R"aa(msg: "Msg 6: \tAbc123")aa", {6}},
            {R"aa(msg: "*Abc123*")aa", {1, 2, 3, 4, 5, 6}},
            {R"aa(arr.b > 1000)aa", {7, 8}},
            {R"aa(NOT arr.b: *)aa", {0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14}},
            {R"aa(NOT arr.a: *)aa", {0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14}},
            {R"aa(arr: *)aa", {7, 8}},
            {R"aa(NOT arr: *)aa", {0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14}},
            {R"aa(object: *)aa", {9}},
            {R"aa(NOT object: *)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14}},
            {R"aa(array: *)aa", {9}},
            {R"aa(NOT array: *)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14}},
            {R"aa(NOT absent_key: *)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14}},
            {R"aa(var_string: *)aa", {9}},
            {R"aa(clp_string: *)aa", {9}},
            {fmt::format(
                     R"aa($_filename: "{}" AND $_file_split_number: 0 AND )aa"
                     R"aa($_archive_creator_id: * AND idx: 0)aa",
                     get_test_input_local_path(cTestSearchInputFile)
             ),
             {0}},
            {R"aa(idx: 0 AND NOT $_filename: "clp string")aa", {0}},
            {R"aa(idx: 0 AND NOT $*._filename.*: "clp string")aa", {0}},
            {R"aa(($_filename: file OR $_file_split_number: 1 OR $_archive_creator_id > 0) AND )aa"
             R"aa(idx: 0 OR idx: timestamp("1"))aa",
             {1}},
            {R"aa(ambiguous_varstring: "a*e")aa", {10, 11, 12}},
            {R"aa(ambiguous_varstring: "a\*e")aa", {12}},
            {R"aa(idx: * AND NOT idx: null AND idx: 0)aa", {0}},
            {R"aa(one > 0.9 AND one < 1.1 AND one: 1.0)aa", {13}},
            {R"aa(*: *)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14}},
            {R"aa(NOT *: *)aa", {}},
            {R"aa(*: null)aa", {}},
            {R"aa(NOT *: null)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14}},
            {R"aa(*: "*xyz*")aa", {}},
            {R"aa(o: "*xyz*")aa", {}},
            {R"aa(*: "0.1*")aa", {14}},
            {R"aa(n: "0.1*")aa", {14}},
            {R"aa(o: "?")aa", {14}},
            {R"aa(o: "1?")aa", {}},
            {R"aa(o: "0\*")aa", {}},
            {R"aa(NOT o: "?")aa", {}},
            {R"aa(NOT o: "1?")aa", {14}},
            {R"aa(NOT o: "*xyz*")aa", {}}
    };
    auto structurize_arrays = GENERATE(true, false);
    auto single_file_archive = GENERATE(true, false);

    // Records 7, 8, 13 and 14 have no value compatible with a string, whether their arrays are
    // structurized or not, so the filter is undefined on them and `NOT` doesn't match.
    queries_and_results.emplace_back(
            R"aa(NOT *: "zzz")aa",
            std::vector<int64_t>{0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12}
    );

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    structurize_arrays
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }

    std::shared_ptr<clp_s::search::ast::Expression> expr{nullptr};
    REQUIRE_NOTHROW(expr = create_first_record_match_metadata_query());
    REQUIRE_NOTHROW(search(expr, false, {0}));
}

// Expanding an OR over two string leaves of different storage classes used to throw while building
// the per-schema string dictionary queries, depending on the order the leaves were visited. The
// order below is the one that threw.
TEST_CASE("clp-s-search-mixed-node-string-pattern-order", "[clp-s][search]") {
    auto const single_file_archive = GENERATE(true, false);
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchMixedTypesFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false
            )
    );

    REQUIRE_NOTHROW(search(R"aa(nested.msg: "*Abc*" OR msg: "*Abc*")aa", false, {0, 3}));
}

// Pins the per-element definedness rules documented on `QueryRunner::evaluate_array_filter`:
// negation matches neither a record with no element at the filter's path (idx 3, 4 for `o.k`;
// idx 5 for `o.j`) nor one whose elements at the path are all of an incompatible type (idx 0, 1
// for a string pattern), while `NOT o.k: *` (NEXISTS) is defined on every record. A KQL literal is
// type-directed per element, so `7` is the string "7" against a string element (`NOT o.k: 7` keeps
// idx 6). `!=` is constructed programmatically (KQL cannot express it).
TEST_CASE("clp-s-search-unstructured-array", "[clp-s][search]") {
    using namespace clp_s::search::ast;

    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(o: 5)aa", {0, 1}},
            {R"aa(NOT o: 5)aa", {2}},
            {R"aa(o: "*xyz*")aa", {}},
            {R"aa(NOT o: "*xyz*")aa", {2}},
            {R"aa(o: "?")aa", {0, 1, 2}},
            {R"aa(NOT o: "?")aa", {}},
            {R"aa(o: *)aa", {0, 1, 2, 4, 5, 6}},
            {R"aa(NOT o: *)aa", {3}},
            {R"aa(o.k: a)aa", {5, 6}},
            {R"aa(NOT o.k: a)aa", {}},
            {R"aa(o.k: 5)aa", {5}},
            {R"aa(NOT o.k: 5)aa", {6}},
            {R"aa(NOT o.k: 7)aa", {5, 6}},
            {R"aa(NOT o.k: "*xyz*")aa", {5, 6}},
            {R"aa(o.k: *)aa", {5, 6}},
            {R"aa(NOT o.k: *)aa", {0, 1, 2, 3, 4}},
            {R"aa(NOT o.j: 5)aa", {}},
            {R"aa(NOT o.j: 7)aa", {6}},
            {R"aa(NOT o.missing: 5)aa", {}},
    };

    struct NeqQuery {
        int64_t value;
        bool inverted;
        std::vector<int64_t> expected_results;
    };

    std::vector<NeqQuery> const neq_queries{
            {.value = 5, .inverted = false, .expected_results = {0, 2}},
            {.value = 0, .inverted = false, .expected_results = {0, 1, 2}},
            {.value = 7, .inverted = false, .expected_results = {0, 1, 2}},
            {.value = 5, .inverted = true, .expected_results = {1}},
            {.value = 7, .inverted = true, .expected_results = {}},
    };
    auto const single_file_archive{GENERATE(true, false)};
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path("test_search_unstructured_array.jsonl"),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }

    for (auto const& [value, inverted, expected_results] : neq_queries) {
        CAPTURE(value, inverted);
        auto column{ColumnDescriptor::create_from_escaped_tokens({"o"}, "")};
        auto operand{ValueLiteral::create_from_int(value)};
        auto neq_expr{FilterExpr::create(column, FilterOperation::NEQ, operand, inverted)};
        REQUIRE_NOTHROW(search(neq_expr, false, expected_results));
    }
}

// Pins the semantics of existence queries on the pure wildcard key `*`:
// - `*` matches zero or more keys and with zero keys denotes the record itself, so `*: *` matches
//   every record and `NOT *: *` matches none.
// - `*: null` matches records with a null kv-pair and `NOT *: null` matches records with a non-null
//   kv-pair.
// Every record here has a non-null `idx`, so `NOT *: null` matches all of them. A record without
// any kv-pair is covered by "clp-s-search-pure-wildcard-empty-record".
TEST_CASE("clp-s-search-multiple-archives-in-one-process", "[clp-s][search]") {
    // The queries avoid the timestamp key, since the `search` helper requires the timestamp index
    // to accept every archive.
    constexpr size_t cNumLogEventsInInputFile{15};
    constexpr size_t cTargetEncodedSizeForcingArchiveSplit{256};
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(*: *)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14}},
            {R"aa(NOT *: *)aa", {}},
            {R"aa(msg: "*Abc123*")aa", {1, 2, 3, 4, 5, 6}},
            {R"aa(var_string: * OR arr.b > 1000)aa", {7, 8, 9}},
    };
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    std::vector<clp_s::ArchiveStats> archive_stats;
    REQUIRE_NOTHROW(
            archive_stats = compress_archive(
                    get_test_input_local_path(cTestSearchInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false,
                    std::nullopt,
                    cTargetEncodedSizeForcingArchiveSplit
            )
    );
    REQUIRE(archive_stats.size() > 1);

    size_t num_log_events{0};
    for (auto const& stats : archive_stats) {
        num_log_events += stats.get_num_log_events();
    }
    REQUIRE(cNumLogEventsInInputFile == num_log_events);

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

// The string space class drives the storage-class shortcuts: a literal whose string interpretation
// contains no space can never equal a `ClpString` value, and one that contains a space can never
// equal a `VarString` value. A wildcard without a literal space may match either class.
TEST_CASE("clp-s-search-string-space-class", "[clp-s][search]") {
    using clp_s::search::ast::Literal;
    using clp_s::search::ast::StringSpaceClass;
    using clp_s::search::ast::TimestampLiteral;
    using clp_s::search::ast::ValueLiteral;

    auto const check_class = [](std::shared_ptr<Literal> const& literal,
                                std::optional<StringSpaceClass> expected) -> void {
        REQUIRE(expected == literal->get_string_space_class());
    };

    check_class(ValueLiteral::create_from_string("word"), StringSpaceClass::ContainsNoSpace);
    check_class(ValueLiteral::create_from_string("two words"), StringSpaceClass::ContainsSpace);
    check_class(ValueLiteral::create_from_string("w*"), StringSpaceClass::MayContainSpace);
    check_class(ValueLiteral::create_from_string("a *b"), StringSpaceClass::ContainsSpace);
    check_class(ValueLiteral::create_from_string(R"(a\*b)"), StringSpaceClass::ContainsNoSpace);
    check_class(ValueLiteral::create_from_string("null"), StringSpaceClass::ContainsNoSpace);

    check_class(ValueLiteral::create_from_int(42), StringSpaceClass::ContainsNoSpace);
    check_class(ValueLiteral::create_from_float(4.2), StringSpaceClass::ContainsNoSpace);
    check_class(ValueLiteral::create_from_bool(true), StringSpaceClass::ContainsNoSpace);

    check_class(TimestampLiteral::create(0), std::nullopt);
}

// Pins that a storage-class prune during schema matching only happens for a non-inverted `=`
// filter: `NOT s: abc` must still match records whose `s` is a `ClpString`, so the filter's
// definition set must not shrink.
TEST_CASE("clp-s-search-string-storage-class-pruning", "[clp-s][search]") {
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchPureWildcardFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false
            )
    );

    REQUIRE_NOTHROW(search(R"aa(s: abc)aa", false, {}));
    REQUIRE_NOTHROW(search(R"aa(NOT s: abc)aa", false, {5}));
    REQUIRE_NOTHROW(search(R"aa(a: "x y")aa", false, {}));
    REQUIRE_NOTHROW(search(R"aa(NOT a: "x y")aa", false, {0}));
}

TEST_CASE("clp-s-search-pure-wildcard-existence", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(*: *)aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(NOT *: *)aa", {}},
            {R"aa(*: null)aa", {1, 3}},
            {R"aa(NOT *: null)aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(NOT *: * OR e: y)aa", {3}},
            {R"aa(idx: 1 AND NOT *: *)aa", {}},
            {R"aa(NOT e: * AND *: null)aa", {1}},
    };
    auto const structurize_arrays = GENERATE(true, false);
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchPureWildcardFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    structurize_arrays
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

// `*` matches zero or more keys, and with zero keys it denotes the record itself, so `*: *` matches
// a record without any kv-pair and `NOT *: *` matches nothing. The record only counts for
// existence: it is no occurrence for `NOT *: null`. The records are compared as JSON, since the
// empty record has no `idx`.
TEST_CASE("clp-s-search-pure-wildcard-empty-record", "[clp-s][search]") {
    constexpr std::string_view cInputFile{"test_search_empty_record.jsonl"};
    // Copy-initialized, since brace-initializing a `nlohmann::json` from another wraps it in an
    // array.
    auto const record_with_idx = nlohmann::json{{std::string{cTestIdxKey}, 0}};
    auto const empty_record = nlohmann::json::object();
    std::vector<std::pair<std::string, std::vector<nlohmann::json>>> const queries_and_records{
            {R"aa(*: *)aa", {empty_record, record_with_idx}},
            {R"aa(NOT *: *)aa", {}},
            {R"aa(NOT *: null)aa", {record_with_idx}},
            {R"aa(NOT idx: *)aa", {empty_record}},
            {R"aa(NOT idx: * AND *: *)aa", {empty_record}},
    };
    auto const structurize_arrays = GENERATE(true, false);
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::nullopt,
                    false,
                    single_file_archive,
                    structurize_arrays
            )
    );

    for (auto const& [query, expected_records] : queries_and_records) {
        CAPTURE(query);
        auto const expr{standardize_query(parse_query(query))};
        std::vector<clp_s::VectorOutputHandler::QueryResult> results;
        for (auto const& entry : std::filesystem::directory_iterator(cTestSearchArchiveDirectory)) {
            search_archive(expr, false, open_archive_reader(entry.path()), results);
        }
        std::vector<nlohmann::json> records;
        for (auto const& result : results) {
            records.push_back(nlohmann::json::parse(result.message));
        }
        std::ranges::sort(records);
        REQUIRE(expected_records == records);
    }
}

// For `null` and existence filters every value at the key is an occurrence, including an object or
// an array, empty or not. Such a value isn't null, so `NOT k: null` matches it however the array is
// stored.
TEST_CASE("clp-s-search-null-against-containers", "[clp-s][search]") {
    constexpr std::string_view cInputFile{"test_search_null_containers.jsonl"};
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(k: null)aa", {0}},
            {R"aa(NOT k: null)aa", {1, 2, 3, 4, 5}},
            {R"aa(k: *)aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(NOT k: *)aa", {6}},
            {R"aa(k.*: *)aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(NOT k.*: null)aa", {1, 2, 3, 4, 5}},
    };
    auto const structurize_arrays = GENERATE(true, false);
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    structurize_arrays
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

// Pins how a pure wildcard resolves when no node in the archive has a type it can match: the
// filter never matches, whether or not it is inverted, just like any other column that resolves to
// no node. In particular `NOT *: "zzz"` must not be resolved as an always-true constant, which an
// enclosing AND would otherwise drop. Type-matching pure wildcards are included as a control.
TEST_CASE("clp-s-search-pure-wildcard-without-matching-node-type", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(*: "zzz")aa", {}},
            {R"aa(NOT *: "zzz")aa", {}},
            {R"aa(idx: 0 AND NOT *: "zzz")aa", {}},
            {R"aa(idx: 0 OR NOT *: "zzz")aa", {0}},
            {R"aa(*: 2.5)aa", {1}},
            {R"aa(NOT *: 2.5)aa", {0, 2, 3}},
            {R"aa(*: *)aa", {0, 1, 2, 3}},
            {R"aa(NOT *: null)aa", {0, 1, 2, 3}},
    };
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchNoStringsFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

TEST_CASE("clp-s-search-structurized-arrays", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {"*.Nonexistent > 1000", {}},
            {"*.Nonexistent: *", {}},
            {"nested.Nonexistent > 1000", {}},
            {"nested.*.Nonexistent > 1000", {}},
            {"arr.Nonexistent > 1000", {}},
            {"objs.Nonexistent: 5", {}},
            {"objs.c.Nonexistent: 7", {}},
            {"*.Value > 1000", {}},
            {"objs: 5", {}},
            {"nested > 1000", {0}},
            {"*.nested > 1000", {0}},
            {"nested.* > 1000", {0}},
            {"nested: *", {0, 1}},
            {"arr > 1000", {2}},
            {"arr.* > 1000", {2}},
            {"objs.b: 5", {3}},
            {"*.b: 5", {3}},
            {"objs.*: 5", {3}},
            {"objs.c: 7", {3}},
            {"*.c: 7", {3}},
            {"*.Port > 1000", {4}}
    };
    auto const single_file_archive{GENERATE(true, false)};
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path("test_search_structurized_arrays.jsonl"),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    true
            )
    );
    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

// A key within a structurized array's elements gets one MPT node per value type, so one schema can
// hold several nodes for the same column (e.g. `arr.k` as both a ClpString and a VarString). A
// filter must be evaluated against every such node: a value filter holds if any element matches,
// and an inverted value filter holds only if no element matches. Both require an element whose type
// is compatible with the operand, so `NOT arr.k: plain` and `NOT arr.k: pla*` drop idx 4 and 5
// (`arr.k` only numeric, and neither pattern can match numeric text).
TEST_CASE("clp-s-search-structurized-array-mixed-types", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(arr.k: plain)aa", {0, 1, 2, 3}},
            {R"aa(arr.k: "a b")aa", {0, 1, 2}},
            {R"aa(arr.k: pla*)aa", {0, 1, 2, 3}},
            {R"aa(arr.k: "*b")aa", {0, 1, 2}},
            {R"aa(arr.k: gamma)aa", {2}},
            {R"aa(arr.k > 2)aa", {4, 5, 6, 7}},
            {R"aa(arr.k < 2)aa", {4, 5}},
            {R"aa(arr.k: 3)aa", {4, 5}},
            {R"aa(arr.k: 1.5)aa", {4, 5}},
            {R"aa(arr.k: 5)aa", {6, 7}},
            {R"aa(arr.k: x)aa", {6, 7}},
            {R"aa(arr.k: true)aa", {8}},
            {R"aa(arr.k: *)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8}},
            {R"aa(NOT arr.k: pla*)aa", {6, 7, 8}},
            {R"aa(NOT arr.k: "*b")aa", {3, 6, 7, 8}},
            {R"aa(NOT arr.k > 2)aa", {}},
            {R"aa(NOT arr.k > 4)aa", {4, 5}},
            {R"aa(NOT arr.k < 2)aa", {6, 7}},
            {R"aa(NOT arr.k: plain)aa", {6, 7, 8}},
            {R"aa(NOT arr.k: "a b")aa", {3, 6, 7, 8}},
            {R"aa(NOT arr.k: 42)aa", {0, 1, 2, 3, 4, 5, 6, 7, 8}},
            {R"aa(NOT arr.k: 3)aa", {0, 1, 2, 3, 6, 7, 8}},
            {R"aa(NOT arr.k: *)aa", {9}},
            {R"aa(arr.k: plain AND arr.k: "a b")aa", {0, 1, 2}},
            {R"aa(arr.k: gamma OR arr.k: 5)aa", {2, 6, 7}},
            {R"aa(NOT (arr.k: pla* OR arr.k: 5))aa", {8}},
    };
    auto const single_file_archive{GENERATE(true, false)};
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path("test_search_structurized_array_mixed_types.jsonl"),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    true
            )
    );
    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

TEST_CASE("clp-s-search-clpp", "[clp-s][search][clpp]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(arr.b > 1000)aa", {7, 8}},
            {R"aa(var_string: *)aa", {9}},
            {R"aa(idx: * AND NOT idx: null AND idx: 0)aa", {0}},
            {R"aa(one > 0.9 AND one < 1.1 AND one: 1.0)aa", {13}},
            {R"aa(msg: *)aa", {1, 2, 3, 4, 5, 6}},
            {R"aa(NOT msg: *)aa", {0, 7, 8, 9, 10, 11, 12, 13, 14}},
            {R"aa(shape(msg): *)aa", {1, 2, 3, 4, 5, 6}},
            {R"aa(NOT shape(msg): "xxx")aa", {1, 2, 3, 4, 5, 6}},
            // A column that is structurized nowhere has no shape, so a `shape()` filter on it is
            // undefined for every record.
            {R"aa(shape(idx): *)aa", {}},
            {R"aa(NOT shape(idx): *)aa", {}},
            {R"aa(shape(absent_key): *)aa", {}},
            {R"aa(idx: 0 OR NOT shape(idx): *)aa", {0}},
            // A wildcard-free query the parsing spec wouldn't structurize can't match a
            // StructurizedText, so it is resolved without decomposition.
            {R"aa(msg: "xxx")aa", {}},
            {R"aa(NOT msg: "xxx")aa", {1, 2, 3, 4, 5, 6}},
            // Records 7, 8, 13 and 14 have no value compatible with a string, so the filter is
            // undefined on them and `NOT` doesn't match.
            {R"aa(NOT *: "zzz")aa", {0, 1, 2, 3, 4, 5, 6, 9, 10, 11, 12}},
            {R"aa(idx: 0 OR NOT msg: "xxx")aa", {0, 1, 2, 3, 4, 5, 6}}
    };
    std::vector<std::pair<std::string, std::vector<int64_t>>> const decomposed_queries_and_results{
            {R"aa(msg: "Msg 1: \"Abc123\"")aa", {1}},
            {R"aa(msg: "*Abc123*")aa", {1, 2, 3, 4, 5, 6}},
            {R"aa(NOT msg: "Msg 1*")aa", {2, 3, 4, 5, 6}},
            {R"aa(NOT msg: "xx:xx")aa", {1, 2, 3, 4, 5, 6}}
    };
    auto const single_file_archive = GENERATE(true, false);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    compress_and_search_clpp(
            get_test_input_local_path(cTestSearchInputFile),
            single_file_archive,
            queries_and_results,
            decomposed_queries_and_results
    );

    // The decomposition paths only distinguish `=` from `NOT =`, so a `!=` filter (which KQL cannot
    // express) against a decomposable column is rejected rather than silently evaluated as `=`.
    {
        using namespace clp_s::search::ast;
        auto column{ColumnDescriptor::create_from_escaped_tokens({"msg"}, "")};
        auto operand{ValueLiteral::create_from_string("Msg 1*")};
        auto neq_expr{FilterExpr::create(column, FilterOperation::NEQ, operand)};
        REQUIRE_THROWS_WITH(
                search(neq_expr, false, {}),
                Catch::Matchers::ContainsSubstring("`!=` is not supported")
        );
    }
}

// Tests column resolution when a key maps to several MPT nodes of different types, at least one of
// which is decomposable. The filter must be expanded over every matched node rather than bound to
// just one of them, with the per-node filters combined so that the original query's semantics are
// preserved.
//
// In the test input, `msg` is a StructurizedText node (idx 0 and idx 7), an Integer node (idx 1),
// an UnstructuredArray node (idx 5) and an UnstructurizedText node (idx 6), and `nested.msg` is a
// StructurizedText node (idx 3) and an Integer node (idx 4); idx 2 has no `msg` at all. The cases
// below cover value, inverted-value, existence, wildcard-path, and shape() filters over these
// nodes. An inverted value filter requires a compatible occurrence: `NOT msg: "Msg 0*"` drops
// idx 1 (`msg` is only an Integer the pattern can't match) and idx 5 (an array with no string
// element). Value filters against StructurizedText require decomposition support and must fail
// cleanly without it, unless the value has no wildcards and the parsing spec wouldn't structurize
// it (it then can't match any StructurizedText, so no decomposition is attempted).
TEST_CASE("clp-s-search-clpp-mixed-type-columns", "[clp-s][search][clpp]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(msg: *)aa", {0, 1, 5, 6, 7}},
            {R"aa(NOT msg: *)aa", {2, 3, 4}},
            {R"aa(*.msg: *)aa", {0, 1, 3, 4, 5, 6, 7}},
            {R"aa(NOT *.msg: *)aa", {2}},
            {R"aa(shape(msg): *)aa", {0, 7}},
            {R"aa(NOT shape(msg): "xxx")aa", {0, 7}},
            {R"aa(msg: 42)aa", {1}},
            {R"aa(msg: 2)aa", {5}},
            {R"aa(msg: plain)aa", {6}},
            {R"aa(NOT msg: 42)aa", {0, 5, 6, 7}},
            {R"aa(NOT msg: plain)aa", {0, 7}},
            {R"aa(*.msg: 7)aa", {4}},
    };
    // `NOT *: plain` is also expanded over the `msg.key_value` ParentRule node, which is never
    // narrowed by the structurization decision and so still requires decomposition.
    std::vector<std::pair<std::string, std::vector<int64_t>>> const decomposed_queries_and_results{
            {R"aa(msg: "Msg 0*")aa", {0}},
            {R"aa(NOT msg: "Msg 0*")aa", {6, 7}},
            {R"aa(NOT (msg: "Msg 0*" OR msg: "Msg 1*"))aa", {6, 7}},
            {R"aa(NOT msg: "two words")aa", {0, 6}},
            {R"aa(NOT *.msg: "Msg 0*")aa", {3, 6, 7}},
            // idx 1, 4 and 5 have no value compatible with a string (idx 5's array has no string
            // element), so a string-pattern filter is undefined on them and `NOT *: ...` drops
            // them.
            {R"aa(NOT *: "Msg 0*")aa", {2, 3, 6, 7}},
            {R"aa(NOT *: plain)aa", {0, 2, 3, 7}},
            {R"aa(NOT *: "two words")aa", {0, 2, 3, 6}},
    };
    auto const single_file_archive = GENERATE(true, false);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    compress_and_search_clpp(
            get_test_input_local_path(cTestSearchMixedTypesFile),
            single_file_archive,
            queries_and_results,
            decomposed_queries_and_results
    );
}

// With `--structurize-arrays`, a key within an array's elements gets one MPT node per value type,
// and in the clpp flavour one of them can be a StructurizedText (`"a b 123"` contains a delimiter),
// alongside an UnstructurizedText (`"plain"`, `"x"`) and an Integer. A filter whose column matches
// a decomposable node is expanded over every matched node by `build_multi_node_filter`, so one
// schema can hold several of the expanded nodes. A value filter holds if any node's value matches,
// and an inverted value filter (which still requires the key to exist) holds only if no node's
// value matches, i.e. the per-node negations are AND-ed within each schema rather than OR-ed.
TEST_CASE("clp-s-search-clpp-structurized-array-mixed-types", "[clp-s][search][clpp]") {
    constexpr std::string_view cInputFile{"test_search_clpp_structurized_array_mixed_types.jsonl"};
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(arr.k: plain)aa", {0, 1, 2}},
            {R"aa(arr.k: x)aa", {3, 4}},
            {R"aa(arr.k: 5)aa", {3, 4, 5}},
            {R"aa(arr.k: *)aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(NOT arr.k: *)aa", {6}},
            {R"aa(shape(arr.k): *)aa", {0, 1, 5}},
            {R"aa(NOT shape(arr.k): *)aa", {}},
            {R"aa(NOT arr.k: plain)aa", {3, 4, 5}},
            {R"aa(NOT arr.k: x)aa", {0, 1, 2, 5}},
            {R"aa(NOT arr.k: 5)aa", {0, 1, 2}},
            {R"aa(NOT arr.k: nomatch)aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(NOT (arr.k: plain OR arr.k: 5))aa", {}},
            {R"aa(NOT (arr.k: x OR arr.k: 5))aa", {0, 1, 2}},
    };
    std::vector<std::pair<std::string, std::vector<int64_t>>> const decomposed_queries_and_results{
            {R"aa(arr.k: "a b 123")aa", {0, 1, 5}},
            {R"aa(arr.k: "a b *")aa", {0, 1, 5}},
            {R"aa(NOT arr.k: "a b 123")aa", {2, 3, 4}},
            {R"aa(NOT arr.k: "a b *")aa", {2, 3, 4}},
            {R"aa(NOT arr.k: "a b 999")aa", {0, 1, 2, 3, 4, 5}},
    };
    auto const single_file_archive = GENERATE(true, false);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    compress_and_search_clpp(
            get_test_input_local_path(cInputFile),
            single_file_archive,
            queries_and_results,
            decomposed_queries_and_results,
            true
    );
}

// In the clpp flavour, `clpp::ParsingSpec::should_structurize` decides whether a string becomes a
// StructurizedText or an UnstructurizedText, for top-level fields and for strings in structurized
// arrays alike. This test pins the current rule (a string is structurized iff it contains a
// delimiter of the parsing spec) against the heuristic spec: `kv` is a StructurizedText at idx 0
// and 1 and an UnstructurizedText at idx 2; `word` is an UnstructurizedText at idx 0 and 1 and a
// StructurizedText at idx 2 (a space is a delimiter). A clpp archive never contains ClpString or
// VarString nodes, and a clp-s archive never contains StructurizedText or UnstructurizedText nodes.
TEST_CASE("clp-s-search-clpp-structurization-decision", "[clp-s][search][clpp]") {
    constexpr std::string_view cInputFile{"test_search_clpp_delimiters.jsonl"};
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(shape(kv): *)aa", {0, 1}},
            {R"aa(NOT shape(kv): *)aa", {}},
            {R"aa(kv: plain)aa", {2}},
            {R"aa(NOT kv: plain)aa", {0, 1}},
            {R"aa(shape(word): *)aa", {2}},
            {R"aa(word: nodelimiter)aa", {0}},
            {R"aa(NOT word: nodelimiter)aa", {1, 2}},
            {R"aa(shape(arr): *)aa", {0}},
            {R"aa(arr: nodelimiter)aa", {0}},
            {R"aa(arr: another)aa", {1}},
    };
    std::vector<std::pair<std::string, std::vector<int64_t>>> const decomposed_queries_and_results{
            {R"aa(kv: "key:value")aa", {0}},
            {R"aa(kv: "key=value")aa", {1}},
            {R"aa(NOT kv: "key:value")aa", {1, 2}},
            {R"aa(word: "with space")aa", {2}},
            {R"aa(arr: "key:value")aa", {0}},
    };
    auto const single_file_archive = GENERATE(true, false);
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    true,
                    get_heuristic_parsing_spec_path()
            )
    );
    search_clpp(queries_and_results, decomposed_queries_and_results);

    auto const clpp_node_types{collect_node_types(cTestSearchArchiveDirectory)};
    REQUIRE(clpp_node_types.contains(clp_s::NodeType::StructurizedText));
    REQUIRE(clpp_node_types.contains(clp_s::NodeType::UnstructurizedText));
    REQUIRE_FALSE(clpp_node_types.contains(clp_s::NodeType::ClpString));
    REQUIRE_FALSE(clpp_node_types.contains(clp_s::NodeType::VarString));

    std::filesystem::remove_all(cTestSearchArchiveDirectory);
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    true
            )
    );
    auto const clps_node_types{collect_node_types(cTestSearchArchiveDirectory)};
    REQUIRE(clps_node_types.contains(clp_s::NodeType::ClpString));
    REQUIRE(clps_node_types.contains(clp_s::NodeType::VarString));
    REQUIRE_FALSE(clps_node_types.contains(clp_s::NodeType::StructurizedText));
    REQUIRE_FALSE(clps_node_types.contains(clp_s::NodeType::UnstructurizedText));
}

// An UnstructurizedText carries no invariant about its content beyond not being structurized by the
// parsing spec; in particular it may contain a space. With a spec whose delimiters include neither
// a space nor `:`, `"with space"` and `"key:value"` are UnstructurizedTexts (only `"key=value"` is
// structurized), and both positive and negated equality filters on them must match exactly.
TEST_CASE("clp-s-search-clpp-spec-without-space-delimiter", "[clp-s][search][clpp]") {
    constexpr std::string_view cInputFile{"test_search_clpp_delimiters.jsonl"};
    constexpr std::string_view cSpecFile{"test-clp-s-no-space-delimiter-spec.txt"};
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(word: "with space")aa", {2}},
            {R"aa(NOT word: "with space")aa", {0, 1}},
            {R"aa(word: "with*")aa", {2}},
            {R"aa(NOT word: "with*")aa", {0, 1}},
            {R"aa(kv: "key:value")aa", {0}},
            {R"aa(NOT kv: "key:value")aa", {1, 2}},
            {R"aa(arr: "key:value")aa", {0}},
            {R"aa(shape(kv): *)aa", {1}},
            {R"aa(NOT shape(kv): *)aa", {}},
            {R"aa(*: "with space")aa", {2}},
            {R"aa(NOT *: "with space")aa", {0, 1}},
    };
    auto const single_file_archive = GENERATE(true, false);
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{
            {std::string{cTestSearchArchiveDirectory}, std::string{cSpecFile}}
    };
    {
        std::ofstream spec_writer{std::string{cSpecFile}};
        spec_writer << "delimiters: \"\\t\\r\\n=\"\n\nnum: \"\\d+\"\n";
    }

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    true,
                    std::filesystem::path{cSpecFile}
            )
    );
    search_clpp(queries_and_results, {});

    auto const node_types{collect_node_types(cTestSearchArchiveDirectory)};
    REQUIRE(node_types.contains(clp_s::NodeType::StructurizedText));
    REQUIRE(node_types.contains(clp_s::NodeType::UnstructurizedText));
    REQUIRE_FALSE(node_types.contains(clp_s::NodeType::ClpString));
    REQUIRE_FALSE(node_types.contains(clp_s::NodeType::VarString));
}

/**
 * Tests occurrence-bound text and parent-rule filters, including repeated rules, leafless texts,
 * shared leaf paths, and nested arrays. Explicit leaf filters retain any-occurrence semantics.
 * Repeated schemas check per-record values and repeated matches must not duplicate results.
 * Numeric wildcard conjunctions also exercise the QueryRunner fallback.
 */
TEST_CASE("clp-s-search-clpp-precise-occurrences", "[clp-s][search][clpp]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(edge.int_fallback >= 2 AND edge.int_fallback <= 2)aa", {0, 2}},
            {R"aa(pairs.key_value.key: a AND pairs.key_value.int_value: 2)aa", {9, 11}},
    };
    std::vector<std::pair<std::string, std::vector<int64_t>>> const decomposed_queries_and_results{
            {R"aa(edge: "my edge case 2")aa", {0, 2}},
            {R"aa(NOT edge: "my edge case 2")aa", {1}},
            {R"aa(zero_first: "no variables here")aa", {3, 5}},
            {R"aa(zero_first: "my edge case 5")aa", {3}},
            {R"aa(zero_last: "my edge case 5")aa", {4}},
            {R"aa(NOT zero_first: "no variables here")aa", {}},
            {R"aa(NOT zero_last: "my edge case 5")aa", {6}},
            {R"aa(shapes: "beta 22")aa", {7}},
            {R"aa(shapes: "alpha 22")aa", {}},
            {R"aa(shapes: "beta 11")aa", {}},
            {R"aa(pairs: "b=2")aa", {9}},
            {R"aa(pairs: "a=2")aa", {11}},
            {R"aa(pairs.key_value: "a=2")aa", {11}},
            {R"aa(NOT pairs.key_value: "a=2")aa", {9, 10}},
            {R"aa(repeated: "a=3 b=4")aa", {12}},
            {R"aa(repeated: "a=1 b=4")aa", {}},
            {R"aa(repeated.key_value: "b=4")aa", {12}},
            {R"aa(repeated.key_value: "a=2")aa", {}},
            {R"aa(repeated.key_value: "a=4")aa", {}},
            {R"aa(NOT repeated.key_value: "b=4")aa", {13}},
            {R"aa(variables: "role=bob")aa", {14}},
            {R"aa(variables: "user=bob")aa", {16}},
            {R"aa(variable_shapes: "beta user=bob")aa", {19}},
            {R"aa(variable_shapes: "beta user=alice")aa", {}},
            {R"aa(groups.messages: "nested 3")aa", {17}},
            {R"aa(NOT groups.messages: "nested 2")aa", {18}},
            {R"aa(repeated: "a=1 b=4" AND repeated.key_value.int_value: 4*)aa", {}},
            {R"aa(repeated: "a=3 b=4" AND repeated.key_value.int_value: 4*)aa", {12}},
            {R"aa(NOT repeated.key_value: "b=4" AND repeated.key_value.int_value: 8*)aa", {13}},
    };
    auto const single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchClppOccurrencesFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    true,
                    get_heuristic_parsing_spec_path()
            )
    );

    CAPTURE(single_file_archive);
    search_clpp(queries_and_results, decomposed_queries_and_results);
}

/**
 * Parent-rule interpretations sharing a leaf position must be grouped across surrounding text
 * shapes, without losing any schema/occurrence pairs. Reusing a shape with a different value also
 * checks that the grouped interpretation still applies its leaf constraints during search.
 */
TEST_CASE("clp-s-search-clpp-grouped-shapes", "[clp-s][search][clpp]") {
    constexpr std::string_view cInputFile{"test_search_clpp_grouped_shapes.jsonl"};
    constexpr size_t cNumTextShapes{8};
    // The record reusing the first text shape with a different leaf value.
    constexpr int64_t cReusedShapeRecordId{cNumTextShapes};
    auto const single_file_archive = GENERATE(true, false);
    CAPTURE(single_file_archive);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cInputFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false,
                    get_heuristic_parsing_spec_path()
            )
    );

    std::vector<int64_t> matching_record_ids;
    for (size_t idx{0}; idx < cNumTextShapes; ++idx) {
        matching_record_ids.push_back(static_cast<int64_t>(idx));
    }
    search_clpp(
            {},
            {{R"aa(message.key_value: "a=1")aa", matching_record_ids},
             {R"aa(message.key_value: "a=1" AND message: "alpha*")aa", {0}},
             {R"aa(message.key_value: "a=2" AND message: "alpha*")aa", {cReusedShapeRecordId}}}
    );
    if (false == clpp::supports_decomposition()) {
        return;
    }

    size_t archive_count{0};
    for (auto const& entry : std::filesystem::directory_iterator(cTestSearchArchiveDirectory)) {
        ++archive_count;
        clp_s::ArchiveReader archive_reader{
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = entry.path().string()
                },
                clp_s::ArchiveReader::Options{}
        };
        REQUIRE(false == archive_reader.read_metadata().has_error());
        std::optional<clp_s::mpt_node_id_t> message_node_id;
        for (auto const& node : archive_reader.get_schema_tree()->get_nodes()) {
            if (clp_s::NodeType::StructurizedText == node.get_type()
                && "message" == node.get_key_name())
            {
                REQUIRE(false == message_node_id.has_value());
                message_node_id = node.get_id();
            }
        }
        if (false == message_node_id.has_value()) {
            FAIL("The grouped-shapes fixture has no message StructurizedText node");
            return;
        }

        clp_s::search::ClppMatcher matcher{&archive_reader, true};
        auto const result{matcher.decompose_query(message_node_id.value(), "a=1", "key_value")};
        REQUIRE(false == result.has_error());
        auto const& interpretations{result.value()};
        REQUIRE(1 == interpretations.size());
        auto const& occurrences{interpretations.front().occurrences};
        REQUIRE(cNumTextShapes == occurrences.size());
        REQUIRE(cNumTextShapes == archive_reader.get_schema_map()->size());
        for (auto const& [schema_id, _] : *archive_reader.get_schema_map()) {
            CAPTURE(schema_id);
            REQUIRE(occurrences.contains(schema_id));
            REQUIRE(std::vector<size_t>{0} == occurrences.at(schema_id));
        }
    }
    REQUIRE(1 == archive_count);
}

/**
 * A leaf rule's value can be stored with a different node type depending on its lexeme, so one
 * log shape can map to schemas that store the same leaf position with different node types:
 * FormattedFloat/DictionaryFloat for `latency`, Integer/UnstructurizedText (an out-of-range
 * integer) for `count`. Within `pair`, the two `int_value` leaves share one Integer node and one
 * UnstructurizedText node, at swapped positions in idx 4 and idx 5.
 *
 * Each decomposed leaf filter must only be bound to the schemas storing its node at its leaf
 * position. A value matching neither type variant (`latency=2.5`, `count=7`) must not match, and
 * its negation must match every record.
 */
TEST_CASE("clp-s-search-clpp-mixed-leaf-encodings", "[clp-s][search][clpp]") {
    constexpr std::string_view cInputFile{"test_search_clpp_mixed_leaf_encodings.jsonl"};
    std::vector<std::pair<std::string, std::vector<int64_t>>> const decomposed_queries_and_results{
            {R"aa(msg: "request done latency=1.5 status ok")aa", {0}},
            {R"aa(msg: "request done latency=1.00000000000000000001 status ok")aa", {1}},
            {R"aa(msg: "request done latency=2.5 status ok")aa", {}},
            {R"aa(NOT msg: "request done latency=1.5 status ok")aa", {1, 2, 3, 4, 5}},
            {R"aa(NOT msg: "request done latency=2.5 status ok")aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(msg: "request done count=5 status ok")aa", {2}},
            {R"aa(msg: "request done count=99999999999999999999 status ok")aa", {3}},
            {R"aa(msg: "request done count=7 status ok")aa", {}},
            {R"aa(NOT msg: "request done count=5 status ok")aa", {0, 1, 3, 4, 5}},
            {R"aa(NOT msg: "request done count=99999999999999999999 status ok")aa",
             {0, 1, 2, 4, 5}},
            {R"aa(NOT msg: "request done count=7 status ok")aa", {0, 1, 2, 3, 4, 5}},
            {R"aa(msg: "pair x=5 y=99999999999999999999")aa", {4}},
            {R"aa(msg: "pair x=99999999999999999999 y=5")aa", {5}},
            {R"aa(NOT msg: "pair x=5 y=99999999999999999999")aa", {0, 1, 2, 3, 5}},
            {R"aa(msg.key_value: "x=5")aa", {4}},
            {R"aa(msg.key_value: "y=5")aa", {5}},
            {R"aa(NOT msg.key_value: "x=5")aa", {0, 1, 2, 3, 5}},
    };
    auto const single_file_archive = GENERATE(true, false);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    compress_and_search_clpp(
            get_test_input_local_path(cInputFile),
            single_file_archive,
            {},
            decomposed_queries_and_results
    );

    auto const node_types{collect_node_types(cTestSearchArchiveDirectory)};
    REQUIRE(node_types.contains(clp_s::NodeType::FormattedFloat));
    REQUIRE(node_types.contains(clp_s::NodeType::DictionaryFloat));
    REQUIRE(node_types.contains(clp_s::NodeType::Integer));
    REQUIRE(node_types.contains(clp_s::NodeType::UnstructurizedText));

    if (false == clpp::supports_decomposition()) {
        return;
    }
    for (auto const& [query, _] : decomposed_queries_and_results) {
        check_decomposed_leaf_bindings(query);
    }
}

TEST_CASE("clp-s-search-formatted-float", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> queries_and_results{
            {R"aa(NOT formattedFloatValue: 0)aa", {0, 1, 2, 6, 7, 8, 9, 10, 11, 12}},
            {R"aa(formattedFloatValue: 0)aa", {3, 4, 5}},
            {R"aa(formattedFloatValue: 1e-16)aa", {6, 7}},
            {R"aa(formattedFloatValue > 0.00)aa", {6, 7, 8, 9, 10, 11, 12}},
            {R"aa(formattedFloatValue > 5000.000000000001)aa", {12}},
            {R"aa(formattedFloatValue > 100.0)aa", {9, 10, 11, 12}},
            {R"aa(formattedFloatValue > 1e2)aa", {9, 10, 11, 12}},
            {R"aa(formattedFloatValue < 0.00 AND formattedFloatValue >= -0.01)aa", {1, 2}},
            {R"aa(idx: 0 AND NOT formattedFloatValue: -1000.0)aa", {}},
            {R"aa(msg: "xxx" AND formattedFloatValue: 3000.0)aa", {}},
            {R"aa(msg: "xxx" OR formattedFloatValue: 3000.0)aa", {0, 9}},
            {R"aa(formattedFloatValue: *E3)aa", {0, 9, 11, 12}},
            {R"aa(formattedFloatValue: 0.000000E*)aa", {3, 4, 5}},
            {R"aa(formattedFloatValue: 2.0*)aa", {8}},
            {R"aa(formattedFloatValue: *1.000000E-*)aa", {1, 2, 6}},
            {R"aa(NOT formattedFloatValue: *E*)aa", {7, 8}}
    };
    auto const single_file_archive = GENERATE(true, false);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    constexpr bool retain_float_format{true};
    compress_and_search_float(retain_float_format, single_file_archive, queries_and_results);

    // Numeric wildcards obey case sensitivity like string wildcards do.
    REQUIRE_NOTHROW(search(R"aa(formattedFloatValue: *e3)aa", false, {}));
    REQUIRE_NOTHROW(search(R"aa(formattedFloatValue: *e3)aa", true, {0, 9, 11, 12}));

    std::shared_ptr<clp_s::search::ast::Expression> expr{nullptr};
    REQUIRE_NOTHROW(expr = create_first_record_match_metadata_query());
    REQUIRE_NOTHROW(search(expr, false, {0}));
}

TEST_CASE("clp-s-search-unformatted-float-wildcard", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> const queries_and_results{
            {R"aa(formattedFloatValue: 1e-1*)aa", {6, 7}},
            {R"aa(formattedFloatValue: *.000000000001)aa", {11}},
            {R"aa(formattedFloatValue: -0.0*)aa", {1}},
            {R"aa(formattedFloatValue: *000)aa", {0, 9, 10}},
            {R"aa(NOT formattedFloatValue: *e*)aa", {0, 1, 3, 4, 5, 8, 9, 10, 11, 12}}
    };
    auto const single_file_archive = GENERATE(true, false);
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    constexpr bool retain_float_format{false};
    compress_and_search_float(retain_float_format, single_file_archive, queries_and_results);
}

TEST_CASE("clp-s-search-float-timestamp", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> queries_and_results{
            {R"aa(timestamp < timestamp("1759417024.4"))aa", {0, 1, 2}},
            {R"aa(timestamp > timestamp("1759417023.1"))aa", {0, 1, 2}},
            {R"aa(timestamp > timestamp("1759417024"))aa", {0, 1, 2}},
            {R"aa(timestamp > timestamp("1759417024.1") AND )aa"
             R"aa(timestamp < timestamp("1759417024.3"))aa",
             {1}}
    };
    auto single_file_archive = GENERATE(true, false);
    auto retain_float_format = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchFloatTimestampFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestTimestampKey},
                    retain_float_format,
                    single_file_archive,
                    false
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

TEST_CASE("clp-s-search-epoch-timestamp", "[clp-s][search]") {
    std::vector<std::pair<std::string, std::vector<int64_t>>> queries_and_results{
            {R"aa(timestamp < timestamp("1759417024400"))aa", {0, 1, 2}},
            {R"aa(timestamp > timestamp("1759417023100"))aa", {0, 1, 2}},
            {R"aa(timestamp > timestamp("1759417024000"))aa", {0, 1, 2}},
            {R"aa(timestamp > timestamp("1759417024100") AND )aa"
             R"aa(timestamp < timestamp("1759417024300"))aa",
             {1}},
            {R"aa(timestamp > timestamp("1759417024.299"))aa", {2}}
    };
    auto single_file_archive = GENERATE(true, false);

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchIntTimestampFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestTimestampKey},
                    true,
                    single_file_archive,
                    false
            )
    );

    for (auto const& [query, expected_results] : queries_and_results) {
        CAPTURE(query);
        REQUIRE_NOTHROW(search(query, false, expected_results));
    }
}

// Dictionaries needed only by column readers are loaded after the tables section is opened. In a
// single-file archive this exercises the adaptor's buffering of skipped dictionary sections.
TEST_CASE("clp-s-search-reads-only-required-dictionaries", "[clp-s][search]") {
    using ReadDictionaries = clp_s::ArchiveReader::ReadDictionaries;
    auto const single_file_archive = GENERATE(true, false);
    // The final field is whether `SchemaMatch` should prove the query unmatchable and skip the
    // archive before any dictionary is read.
    std::vector<std::tuple<std::string, std::vector<int64_t>, ReadDictionaries, bool>> const
            queries_results_and_dictionaries{
                    {R"aa(b: null)aa", {1}, {}, false},
                    {R"aa(a: "x")aa", {0}, {.var_dict = true}, false},
                    {R"aa(c: 1)aa", {2}, {.var_dict = true, .array_dict = true}, false},
                    {R"aa(e: "y" OR c: 1)aa",
                     {2, 3},
                     {.var_dict = true, .array_dict = true},
                     false},
                    {R"aa(s: "abc 123")aa", {5}, {.var_dict = true, .log_type_dict = true}, false},
                    {R"aa(s: abc)aa", {}, {}, true},
                    {R"aa(a: "x y")aa", {}, {}, true},
                    // The pure wildcard also scans the unstructured array column, whose reader
                    // needs the array dictionary. The schema containing the `ClpString` column
                    // never loads the logtype dictionary because that class is skipped for a
                    // literal without a space.
                    {R"aa(*: "x")aa", {0}, {.var_dict = true, .array_dict = true}, false},
            };

    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};

    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchPureWildcardFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    single_file_archive,
                    false
            )
    );

    for (auto const& [query, expected_results, expected_dictionaries, expected_archive_pruned] :
         queries_results_and_dictionaries)
    {
        CAPTURE(query);
        auto const expr{standardize_query(parse_query(query))};

        std::vector<clp_s::VectorOutputHandler::QueryResult> results;
        for (auto const& entry : std::filesystem::directory_iterator(cTestSearchArchiveDirectory)) {
            auto const archive_reader = open_archive_reader(entry.path());
            REQUIRE(ReadDictionaries{} == archive_reader->get_read_dictionaries());

            auto match_pass = std::make_shared<clp_s::search::SchemaMatch>(archive_reader, true);
            auto archive_expr = expr->copy();
            REQUIRE_NOTHROW(archive_expr = match_pass->run(archive_expr));
            REQUIRE(nullptr != archive_expr);
            REQUIRE(ReadDictionaries{} == archive_reader->get_read_dictionaries());
            bool const archive_pruned{
                    nullptr
                    != std::dynamic_pointer_cast<clp_s::search::ast::EmptyExpr>(archive_expr)
            };
            REQUIRE(expected_archive_pruned == archive_pruned);
            if (archive_pruned) {
                // The query was proven unmatchable during schema matching, so the archive is
                // skipped before any dictionary is read.
                continue;
            }

            clp_s::search::Output output_pass(
                    match_pass,
                    archive_reader,
                    std::make_unique<clp_s::VectorOutputHandler>(results),
                    false
            );
            REQUIRE(output_pass.filter());
            REQUIRE(expected_dictionaries == archive_reader->get_read_dictionaries());

            if (expected_dictionaries.var_dict) {
                auto const first_dictionary{archive_reader->get_variable_dictionary()};
                auto const second_dictionary{archive_reader->get_variable_dictionary()};
                REQUIRE(first_dictionary == second_dictionary);
                REQUIRE(expected_dictionaries == archive_reader->get_read_dictionaries());
            }

            auto const schema_ids = archive_reader->get_schema_ids();
            auto const metadata_result = archive_reader->read_metadata();
            REQUIRE(metadata_result.has_value());
            REQUIRE(schema_ids == archive_reader->get_schema_ids());
            REQUIRE(expected_dictionaries == archive_reader->get_read_dictionaries());
        }
        validate_results(results, expected_results);
    }
}

TEST_CASE("clp-s-search-rejects-unreadable-required-dictionary", "[clp-s][search]") {
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchPureWildcardFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    false,
                    false
            )
    );

    auto const archive_entry{std::filesystem::directory_iterator(cTestSearchArchiveDirectory)};
    REQUIRE(archive_entry != std::filesystem::directory_iterator{});
    REQUIRE(archive_entry->is_directory());
    auto const var_dict_path{
            archive_entry->path().string()
            + std::string{static_cast<char const*>(clp_s::constants::cArchiveVarDictFile)}
    };
    std::filesystem::resize_file(var_dict_path, 0);
    REQUIRE_THROWS_AS(search("a: \"x\"", false, {0}), clp_s::ArchiveReader::OperationFailed);

    REQUIRE(std::filesystem::remove(var_dict_path));
    REQUIRE_THROWS_AS(search("a: \"x\"", false, {0}), clp_s::ArchiveReader::OperationFailed);
}

TEST_CASE("clp-s-archive-reader-adaptor-skips-checked-in-section-remainder", "[clp-s][search]") {
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchPureWildcardFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    true,
                    false
            )
    );

    auto const archive_entry{std::filesystem::directory_iterator(cTestSearchArchiveDirectory)};
    REQUIRE(archive_entry != std::filesystem::directory_iterator{});
    REQUIRE(archive_entry->is_regular_file());
    clp_s::ArchiveReaderAdaptor archive_reader_adaptor{
            clp_s::Path{
                    .source = clp_s::InputSource::Filesystem,
                    .path = archive_entry->path().string()
            },
            clp_s::NetworkAuthOption{}
    };
    REQUIRE(clp_s::ErrorCodeSuccess == archive_reader_adaptor.load_archive_metadata());

    auto const* const var_dict_section{
            static_cast<char const*>(clp_s::constants::cArchiveVarDictFile)
    };
    auto dictionary_reader{archive_reader_adaptor.checkout_reader_for_section(var_dict_section)};
    char byte{};
    size_t num_bytes_read{};
    REQUIRE(dictionary_reader->read(&byte, sizeof(byte), num_bytes_read));
    REQUIRE(sizeof(byte) == num_bytes_read);
    REQUIRE_NOTHROW(archive_reader_adaptor.checkin_reader_for_section(var_dict_section));
    dictionary_reader.reset();

    auto const tables_reader{archive_reader_adaptor.checkout_reader_for_section(
            static_cast<char const*>(clp_s::constants::cArchiveTablesFile)
    )};
    REQUIRE(nullptr != tables_reader);
    REQUIRE_NOTHROW(archive_reader_adaptor.checkin_reader_for_section(
            static_cast<char const*>(clp_s::constants::cArchiveTablesFile)
    ));
}

TEST_CASE("clp-s-search-truncated-single-file-archive", "[clp-s][search]") {
    TestOutputCleaner const test_cleanup{{std::string{cTestSearchArchiveDirectory}}};
    REQUIRE_NOTHROW(
            std::ignore = compress_archive(
                    get_test_input_local_path(cTestSearchPureWildcardFile),
                    std::string{cTestSearchArchiveDirectory},
                    std::string{cTestIdxKey},
                    false,
                    true,
                    false
            )
    );

    auto const archive_entry{std::filesystem::directory_iterator(cTestSearchArchiveDirectory)};
    REQUIRE(archive_entry != std::filesystem::directory_iterator{});
    REQUIRE(archive_entry->is_regular_file());
    auto const archive_size{std::filesystem::file_size(archive_entry->path())};
    REQUIRE(archive_size > 1);
    std::filesystem::resize_file(archive_entry->path(), archive_size - 1);

    clp_s::ArchiveReader archive_reader{
            clp_s::Path{
                    .source = clp_s::InputSource::Filesystem,
                    .path = archive_entry->path().string()
            },
            clp_s::ArchiveReader::Options{}
    };
    archive_reader.read_dictionaries_and_metadata();
    archive_reader.open_packed_streams();
    auto read_tables = [&]() -> void {
        for (auto const schema_id : archive_reader.get_schema_ids()) {
            std::ignore = archive_reader.read_schema_table(schema_id, false, true);
        }
    };
    REQUIRE_THROWS_AS(read_tables(), clp_s::TraceableException);
}
