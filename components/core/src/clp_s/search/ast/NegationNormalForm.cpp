#include "NegationNormalForm.hpp"

#include <iterator>
#include <memory>
#include <utility>
#include <vector>

#include <clp_s/search/ast/AndExpr.hpp>
#include <clp_s/search/ast/Expression.hpp>
#include <clp_s/search/ast/OrExpr.hpp>

namespace clp_s::search::ast {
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
 * Applies De Morgan's law to an inverted And or Or.
 * @param connective An inverted And or Or; left without operands.
 * @return The equivalent non-inverted Or or And, whose operands are `connective`'s, each inverted.
 */
[[nodiscard]] auto apply_de_morgan(Expression& connective) -> std::shared_ptr<Expression>;

/**
 * Removes single-operand connectives from the top of `expr` and pushes inversion off the first
 * connective that remains.
 * @param expr
 * @return An expression equivalent to `expr` that is either a leaf or a non-inverted And or Or.
 */
[[nodiscard]] auto normalize_top(std::shared_ptr<Expression> expr) -> std::shared_ptr<Expression>;

/**
 * Normalizes the top of every operand of `connective` (see `normalize_top`), merging the operands
 * of same-kind connectives into `connective`.
 * @param connective A non-inverted And or Or.
 * @param pending Receives the operands that are connectives, whose own operands are yet to be
 * normalized.
 */
auto normalize_operands(Expression& connective, std::vector<Expression*>& pending) -> void;

auto is_and(Expression const& expr) -> bool {
    return nullptr != dynamic_cast<AndExpr const*>(&expr);
}

auto is_connective(Expression const& expr) -> bool {
    return is_and(expr) || nullptr != dynamic_cast<OrExpr const*>(&expr);
}

auto apply_de_morgan(Expression& connective) -> std::shared_ptr<Expression> {
    auto dual{is_and(connective) ? OrExpr::create() : AndExpr::create()};
    dual->get_op_list().splice(dual->op_end(), connective.get_op_list());
    for (auto const& operand : dual->get_op_list()) {
        auto const sub_expr{std::static_pointer_cast<Expression>(operand)};
        sub_expr->set_parent(dual.get());
        sub_expr->invert();
    }
    return dual;
}

auto normalize_top(std::shared_ptr<Expression> expr) -> std::shared_ptr<Expression> {
    while (is_connective(*expr)) {
        if (1 == expr->get_num_operands()) {
            auto only_operand{std::static_pointer_cast<Expression>(*expr->op_begin())};
            if (expr->is_inverted()) {
                only_operand->invert();
            }
            expr = std::move(only_operand);
            continue;
        }
        if (expr->is_inverted()) {
            expr = apply_de_morgan(*expr);
        }
        break;
    }
    return expr;
}

auto normalize_operands(Expression& connective, std::vector<Expression*>& pending) -> void {
    bool const connective_is_and{is_and(connective)};
    auto& operands{connective.get_op_list()};
    for (auto it{operands.begin()}; operands.end() != it;) {
        auto operand{normalize_top(std::static_pointer_cast<Expression>(*it))};
        if (is_connective(*operand) && connective_is_and == is_and(*operand)) {
            for (auto const& nested_operand : operand->get_op_list()) {
                std::static_pointer_cast<Expression>(nested_operand)->set_parent(&connective);
            }
            operands.splice(std::next(it), operand->get_op_list());
            it = operands.erase(it);
            continue;
        }
        operand->set_parent(&connective);
        if (is_connective(*operand)) {
            pending.push_back(operand.get());
        }
        *it = std::move(operand);
        ++it;
    }
}
}  // namespace

auto NegationNormalForm::run(std::shared_ptr<Expression>& expr) -> std::shared_ptr<Expression> {
    auto* const parent{expr->get_parent()};
    expr = normalize_top(expr);
    expr->set_parent(parent);

    std::vector<Expression*> pending;
    if (is_connective(*expr)) {
        pending.push_back(expr.get());
    }
    while (false == pending.empty()) {
        auto* const connective{pending.back()};
        pending.pop_back();
        normalize_operands(*connective, pending);
    }
    return expr;
}
}  // namespace clp_s::search::ast
