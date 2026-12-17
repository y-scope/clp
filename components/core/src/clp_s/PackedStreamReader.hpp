#ifndef CLP_S_PACKEDSTREAMREADER_HPP
#define CLP_S_PACKEDSTREAMREADER_HPP

#include <cstddef>
#include <map>
#include <memory>
#include <string>
#include <vector>

#include <ystdlib/error_handling/Result.hpp>

#include <clp_s/SingleFileArchiveDefs.hpp>

#include "../clp/ReaderInterface.hpp"
#include "ArchiveReaderAdaptor.hpp"
#include "TraceableException.hpp"
#include "ZstdDecompressor.hpp"

namespace clp_s {
/**
 * PackedStreamReader ensures that the tables section of an archive is read safely. Any attempt to
 * read the tables section without loading the tables metadata, and any attempt to read tables
 * section out of order will throw. As well, any incorrect usage of this class (e.g. closing without
 * opening) will throw.
 */
class PackedStreamReader {
public:
    class OperationFailed : public TraceableException {
    public:
        // Constructors
        OperationFailed(ErrorCode error_code, char const* const filename, int line_number)
                : TraceableException(error_code, filename, line_number) {}
    };

    struct PackedStreamMetadata {
        PackedStreamMetadata(size_t offset, size_t size)
                : file_offset(offset),
                  uncompressed_size(size) {}

        size_t file_offset;
        size_t uncompressed_size;
    };

    struct ColumnFrameMetadata {
        ColumnFrameMetadata(ColumnFrameEncoding encoding, size_t inflated_size, size_t stored_size)
                : encoding(encoding),
                  inflated_size(inflated_size),
                  stored_size(stored_size) {}

        ColumnFrameEncoding encoding;
        size_t inflated_size;
        size_t stored_size;
    };

    /**
     * Reads packed stream metadata, including the frame layout of separate-column streams, from
     * the provided compression stream. Must be invoked before reading packed streams.
     * @param decompressor an open ZstdDecompressor pointing to the packed stream metadata
     * @return A void result on success, or an error code indicating the failure:
     * - std::errc::illegal_byte_sequence if a frame has zero inflated or stored size, or if the
     *   separate-column stream metadata is inconsistent with the packed stream metadata.
     * - std::errc::not_supported if a frame uses an unsupported `ColumnFrameEncoding`.
     * - Forwards `ReaderUtils::try_uint64_to_size_t`'s return values on failure.
     */
    [[nodiscard]] auto read_metadata(ZstdDecompressor& decompressor)
            -> ystdlib::error_handling::Result<void>;

    /**
     * Opens a file reader for the tables section. Must be invoked before reading packed streams.
     * @param adaptor a reader adaptor for the archive
     */
    void open_packed_streams(std::shared_ptr<ArchiveReaderAdaptor> adaptor);

    /**
     * Closes the file reader for the tables section.
     */
    void close();

    /**
     * Decompresses a stream with a given stream_id and returns it. This function must be called
     * strictly in ascending stream_id order. If this function is called twice for the same stream
     * or if a stream with lower id is requested after a stream with higher id then an error is
     * thrown.
     *
     * Note: the buffer and buffer size are returned by reference. This is to support the use case
     * where the caller wants to re-use the same buffer for multiple streams to avoid allocations
     * when they already have a sufficiently large buffer. If no buffer is provided or the provided
     * buffer is too small calling read_stream will create a buffer exactly as large as the stream
     * being decompressed.
     *
     * @param stream_id
     * @param buf a shared ptr to the buffer where the stream will be read. The buffer gets resized
     * if it is too small to contain the requested stream.
     * @param buf_size the size of the underlying buffer owned by buf -- passed and updated by
     * reference
     */
    void read_stream(size_t stream_id, std::shared_ptr<char[]>& buf, size_t& buf_size);

    /**
     * Reads the compressed bytes of a separate-column stream without decompressing them. This
     * function follows the same ordering constraints as `read_stream` and may only be called for
     * a stream that stores one compression frame per column.
     *
     * Note: as with `read_stream`, the caller-provided buffer is reused and only grown when it is
     * too small to hold the stream's compressed bytes.
     *
     * @param stream_id
     * @param buf a shared ptr to the buffer where the compressed stream will be read. The buffer
     * gets resized if it is too small to contain the requested stream.
     * @param buf_size the size of the underlying buffer owned by buf -- passed and updated by
     * reference
     * @throws OperationFailed with ErrorCodeBadParam if `stream_id` is not a separate-column
     * stream.
     * @throws OperationFailed if the stream is out of range, out of order, or the packed streams
     * are not open.
     */
    auto
    read_separate_column_stream(size_t stream_id, std::shared_ptr<char[]>& buf, size_t& buf_size)
            -> void;

    [[nodiscard]] size_t get_uncompressed_stream_size(size_t stream_id) const {
        return m_stream_metadata.at(stream_id).uncompressed_size;
    }

    /**
     * Gets the per-column frame metadata of a separate-column stream.
     *
     * @param stream_id
     * @return The stream's frames, in schema column order.
     * @throws std::out_of_range if `stream_id` is not a separate-column stream.
     */
    [[nodiscard]] auto get_separate_column_stream_frames(size_t stream_id) const
            -> std::vector<ColumnFrameMetadata> const& {
        return m_separate_column_stream_frames.at(stream_id);
    }

    /**
     * Checks whether a packed stream stores one compression frame per column.
     *
     * @param stream_id
     * @return Whether the stream stores one compression frame per column.
     */
    [[nodiscard]] auto is_separate_column_stream(size_t stream_id) const -> bool {
        return m_separate_column_stream_frames.contains(stream_id);
    }

    /**
     * Gets the number of packed streams that store one compression frame per column.
     *
     * @return The number of streams that store one compression frame per column.
     */
    [[nodiscard]] auto get_num_separate_column_streams() const -> size_t {
        return m_separate_column_stream_frames.size();
    }

private:
    enum PackedStreamReaderState {
        Uninitialized,
        MetadataRead,
        PackedStreamsOpened,
        ReadingPackedStreams
    };

    std::vector<PackedStreamMetadata> m_stream_metadata;
    std::map<size_t, std::vector<ColumnFrameMetadata>> m_separate_column_stream_frames;
    std::shared_ptr<ArchiveReaderAdaptor> m_adaptor;
    std::unique_ptr<clp::ReaderInterface> m_packed_stream_reader;
    ZstdDecompressor m_packed_stream_decompressor;
    PackedStreamReaderState m_state{PackedStreamReaderState::Uninitialized};
    size_t m_begin_offset{};
    size_t m_prev_stream_id{0ULL};

    /**
     * Validates that `stream_id` may be read next and advances the reader's state accordingly.
     * @param stream_id
     * @throws OperationFailed with ErrorCodeCorrupt if `stream_id` is out of range.
     * @throws OperationFailed with ErrorCodeBadParam if `stream_id` is not strictly greater than
     * the previously read stream.
     * @throws OperationFailed with ErrorCodeNotReady if the packed streams are not open.
     */
    auto advance_to_stream(size_t stream_id) -> void;
};
}  // namespace clp_s

#endif  // CLP_S_PACKEDSTREAMREADER_HPP
