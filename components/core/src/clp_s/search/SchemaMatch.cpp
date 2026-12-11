#include "SchemaMatch.hpp"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <unordered_set>
#include <utility>
#include <vector>

#include <fmt/format.h>
#include <utils/profiling/ScopedProfiler.hpp>

#include <clp_s/archive_constants.hpp>
#include <clp_s/ArchiveReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/Schema.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/search/ast/AndExpr.hpp>
#include <clp_s/search/ast/AnyOccurrenceExpr.hpp>
#include <clp_s/search/ast/ColumnDescriptor.hpp>
#include <clp_s/search/ast/EmptyExpr.hpp>
#include <clp_s/search/ast/Expression.hpp>
#include <clp_s/search/ast/FilterExpr.hpp>
#include <clp_s/search/ast/FilterOperation.hpp>
#include <clp_s/search/ast/Literal.hpp>
#include <clp_s/search/ast/NegationNormalForm.hpp>
#include <clp_s/search/ast/OrExpr.hpp>
#include <clp_s/search/ast/SearchUtils.hpp>
#include <clp_s/search/ast/ValueLiteral.hpp>
#include <clp_s/search/ClppMatcher.hpp>
#include <clp_s/search/ColumnResolver.hpp>
#include <clp_s/search/EvaluateTimestampIndex.hpp>
#include <clp_s/search/string_storage_utils.hpp>
#include <clp_s/Utils.hpp>
#include <clpp/Interpretation.hpp>
#include <clpp/ParsingSpecCache.hpp>

using clp_s::search::ast::AndExpr;
using clp_s::search::ast::AnyOccurrenceExpr;
using clp_s::search::ast::ColumnDescriptor;
using clp_s::search::ast::DescriptorList;
using clp_s::search::ast::DescriptorToken;
using clp_s::search::ast::EmptyExpr;
using clp_s::search::ast::Expression;
using clp_s::search::ast::FilterExpr;
using clp_s::search::ast::FilterOperation;
using clp_s::search::ast::NegationNormalForm;
using clp_s::search::ast::OrExpr;

namespace clp_s::search {
namespace {
/**
 * @param expr
 * @return Whether `expr` is an And.
 */
[[nodiscard]] auto is_and(Expression const& expr) -> bool;

/**
 * @param expr
 * @return Whether `expr` is an And or an Or.
 */
[[nodiscard]] auto is_connective(Expression const& expr) -> bool;

/**
 * @param op
 * @return Whether `op` is EXISTS or NEXISTS.
 */
[[nodiscard]] auto is_existence_operation(FilterOperation op) -> bool;

/**
 * @param filter
 * @return `filter`'s operand converted to a string.
 * @return std::nullopt if the filter has no operand or the operand isn't a string under the
 * filter's operation.
 */
[[nodiscard]] auto operand_as_string(FilterExpr const& filter) -> std::optional<std::string>;

/**
 * Combines operands with And or Or, merging the operands of a non-inverted operand of the same
 * kind into the result.
 * @param is_and Whether to combine with And rather than Or.
 * @param operands Non-constant expressions.
 * @return The combination: the constant an empty And or Or evaluates to if there is no operand, and
 * the operand itself if there is one.
 */
[[nodiscard]] auto combine(bool is_and, std::vector<std::shared_ptr<Expression>>& operands)
        -> std::shared_ptr<Expression>;

/**
 * Inverts `expr` if required, pushing the inversion down to its leaves.
 * @param expr A non-inverted expression.
 * @param inverted Whether to invert `expr`.
 * @return The resulting expression.
 */
[[nodiscard]] auto apply_inversion(std::shared_ptr<Expression> expr, bool inverted)
        -> std::shared_ptr<Expression>;

/**
 * @param node_ids MPT node IDs in ascending order.
 * @param node_id
 * @return Whether `node_ids` contains `node_id`.
 */
[[nodiscard]] auto contains_node(std::vector<mpt_node_id_t> const& node_ids, mpt_node_id_t node_id)
        -> bool;

/**
 * Removes the constants from `expressions`.
 * @param expressions
 * @return Whether one of the removed constants was true.
 */
[[nodiscard]] auto remove_constants(std::vector<std::shared_ptr<Expression>>& expressions) -> bool;

/**
 * @param column
 * @return Whether `column` matches values of every type other than null, and with them the objects
 * and arrays that are values of no literal type.
 */
[[nodiscard]] auto matches_every_non_null_type(ColumnDescriptor const& column) -> bool;

auto is_and(Expression const& expr) -> bool {
    return nullptr != dynamic_cast<AndExpr const*>(&expr);
}

auto is_connective(Expression const& expr) -> bool {
    return is_and(expr) || nullptr != dynamic_cast<OrExpr const*>(&expr);
}

auto is_existence_operation(FilterOperation op) -> bool {
    return FilterOperation::EXISTS == op || FilterOperation::NEXISTS == op;
}

auto operand_as_string(FilterExpr const& filter) -> std::optional<std::string> {
    auto const operand{filter.get_operand()};
    if (nullptr == operand) {
        return std::nullopt;
    }
    std::string query;
    if (false == operand->as_string(query, filter.get_operation())) {
        return std::nullopt;
    }
    return query;
}

auto combine(bool is_and, std::vector<std::shared_ptr<Expression>>& operands)
        -> std::shared_ptr<Expression> {
    if (operands.empty()) {
        return EmptyExpr::create_constant(is_and);
    }
    if (1 == operands.size()) {
        return std::move(operands.front());
    }
    auto combined{is_and ? AndExpr::create() : OrExpr::create()};
    for (auto const& operand : operands) {
        bool const is_same_kind{
                is_connective(*operand) && is_and == clp_s::search::is_and(*operand)
        };
        if (is_same_kind && false == operand->is_inverted()) {
            ast::splice_into(combined, operand, combined->op_end());
            continue;
        }
        combined->add_operand(operand);
    }
    return combined;
}

auto apply_inversion(std::shared_ptr<Expression> expr, bool inverted)
        -> std::shared_ptr<Expression> {
    if (false == inverted) {
        return expr;
    }
    expr->invert();
    return NegationNormalForm{}.run(expr);
}

auto contains_node(std::vector<mpt_node_id_t> const& node_ids, mpt_node_id_t node_id) -> bool {
    return std::binary_search(node_ids.begin(), node_ids.end(), node_id);
}

auto remove_constants(std::vector<std::shared_ptr<Expression>>& expressions) -> bool {
    bool has_true_constant{false};
    std::erase_if(expressions, [&](std::shared_ptr<Expression> const& expression) -> bool {
        auto const constant{EmptyExpr::as_constant(*expression)};
        has_true_constant |= constant.value_or(false);
        return constant.has_value();
    });
    return has_true_constant;
}

auto matches_every_non_null_type(ColumnDescriptor const& column) -> bool {
    constexpr ast::literal_type_bitmask_t cNonNullTypes{ast::cAllTypes & ~ast::LiteralType::NullT};
    return cNonNullTypes == (column.get_matching_types() & cNonNullTypes);
}
}  // namespace

SchemaMatch::SchemaMatch(
        std::shared_ptr<ArchiveReader> archive_reader,
        bool case_sensitive,
        std::shared_ptr<clpp::ParsingSpecCache> parsing_spec_cache
)
        : m_archive_reader{std::move(archive_reader)},
          m_tree{m_archive_reader->get_schema_tree()},
          m_schemas{m_archive_reader->get_schema_map()},
          m_timestamp_dict{m_archive_reader->get_timestamp_dictionary()},
          m_column_resolver{m_tree},
          m_clpp_matcher{m_archive_reader.get(), case_sensitive, std::move(parsing_spec_cache)} {}

auto SchemaMatch::run(std::shared_ptr<Expression>& expr) -> std::shared_ptr<Expression> {
    PROFILE_SCOPE("schema_match");
    expr = NegationNormalForm{}.run(expr);
    build_filter_plans(expr);

    for (auto const& [schema_id, schema] : *m_schemas) {
        auto const schema_nodes{collect_schema_nodes(schema_id, schema)};
        auto schema_expr{lower_expression(*expr, schema_nodes)};
        if (auto const constant{EmptyExpr::as_constant(*schema_expr)};
            constant.has_value() && false == constant.value())
        {
            continue;
        }
        m_num_schema_filters += count_filters(*schema_expr);
        m_matched_schema_ids.emplace(schema_id);
        m_schema_to_expression.emplace(schema_id, std::move(schema_expr));
    }

    if (m_schema_to_expression.empty()) {
        return EmptyExpr::create();
    }
    return expr;
}

auto SchemaMatch::release_schema_expressions() -> std::map<int32_t, std::shared_ptr<Expression>> {
    return std::exchange(m_schema_to_expression, {});
}

auto SchemaMatch::build_filter_plans(std::shared_ptr<Expression> const& expr) -> void {
    std::vector<std::shared_ptr<Expression>> pending{expr};
    while (false == pending.empty()) {
        auto const cur{std::move(pending.back())};
        pending.pop_back();
        if (is_connective(*cur)) {
            for (auto const& operand : cur->get_op_list()) {
                pending.push_back(std::static_pointer_cast<Expression>(operand));
            }
            continue;
        }
        auto const* const filter{dynamic_cast<FilterExpr const*>(cur.get())};
        if (nullptr == filter) {
            continue;
        }
        auto plan{build_filter_plan(*filter)};
        // TODO: The index can also prove that a filter holds for every value of the timestamp
        // column, which isn't used: such a filter still has to be evaluated wherever the column
        // has other occurrences.
        plan.excluded_by_timestamp_index
                = EvaluatedValue::False == EvaluateTimestampIndex{m_timestamp_dict}.run(cur);
        m_filter_plans.emplace(filter, std::move(plan));
    }
}

auto SchemaMatch::build_filter_plan(FilterExpr const& filter) -> FilterPlan {
    auto const column{filter.get_column()};
    auto const op{filter.get_operation()};
    FilterPlan plan;
    plan.is_existence = is_existence_operation(op);
    bool const is_shape_query{column->is_shape_query()};
    auto resolved{m_column_resolver.resolve(*column)};
    if (is_shape_query && resolved.node_ids.empty()) {
        throw std::runtime_error{fmt::format(
                "{}(<col>) can only be applied to StructurizedText or ParentRule columns; no "
                "StructurizedText or ParentRule nodes match column \"{}\".",
                ColumnDescriptor::function_to_str(column->get_function()),
                column->to_string()
        )};
    }

    auto const query{plan.is_existence ? std::nullopt : operand_as_string(filter)};
    for (auto const node_id : resolved.node_ids) {
        if (false == m_tree->get_node(node_id).is_decomposable()) {
            (plan.is_existence ? plan.present_node_ids : plan.scalar_node_ids).push_back(node_id);
            continue;
        }
        if (plan.is_existence) {
            plan.present_schema_ids.push_back(&get_schemas_with_decomposable_node(node_id));
            continue;
        }
        if (FilterOperation::NEQ == op) {
            throw std::runtime_error{fmt::format(
                    "Column \"{}\" matches a StructurizedText or ParentRule node, which only "
                    "supports `=` and `NOT =`; `!=` is not supported.",
                    column->to_string()
            )};
        }
        if (query.has_value()) {
            plan.text_filters.push_back(get_text_filter_plan(
                    node_id,
                    query.value(),
                    is_shape_query,
                    filter.get_operand()->has_wildcard()
            ));
        }
    }

    for (auto& [node_id, remaining_tokens] : resolved.array_paths) {
        // An array is itself an occurrence of a column whose path ends at it or matches every
        // value nested in it, so only a path naming keys inside the array requires a search.
        bool const names_nested_key{
                false == remaining_tokens.empty() && false == remaining_tokens.front().wildcard()
        };
        if (plan.is_existence && false == names_nested_key) {
            plan.present_node_ids.push_back(node_id);
            continue;
        }
        plan.array_paths[node_id].push_back(std::move(remaining_tokens));
    }
    if (plan.is_existence && matches_every_non_null_type(*column)) {
        add_container_occurrences(resolved.container_node_ids, plan);
    }
    std::ranges::sort(plan.present_node_ids);
    return plan;
}

auto SchemaMatch::add_container_occurrences(
        std::vector<mpt_node_id_t> const& container_node_ids,
        FilterPlan& plan
) -> void {
    std::unordered_set<mpt_node_id_t> visited;
    std::vector<mpt_node_id_t> pending{container_node_ids};
    while (false == pending.empty()) {
        auto const node_id{pending.back()};
        pending.pop_back();
        if (false == visited.emplace(node_id).second) {
            continue;
        }
        auto const& node{m_tree->get_node(node_id)};
        if (node.is_decomposable()) {
            plan.present_schema_ids.push_back(&get_schemas_with_decomposable_node(node_id));
            continue;
        }
        plan.present_node_ids.push_back(node_id);
        auto const& children_ids{node.get_children_ids()};
        pending.insert(pending.end(), children_ids.begin(), children_ids.end());
    }
}

auto SchemaMatch::get_text_filter_plan(
        mpt_node_id_t node_id,
        std::string const& query,
        bool is_shape_query,
        bool has_wildcard
) -> std::shared_ptr<TextFilterPlan const> {
    auto [plan_it, inserted]{m_text_filter_plans.try_emplace({node_id, is_shape_query, query})};
    if (false == inserted) {
        return plan_it->second;
    }
    auto plan{std::make_shared<TextFilterPlan>()};
    plan->structurized_text_id = m_tree->find_matching_subtree_root_in_subtree(
            constants::cRootNodeId,
            node_id,
            NodeType::StructurizedText
    );
    plan->defined_schema_ids = &get_schemas_with_decomposable_node(node_id);
    if (is_shape_query) {
        plan->matched_schema_ids = m_clpp_matcher.find_matching_schemas(
                plan->structurized_text_id,
                m_tree->build_ls_rule_name(node_id),
                query
        );
    } else {
        add_interpretations(node_id, query, has_wildcard, *plan);
    }
    plan_it->second = std::move(plan);
    return plan_it->second;
}

auto SchemaMatch::add_interpretations(
        mpt_node_id_t node_id,
        std::string_view query,
        bool has_wildcard,
        TextFilterPlan& plan
) -> void {
    if (NodeType::StructurizedText == m_tree->get_node(node_id).get_type() && false == has_wildcard)
    {
        // Every StructurizedText's text satisfies `should_structurize`, so a query without
        // wildcards that doesn't can equal none of them.
        auto const should_structurize{m_clpp_matcher.should_structurize(query)};
        if (should_structurize.has_error()) {
            throw std::runtime_error{fmt::format(
                    "Failed to read the archive's parsing spec - ({}) {}",
                    should_structurize.error().category().name(),
                    should_structurize.error().message()
            )};
        }
        if (false == should_structurize.value()) {
            return;
        }
    }

    auto const matches{m_clpp_matcher.decompose_query(
            plan.structurized_text_id,
            query,
            m_tree->build_ls_rule_name(node_id)
    )};
    if (matches.has_error()) {
        throw std::runtime_error{fmt::format(
                "Failed to decompose query - ({}) {}",
                matches.error().category().name(),
                matches.error().message()
        )};
    }
    ++m_num_clpp_decompositions;
    m_num_clpp_interpretations += matches.value().size();

    for (auto const& [occurrences, leaf_queries] : matches.value()) {
        if (leaf_queries.empty()) {
            for (auto const& [schema_id, _] : occurrences) {
                plan.matched_schema_ids.emplace(schema_id);
            }
            continue;
        }
        auto constraints{resolve_leaf_constraints(node_id, leaf_queries)};
        if (false == constraints.has_value()) {
            continue;
        }
        auto const interpretation_idx{plan.interpretations.size()};
        plan.interpretations.push_back(std::move(constraints.value()));
        for (auto const& [schema_id, occurrence_indices] : occurrences) {
            auto& applicable{plan.schema_to_interpretation_occurrences[schema_id]};
            for (auto const occurrence_idx : occurrence_indices) {
                applicable.emplace_back(interpretation_idx, occurrence_idx);
            }
        }
    }
    for (auto const schema_id : plan.matched_schema_ids) {
        plan.schema_to_interpretation_occurrences.erase(schema_id);
    }
}

auto SchemaMatch::get_schemas_with_decomposable_node(mpt_node_id_t node_id)
        -> std::unordered_set<int32_t> const& {
    auto [schemas_it, inserted]{m_decomposable_node_to_schemas.try_emplace(node_id)};
    if (inserted) {
        schemas_it->second = m_clpp_matcher.find_matching_schemas(
                m_tree->find_matching_subtree_root_in_subtree(
                        constants::cRootNodeId,
                        node_id,
                        NodeType::StructurizedText
                ),
                m_tree->build_ls_rule_name(node_id),
                std::nullopt
        );
    }
    return schemas_it->second;
}

auto SchemaMatch::resolve_leaf_constraints(
        mpt_node_id_t decomposition_root,
        std::vector<clpp::LeafQuery> const& leaf_queries
) const -> std::optional<std::vector<LeafConstraint>> {
    // The rule names of a leaf are relative to the StructurizedText, so those naming the path from
    // the StructurizedText to `decomposition_root` are skipped.
    std::vector<std::string_view> root_rule_names;
    for (auto node_id{decomposition_root};
         NodeType::StructurizedText != m_tree->get_node(node_id).get_type();
         node_id = m_tree->get_node(node_id).get_parent_id())
    {
        root_rule_names.emplace_back(m_tree->get_node(node_id).get_key_name());
    }
    std::ranges::reverse(root_rule_names);

    std::vector<LeafConstraint> constraints;
    constraints.reserve(leaf_queries.size());
    for (auto const& leaf : leaf_queries) {
        auto const rule_names{clpp::split_qualified_name(leaf.m_qualified_name)};
        size_t rule_name_idx{0};
        while (rule_name_idx < rule_names.size() && rule_name_idx < root_rule_names.size()
               && root_rule_names.at(rule_name_idx) == rule_names.at(rule_name_idx))
        {
            ++rule_name_idx;
        }
        std::vector<mpt_node_id_t> node_ids{decomposition_root};
        for (; rule_name_idx < rule_names.size() && false == node_ids.empty(); ++rule_name_idx) {
            std::vector<mpt_node_id_t> child_ids;
            for (auto const node_id : node_ids) {
                for (auto const child_id : m_tree->get_node(node_id).get_children_ids()) {
                    if (m_tree->get_node(child_id).get_key_name() == rule_names.at(rule_name_idx)) {
                        child_ids.push_back(child_id);
                    }
                }
            }
            node_ids = std::move(child_ids);
        }
        if (node_ids.empty()) {
            return std::nullopt;
        }
        std::ranges::sort(node_ids);
        constraints.push_back(
                {.node_ids = std::move(node_ids),
                 .leaf_position = leaf.m_leaf_position,
                 .operand = ast::ValueLiteral::create_from_string(leaf.m_query)}
        );
    }
    return constraints;
}

auto SchemaMatch::ConnectiveFrame::add_lowered_operand(std::shared_ptr<Expression> operand)
        -> void {
    auto const constant{EmptyExpr::as_constant(*operand)};
    if (false == constant.has_value()) {
        operands.push_back(std::move(operand));
        return;
    }
    // A true operand of an And and a false operand of an Or don't affect the result.
    decided |= is_and != constant.value();
}

auto SchemaMatch::collect_schema_nodes(int32_t schema_id, Schema const& schema) -> SchemaNodes {
    SchemaNodes nodes{.schema_id = schema_id, .node_ids = {}};
    schema.get_view().for_each_node_id([&](mpt_node_id_t node_id) -> void {
        nodes.node_ids.push_back(node_id);
    });
    std::ranges::sort(nodes.node_ids);
    auto const [duplicates_begin, duplicates_end]{std::ranges::unique(nodes.node_ids)};
    nodes.node_ids.erase(duplicates_begin, duplicates_end);
    return nodes;
}

auto SchemaMatch::lower_expression(Expression& expr, SchemaNodes const& schema)
        -> std::shared_ptr<Expression> {
    if (false == is_connective(expr)) {
        return lower_leaf(expr, schema);
    }
    std::vector<ConnectiveFrame> frames;
    frames.push_back(
            {.connective = &expr,
             .next_operand = expr.op_begin(),
             .is_and = is_and(expr),
             .operands = {}}
    );
    std::shared_ptr<Expression> completed;
    while (false == frames.empty()) {
        auto* const nested_connective{
                lower_leaf_operands(frames.back(), std::move(completed), schema)
        };
        completed = nullptr;
        if (nullptr != nested_connective) {
            frames.push_back(
                    {.connective = nested_connective,
                     .next_operand = nested_connective->op_begin(),
                     .is_and = is_and(*nested_connective),
                     .operands = {}}
            );
            continue;
        }
        auto& frame{frames.back()};
        completed = frame.decided ? EmptyExpr::create_constant(false == frame.is_and)
                                  : combine(frame.is_and, frame.operands);
        frames.pop_back();
    }
    return completed;
}

auto SchemaMatch::lower_leaf_operands(
        ConnectiveFrame& frame,
        std::shared_ptr<Expression> lowered_operand,
        SchemaNodes const& schema
) -> Expression* {
    if (nullptr != lowered_operand) {
        frame.add_lowered_operand(std::move(lowered_operand));
    }
    while (false == frame.decided && frame.connective->op_end() != frame.next_operand) {
        auto* const operand{std::static_pointer_cast<Expression>(*frame.next_operand++).get()};
        if (is_connective(*operand)) {
            return operand;
        }
        frame.add_lowered_operand(lower_leaf(*operand, schema));
    }
    return nullptr;
}

auto SchemaMatch::lower_leaf(Expression const& leaf, SchemaNodes const& schema)
        -> std::shared_ptr<Expression> {
    if (auto const constant{EmptyExpr::as_constant(leaf)}; constant.has_value()) {
        return EmptyExpr::create_constant(constant.value());
    }
    auto const* const filter{dynamic_cast<FilterExpr const*>(&leaf)};
    if (nullptr == filter) {
        throw std::runtime_error{"Schema matching got an expression it can't lower."};
    }
    auto const& plan{m_filter_plans.at(filter)};
    return plan.is_existence ? lower_existence_filter(*filter, plan, schema)
                             : lower_value_filter(*filter, plan, schema);
}

auto SchemaMatch::lower_value_filter(
        FilterExpr const& filter,
        FilterPlan const& plan,
        SchemaNodes const& schema
) -> std::shared_ptr<Expression> {
    // The filter on the occurrences every record of the schema has, without those that are false
    // for every record, and on the unstructured arrays, which only some records may have a
    // compatible value in.
    std::vector<std::shared_ptr<Expression>> defined_occurrences;
    std::vector<std::shared_ptr<Expression>> array_occurrences;
    for (auto const node_id : schema.node_ids) {
        if (contains_node(plan.scalar_node_ids, node_id)) {
            defined_occurrences.push_back(build_column_filter(filter, plan, node_id));
        }
        auto const paths_it{plan.array_paths.find(node_id)};
        if (plan.array_paths.end() == paths_it) {
            continue;
        }
        for (auto const& remaining_tokens : paths_it->second) {
            array_occurrences.push_back(
                    build_array_filter(filter, filter.get_operation(), node_id, remaining_tokens)
            );
        }
    }
    for (auto const& text_filter : plan.text_filters) {
        if (auto occurrence{build_text_filter(*text_filter, schema)}; occurrence.has_value()) {
            defined_occurrences.push_back(std::move(occurrence.value()));
        }
    }
    auto const num_defined_occurrences{defined_occurrences.size()};
    bool const holds_for_every_record{remove_constants(defined_occurrences)};

    bool const inverted{filter.is_inverted()};
    if (0 == num_defined_occurrences && array_occurrences.empty()) {
        return EmptyExpr::create_constant(false);
    }
    if (holds_for_every_record) {
        return EmptyExpr::create_constant(false == inverted);
    }
    if (array_occurrences.empty()) {
        return apply_inversion(combine(false, defined_occurrences), inverted);
    }
    if (false == inverted) {
        defined_occurrences.insert(
                defined_occurrences.end(),
                array_occurrences.begin(),
                array_occurrences.end()
        );
        return combine(false, defined_occurrences);
    }
    if (0 == num_defined_occurrences && 1 == array_occurrences.size()) {
        array_occurrences.front()->invert();
        return std::move(array_occurrences.front());
    }
    auto any_occurrence{AnyOccurrenceExpr::create(0 != num_defined_occurrences)};
    if (false == defined_occurrences.empty()) {
        any_occurrence->add_operand(combine(false, defined_occurrences));
    }
    for (auto const& array_occurrence : array_occurrences) {
        any_occurrence->add_operand(array_occurrence);
    }
    any_occurrence->invert();
    return any_occurrence;
}

auto SchemaMatch::lower_existence_filter(
        FilterExpr const& filter,
        FilterPlan const& plan,
        SchemaNodes const& schema
) -> std::shared_ptr<Expression> {
    bool const requires_presence{
            (FilterOperation::EXISTS == filter.get_operation()) != filter.is_inverted()
    };
    bool const present{
            std::ranges::any_of(
                    schema.node_ids,
                    [&](mpt_node_id_t node_id) -> bool {
                        return contains_node(plan.present_node_ids, node_id);
                    }
            )
            || std::ranges::any_of(
                    plan.present_schema_ids,
                    [&](std::unordered_set<int32_t> const* schema_ids) -> bool {
                        return schema_ids->contains(schema.schema_id);
                    }
            )
    };
    if (present) {
        return EmptyExpr::create_constant(requires_presence);
    }
    if (filter.get_column()->is_shape_query()) {
        return EmptyExpr::create_constant(false);
    }

    // The column may still exist inside an unstructured array, which varies between records: it is
    // present if some array contains it, and absent if none does.
    auto const operation{requires_presence ? FilterOperation::EXISTS : FilterOperation::NEXISTS};
    std::vector<std::shared_ptr<Expression>> array_filters;
    for (auto const node_id : schema.node_ids) {
        auto const paths_it{plan.array_paths.find(node_id)};
        if (plan.array_paths.end() == paths_it) {
            continue;
        }
        for (auto const& remaining_tokens : paths_it->second) {
            array_filters.push_back(
                    build_array_filter(filter, operation, node_id, remaining_tokens)
            );
        }
    }
    if (array_filters.empty()) {
        return EmptyExpr::create_constant(false == requires_presence);
    }
    return combine(false == requires_presence, array_filters);
}

auto SchemaMatch::build_column_filter(
        FilterExpr const& filter,
        FilterPlan const& plan,
        mpt_node_id_t node_id
) -> std::shared_ptr<Expression> {
    if (plan.excluded_by_timestamp_index
        && m_timestamp_dict->get_authoritative_timestamp_column_ids().contains(node_id))
    {
        // The filter with its inversion applied holds for no record, so before inversion it holds
        // for every record exactly when the filter is inverted.
        return EmptyExpr::create_constant(filter.is_inverted());
    }
    auto const op{filter.get_operation()};
    auto operand{filter.get_operand()};
    if ((FilterOperation::EQ == op || FilterOperation::NEQ == op)
        && can_never_equal_stored_string(*operand, m_tree->get_node(node_id).get_type()))
    {
        return EmptyExpr::create_constant(FilterOperation::NEQ == op);
    }
    auto column{get_node_column(node_id)};
    return FilterExpr::create(column, op, operand);
}

auto SchemaMatch::build_array_filter(
        FilterExpr const& filter,
        FilterOperation operation,
        mpt_node_id_t node_id,
        DescriptorList const& remaining_tokens
) -> std::shared_ptr<Expression> {
    // `FilterExpr::create` copies the column, so the copy is the one to modify.
    auto column{get_node_column(node_id)};
    auto operand{filter.get_operand()};
    auto array_filter{
            (nullptr == operand || is_existence_operation(operation))
                    ? FilterExpr::create(column, operation)
                    : FilterExpr::create(column, operation, operand)
    };
    std::static_pointer_cast<FilterExpr>(array_filter)
            ->get_column()
            ->set_unresolved_tokens(remaining_tokens);
    return array_filter;
}

auto SchemaMatch::build_text_filter(TextFilterPlan const& plan, SchemaNodes const& schema)
        -> std::optional<std::shared_ptr<Expression>> {
    if (false == plan.defined_schema_ids->contains(schema.schema_id)) {
        return std::nullopt;
    }
    if (plan.matched_schema_ids.contains(schema.schema_id)) {
        return EmptyExpr::create_constant(true);
    }
    auto const applicable_it{plan.schema_to_interpretation_occurrences.find(schema.schema_id)};
    if (plan.schema_to_interpretation_occurrences.end() == applicable_it) {
        return EmptyExpr::create_constant(false);
    }
    std::vector<std::shared_ptr<Expression>> interpretations;
    for (auto const& [interpretation_idx, occurrence_idx] : applicable_it->second) {
        std::vector<std::shared_ptr<Expression>> leaf_filters;
        for (auto const& constraint : plan.interpretations.at(interpretation_idx)) {
            leaf_filters.push_back(build_leaf_filter(
                    constraint,
                    plan.structurized_text_id,
                    occurrence_idx,
                    schema.schema_id
            ));
        }
        interpretations.push_back(combine(true, leaf_filters));
    }
    return combine(false, interpretations);
}

auto SchemaMatch::build_leaf_filter(
        LeafConstraint const& constraint,
        mpt_node_id_t structurized_text_id,
        size_t occurrence_idx,
        int32_t schema_id
) -> std::shared_ptr<Expression> {
    auto const node_id{m_clpp_matcher.find_leaf_node_id(
            schema_id,
            structurized_text_id,
            occurrence_idx,
            constraint.leaf_position
    )};
    if (false == node_id.has_value()
        || false == contains_node(constraint.node_ids, node_id.value()))
    {
        throw std::runtime_error{fmt::format(
                "Schema {} doesn't store a node of the queried leaf rule at position {} of "
                "occurrence {} of StructurizedText node {}.",
                schema_id,
                constraint.leaf_position,
                occurrence_idx,
                structurized_text_id
        )};
    }
    // `FilterExpr::create` copies the column, so the copy is the one to pin.
    auto column{get_node_column(node_id.value())};
    auto operand{constraint.operand};
    auto leaf_filter{FilterExpr::create(column, FilterOperation::EQ, operand)};
    std::static_pointer_cast<FilterExpr>(leaf_filter)
            ->get_column()
            ->pin_to_leaf(occurrence_idx, constraint.leaf_position);
    return leaf_filter;
}

auto SchemaMatch::get_node_column(mpt_node_id_t node_id) -> std::shared_ptr<ColumnDescriptor> {
    auto [column_it, inserted]{m_node_columns.try_emplace(node_id)};
    if (false == inserted) {
        return column_it->second;
    }
    auto const* node{&m_tree->get_node(node_id)};
    auto const type{SchemaNode::node_to_literal_type(node->get_type())};
    DescriptorList tokens;
    while (constants::cRootNodeId != node->get_parent_id()) {
        tokens.emplace_back(
                DescriptorToken::create_descriptor_from_literal_token(node->get_key_name())
        );
        node = &m_tree->get_node(node->get_parent_id());
    }
    std::ranges::reverse(tokens);
    column_it->second = ColumnDescriptor::create_from_descriptors(tokens, node->get_key_name())
                                ->copy_bound_to(node_id, type);
    return column_it->second;
}

auto SchemaMatch::count_filters(Expression const& expr) -> uint64_t {
    uint64_t num_filters{0};
    std::vector<std::reference_wrapper<Expression const>> pending{expr};
    while (false == pending.empty()) {
        auto const& cur{pending.back().get()};
        pending.pop_back();
        if (nullptr != dynamic_cast<FilterExpr const*>(&cur)) {
            ++num_filters;
            continue;
        }
        for (auto it{cur.op_begin()}; cur.op_end() != it; ++it) {
            pending.emplace_back(*std::static_pointer_cast<Expression>(*it));
        }
    }
    return num_filters;
}
}  // namespace clp_s::search
