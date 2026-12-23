#ifndef CLP_S_SEARCH_AST_ANYOCCURRENCEEXPR_HPP
#define CLP_S_SEARCH_AST_ANYOCCURRENCEEXPR_HPP

#include <memory>

#include <clp_s/search/ast/Expression.hpp>

namespace clp_s::search::ast {
/**
 * A filter over several occurrences of one column, each operand being the filter on one occurrence.
 * Unlike an Or, operands that are Undefined on a record are ignored:
 * - True if some operand is True.
 * - Undefined if every operand is Undefined and no occurrence is known to be defined.
 * - False otherwise.
 *
 * Inversion swaps True and False and keeps Undefined, so the inverted expression holds only on
 * records with at least one defined occurrence, none of which satisfies the filter. This is what
 * an Or cannot express once it is inverted: De Morgan's law would turn an Undefined occurrence
 * into an Undefined result.
 *
 * `SchemaMatch` only produces this expression in per-schema expressions, for columns with an
 * occurrence whose definedness is decided per record (an unstructured array).
 */
class AnyOccurrenceExpr : public Expression {
public:
    // Factory methods
    /**
     * @param has_defined_occurrence Whether some occurrence, not among the operands, is defined and
     * False on every record.
     * @return The newly created expression, without operands.
     */
    [[nodiscard]] static auto create(bool has_defined_occurrence) -> std::shared_ptr<Expression>;

    // Delete copy assignment operator
    auto operator=(AnyOccurrenceExpr const&) -> AnyOccurrenceExpr& = delete;

    // Delete move constructor and assignment operator
    AnyOccurrenceExpr(AnyOccurrenceExpr&&) = delete;
    auto operator=(AnyOccurrenceExpr&&) -> AnyOccurrenceExpr& = delete;

    // Destructor
    ~AnyOccurrenceExpr() override = default;

    // Methods implementing Expression
    [[nodiscard]] auto has_only_expression_operands() -> bool override { return true; }

    [[nodiscard]] auto copy() const -> std::shared_ptr<Expression> override;

    // Methods implementing Value
    auto print() const -> void override;

    // Methods
    /**
     * @return Whether some occurrence, not among the operands, is defined and False on every
     * record, so that the expression is never Undefined.
     */
    [[nodiscard]] auto has_defined_occurrence() const -> bool { return m_has_defined_occurrence; }

    /**
     * Records that some occurrence, not among the operands, is defined and False on every record.
     */
    auto set_has_defined_occurrence() -> void { m_has_defined_occurrence = true; }

private:
    // Constructors
    explicit AnyOccurrenceExpr(bool has_defined_occurrence);

    AnyOccurrenceExpr(AnyOccurrenceExpr const&) = default;

    // Data members
    bool m_has_defined_occurrence;
};
}  // namespace clp_s::search::ast

#endif  // CLP_S_SEARCH_AST_ANYOCCURRENCEEXPR_HPP
