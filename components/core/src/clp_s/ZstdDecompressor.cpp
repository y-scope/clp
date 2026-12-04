// Code from CLP

#include "ZstdDecompressor.hpp"

#include <algorithm>
#include <utility>

#include <spdlog/spdlog.h>

namespace clp_s {
ZstdDecompressor::ZstdDecompressor()
        : Decompressor(CompressorType::ZSTD),
          m_input_type(InputType::NotInitialized),
          m_decompression_stream(nullptr),
          m_file_reader(nullptr),
          m_reader(nullptr),
          m_file_reader_initial_pos(0),
          m_file_read_buffer_length(0),
          m_file_read_buffer_capacity(0),
          m_decompressed_stream_pos(0),
          m_unused_decompressed_stream_block_size(0) {
    m_decompression_stream = ZSTD_createDStream();
    if (nullptr == m_decompression_stream) {
        SPDLOG_ERROR("ZstdDecompressor: ZSTD_createDStream() error");
        throw OperationFailed(ErrorCodeFailure, __FILENAME__, __LINE__);
    }

    // Create block to hold unused decompressed data
    m_unused_decompressed_stream_block_size = ZSTD_DStreamOutSize();
    m_unused_decompressed_stream_block_buffer
            = std::make_unique<char[]>(m_unused_decompressed_stream_block_size);
}

ZstdDecompressor::~ZstdDecompressor() {
    ZSTD_freeDStream(m_decompression_stream);
}

ErrorCode
ZstdDecompressor::try_read(char const* buf, size_t num_bytes_to_read, size_t& num_bytes_read) {
    if (InputType::NotInitialized == m_input_type) {
        throw OperationFailed(ErrorCodeNotInit, __FILENAME__, __LINE__);
    }
    if (nullptr == buf) {
        throw OperationFailed(ErrorCodeBadParam, __FILENAME__, __LINE__);
    }

    auto error_code{ErrorCodeSuccess};
    ZSTD_outBuffer decompressed_stream_block = {(void*)buf, num_bytes_to_read, 0};
    while (decompressed_stream_block.pos < num_bytes_to_read) {
        if (m_compressed_stream_block.pos == m_compressed_stream_block.size
            && false == m_zstd_frame_might_have_more_data)
        {
            switch (m_input_type) {
                case InputType::CompressedDataBuf:
                case InputType::MemoryMappedCompressedFile:
                    error_code = ErrorCodeEndOfFile;
                    break;
                case InputType::File:
                    error_code = m_file_reader->try_read(
                            m_file_read_buffer.get(),
                            m_file_read_buffer_capacity,
                            m_file_read_buffer_length
                    );
                    break;
                case InputType::ClpReader: {
                    auto const reader_error{m_reader->try_read(
                            m_file_read_buffer.get(),
                            m_file_read_buffer_capacity,
                            m_file_read_buffer_length
                    )};
                    if (clp::ErrorCode_EndOfFile == reader_error) {
                        error_code = ErrorCodeEndOfFile;
                    } else if (clp::ErrorCode_Success != reader_error) {
                        // TODO: attempt to translate clp error codes
                        error_code = ErrorCodeFailure;
                    }
                    break;
                }
                default:
                    throw OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
            }
            if (ErrorCodeSuccess != error_code) {
                break;
            }
            m_compressed_stream_block.pos = 0;
            m_compressed_stream_block.size = m_file_read_buffer_length;
        }

        auto const previous_pos{decompressed_stream_block.pos};
        auto const result{ZSTD_decompressStream(
                m_decompression_stream,
                &decompressed_stream_block,
                &m_compressed_stream_block
        )};
        if (ZSTD_isError(result)) {
            SPDLOG_ERROR(
                    "ZstdDecompressor: ZSTD_decompressStream() error: {}",
                    ZSTD_getErrorName(result)
            );
            error_code = ErrorCodeFailure;
            break;
        }
        m_zstd_frame_might_have_more_data
                = 0 != result && decompressed_stream_block.pos != previous_pos;
    }

    num_bytes_read = decompressed_stream_block.pos;
    m_decompressed_stream_pos += num_bytes_read;
    if (ErrorCodeEndOfFile == error_code && num_bytes_read > 0) {
        return ErrorCodeSuccess;
    }
    return error_code;
}

ErrorCode ZstdDecompressor::try_read_string(size_t str_length, std::string& str) {
    str.resize(str_length);

    return try_read_exact_length(&str[0], str_length);
}

ErrorCode ZstdDecompressor::try_read_exact_length(char* buf, size_t num_bytes) {
    size_t num_bytes_read;
    auto error_code = try_read(buf, num_bytes, num_bytes_read);
    if (ErrorCodeSuccess != error_code) {
        return error_code;
    }
    if (num_bytes_read < num_bytes) {
        return ErrorCodeTruncated;
    }

    return ErrorCodeSuccess;
}

void ZstdDecompressor::open(char const* compressed_data_buf, size_t compressed_data_buf_size) {
    if (InputType::NotInitialized != m_input_type) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }
    m_input_type = InputType::CompressedDataBuf;

    m_compressed_stream_block = {compressed_data_buf, compressed_data_buf_size, 0};

    reset_stream();
}

void ZstdDecompressor::open(FileReader& file_reader, size_t file_read_buffer_capacity) {
    if (InputType::NotInitialized != m_input_type) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }
    m_input_type = InputType::File;

    m_file_reader = &file_reader;
    m_file_reader_initial_pos = m_file_reader->get_pos();

    // Avoid reallocating the internal buffer if this instance is being re-used with an
    // unchanged buffer size.
    if (file_read_buffer_capacity != m_file_read_buffer_capacity) {
        m_file_read_buffer_capacity = file_read_buffer_capacity;
        m_file_read_buffer = std::make_unique<char[]>(m_file_read_buffer_capacity);
    }
    m_file_read_buffer_length = 0;

    m_compressed_stream_block = {m_file_read_buffer.get(), m_file_read_buffer_length, 0};

    reset_stream();
}

void ZstdDecompressor::open(clp::ReaderInterface& reader, size_t file_read_buffer_capacity) {
    if (InputType::NotInitialized != m_input_type) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }
    m_input_type = InputType::ClpReader;

    m_reader = &reader;
    m_file_reader_initial_pos = m_reader->get_pos();

    // Avoid reallocating the internal buffer if this instance is being re-used with an
    // unchanged buffer size.
    if (file_read_buffer_capacity != m_file_read_buffer_capacity) {
        m_file_read_buffer_capacity = file_read_buffer_capacity;
        m_file_read_buffer = std::make_unique<char[]>(m_file_read_buffer_capacity);
    }
    m_file_read_buffer_length = 0;

    m_compressed_stream_block = {m_file_read_buffer.get(), m_file_read_buffer_length, 0};

    reset_stream();
}

void ZstdDecompressor::close() {
    switch (m_input_type) {
        case InputType::MemoryMappedCompressedFile:
            m_memory_mapped_file.reset();
            break;
        case InputType::File:
        case InputType::ClpReader:
            m_file_read_buffer.reset();
            m_file_read_buffer_capacity = 0;
            m_file_read_buffer_length = 0;
            m_file_reader = nullptr;
            m_reader = nullptr;
            break;
        case InputType::CompressedDataBuf:
        case InputType::NotInitialized:
            // Do nothing
            break;
        default:
            throw OperationFailed(ErrorCodeUnsupported, __FILENAME__, __LINE__);
    }
    m_input_type = InputType::NotInitialized;
}

void ZstdDecompressor::close_for_reuse() {
    if (false == (InputType::File == m_input_type || InputType::ClpReader == m_input_type)) {
        close();
        return;
    }
    m_file_read_buffer_length = 0;
    m_file_reader = nullptr;
    m_reader = nullptr;
    m_input_type = InputType::NotInitialized;
}

ErrorCode ZstdDecompressor::open(std::string const& compressed_file_path) {
    if (InputType::NotInitialized != m_input_type) {
        throw OperationFailed(ErrorCodeNotReady, __FILENAME__, __LINE__);
    }
    m_input_type = InputType::MemoryMappedCompressedFile;

    // Create read-only memory mapping for compressed_file_path
    auto result{clp::ReadOnlyMemoryMappedFile::create(compressed_file_path)};
    if (result.has_error()) {
        auto const error{result.error()};
        SPDLOG_ERROR(
                "ZstdDecompressor: Unable to memory map the compressed file with path: {}. Error: "
                "{} - {}",
                compressed_file_path.c_str(),
                error.category().name(),
                error.message()
        );
        return ErrorCodeFailure;
    }
    m_memory_mapped_file.emplace(std::move(result.value()));

    // Configure input stream
    auto const file_view{m_memory_mapped_file.value().get_view()};
    m_compressed_stream_block = {file_view.data(), file_view.size(), 0};

    reset_stream();

    return ErrorCodeSuccess;
}

void ZstdDecompressor::reset_stream() {
    if (InputType::File == m_input_type) {
        if (auto rc = m_file_reader->try_seek_from_begin(m_file_reader_initial_pos);
            ErrorCodeSuccess != rc && ErrorCodeEndOfFile != rc)
        {
            throw OperationFailed(rc, __FILENAME__, __LINE__);
        }
        m_file_read_buffer_length = 0;
        m_compressed_stream_block.size = m_file_read_buffer_length;
    } else if (InputType::ClpReader == m_input_type) {
        auto rc = m_reader->try_seek_from_begin(m_file_reader_initial_pos);
        m_file_read_buffer_length = 0;
        m_compressed_stream_block.size = m_file_read_buffer_length;
        if (false
            == (clp::ErrorCode::ErrorCode_Success == rc
                || clp::ErrorCode::ErrorCode_EndOfFile == rc))
        {
            throw OperationFailed(static_cast<ErrorCode>(rc), __FILENAME__, __LINE__);
        }
    }

    ZSTD_initDStream(m_decompression_stream);
    m_zstd_frame_might_have_more_data = false;
    m_decompressed_stream_pos = 0;

    m_compressed_stream_block.pos = 0;
}
}  // namespace clp_s
