#ifndef CLP_S_SEARCH_SCHEMAMATCH_HPP
#define CLP_S_SEARCH_SCHEMAMATCH_HPP

#include <cstddef>
#include <cstdint>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <tuple>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include <clp_s/ArchiveReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/ReaderUtils.hpp>
#include <clp_s/Schema.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/search/ast/ColumnDescriptor.hpp>
#include <clp_s/search/ast/Expression.hpp>
#include <clp_s/search/ast/FilterExpr.hpp>
#include <clp_s/search/ast/FilterOperation.hpp>
#include <clp_s/search/ast/Literal.hpp>
#include <clp_s/search/ast/Transformation.hpp>
#include <clp_s/search/ClppMatcher.hpp>
#include <clp_s/search/ColumnResolver.hpp>
#include <clp_s/TimestampDictionaryReader.hpp>
#include <clpp/Interpretation.hpp>
#include <clpp/ParsingSpecCache.hpp>

namespace clp_s::search {
/**
 * Specializes a query for every schema of an archive.
 *
 * The query is never expanded archive-wide. Each of its filters is first resolved to the MPT nodes
 * it can apply to (a `FilterPlan`, built once), and the query is then lowered once per schema:
 * every filter becomes an expression over the occurrences of its column that exist in that schema,
 * and whatever the schema decides becomes a constant.
 *
 * A filter is Undefined on a record without a compatible occurrence of its column, and an inverted
 * filter holds only where the filter is defined and holds for no compatible occurrence. Lowering
 * builds the filter over a schema's occurrences in its positive form only, and applies inversion to
 * that form as a whole:
 * - No occurrence: the constant false, inverted or not.
 * - Occurrences that every record of the schema has (columns and structurized texts): an Or, which
 *   is inverted with De Morgan's laws.
 * - Some occurrence whose presence varies between records (an unstructured array): a single
 *   filter, or an `AnyOccurrenceExpr` when there are other occurrences.
 */
class SchemaMatch : public ast::Transformation {
public:
    // Constructors
    /**
     * @param archive_reader
     * @param case_sensitive Whether string matching is case sensitive.
     * @param parsing_spec_cache The cache to take the archive's clp+ parsing spec from, or null to
     * build the spec for this archive alone.
     */
    SchemaMatch(
            std::shared_ptr<ArchiveReader> archive_reader,
            bool case_sensitive,
            std::shared_ptr<clpp::ParsingSpecCache> parsing_spec_cache = nullptr
    );

    // Methods implementing Transformation
    /**
     * Builds the expression to evaluate against each schema that may contain matching records.
     * @param expr The query; normalized in place, and otherwise left as is.
     * @return `expr`, or an `EmptyExpr` if no schema can contain a matching record.
     * @throws std::runtime_error if a `shape()` column matches no StructurizedText or ParentRule
     * node, if a `!=` filter matches such a node, or if a query can't be decomposed.
     */
    auto run(std::shared_ptr<ast::Expression>& expr) -> std::shared_ptr<ast::Expression> override;

    // Methods
    /**
     * Hands the per-schema expressions built by `run` over to the caller, leaving none behind.
     * @return The expression to evaluate against each matched schema, keyed by schema ID.
     */
    [[nodiscard]] auto release_schema_expressions()
            -> std::map<int32_t, std::shared_ptr<ast::Expression>>;

    /**
     * @param schema_id
     * @return Whether the schema may contain matching records.
     */
    [[nodiscard]] auto schema_matched(int32_t schema_id) const -> bool {
        return m_matched_schema_ids.contains(schema_id);
    }

    /**
     * @return The number of interpretations produced by query decomposition.
     */
    [[nodiscard]] auto get_num_clpp_interpretations() const -> uint64_t {
        return m_num_clpp_interpretations;
    }

    /**
     * @return The number of queries decomposed against a StructurizedText or ParentRule node.
     */
    [[nodiscard]] auto get_num_clpp_decompositions() const -> uint64_t {
        return m_num_clpp_decompositions;
    }

    /**
     * @return The number of filters in the expressions of all matched schemas.
     */
    [[nodiscard]] auto get_num_schema_filters() const -> uint64_t { return m_num_schema_filters; }

private:
    // Types
    /**
     * One leaf of a decomposed query: a value that the leaf placeholder at `leaf_position` of a
     * StructurizedText occurrence must equal.
     */
    struct LeafConstraint {
        // The MPT nodes the leaf's rule name resolves to, one per type the leaf is stored as, in
        // ascending order.
        std::vector<mpt_node_id_t> node_ids;
        size_t leaf_position;
        std::shared_ptr<ast::Literal> operand;
    };

    /**
     * A value or `shape()` filter on one decomposable node (StructurizedText or ParentRule),
     * resolved against every schema.
     */
    struct TextFilterPlan {
        // The StructurizedText node that is, or contains, the node.
        mpt_node_id_t structurized_text_id{};
        // The schemas with an occurrence of the node, on which the filter is defined.
        std::unordered_set<int32_t> const* defined_schema_ids{nullptr};
        // The schemas on which the filter holds for every record.
        std::unordered_set<int32_t> matched_schema_ids;
        // The leaf constraints of each interpretation that constrains leaf values.
        std::vector<std::vector<LeafConstraint>> interpretations;
        // For the other schemas with an applicable interpretation: each pair of an index into
        // `interpretations` and the same-node StructurizedText occurrence it applies to.
        std::unordered_map<int32_t, std::vector<std::pair<size_t, size_t>>>
                schema_to_interpretation_occurrences;
    };

    /**
     * The occurrences one filter of the query can have, resolved against the archive's MPT.
     */
    struct FilterPlan {
        // Whether the filter is an EXISTS or NEXISTS filter.
        bool is_existence{false};
        // Whether the column exists in every record (an existence filter on an unrestricted `*`).
        bool always_present{false};
        // The columns the filter applies to, in ascending order.
        std::vector<mpt_node_id_t> scalar_node_ids;
        // The key paths to search inside unstructured arrays, by array node.
        std::map<mpt_node_id_t, std::vector<ast::DescriptorList>> array_paths;
        // Value filters: the filter on each decomposable node it applies to.
        std::vector<std::shared_ptr<TextFilterPlan const>> text_filters;
        // Existence filters: the nodes whose presence in a schema makes the column present, in
        // ascending order.
        std::vector<mpt_node_id_t> present_node_ids;
        // Existence filters: the schemas with an occurrence of a decomposable node of the column.
        std::vector<std::unordered_set<int32_t> const*> present_schema_ids;
        // Whether the timestamp index proves that the filter, with its inversion applied, holds for
        // no value of the authoritative timestamp column.
        bool excluded_by_timestamp_index{false};
    };

    /**
     * The distinct MPT nodes with a column in a schema.
     */
    struct SchemaNodes {
        int32_t schema_id;
        // In ascending order.
        std::vector<mpt_node_id_t> node_ids;
    };

    /**
     * An And or Or of the query while it is lowered for one schema.
     */
    struct ConnectiveFrame {
        /**
         * Adds a lowered operand, folding it if it is a constant.
         * @param operand
         */
        auto add_lowered_operand(std::shared_ptr<ast::Expression> operand) -> void;

        ast::Expression* connective;
        ast::OpList::iterator next_operand;
        bool is_and;
        // The lowered operands that are not constants.
        std::vector<std::shared_ptr<ast::Expression>> operands;
        // Whether a constant operand decides the connective: false for an And, true for an Or.
        bool decided{false};
    };

    // Methods
    /**
     * Builds the plan of every filter in `expr`.
     * @param expr
     * @throws Forwards `build_filter_plan`'s exceptions.
     */
    auto build_filter_plans(std::shared_ptr<ast::Expression> const& expr) -> void;

    /**
     * Resolves a filter's column and, for the decomposable nodes it matches, decomposes its
     * operand.
     * @param filter
     * @return The filter's plan.
     * @throws std::runtime_error if a `shape()` column matches no decomposable node, or `filter`
     * is a `!=` filter matching a decomposable node.
     * @throws Forwards `get_text_filter_plan`'s exceptions.
     */
    [[nodiscard]] auto build_filter_plan(ast::FilterExpr const& filter) -> FilterPlan;

    /**
     * Records, in an existence filter's plan, that a record with any of the given objects or
     * structurized arrays has the filter's column. A container that isn't empty has no column of
     * its own in a schema, so it is present wherever a value nested in it is.
     * @param container_node_ids
     * @param plan Receives the nodes and schemas whose presence makes the column present.
     */
    auto add_container_occurrences(
            std::vector<mpt_node_id_t> const& container_node_ids,
            FilterPlan& plan
    ) -> void;

    /**
     * @param node_id A decomposable node.
     * @param query The filter's operand as a string.
     * @param is_shape_query Whether `query` is matched against shapes instead of values.
     * @param has_wildcard Whether `query` has wildcards.
     * @return The plan of the filter on `node_id`, built on first use.
     * @throws std::runtime_error if the query can't be decomposed or the archive's parsing spec
     * can't be read.
     */
    [[nodiscard]] auto get_text_filter_plan(
            mpt_node_id_t node_id,
            std::string const& query,
            bool is_shape_query,
            bool has_wildcard
    ) -> std::shared_ptr<TextFilterPlan const>;

    /**
     * Decomposes `query` against a decomposable node and records the interpretations applicable to
     * each schema in `plan`.
     * @param node_id A decomposable node.
     * @param query
     * @param has_wildcard Whether `query` has wildcards.
     * @param plan
     * @throws std::runtime_error if the query can't be decomposed or the archive's parsing spec
     * can't be read.
     */
    auto add_interpretations(
            mpt_node_id_t node_id,
            std::string_view query,
            bool has_wildcard,
            TextFilterPlan& plan
    ) -> void;

    /**
     * @param node_id A decomposable node.
     * @return The schemas with an occurrence of `node_id`; valid for this object's lifetime.
     */
    [[nodiscard]] auto get_schemas_with_decomposable_node(mpt_node_id_t node_id)
            -> std::unordered_set<int32_t> const&;

    /**
     * Resolves the leaf queries of one interpretation to the MPT nodes holding the leaves.
     * @param decomposition_root The decomposable node the query was decomposed against.
     * @param leaf_queries
     * @return The leaf constraints.
     * @return std::nullopt if some leaf has no MPT node, so the interpretation can never hold.
     */
    [[nodiscard]] auto resolve_leaf_constraints(
            mpt_node_id_t decomposition_root,
            std::vector<clpp::LeafQuery> const& leaf_queries
    ) const -> std::optional<std::vector<LeafConstraint>>;

    /**
     * @param schema_id
     * @param schema
     * @return The distinct MPT nodes with a column in `schema`, in ascending order.
     */
    [[nodiscard]] static auto collect_schema_nodes(int32_t schema_id, Schema const& schema)
            -> SchemaNodes;

    /**
     * Lowers the query for one schema: every filter is replaced by its lowered form, constants are
     * propagated and the result is normalized.
     * @param expr The normalized query.
     * @param schema
     * @return The expression to evaluate against the schema's records, or a constant.
     */
    [[nodiscard]] auto lower_expression(ast::Expression& expr, SchemaNodes const& schema)
            -> std::shared_ptr<ast::Expression>;

    /**
     * Lowers the operands of `frame`'s connective, from `frame.next_operand` on, until one of them
     * is itself a connective or a constant operand decides the result.
     * @param frame
     * @param lowered_operand The lowered form of the connective operand this method returned last
     * for `frame`, or nullptr if there is none.
     * @param schema
     * @return The next operand that is a connective, for the caller to lower.
     * @return nullptr if `frame`'s connective is fully lowered.
     */
    [[nodiscard]] auto lower_leaf_operands(
            ConnectiveFrame& frame,
            std::shared_ptr<ast::Expression> lowered_operand,
            SchemaNodes const& schema
    ) -> ast::Expression*;

    /**
     * @param leaf A filter or a constant of the query.
     * @param schema
     * @return `leaf` for `schema`'s records.
     * @throws std::runtime_error if `leaf` is neither a filter nor a constant.
     */
    [[nodiscard]] auto lower_leaf(ast::Expression const& leaf, SchemaNodes const& schema)
            -> std::shared_ptr<ast::Expression>;

    /**
     * @param filter A value filter.
     * @param plan `filter`'s plan.
     * @param schema
     * @return `filter` over its column's occurrences in `schema`, with its inversion applied.
     */
    [[nodiscard]] auto lower_value_filter(
            ast::FilterExpr const& filter,
            FilterPlan const& plan,
            SchemaNodes const& schema
    ) -> std::shared_ptr<ast::Expression>;

    /**
     * @param filter An EXISTS or NEXISTS filter.
     * @param plan `filter`'s plan.
     * @param schema
     * @return `filter` for `schema`: a constant, unless the column's path continues into an
     * unstructured array that must be searched per record. The shape of a column is only defined
     * where the column is structurized, so a filter on a `shape()` column is false for any other
     * schema whether or not it is inverted.
     */
    [[nodiscard]] auto lower_existence_filter(
            ast::FilterExpr const& filter,
            FilterPlan const& plan,
            SchemaNodes const& schema
    ) -> std::shared_ptr<ast::Expression>;

    /**
     * @param filter A value filter.
     * @param plan `filter`'s plan.
     * @param node_id A column `filter` applies to.
     * @return `filter`, not inverted, on the column `node_id`; a constant if the timestamp index or
     * the node's string storage class decides it for every record.
     */
    [[nodiscard]] auto build_column_filter(
            ast::FilterExpr const& filter,
            FilterPlan const& plan,
            mpt_node_id_t node_id
    ) -> std::shared_ptr<ast::Expression>;

    /**
     * @param filter
     * @param operation The operation of the built filter.
     * @param node_id An unstructured array.
     * @param remaining_tokens The key path to search inside the array.
     * @return A filter, not inverted, on the values at `remaining_tokens` inside `node_id`.
     */
    [[nodiscard]] auto build_array_filter(
            ast::FilterExpr const& filter,
            ast::FilterOperation operation,
            mpt_node_id_t node_id,
            ast::DescriptorList const& remaining_tokens
    ) -> std::shared_ptr<ast::Expression>;

    /**
     * @param plan The plan of a filter on a decomposable node.
     * @param schema
     * @return The filter, not inverted, for `schema`: an Or over the applicable interpretations of
     * an And of leaf filters pinned to their placeholders, or a constant.
     * @return std::nullopt if the schema has no occurrence of the node.
     * @throws Forwards `build_leaf_filter`'s exceptions.
     */
    [[nodiscard]] auto build_text_filter(TextFilterPlan const& plan, SchemaNodes const& schema)
            -> std::optional<std::shared_ptr<ast::Expression>>;

    /**
     * A leaf's value is stored as a different node depending on its type, so the schemas sharing a
     * leaf can store it as different nodes; each stores exactly one at the leaf's position.
     * @param constraint
     * @param structurized_text_id The StructurizedText node containing the leaf.
     * @param occurrence_idx The same-node StructurizedText occurrence to pin the leaf to.
     * @param schema_id
     * @return An equality filter on the node the schema stores at the leaf's position, pinned to
     * that position.
     * @throws std::runtime_error if the schema has no leaf at that position or stores it as a node
     * the leaf's rule doesn't resolve to.
     */
    [[nodiscard]] auto build_leaf_filter(
            LeafConstraint const& constraint,
            mpt_node_id_t structurized_text_id,
            size_t occurrence_idx,
            int32_t schema_id
    ) -> std::shared_ptr<ast::Expression>;

    /**
     * @param node_id
     * @return A column named by the path to `node_id`, bound to it and matching only its type.
     */
    [[nodiscard]] auto get_node_column(mpt_node_id_t node_id)
            -> std::shared_ptr<ast::ColumnDescriptor>;

    /**
     * @param expr
     * @return The number of filters in `expr`.
     */
    [[nodiscard]] static auto count_filters(ast::Expression const& expr) -> uint64_t;

    // Data members
    std::shared_ptr<ArchiveReader> m_archive_reader;
    std::shared_ptr<SchemaTree> m_tree;
    std::shared_ptr<ReaderUtils::SchemaMap> m_schemas;
    std::shared_ptr<TimestampDictionaryReader> m_timestamp_dict;
    ColumnResolver m_column_resolver;
    ClppMatcher m_clpp_matcher;

    std::unordered_map<ast::Expression const*, FilterPlan> m_filter_plans;
    // Keyed by decomposable node, whether the query is a shape query, and the query.
    std::map<std::tuple<mpt_node_id_t, bool, std::string>, std::shared_ptr<TextFilterPlan const>>
            m_text_filter_plans;
    std::unordered_map<mpt_node_id_t, std::unordered_set<int32_t>> m_decomposable_node_to_schemas;
    std::unordered_map<mpt_node_id_t, std::shared_ptr<ast::ColumnDescriptor>> m_node_columns;

    std::map<int32_t, std::shared_ptr<ast::Expression>> m_schema_to_expression;
    std::unordered_set<int32_t> m_matched_schema_ids;
    uint64_t m_num_clpp_interpretations{0};
    uint64_t m_num_clpp_decompositions{0};
    uint64_t m_num_schema_filters{0};
};
}  // namespace clp_s::search

#endif  // CLP_S_SEARCH_SCHEMAMATCH_HPP
