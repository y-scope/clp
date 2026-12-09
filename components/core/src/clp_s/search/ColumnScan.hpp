#ifndef CLP_S_SEARCH_COLUMNSCAN_HPP
#define CLP_S_SEARCH_COLUMNSCAN_HPP

#include <cstdint>
#include <memory>
#include <optional>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include <ystdlib/containers/Array.hpp>

#include <clp/Query.hpp>
#include <clp_s/ColumnReader.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/filter/BitmapView.hpp>
#include <clp_s/SchemaReader.hpp>
#include <clp_s/search/ast/Expression.hpp>
#include <clp_s/search/ast/FilterExpr.hpp>
#include <clp_s/TraceableException.hpp>

namespace clp_s::search {
class ColumnScan : public FilterClass {
public:
    // Types
    class OperationFailed : public TraceableException {
    public:
        // Constructors
        OperationFailed(ErrorCode error_code, char const* const filename, int line_number)
                : TraceableException(error_code, filename, line_number) {}
    };

    using BasicReaderMap = std::unordered_map<int32_t, std::vector<BaseColumnReader*>>;
    using ClpStringReaderMap = std::unordered_map<int32_t, std::vector<ClpStringColumnReader*>>;
    using VarStringReaderMap
            = std::unordered_map<int32_t, std::vector<VariableStringColumnReader*>>;
    using TimestampReaderMap = std::unordered_map<int32_t, TimestampColumnReader*>;
    using ClpQueryMap = std::unordered_map<ast::Expression*, clp::Query*>;
    using VarMatchMap = std::
            unordered_map<ast::Expression*, std::unordered_set<variable_dictionary_id_t> const*>;

    /**
     * Column readers pinned to a leaf placeholder position, keyed by the filter expression. A
     * decomposable node can only contain integer, float, and variable string leaves. A vector is
     * used to match the filter evaluation API, but can only have one reader.
     */
    struct PositionalReaderMaps {
        std::unordered_map<ast::FilterExpr*, std::vector<BaseColumnReader*>> basic;
        std::unordered_map<ast::FilterExpr*, std::vector<VariableStringColumnReader*>> var_string;
    };

    // Factory methods
    /**
     * Attempts to build a column scan for the given expression over the given ERT.
     *
     * @param expression
     * @param basic_readers A map of relevant primitive type readers for the given ERT.
     * @param clp_string_readers A map of relevant clp string readers for the given ERT.
     * @param var_string_readers A map of relevant variable string readers for the given ERT.
     * @param timestamp_readers A map of relevant timestamp readers for the given ERT.
     * @param positional_readers Readers pinned to a leaf rule placeholder position.
     * @param deprecated_datestring_reader The deprecated date-string reader for the given ERT, or
     * nullptr if the ERT has none.
     * @param clp_queries A map of precomputed clp string searches.
     * @param var_matches A map of precomputed variable string searches.
     * @param num_messages The number of messages in the given ERT.
     * @return A ColumnScan with a precomputed bitmap recording every matching result on success.
     * @return std::nullopt when ColumnScan does not support the query given by `expression`, or
     * when `num_messages` is zero.
     * @throws OperationFailed if an internal bitmap operation fails, or if a reader required by a
     * filter in `expression` is missing from its map.
     * @throws Forwards `ast::ColumnDescriptor::get_bound_node_id`'s exceptions.
     */
    [[nodiscard]] static auto try_create(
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
    ) -> std::optional<ColumnScan>;

    // Constructors
    // Default move constructor. Moving the storage transfers its heap buffer without relocating
    // it, so the `BitmapView` moved alongside it keeps pointing at the same buffer.
    ColumnScan(ColumnScan&&) = default;

    // Delete copy constructor
    ColumnScan(ColumnScan const&) = delete;

    // Delete move and copy assignment operators
    auto operator=(ColumnScan&&) -> ColumnScan& = delete;
    auto operator=(ColumnScan const&) -> ColumnScan& = delete;

    // Destructor
    virtual ~ColumnScan() = default;

    // Methods
    auto init(SchemaReader*, std::vector<BaseColumnReader*> const&) -> void override {}

    /**
     * @param cur_message
     * @return Whether `cur_message` matches the query.
     * @throws OperationFailed if `cur_message` is out of range.
     */
    [[nodiscard]] auto filter(uint64_t cur_message) -> bool override;

private:
    // Methods
    /**
     * Checks whether an expression can be evaluated by ColumnScan.
     * @param expr
     * @param clp_queries
     * @param var_matches
     * @return Whether every node including `expr` is a supported logical expression or a supported
     * filter expression.
     */
    [[nodiscard]] static auto can_build_node(
            ast::Expression* expr,
            ClpQueryMap const& clp_queries,
            VarMatchMap const& var_matches
    ) -> bool;

    /**
     * Checks whether a single filter can be evaluated by ColumnScan.
     *
     * Supported filters have:
     * - A fully resolved column
     * - A supported operation and literal-type combination
     * - For string predicates, a non-null corresponding entry in one of the precomputed string
     *   search maps.
     * - For numeric predicates, a non-wildcard operand.
     *
     * @param filter
     * @param clp_queries A map of precomputed clp string searches.
     * @param var_matches A map of precomputed variable string searches.
     * @return Whether `filter` is a supported filter expression.
     */
    [[nodiscard]] static auto can_build_filter(
            ast::FilterExpr* filter,
            ClpQueryMap const& clp_queries,
            VarMatchMap const& var_matches
    ) -> bool;

    // Constructor
    ColumnScan(ystdlib::containers::Array<uint64_t> storage, filter::BitmapView<uint64_t> matches)
            : m_storage{std::move(storage)},
              m_matches{matches} {}

    // Variables
    // The storage is kept alive alongside a `BitmapView` over it, and must be declared first so
    // that it outlives the view.
    ystdlib::containers::Array<uint64_t> m_storage;
    filter::BitmapView<uint64_t> m_matches;
};
}  // namespace clp_s::search

#endif  // CLP_S_SEARCH_COLUMNSCAN_HPP
