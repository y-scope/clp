#ifndef CLP_S_SEARCH_QUERYRUNNER_HPP
#define CLP_S_SEARCH_QUERYRUNNER_HPP

#include <cstddef>
#include <cstdint>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include <absl/container/flat_hash_set.h>
#include <simdjson.h>

#include <clp/ReaderInterface.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/search/ColumnScan.hpp>

#include "../../clp/Query.hpp"
#include "../ArchiveReader.hpp"
#include "../ColumnReader.hpp"
#include "../ReaderUtils.hpp"
#include "../SchemaReader.hpp"
#include "../SchemaTree.hpp"
#include "../Utils.hpp"
#include "ast/ColumnDescriptor.hpp"
#include "ast/Expression.hpp"
#include "ast/FilterExpr.hpp"
#include "ast/FilterOperation.hpp"
#include "ast/Literal.hpp"
#include "SchemaMatch.hpp"

namespace clp_s::search {
/**
 * This class is a core component of the log search system responsible for executing parsed queries
 * represented as abstract syntax trees (ASTs). It sets up the necessary context for each schema and
 * evaluates filter expressions against log messages from various schemas. It optimizes query
 * execution through techniques like constant propagation and pre-processing. It also leverages
 * dictionary lookups for efficient handling of string-based queries and supports wildcard and
 * array-based filtering.
 */
class QueryRunner : public FilterClass {
public:
    // Constructors
    QueryRunner(
            std::shared_ptr<SchemaMatch> const& match,
            std::shared_ptr<ast::Expression> const& expr,
            std::shared_ptr<ArchiveReader> const& archive_reader,
            bool ignore_case
    )
            : m_archive_reader(archive_reader),
              m_expr(expr),
              m_schema_expressions(match->release_schema_expressions()),
              m_ignore_case(ignore_case),
              m_schema_tree(m_archive_reader->get_schema_tree()) {}

    // Destructor
    virtual ~QueryRunner() = default;

    QueryRunner(QueryRunner const&) = delete;
    auto operator=(QueryRunner const&) -> QueryRunner& = delete;

    QueryRunner(QueryRunner&&) = delete;
    auto operator=(QueryRunner&&) -> QueryRunner& = delete;

    // Methods
    /**
     * Prepares the expression `SchemaMatch` built for a schema for evaluation: searches the
     * dictionaries for its string filters and removes what they decide for every record.
     * @param schema_id A schema matched by `SchemaMatch`.
     * @return Whether the expression holds for every record of the schema, or
     * `EvaluatedValue::Unknown` if it must be evaluated per record.
     * @throws ReaderUtils::OperationFailed if the expression has a string filter that is not an
     * equality filter on a string operand, or an expression of an unsupported kind.
     */
    auto schema_init(int32_t schema_id) -> EvaluatedValue;

    /**
     * Selects a filtering implementation, and prepares a filter on a given ERT.
     *
     * Note: This method must be called after schema_init.
     *
     * @param reader A reader for an ERT.
     * @return The filtering implementation selected by QueryRunner.
     */
    [[nodiscard]] auto prepare_filter(SchemaReader& reader) -> FilterClass&;

protected:
    // Methods inherited from FilterClass
    auto filter(uint64_t cur_message) -> bool override;

    /**
     * Clears all column readers.
     */
    void clear_readers();

    /**
     * Initializes and registers a column reader for a given column ID.
     *
     * @param column_id
     * @param column_reader
     */
    void initialize_reader(int32_t column_id, BaseColumnReader* column_reader);

private:
    /**
     * The outcome of scanning the elements of an unstructured array for a filter. A filter is only
     * defined on an array containing an element it can be evaluated against (one of a type
     * compatible with the operation and operand, at the filter's path); it holds if some such
     * element satisfies it.
     */
    struct ArrayScanResult {
        // Whether some element is compatible with the filter.
        bool compatible{false};
        // Whether some compatible element satisfies the filter. Implies `compatible`.
        bool matched{false};

        /**
         * Merges the result of scanning another element into this one.
         * @param other The result of scanning another element.
         * @return Whether the merged result is already a match, so the scan can stop.
         */
        auto merge(ArrayScanResult other) -> bool {
            compatible |= other.compatible;
            matched |= other.matched;
            return matched;
        }

        /**
         * Converts the merged result into the value of the filter on the array.
         * @param negate Whether the filter's operation was rewritten to its negation (see
         * `rewrite_nexists_array_op` in QueryRunner.cpp); such a filter is defined on every array.
         * @return `EvaluatedValue::Unknown` if no element was compatible with the filter and
         * `negate` is false; otherwise whether the filter holds.
         */
        auto to_value(bool negate) const -> EvaluatedValue {
            if (false == negate && false == compatible) {
                return EvaluatedValue::Unknown;
            }
            return (matched != negate) ? EvaluatedValue::True : EvaluatedValue::False;
        }
    };

    /**
     * One expression of the current schema's expression, which is stored in pre-order so that
     * evaluating it per record needs no type dispatch on the AST.
     */
    struct EvaluationNode {
        enum class Kind : uint8_t {
            And,
            Or,
            AnyOccurrence,
            Filter,
            Constant
        };

        /**
         * @return Whether the expression has no operands to evaluate.
         */
        [[nodiscard]] auto is_leaf() const -> bool {
            return Kind::Filter == kind || Kind::Constant == kind;
        }

        Kind kind{Kind::Constant};
        bool inverted{false};
        // The value of a `Constant`, or whether an `AnyOccurrence` has a defined occurrence that
        // isn't among its operands.
        bool flag{false};
        ast::FilterExpr* filter{nullptr};
        // The index following the last expression nested in this one.
        size_t end{0};
    };

    /**
     * An And, Or or `AnyOccurrenceExpr` whose operands are being evaluated against a record.
     */
    struct EvaluationFrame {
        /**
         * Accounts for the value of one operand.
         * @param kind The kind of the expression.
         * @param value
         * @return Whether `value` decides the expression, so the other operands can be skipped.
         */
        auto add_operand_value(EvaluationNode::Kind kind, EvaluatedValue value) -> bool;

        /**
         * @param node The expression.
         * @return The expression's value given the operands accounted for, with its inversion
         * applied; `EvaluatedValue::Unknown` if it is undefined on the record.
         */
        [[nodiscard]] auto get_value(EvaluationNode const& node) const -> EvaluatedValue;

        size_t node_idx{0};
        bool is_decided{false};
        bool has_unknown_operand{false};
        bool has_false_operand{false};
    };

    /**
     * An And, Or or `AnyOccurrenceExpr` whose constant operands are being folded.
     */
    struct FoldingFrame {
        /**
         * Accounts for the operand at `next_operand`: an operand that decides the connective is
         * recorded, one that can't affect it is erased, and any other is kept.
         * @param value The operand's value if it is the same for every record, with its inversion
         * applied.
         */
        auto add_operand_value(std::optional<bool> value) -> void;

        /**
         * @return The connective's value, with its inversion applied, if its operands decide it for
         * every record.
         * @return std::nullopt if the connective must be evaluated per record.
         */
        [[nodiscard]] auto get_value() const -> std::optional<bool>;

        ast::Expression* connective;
        ast::OpList::iterator next_operand;
        // The operand value that decides the connective: false for an And, true otherwise.
        bool deciding_value;
        bool is_decided{false};
    };

    std::shared_ptr<ArchiveReader> m_archive_reader;
    std::shared_ptr<ast::Expression> m_expr;
    // The expression to evaluate against each matched schema, keyed by schema ID.
    std::map<int32_t, std::shared_ptr<ast::Expression>> m_schema_expressions;
    bool m_ignore_case;

    // variables for the current schema being filtered
    SchemaReader* m_reader{nullptr};

    std::shared_ptr<SchemaTree> m_schema_tree;

    std::map<std::string, std::optional<clp::Query>> m_string_query_map;
    std::map<std::string, absl::flat_hash_set<variable_dictionary_id_t>> m_string_var_match_map;
    std::unordered_map<ast::Expression*, clp::Query*> m_expr_clp_query;
    std::unordered_map<ast::Expression*, absl::flat_hash_set<variable_dictionary_id_t> const*>
            m_expr_var_match_map;
    std::unordered_map<int32_t, std::vector<ClpStringColumnReader*>> m_clp_string_readers;
    std::unordered_map<int32_t, std::vector<VariableStringColumnReader*>> m_var_string_readers;
    std::unordered_map<int32_t, TimestampColumnReader*> m_timestamp_readers;
    DeprecatedDateStringColumnReader* m_deprecated_datestring_reader{nullptr};
    std::unordered_map<int32_t, std::vector<BaseColumnReader*>> m_basic_readers;
    ColumnScan::PositionalReaderMaps m_positional_readers;
    std::unordered_map<int32_t, std::string> m_extracted_unstructured_arrays;
    uint64_t m_cur_message{0};
    EvaluatedValue m_expression_value{EvaluatedValue::Unknown};

    // The current schema's expression in pre-order, and the connectives being evaluated.
    std::vector<EvaluationNode> m_evaluation_nodes;
    std::vector<EvaluationFrame> m_evaluation_frames;
    // The MPT nodes that the filters of the current schema's expression are bound to.
    std::unordered_set<int32_t> m_searched_columns;

    simdjson::ondemand::parser m_array_parser;
    std::string m_array_search_string;
    bool m_maybe_string{false};
    bool m_maybe_number{false};
    std::unique_ptr<ColumnScan> m_column_scan;

    /**
     * Initializes the variables. Init is called once for each schema after which filter is called
     * once for every message in the schema
     * @param reader
     * @param column_readers
     */
    void init(SchemaReader* reader, std::vector<BaseColumnReader*> const& column_readers) override;

    /**
     * Folds what the dictionaries decide about the string filters of the current schema's
     * expression, and sets up the string matching state (`m_expr_clp_query` and
     * `m_expr_var_match_map`) of the string filters that are left.
     * @param root The current schema's expression; operands that can't affect the result are erased.
     * @return The expression's value if it is the same for every record.
     * @return std::nullopt if the expression must be evaluated per record.
     * @throws Forwards `fold_filter`'s exceptions.
     */
    [[nodiscard]] auto fold_dictionary_constants(ast::Expression& root) -> std::optional<bool>;

    /**
     * Searches the dictionaries for a string filter's operand and sets up the filter's string
     * matching state.
     * @param leaf A filter or a constant.
     * @return The value of `leaf`, with its inversion applied, if it is the same for every record.
     * @return std::nullopt if `leaf` must be evaluated per record.
     * @throws ReaderUtils::OperationFailed if `leaf` is a string filter that is not an equality
     * filter on a string operand.
     */
    [[nodiscard]] auto fold_filter(ast::Expression& leaf) -> std::optional<bool>;

    /**
     * Stores the current schema's expression in `m_evaluation_nodes`.
     * @param expr
     * @throws ReaderUtils::OperationFailed if an expression is of an unsupported kind.
     */
    auto compile_expression(ast::Expression& expr) -> void;

    /**
     * Evaluates the current schema's expression against the current message with Kleene's strong
     * three-valued logic.
     * @return `EvaluatedValue::Unknown` if the expression is undefined on the message; otherwise
     * whether it holds.
     */
    [[nodiscard]] auto evaluate() -> EvaluatedValue;

    /**
     * @param node A filter or a constant.
     * @return The value of `node` on the current message, with its inversion applied;
     * `EvaluatedValue::Unknown` if it is undefined on the message.
     */
    [[nodiscard]] auto evaluate_leaf(EvaluationNode const& node) -> EvaluatedValue;

    /**
     * Evaluates a filter expression against the current message, before the filter's inversion is
     * applied.
     * @param expr A filter whose column is bound to a node of the current schema.
     * @return `EvaluatedValue::Unknown` if the filter is undefined on the message, i.e. its column
     * is an unstructured array on which the filter is undefined (see `evaluate_array_filter`);
     * otherwise whether the filter holds.
     * @throws Forwards `ast::ColumnDescriptor::get_bound_node_id`'s exceptions.
     */
    auto evaluate_filter(ast::FilterExpr* expr) -> EvaluatedValue;

    /**
     * Evaluates a filter expression whose column is bound to a node that isn't an unstructured
     * array, before the filter's inversion is applied.
     * @param expr
     * @return Whether the filter holds.
     * @throws Forwards `ast::ColumnDescriptor::get_bound_node_id`'s exceptions.
     */
    auto evaluate_scalar_filter(ast::FilterExpr* expr) -> bool;

    /**
     * Evaluates a int filter expression
     * @param op
     * @param readers
     * @param operand
     * @return true if the expression evaluates to true, false otherwise
     */
    auto evaluate_int_filter(
            ast::FilterOperation op,
            std::vector<BaseColumnReader*> const& readers,
            std::shared_ptr<ast::Literal> const& operand
    ) -> bool;

    /**
     * Evaluates a int filter expression
     * @param op
     * @param value
     * @param operand
     * @return true if the expression evaluates to true, false otherwise
     */
    static auto evaluate_int_filter_core(ast::FilterOperation op, int64_t value, int64_t operand)
            -> bool;

    /**
     * Evaluates a float filter expression
     * @param op
     * @param readers
     * @param operand
     * @return true if the expression evaluates to true, false otherwise
     */
    auto evaluate_float_filter(
            ast::FilterOperation op,
            std::vector<BaseColumnReader*> const& readers,
            std::shared_ptr<ast::Literal> const& operand
    ) -> bool;

    /**
     * Evaluates the core of a float filter expression
     * @param op
     * @param value
     * @param operand
     * @return true if the expression evaluates to true, false otherwise
     */
    static auto evaluate_float_filter_core(ast::FilterOperation op, double value, double operand)
            -> bool;

    /**
     * Evaluates a clp string filter expression
     * @param op
     * @param q
     * @param readers
     * @return true if the expression evaluates to true, false otherwise
     */
    auto evaluate_clp_string_filter(
            ast::FilterOperation op,
            clp::Query* q,
            std::vector<ClpStringColumnReader*> const& readers
    ) const -> bool;

    /**
     * Evaluates a var string filter expression
     * @param op
     * @param readers
     * @param matching_vars
     * @return true if the expression evaluates to true, false otherwise
     */
    auto evaluate_var_string_filter(
            ast::FilterOperation op,
            std::vector<VariableStringColumnReader*> const& readers,
            absl::flat_hash_set<variable_dictionary_id_t> const* matching_vars
    ) const -> bool;

    /**
     * Evaluates a epoch date string filter expression
     * @param op
     * @param reader
     * @param operand
     * @return true if the expression evaluates to true, false otherwise
     */
    auto evaluate_epoch_date_filter(
            ast::FilterOperation op,
            DeprecatedDateStringColumnReader* reader,
            std::shared_ptr<ast::Literal>& operand
    ) -> bool;

    /**
     * Evaluates a timestamp filter.
     * @param op
     * @param reader
     * @param operand
     * @return Whether the filter evaluates to true.
     */
    auto evaluate_timestamp_filter(
            ast::FilterOperation op,
            TimestampColumnReader* reader,
            std::shared_ptr<ast::Literal>& operand
    ) -> bool;

    /**
     * Prepares string and numeric matching state for an array search; the state is read by the
     * array-evaluation helpers until the next call.
     * @param op The filter operation.
     * @param operand The filter operand; may be null for EXISTS or NEXISTS.
     */
    auto prepare_array_search(ast::FilterOperation op, std::shared_ptr<ast::Literal> const& operand)
            -> void;

    /**
     * Evaluates a filter against a numeric element of an unstructured array. Wildcard operands
     * (supported only for EQ and NEQ) match the element's original text as it appears in the array
     * (excluding any whitespace following it), mirroring how numeric columns that retain their
     * original text are matched; other operands use numeric comparisons. Requires matching state
     * prepared by `prepare_array_search` for the same operand and operation.
     * @param value The array element to evaluate; must be a number.
     * @param op The filter operation.
     * @param operand The filter operand.
     * @return Whether the element satisfies `op` against `operand`.
     */
    [[nodiscard]] auto evaluate_array_number_filter(
            simdjson::ondemand::value& value,
            ast::FilterOperation op,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> bool;

    /**
     * Evaluates an array filter expression against an unstructured array. A value filter (including
     * NEQ) is defined if some element at the path given by `unresolved_tokens` is compatible with
     * it, and holds when some such element satisfies it; an EXISTS filter is defined if some
     * element contains the path, and holds accordingly; a NEXISTS filter is always defined and
     * holds when no element contains the path.
     * @param op The filter operation.
     * @param unresolved_tokens The column's unresolved key tokens to locate inside the array.
     * @param array_text The array's raw JSON text; padded in place if parsing requires it.
     * @param operand The filter operand; unused for EXISTS and NEXISTS.
     * @return `EvaluatedValue::Unknown` if the filter is undefined on the array; otherwise whether
     * it holds.
     */
    auto evaluate_array_filter(
            ast::FilterOperation op,
            ast::DescriptorList const& unresolved_tokens,
            std::string& array_text,
            std::shared_ptr<ast::Literal> const& operand
    ) -> EvaluatedValue;

    /**
     * Evaluates a filter expression on a single scalar value of an unstructured array. Requires
     * matching state prepared by `prepare_array_search` for the same operand and operation. The
     * `null` literal is compatible with every element type; it equals a null element and, as a
     * string, the element "null", and matches nothing else.
     * @param item The scalar value to evaluate.
     * @param op The filter operation.
     * @param operand The filter operand.
     * @return The scan result for `item`: compatible if `item`'s type is compatible with the
     * filter, and matched if `item` also satisfies the operation.
     */
    [[nodiscard]] auto evaluate_array_filter_scalar(
            simdjson::ondemand::value& item,
            ast::FilterOperation op,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * Evaluates a `null` operand against a non-string element of an unstructured array.
     * @param op The filter operation; EXISTS is never compatible here.
     * @param operand The filter operand.
     * @return An empty scan result if `operand` has no `null` interpretation; otherwise a
     * compatible result, matched only under NEQ.
     */
    [[nodiscard]] static auto
    null_operand_scan_result(ast::FilterOperation op, std::shared_ptr<ast::Literal> const& operand)
            -> ArrayScanResult;

    /**
     * Evaluates a filter expression on a single value for precise array search.
     * @param item
     * @param op
     * @param unresolved_tokens
     * @param cur_idx
     * @param operand
     * @return The scan result for `item` and any values nested inside it.
     */
    inline auto evaluate_array_filter_value(
            simdjson::ondemand::value& item,
            ast::FilterOperation op,
            ast::DescriptorList const& unresolved_tokens,
            size_t cur_idx,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * Evaluates a filter expression on an array (top level or nested) for precise array search.
     * @param array
     * @param op
     * @param unresolved_tokens
     * @param cur_idx
     * @param operand
     * @return The scan result merged over the array's elements.
     */
    auto evaluate_array_filter_array(
            simdjson::ondemand::array& array,
            ast::FilterOperation op,
            ast::DescriptorList const& unresolved_tokens,
            size_t cur_idx,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * Evaluates a filter expression on an object inside of an array for precise array search.
     * @param object
     * @param op
     * @param unresolved_tokens
     * @param cur_idx
     * @param operand
     * @return The scan result for the object's field(s) named by the next unresolved token, or an
     * empty result (neither compatible nor matched) if the object has no such field.
     */
    auto evaluate_array_filter_object(
            simdjson::ondemand::object& object,
            ast::FilterOperation op,
            ast::DescriptorList const& unresolved_tokens,
            size_t cur_idx,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * Evaluates a wildcard array filter expression. A value filter (including NEQ) is defined if
     * some element of the array is compatible with it, and holds when some such element satisfies
     * it.
     * @param op The filter operation.
     * @param value The array's raw JSON text; padded in place if parsing requires it.
     * @param operand The filter operand.
     * @return `EvaluatedValue::Unknown` if the filter is undefined on the array; otherwise whether
     * it holds.
     */
    auto evaluate_wildcard_array_filter(
            ast::FilterOperation op,
            std::string& value,
            std::shared_ptr<ast::Literal> const& operand
    ) -> EvaluatedValue;

    /**
     * The implementation of evaluate_wildcard_array_filter
     * @param array
     * @param op
     * @param operand
     * @return The scan result merged over the array's elements.
     */
    auto evaluate_wildcard_array_filter(
            simdjson::ondemand::array& array,
            ast::FilterOperation op,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * The implementation of evaluate_wildcard_array_filter
     * @param object
     * @param op
     * @param operand
     * @return The scan result merged over the object's values.
     */
    auto evaluate_wildcard_array_filter(
            simdjson::ondemand::object& object,
            ast::FilterOperation op,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * Evaluates a wildcard filter against a single element of an unstructured array, recursing
     * into nested arrays and objects. Requires matching state prepared by `prepare_array_search`
     * for the same operand and operation.
     * @param item The element to evaluate.
     * @param op The filter operation.
     * @param operand The filter operand.
     * @return The scan result for `item` and any values nested inside it.
     */
    [[nodiscard]] auto evaluate_wildcard_array_filter_value(
            simdjson::ondemand::value& item,
            ast::FilterOperation op,
            std::shared_ptr<ast::Literal> const& operand
    ) const -> ArrayScanResult;

    /**
     * Evaluates a bool filter expression
     * @param op
     * @param readers
     * @param operand
     * @return true if the expression evaluates to true, false otherwise
     */
    auto evaluate_bool_filter(
            ast::FilterOperation op,
            std::vector<BaseColumnReader*> const& readers,
            std::shared_ptr<ast::Literal> const& operand
    ) -> bool;

    /**
     * @param query_string
     * @return The logtype dictionary query for `query_string`, building it on first use.
     * @return nullptr if no logtype in the archive can match.
     */
    [[nodiscard]] auto get_or_build_clp_query(std::string const& query_string) -> clp::Query*;

    /**
     * @param query_string
     * @return The IDs of the variable dictionary entries matching `query_string`, building them on
     * first use.
     */
    [[nodiscard]] auto get_or_build_var_matches(std::string const& query_string)
            -> absl::flat_hash_set<variable_dictionary_id_t>*;

    /**
     * Resolves the reader for every leaf rule filter of the current schema's expression that is
     * pinned to a leaf placeholder position, using the current ERT's column readers. A filter whose
     * position doesn't resolve to a reader for its column gets no entry and evaluates to false.
     * @param column_readers The current ERT's column readers, in schema order.
     */
    auto populate_positional_readers(std::vector<BaseColumnReader*> const& column_readers) -> void;

    /**
     * Resolves the column reader for a leaf rule filter column pinned to a leaf placeholder
     * position within an exact same-node StructurizedText occurrence. Readers are appended in leaf
     * placeholder document order, so the reader index is the occurrence's range begin plus the
     * leaf position. The position must remain within that occurrence's column range.
     * @param column A column with a leaf position and StructurizedText occurrence index.
     * @param column_readers The current ERT's column readers, in schema order.
     * @return The reader, or nullptr if `column` is unbound or the position doesn't resolve to a
     * reader for `column`'s node in the current ERT.
     */
    [[nodiscard]] auto find_positional_reader(
            ast::ColumnDescriptor const& column,
            std::vector<BaseColumnReader*> const& column_readers
    ) const -> BaseColumnReader*;

    /**
     * Gets the cached decompressed unstructured array for the current message stored in the column
     * column_id. Decompressing array fields can be expensive, so this interface allows us to
     * decompress lazily, and decompress the field only once.
     *
     * Note: the string is returned by reference to allow our array search code to adjust the string
     * so that we have enough padding for simdjson.
     * @param column_id
     * @return the string representing the unstructured array stored in the column column_id
     */
    auto get_cached_decompressed_unstructured_array(int32_t column_id) -> std::string&;
};
}  // namespace clp_s::search
#endif
