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
    std::ranges::sort(resolved.node_ids);
    auto const [duplicates_begin, duplicates_end]{std::ranges::unique(resolved.node_ids)};
    resolved.node_ids.erase(duplicates_begin, duplicates_end);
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
    // A state pairs a node with the index of the token it is matched against. Each node has one
    // path from the root, so a state never needs to be visited twice.
    using State = std::pair<size_t, mpt_node_id_t>;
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
        auto const [token_idx, node_id]{state};
        auto const& node{m_tree->get_node(node_id)};
        bool const is_key_name_empty{node.get_key_name().empty()};
        bool const at_end{tokens.size() == token_idx};
        bool const is_wildcard_token{false == at_end && tokens[token_idx].wildcard()};
        bool const accepted{
                is_wildcard_token || is_key_name_empty
                || (false == at_end && node.get_key_name() == tokens[token_idx].get_token())
        };
        if (false == accepted) {
            continue;
        }
        auto const next_token_idx{at_end ? token_idx : token_idx + 1};
        bool const next_at_end{tokens.size() == next_token_idx};

        if (NodeType::UnstructuredArray == node.get_type()) {
            if (false == is_shape_query && column.matches_type(LiteralType::ArrayT)) {
                // A node without a key name consumes no token, and a trailing wildcard token keeps
                // matching keys inside the array.
                auto const remaining_begin{
                        (is_key_name_empty || (is_wildcard_token && next_at_end)) ? token_idx
                                                                                  : next_token_idx
                };
                add_array_path(
                        node_id,
                        DescriptorList(
                                tokens.begin() + static_cast<std::ptrdiff_t>(remaining_begin),
                                tokens.end()
                        ),
                        resolved
                );
            }
            continue;
        }

        bool const path_consumed{is_key_name_empty ? at_end : next_at_end};
        if (path_consumed
            && column.matches_type(SchemaNode::node_to_literal_type(node.get_type())))
        {
            bool const is_decomposable{node.is_decomposable()};
            if (is_shape_query && false == is_decomposable) {
                continue;
            }
            resolved.node_ids.push_back(node_id);
            // A trailing wildcard token also matches the nodes created by structurizing a text.
            if (false == (is_wildcard_token && is_decomposable)) {
                continue;
            }
        }

        if (false == next_at_end && tokens[next_token_idx].wildcard()) {
            // The next wildcard token matches no key.
            pending.emplace_back(next_token_idx, node_id);
        }
        for (auto const child_id : node.get_children_ids()) {
            if (is_key_name_empty) {
                pending.emplace_back(token_idx, child_id);
                continue;
            }
            pending.emplace_back(next_token_idx, child_id);
            if (is_wildcard_token) {
                pending.emplace_back(token_idx, child_id);
            }
        }
    }
}
}  // namespace clp_s::search
