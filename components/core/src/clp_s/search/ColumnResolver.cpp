#include "ColumnResolver.hpp"

#include <algorithm>
#include <cstddef>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <clp_s/archive_constants.hpp>
#include <clp_s/Defs.hpp>
#include <clp_s/SchemaTree.hpp>
#include <clp_s/search/ast/ColumnDescriptor.hpp>
#include <clp_s/search/ast/Literal.hpp>

using clp_s::search::ast::ColumnDescriptor;
using clp_s::search::ast::DescriptorList;
using clp_s::search::ast::DescriptorToken;
using clp_s::search::ast::LiteralType;

namespace clp_s::search {
namespace {
/**
 * A state of matching a column's token path against the MPT: the index of a token and the node it
 * is matched against. Each node has one path from the root, so no state needs visiting twice.
 */
using State = std::pair<size_t, mpt_node_id_t>;

/**
 * How one MPT node matches the token of a column's path it is matched against.
 */
struct TokenMatch {
    /**
     * @param tokens The column's token path.
     * @return The tokens left to resolve inside the node, given that it is an unstructured array.
     */
    [[nodiscard]] auto tokens_left_in_array(DescriptorList const& tokens) const -> DescriptorList;

    size_t token_idx;
    // The index of the token following the one the node is matched against, or `token_idx` if
    // the path has no token left.
    size_t next_token_idx;
    bool is_key_name_empty;
    bool is_wildcard_token;
    // Whether the node's key matches the token.
    bool accepted;
    // Whether the node is the last one on the path, i.e. no token is left to match below it.
    bool path_consumed;
};

/**
 * @param tokens A column's token path.
 * @param token_idx The index of the token to match, or `tokens.size()` if no token is left.
 * @param node
 * @return How `node` matches the token.
 */
[[nodiscard]] auto
match_token(DescriptorList const& tokens, size_t token_idx, SchemaNode const& node) -> TokenMatch;

/**
 * Adds the states that continue matching a column's token path below a node.
 * @param tokens The column's token path.
 * @param match How `node` matched its token.
 * @param node
 * @param pending Receives the states.
 */
auto add_successor_states(
        DescriptorList const& tokens,
        TokenMatch const& match,
        SchemaNode const& node,
        std::vector<State>& pending
) -> void;

/**
 * @param subtree_type
 * @return The `NodeType` of the root of subtrees of type `subtree_type`, or `NodeType::Unknown` if
 * the subtree type is unknown.
 */
[[nodiscard]] auto get_subtree_node_type(std::string_view subtree_type) -> NodeType;

/**
 * @return The key path matching every value nested at any depth in an unstructured array.
 */
[[nodiscard]] auto any_array_value_path() -> DescriptorList;

/**
 * Records that a column's path continues into the unstructured array `node_id` with `tokens` left
 * to resolve, if the array scan supports such a path: one without wildcard tokens, or a single
 * wildcard token.
 * @param node_id
 * @param tokens The column's tokens that are left to resolve inside the array.
 * @param resolved Receives the array path, unless it holds an equal one already.
 */
auto add_array_path(mpt_node_id_t node_id, DescriptorList tokens, ResolvedColumn& resolved) -> void;

/**
 * @param type
 * @return Whether nodes of `type` are values holding other values rather than a value of a literal
 * type.
 */
[[nodiscard]] auto is_value_container(NodeType type) -> bool;

/**
 * Sorts `node_ids` in ascending order and removes its duplicates.
 * @param node_ids
 */
auto sort_and_deduplicate(std::vector<mpt_node_id_t>& node_ids) -> void;

/**
 * Records a node that a column's whole token path matches, if the column matches its type.
 * @param column A column that is not a pure wildcard.
 * @param node A node other than an unstructured array.
 * @param ends_with_wildcard_token Whether the last token of the path, matched against `node`, is a
 * wildcard.
 * @param resolved Receives the match.
 * @return Whether the path may also match nodes below `node`: `node` isn't a value of a type the
 * column matches, or a trailing wildcard token continues into the nodes created by structurizing a
 * text.
 */
[[nodiscard]] auto add_path_end(
        ColumnDescriptor const& column,
        SchemaNode const& node,
        bool ends_with_wildcard_token,
        ResolvedColumn& resolved
) -> bool;

auto TokenMatch::tokens_left_in_array(DescriptorList const& tokens) const -> DescriptorList {
    // A node without a key name consumes no token, and a trailing wildcard token keeps matching
    // keys inside the array.
    bool const is_trailing_wildcard{is_wildcard_token && tokens.size() == next_token_idx};
    auto const first_left_idx{
            (is_key_name_empty || is_trailing_wildcard) ? token_idx : next_token_idx
    };
    return {tokens.begin() + static_cast<std::ptrdiff_t>(first_left_idx), tokens.end()};
}

auto match_token(DescriptorList const& tokens, size_t token_idx, SchemaNode const& node)
        -> TokenMatch {
    bool const is_key_name_empty{node.get_key_name().empty()};
    bool const at_end{tokens.size() == token_idx};
    bool const is_wildcard_token{false == at_end && tokens.at(token_idx).wildcard()};
    auto const next_token_idx{at_end ? token_idx : token_idx + 1};
    return {.token_idx = token_idx,
            .next_token_idx = next_token_idx,
            .is_key_name_empty = is_key_name_empty,
            .is_wildcard_token = is_wildcard_token,
            .accepted
            = is_wildcard_token || is_key_name_empty
              || (false == at_end && node.get_key_name() == tokens.at(token_idx).get_token()),
            .path_consumed = is_key_name_empty ? at_end : tokens.size() == next_token_idx};
}

auto add_successor_states(
        DescriptorList const& tokens,
        TokenMatch const& match,
        SchemaNode const& node,
        std::vector<State>& pending
) -> void {
    if (match.next_token_idx < tokens.size() && tokens.at(match.next_token_idx).wildcard()) {
        // The next wildcard token matches no key.
        pending.emplace_back(match.next_token_idx, node.get_id());
    }
    for (auto const child_id : node.get_children_ids()) {
        if (match.is_key_name_empty) {
            pending.emplace_back(match.token_idx, child_id);
            continue;
        }
        pending.emplace_back(match.next_token_idx, child_id);
        if (match.is_wildcard_token) {
            pending.emplace_back(match.token_idx, child_id);
        }
    }
}

auto get_subtree_node_type(std::string_view subtree_type) -> NodeType {
    if (constants::cMetadataSubtreeType == subtree_type) {
        return NodeType::Metadata;
    }
    if (constants::cObjectSubtreeType == subtree_type) {
        return NodeType::Object;
    }
    return NodeType::Unknown;
}

auto any_array_value_path() -> DescriptorList {
    return {DescriptorToken::create_descriptor_from_escaped_token("*")};
}

auto add_array_path(mpt_node_id_t node_id, DescriptorList tokens, ResolvedColumn& resolved)
        -> void {
    bool const has_wildcard{std::ranges::any_of(tokens, [](DescriptorToken const& token) -> bool {
        return token.wildcard();
    })};
    if (has_wildcard && 1 != tokens.size()) {
        return;
    }
    bool const is_duplicate{std::ranges::any_of(
            resolved.array_paths,
            [&](ResolvedColumn::ArrayPath const& path) -> bool {
                return path.node_id == node_id && path.remaining_tokens == tokens;
            }
    )};
    if (false == is_duplicate) {
        resolved.array_paths.push_back({.node_id = node_id, .remaining_tokens = std::move(tokens)});
    }
}

auto is_value_container(NodeType type) -> bool {
    return NodeType::Object == type || NodeType::StructurizedArray == type;
}

auto sort_and_deduplicate(std::vector<mpt_node_id_t>& node_ids) -> void {
    std::ranges::sort(node_ids);
    auto const [duplicates_begin, duplicates_end]{std::ranges::unique(node_ids)};
    node_ids.erase(duplicates_begin, duplicates_end);
}

auto add_path_end(
        ColumnDescriptor const& column,
        SchemaNode const& node,
        bool ends_with_wildcard_token,
        ResolvedColumn& resolved
) -> bool {
    bool const is_shape_query{column.is_shape_query()};
    if (false == is_shape_query && is_value_container(node.get_type())) {
        resolved.container_node_ids.push_back(node.get_id());
    }
    if (false == column.matches_type(SchemaNode::node_to_literal_type(node.get_type()))) {
        return true;
    }
    bool const is_decomposable{node.is_decomposable()};
    if (is_shape_query && false == is_decomposable) {
        return false;
    }
    resolved.node_ids.push_back(node.get_id());
    return ends_with_wildcard_token && is_decomposable;
}
}  // namespace

auto ColumnResolver::resolve(ColumnDescriptor const& column) const -> ResolvedColumn {
    ResolvedColumn resolved;
    if (column.is_pure_wildcard()) {
        // TODO: consider making pure wildcard resolution respect namespaces. Ignoring them keeps a
        // query against every field of a dataset with several namespaces easy to write.
        for (auto const subtree_root_id :
             select_subtree_roots(column.get_subtree_type(), std::nullopt))
        {
            resolve_pure_wildcard_in_subtree(column, subtree_root_id, resolved);
        }
    } else {
        for (auto const subtree_root_id :
             select_subtree_roots(column.get_subtree_type(), column.get_namespace()))
        {
            for (auto const child_id : m_tree->get_node(subtree_root_id).get_children_ids()) {
                resolve_path_from(column, child_id, resolved);
            }
        }
    }
    sort_and_deduplicate(resolved.node_ids);
    sort_and_deduplicate(resolved.container_node_ids);
    return resolved;
}

auto ColumnResolver::select_subtree_roots(
        std::optional<std::string> const& subtree_type,
        std::optional<std::string_view> required_namespace
) const -> std::vector<mpt_node_id_t> {
    std::optional<NodeType> required_type;
    if (subtree_type.has_value()) {
        required_type = get_subtree_node_type(subtree_type.value());
    }
    std::vector<mpt_node_id_t> subtree_root_ids;
    for (auto const& [namespace_and_type, subtree_root_id] : m_tree->get_subtrees()) {
        auto const& [subtree_namespace, type]{namespace_and_type};
        if (required_namespace.has_value() && required_namespace.value() != subtree_namespace) {
            continue;
        }
        bool const type_selected{
                required_type.has_value() ? required_type.value() == type
                                          : NodeType::Metadata != type
        };
        if (type_selected) {
            subtree_root_ids.push_back(subtree_root_id);
        }
    }
    return subtree_root_ids;
}

auto ColumnResolver::resolve_pure_wildcard_in_subtree(
        ColumnDescriptor const& column,
        mpt_node_id_t subtree_root_id,
        ResolvedColumn& resolved
) const -> void {
    bool const is_shape_query{column.is_shape_query()};
    std::vector<mpt_node_id_t> pending{subtree_root_id};
    while (false == pending.empty()) {
        auto const& node{m_tree->get_node(pending.back())};
        pending.pop_back();
        auto const& children_ids{node.get_children_ids()};
        pending.insert(pending.end(), children_ids.begin(), children_ids.end());

        if (is_shape_query && false == node.is_decomposable()) {
            continue;
        }
        if (is_value_container(node.get_type()) && subtree_root_id != node.get_id()) {
            resolved.container_node_ids.push_back(node.get_id());
            continue;
        }
        if (false == column.matches_type(SchemaNode::node_to_literal_type(node.get_type()))) {
            continue;
        }
        if (NodeType::UnstructuredArray == node.get_type()) {
            add_array_path(node.get_id(), any_array_value_path(), resolved);
        } else {
            resolved.node_ids.push_back(node.get_id());
        }
    }
}

auto ColumnResolver::resolve_path_from(
        ColumnDescriptor const& column,
        mpt_node_id_t start_node_id,
        ResolvedColumn& resolved
) const -> void {
    auto const& tokens{column.get_descriptor_list()};
    bool const is_shape_query{column.is_shape_query()};
    std::vector<State> pending{{0, start_node_id}};
    if (false == tokens.empty() && tokens.front().wildcard()) {
        pending.emplace_back(1, start_node_id);
    }
    std::set<State> visited;
    while (false == pending.empty()) {
        auto const state{pending.back()};
        pending.pop_back();
        if (false == visited.emplace(state).second) {
            continue;
        }
        auto const& node{m_tree->get_node(state.second)};
        auto const match{match_token(tokens, state.first, node)};
        if (false == match.accepted) {
            continue;
        }
        if (NodeType::UnstructuredArray == node.get_type()) {
            if (false == is_shape_query && column.matches_type(LiteralType::ArrayT)) {
                add_array_path(node.get_id(), match.tokens_left_in_array(tokens), resolved);
            }
            continue;
        }
        if (match.path_consumed
            && false == add_path_end(column, node, match.is_wildcard_token, resolved))
        {
            continue;
        }
        add_successor_states(tokens, match, node, pending);
    }
}
}  // namespace clp_s::search
