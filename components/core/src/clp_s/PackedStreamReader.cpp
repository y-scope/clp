#include "PackedStreamReader.hpp"

#include <cstddef>
#include <cstdint>
#include <limits>
#include <memory>
#include <optional>
#include <system_error>
#include <utility>
#include <vector>

#include <ystdlib/error_handling/Result.hpp>

#include <clp_s/SingleFileArchiveDefs.hpp>

#include "../clp/BoundedReader.hpp"
#include "../clp/ErrorCode.hpp"
#include "archive_constants.hpp"
#include "ArchiveReaderAdaptor.hpp"
#include "ErrorCode.hpp"
#include "ReaderUtils.hpp"
#include "TraceableException.hpp"

namespace clp_s {
auto PackedStreamReader::read_metadata(ZstdDecompressor& decompressor)
        -> ystdlib::error_handling::Result<void> {
    switch (m_state) {
        case PackedStreamReaderState::Uninitialized:
            m_state = PackedStreamReaderState::MetadataRead;
            break;
        default:
            throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }

    uint64_t num_streams_u64{0};
    if (auto const error{decompressor.try_read_numeric_value(num_streams_u64)};
        ErrorCodeSuccess != error)
    {
        throw OperationFailed(error, __FILENAME__, __LINE__);
    }

    auto const num_streams{
            YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(num_streams_u64))
    };
    m_stream_metadata.reserve(num_streams);

    for (size_t i{0}; i < num_streams; ++i) {
        uint64_t file_offset_u64{0};
        uint64_t uncompressed_size_u64{0};

        if (auto const error{decompressor.try_read_numeric_value(file_offset_u64)};
            ErrorCodeSuccess != error)
        {
            throw OperationFailed(error, __FILENAME__, __LINE__);
        }

        if (auto const error{decompressor.try_read_numeric_value(uncompressed_size_u64)};
            ErrorCodeSuccess != error)
        {
            throw OperationFailed(error, __FILENAME__, __LINE__);
        }

        auto const file_offset{
                YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(file_offset_u64))
        };
        auto const uncompressed_size{YSTDLIB_ERROR_HANDLING_TRYX(
                ReaderUtils::try_uint64_to_size_t(uncompressed_size_u64)
        )};
        m_stream_metadata.emplace_back(file_offset, uncompressed_size);
    }

    uint64_t num_separate_streams_u64{0};
    if (auto const error{decompressor.try_read_numeric_value(num_separate_streams_u64)};
        ErrorCodeSuccess != error)
    {
        throw OperationFailed(error, __FILENAME__, __LINE__);
    }
    auto const num_separate_streams{
            YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(num_separate_streams_u64))
    };
    std::optional<size_t> optional_prev_stream_id;
    for (size_t i{0}; i < num_separate_streams; ++i) {
        uint64_t stream_id_u64{0};
        uint64_t num_frames_u64{0};
        if (auto const error{decompressor.try_read_numeric_value(stream_id_u64)};
            ErrorCodeSuccess != error)
        {
            throw OperationFailed(error, __FILENAME__, __LINE__);
        }
        if (auto const error{decompressor.try_read_numeric_value(num_frames_u64)};
            ErrorCodeSuccess != error)
        {
            throw OperationFailed(error, __FILENAME__, __LINE__);
        }
        auto const stream_id{
                YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(stream_id_u64))
        };
        auto const num_frames{
                YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(num_frames_u64))
        };
        if (stream_id >= num_streams) {
            return std::errc::illegal_byte_sequence;
        }
        if (optional_prev_stream_id.has_value() && stream_id <= *optional_prev_stream_id) {
            return std::errc::illegal_byte_sequence;
        }

        // NOTE: `num_frames` is untrusted, so it isn't used to reserve capacity.
        std::vector<ColumnFrameEncoding> encodings;
        for (size_t frame_idx{0}; frame_idx < num_frames; ++frame_idx) {
            uint8_t encoding_u8{0};
            if (auto const error{decompressor.try_read_numeric_value(encoding_u8)};
                ErrorCodeSuccess != error)
            {
                throw OperationFailed(error, __FILENAME__, __LINE__);
            }
            auto const encoding{static_cast<ColumnFrameEncoding>(encoding_u8)};
            if (ColumnFrameEncoding::ArchiveDefault != encoding) {
                return std::errc::not_supported;
            }
            encodings.push_back(encoding);
        }

        std::vector<ColumnFrameMetadata> frames;
        size_t total_inflated_size{0};
        size_t total_stored_size{0};
        for (size_t frame_idx{0}; frame_idx < num_frames; ++frame_idx) {
            uint64_t inflated_size_u64{0};
            uint64_t stored_size_u64{0};
            if (auto const error{decompressor.try_read_numeric_value(inflated_size_u64)};
                ErrorCodeSuccess != error)
            {
                throw OperationFailed(error, __FILENAME__, __LINE__);
            }
            if (auto const error{decompressor.try_read_numeric_value(stored_size_u64)};
                ErrorCodeSuccess != error)
            {
                throw OperationFailed(error, __FILENAME__, __LINE__);
            }
            auto const inflated_size{YSTDLIB_ERROR_HANDLING_TRYX(
                    ReaderUtils::try_uint64_to_size_t(inflated_size_u64)
            )};
            auto const stored_size{
                    YSTDLIB_ERROR_HANDLING_TRYX(ReaderUtils::try_uint64_to_size_t(stored_size_u64))
            };
            if ((0 == inflated_size) != (0 == stored_size)) {
                return std::errc::illegal_byte_sequence;
            }
            if (inflated_size > std::numeric_limits<size_t>::max() - total_inflated_size
                || stored_size > std::numeric_limits<size_t>::max() - total_stored_size)
            {
                return std::errc::illegal_byte_sequence;
            }
            total_inflated_size += inflated_size;
            total_stored_size += stored_size;
            frames.emplace_back(encodings[frame_idx], inflated_size, stored_size);
        }

        auto const& stream{m_stream_metadata[stream_id]};
        if (total_inflated_size != stream.uncompressed_size) {
            return std::errc::illegal_byte_sequence;
        }
        // The stored extent is only implied for streams followed by another stream.
        if (stream_id + 1 < num_streams) {
            auto const next_file_offset{m_stream_metadata[stream_id + 1].file_offset};
            if (next_file_offset < stream.file_offset
                || total_stored_size != next_file_offset - stream.file_offset)
            {
                return std::errc::illegal_byte_sequence;
            }
        }

        m_separate_column_stream_frames.emplace(stream_id, std::move(frames));
        optional_prev_stream_id = stream_id;
    }
    return ystdlib::error_handling::success();
}

void PackedStreamReader::open_packed_streams(std::shared_ptr<ArchiveReaderAdaptor> adaptor) {
    switch (m_state) {
        case PackedStreamReaderState::MetadataRead:
            m_state = PackedStreamReaderState::PackedStreamsOpened;
            break;
        case PackedStreamReaderState::Uninitialized:
        default:
            throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }
    m_adaptor = adaptor;
    m_packed_stream_reader = m_adaptor->checkout_reader_for_section(constants::cArchiveTablesFile);
    if (auto rc = m_packed_stream_reader->try_get_pos(m_begin_offset);
        clp::ErrorCode::ErrorCode_Success != rc)
    {
        throw OperationFailed(static_cast<ErrorCode>(rc), __FILENAME__, __LINE__);
    }
}

void PackedStreamReader::close() {
    bool needs_checkin{false};
    switch (m_state) {
        case PackedStreamReaderState::PackedStreamsOpened:
        case PackedStreamReaderState::ReadingPackedStreams:
            needs_checkin = true;
            break;
        default:
            needs_checkin = false;
            break;
    }
    if (needs_checkin) {
        m_adaptor->checkin_reader_for_section(constants::cArchiveTablesFile);
    }
    m_adaptor.reset();
    m_prev_stream_id = 0ULL;
    m_begin_offset = 0ULL;
    m_stream_metadata.clear();
    m_separate_column_stream_frames.clear();
    m_state = PackedStreamReaderState::Uninitialized;
}

void PackedStreamReader::advance_to_stream(size_t stream_id) {
    if (stream_id >= m_stream_metadata.size()) {
        throw OperationFailed(ErrorCodeCorrupt, __FILENAME__, __LINE__);
    }

    switch (m_state) {
        case PackedStreamReaderState::PackedStreamsOpened:
            m_state = PackedStreamReaderState::ReadingPackedStreams;
            break;
        case PackedStreamReaderState::ReadingPackedStreams:
            if (m_prev_stream_id >= stream_id) {
                throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
            }
            break;
        default:
            throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }
    m_prev_stream_id = stream_id;
}

void
PackedStreamReader::read_stream(size_t stream_id, std::shared_ptr<char[]>& buf, size_t& buf_size) {
    constexpr size_t cDecompressorFileReadBufferCapacity = 64 * 1024;  // 64 KiB
    advance_to_stream(stream_id);

    auto& [file_offset, uncompressed_size] = m_stream_metadata[stream_id];
    size_t adjusted_file_offset = m_begin_offset + file_offset;
    if (auto error = m_packed_stream_reader->try_seek_from_begin(adjusted_file_offset);
        clp::ErrorCode::ErrorCode_Success != error)
    {
        throw OperationFailed(static_cast<ErrorCode>(error), __FILENAME__, __LINE__);
    }

    auto const end_pos_result{
            ReaderUtils::try_uint64_to_size_t(m_adaptor->get_header().compressed_size)
    };
    if (end_pos_result.has_error()) {
        throw OperationFailed(ErrorCodeOutOfBounds, __FILENAME__, __LINE__);
    }
    size_t end_pos{end_pos_result.value()};

    if ((stream_id + 1) < m_stream_metadata.size()) {
        end_pos = m_begin_offset + m_stream_metadata[stream_id + 1].file_offset;
    }
    clp::BoundedReader bounded_reader{m_packed_stream_reader.get(), end_pos};

    m_packed_stream_decompressor.open(bounded_reader, cDecompressorFileReadBufferCapacity);
    if (buf_size < uncompressed_size) {
        // make_unique_for_overwrite avoids zero-filling a buffer that is about to be overwritten.
        buf = std::make_unique_for_overwrite<char[]>(uncompressed_size);
        buf_size = uncompressed_size;
    }
    if (auto error
        = m_packed_stream_decompressor.try_read_exact_length(buf.get(), uncompressed_size);
        ErrorCodeSuccess != error)
    {
        throw OperationFailed(error, __FILENAME__, __LINE__);
    }
    m_packed_stream_decompressor.close_for_reuse();
}

auto PackedStreamReader::read_separate_column_stream(
        size_t stream_id,
        std::shared_ptr<char[]>& buf,
        size_t& buf_size
) -> void {
    advance_to_stream(stream_id);

    auto const frames_it{m_separate_column_stream_frames.find(stream_id)};
    if (m_separate_column_stream_frames.end() == frames_it) {
        throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }

    size_t total_stored_size{0};
    for (auto const& frame : frames_it->second) {
        total_stored_size += frame.stored_size;
    }

    auto const file_offset{m_stream_metadata[stream_id].file_offset};
    if (auto error = m_packed_stream_reader->try_seek_from_begin(m_begin_offset + file_offset);
        clp::ErrorCode::ErrorCode_Success != error)
    {
        throw OperationFailed(static_cast<ErrorCode>(error), __FILENAME__, __LINE__);
    }

    if (buf_size < total_stored_size) {
        buf = std::make_unique_for_overwrite<char[]>(total_stored_size);
        buf_size = total_stored_size;
    }
    if (0 == total_stored_size) {
        return;
    }
    if (auto const error{
                m_packed_stream_reader->try_read_exact_length(buf.get(), total_stored_size)
        };
        clp::ErrorCode::ErrorCode_Success != error)
    {
        throw OperationFailed(static_cast<ErrorCode>(error), __FILENAME__, __LINE__);
    }
}
}  // namespace clp_s
