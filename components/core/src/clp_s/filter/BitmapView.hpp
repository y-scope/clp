#ifndef CLP_S_FILTER_BITMAPVIEW_HPP
#define CLP_S_FILTER_BITMAPVIEW_HPP

#include <bit>
#include <concepts>
#include <cstddef>
#include <limits>
#include <span>
#include <system_error>
#include <tuple>

#include <ystdlib/error_handling/Result.hpp>

#include <clp/type_utils.hpp>

namespace clp_s::filter {
/**
 * Concept that defines a method that visits a bit in a bitmap and returns the new value of the
 * visited bit.
 * @param bit_visitor
 * @param bit_idx The index of the visited bit in the bitmap.
 * @return A result containing the new value of the visited bit, or an error code indicating the
 * failure.
 */
template <typename BitVisitor>
concept BitVisitorReq = requires(BitVisitor bit_visitor, size_t bit_idx) {
    { bit_visitor(bit_idx) } -> std::same_as<ystdlib::error_handling::Result<bool>>;
};

/**
 * Non-owning view over a bitmap backed by an external array of unsigned integers.
 *
 * Bits are assumed to be ordered within each array element from the least-significant bit to the
 * most-significant bit. Bits beyond the end of the bitmap that fit into the array are expected to
 * be zero.
 */
template <clp::UnsignedIntegerType BitmapComponentType>
class BitmapView {
public:
    // Factory methods
    /**
     * Creates a bitmap over the given array.
     *
     * @param bitmap_span A span of the underlying data backing the bitmap.
     * @param num_bits The number of bits in the bitmap.
     * @return A result containing the newly created BitmapView, or an error code indicating the
     * failure:
     * - std::errc::invalid_argument if either `bitmap_span` is too small for the number of bits,
     *   or `num_bits` is zero.
     */
    [[nodiscard]] static auto create(std::span<BitmapComponentType> bitmap_span, size_t num_bits)
            -> ystdlib::error_handling::Result<BitmapView> {
        size_t const expected_bitmap_span_length{
                (num_bits / cNumBitsPerComponent) + (num_bits % cNumBitsPerComponent > 0 ? 1 : 0)
        };
        if (0 == num_bits || bitmap_span.size() < expected_bitmap_span_length) {
            return std::errc::invalid_argument;
        }

        if (bitmap_span.size() > expected_bitmap_span_length) {
            bitmap_span = bitmap_span.subspan(0, expected_bitmap_span_length);
        }
        return BitmapView{bitmap_span, num_bits};
    }

    // Constructors
    // Default copy & move constructors and assignment operators
    BitmapView(BitmapView const&) = default;
    BitmapView(BitmapView&&) noexcept = default;
    auto operator=(BitmapView const&) -> BitmapView& = default;
    auto operator=(BitmapView&&) noexcept -> BitmapView& = default;

    // Destructor
    ~BitmapView() = default;

    // Methods
    /**
     * @return The number of bits in the bitmap.
     */
    [[nodiscard]] auto get_num_bits() const -> size_t { return m_num_bits; }

    /**
     * @param bit_idx
     * @return The value of the bit at the requested position, or an error code indicating the
     * failure:
     * - Forwards `get_component_idx_and_bitmask`'s return values on failure.
     */
    [[nodiscard]] auto test_bit(size_t bit_idx) const -> ystdlib::error_handling::Result<bool> {
        auto const [component_idx, bit_mask]
                = YSTDLIB_ERROR_HANDLING_TRYX(get_component_idx_and_bitmask(bit_idx));
        return 0 != (m_bitmap_span[component_idx] & bit_mask);
    }

    /**
     * Sets a bit at a given index to the given value.
     * @param bit_idx
     * @param value
     * @return A void result on success, or an error code indicating the failure:
     * - Forwards `get_component_idx_and_bitmask`'s return values on failure.
     */
    [[nodiscard]] auto set_bit(size_t bit_idx, bool value)
            -> ystdlib::error_handling::Result<void> {
        auto const [component_idx, bit_mask]
                = YSTDLIB_ERROR_HANDLING_TRYX(get_component_idx_and_bitmask(bit_idx));
        if (value) {
            m_bitmap_span[component_idx] |= bit_mask;
        } else {
            m_bitmap_span[component_idx] &= ~bit_mask;
        }
        return ystdlib::error_handling::success();
    }

    /**
     * Sets every bit in the bitmap to the given value.
     *
     * @param value The value to set every bit to.
     */
    auto set_all_bits(bool value) -> void {
        auto const components{m_bitmap_span};
        auto const num_components{m_bitmap_span.size()};
        auto const fill_value{value ? cAllBitsSet : BitmapComponentType{}};
        for (size_t component_idx{}; component_idx < num_components; ++component_idx) {
            components[component_idx] = fill_value;
        }
        components[num_components - 1] &= get_last_component_valid_bits_mask();
    }

    /**
     * Flips every bit in the bitmap.
     */
    auto invert() -> void {
        auto const components{m_bitmap_span};
        auto const num_components{m_bitmap_span.size()};
        for (size_t component_idx{}; component_idx < num_components; ++component_idx) {
            components[component_idx]
                    = static_cast<BitmapComponentType>(~components[component_idx]);
        }
        components[num_components - 1] &= get_last_component_valid_bits_mask();
    }

    /**
     * @return Whether every bit in the bitmap is set.
     */
    [[nodiscard]] auto are_all_bits_set() const -> bool {
        auto const components{m_bitmap_span};
        auto const last_component_idx{m_bitmap_span.size() - 1};
        auto const last_component_valid_bits_mask{get_last_component_valid_bits_mask()};

        // Check the first component on its own since most bitmaps can be rejected immediately.
        if (0 != last_component_idx && cAllBitsSet != components[0]) {
            return false;
        }

        size_t component_idx{};
        for (; component_idx + cNumComponentsPerBlock <= last_component_idx;
             component_idx += cNumComponentsPerBlock)
        {
            auto block{cAllBitsSet};
            for (size_t i{}; i < cNumComponentsPerBlock; ++i) {
                block &= components[component_idx + i];
            }
            if (cAllBitsSet != block) {
                return false;
            }
        }

        auto remainder{static_cast<BitmapComponentType>(
                components[last_component_idx] | ~last_component_valid_bits_mask
        )};
        for (; component_idx < last_component_idx; ++component_idx) {
            remainder &= components[component_idx];
        }
        return cAllBitsSet == remainder;
    }

    /**
     * @return Whether every bit in the bitmap is unset.
     */
    [[nodiscard]] auto are_all_bits_unset() const -> bool {
        auto const components{m_bitmap_span};
        auto const last_component_idx{m_bitmap_span.size() - 1};
        auto const last_component_valid_bits_mask{get_last_component_valid_bits_mask()};

        // Check the first component on its own since most bitmaps can be rejected immediately.
        if (0 != last_component_idx && BitmapComponentType{} != components[0]) {
            return false;
        }

        size_t component_idx{};
        for (; component_idx + cNumComponentsPerBlock <= last_component_idx;
             component_idx += cNumComponentsPerBlock)
        {
            BitmapComponentType block{};
            for (size_t i{}; i < cNumComponentsPerBlock; ++i) {
                block |= components[component_idx + i];
            }
            if (BitmapComponentType{} != block) {
                return false;
            }
        }

        auto remainder{static_cast<BitmapComponentType>(
                components[last_component_idx] & last_component_valid_bits_mask
        )};
        for (; component_idx < last_component_idx; ++component_idx) {
            remainder |= components[component_idx];
        }
        return BitmapComponentType{} == remainder;
    }

    /**
     * Performs an in-place bitwise AND with another bitmap.
     *
     * @param other The bitmap to AND with. Must have the same number of bits as this bitmap. It
     * may view the same storage as this bitmap, but only if both views have the same starting
     * address.
     * @return A void result on success, or an error code indicating the failure:
     * - std::errc::invalid_argument if `other` has a different number of bits than this bitmap.
     */
    [[nodiscard]] auto bitwise_and(BitmapView const& other)
            -> ystdlib::error_handling::Result<void> {
        if (other.get_num_bits() != get_num_bits()) {
            return std::errc::invalid_argument;
        }
        auto const components{m_bitmap_span};
        std::span<BitmapComponentType const> const other_components{other.m_bitmap_span};
        auto const num_components{m_bitmap_span.size()};
        for (size_t component_idx{}; component_idx < num_components; ++component_idx) {
            components[component_idx] &= other_components[component_idx];
        }
        return ystdlib::error_handling::success();
    }

    /**
     * Performs an in-place bitwise OR with another bitmap.
     *
     * @param other The bitmap to OR with. Must have the same number of bits as this bitmap. It
     * may view the same storage as this bitmap, but only if both views have the same starting
     * address.
     * @return A void result on success, or an error code indicating the failure:
     * - std::errc::invalid_argument if `other` has a different number of bits than this bitmap.
     */
    [[nodiscard]] auto bitwise_or(BitmapView const& other)
            -> ystdlib::error_handling::Result<void> {
        if (other.get_num_bits() != get_num_bits()) {
            return std::errc::invalid_argument;
        }
        auto const components{m_bitmap_span};
        std::span<BitmapComponentType const> const other_components{other.m_bitmap_span};
        auto const num_components{m_bitmap_span.size()};
        for (size_t component_idx{}; component_idx < num_components; ++component_idx) {
            components[component_idx] |= other_components[component_idx];
        }
        return ystdlib::error_handling::success();
    }

    /**
     * Runs a visitor function over every set bit in the bitmap, setting each visited bit to the
     * value returned by the visitor.
     *
     * Visited bits are processed in ascending index order. Each visited bit takes the value
     * returned by the visitor: `true` leaves the bit set, and `false` unsets it.
     *
     * Note: On error, updates to the bits of the component currently being visited may be lost.
     *
     * @param bit_visitor
     * @return A void result on success, or an error code indicating the failure:
     * - Forwards `bit_visitor`'s return values on failure.
     */
    template <BitVisitorReq BitVisitor>
    [[nodiscard]] auto visit_set_bits(BitVisitor bit_visitor)
            -> ystdlib::error_handling::Result<void> {
        return visit_bits<true>(bit_visitor);
    }

    /**
     * Runs a visitor function over every unset bit in the bitmap, setting each visited bit to the
     * value returned by the visitor.
     *
     * Visited bits are processed in ascending index order. Each visited bit takes the value
     * returned by the visitor: `true` sets the bit, and `false` leaves it unset. Bits beyond the
     * end of the bitmap are never visited and remain unset.
     *
     * Note: On error, updates to the bits of the component currently being visited may be lost.
     *
     * @param bit_visitor
     * @return A void result on success, or an error code indicating the failure:
     * - Forwards `bit_visitor`'s return values on failure.
     */
    template <BitVisitorReq BitVisitor>
    [[nodiscard]] auto visit_unset_bits(BitVisitor bit_visitor)
            -> ystdlib::error_handling::Result<void> {
        return visit_bits<false>(bit_visitor);
    }

private:
    // Static constants
    static constexpr size_t cNumBitsPerComponent{sizeof(BitmapComponentType) * 8};
    static constexpr BitmapComponentType cAllBitsSet{
            std::numeric_limits<BitmapComponentType>::max()
    };
    // Number of components reduced together before checking for an early exit in the
    // `are_all_bits_*` scans. Checking once per block (rather than once per component) lets the
    // inner reduction be vectorized while bounding the amount of work past the first mismatch.
    static constexpr size_t cNumComponentsPerBlock{64 / sizeof(BitmapComponentType)};

    // Constructors
    BitmapView(std::span<BitmapComponentType> bitmap_span, size_t num_bits)
            : m_bitmap_span{bitmap_span},
              m_num_bits{num_bits} {}

    // Methods
    /**
     * Visits the bits selected by `visit_set` in ascending index order, setting each visited bit
     * to the value returned by the visitor.
     *
     * @tparam visit_set Whether to visit set bits (`true`) or unset bits (`false`).
     * @param bit_visitor
     * @return A void result on success, or an error code indicating the failure:
     * - Forwards `bit_visitor`'s return values on failure.
     */
    template <bool visit_set>
    [[nodiscard]] auto visit_bits(BitVisitorReq auto& bit_visitor)
            -> ystdlib::error_handling::Result<void> {
        auto const components{m_bitmap_span};
        auto const last_component_idx{m_bitmap_span.size() - 1};
        for (size_t component_idx{}; component_idx < last_component_idx; ++component_idx) {
            YSTDLIB_ERROR_HANDLING_TRYV(
                    visit_component_bits<visit_set>(
                            components[component_idx],
                            component_idx,
                            cAllBitsSet,
                            bit_visitor
                    )
            );
        }
        return visit_component_bits<visit_set>(
                components[last_component_idx],
                last_component_idx,
                get_last_component_valid_bits_mask(),
                bit_visitor
        );
    }

    /**
     * Visits the bits selected by `visit_set` within a single component in ascending index order,
     * setting each visited bit to the value returned by the visitor.
     *
     * @tparam visit_set Whether to visit set bits (`true`) or unset bits (`false`).
     * @param component The component to visit. Only written if every visit succeeds.
     * @param component_idx The index of `component` in the bitmap.
     * @param valid_bits_mask The bitmask of the bits in `component` that are within the bitmap.
     * @param bit_visitor
     * @return A void result on success, or an error code indicating the failure:
     * - Forwards `bit_visitor`'s return values on failure.
     */
    template <bool visit_set>
    [[nodiscard]] static auto visit_component_bits(
            BitmapComponentType& component,
            size_t component_idx,
            BitmapComponentType valid_bits_mask,
            BitVisitorReq auto& bit_visitor
    ) -> ystdlib::error_handling::Result<void> {
        auto const old_component{component};
        auto const candidates{static_cast<BitmapComponentType>(
                (visit_set ? old_component : static_cast<BitmapComponentType>(~old_component))
                & valid_bits_mask
        )};
        if (BitmapComponentType{} == candidates) {
            return ystdlib::error_handling::success();
        }

        auto const first_bit_idx{component_idx * cNumBitsPerComponent};
        auto new_component{visit_set ? BitmapComponentType{} : old_component};
        for (auto remaining{candidates}; 0 != remaining;
             remaining = static_cast<BitmapComponentType>(remaining & (remaining - 1)))
        {
            auto const bit_offset{static_cast<size_t>(
                    std::countr_zero(std::make_unsigned_t<BitmapComponentType>(remaining))
            )};
            auto const bit_mask{static_cast<BitmapComponentType>(
                    remaining & (BitmapComponentType{} - remaining)
            )};
            bool const new_value{
                    YSTDLIB_ERROR_HANDLING_TRYX(bit_visitor(first_bit_idx + bit_offset))
            };
            // Merge the visitor's result without branching on it, since it is often unpredictable.
            new_component |= static_cast<BitmapComponentType>(
                    bit_mask & (BitmapComponentType{} - static_cast<BitmapComponentType>(new_value))
            );
        }
        component = new_component;
        return ystdlib::error_handling::success();
    }

    /**
     * @param bit_idx
     * @return A result containing a tuple of the component index and bitmask for the given bit
     * index, or an error code indicating the failure:
     * - std::errc::result_out_of_range if the bit index is beyond the end of the bitmap.
     */
    [[nodiscard]] auto get_component_idx_and_bitmask(size_t bit_idx) const
            -> ystdlib::error_handling::Result<std::tuple<size_t, BitmapComponentType>> {
        if (bit_idx >= m_num_bits) {
            return std::errc::result_out_of_range;
        }

        auto const component_idx{bit_idx / cNumBitsPerComponent};
        auto const bit_offset{bit_idx % cNumBitsPerComponent};
        auto const bit_mask{
                static_cast<BitmapComponentType>(static_cast<BitmapComponentType>(1) << bit_offset)
        };
        return {component_idx, bit_mask};
    }

    /**
     * @return The bitmask of the valid bits in the last component. Bits beyond the end of the
     * bitmap are zero.
     */
    [[nodiscard]] auto get_last_component_valid_bits_mask() const -> BitmapComponentType {
        auto const num_valid_bits{m_num_bits % cNumBitsPerComponent};
        if (0 == num_valid_bits) {
            return cAllBitsSet;
        }
        return static_cast<BitmapComponentType>((BitmapComponentType{1} << num_valid_bits) - 1);
    }

    // Data members
    std::span<BitmapComponentType> m_bitmap_span{};
    size_t m_num_bits{};
};
}  // namespace clp_s::filter

#endif
