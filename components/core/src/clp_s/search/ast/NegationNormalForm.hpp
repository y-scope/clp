#ifndef CLP_S_SEARCH_AST_NEGATIONNORMALFORM_HPP
#define CLP_S_SEARCH_AST_NEGATIONNORMALFORM_HPP

#include <memory>

#include <clp_s/search/ast/Expression.hpp>
#include <clp_s/search/ast/Transformation.hpp>

namespace clp_s::search::ast {
/**
 * Rewrites an expression in place into negation normal form, in time linear in its size:
 * - Inversion is pushed down with De Morgan's laws until only leaves (filters and constants) are
 *   inverted.
 * - An And or Or nested directly in an expression of the same kind is merged into it.
 * - An And or Or with a single operand is replaced by that operand.
 *
 * Every step keeps the value (True, False or Undefined) of the expression on every record. And is
 * never distributed over Or, so the result has as many leaves as the input.
 */
class NegationNormalForm : public Transformation {
public:
    // Methods implementing Transformation
    auto run(std::shared_ptr<Expression>& expr) -> std::shared_ptr<Expression> override;
};
}  // namespace clp_s::search::ast

#endif  // CLP_S_SEARCH_AST_NEGATIONNORMALFORM_HPP
