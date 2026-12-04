#include "ColumnScan.hpp"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <optional>
#include <span>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include <string_utils/string_utils.hpp>
#include <ystdlib/containers/Array.hpp>
#include <ystdlib/error_handling/Result.hpp>

#include <clp/Query.hpp>
#include <clp_s/ColumnReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/filter/BitmapView.hpp>

#include "ast/AndExpr.hpp"
#include "ast/Expression.hpp"
#include "ast/FilterExpr.hpp"
#include "ast/FilterOperation.hpp"
#include "ast/Literal.hpp"
#include "ast/OrExpr.hpp"

using clp_s::search::ast::AndExpr;
using clp_s::search::ast::FilterExpr;
using clp_s::search::ast::FilterOperation;
using clp_s::search::ast::LiteralType;
using clp_s::search::ast::OrExpr;

namespace clp_s::search {
namespace {
constexpr size_t cNumBitsPerWord{sizeof(uint64_t) * 8};

/**
 * Whether a filter is applied to a bitmap with intersection (AND) or union (OR) semantics.
 */
enum class BitmapUpdateMode : uint8_t {
    // Only set bits are visited; visited bits are cleared where the filter does not match.
    Intersect,
    // Only unset bits are visited; visited bits are set where the filter matches.
    Union,
};

/**
 * Throws if the given result holds an error.
 *
 * @param result
 * @throws ColumnScan::OperationFailed if `result` holds an error.
 */
auto throw_on_error(ystdlib::error_handling::Result<void> result) -> void {
    if (result.has_error()) {
        throw ColumnScan::OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }
}

/**
 * Unwraps the value held by the given result.
 *
 * @tparam T
 * @param result
 * @return The value held by `result` on success.
 * @throws ColumnScan::OperationFailed if `result` holds an error.
 */
template <typename T>
[[nodiscard]] auto get_value_or_throw(ystdlib::error_handling::Result<T> result) -> T {
    if (result.has_error()) {
        throw ColumnScan::OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }
    return std::move(result.value());
}

/**
 * Compares a value against an operand using the given filter operation.
 *
 * @param operation Comparison operation to apply.
 * @param value Value read from a column.
 * @param operand Operand from the filter expression.
 * @return The result of the comparison.
 */
template <typename T>
[[nodiscard]] auto compare(FilterOperation operation, T value, T operand) -> bool;

/**
 * Checks whether the given filter operation is equality-based.
 *
 * @param operation Operation to check.
 * @return true for equality and inequality operations, false otherwise.
 */
[[nodiscard]] auto is_equality_operation(FilterOperation operation) -> bool;

/**
 * Finds the readers stored under a key in a reader map.
 *
 * @param reader_map
 * @param key
 * @return The readers stored under `key` in `reader_map`, or an empty vector if there are none.
 */
template <typename Key, typename Reader>
[[nodiscard]] auto
find_readers(std::unordered_map<Key, std::vector<Reader*>> const& reader_map, Key key)
        -> std::vector<Reader*> const&;

/**
 * Checks whether a CLP string value matches a query.
 *
 * @param reader Column reader containing the value to check.
 * @param query Query to match against.
 * @param message_index Message index to check.
 * @return Whether the message index's string value matches the query.
 */
[[nodiscard]] auto
clp_string_matches(ClpStringColumnReader* reader, clp::Query const& query, uint64_t message_index)
        -> bool;

/**
 * Applies a filter result that is the same for every row using word-level operations only.
 *
 * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where the
 * filter evaluates to true (intersect), or the bitmap with matching rows set (union).
 * @param mode
 * @param is_negated Whether the filter's effective value is negated.
 * @param match Whether the filter's predicate matches before inversion.
 */
auto apply_uniform_filter_result(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        bool match
) -> void;

/**
 * Evaluates a per-row predicate on every bit selected by the mode, only visiting rows that are
 * still relevant.
 *
 * @tparam RowPredicate
 * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where the
 * filter evaluates to true (intersect), or the bitmap with matching rows set (union).
 * @param mode
 * @param is_negated Whether the filter's effective value is negated.
 * @param row_predicate Returns whether the filter's predicate matches the given row before
 * inversion.
 * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
 */
template <typename RowPredicate>
auto apply_row_predicate_to_selected_bits(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        RowPredicate row_predicate
) -> void;

/**
 * Applies a filter over a basic typed column.
 *
 * @tparam BasicType The type of the extracted column value and operand.
 * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where the
 * filter evaluates to true (intersect), or the bitmap with matching rows set (union).
 * @param mode
 * @param is_negated Whether the filter's effective value is negated.
 * @param operation
 * @param readers Column readers to scan.
 * @param operand_value Operand from the filter expression.
 * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
 */
template <typename BasicType>
auto apply_basic_type_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        std::vector<BaseColumnReader*> const& readers,
        BasicType operand_value
) -> void;

/**
 * Applies a filter over a CLP string column.
 *
 * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where the
 * filter evaluates to true (intersect), or the bitmap with matching rows set (union).
 * @param mode
 * @param is_negated Whether the filter's effective value is negated.
 * @param operation Equality operation to apply.
 * @param readers Column readers to scan.
 * @param query Query to match against.
 * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
 */
auto apply_clp_string_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        std::vector<ClpStringColumnReader*> const& readers,
        clp::Query const& query
) -> void;

/**
 * Applies a filter over a variable string column.
 *
 * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where the
 * filter evaluates to true (intersect), or the bitmap with matching rows set (union).
 * @param mode
 * @param is_negated Whether the filter's effective value is negated.
 * @param operation Equality operation to apply.
 * @param readers Column readers to scan.
 * @param matching_vars Set of variable IDs that match the filter.
 * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
 */
auto apply_var_string_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        std::vector<VariableStringColumnReader*> const& readers,
        std::unordered_set<variable_dictionary_id_t> const& matching_vars
) -> void;

/**
 * Applies a filter over a timestamp column.
 *
 * @tparam TimestampReaderType
 * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where the
 * filter evaluates to true (intersect), or the bitmap with matching rows set (union).
 * @param mode
 * @param is_negated Whether the filter's effective value is negated.
 * @param operation
 * @param reader Timestamp column reader to scan.
 * @param operand_value Operand from the filter expression, encoded as epoch time.
 * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
 */
template <typename TimestampReaderType>
auto apply_timestamp_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        TimestampReaderType& reader,
        int64_t operand_value
) -> void;

/**
 * Evaluates a query expression tree once over every row of an ERT.
 *
 * The evaluator narrows (intersects) or extends (unions) a shared bitmap row by row. AND and OR
 * nodes short-circuit at the row level because operands are only evaluated on rows that are still
 * relevant. A mode switch between intersect and union uses a scratch bitmap taken from a pool
 * indexed by nesting depth.
 *
 * NOT is pushed down the tree (De Morgan) instead of being applied to a temporary copy of the
 * active rows. This is exact for the columns ColumnScan accepts: `can_build_filter` only admits
 * fully resolved columns, which are two-valued within an ERT (a missing reader is treated as
 * false), so the general three-valued search semantics never apply here.
 */
class RowFilterEvaluator {
public:
    // Constructors
    RowFilterEvaluator(
            ColumnScan::BasicReaderMap const* basic_readers,
            ColumnScan::ClpStringReaderMap const* clp_string_readers,
            ColumnScan::VarStringReaderMap const* var_string_readers,
            ColumnScan::TimestampReaderMap const* timestamp_readers,
            ColumnScan::PositionalReaderMaps const* positional_readers,
            DeprecatedDateStringColumnReader* deprecated_datestring_reader,
            ColumnScan::ClpQueryMap const* clp_queries,
            ColumnScan::VarMatchMap const* var_matches,
            size_t num_bits
    );

    // Methods
    /**
     * Narrows or extends a bitmap to the rows where a node evaluates to the expected value.
     *
     * In intersect mode, on return `bitmap` is intersected with the rows where the node's
     * effective value holds, and only rows set in `bitmap` on entry are evaluated. In union mode,
     * `bitmap` is unioned with those rows, and only rows unset on entry are evaluated.
     *
     * @param node
     * @param negate Whether the node's value is negated by an enclosing inversion. Combined with
     * the node's own inversion this determines the effective value and, for a composite, whether
     * it acts as an AND or an OR.
     * @param bitmap The bitmap to update. Returns it narrowed (intersect) or extended (union).
     * @param mode
     * @param scratch_depth The number of mode switches on the path from the root; selects the
     * scratch bitmap to use for a mode switch.
     * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
     * @throws Forwards `ast::ColumnDescriptor::get_bound_node_id`'s exceptions.
     */
    auto narrow_or_extend_bitmap_for_node(
            ast::Expression* node,
            bool negate,
            filter::BitmapView<uint64_t> bitmap,
            BitmapUpdateMode mode,
            size_t scratch_depth
    ) -> void;

private:
    // Methods
    /**
     * Applies a single filter to a bitmap.
     *
     * @pre `can_build_filter` has returned true for `filter` with the same query and
     * variable-match maps.
     *
     * @param filter
     * @param is_negated Whether the filter's effective value is negated.
     * @param bitmap The bitmap to update. Returns the bitmap further narrowed to the rows where
     * the filter evaluates to true (intersect), or the bitmap with matching rows set (union). In
     * intersect mode only set bits are evaluated; in union mode only unset bits are evaluated.
     * @param mode
     * @throws ColumnScan::OperationFailed if an internal bitmap operation fails.
     * @throws Forwards `ast::ColumnDescriptor::get_bound_node_id`'s exceptions.
     */
    auto apply_filter(
            FilterExpr* filter,
            bool is_negated,
            filter::BitmapView<uint64_t> bitmap,
            BitmapUpdateMode mode
    ) -> void;

    /**
     * Returns a view over the scratch bitmap for a given depth, growing the pool as needed.
     *
     * @param depth The scratch depth to fetch the bitmap for.
     * @return A view over the scratch bitmap at `depth`, growing the pool as needed.
     * @throws ColumnScan::OperationFailed if creating the view fails.
     */
    [[nodiscard]] auto get_scratch_bitmap(size_t depth) -> filter::BitmapView<uint64_t>;

    // Variables
    ColumnScan::BasicReaderMap const* m_basic_readers;
    ColumnScan::ClpStringReaderMap const* m_clp_string_readers;
    ColumnScan::VarStringReaderMap const* m_var_string_readers;
    ColumnScan::TimestampReaderMap const* m_timestamp_readers;
    ColumnScan::PositionalReaderMaps const* m_positional_readers;
    DeprecatedDateStringColumnReader* m_deprecated_datestring_reader{nullptr};
    ColumnScan::ClpQueryMap const* m_clp_queries;
    ColumnScan::VarMatchMap const* m_var_matches;
    size_t m_num_bits;
    size_t m_num_words;
    // Scratch bitmaps indexed by mode-switch depth. Growing the vector moves `Array`s, which moves
    // their `unique_ptr`s but never their heap buffers, so bitmaps handed out earlier stay valid.
    // Callers must hold only the returned `BitmapView`, never a reference or iterator to a vector
    // element across a call that may grow the pool.
    std::vector<ystdlib::containers::Array<uint64_t>> m_scratch_pool;
};

template <typename T>
auto compare(FilterOperation operation, T value, T operand) -> bool {
    switch (operation) {
        case FilterOperation::EQ:
            return value == operand;
        case FilterOperation::NEQ:
            return value != operand;
        case FilterOperation::LT:
            return value < operand;
        case FilterOperation::GT:
            return value > operand;
        case FilterOperation::LTE:
            return value <= operand;
        case FilterOperation::GTE:
            return value >= operand;
        case FilterOperation::EXISTS:
        case FilterOperation::NEXISTS:
            return true;
    }
    return false;
}

auto is_equality_operation(FilterOperation operation) -> bool {
    return FilterOperation::EQ == operation || FilterOperation::NEQ == operation;
}

auto
clp_string_matches(ClpStringColumnReader* reader, clp::Query const& query, uint64_t message_index)
        -> bool {
    std::optional<std::string> value;
    auto const matches_wildcard{[&]() -> bool {
        if (false == value.has_value()) {
            // `reader` is non-null because it comes from a reader map populated only with non-null
            // readers; the analyzer cannot see this, so suppress its false positive.
            // NOLINTNEXTLINE(clang-analyzer-core.NullDereference)
            value.emplace(std::get<std::string>(reader->extract_value(message_index)));
        }
        return clp::string_utils::wildcard_match_unsafe(
                value.value(),
                query.get_search_string(),
                false == query.get_ignore_case()
        );
    }};

    if (false == query.contains_sub_queries()) {
        return matches_wildcard();
    }

    auto const encoded_id{reader->get_encoded_id(message_index)};
    auto const encoded_vars{reader->get_encoded_vars(message_index)};
    return std::ranges::any_of(query.get_sub_queries(), [&](auto const& subquery) {
        if (false == subquery.matches_logtype(encoded_id)
            || false == subquery.matches_vars(encoded_vars))
        {
            return false;
        }
        if (false == subquery.wildcard_match_required()) {
            return true;
        }
        return matches_wildcard();
    });
}

template <typename Key, typename Reader>
auto find_readers(std::unordered_map<Key, std::vector<Reader*>> const& reader_map, Key key)
        -> std::vector<Reader*> const& {
    static std::vector<Reader*> const cEmptyReaders;
    auto const it{reader_map.find(key)};
    return reader_map.end() == it ? cEmptyReaders : it->second;
}

/**
 * Finds the basic-type column readers for a filter, taking the leaf's positional binding into
 * account.
 *
 * @param is_positional Whether the filter is bound to a leaf position.
 * @param filter
 * @param node_id
 * @param positional_readers
 * @param basic_readers
 * @return The readers to scan, or an empty vector if there are none.
 */
[[nodiscard]] auto find_basic_readers(
        bool is_positional,
        FilterExpr* filter,
        int32_t node_id,
        ColumnScan::PositionalReaderMaps const& positional_readers,
        ColumnScan::BasicReaderMap const& basic_readers
) -> std::vector<BaseColumnReader*> const& {
    return is_positional ? find_readers(positional_readers.basic, filter)
                         : find_readers(basic_readers, node_id);
}

/**
 * Finds the variable string column readers for a filter, taking the leaf's positional binding
 * into account.
 *
 * @param is_positional Whether the filter is bound to a leaf position.
 * @param filter
 * @param node_id
 * @param positional_readers
 * @param var_string_readers
 * @return The readers to scan, or an empty vector if there are none.
 */
[[nodiscard]] auto find_var_string_readers(
        bool is_positional,
        FilterExpr* filter,
        int32_t node_id,
        ColumnScan::PositionalReaderMaps const& positional_readers,
        ColumnScan::VarStringReaderMap const& var_string_readers
) -> std::vector<VariableStringColumnReader*> const& {
    return is_positional ? find_readers(positional_readers.var_string, filter)
                         : find_readers(var_string_readers, node_id);
}

auto apply_uniform_filter_result(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        bool match
) -> void {
    auto const value{match != is_negated};
    if ((value && BitmapUpdateMode::Intersect == mode)
        || (false == value && BitmapUpdateMode::Union == mode))
    {
        return;
    }
    bitmap.set_all_bits(value);
}

template <typename RowPredicate>
auto apply_row_predicate_to_selected_bits(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        RowPredicate row_predicate
) -> void {
    auto const visitor{
            [&row_predicate, is_negated](size_t row) -> ystdlib::error_handling::Result<bool> {
                return row_predicate(row) != is_negated;
            }
    };
    auto const result{
            BitmapUpdateMode::Intersect == mode ? bitmap.visit_set_bits(visitor)
                                                : bitmap.visit_unset_bits(visitor)
    };
    throw_on_error(result);
}

template <typename BasicType>
auto apply_basic_type_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        std::vector<BaseColumnReader*> const& readers,
        BasicType operand_value
) -> void {
    if (readers.empty()) {
        apply_uniform_filter_result(bitmap, mode, is_negated, false);
        return;
    }
    apply_row_predicate_to_selected_bits(
            bitmap,
            mode,
            is_negated,
            [&readers, operation, operand_value](uint64_t row) -> bool {
                return std::ranges::any_of(readers, [&](BaseColumnReader* reader) {
                    return compare(
                            operation,
                            std::get<BasicType>(reader->extract_value(row)),
                            operand_value
                    );
                });
            }
    );
}

auto apply_clp_string_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        std::vector<ClpStringColumnReader*> const& readers,
        clp::Query const& query
) -> void {
    if (readers.empty()) {
        apply_uniform_filter_result(bitmap, mode, is_negated, false);
        return;
    }
    apply_row_predicate_to_selected_bits(
            bitmap,
            mode,
            is_negated,
            [&readers, &query, operation](uint64_t row) -> bool {
                return std::ranges::any_of(readers, [&](ClpStringColumnReader* reader) {
                    return (FilterOperation::EQ == operation)
                           == clp_string_matches(reader, query, row);
                });
            }
    );
}

auto apply_var_string_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        std::vector<VariableStringColumnReader*> const& readers,
        std::unordered_set<variable_dictionary_id_t> const& matching_vars
) -> void {
    if (readers.empty()) {
        apply_uniform_filter_result(bitmap, mode, is_negated, false);
        return;
    }
    apply_row_predicate_to_selected_bits(
            bitmap,
            mode,
            is_negated,
            [&readers, &matching_vars, operation](uint64_t row) -> bool {
                return std::ranges::any_of(readers, [&](VariableStringColumnReader* reader) {
                    return (FilterOperation::EQ == operation)
                           == matching_vars.contains(reader->get_variable_id(row));
                });
            }
    );
}

template <typename TimestampReaderType>
auto apply_timestamp_filter(
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        bool is_negated,
        FilterOperation operation,
        TimestampReaderType& reader,
        int64_t operand_value
) -> void {
    apply_row_predicate_to_selected_bits(
            bitmap,
            mode,
            is_negated,
            [&reader, operation, operand_value](uint64_t row) -> bool {
                return compare(operation, reader.get_encoded_time(row), operand_value);
            }
    );
}

RowFilterEvaluator::RowFilterEvaluator(
        ColumnScan::BasicReaderMap const* basic_readers,
        ColumnScan::ClpStringReaderMap const* clp_string_readers,
        ColumnScan::VarStringReaderMap const* var_string_readers,
        ColumnScan::TimestampReaderMap const* timestamp_readers,
        ColumnScan::PositionalReaderMaps const* positional_readers,
        DeprecatedDateStringColumnReader* deprecated_datestring_reader,
        ColumnScan::ClpQueryMap const* clp_queries,
        ColumnScan::VarMatchMap const* var_matches,
        size_t num_bits
)
        : m_basic_readers{basic_readers},
          m_clp_string_readers{clp_string_readers},
          m_var_string_readers{var_string_readers},
          m_timestamp_readers{timestamp_readers},
          m_positional_readers{positional_readers},
          m_deprecated_datestring_reader{deprecated_datestring_reader},
          m_clp_queries{clp_queries},
          m_var_matches{var_matches},
          m_num_bits{num_bits},
          m_num_words{(num_bits / cNumBitsPerWord) + (0 == num_bits % cNumBitsPerWord ? 0 : 1)} {}

// can_build_node validates the AST iteratively before this recursive evaluation runs.
// NOLINTBEGIN(misc-no-recursion)
auto RowFilterEvaluator::narrow_or_extend_bitmap_for_node(
        ast::Expression* node,
        bool negate,
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode,
        size_t scratch_depth
) -> void {
    auto const effective_inversion{node->is_inverted() != negate};

    if (auto* filter{dynamic_cast<FilterExpr*>(node)}; nullptr != filter) {
        apply_filter(filter, effective_inversion, bitmap, mode);
        return;
    }

    // can_build_node only admits AND, OR, and filter nodes, so anything else is an OR.
    auto const is_effective_and{(nullptr != dynamic_cast<AndExpr*>(node)) != effective_inversion};
    auto const node_mode{is_effective_and ? BitmapUpdateMode::Intersect : BitmapUpdateMode::Union};

    if (node_mode != mode) {
        if (BitmapUpdateMode::Union == mode && bitmap.are_all_bits_set()) {
            return;
        }
        if (BitmapUpdateMode::Intersect == mode && bitmap.are_all_bits_unset()) {
            return;
        }

        // The scratch bitmap starts as the complement of `bitmap`. For an outer Intersect mode the
        // node is evaluated as a union: the pre-set bits correspond to rows already excluded from
        // `bitmap` and are skipped by the union. For an outer Union mode the node is evaluated as
        // an intersection: the pre-cleared bits correspond to rows already included in `bitmap`
        // and are skipped by the intersection. The merge below therefore only touches the rows
        // that were undecided on entry.
        auto scratch{get_scratch_bitmap(scratch_depth)};
        scratch.set_all_bits(false);
        throw_on_error(scratch.bitwise_or(bitmap));
        scratch.invert();
        narrow_or_extend_bitmap_for_node(node, negate, scratch, node_mode, scratch_depth + 1);
        if (BitmapUpdateMode::Union == mode) {
            throw_on_error(bitmap.bitwise_or(scratch));
        } else {
            throw_on_error(bitmap.bitwise_and(scratch));
        }
        return;
    }

    auto const& operands{node->get_op_list()};
    if (is_effective_and) {
        for (auto const& operand : operands) {
            if (bitmap.are_all_bits_unset()) {
                break;
            }
            narrow_or_extend_bitmap_for_node(
                    dynamic_cast<ast::Expression*>(operand.get()),
                    effective_inversion,
                    bitmap,
                    BitmapUpdateMode::Intersect,
                    scratch_depth
            );
        }
        return;
    }
    for (auto const& operand : operands) {
        if (bitmap.are_all_bits_set()) {
            break;
        }
        narrow_or_extend_bitmap_for_node(
                dynamic_cast<ast::Expression*>(operand.get()),
                effective_inversion,
                bitmap,
                BitmapUpdateMode::Union,
                scratch_depth
        );
    }
}

// NOLINTEND(misc-no-recursion)

auto RowFilterEvaluator::apply_filter(
        FilterExpr* filter,
        bool is_negated,
        filter::BitmapView<uint64_t> bitmap,
        BitmapUpdateMode mode
) -> void {
    auto const column{filter->get_column()};
    auto const operation{filter->get_operation()};

    if (FilterOperation::EXISTS == operation || FilterOperation::NEXISTS == operation) {
        apply_uniform_filter_result(bitmap, mode, is_negated, true);
        return;
    }

    auto const node_id{column->get_bound_node_id()};
    auto const& operand{filter->get_operand()};
    bool const is_positional{column->get_leaf_position().has_value()};

    switch (column->get_literal_type()) {
        case LiteralType::IntegerT: {
            int64_t operand_value{};
            if (false == operand->as_int(operand_value, operation)) {
                apply_uniform_filter_result(bitmap, mode, is_negated, false);
                return;
            }
            apply_basic_type_filter(
                    bitmap,
                    mode,
                    is_negated,
                    operation,
                    find_basic_readers(
                            is_positional,
                            filter,
                            node_id,
                            *m_positional_readers,
                            *m_basic_readers
                    ),
                    operand_value
            );
            return;
        }
        case LiteralType::FloatT: {
            double operand_value{};
            if (false == operand->as_float(operand_value, operation)) {
                apply_uniform_filter_result(bitmap, mode, is_negated, false);
                return;
            }
            apply_basic_type_filter(
                    bitmap,
                    mode,
                    is_negated,
                    operation,
                    find_basic_readers(
                            is_positional,
                            filter,
                            node_id,
                            *m_positional_readers,
                            *m_basic_readers
                    ),
                    operand_value
            );
            return;
        }
        case LiteralType::BooleanT: {
            bool operand_value{};
            if (false == operand->as_bool(operand_value, operation)) {
                apply_uniform_filter_result(bitmap, mode, is_negated, false);
                return;
            }
            apply_basic_type_filter(
                    bitmap,
                    mode,
                    is_negated,
                    operation,
                    find_basic_readers(
                            is_positional,
                            filter,
                            node_id,
                            *m_positional_readers,
                            *m_basic_readers
                    ),
                    static_cast<uint8_t>(operand_value)
            );
            return;
        }
        case LiteralType::StringT: {
            if (auto const query{m_clp_queries->find(filter)}; m_clp_queries->end() != query) {
                auto* const clp_query{query->second};
                if (nullptr == clp_query) {
                    apply_uniform_filter_result(
                            bitmap,
                            mode,
                            is_negated,
                            FilterOperation::NEQ == operation
                    );
                    return;
                }
                if (clp_query->search_string_matches_all()) {
                    apply_uniform_filter_result(
                            bitmap,
                            mode,
                            is_negated,
                            FilterOperation::EQ == operation
                    );
                    return;
                }
                apply_clp_string_filter(
                        bitmap,
                        mode,
                        is_negated,
                        operation,
                        find_readers(*m_clp_string_readers, node_id),
                        *clp_query
                );
                return;
            }
            apply_var_string_filter(
                    bitmap,
                    mode,
                    is_negated,
                    operation,
                    find_var_string_readers(
                            is_positional,
                            filter,
                            node_id,
                            *m_positional_readers,
                            *m_var_string_readers
                    ),
                    *m_var_matches->at(filter)
            );
            return;
        }
        case LiteralType::TimestampT: {
            int64_t operand_value{};
            if (false == operand->as_int(operand_value, operation)) {
                apply_uniform_filter_result(bitmap, mode, is_negated, false);
                return;
            }
            if (nullptr != m_deprecated_datestring_reader
                && node_id == m_deprecated_datestring_reader->get_id())
            {
                apply_timestamp_filter(
                        bitmap,
                        mode,
                        is_negated,
                        operation,
                        *m_deprecated_datestring_reader,
                        operand_value
                );
                return;
            }
            auto const reader_it{m_timestamp_readers->find(node_id)};
            if (m_timestamp_readers->end() == reader_it) {
                apply_uniform_filter_result(bitmap, mode, is_negated, false);
                return;
            }
            apply_timestamp_filter(
                    bitmap,
                    mode,
                    is_negated,
                    operation,
                    *reader_it->second,
                    operand_value
            );
            return;
        }
        case LiteralType::NullT:
            // null checks are always turned into existence operators -- no need to evaluate here
        case LiteralType::ArrayT:
        case LiteralType::UnknownT:
        case LiteralType::TypesEnd:
            apply_uniform_filter_result(bitmap, mode, is_negated, false);
            return;
    }
}

auto RowFilterEvaluator::get_scratch_bitmap(size_t depth) -> filter::BitmapView<uint64_t> {
    while (m_scratch_pool.size() <= depth) {
        m_scratch_pool.emplace_back(m_num_words);
    }
    auto& storage{m_scratch_pool.at(depth)};
    auto const view_result{filter::BitmapView<uint64_t>::create(
            std::span<uint64_t>{storage.data(), storage.size()},
            m_num_bits
    )};
    return get_value_or_throw(view_result);
}
}  // namespace

auto ColumnScan::try_create(
        std::shared_ptr<ast::Expression> const& expression,
        BasicReaderMap const& basic_readers,
        ClpStringReaderMap const& clp_string_readers,
        VarStringReaderMap const& var_string_readers,
        TimestampReaderMap const& timestamp_readers,
        PositionalReaderMaps const& positional_readers,
        DeprecatedDateStringColumnReader* deprecated_datestring_reader,
        ClpQueryMap const& clp_queries,
        VarMatchMap const& var_matches,
        uint64_t num_messages
) -> std::optional<ColumnScan> {
    if (false == can_build_node(expression.get(), clp_queries, var_matches)) {
        return std::nullopt;
    }

    // A zero-message ERT has no bits, which `BitmapView::create` rejects; fall back to QueryRunner.
    if (0 == num_messages) {
        return std::nullopt;
    }

    auto const num_words{
            (num_messages / cNumBitsPerWord) + (0 == num_messages % cNumBitsPerWord ? 0 : 1)
    };
    // The size constructor must be named explicitly: `size_t` and `uint64_t` are the same type on
    // the supported platforms, so `{num_words}` would select `Array`'s initializer-list constructor
    // and create a single-element array.
    auto storage{ystdlib::containers::Array<uint64_t>(num_words)};
    auto const view_result{filter::BitmapView<uint64_t>::create(
            std::span<uint64_t>{storage.data(), storage.size()},
            num_messages
    )};
    if (view_result.has_error()) {
        return std::nullopt;
    }
    auto matches{view_result.value()};

    RowFilterEvaluator evaluator{
            &basic_readers,
            &clp_string_readers,
            &var_string_readers,
            &timestamp_readers,
            &positional_readers,
            deprecated_datestring_reader,
            &clp_queries,
            &var_matches,
            num_messages
    };

    // Choose the root mode so the root never needs a mode switch: an effective-OR root starts
    // unset and unions; an AND or leaf root starts set and intersects.
    bool is_root_effective_and{true};
    bool const root_is_inverted{expression->is_inverted()};
    if (nullptr != dynamic_cast<ast::AndExpr*>(expression.get())) {
        is_root_effective_and = true != root_is_inverted;
    } else if (nullptr != dynamic_cast<ast::OrExpr*>(expression.get())) {
        is_root_effective_and = false != root_is_inverted;
    }
    auto const root_mode{
            is_root_effective_and ? BitmapUpdateMode::Intersect : BitmapUpdateMode::Union
    };
    matches.set_all_bits(is_root_effective_and);
    evaluator.narrow_or_extend_bitmap_for_node(expression.get(), false, matches, root_mode, 0);

    return ColumnScan{std::move(storage), matches};
}

auto ColumnScan::filter(uint64_t cur_message) -> bool {
    auto const result{m_matches.test_bit(cur_message)};
    if (result.has_error()) {
        throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }
    return result.value();
}

auto ColumnScan::can_build_node(
        ast::Expression* expr,
        ClpQueryMap const& clp_queries,
        VarMatchMap const& var_matches
) -> bool {
    if (nullptr == expr) {
        return false;
    }

    std::vector<ast::Expression*> pending{expr};
    while (false == pending.empty()) {
        auto* cur_expr = pending.back();
        pending.pop_back();

        if (auto* and_expr = dynamic_cast<AndExpr*>(cur_expr); nullptr != and_expr) {
            for (auto const& operand : and_expr->get_op_list()) {
                auto* child = dynamic_cast<ast::Expression*>(operand.get());
                pending.push_back(child);
            }
            continue;
        }
        if (auto* or_expr = dynamic_cast<OrExpr*>(cur_expr); nullptr != or_expr) {
            for (auto const& operand : or_expr->get_op_list()) {
                auto* child = dynamic_cast<ast::Expression*>(operand.get());
                pending.push_back(child);
            }
            continue;
        }
        if (auto* filter = dynamic_cast<FilterExpr*>(cur_expr); nullptr != filter) {
            if (false == can_build_filter(filter, clp_queries, var_matches)) {
                return false;
            }
            continue;
        }
        return false;
    }
    return true;
}

auto ColumnScan::can_build_filter(
        FilterExpr* filter,
        ClpQueryMap const& clp_queries,
        VarMatchMap const& var_matches
) -> bool {
    auto const column = filter->get_column();
    if (column->is_pure_wildcard() || column->is_unresolved_descriptor()
        || column->has_unresolved_tokens())
    {
        return false;
    }
    auto const operation = filter->get_operation();
    if (FilterOperation::EXISTS == operation || FilterOperation::NEXISTS == operation) {
        return true;
    }
    switch (column->get_literal_type()) {
        case LiteralType::IntegerT:
        case LiteralType::FloatT:
            return false == filter->get_operand()->has_wildcard();
        case LiteralType::TimestampT:
            return true;
        case LiteralType::BooleanT:
            return is_equality_operation(operation);
        case LiteralType::StringT: {
            if (false == is_equality_operation(operation)) {
                return false;
            }
            if (clp_queries.contains(filter)) {
                return true;
            }
            auto const matching_vars{var_matches.find(filter)};
            return var_matches.end() != matching_vars && nullptr != matching_vars->second;
        }
        case LiteralType::NullT:
            // null checks are always turned into existence operators --
            // no need to evaluate here
        case LiteralType::ArrayT:
        case LiteralType::UnknownT:
        case LiteralType::TypesEnd:
            return false;
    }
    return false;
}
}  // namespace clp_s::search
