#include "AnyOccurrenceExpr.hpp"

#include <memory>
#include <ostream>

#include <clp_s/search/ast/Expression.hpp>

namespace clp_s::search::ast {
AnyOccurrenceExpr::AnyOccurrenceExpr(bool has_defined_occurrence)
        : Expression{false},
          m_has_defined_occurrence{has_defined_occurrence} {}

auto AnyOccurrenceExpr::create(bool has_defined_occurrence) -> std::shared_ptr<Expression> {
    return std::shared_ptr<Expression>(
            static_cast<Expression*>(new AnyOccurrenceExpr{has_defined_occurrence})
    );
}

auto AnyOccurrenceExpr::copy() const -> std::shared_ptr<Expression> {
    auto copied{
            std::shared_ptr<Expression>(static_cast<Expression*>(new AnyOccurrenceExpr{*this}))
    };
    for (auto it{copied->op_begin()}; copied->op_end() != it; ++it) {
        std::static_pointer_cast<Expression>(*it)->copy_replace(copied.get(), it);
    }
    return copied;
}

auto AnyOccurrenceExpr::print() const -> void {
    auto& os{get_print_stream()};
    if (is_inverted()) {
        os << "!";
    }
    os << "AnyOccurrenceExpr(";
    if (m_has_defined_occurrence) {
        os << "defined; ";
    }
    for (auto it{op_begin()}; op_end() != it;) {
        (*it)->print();
        ++it;
        if (op_end() != it) {
            os << ", ";
        }
    }
    os << ")";
    if (nullptr == get_parent()) {
        os << '\n';
    }
    os << std::flush;
}
}  // namespace clp_s::search::ast
