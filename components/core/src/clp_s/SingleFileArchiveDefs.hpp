#ifndef CLP_S_ARCHIVEDEFS_HPP
#define CLP_S_ARCHIVEDEFS_HPP

#include <array>
#include <cstdint>
#include <cstring>
#include <string>
#include <tuple>
#include <vector>

#include <clp_s/Defs.hpp>

#include "msgpack.hpp"

MSGPACK_ADD_ENUM(clp_s::ClpFlavour);

namespace clp_s {
/**
 * A packed archive version, composed of a major (8 bits), minor (8 bits), and patch (16 bits)
 * version. Use `make_archive_version` to construct, `decompose_archive_version` to unpack.
 */
using ArchiveVersion = uint32_t;

/**
 * @param major_version
 * @param minor_version
 * @param patch_version
 * @return The archive version, composed of a major, minor, and patch version.
 */
constexpr auto
make_archive_version(uint8_t major_version, uint8_t minor_version, uint16_t patch_version)
        -> ArchiveVersion {
    constexpr uint32_t cMajorVersionOffset{24U};
    constexpr uint32_t cMinorVersionOffset{16U};
    return (static_cast<uint32_t>(major_version) << cMajorVersionOffset)
           | (static_cast<uint32_t>(minor_version) << cMinorVersionOffset)
           | static_cast<uint32_t>(patch_version);
}

/**
 * @param archive_version
 * @return A tuple containing the major, minor, and patch version for an archive.
 */
constexpr auto decompose_archive_version(ArchiveVersion archive_version)
        -> std::tuple<uint8_t, uint8_t, uint16_t> {
    constexpr uint32_t cMajorVersionOffset{24U};
    constexpr uint32_t cMinorVersionOffset{16U};
    auto const major_version{static_cast<uint8_t>(archive_version >> cMajorVersionOffset)};
    auto const minor_version{static_cast<uint8_t>(archive_version >> cMinorVersionOffset)};
    auto const patch_version{static_cast<uint16_t>(archive_version)};
    return std::make_tuple(major_version, minor_version, patch_version);
}

// define the version
constexpr uint8_t cArchiveMajorVersion{0};
constexpr uint8_t cArchiveMinorVersion{8};
constexpr uint16_t cArchivePatchVersion{0};
constexpr ArchiveVersion cArchiveVersion{
        make_archive_version(cArchiveMajorVersion, cArchiveMinorVersion, cArchivePatchVersion)
};

// Format version markers for backwards compatibility.
constexpr ArchiveVersion cDeprecatedDateStringFormat{make_archive_version(0, 5, 0)};
constexpr ArchiveVersion cMptNodeCount{make_archive_version(0, 6, 0)};

// define the magic number
constexpr std::array<uint8_t, 4> cStructuredSFAMagicNumber{0xFD, 0x2F, 0xC5, 0x30};

struct ArchiveHeader {
    ArchiveHeader() = default;

    ArchiveHeader(
            ArchiveVersion version,
            uint64_t uncompressed_size,
            uint64_t compressed_size,
            uint32_t metadata_section_size,
            uint16_t compression_type
    )
            : version{version},
              uncompressed_size{uncompressed_size},
              compressed_size{compressed_size},
              metadata_section_size{metadata_section_size},
              compression_type{compression_type} {
        std::memcpy(
                &magic_number,
                cStructuredSFAMagicNumber.data(),
                cStructuredSFAMagicNumber.size()
        );
    }

    /**
     * @return Whether this archive can contain columns with the deprecated DateString timestamp
     * format.
     */
    [[nodiscard]] auto has_deprecated_timestamp_format() const -> bool {
        return version < cDeprecatedDateStringFormat;
    }

    /**
     * @return Whether this archive contains the MPT node `count` field.
     */
    [[nodiscard]] auto mpt_has_node_count() const -> bool { return version >= cMptNodeCount; }

    uint8_t magic_number[4]{};
    ArchiveVersion version{};
    uint64_t uncompressed_size{};
    uint64_t compressed_size{};
    uint64_t reserved_padding[4]{};
    uint32_t metadata_section_size{};
    uint16_t compression_type{};
    uint16_t padding{};
};

enum class ArchiveCompressionType : uint16_t {
    Zstd = 0,
};

/**
 * The encoding of a frame in a separate-column stream.
 */
enum class ColumnFrameEncoding : uint8_t {
    // The frame is encoded with the archive-level compression type specified by
    // `ArchiveHeader::compression_type`.
    ArchiveDefault = 0,
    // Other values are reserved for future per-frame encodings, such as pass-through.
};

enum struct ArchiveMetadataPacketType : uint8_t {
    ArchiveInfo = 0,
    ArchiveFileInfo = 1,
    TimestampDictionary = 2,
    RangeIndex = 3
};

struct ArchiveInfoPacket {
    uint64_t num_segments{};
    // Archives written before this field existed omit it, leaving the `Clps` default.
    ClpFlavour flavour{ClpFlavour::Clps};

    MSGPACK_DEFINE_MAP(num_segments, flavour);
};

struct ArchiveFileInfo {
    std::string n;  // name
    uint64_t o;  // offset

    MSGPACK_DEFINE_MAP(n, o);
};

struct ArchiveFileInfoPacket {
    std::vector<ArchiveFileInfo> files;

    MSGPACK_DEFINE_MAP(files);
};
}  // namespace clp_s

#endif  // CLP_S_ARCHIVEDEFS_HPP
