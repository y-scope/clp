#ifndef CLPP_PARSINGSPECCACHE_HPP
#define CLPP_PARSINGSPECCACHE_HPP

#include <memory>
#include <string>
#include <string_view>
#include <unordered_map>
#include <utility>

#include <ystdlib/error_handling/Result.hpp>

#include <clpp/ParsingSpec.hpp>

namespace clpp {
/**
 * The parsing specs built so far, keyed by their specification text.
 *
 * Building a parsing spec compiles its rules, which costs far more than searching a small archive.
 * Archives compressed together store the same specification text, so a search over several of
 * them shares one cache to build each distinct spec once.
 *
 * The cache is not thread safe.
 */
class ParsingSpecCache {
public:
    // Methods
    /**
     * @param spec_text
     * @return A result containing the parsing spec for `spec_text`, built on first use, or an error
     * code indicating the failure:
     * - Forwards `ParsingSpec::create_from_text`'s return values.
     */
    [[nodiscard]] auto get_or_create(std::string_view spec_text)
            -> ystdlib::error_handling::Result<std::shared_ptr<ParsingSpec const>> {
        std::string text{spec_text};
        if (auto const spec_it{m_specs.find(text)}; m_specs.end() != spec_it) {
            return spec_it->second;
        }
        auto spec{std::make_shared<ParsingSpec const>(
                YSTDLIB_ERROR_HANDLING_TRYX(ParsingSpec::create_from_text(text))
        )};
        m_specs.emplace(std::move(text), spec);
        return spec;
    }

private:
    // Data members
    std::unordered_map<std::string, std::shared_ptr<ParsingSpec const>> m_specs;
};
}  // namespace clpp

#endif  // CLPP_PARSINGSPECCACHE_HPP
