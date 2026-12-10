#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <system_error>
#include <vector>

#include <catch2/catch_message.hpp>
#include <catch2/catch_template_test_macros.hpp>
#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>
#include <ystdlib/error_handling/Result.hpp>

#include <clp/type_utils.hpp>
#include <clp_s/filter/BitmapView.hpp>

namespace {
/**
 * Sets bits in a bitmap backed by an array of integers.
 * @tparam BitmapComponentType
 * @tparam num_components
 * @param bit_positions A vector of bit positions to set.
 * @param bitmap The underlying array used to represent the bitmap.
 */
template <clp::UnsignedIntegerType BitmapComponentType, size_t num_components>
auto set_bits_in_bitmap(
        std::vector<size_t> const& bit_positions,
        std::array<BitmapComponentType, num_components>& bitmap
) -> void;

template <clp::UnsignedIntegerType BitmapComponentType, size_t num_components>
auto set_bits_in_bitmap(
        std::vector<size_t> const& bit_positions,
        std::array<BitmapComponentType, num_components>& bitmap
) -> void {
    constexpr size_t cBitsInComponent{sizeof(BitmapComponentType) * 8};
    for (auto const bit_position : bit_positions) {
        size_t const component_idx{bit_position / cBitsInComponent};
        size_t const bit_offset{bit_position % cBitsInComponent};
        BitmapComponentType bit_mask{static_cast<BitmapComponentType>(1ULL << bit_offset)};
        bitmap.at(component_idx) |= bit_mask;
    }
}
}  // namespace

TEST_CASE("BitmapView create rejects undersized storage", "[clp_s][filter]") {
    constexpr size_t cNumBits{64};
    constexpr size_t cRequiredBytesFor64Bits{8};
    std::array<uint8_t, cRequiredBytesFor64Bits - 1> storage{};
    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE(result.has_error());
    REQUIRE(std::errc::invalid_argument == result.error());
}

TEST_CASE("BitmapView create rejects zero bits", "[clp_s][filter]") {
    std::array<uint64_t, 1> storage{};
    auto result = clp_s::filter::BitmapView<uint64_t>::create(storage, 0);
    REQUIRE(result.has_error());
    REQUIRE(std::errc::invalid_argument == result.error());
}

TEST_CASE(
        "BitmapView create accepts a valid bitmap and get_num_bits round-trips",
        "[clp_s][filter]"
) {
    constexpr size_t cNumBits{7};
    std::array<uint8_t, 1> storage{};

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    REQUIRE(cNumBits == result.value().get_num_bits());
}

TEST_CASE("BitmapView test_bit reads back a known bit pattern", "[clp_s][filter]") {
    constexpr size_t cNumBits{8};
    std::vector<size_t> const bit_positions{1, 3, 7};
    std::array<uint8_t, 1> storage{};
    set_bits_in_bitmap(bit_positions, storage);

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto const& view = result.value();

    for (size_t i{0}; i < cNumBits; ++i) {
        auto const expected{
                bit_positions.end() != std::find(bit_positions.begin(), bit_positions.end(), i)
        };
        auto const bit_result = view.test_bit(i);
        REQUIRE_FALSE(bit_result.has_error());
        REQUIRE(expected == bit_result.value());
    }
}

TEST_CASE(
        "BitmapView set_bit returns result_out_of_range for an out-of-bounds index",
        "[clp_s][filter]"
) {
    constexpr size_t cNumBits{13};
    std::array<uint64_t, 1> storage{};

    auto result = clp_s::filter::BitmapView<uint64_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());

    auto const set_result = result.value().set_bit(cNumBits, true);
    REQUIRE(set_result.has_error());
    REQUIRE(std::errc::result_out_of_range == set_result.error());
}

TEST_CASE("BitmapView visit_set_bits only visits bits that are already set", "[clp_s][filter]") {
    constexpr size_t cNumBits{8};
    std::vector<size_t> const bit_positions{5, 7};
    std::array<uint8_t, 1> storage{};
    set_bits_in_bitmap(bit_positions, storage);

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    std::vector<size_t> visited_indices;
    auto visitor = [&visited_indices](size_t bit_idx) -> ystdlib::error_handling::Result<bool> {
        visited_indices.push_back(bit_idx);
        return false;
    };

    auto visit_result = view.visit_set_bits(visitor);
    REQUIRE_FALSE(visit_result.has_error());

    REQUIRE(bit_positions == visited_indices);
    for (size_t i{0}; i < cNumBits; ++i) {
        auto const bit_result = view.test_bit(i);
        REQUIRE_FALSE(bit_result.has_error());
        REQUIRE_FALSE(bit_result.value());
    }
}

TEST_CASE(
        "BitmapView visit_set_bits keeps even-indexed set bits across component boundary",
        "[clp_s][filter]"
) {
    constexpr size_t cNumBits{96};
    std::vector<size_t> const bit_positions{5, 30, 63, 64, 80, 95};
    std::array<uint64_t, 2> storage{};
    set_bits_in_bitmap(bit_positions, storage);

    auto result = clp_s::filter::BitmapView<uint64_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    size_t max_visited_index{};
    auto visitor = [&max_visited_index](size_t bit_idx) -> ystdlib::error_handling::Result<bool> {
        max_visited_index = std::max(max_visited_index, bit_idx);
        return 0 == (bit_idx % 2);
    };

    auto visit_result = view.visit_set_bits(visitor);
    REQUIRE_FALSE(visit_result.has_error());
    REQUIRE(max_visited_index < cNumBits);

    for (size_t const bit_position : bit_positions) {
        auto const bit_result = view.test_bit(bit_position);
        REQUIRE_FALSE(bit_result.has_error());
        auto const expected{0 == (bit_position % 2)};
        REQUIRE(expected == bit_result.value());
    }
}

TEST_CASE("BitmapView visit_set_bits forwards visitor errors", "[clp_s][filter]") {
    constexpr size_t cNumBits{8};
    std::array<uint8_t, 1> storage{};
    set_bits_in_bitmap(std::vector<size_t>{3}, storage);

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    auto visitor
            = [](size_t) -> ystdlib::error_handling::Result<bool> { return std::errc::io_error; };
    auto const visit_result = view.visit_set_bits(visitor);
    REQUIRE(visit_result.has_error());
    REQUIRE(std::errc::io_error == visit_result.error());
}

TEST_CASE(
        "BitmapView visit_unset_bits visits only unset bits in ascending order and applies result",
        "[clp_s][filter]"
) {
    constexpr size_t cNumBits{8};
    std::vector<size_t> const set_positions{1, 6};
    std::array<uint8_t, 1> storage{};
    set_bits_in_bitmap(set_positions, storage);

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    std::vector<size_t> visited_indices;
    auto visitor = [&visited_indices](size_t bit_idx) -> ystdlib::error_handling::Result<bool> {
        visited_indices.push_back(bit_idx);
        return 0 == (bit_idx % 2);
    };
    REQUIRE_FALSE(view.visit_unset_bits(visitor).has_error());

    std::vector<size_t> const expected_visited{0, 2, 3, 4, 5, 7};
    REQUIRE(expected_visited == visited_indices);

    // Original set bits remain set; even unset bits become set; odd unset bits remain unset.
    std::vector<size_t> const expected_set{0, 1, 2, 4, 6};
    for (size_t i{}; i < cNumBits; ++i) {
        auto const bit_result = view.test_bit(i);
        REQUIRE_FALSE(bit_result.has_error());
        auto const expected{
                expected_set.end() != std::find(expected_set.begin(), expected_set.end(), i)
        };
        REQUIRE(expected == bit_result.value());
    }
}

TEST_CASE(
        "BitmapView visit_unset_bits skips padding bits in a partial last component",
        "[clp_s][filter]"
) {
    constexpr size_t cNumBits{13};
    std::array<uint8_t, 2> storage{};

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    std::vector<size_t> visited_indices;
    auto visitor = [&visited_indices](size_t bit_idx) -> ystdlib::error_handling::Result<bool> {
        visited_indices.push_back(bit_idx);
        return true;
    };
    REQUIRE_FALSE(view.visit_unset_bits(visitor).has_error());

    REQUIRE(cNumBits == visited_indices.size());
    for (size_t i{}; i < cNumBits; ++i) {
        REQUIRE(i == visited_indices[i]);
        auto const bit_result = view.test_bit(i);
        REQUIRE_FALSE(bit_result.has_error());
        REQUIRE(bit_result.value());
    }
    REQUIRE(0xFF == storage[0]);
    REQUIRE(0x1F == storage[1]);
}

TEST_CASE(
        "BitmapView visit_unset_bits skips a fully set component across a word boundary",
        "[clp_s][filter]"
) {
    constexpr size_t cNumBits{96};
    std::array<uint64_t, 2> storage{};
    storage[0] = std::numeric_limits<uint64_t>::max();

    auto result = clp_s::filter::BitmapView<uint64_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    std::vector<size_t> visited_indices;
    auto visitor = [&visited_indices](size_t bit_idx) -> ystdlib::error_handling::Result<bool> {
        visited_indices.push_back(bit_idx);
        return false;
    };
    REQUIRE_FALSE(view.visit_unset_bits(visitor).has_error());

    REQUIRE(32 == visited_indices.size());
    for (size_t i{}; i < visited_indices.size(); ++i) {
        REQUIRE((64 + i) == visited_indices[i]);
    }
    REQUIRE(std::numeric_limits<uint64_t>::max() == storage[0]);
    REQUIRE(0 == storage[1]);
}

TEST_CASE("BitmapView visit_unset_bits forwards visitor errors", "[clp_s][filter]") {
    constexpr size_t cNumBits{8};
    std::array<uint8_t, 1> storage{};

    auto result = clp_s::filter::BitmapView<uint8_t>::create(storage, cNumBits);
    REQUIRE_FALSE(result.has_error());
    auto view = result.value();

    auto visitor
            = [](size_t) -> ystdlib::error_handling::Result<bool> { return std::errc::io_error; };
    auto const visit_result = view.visit_unset_bits(visitor);
    REQUIRE(visit_result.has_error());
    REQUIRE(std::errc::io_error == visit_result.error());
}

TEMPLATE_TEST_CASE(
        "BitmapView whole-bitmap operations across component and block boundaries",
        "[clp_s][filter]",
        uint8_t,
        uint16_t,
        uint32_t,
        uint64_t
) {
    constexpr size_t cNumBitsPerComponent{sizeof(TestType) * 8};
    // Mirrors the 64-byte block size `BitmapView` uses in `are_all_bits_set` and
    // `are_all_bits_unset`, so that the generated sizes below reach both the block loop and the
    // remainder loop in those methods.
    constexpr size_t cNumBitsPerBlock{64 * 8};
    constexpr TestType cAllBitsSet{std::numeric_limits<TestType>::max()};
    using BitmapView = clp_s::filter::BitmapView<TestType>;

    auto const num_bits{GENERATE_COPY(
            // A single, partial component.
            size_t{3},
            // A full component followed by a partial component.
            cNumBitsPerComponent + 3,
            // Exactly one block's worth of components, too few to use the block loop.
            cNumBitsPerBlock,
            // One block followed by a partial component.
            cNumBitsPerBlock + 3,
            // Two blocks, two remainder components, and a partial component.
            (2 * cNumBitsPerBlock) + (2 * cNumBitsPerComponent) + 3
    )};
    CAPTURE(num_bits);

    auto const num_components{(num_bits + cNumBitsPerComponent - 1) / cNumBitsPerComponent};
    auto const last_component_idx{num_components - 1};
    auto const num_valid_bits_in_last_component{
            num_bits - (last_component_idx * cNumBitsPerComponent)
    };
    auto const last_component_valid_bits_mask{
            cNumBitsPerComponent == num_valid_bits_in_last_component
                    ? cAllBitsSet
                    : static_cast<TestType>((TestType{1} << num_valid_bits_in_last_component) - 1)
    };

    std::vector<TestType> storage(num_components);
    auto result{BitmapView::create(storage, num_bits)};
    REQUIRE_FALSE(result.has_error());
    auto view{result.value()};

    auto const require_components
            = [&](TestType expected_component, TestType expected_last_component) -> void {
        for (size_t component_idx{}; component_idx < last_component_idx; ++component_idx) {
            CAPTURE(component_idx);
            REQUIRE(expected_component == storage[component_idx]);
        }
        REQUIRE(expected_last_component == storage[last_component_idx]);
    };

    SECTION("set_all_bits(false) unsets every bit and leaves padding zero") {
        view.set_all_bits(true);
        view.set_all_bits(false);

        REQUIRE(view.are_all_bits_unset());
        REQUIRE_FALSE(view.are_all_bits_set());
        require_components(TestType{}, TestType{});
    }

    SECTION("set_all_bits(true) sets every valid bit and leaves padding zero") {
        view.set_all_bits(true);

        REQUIRE(view.are_all_bits_set());
        REQUIRE_FALSE(view.are_all_bits_unset());
        require_components(cAllBitsSet, last_component_valid_bits_mask);
    }

    SECTION("are_all_bits_set is false when any single component has an unset bit") {
        view.set_all_bits(true);
        for (size_t component_idx{}; component_idx < num_components; ++component_idx) {
            CAPTURE(component_idx);
            auto const bit_idx{std::min(num_bits, (component_idx + 1) * cNumBitsPerComponent) - 1};
            REQUIRE_FALSE(view.set_bit(bit_idx, false).has_error());
            REQUIRE_FALSE(view.are_all_bits_set());
            REQUIRE_FALSE(view.set_bit(bit_idx, true).has_error());
        }
        REQUIRE(view.are_all_bits_set());
    }

    SECTION("are_all_bits_unset is false when any single component has a set bit") {
        view.set_all_bits(false);
        for (size_t component_idx{}; component_idx < num_components; ++component_idx) {
            CAPTURE(component_idx);
            auto const bit_idx{std::min(num_bits, (component_idx + 1) * cNumBitsPerComponent) - 1};
            REQUIRE_FALSE(view.set_bit(bit_idx, true).has_error());
            REQUIRE_FALSE(view.are_all_bits_unset());
            REQUIRE_FALSE(view.set_bit(bit_idx, false).has_error());
        }
        REQUIRE(view.are_all_bits_unset());
    }

    SECTION("invert flips only the valid bits and leaves padding zero") {
        auto const last_bit_mask{
                static_cast<TestType>(TestType{1} << ((num_bits - 1) % cNumBitsPerComponent))
        };

        view.set_all_bits(true);
        REQUIRE_FALSE(view.set_bit(num_bits - 1, false).has_error());
        require_components(
                cAllBitsSet,
                static_cast<TestType>(last_component_valid_bits_mask & ~last_bit_mask)
        );

        view.invert();

        require_components(TestType{}, last_bit_mask);
        REQUIRE_FALSE(view.are_all_bits_set());
        REQUIRE_FALSE(view.are_all_bits_unset());
        auto const last_bit_result{view.test_bit(num_bits - 1)};
        REQUIRE_FALSE(last_bit_result.has_error());
        REQUIRE(last_bit_result.value());

        view.invert();

        require_components(
                cAllBitsSet,
                static_cast<TestType>(last_component_valid_bits_mask & ~last_bit_mask)
        );
    }
}

TEMPLATE_TEST_CASE(
        "BitmapView bitwise_and and bitwise_or operate component-wise",
        "[clp_s][filter]",
        uint8_t,
        uint16_t,
        uint32_t,
        uint64_t
) {
    constexpr size_t cNumBitsPerComponent{sizeof(TestType) * 8};
    constexpr size_t cNumBits{cNumBitsPerComponent + 3};
    using BitmapView = clp_s::filter::BitmapView<TestType>;

    std::vector<size_t> const lhs_positions{1, 2, cNumBitsPerComponent, cNumBits - 1};
    std::vector<size_t> const rhs_positions{2, 3, cNumBitsPerComponent + 1, cNumBits - 1};

    auto const is_in = [](std::vector<size_t> const& positions, size_t bit_idx) {
        return positions.end() != std::find(positions.begin(), positions.end(), bit_idx);
    };

    SECTION("bitwise_and intersects the two bitmaps") {
        std::array<TestType, 2> lhs_storage{};
        std::array<TestType, 2> rhs_storage{};
        set_bits_in_bitmap(lhs_positions, lhs_storage);
        set_bits_in_bitmap(rhs_positions, rhs_storage);

        auto lhs_result{BitmapView::create(lhs_storage, cNumBits)};
        auto rhs_result{BitmapView::create(rhs_storage, cNumBits)};
        REQUIRE_FALSE(lhs_result.has_error());
        REQUIRE_FALSE(rhs_result.has_error());
        auto lhs{lhs_result.value()};
        auto const& rhs{rhs_result.value()};

        REQUIRE_FALSE(lhs.bitwise_and(rhs).has_error());

        std::vector<size_t> const expected{2, cNumBits - 1};
        for (size_t i{}; i < cNumBits; ++i) {
            auto const bit_result{lhs.test_bit(i)};
            REQUIRE_FALSE(bit_result.has_error());
            REQUIRE(is_in(expected, i) == bit_result.value());
        }
    }

    SECTION("bitwise_or unions the two bitmaps") {
        std::array<TestType, 2> lhs_storage{};
        std::array<TestType, 2> rhs_storage{};
        set_bits_in_bitmap(lhs_positions, lhs_storage);
        set_bits_in_bitmap(rhs_positions, rhs_storage);

        auto lhs_result{BitmapView::create(lhs_storage, cNumBits)};
        auto rhs_result{BitmapView::create(rhs_storage, cNumBits)};
        REQUIRE_FALSE(lhs_result.has_error());
        REQUIRE_FALSE(rhs_result.has_error());
        auto lhs{lhs_result.value()};
        auto const& rhs{rhs_result.value()};

        REQUIRE_FALSE(lhs.bitwise_or(rhs).has_error());

        std::vector<size_t> const
                expected{1, 2, 3, cNumBitsPerComponent, cNumBitsPerComponent + 1, cNumBits - 1};
        for (size_t i{}; i < cNumBits; ++i) {
            auto const bit_result{lhs.test_bit(i)};
            REQUIRE_FALSE(bit_result.has_error());
            REQUIRE(is_in(expected, i) == bit_result.value());
        }
    }

    SECTION("bitwise_and and bitwise_or are correct when both views share storage") {
        std::array<TestType, 2> shared_storage{};
        set_bits_in_bitmap(lhs_positions, shared_storage);

        auto lhs_result{BitmapView::create(shared_storage, cNumBits)};
        auto rhs_result{BitmapView::create(shared_storage, cNumBits)};
        REQUIRE_FALSE(lhs_result.has_error());
        REQUIRE_FALSE(rhs_result.has_error());
        auto lhs{lhs_result.value()};
        auto const& rhs{rhs_result.value()};

        REQUIRE_FALSE(lhs.bitwise_and(rhs).has_error());
        for (size_t i{}; i < cNumBits; ++i) {
            auto const bit_result{lhs.test_bit(i)};
            REQUIRE_FALSE(bit_result.has_error());
            REQUIRE(is_in(lhs_positions, i) == bit_result.value());
        }

        REQUIRE_FALSE(lhs.bitwise_or(rhs).has_error());
        for (size_t i{}; i < cNumBits; ++i) {
            auto const bit_result{lhs.test_bit(i)};
            REQUIRE_FALSE(bit_result.has_error());
            REQUIRE(is_in(lhs_positions, i) == bit_result.value());
        }
    }
}

TEST_CASE("BitmapView bitwise operations reject mismatched bit counts", "[clp_s][filter]") {
    constexpr size_t cNumBits{96};
    constexpr size_t cMismatchedNumBits{95};
    std::array<uint64_t, 2> lhs_storage{};
    std::array<uint64_t, 2> rhs_storage{};

    auto lhs_result{clp_s::filter::BitmapView<uint64_t>::create(lhs_storage, cNumBits)};
    auto rhs_result{clp_s::filter::BitmapView<uint64_t>::create(rhs_storage, cMismatchedNumBits)};
    REQUIRE_FALSE(lhs_result.has_error());
    REQUIRE_FALSE(rhs_result.has_error());
    auto lhs{lhs_result.value()};
    auto const& rhs{rhs_result.value()};

    auto const and_result{lhs.bitwise_and(rhs)};
    REQUIRE(and_result.has_error());
    REQUIRE(std::errc::invalid_argument == and_result.error());

    auto const or_result{lhs.bitwise_or(rhs)};
    REQUIRE(or_result.has_error());
    REQUIRE(std::errc::invalid_argument == or_result.error());
}
