#include "QueryRunner.hpp"

#include <array>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <type_traits>
#include <unordered_set>
#include <utility>
#include <vector>

#include <absl/container/flat_hash_set.h>
#include <fmt/compile.h>
#include <string_utils/string_utils.hpp>
#include <utils/profiling/ScopedProfiler.hpp>

#include <clp_s/archive_constants.hpp>
#include <clp_s/ColumnReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/DictionaryEntry.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/ReaderUtils.hpp>
#include <clp_s/Schema.hpp>
#include <clp_s/search/ast/EmptyExpr.hpp>
#include <clp_s/search/string_storage_utils.hpp>

#include "../../clp/Defs.h"
#include "../../clp/GrepCore.hpp"
#include "../../clp/Query.hpp"
#include "../../clp/type_utils.hpp"
#include "../SchemaTree.hpp"
#include "../Utils.hpp"
#include "ast/AndExpr.hpp"
#include "ast/AnyOccurrenceExpr.hpp"
#include "ast/ColumnDescriptor.hpp"
#include "ast/Expression.hpp"
#include "ast/FilterExpr.hpp"
#include "ast/FilterOperation.hpp"
#include "ast/Literal.hpp"
#include "ast/OrExpr.hpp"
#include "ast/SearchUtils.hpp"
#include "ColumnScan.hpp"
#include "EvaluateTimestampIndex.hpp"

using clp_s::search::ast::AndExpr;
using clp_s::search::ast::DescriptorList;
using clp_s::search::ast::Expression;
using clp_s::search::ast::FilterExpr;
using clp_s::search::ast::FilterOperation;
using clp_s::search::ast::Literal;
using clp_s::search::ast::literal_type_bitmask_t;
using clp_s::search::ast::LiteralType;
using clp_s::search::ast::OpList;
using clp_s::search::ast::OrExpr;

#define eval(op, a, b) (((op) == FilterOperation::EQ) ? ((a) == (b)) : ((a) != (b)))

namespace clp_s::search {
namespace {
/**
 * Evaluates a filter with a wildcard operand against numeric columns by matching the pattern
 * against each value's text. Readers that retain the value's original text (`FormattedFloat`,
 * `DictionaryFloat`) contribute that text; other readers contribute fmt's shortest round-trip
 * representation, i.e. the shortest decimal string that parses back to the same value. For doubles
 * this avoids both binary-noise digits (`0.1` -> `0.10000000000000001`) and trailing zeros
 * (`3000.000000`).
 * @tparam T The numeric type held by `readers`.
 * @param op The comparison operation (EQ or NEQ).
 * @param operand The wildcard pattern operand.
 * @param readers The numeric columns to search.
 * @param cur_message The index of the message to evaluate.
 * @param ignore_case Whether to ignore case when matching.
 * @return Whether the filter holds for any reader.
 */
template <typename T>
auto evaluate_numeric_wildcard_filter(
        ast::FilterOperation op,
        std::shared_ptr<ast::Literal> const& operand,
        std::vector<BaseColumnReader*> const& readers,
        uint64_t cur_message,
        bool ignore_case
) -> bool;

/**
 * Matches a number's shortest round-trip representation against a wildcard pattern.
 * @tparam T The numeric type.
 * @param value The number to match.
 * @param pattern The wildcard pattern.
 * @param ignore_case Whether to ignore case when matching.
 * @return Whether the formatted `value` matches `pattern`.
 */
template <typename T>
auto wildcard_matches_number(T value, std::string_view pattern, bool ignore_case) -> bool;

/**
 * Converts a match result into the value of a filter whose column is always defined.
 * @param matched Whether the filter matched.
 * @return The filter's value before any inversion is applied.
 */
[[nodiscard]] auto defined_value(bool matched) -> EvaluatedValue;

/**
 * Rewrites NEXISTS over an array to EXISTS: NEXISTS holds only when no element contains the key, so
 * it is evaluated as a negated EXISTS. Value operations (including NEQ) hold if any element
 * satisfies them and are left unchanged.
 * @param op The operation to rewrite in place.
 * @return Whether the caller must negate the evaluation result.
 */
[[nodiscard]] auto rewrite_nexists_array_op(ast::FilterOperation& op) -> bool;

/**
 * @param value
 * @return `value` with True and False swapped; Unknown stays Unknown.
 */
[[nodiscard]] auto invert_value(EvaluatedValue value) -> EvaluatedValue;

/**
 * @param expr
 * @return Whether `expr` is a filter or a constant.
 */
[[nodiscard]] auto is_leaf_expression(Expression const& expr) -> bool;

template <typename T>
auto evaluate_numeric_wildcard_filter(
        ast::FilterOperation op,
        std::shared_ptr<ast::Literal> const& operand,
        std::vector<BaseColumnReader*> const& readers,
        uint64_t cur_message,
        bool ignore_case
) -> bool {
    std::string pattern;
    if (false == operand->as_string(pattern, op)) {
        return false;
    }
    std::string value_string;
    for (BaseColumnReader* reader : readers) {
        bool matched{false};
        if constexpr (std::is_floating_point_v<T>) {
            if (NodeType::FormattedFloat == reader->get_type()
                || NodeType::DictionaryFloat == reader->get_type())
            {
                value_string.clear();
                reader->extract_string_value_into_buffer(cur_message, value_string);
                matched = clp::string_utils::wildcard_match_unsafe(
                        value_string,
                        pattern,
                        false == ignore_case
                );
            } else {
                matched = wildcard_matches_number(
                        std::get<T>(reader->extract_value(cur_message)),
                        pattern,
                        ignore_case
                );
            }
        } else {
            matched = wildcard_matches_number(
                    std::get<T>(reader->extract_value(cur_message)),
                    pattern,
                    ignore_case
            );
        }
        if ((ast::FilterOperation::EQ == op) == matched) {
            return true;
        }
    }
    return false;
}

template <typename T>
auto wildcard_matches_number(T value, std::string_view pattern, bool ignore_case) -> bool {
    // Large enough for the longest shortest-round-trip `double` (24 chars) or `int64_t` (20 chars).
    constexpr size_t cNumericConversionBufferSize{32};
    std::array<char, cNumericConversionBufferSize> buf{};
    auto const result{fmt::format_to_n(buf.begin(), buf.size(), FMT_COMPILE("{}"), value)};
    if (result.size > buf.size()) {
        return false;
    }

    std::string_view const value_sv{buf.data(), result.size};
    return clp::string_utils::wildcard_match_unsafe(value_sv, pattern, false == ignore_case);
}

auto defined_value(bool matched) -> EvaluatedValue {
    return matched ? EvaluatedValue::True : EvaluatedValue::False;
}

auto rewrite_nexists_array_op(ast::FilterOperation& op) -> bool {
    if (ast::FilterOperation::NEXISTS != op) {
        return false;
    }
    op = ast::FilterOperation::EXISTS;
    return true;
}

auto invert_value(EvaluatedValue value) -> EvaluatedValue {
    switch (value) {
        case EvaluatedValue::True:
            return EvaluatedValue::False;
        case EvaluatedValue::False:
            return EvaluatedValue::True;
        case EvaluatedValue::Unknown:
            break;
    }
    return EvaluatedValue::Unknown;
}

auto is_leaf_expression(Expression const& expr) -> bool {
    return nullptr != dynamic_cast<FilterExpr const*>(&expr)
           || ast::EmptyExpr::as_constant(expr).has_value();
}
}  // namespace

auto QueryRunner::schema_init(int32_t schema_id) -> EvaluatedValue {
    PROFILE_SCOPE("schema_init");
    m_expr_clp_query.clear();
    m_expr_var_match_map.clear();
    m_evaluation_nodes.clear();
    m_searched_columns.clear();
    m_expr = m_schema_expressions.at(schema_id);

    auto const constant{fold_dictionary_constants(*m_expr)};
    if (constant.has_value()) {
        m_expression_value = defined_value(constant.value());
        return m_expression_value;
    }
    m_expression_value = EvaluatedValue::Unknown;
    compile_expression(*m_expr);
    return m_expression_value;
}

void QueryRunner::clear_readers() {
    m_clp_string_readers.clear();
    m_var_string_readers.clear();
    m_timestamp_readers.clear();
    m_deprecated_datestring_reader = nullptr;
    m_basic_readers.clear();
    m_positional_readers = {};
}

void QueryRunner::initialize_reader(int32_t column_id, BaseColumnReader* column_reader) {
    if (m_searched_columns.contains(column_id)) {
        if (auto* const clp_reader = dynamic_cast<ClpStringColumnReader*>(column_reader);
            nullptr != clp_reader && NodeType::ClpString == clp_reader->get_type())
        {
            m_clp_string_readers[column_id].push_back(clp_reader);
        } else if (auto* const var_reader
                   = dynamic_cast<VariableStringColumnReader*>(column_reader);
                   nullptr != var_reader)
        {
            m_var_string_readers[column_id].push_back(var_reader);
        } else if (auto* const timestamp_reader
                   = dynamic_cast<TimestampColumnReader*>(column_reader);
                   nullptr != timestamp_reader)
        {
            m_timestamp_readers.emplace(column_id, timestamp_reader);
        } else if (auto* const deprecated_date_reader
                   = dynamic_cast<DeprecatedDateStringColumnReader*>(column_reader);
                   nullptr != deprecated_date_reader)
        {
            m_deprecated_datestring_reader = deprecated_date_reader;
        } else {
            m_basic_readers[column_id].push_back(column_reader);
        }
    }
}

void QueryRunner::init(SchemaReader* reader, std::vector<BaseColumnReader*> const& column_readers) {
    m_reader = reader;

    clear_readers();

    for (auto column_reader : column_readers) {
        auto column_id = column_reader->get_id();
        initialize_reader(column_id, column_reader);
    }

    populate_positional_readers(column_readers);
}

auto QueryRunner::populate_positional_readers(std::vector<BaseColumnReader*> const& column_readers)
        -> void {
    for (auto const& node : m_evaluation_nodes) {
        if (EvaluationNode::Kind::Filter != node.kind
            || false == node.filter->get_column()->get_leaf_position().has_value())
        {
            continue;
        }
        auto* const reader{find_positional_reader(*node.filter->get_column(), column_readers)};
        if (nullptr == reader) {
            continue;
        }
        if (auto* const var_reader{dynamic_cast<VariableStringColumnReader*>(reader)};
            nullptr != var_reader)
        {
            m_positional_readers.var_string[node.filter].push_back(var_reader);
        } else {
            m_positional_readers.basic[node.filter].push_back(reader);
        }
    }
}

auto QueryRunner::find_positional_reader(
        ast::ColumnDescriptor const& column,
        std::vector<BaseColumnReader*> const& column_readers
) const -> BaseColumnReader* {
    auto const leaf_position{column.get_leaf_position()};
    if (false == leaf_position.has_value() || false == column.is_bound()) {
        return nullptr;
    }
    auto const node_id{column.get_bound_node_id()};
    auto const structurized_text_id{m_schema_tree->find_matching_subtree_root_in_subtree(
            constants::cRootNodeId,
            node_id,
            NodeType::StructurizedText
    )};
    if (constants::cRootNodeId == structurized_text_id) {
        return nullptr;
    }
    auto const occurrence_idx{column.get_structurized_text_occurrence_idx()};
    if (false == occurrence_idx.has_value()) {
        return nullptr;
    }
    auto const range{m_reader->get_structurized_text_column_range(
            structurized_text_id,
            occurrence_idx.value()
    )};
    if (false == range.has_value() || leaf_position.value() >= range->end - range->begin) {
        return nullptr;
    }
    auto const reader_idx{range->begin + leaf_position.value()};
    if (reader_idx >= column_readers.size() || column_readers.at(reader_idx)->get_id() != node_id) {
        return nullptr;
    }
    return column_readers.at(reader_idx);
}

auto QueryRunner::prepare_filter(SchemaReader& reader) -> FilterClass& {
    m_column_scan.reset();
    if (EvaluatedValue::Unknown != m_expression_value) {
        return *this;
    }

    reader.initialize_filter(*this);

    auto column_scan = ColumnScan::try_create(
            m_expr,
            m_basic_readers,
            m_clp_string_readers,
            m_var_string_readers,
            m_timestamp_readers,
            m_positional_readers,
            m_deprecated_datestring_reader,
            m_expr_clp_query,
            m_expr_var_match_map,
            reader.get_num_messages()
    );
    if (column_scan.has_value()) {
        m_column_scan = std::make_unique<ColumnScan>(std::move(column_scan.value()));
        return *m_column_scan;
    }

    return *this;
}

std::string& QueryRunner::get_cached_decompressed_unstructured_array(int32_t column_id) {
    auto it = m_extracted_unstructured_arrays.find(column_id);
    if (m_extracted_unstructured_arrays.end() != it) {
        return it->second;
    }

    // Unstructured arrays with the same column id can not appear multiple times in one schema
    // in the current implementation.
    auto rit = m_extracted_unstructured_arrays.emplace(
            column_id,
            std::get<std::string>(m_basic_readers[column_id][0]->extract_value(m_cur_message))
    );
    return rit.first->second;
}

bool QueryRunner::filter(uint64_t cur_message) {
    if (EvaluatedValue::True == m_expression_value) {
        return true;
    }
    m_cur_message = cur_message;
    m_extracted_unstructured_arrays.clear();
    return EvaluatedValue::True == evaluate();
}

auto QueryRunner::EvaluationFrame::add_operand_value(
        EvaluationNode::Kind kind,
        EvaluatedValue value
) -> bool {
    switch (kind) {
        case EvaluationNode::Kind::And:
            is_decided = EvaluatedValue::False == value;
            has_unknown_operand |= EvaluatedValue::Unknown == value;
            break;
        case EvaluationNode::Kind::Or:
            is_decided = EvaluatedValue::True == value;
            has_unknown_operand |= EvaluatedValue::Unknown == value;
            break;
        case EvaluationNode::Kind::AnyOccurrence:
            is_decided = EvaluatedValue::True == value;
            has_false_operand |= EvaluatedValue::False == value;
            break;
        case EvaluationNode::Kind::Filter:
        case EvaluationNode::Kind::Constant:
            break;
    }
    return is_decided;
}

auto QueryRunner::EvaluationFrame::get_value(EvaluationNode const& node) const -> EvaluatedValue {
    auto value{EvaluatedValue::Unknown};
    switch (node.kind) {
        case EvaluationNode::Kind::And:
            if (is_decided) {
                value = EvaluatedValue::False;
            } else if (false == has_unknown_operand) {
                value = EvaluatedValue::True;
            }
            break;
        case EvaluationNode::Kind::Or:
            if (is_decided) {
                value = EvaluatedValue::True;
            } else if (false == has_unknown_operand) {
                value = EvaluatedValue::False;
            }
            break;
        case EvaluationNode::Kind::AnyOccurrence:
            if (is_decided) {
                value = EvaluatedValue::True;
            } else if (node.flag || has_false_operand) {
                value = EvaluatedValue::False;
            }
            break;
        case EvaluationNode::Kind::Filter:
        case EvaluationNode::Kind::Constant:
            break;
    }
    return node.inverted ? invert_value(value) : value;
}

auto QueryRunner::compile_expression(Expression& expr) -> void {
    struct PendingConnective {
        Expression* connective;
        OpList::iterator next_operand;
        size_t node_idx;
    };

    m_evaluation_nodes.clear();
    std::vector<PendingConnective> pending;
    auto const add_node{[&](Expression* cur) -> void {
        EvaluationNode node{.inverted = cur->is_inverted()};
        if (auto* const filter{dynamic_cast<FilterExpr*>(cur)}; nullptr != filter) {
            node.kind = EvaluationNode::Kind::Filter;
            node.filter = filter;
        } else if (auto const constant{ast::EmptyExpr::as_constant(*cur)}; constant.has_value()) {
            node.kind = EvaluationNode::Kind::Constant;
            node.inverted = false;
            node.flag = constant.value();
        } else if (nullptr != dynamic_cast<AndExpr*>(cur)) {
            node.kind = EvaluationNode::Kind::And;
        } else if (nullptr != dynamic_cast<OrExpr*>(cur)) {
            node.kind = EvaluationNode::Kind::Or;
        } else if (auto const* const any_occurrence{dynamic_cast<ast::AnyOccurrenceExpr*>(cur)};
                   nullptr != any_occurrence)
        {
            node.kind = EvaluationNode::Kind::AnyOccurrence;
            node.flag = any_occurrence->has_defined_occurrence();
        } else {
            throw ReaderUtils::OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
        }
        m_evaluation_nodes.push_back(node);
        if (node.is_leaf()) {
            m_evaluation_nodes.back().end = m_evaluation_nodes.size();
            if (nullptr != node.filter) {
                m_searched_columns.emplace(node.filter->get_column()->get_bound_node_id());
            }
            return;
        }
        pending.push_back({cur, cur->op_begin(), m_evaluation_nodes.size() - 1});
    }};

    add_node(&expr);
    while (false == pending.empty()) {
        auto& connective{pending.back()};
        if (connective.connective->op_end() == connective.next_operand) {
            m_evaluation_nodes[connective.node_idx].end = m_evaluation_nodes.size();
            pending.pop_back();
            continue;
        }
        add_node(static_cast<Expression*>((connective.next_operand++)->get()));
    }
}

auto QueryRunner::evaluate() -> EvaluatedValue {
    m_evaluation_frames.clear();
    size_t node_idx{0};
    while (true) {
        // The value of the expression that was just evaluated, if any.
        std::optional<EvaluatedValue> value;
        auto const& node{m_evaluation_nodes[node_idx]};
        if (node.is_leaf()) {
            value = evaluate_leaf(node);
            node_idx = node.end;
        } else {
            m_evaluation_frames.push_back({.node_idx = node_idx});
            ++node_idx;
        }

        while (true) {
            if (m_evaluation_frames.empty()) {
                return value.value();
            }
            auto& frame{m_evaluation_frames.back()};
            auto const& connective{m_evaluation_nodes[frame.node_idx]};
            bool const is_decided{
                    value.has_value() && frame.add_operand_value(connective.kind, value.value())
            };
            if (false == is_decided && node_idx < connective.end) {
                break;
            }
            value = frame.get_value(connective);
            node_idx = connective.end;
            m_evaluation_frames.pop_back();
        }
    }
}

auto QueryRunner::evaluate_leaf(EvaluationNode const& node) -> EvaluatedValue {
    if (EvaluationNode::Kind::Constant == node.kind) {
        return defined_value(node.flag);
    }
    auto const value{evaluate_filter(node.filter)};
    return node.inverted ? invert_value(value) : value;
}

auto QueryRunner::evaluate_filter(FilterExpr* expr) -> EvaluatedValue {
    auto const column{expr->get_column()};
    if (LiteralType::ArrayT != column->get_literal_type()) {
        return defined_value(evaluate_scalar_filter(expr));
    }
    auto& array_text{get_cached_decompressed_unstructured_array(column->get_bound_node_id())};
    if (column->matches_any_array_value()) {
        return evaluate_wildcard_array_filter(
                expr->get_operation(),
                array_text,
                expr->get_operand()
        );
    }
    return evaluate_array_filter(
            expr->get_operation(),
            column->get_unresolved_tokens(),
            array_text,
            expr->get_operand()
    );
}

auto QueryRunner::evaluate_scalar_filter(FilterExpr* expr) -> bool {
    auto* column = expr->get_column().get();
    auto const node_id{column->get_bound_node_id()};
    auto literal = expr->get_operand();
    bool const is_positional{column->get_leaf_position().has_value()};
    auto const get_basic_readers{
            [this, expr, node_id, is_positional]() -> std::vector<BaseColumnReader*>& {
                return is_positional ? m_positional_readers.basic.try_emplace(expr).first->second
                                     : m_basic_readers.try_emplace(node_id).first->second;
            }
    };
    auto const get_var_string_readers{
            [this, expr, node_id, is_positional]() -> std::vector<VariableStringColumnReader*>& {
                return is_positional
                               ? m_positional_readers.var_string.try_emplace(expr).first->second
                               : m_var_string_readers.try_emplace(node_id).first->second;
            }
    };
    switch (column->get_literal_type()) {
        case LiteralType::IntegerT:
            return evaluate_int_filter(expr->get_operation(), get_basic_readers(), literal);
        case LiteralType::FloatT:
            return evaluate_float_filter(expr->get_operation(), get_basic_readers(), literal);
        case LiteralType::StringT:
            if (NodeType::ClpString == m_schema_tree->get_node(node_id).get_type()) {
                return evaluate_clp_string_filter(
                        expr->get_operation(),
                        m_expr_clp_query.at(expr),
                        m_clp_string_readers.try_emplace(node_id).first->second
                );
            }
            return evaluate_var_string_filter(
                    expr->get_operation(),
                    get_var_string_readers(),
                    m_expr_var_match_map.at(expr)
            );
        case LiteralType::BooleanT:
            return evaluate_bool_filter(expr->get_operation(), get_basic_readers(), literal);
        case LiteralType::TimestampT: {
            if (nullptr != m_deprecated_datestring_reader
                && m_deprecated_datestring_reader->get_id() == node_id)
            {
                return evaluate_epoch_date_filter(
                        expr->get_operation(),
                        m_deprecated_datestring_reader,
                        literal
                );
            }
            return evaluate_timestamp_filter(
                    expr->get_operation(),
                    m_timestamp_readers.at(node_id),
                    literal
            );
        }
            // case LiteralType::NullT:
            //  null checks are always turned into existence operators --
            //  no need to evaluate here
        default:
            return false;
    }
}

bool QueryRunner::evaluate_int_filter(
        FilterOperation op,
        std::vector<BaseColumnReader*> const& readers,
        std::shared_ptr<Literal> const& operand
) {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    if (operand->has_wildcard()) {
        return evaluate_numeric_wildcard_filter<int64_t>(
                op,
                operand,
                readers,
                m_cur_message,
                m_ignore_case
        );
    }

    int64_t op_value;
    if (false == operand->as_int(op_value, op)) {
        return false;
    }

    for (BaseColumnReader* reader : readers) {
        int64_t value = std::get<int64_t>(reader->extract_value(m_cur_message));
        if (evaluate_int_filter_core(op, value, op_value)) {
            return true;
        }
    }
    return false;
}

bool QueryRunner::evaluate_int_filter_core(FilterOperation op, int64_t value, int64_t operand) {
    switch (op) {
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
        default:
            return false;
    }
}

bool QueryRunner::evaluate_float_filter(
        FilterOperation op,
        std::vector<BaseColumnReader*> const& readers,
        std::shared_ptr<Literal> const& operand
) {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    if (operand->has_wildcard()) {
        return evaluate_numeric_wildcard_filter<double>(
                op,
                operand,
                readers,
                m_cur_message,
                m_ignore_case
        );
    }

    double op_value;
    if (false == operand->as_float(op_value, op)) {
        return false;
    }

    for (BaseColumnReader* reader : readers) {
        double value = std::get<double>(reader->extract_value(m_cur_message));
        if (evaluate_float_filter_core(op, value, op_value)) {
            return true;
        }
    }
    return false;
}

bool QueryRunner::evaluate_float_filter_core(FilterOperation op, double value, double operand) {
    switch (op) {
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
        default:
            return false;
    }
}

bool QueryRunner::evaluate_clp_string_filter(
        FilterOperation op,
        clp::Query* q,
        std::vector<ClpStringColumnReader*> const& readers
) const {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    if (op != FilterOperation::EQ && op != FilterOperation::NEQ) {
        return false;
    }

    if (nullptr == q) {
        return op == FilterOperation::NEQ;
    }

    if (q->search_string_matches_all()) {
        return op == FilterOperation::EQ;
    }

    bool matched = false;
    for (ClpStringColumnReader* reader : readers) {
        int64_t id = reader->get_encoded_id(m_cur_message);
        auto vars = reader->get_encoded_vars(m_cur_message);
        if (q->contains_sub_queries()) {
            for (auto const& subquery : q->get_sub_queries()) {
                if (subquery.matches_logtype(id) && subquery.matches_vars(vars)) {
                    if (subquery.wildcard_match_required()) {
                        matched = clp::string_utils::wildcard_match_unsafe(
                                std::get<std::string>(reader->extract_value(m_cur_message)),
                                q->get_search_string(),
                                !q->get_ignore_case()
                        );
                    } else {
                        matched = true;
                    }
                    break;
                }
            }
        } else {
            matched = clp::string_utils::wildcard_match_unsafe(
                    std::get<std::string>(reader->extract_value(m_cur_message)),
                    q->get_search_string(),
                    !q->get_ignore_case()
            );
        }

        if ((op == FilterOperation::EQ) == matched) {
            return true;
        }
    }
    return false;
}

bool QueryRunner::evaluate_var_string_filter(
        FilterOperation op,
        std::vector<VariableStringColumnReader*> const& readers,
        absl::flat_hash_set<variable_dictionary_id_t> const* matching_vars
) const {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    if (FilterOperation::EQ != op && FilterOperation::NEQ != op) {
        return false;
    }

    for (VariableStringColumnReader* reader : readers) {
        auto const id = reader->get_variable_id(m_cur_message);
        bool const matched{matching_vars->contains(id)};

        if ((FilterOperation::EQ == op) == matched) {
            return true;
        }
    }
    return false;
}

auto QueryRunner::evaluate_array_filter(
        FilterOperation op,
        DescriptorList const& unresolved_tokens,
        std::string& array_text,
        std::shared_ptr<Literal> const& operand
) -> EvaluatedValue {
    if (array_text.capacity() < (array_text.size() + simdjson::SIMDJSON_PADDING)) {
        array_text.reserve(array_text.size() + simdjson::SIMDJSON_PADDING);
    }
    auto obj = m_array_parser.iterate(array_text);
    simdjson::ondemand::array array = obj.get_array();

    bool const negate{rewrite_nexists_array_op(op)};
    prepare_array_search(op, operand);
    return evaluate_array_filter_array(array, op, unresolved_tokens, 0, operand).to_value(negate);
}

auto QueryRunner::prepare_array_search(FilterOperation op, std::shared_ptr<Literal> const& operand)
        -> void {
    bool const searches_for_value{FilterOperation::EXISTS != op && FilterOperation::NEXISTS != op};
    m_maybe_string = searches_for_value && operand->as_string(m_array_search_string, op);
    m_maybe_number = searches_for_value
                     && (operand->can_match_op(LiteralType::IntegerT, op)
                         || operand->can_match_op(LiteralType::FloatT, op));
}

auto QueryRunner::evaluate_array_number_filter(
        simdjson::ondemand::value& value,
        FilterOperation op,
        std::shared_ptr<Literal> const& operand
) const -> bool {
    if (operand->has_wildcard()) {
        // simdjson's `raw_json_token()` includes any whitespace between the token and the next one.
        bool const matched{clp::string_utils::wildcard_match_unsafe(
                clp::string_utils::trim_trailing_whitespace(value.raw_json_token()),
                m_array_search_string,
                false == m_ignore_case
        )};
        return (FilterOperation::EQ == op) == matched;
    }

    auto const number{value.get_number().value()};
    if (number.is_double()) {
        double op_value{};
        return operand->as_float(op_value, op) && eval(op, number.get_double(), op_value);
    }

    int64_t op_value{};
    if (false == operand->as_int(op_value, op)) {
        return false;
    }
    if (number.is_uint64()) {
        // TODO: once we properly support unsigned at at least the AST level we should replace this
        // with something like operand->as_uint(op_value)
        auto const op_value_as_uint{bit_cast<uint64_t, int64_t>(op_value)};
        return eval(op, number.get_uint64(), op_value_as_uint);
    }
    return eval(op, number.get_int64(), op_value);
}

auto QueryRunner::evaluate_array_filter_value(
        simdjson::ondemand::value& item,
        FilterOperation op,
        DescriptorList const& unresolved_tokens,
        size_t cur_idx,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    bool const path_consumed{unresolved_tokens.size() == cur_idx};
    switch (item.type()) {
        case simdjson::ondemand::json_type::object: {
            simdjson::ondemand::object nested_object = item.get_object();
            return evaluate_array_filter_object(
                    nested_object,
                    op,
                    unresolved_tokens,
                    cur_idx,
                    operand
            );
        }
        case simdjson::ondemand::json_type::array: {
            simdjson::ondemand::array nested_array = item.get_array();
            return evaluate_array_filter_array(
                    nested_array,
                    op,
                    unresolved_tokens,
                    cur_idx,
                    operand
            );
        }
        default:
            return path_consumed ? evaluate_array_filter_scalar(item, op, operand)
                                 : ArrayScanResult{};
    }
}

auto
QueryRunner::null_operand_scan_result(FilterOperation op, std::shared_ptr<Literal> const& operand)
        -> ArrayScanResult {
    if (op == FilterOperation::EXISTS || false == operand->as_null(op)) {
        return {};
    }
    return {.compatible = true, .matched = FilterOperation::NEQ == op};
}

auto QueryRunner::evaluate_array_filter_scalar(
        simdjson::ondemand::value& item,
        FilterOperation op,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    switch (item.type()) {
        case simdjson::ondemand::json_type::string: {
            if (false == m_maybe_string) {
                return {};
            }
            return {.compatible = true,
                    .matched = (FilterOperation::EQ == op)
                               == clp::string_utils::wildcard_match_unsafe(
                                       item.get_string().value(),
                                       m_array_search_string,
                                       false == m_ignore_case
                               )};
        }
        case simdjson::ondemand::json_type::number: {
            if (m_maybe_number) {
                return {.compatible = true,
                        .matched = evaluate_array_number_filter(item, op, operand)};
            }
            return null_operand_scan_result(op, operand);
        }
        case simdjson::ondemand::json_type::boolean: {
            bool operand_value{};
            if (operand->as_bool(operand_value, op)) {
                return {.compatible = true, .matched = eval(op, item.get_bool(), operand_value)};
            }
            return null_operand_scan_result(op, operand);
        }
        case simdjson::ondemand::json_type::null: {
            if (op == FilterOperation::EXISTS || false == operand->as_null(op)) {
                return {};
            }
            return {.compatible = true, .matched = FilterOperation::EQ == op};
        }
        default:
            return {};
    }
}

auto QueryRunner::evaluate_array_filter_array(
        simdjson::ondemand::array& array,
        FilterOperation op,
        DescriptorList const& unresolved_tokens,
        size_t cur_idx,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    ArrayScanResult result{};
    for (simdjson::ondemand::value item : array) {
        if (result.merge(
                    evaluate_array_filter_value(item, op, unresolved_tokens, cur_idx, operand)
            ))
        {
            break;
        }
    }
    return result;
}

auto QueryRunner::evaluate_array_filter_object(
        simdjson::ondemand::object& object,
        FilterOperation op,
        DescriptorList const& unresolved_tokens,
        size_t cur_idx,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    if (cur_idx >= unresolved_tokens.size()) {
        return {};
    }

    ArrayScanResult result{};
    for (auto field : object) {
        if (field.unescaped_key(true).value() != unresolved_tokens[cur_idx].get_token()) {
            continue;
        }

        auto const next_idx{cur_idx + 1};
        if (next_idx == unresolved_tokens.size() && op == FilterOperation::EXISTS) {
            return {.compatible = true, .matched = true};
        }

        simdjson::ondemand::value item = field.value();
        if (result.merge(
                    evaluate_array_filter_value(item, op, unresolved_tokens, next_idx, operand)
            ))
        {
            break;
        }
    }
    return result;
}

auto QueryRunner::evaluate_wildcard_array_filter(
        FilterOperation op,
        std::string& value,
        std::shared_ptr<Literal> const& operand
) -> EvaluatedValue {
    if (value.capacity() < (value.size() + simdjson::SIMDJSON_PADDING)) {
        value.reserve(value.size() + simdjson::SIMDJSON_PADDING);
    }
    auto obj = m_array_parser.iterate(value);
    simdjson::ondemand::array array = obj.get_array();

    bool const negate{rewrite_nexists_array_op(op)};
    prepare_array_search(op, operand);
    return evaluate_wildcard_array_filter(array, op, operand).to_value(negate);
}

auto QueryRunner::evaluate_wildcard_array_filter(
        simdjson::ondemand::array& array,
        FilterOperation op,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    ArrayScanResult result{};
    for (auto item : array) {
        if (result.merge(evaluate_wildcard_array_filter_value(item.value(), op, operand))) {
            break;
        }
    }
    return result;
}

auto QueryRunner::evaluate_wildcard_array_filter(
        simdjson::ondemand::object& object,
        FilterOperation op,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    ArrayScanResult result{};
    for (auto field : object) {
        simdjson::ondemand::value item = field.value();
        if (result.merge(evaluate_wildcard_array_filter_value(item, op, operand))) {
            break;
        }
    }
    return result;
}

auto QueryRunner::evaluate_wildcard_array_filter_value(
        simdjson::ondemand::value& item,
        FilterOperation op,
        std::shared_ptr<Literal> const& operand
) const -> ArrayScanResult {
    switch (item.type()) {
        case simdjson::ondemand::json_type::object: {
            simdjson::ondemand::object nested_object = item.get_object();
            return evaluate_wildcard_array_filter(nested_object, op, operand);
        }
        case simdjson::ondemand::json_type::array: {
            simdjson::ondemand::array nested_array = item.get_array();
            return evaluate_wildcard_array_filter(nested_array, op, operand);
        }
        default:
            return evaluate_array_filter_scalar(item, op, operand);
    }
}

bool QueryRunner::evaluate_bool_filter(
        FilterOperation op,
        std::vector<BaseColumnReader*> const& readers,
        std::shared_ptr<Literal> const& operand
) {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    bool op_value;
    if (false == operand->as_bool(op_value, op)) {
        return false;
    }

    bool rvalue = false;
    for (BaseColumnReader* reader : readers) {
        bool value = std::get<uint8_t>(reader->extract_value(m_cur_message));
        switch (op) {
            case FilterOperation::EQ:
                rvalue = value == op_value;
                break;
            case FilterOperation::NEQ:
                rvalue = value != op_value;
                break;
            default:
                rvalue = false;
                break;
        }
        if (rvalue) {
            return true;
        }
    }
    return false;
}

auto QueryRunner::get_or_build_clp_query(std::string const& query_string) -> clp::Query* {
    auto const existing{m_string_query_map.find(query_string)};
    if (m_string_query_map.end() != existing) {
        return existing->second.has_value() ? &existing->second.value() : nullptr;
    }

    // search on log type dictionary
    clp::epochtime_t placeholder_timestamp{};
    auto const [it, _]{m_string_query_map.emplace(
            query_string,
            clp::GrepCore::process_raw_query(
                    *m_archive_reader->get_log_type_dictionary(),
                    *m_archive_reader->get_variable_dictionary(),
                    query_string,
                    placeholder_timestamp,
                    placeholder_timestamp,
                    m_ignore_case
            )
    )};
    return it->second.has_value() ? &it->second.value() : nullptr;
}

auto QueryRunner::get_or_build_var_matches(std::string const& query_string)
        -> absl::flat_hash_set<variable_dictionary_id_t>* {
    auto const [it, inserted]{m_string_var_match_map.try_emplace(query_string)};
    auto& matching_vars{it->second};
    if (false == inserted) {
        return &matching_vars;
    }

    auto const var_dict{m_archive_reader->get_variable_dictionary()};
    if (false == ast::has_unescaped_wildcards(query_string)) {
        auto const unescaped_query_string{clp::string_utils::unescape_string(query_string)};
        auto const entries{
                var_dict->get_entry_matching_value(unescaped_query_string, m_ignore_case)
        };

        for (auto const& entry : entries) {
            matching_vars.insert(entry->get_id());
        }
    } else {
        std::unordered_set<VariableDictionaryEntry const*> matching_entries;
        var_dict->get_entries_matching_wildcard_string(
                query_string,
                m_ignore_case,
                matching_entries
        );
        for (auto const& entry : matching_entries) {
            matching_vars.emplace(entry->get_id());
        }
    }
    return &matching_vars;
}

auto QueryRunner::FoldingFrame::add_operand_value(std::optional<bool> value) -> void {
    if (false == value.has_value()) {
        ++next_operand;
        return;
    }
    if (deciding_value == value.value()) {
        is_decided = true;
        return;
    }
    if (auto* const any_occurrence{dynamic_cast<ast::AnyOccurrenceExpr*>(connective)};
        nullptr != any_occurrence)
    {
        // Every constant operand of an `AnyOccurrenceExpr` is a defined occurrence.
        any_occurrence->set_has_defined_occurrence();
    }
    next_operand = connective->get_op_list().erase(next_operand);
}

auto QueryRunner::FoldingFrame::get_value() const -> std::optional<bool> {
    if (is_decided) {
        return deciding_value != connective->is_inverted();
    }
    if (0 == connective->get_num_operands()) {
        return deciding_value == connective->is_inverted();
    }
    return std::nullopt;
}

auto QueryRunner::fold_dictionary_constants(Expression& root) -> std::optional<bool> {
    if (is_leaf_expression(root)) {
        return fold_filter(root);
    }
    auto const new_frame{[](Expression& connective) -> FoldingFrame {
        bool const is_and{nullptr != dynamic_cast<AndExpr*>(&connective)};
        if (false == is_and && nullptr == dynamic_cast<OrExpr*>(&connective)
            && nullptr == dynamic_cast<ast::AnyOccurrenceExpr*>(&connective))
        {
            throw ReaderUtils::OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
        }
        return {.connective = &connective,
                .next_operand = connective.op_begin(),
                .deciding_value = false == is_and};
    }};

    std::vector<FoldingFrame> frames{new_frame(root)};
    while (true) {
        auto& frame{frames.back()};
        if (frame.is_decided || frame.connective->op_end() == frame.next_operand) {
            auto const value{frame.get_value()};
            frames.pop_back();
            if (frames.empty()) {
                return value;
            }
            frames.back().add_operand_value(value);
            continue;
        }
        auto& operand{static_cast<Expression&>(**frame.next_operand)};
        if (is_leaf_expression(operand)) {
            frame.add_operand_value(fold_filter(operand));
            continue;
        }
        frames.push_back(new_frame(operand));
    }
}

auto QueryRunner::fold_filter(Expression& leaf) -> std::optional<bool> {
    if (auto const constant{ast::EmptyExpr::as_constant(leaf)}; constant.has_value()) {
        return constant;
    }
    auto& filter{dynamic_cast<FilterExpr&>(leaf)};
    auto const column{filter.get_column()};
    if (LiteralType::StringT != column->get_literal_type()) {
        return std::nullopt;
    }
    auto const op{filter.get_operation()};
    if (FilterOperation::EQ != op && FilterOperation::NEQ != op) {
        throw ReaderUtils::OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
    }
    std::string query_string;
    if (false == filter.get_operand()->as_string(query_string, op)) {
        throw ReaderUtils::OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }

    bool can_match{};
    if (NodeType::ClpString == m_schema_tree->get_node(column->get_bound_node_id()).get_type()) {
        auto* const query{get_or_build_clp_query(query_string)};
        m_expr_clp_query.try_emplace(&filter, query);
        can_match = nullptr != query;
    } else {
        auto const* const matching_vars{get_or_build_var_matches(query_string)};
        m_expr_var_match_map.try_emplace(&filter, matching_vars);
        can_match = false == matching_vars->empty();
    }
    if (can_match) {
        return std::nullopt;
    }
    // No stored string equals the operand, so `EQ` is false and `NEQ` is true for every record.
    return (FilterOperation::NEQ == op) != filter.is_inverted();
}

bool QueryRunner::evaluate_epoch_date_filter(
        FilterOperation op,
        DeprecatedDateStringColumnReader* reader,
        std::shared_ptr<Literal>& operand
) {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    int64_t op_value;
    if (false == operand->as_int(op_value, op)) {
        return false;
    }

    return evaluate_int_filter_core(op, reader->get_encoded_time(m_cur_message), op_value);
}

auto QueryRunner::evaluate_timestamp_filter(
        ast::FilterOperation op,
        TimestampColumnReader* reader,
        std::shared_ptr<ast::Literal>& operand
) -> bool {
    if (FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op) {
        return true;
    }

    int64_t op_value{};
    if (false == operand->as_int(op_value, op)) {
        return false;
    }

    return evaluate_int_filter_core(op, reader->get_encoded_time(m_cur_message), op_value);
}
}  // namespace clp_s::search
