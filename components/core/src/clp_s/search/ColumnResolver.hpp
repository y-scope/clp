#ifndef CLP_S_SEARCH_COLUMNRESOLVER_HPP
#define CLP_S_SEARCH_COLUMNRESOLVER_HPP

#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <clp_s/Defs.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/search/ast/ColumnDescriptor.hpp>

namespace clp_s::search {
/**
 * The MPT nodes a column resolves to in an archive, independent of any schema.
 */
struct ResolvedColumn {
    /**
     * An unstructured array the column's path runs into, and the keys left to follow inside it.
     */
    struct ArrayPath {
        mpt_node_id_t node_id;
        // Empty to match the array's elements, or a single wildcard token to match every value
        // nested in the array.
        ast::DescriptorList remaining_tokens;
    };

    // The nodes matching the column's whole path and one of its types, in ascending order.
    std::vector<mpt_node_id_t> node_ids;
    // The unstructured arrays whose content the column's path continues into.
    std::vector<ArrayPath> array_paths;
    // The objects and structurized arrays matching the column's whole path, in ascending order.
    // They are values of no literal type, so they are occurrences of the column for existence only.
    std::vector<mpt_node_id_t> container_node_ids;
};

/**
 * Resolves columns against an archive's MPT. Resolution only reads the column and the tree: it
 * produces the matching nodes as data and never rewrites the query.
 */
class ColumnResolver {
public:
    // Constructors
    explicit ColumnResolver(std::shared_ptr<SchemaTree> tree) : m_tree{std::move(tree)} {}

    // Methods
    /**
     * Matches a column's token path and types against the MPT.
     *
     * A wildcard token matches any number of keys, including none. A pure wildcard column matches
     * every node of the subtrees it may expand over, ignoring namespaces and, unless the column
     * names it, the Metadata subtree. A `shape()` column only matches decomposable nodes. Any
     * other column also matches objects and structurized arrays, whatever its types are.
     * @param column
     * @return The nodes `column` resolves to.
     */
    [[nodiscard]] auto resolve(ast::ColumnDescriptor const& column) const -> ResolvedColumn;

private:
    // Methods
    /**
     * Selects the subtrees of the MPT a column is resolved against.
     * @param subtree_type The column's subtree type. When set, only subtrees of the matching
     * `NodeType` are selected; otherwise every subtree except the Metadata subtree is.
     * @param required_namespace When set, only subtrees in this namespace are selected.
     * @return The selected subtrees' root node IDs.
     */
    [[nodiscard]] auto select_subtree_roots(
            std::optional<std::string> const& subtree_type,
            std::optional<std::string_view> required_namespace
    ) const -> std::vector<mpt_node_id_t>;

    /**
     * Collects every node below `subtree_root_id` that a pure wildcard column matches.
     * @param column The pure wildcard column.
     * @param subtree_root_id
     * @param resolved Receives the matches.
     */
    auto resolve_pure_wildcard_in_subtree(
            ast::ColumnDescriptor const& column,
            mpt_node_id_t subtree_root_id,
            ResolvedColumn& resolved
    ) const -> void;

    /**
     * Matches a column's token path against the nodes at and below `start_node_id`.
     * @param column A column that is not a pure wildcard.
     * @param start_node_id The node the column's first token is matched against.
     * @param resolved Receives the matches.
     */
    auto resolve_path_from(
            ast::ColumnDescriptor const& column,
            mpt_node_id_t start_node_id,
            ResolvedColumn& resolved
    ) const -> void;

    // Data members
    std::shared_ptr<SchemaTree> m_tree;
};
}  // namespace clp_s::search

#endif  // CLP_S_SEARCH_COLUMNRESOLVER_HPP
