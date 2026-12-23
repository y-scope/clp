#include "CommandLineArguments.hpp"

#include <algorithm>
#include <cstdint>
#include <filesystem>
#include <iostream>
#include <optional>
#include <string_view>
#include <utility>
#include <variant>

#include <boost/program_options.hpp>
#include <fmt/format.h>
#include <spdlog/spdlog.h>

#include <clp_s/Defs.hpp>
#include <clp_s/ErrorCode.hpp>
#include <clp_s/InputConfig.hpp>
#include <clp_s/search/ast/SearchUtils.hpp>

#include "../clp/type_utils.hpp"
#include "../reducer/types.hpp"
#include "FileReader.hpp"

namespace po = boost::program_options;

namespace clp_s {
namespace {
// Authorization method constants
constexpr std::string_view cNoAuth{"none"};
constexpr std::string_view cS3Auth{"s3"};

// Flavour constants
constexpr std::string_view cClpsFlavourName{"clp-s"};
constexpr std::string_view cClppFlavourName{"clpp"};

// Output handler constants
constexpr std::string_view cFileOutputHandlerName{"file"};
constexpr std::string_view cNetworkOutputHandlerName{"network"};
constexpr std::string_view cReducerOutputHandlerName{"reducer"};
constexpr std::string_view cResultsCacheOutputHandlerName{"results-cache"};
constexpr std::string_view cStdoutCacheOutputHandlerName{"stdout"};

/**
 * Splits unrecognized options into lists of arguments for one or more known subcommands.
 * @param subcommands A map of subcommands characterized by the positional subcommand name and a
 * description of the valid arguments for the subcommand.
 * @param options A vector of arguments that should correspond to a known set of subcommands.
 * @return A map of subcommand names to a vector of corresponding arguments.
 * @throws std::invalid_argument if a string of options begins with an unknown subcommand name.
 */
auto collect_subcommands(
        std::map<std::string, po::options_description const*> const& subcommands,
        std::vector<std::string> const& options
) -> std::map<std::string, std::vector<std::string>>;

/**
 * Gets the maximum number of tokens for an option.
 * @param options_description The options description potentially containing the option.
 * @param option
 * @return The maximum number of tokens for the option, or an std::nullopt if the maximum number of
 * tokens could not be determined.
 */
auto get_max_tokens_for_option(
        po::options_description const* options_description,
        std::string const& option
) -> std::optional<unsigned>;

/**
 * Parses options for a subcommand according to an options_description.
 * @param options_description
 * @param options
 * @param parsed_options The parsed options.
 */
auto parse_subcommand_options(
        po::options_description const& options_description,
        std::vector<std::string> const& options,
        po::variables_map& parsed_options
) -> void;

/**
 * Parses a clp flavour name.
 * @param flavour_name
 * @return The corresponding flavour.
 * @throws std::invalid_argument if the flavour name is unknown.
 */
auto parse_flavour(std::string_view flavour_name) -> ClpFlavour;

/**
 * Read a list of newline-delimited paths from a file and put them into a vector passed by reference
 * TODO: deduplicate this code with the version in clp
 * @param input_path_list_file_path path to the file containing the list of paths
 * @param path_destination the vector that the paths are pushed into
 * @return true on success
 * @return false on error
 */
bool read_paths_from_file(
        std::string const& input_path_list_file_path,
        std::vector<std::string>& path_destination
) {
    FileReader reader;
    auto error_code = reader.try_open(input_path_list_file_path);
    if (ErrorCodeFileNotFound == error_code) {
        SPDLOG_ERROR(
                "Failed to open input path list file {} - file not found",
                input_path_list_file_path
        );
        return false;
    } else if (ErrorCodeSuccess != error_code) {
        SPDLOG_ERROR("Error opening input path list file {}", input_path_list_file_path);
        return false;
    }

    std::string line;
    while (true) {
        error_code = reader.try_read_to_delimiter('\n', false, false, line);
        if (ErrorCodeSuccess != error_code) {
            break;
        }
        if (false == line.empty()) {
            path_destination.push_back(line);
        }
    }

    if (ErrorCodeEndOfFile != error_code) {
        return false;
    }
    return true;
}

/**
 * Validates and populates network authorization options.
 * @param auth_method
 * @param network_auth
 * @throws std::invalid_argument if the authorization option is invalid
 */
void validate_network_auth(std::string_view auth_method, NetworkAuthOption& auth) {
    if (cS3Auth == auth_method) {
        auth.method = AuthMethod::S3PresignedUrlV4;
    } else if (cNoAuth != auth_method) {
        throw std::invalid_argument(fmt::format("Invalid authentication type \"{}\"", auth_method));
    }
}

/**
 * Validates and populates archive paths.
 * @param archive_path
 * @param archive_id
 * @param archive_paths
 * @throws std::invalid_argument on any error
 */
void validate_archive_paths(
        std::string_view archive_path,
        std::string_view archive_id,
        std::vector<Path>& archive_paths
) {
    if (archive_path.empty()) {
        throw std::invalid_argument("No archive path specified");
    }

    if (false == archive_id.empty()) {
        auto archive_fs_path = std::filesystem::path(archive_path) / archive_id;
        std::error_code ec;
        if (false == std::filesystem::exists(archive_fs_path, ec) || ec) {
            throw std::invalid_argument("Requested archive does not exist");
        }
        archive_paths.emplace_back(
                clp_s::Path{
                        .source = clp_s::InputSource::Filesystem,
                        .path = archive_fs_path.string()
                }
        );
    } else if (false == get_input_archives_for_raw_path(archive_path, archive_paths)) {
        throw std::invalid_argument("Invalid archive path");
    }

    if (archive_paths.empty()) {
        throw std::invalid_argument("No archive paths specified");
    }
}

auto collect_subcommands(
        std::map<std::string, po::options_description const*> const& subcommands,
        std::vector<std::string> const& options
) -> std::map<std::string, std::vector<std::string>> {
    std::optional<std::string> current_subcommand;
    std::optional<std::vector<std::string>> current_subcommand_arguments;
    po::options_description const* current_subcommand_options_description{};
    unsigned remaining_tokens_in_current_argument{};
    std::map<std::string, std::vector<std::string>> collected_subcommands;

    auto collect_subcommand = [&]() -> void {
        if (current_subcommand.has_value()) {
            collected_subcommands.emplace(
                    std::move(current_subcommand.value()),
                    std::move(current_subcommand_arguments.value())
            );
            current_subcommand.reset();
            current_subcommand_arguments.reset();
            current_subcommand_options_description = nullptr;
            remaining_tokens_in_current_argument = 0;
        }
    };

    for (auto const& option : options) {
        if (remaining_tokens_in_current_argument > 0) {
            current_subcommand_arguments.value().emplace_back(option);
            --remaining_tokens_in_current_argument;
            continue;
        }

        if (subcommands.contains(option)) {
            collect_subcommand();
            current_subcommand = option;
            current_subcommand_arguments.emplace();
            current_subcommand_options_description = subcommands.at(option);
            continue;
        }

        if (false == current_subcommand.has_value()
            || false == current_subcommand_arguments.has_value())
        {
            throw std::invalid_argument(fmt::format("unrecognized option \"{}\"", option));
        }

        current_subcommand_arguments.value().emplace_back(option);
        remaining_tokens_in_current_argument
                = get_max_tokens_for_option(current_subcommand_options_description, option)
                          .value_or(0);
    }
    collect_subcommand();
    return collected_subcommands;
}

auto get_max_tokens_for_option(
        po::options_description const* options_description,
        std::string const& option
) -> std::optional<unsigned> {
    if (nullptr == options_description) {
        return std::nullopt;
    }

    std::string trimmed_option{
            std::find_if(
                    option.begin(),
                    option.end(),
                    [](unsigned char c) -> bool { return c != '-'; }
            ),
            option.end()
    };
    if (auto const option_description{options_description->find_nothrow(trimmed_option, true)};
        nullptr != option_description)
    {
        auto const semantic{option_description->semantic()};
        if (nullptr == semantic) {
            return 0;
        }
        return semantic->max_tokens();
    }
    return std::nullopt;
}

auto parse_flavour(std::string_view flavour_name) -> ClpFlavour {
    if (cClpsFlavourName == flavour_name) {
        return ClpFlavour::Clps;
    }
    if (cClppFlavourName == flavour_name) {
        return ClpFlavour::Clpp;
    }
    throw std::invalid_argument(
            fmt::format(
                    R"(Invalid flavour "{}"; expected "{}" or "{}")",
                    flavour_name,
                    cClpsFlavourName,
                    cClppFlavourName
            )
    );
}

auto parse_subcommand_options(
        po::options_description const& options_description,
        std::vector<std::string> const& options,
        po::variables_map& parsed_options
) -> void {
    po::store(
            po::command_line_parser(options).options(options_description).positional({}).run(),
            parsed_options
    );
    po::notify(parsed_options);
}
}  // namespace

CommandLineArguments::ParsingResult
CommandLineArguments::parse_arguments(int argc, char const** argv) {
    if (1 == argc) {
        print_basic_usage();
        return ParsingResult::Failure;
    }

    po::options_description general_options("General options");
    general_options.add_options()("help,h", "Print help");

    char command_input;
    po::options_description general_positional_options("General positional options");
    // clang-format off
    general_positional_options.add_options()(
            "command", po::value<char>(&command_input)
    )(
            "command-args", po::value<std::vector<std::string>>()
    );
    // clang-format on

    po::positional_options_description general_positional_options_description;
    general_positional_options_description.add("command", 1);
    general_positional_options_description.add("command-args", -1);

    po::options_description all_descriptions;
    all_descriptions.add(general_options);
    all_descriptions.add(general_positional_options);

    try {
        po::variables_map parsed_command_line_options;
        po::parsed_options parsed = po::command_line_parser(argc, argv)
                                            .options(all_descriptions)
                                            .positional(general_positional_options_description)
                                            .allow_unregistered()
                                            .run();
        po::store(parsed, parsed_command_line_options);
        po::notify(parsed_command_line_options);

        if (parsed_command_line_options.count("command") == 0) {
            if (parsed_command_line_options.count("help") != 0) {
                if (argc > 2) {
                    SPDLOG_WARN("Ignoring all options besides --help.");
                }

                print_basic_usage();
                std::cerr << "COMMAND is one of:" << std::endl;
                std::cerr << "  c - compress" << std::endl;
                std::cerr << "  x - decompress" << std::endl;
                std::cerr << "  s - search" << std::endl;
                std::cerr << std::endl;
                std::cerr << "Try "
                          << " c --help OR"
                          << " x --help OR"
                          << " s --help for command-specific details." << std::endl;

                po::options_description visible_options;
                visible_options.add(general_options);
                std::cerr << visible_options << '\n';
                return ParsingResult::InfoCommand;
            }

            throw std::invalid_argument("Command unspecified");
        }

        switch (command_input) {
            case (char)Command::Compress:
            case (char)Command::Extract:
            case (char)Command::Search:
                m_command = (Command)command_input;
                break;
            default:
                throw std::invalid_argument(std::string("Unknown action '") + command_input + "'");
        }

        if (Command::Compress == m_command) {
            po::options_description compression_positional_options;
            std::vector<std::string> input_paths;
            // clang-format off
             compression_positional_options.add_options()(
                     "archives-dir",
                     po::value<std::string>(&m_archives_dir)->value_name("DIR"),
                     "output directory"
             )(
                     "input-paths",
                     po::value<std::vector<std::string>>(&input_paths)->value_name("PATHS"),
                     "input paths"
             );
            // clang-format on

            po::options_description compression_options("Compression options");
            std::string input_path_list_file_path;
            bool normalize_file_paths{false};
            std::string path_prefix_to_remove;
            bool remove_leading_slash{false};
            std::string auth{cNoAuth};
            // clang-format off
            compression_options.add_options()(
                    "compression-level",
                    po::value<int>(&m_compression_level)->value_name("LEVEL")->
                        default_value(m_compression_level),
                    "1 (fast/low compression) to 19 (slow/high compression)."
            )(
                    "target-encoded-size",
                    po::value<size_t>(&m_target_encoded_size)->value_name("TARGET_ENCODED_SIZE")->
                        default_value(m_target_encoded_size),
                    "Target size (B) for the dictionaries and encoded messages before a new "
                    "archive is created."
            )(
                    "min-table-size",
                    po::value<size_t>(&m_minimum_table_size)->value_name("MIN_TABLE_SIZE")->
                        default_value(m_minimum_table_size),
                    "Minimum size (B) for a packed table before it gets compressed."
            )(
                    "separate-column-min-size",
                    po::value<size_t>(&m_separate_column_min_size)
                            ->value_name("SEPARATE_COLUMN_MIN_SIZE")
                            ->default_value(m_separate_column_min_size),
                    "Minimum size (B) of a schema table with more than one column before each of"
                    " its columns is stored in an independent compression frame. 0 disables this."
            )(
                    "max-document-size",
                    po::value<size_t>(&m_max_document_size)->value_name("DOC_SIZE")->
                        default_value(m_max_document_size),
                    "Maximum allowed size (B) for a single document before compression fails."
            )(
                    "timestamp-key",
                    po::value<std::string>(&m_timestamp_key)->value_name("TIMESTAMP_COLUMN_KEY")->
                        default_value(m_timestamp_key),
                    "Path (e.g. x.y) for the field containing the log event's timestamp."
            )(
                    "files-from,f",
                    po::value<std::string>(&input_path_list_file_path)
                            ->value_name("FILE")
                            ->default_value(input_path_list_file_path),
                    "Compress files specified in FILE"
            )(
                    "print-archive-stats",
                    po::bool_switch(&m_print_archive_stats),
                    "Print statistics (json) about the archive after it's compressed."
            )(
                    "no-retain-float-format",
                    po::bool_switch(&m_no_retain_float_format),
                    "Do not store extra information to losslessly decompress floats. Not"
                    " supported by the clpp flavour."
            )(
                    "normalize-paths",
                    po::bool_switch(&normalize_file_paths),
                    "Make all paths for ingested files absolute relative to the root directory."
            )(
                    "remove-path-prefix",
                    po::value<std::string>(&path_prefix_to_remove)
                            ->value_name("DIR")
                            ->default_value(path_prefix_to_remove),
                    "Remove the given path prefix from each compressed file path."
            )(
                    "remove-leading-slash",
                    po::bool_switch(&remove_leading_slash),
                    "Remove the leading `/` from each compressed file path."
            )(
                    "single-file-archive",
                    po::bool_switch(&m_single_file_archive),
                    "Create a single archive file instead of multiple files."
            )(
                    "structurize-arrays",
                    po::bool_switch(&m_structurize_arrays),
                    "Structurize arrays instead of compressing them as clp strings."
            )(
                    "disable-log-order",
                    po::bool_switch(&m_disable_log_order),
                    "Do not record log order at ingestion time; Do not record the archive range"
                    " index."
            )(
                    "auth",
                    po::value<std::string>(&auth)
                        ->value_name("AUTH_METHOD")
                        ->default_value(auth),
                    "Type of authentication required for network requests (s3 | none). Authentication"
                    " with s3 requires the AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment"
                    " variables, and optionally the AWS_SESSION_TOKEN environment variable."
            );
            // clang-format on

            po::options_description flavour_options("Flavour options");
            std::string flavour_name{cClpsFlavourName};
            std::string parsing_spec_path{};
            flavour_options.add_options()(
                    "flavour",
                    po::value<std::string>(&flavour_name)
                            ->value_name("FLAVOUR")
                            ->default_value(flavour_name),
                    "The flavour of CLP to compress with (clp-s | clpp). clpp parses unstructured"
                    " log messages into structured fields using a parsing specification."
            )(
                    "parsing-specification",
                    po::value<std::string>(&parsing_spec_path)->value_name("PATH"),
                    "Path to a log-surgeon parsing specification. Required by, and only valid with,"
                    " the clpp flavour. See documentation for details."
            );

            po::positional_options_description positional_options;
            positional_options.add("archives-dir", 1);
            positional_options.add("input-paths", -1);

            po::options_description all_compression_options;
            all_compression_options.add(compression_options);
            all_compression_options.add(flavour_options);
            all_compression_options.add(compression_positional_options);

            std::vector<std::string> unrecognized_options
                    = po::collect_unrecognized(parsed.options, po::include_positional);
            unrecognized_options.erase(unrecognized_options.begin());
            po::store(
                    po::command_line_parser(unrecognized_options)
                            .options(all_compression_options)
                            .positional(positional_options)
                            .run(),
                    parsed_command_line_options
            );
            po::notify(parsed_command_line_options);

            if (parsed_command_line_options.count("help")) {
                print_compression_usage();

                std::cerr << "Examples:" << std::endl;
                std::cerr << "  # Compress file1.json and dir1 into archives-dir" << std::endl;
                std::cerr << "  " << m_program_name << " c archives-dir file1.json dir1"
                          << std::endl;

                po::options_description visible_options;
                visible_options.add(general_options);
                visible_options.add(compression_options);
                visible_options.add(flavour_options);
                std::cerr << visible_options << '\n';
                return ParsingResult::InfoCommand;
            }

            if (m_archives_dir.empty()) {
                throw std::invalid_argument("No archives directory specified.");
            }

            if (false == input_path_list_file_path.empty()) {
                if (false == read_paths_from_file(input_path_list_file_path, input_paths)) {
                    SPDLOG_ERROR("Failed to read paths from {}", input_path_list_file_path);
                    return ParsingResult::Failure;
                }
            }

            std::optional<std::string> path_prefix_to_remove_option{};
            if (false == path_prefix_to_remove.empty()) {
                if (false == std::filesystem::exists(path_prefix_to_remove)) {
                    throw std::invalid_argument("Specified prefix to remove does not exist.");
                }
                if (false == std::filesystem::is_directory(path_prefix_to_remove)) {
                    throw std::invalid_argument("Specified prefix to remove is not a directory.");
                }
                if (normalize_file_paths) {
                    std::error_code ec;
                    auto const normalized_path{
                            std::filesystem::canonical(path_prefix_to_remove, ec)
                    };
                    if (ec) {
                        throw std::invalid_argument(
                                fmt::format(
                                        "Failed to normalize prefix {} - {}",
                                        path_prefix_to_remove,
                                        ec.message()
                                )
                        );
                    }
                    path_prefix_to_remove = normalized_path.string();
                }
                path_prefix_to_remove_option.emplace(path_prefix_to_remove);
            }

            for (auto const& path : input_paths) {
                auto path_object{get_path_object_for_raw_path(path)};
                if (normalize_file_paths && InputSource::Filesystem == path_object.source) {
                    std::error_code ec;
                    auto const normalized_path{std::filesystem::canonical(path_object.path, ec)};
                    if (ec) {
                        throw std::invalid_argument(
                                fmt::format(
                                        "Failed to normalize path {} - {}",
                                        path_object.path,
                                        ec.message()
                                )
                        );
                    }
                    path_object.path = normalized_path.string();
                }
                if (false == get_input_files_for_path(path_object, m_input_paths)) {
                    throw std::invalid_argument(fmt::format("Invalid input path \"{}\".", path));
                }
            }

            if (m_input_paths.empty()) {
                throw std::invalid_argument("No input paths specified.");
            }

            for (auto const& input_path : m_input_paths) {
                if (false == path_prefix_to_remove_option.has_value()
                    || InputSource::Filesystem != input_path.source)
                {
                    m_input_paths_and_canonical_filenames.emplace_back(input_path, input_path.path);
                    continue;
                }

                auto const result_option{
                        remove_path_prefix(input_path.path, path_prefix_to_remove_option.value())
                };
                if (false == result_option.has_value()) {
                    throw std::invalid_argument(
                            fmt::format(
                                    "Failed to remove prefix \"{}\" from path \"{}\".",
                                    path_prefix_to_remove_option.value(),
                                    input_path.path
                            )
                    );
                }
                m_input_paths_and_canonical_filenames.emplace_back(
                        input_path,
                        result_option.value()
                );
            }

            if (remove_leading_slash) {
                for (auto& [input_path, canonical_file_name] :
                     m_input_paths_and_canonical_filenames)
                {
                    if (InputSource::Filesystem == input_path.source
                        && false == canonical_file_name.empty() && '/' == canonical_file_name.at(0))
                    {
                        canonical_file_name = canonical_file_name.substr(1);
                    }
                }
            }

            validate_network_auth(auth, m_network_auth);

            m_flavour = parse_flavour(flavour_name);
            if (ClpFlavour::Clpp == m_flavour) {
                if (parsing_spec_path.empty()) {
                    throw std::invalid_argument(
                            "--parsing-specification is required when --flavour is clpp"
                    );
                }
                m_parsing_spec_path.emplace(get_path_object_for_raw_path(parsing_spec_path));
                if (m_no_retain_float_format) {
                    throw std::invalid_argument(
                            "--no-retain-float-format is not supported when --flavour is clpp"
                    );
                }
            } else if (false == parsing_spec_path.empty()) {
                throw std::invalid_argument(
                        "--parsing-specification is only valid when --flavour is clpp"
                );
            }

            if (0 != m_separate_column_min_size
                && m_minimum_table_size > m_separate_column_min_size)
            {
                throw std::invalid_argument(
                        fmt::format(
                                "--min-table-size ({}) must not exceed --separate-column-min-size"
                                " ({}) unless --separate-column-min-size is 0",
                                m_minimum_table_size,
                                m_separate_column_min_size
                        )
                );
            }
        } else if ((char)Command::Extract == command_input) {
            po::options_description extraction_options;
            std::string archive_path;
            // clang-format off
            extraction_options.add_options()(
                    "archive-path",
                    po::value<std::string>(&archive_path),
                    "Path to a directory containing archives, or the path to a single archive"
            )(
                    "output-dir",
                    po::value<std::string>(&m_output_dir),
                    "The output directory for the decompressed file"
            );
            // clang-format on

            po::options_description decompression_options("Decompression Options");
            std::string auth{cNoAuth};
            std::string archive_id;
            // clang-format off
            decompression_options.add_options()(
                    "ordered",
                    po::bool_switch(&m_ordered_decompression),
                    "Enable decompression in log order for this archive"
            )(
                    "target-ordered-chunk-size",
                    po::value<size_t>(&m_target_ordered_chunk_size)
                            ->default_value(m_target_ordered_chunk_size)
                            ->value_name("SIZE"),
                    "Chunk size (B) for each output file when decompressing records in log order."
                    " When set to 0, no chunking is performed."
            )(
                    "print-ordered-chunk-stats",
                    po::bool_switch(&m_print_ordered_chunk_stats),
                    "Print statistics (ndjson) about each chunk file after it's extracted."
            )(
                    "archive-id",
                    po::value<std::string>(&archive_id)->value_name("ID"),
                    "Limit decompression to the archive with the given ID in a subdirectory of"
                    " archive-path"
            )(
                    "auth",
                    po::value<std::string>(&auth)
                        ->value_name("AUTH_METHOD")
                        ->default_value(auth),
                    "Type of authentication required for network requests (s3 | none). Authentication"
                    " with s3 requires the AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment"
                    " variables, and optionally the AWS_SESSION_TOKEN environment variable."
            );
            // clang-format on
            extraction_options.add(decompression_options);

            po::options_description output_metadata_options("Output Metadata Options");
            // clang-format off
            output_metadata_options.add_options()(
                    "mongodb-uri",
                    po::value<std::string>(&m_mongodb_uri)->value_name("URI"),
                    "MongoDB URI for the database to write decompression metadata to"
            )(
                    "mongodb-collection",
                    po::value<std::string>(&m_mongodb_collection)->value_name("COLLECTION"),
                    "MongoDB collection to write decompression metadata to"
            );
            // clang-format on
            extraction_options.add(output_metadata_options);

            po::positional_options_description positional_options;
            positional_options.add("archive-path", 1);
            positional_options.add("output-dir", 1);

            std::vector<std::string> unrecognized_options
                    = po::collect_unrecognized(parsed.options, po::include_positional);
            unrecognized_options.erase(unrecognized_options.begin());
            po::store(
                    po::command_line_parser(unrecognized_options)
                            .options(extraction_options)
                            .positional(positional_options)
                            .run(),
                    parsed_command_line_options
            );

            po::notify(parsed_command_line_options);

            if (parsed_command_line_options.count("help")) {
                print_decompression_usage();

                std::cerr << "Examples:" << std::endl;
                std::cerr << "  # Decompress all files from archives in archives-dir"
                             "    into output-dir"
                          << std::endl;
                std::cerr << "  " << m_program_name << " x archives-dir output-dir" << std::endl;
                std::cerr << std::endl;

                po::options_description visible_options;
                visible_options.add(general_options);
                visible_options.add(decompression_options);
                visible_options.add(output_metadata_options);
                std::cerr << visible_options << std::endl;
                return ParsingResult::InfoCommand;
            }

            validate_archive_paths(archive_path, archive_id, m_input_paths);

            validate_network_auth(auth, m_network_auth);

            if (m_output_dir.empty()) {
                throw std::invalid_argument("No output directory specified");
            }

            if (false == m_ordered_decompression) {
                if (0 != m_target_ordered_chunk_size) {
                    throw std::invalid_argument(
                            "target-ordered-chunk-size must be used with ordered argument"
                    );
                }

                if (m_print_ordered_chunk_stats) {
                    throw std::invalid_argument(
                            "print-ordered-chunk-stats must be used with ordered argument"
                    );
                }

                if (false == m_mongodb_uri.empty()) {
                    throw std::invalid_argument(
                            "Recording decompression metadata only supported for ordered"
                            " decompression"
                    );
                }
            }

            // We use xor to check that these arguments are either both specified or both
            // unspecified.
            if (m_mongodb_uri.empty() ^ m_mongodb_collection.empty()) {
                throw std::invalid_argument(
                        "mongodb-uri and mongodb-collection must both be non-empty"
                );
            }

        } else if ((char)Command::Search == command_input) {
            std::string archives_dir;
            std::string query;

            po::options_description search_options;
            std::string archive_path;
            // clang-format off
            search_options.add_options()(
                    "archive-path",
                    po::value<std::string>(&archive_path),
                    "Path to a directory containing archives, or the path to a single archive"
            )(
                    "query,q",
                    po::value<std::string>(&m_query),
                    "Query to perform"
            )(
                    "output-handler-args",
                    po::value<std::vector<std::string>>()
            );
            // clang-format on
            constexpr size_t cNumRequiredPositionalArguments{2};
            po::positional_options_description positional_options;
            positional_options.add("archive-path", 1);
            positional_options.add("query", 1);
            positional_options.add("output-handler-args", -1);

            po::options_description match_options("Match Controls");
            std::string auth{cNoAuth};
            std::string archive_id;
            // clang-format off
            match_options.add_options()(
                "tge",
                po::value<epochtime_t>()->value_name("TS"),
                "Find records with UNIX epoch timestamp >= TS ms"
            )(
                "tle",
                po::value<epochtime_t>()->value_name("TS"),
                "Find records with UNIX epoch timestamp <= TS ms"
            )(
                "ignore-case,i",
                po::bool_switch(&m_ignore_case),
                "Ignore case distinctions between values in the query and the compressed data"
            )(
                "enable-telemetry",
                po::bool_switch(&m_enable_telemetry),
                "Publish search telemetry to the OpenTelemetry endpoint specified in the"
                " CLP_TELEMETRY_ENDPOINT environment variable. Set CLP_TELEMETRY_ENDPOINT=ostream"
                " to print telemetry to stderr instead of sending it to an OTLP collector"
            )(
                "archive-id",
                po::value<std::string>(&archive_id)->value_name("ID"),
                "Limit search to the archive with the given ID in a subdirectory of archive-path"
            )(
                "projection",
                po::value<std::vector<std::string>>(&m_projection_columns)
                    ->multitoken()
                    ->value_name("COLUMN_A COLUMN_B ..."),
                "Project only the given set of columns for matching results. This option must be"
                " specified after all positional options. Single-quoting each column is"
                " recommended; see documentation for column syntax. Values that are objects or"
                " structured arrays are currently unsupported."
            )(
                "auth",
                po::value<std::string>(&auth)
                    ->value_name("AUTH_METHOD")
                    ->default_value(auth),
                "Type of authentication required for network requests (s3 | none). Authentication"
                " with s3 requires the AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment"
                " variables, and optionally the AWS_SESSION_TOKEN environment variable."
            );
            // clang-format on
            search_options.add(match_options);

            int64_t count_by_time_bucket_size_millisecs{};
            std::string aggregation_field;
            po::options_description aggregation_options("Aggregation Controls");
            // clang-format off
            aggregation_options.add_options()(
                "count",
                "Count the number of results"
            )(
                "count-by-time",
                po::value<int64_t>(&count_by_time_bucket_size_millisecs)->value_name("SIZE"),
                "Count the number of results in each time span of the given size (ms)"
            )(
                "min",
                po::value<std::string>(&aggregation_field)->value_name("FIELD"),
                "Find the minimum value of the given field"
            )(
                "max",
                po::value<std::string>(&aggregation_field)->value_name("FIELD"),
                "Find the maximum value of the given field"
            )(
                "unique",
                po::value<std::string>(&aggregation_field)->value_name("FIELD"),
                "Find the distinct values of the given field"
            );
            // clang-format on
            search_options.add(aggregation_options);

            NetworkOutputHandlerOptions network_options{};
            po::options_description network_output_handler_options(
                    "Network Output Handler Options"
            );
            // clang-format off
            network_output_handler_options.add_options()(
                    "host",
                    po::value<std::string>(
                        &network_options.host)->value_name("HOST"),
                    "Network destination host"
            )(
                    "port",
                    po::value<int>(&network_options.port)->value_name("PORT"),
                    "Network destination port"
            )(
                    "session-token",
                    po::value<std::string>(
                        &network_options.session_token)->value_name("TOKEN"),
                    "Token identifying the network destination's session to stream results to"
            )(
                    "task-index",
                    po::value<uint64_t>(&network_options.task_idx)->value_name("INDEX"),
                    "Index of the search task within its query job"
            );
            // clang-format on

            ReducerOutputHandlerOptions reducer_options{};
            po::options_description reducer_output_handler_options(
                    "Reducer Output Handler Options"
            );
            // clang-format off
            reducer_output_handler_options.add_options()(
                    "host",
                    po::value<std::string>(
                        &reducer_options.host)->value_name("HOST"),
                    "Host the reducer is running on"
            )(
                    "port",
                    po::value<int>(&reducer_options.port)->value_name("PORT"),
                    "Port the reducer is listening on"
            )(
                    "job-id",
                    po::value<reducer::job_id_t>(
                        &reducer_options.job_id)->value_name("ID"),
                    "Job ID for the requested aggregation operation"
            );
            // clang-format on

            ResultsCacheOutputHandlerOptions results_cache_options{};
            po::options_description results_cache_output_handler_options(
                    "Results Cache Output Handler Options"
            );
            results_cache_output_handler_options.add_options()(
                    "uri",
                    po::value<std::string>(
                        &results_cache_options.uri)->value_name("URI"),
                    "MongoDB URI for the results cache"
            )(
                    "collection",
                    po::value<std::string>(
                        &results_cache_options.collection)->value_name("COLLECTION"),
                    "MongoDB collection to output to"
            )(
                    "batch-size",
                    po::value<uint64_t>(
                        &results_cache_options.batch_size)->value_name("SIZE")->
                            default_value(results_cache_options.batch_size),
                    "The number of documents to insert into MongoDB per batch"
            )(
                    "max-num-results",
                    po::value<uint64_t>()->value_name("MAX"),
                    "The maximum number of results to output"
            )(
                    "dataset",
                    po::value<std::string>(
                        &results_cache_options.dataset)->value_name("DATASET"),
                    "The dataset name to include in each result document"
            );

            FileOutputHandlerOptions file_options{};
            po::options_description file_output_handler_options("File Output Handler Options");
            file_output_handler_options.add_options()(
                    "path",
                    po::value<std::string>(&file_options.output_path)->value_name("PATH"),
                    "File output path"
            );

            std::vector<std::string> unrecognized_options
                    = po::collect_unrecognized(parsed.options, po::include_positional);
            unrecognized_options.erase(unrecognized_options.begin());
            po::parsed_options search_parsed = po::command_line_parser(unrecognized_options)
                                                       .options(search_options)
                                                       .positional(positional_options)
                                                       .allow_unregistered()
                                                       .run();
            po::store(search_parsed, parsed_command_line_options);

            po::notify(parsed_command_line_options);

            if (parsed_command_line_options.count("help")) {
                print_search_usage();
                std::cerr << "OUTPUT_HANDLER is one of:" << std::endl;
                std::cerr << "  " << cStdoutCacheOutputHandlerName
                          << " (default) - Output to stdout" << std::endl;
                std::cerr << "  " << cFileOutputHandlerName << " - Output to a file" << std::endl;
                std::cerr << "  " << cNetworkOutputHandlerName
                          << " - Output to a network destination (single archive only)"
                          << std::endl;
                std::cerr << "  " << cResultsCacheOutputHandlerName
                          << " - Output to the results cache" << std::endl;
                std::cerr << "  " << cReducerOutputHandlerName << " - Output to the reducer"
                          << std::endl;
                std::cerr << std::endl;

                std::cerr << "Examples:" << std::endl;
                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output to stdout)"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output to a file)"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " " << cFileOutputHandlerName << " --path test.out" << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output to the results cache)"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " " << cResultsCacheOutputHandlerName
                          << " --uri mongodb://127.0.0.1:27017/test"
                             " --collection test"
                          << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search the archive with the given ID in archives-dir for logs"
                             R"( matching a KQL query "level: INFO" and output to a network)"
                             " destination"
                          << std::endl;
                std::cerr << "  " << m_program_name
                          << R"( s archives-dir --archive-id 0192f7a4-3c1e-4b8d-9a6f-2e5d7c8b1a40)"
                             R"( "level: INFO")"
                          << " " << cNetworkOutputHandlerName
                          << " --host localhost"
                             " --port 18000"
                             " --session-token 6f1c3f0e-3b8a-4c1e-9d2a-7f5e4b3a2c10"
                             " --task-index 0"
                          << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output a count aggregation to the reducer)"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " --count"
                          << " " << cReducerOutputHandlerName << " --host localhost"
                          << " --port 14009"
                          << " --job-id 1" << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output a count aggregation to the results cache)"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " --count"
                          << " " << cResultsCacheOutputHandlerName
                          << " --uri mongodb://127.0.0.1:27017/test"
                             " --collection test"
                          << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output a count aggregation to stdout)"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " --count" << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output the maximum value of field "latency" to)"
                             " stdout"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " --max latency" << std::endl;
                std::cerr << std::endl;

                std::cerr << "  # Search archives in archives-dir for logs matching a KQL query"
                             R"( "level: INFO" and output the distinct values of field "latency")"
                             " to stdout"
                          << std::endl;
                std::cerr << "  " << m_program_name << R"( s archives-dir "level: INFO")"
                          << " --unique latency" << std::endl;

                po::options_description visible_options;
                visible_options.add(general_options);
                visible_options.add(match_options);
                visible_options.add(aggregation_options);
                visible_options.add(file_output_handler_options);
                visible_options.add(network_output_handler_options);
                visible_options.add(results_cache_output_handler_options);
                visible_options.add(reducer_output_handler_options);
                std::cerr << visible_options << '\n';
                return ParsingResult::InfoCommand;
            }

            if (false == parsed_command_line_options.count("archive-path")) {
                throw std::invalid_argument(
                        "missing required positional argument \"ARCHIVES_DIR\""
                );
            }

            if (false == parsed_command_line_options.count("query")) {
                throw std::invalid_argument("missing required positional argument \"KQL_QUERY\"");
            }

            auto unrecognized_output_options{
                    po::collect_unrecognized(search_parsed.options, po::include_positional)
            };
            unrecognized_output_options.erase(
                    unrecognized_output_options.begin(),
                    unrecognized_output_options.begin()
                            + std::min(
                                    cNumRequiredPositionalArguments,
                                    unrecognized_output_options.size()
                            )
            );
            std::map<std::string, po::options_description const*> const subcommands{
                    {std::string{cFileOutputHandlerName}, &file_output_handler_options},
                    {std::string{cNetworkOutputHandlerName}, &network_output_handler_options},
                    {std::string{cReducerOutputHandlerName}, &reducer_output_handler_options},
                    {std::string{cResultsCacheOutputHandlerName},
                     &results_cache_output_handler_options},
                    {std::string{cStdoutCacheOutputHandlerName}, nullptr}
            };
            auto const output_options_map{
                    collect_subcommands(subcommands, unrecognized_output_options)
            };

            validate_archive_paths(archive_path, archive_id, m_input_paths);

            validate_network_auth(auth, m_network_auth);

            if (m_query.empty()) {
                throw std::invalid_argument("No query specified");
            }

            if (parsed_command_line_options.count("tge")) {
                m_search_begin_ts = parsed_command_line_options["tge"].as<epochtime_t>();
            }

            if (parsed_command_line_options.count("tle")) {
                m_search_end_ts = parsed_command_line_options["tle"].as<epochtime_t>();
            }

            if (m_search_begin_ts.has_value() && m_search_end_ts.has_value()
                && m_search_begin_ts.value() > m_search_end_ts.value())
            {
                throw std::invalid_argument(
                        "Timestamp range is invalid - begin timestamp is after end timestamp."
                );
            }

            if (output_options_map.size() > 1) {
                throw std::invalid_argument("clp-s only supports one output handler at a time");
            }

            m_aggregator = parse_aggregation_options(
                    parsed_command_line_options,
                    count_by_time_bucket_size_millisecs,
                    aggregation_field
            );

            for (auto const& [output_handler_name, output_handler_options] : output_options_map) {
                if (cNetworkOutputHandlerName == output_handler_name) {
                    parse_network_dest_output_handler_options(
                            network_output_handler_options,
                            output_handler_options,
                            network_options
                    );
                    m_output_handler_options.emplace<NetworkOutputHandlerOptions>(
                            std::move(network_options)
                    );
                } else if (cReducerOutputHandlerName == output_handler_name) {
                    parse_reducer_output_handler_options(
                            reducer_output_handler_options,
                            output_handler_options,
                            reducer_options
                    );
                    m_output_handler_options.emplace<ReducerOutputHandlerOptions>(
                            std::move(reducer_options)
                    );
                } else if (cResultsCacheOutputHandlerName == output_handler_name) {
                    parse_results_cache_output_handler_options(
                            results_cache_output_handler_options,
                            output_handler_options,
                            results_cache_options
                    );
                    m_output_handler_options.emplace<ResultsCacheOutputHandlerOptions>(
                            std::move(results_cache_options)
                    );
                } else if (cStdoutCacheOutputHandlerName == output_handler_name) {
                    if (false == output_handler_options.empty()) {
                        std::string error_msg{fmt::format(
                                "stdout output handler does not support \"{}\"",
                                output_handler_options.front()
                        )};
                        throw std::invalid_argument(error_msg);
                    }
                    m_output_handler_options.emplace<StdoutOutputHandlerOptions>();
                } else if (cFileOutputHandlerName == output_handler_name) {
                    parse_file_output_handler_options(
                            file_output_handler_options,
                            output_handler_options,
                            file_options
                    );
                    m_output_handler_options.emplace<FileOutputHandlerOptions>(
                            std::move(file_options)
                    );
                } else if (output_handler_name.empty()) {
                    throw std::invalid_argument("OUTPUT_HANDLER cannot be an empty string.");
                } else {
                    throw std::invalid_argument("Unknown OUTPUT_HANDLER: " + output_handler_name);
                }
            }
        }
    } catch (std::exception& e) {
        SPDLOG_ERROR("{}", e.what());
        print_basic_usage();
        std::cerr << "Try " << get_program_name() << " --help for detailed usage instructions"
                  << std::endl;
        return ParsingResult::Failure;
    }

    return ParsingResult::Success;
}

void CommandLineArguments::parse_network_dest_output_handler_options(
        po::options_description const& options_description,
        std::vector<std::string> const& options,
        NetworkOutputHandlerOptions& network_options
) {
    po::variables_map parsed_options;
    parse_subcommand_options(options_description, options, parsed_options);

    reject_aggregation_for_handler(cNetworkOutputHandlerName);

    if (parsed_options.count("host") == 0) {
        throw std::invalid_argument("host must be specified.");
    }
    if (network_options.host.empty()) {
        throw std::invalid_argument("host cannot be an empty string.");
    }

    if (parsed_options.count("port") == 0) {
        throw std::invalid_argument("port must be specified.");
    }
    if (network_options.port <= 0) {
        throw std::invalid_argument("port must be greater than zero.");
    }

    if (0 == parsed_options.count("session-token")) {
        throw std::invalid_argument("session-token must be specified.");
    }
    if (network_options.session_token.empty()) {
        throw std::invalid_argument("session-token cannot be an empty string.");
    }

    if (0 == parsed_options.count("task-index")) {
        throw std::invalid_argument("task-index must be specified.");
    }

    if (m_input_paths.size() > 1) {
        throw std::invalid_argument(
                fmt::format(
                        "{} output handler only supports searching a single archive.",
                        cNetworkOutputHandlerName
                )
        );
    }
}

auto CommandLineArguments::parse_aggregation_options(
        po::variables_map const& parsed_options,
        int64_t count_by_time_bucket_size_millisecs,
        std::string_view aggregation_field
) -> std::optional<Aggregator> {
    std::optional<Aggregator> aggregator;
    auto const set_aggregator = [&](Aggregator value) {
        if (aggregator.has_value()) {
            throw std::invalid_argument(
                    "The --count, --count-by-time, --min, --max, and --unique options are mutually"
                    " exclusive."
            );
        }
        aggregator = std::move(value);
    };
    auto const validate_aggregation_field = [&]() {
        if (aggregation_field.empty()) {
            throw std::invalid_argument("The --min, --max, and --unique options require a field.");
        }
        if (search::ast::has_unescaped_wildcards(aggregation_field)) {
            throw std::invalid_argument(
                    "The --min, --max, and --unique field must not contain wildcards."
            );
        }
    };

    if (parsed_options.count("count")) {
        set_aggregator(CountAggregator{});
    }
    if (parsed_options.count("count-by-time")) {
        if (count_by_time_bucket_size_millisecs <= 0) {
            throw std::invalid_argument("Value for count-by-time must be greater than zero.");
        }
        set_aggregator(CountByTimeAggregator{count_by_time_bucket_size_millisecs});
    }
    if (parsed_options.count("min")) {
        validate_aggregation_field();
        set_aggregator(MinMaxAggregator{false, aggregation_field});
    }
    if (parsed_options.count("max")) {
        validate_aggregation_field();
        set_aggregator(MinMaxAggregator{true, aggregation_field});
    }
    if (parsed_options.count("unique")) {
        validate_aggregation_field();
        set_aggregator(UniqueAggregator{aggregation_field});
    }
    return aggregator;
}

auto CommandLineArguments::reject_aggregation_for_handler(std::string_view handler_name) const
        -> void {
    if (m_aggregator.has_value()) {
        throw std::invalid_argument(
                fmt::format("The {} output handler does not support aggregations.", handler_name)
        );
    }
}

void CommandLineArguments::parse_reducer_output_handler_options(
        po::options_description const& options_description,
        std::vector<std::string> const& options,
        ReducerOutputHandlerOptions& reducer_options
) {
    po::variables_map parsed_options;
    parse_subcommand_options(options_description, options, parsed_options);

    if (parsed_options.count("host") == 0) {
        throw std::invalid_argument("host must be specified.");
    }

    if (reducer_options.host.empty()) {
        throw std::invalid_argument("host cannot be an empty string.");
    }

    if (parsed_options.count("port") == 0) {
        throw std::invalid_argument("port must be specified.");
    }
    if (reducer_options.port <= 0) {
        throw std::invalid_argument("port must be greater than zero.");
    }

    if (parsed_options.count("job-id") == 0) {
        throw std::invalid_argument("job-id must be specified.");
    }
    if (reducer_options.job_id < 0) {
        throw std::invalid_argument("job-id cannot be negative.");
    }

    if (false == m_aggregator.has_value()
        || (false == std::holds_alternative<CountAggregator>(m_aggregator.value())
            && false == std::holds_alternative<CountByTimeAggregator>(m_aggregator.value())))
    {
        throw std::invalid_argument(
                "The reducer output handler currently only supports count and count-by-time"
                " aggregations."
        );
    }
}

void CommandLineArguments::parse_results_cache_output_handler_options(
        po::options_description const& options_description,
        std::vector<std::string> const& options,
        ResultsCacheOutputHandlerOptions& results_cache_options
) {
    po::variables_map parsed_options;
    parse_subcommand_options(options_description, options, parsed_options);

    if (parsed_options.count("uri") == 0) {
        throw std::invalid_argument("uri must be specified.");
    }
    if (results_cache_options.uri.empty()) {
        throw std::invalid_argument("uri cannot be an empty string.");
    }

    if (parsed_options.count("collection") == 0) {
        throw std::invalid_argument("collection must be specified.");
    }
    if (results_cache_options.collection.empty()) {
        throw std::invalid_argument("collection cannot be an empty string.");
    }

    if (0 == results_cache_options.batch_size) {
        throw std::invalid_argument("batch-size cannot be 0.");
    }

    if (0 != parsed_options.count("max-num-results")) {
        results_cache_options.max_num_results.emplace(
                parsed_options["max-num-results"].as<uint64_t>()
        );
    }
    if (0 == results_cache_options.max_num_results) {
        throw std::invalid_argument("max-num-results cannot be 0.");
    }
}

void CommandLineArguments::parse_file_output_handler_options(
        po::options_description const& options_description,
        std::vector<std::string> const& options,
        FileOutputHandlerOptions& file_options
) {
    po::variables_map parsed_options;
    parse_subcommand_options(options_description, options, parsed_options);

    reject_aggregation_for_handler(cFileOutputHandlerName);

    if (parsed_options.count("path") == 0) {
        throw std::invalid_argument("path must be specified.");
    }
    if (file_options.output_path.empty()) {
        throw std::invalid_argument("path cannot be an empty string.");
    }
}

void CommandLineArguments::print_basic_usage() const {
    std::cerr << "Usage: " << m_program_name << " [OPTIONS] COMMAND [COMMAND ARGUMENTS]"
              << std::endl;
}

void CommandLineArguments::print_compression_usage() const {
    std::cerr << "Usage: " << m_program_name << " c [OPTIONS] ARCHIVES_DIR [FILE/DIR ...]"
              << std::endl;
}

void CommandLineArguments::print_decompression_usage() const {
    std::cerr << "Usage: " << m_program_name << " x [OPTIONS] ARCHIVES_DIR OUTPUT_DIR" << std::endl;
}

void CommandLineArguments::print_search_usage() const {
    std::cerr << "Usage: " << m_program_name
              << " s [OPTIONS] ARCHIVES_DIR KQL_QUERY"
                 " [OUTPUT_HANDLER [OUTPUT_HANDLER_OPTIONS]]"
              << std::endl;
}
}  // namespace clp_s
