#include "CommandLineArguments.hpp"

#include <algorithm>
#include <iostream>
#include <limits>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>

#include <boost/program_options.hpp>
#include <fmt/format.h>
#include <spdlog/spdlog.h>
#include <string_utils/string_utils.hpp>

#include <clp_s/indexer/DatasetIdentifier.hpp>

namespace po = boost::program_options;

namespace clp_s::indexer {
namespace {
/**
 * @param raw_dataset_id
 * @return The parsed dataset ID.
 * @throw std::invalid_argument if `raw_dataset_id` isn't a valid dataset ID.
 */
[[nodiscard]] auto parse_dataset_id(std::string_view raw_dataset_id) -> DatasetId;

auto parse_dataset_id(std::string_view raw_dataset_id) -> DatasetId {
    DatasetId dataset_id{};
    if (false == clp::string_utils::convert_string_to_int(raw_dataset_id, dataset_id)
        || 0 == dataset_id)
    {
        throw std::invalid_argument(
                fmt::format(
                        "Invalid --dataset-id '{}'; it must be an integer in the range [1, {}].",
                        raw_dataset_id,
                        std::numeric_limits<DatasetId>::max()
                )
        );
    }
    return dataset_id;
}
}  // namespace

CommandLineArguments::ParsingResult
CommandLineArguments::parse_arguments(int argc, char const** argv) {
    // Print out basic usage if user doesn't specify any options
    if (1 == argc) {
        print_basic_usage();
        return ParsingResult::Failure;
    }

    // Define general options
    po::options_description general_options("General Options");
    general_options.add_options()("help,h", "Print help");

    // Define output options
    std::string raw_dataset_id;
    po::options_description output_options("Output Options");
    // clang-format off
    output_options.add_options()(
            "create-table",
            po::bool_switch(&m_should_create_table),
            "Create the column metadata table if it doesn't exist"
    )(
            "dataset-id",
            po::value<std::string>(&raw_dataset_id)->value_name("ID"),
            "ID of the dataset for which the shared column metadata table should be populated"
    );
    // clang-format on
    clp::GlobalMetadataDBConfig metadata_db_config{output_options};

    // Define visible options
    po::options_description visible_options;
    visible_options.add(general_options);
    visible_options.add(output_options);

    std::string dataset_name;
    std::string archive_path;
    po::options_description positional_options;
    // clang-format off
    positional_options.add_options()(
            "dataset-name",
            po::value<std::string>(&dataset_name),
            "Name of the dataset for which the column metadata table should be populated"
    )(
            "archive-path",
            po::value<std::string>(&archive_path),
            "Path to an archive"
    );
    // clang-format on
    po::positional_options_description positional_options_description;
    positional_options_description.add("dataset-name", 1);
    positional_options_description.add("archive-path", 1);
    po::positional_options_description dataset_id_mode_positional_options_description;
    dataset_id_mode_positional_options_description.add("archive-path", 1);

    // Aggregate all options
    po::options_description all_options;
    all_options.add(general_options);
    all_options.add(output_options);
    all_options.add(positional_options);

    // Parse options
    try {
        // Parse options specified on the command line
        auto const parse_command_line
                = [&](
                          po::positional_options_description const& positional_description
                  ) -> po::parsed_options {
            return po::command_line_parser(argc, argv)
                    .options(all_options)
                    .positional(positional_description)
                    .run();
        };
        auto parsed{parse_command_line(positional_options_description)};
        auto const is_dataset_id_specified{
                std::ranges::any_of(parsed.options, [](auto const& option) -> bool {
                    return "dataset-id" == option.string_key;
                })
        };
        if (is_dataset_id_specified) {
            parsed = parse_command_line(dataset_id_mode_positional_options_description);
        }
        po::variables_map parsed_command_line_options;
        store(parsed, parsed_command_line_options);

        notify(parsed_command_line_options);

        // Handle --help
        if (parsed_command_line_options.count("help")) {
            if (argc > 2) {
                SPDLOG_WARN("Ignoring all options besides --help.");
            }

            print_basic_usage();

            std::cerr << visible_options << std::endl;
            return ParsingResult::InfoCommand;
        }

        // Validate required parameters
        if (is_dataset_id_specified) {
            if (parsed_command_line_options.contains("dataset-name")) {
                throw std::invalid_argument("--dataset-id cannot be used with a dataset name.");
            }
            if (m_should_create_table) {
                throw std::invalid_argument("--dataset-id cannot be used with --create-table.");
            }
            m_dataset.emplace<DatasetId>(parse_dataset_id(raw_dataset_id));
        } else {
            if (dataset_name.empty()) {
                throw std::invalid_argument("Dataset name not specified or empty.");
            }
            m_dataset.emplace<std::string>(std::move(dataset_name));
        }
        if (archive_path.empty()) {
            throw std::invalid_argument("Archive path not specified or empty.");
        }
        m_archive_path = get_path_object_for_raw_path(archive_path);

        // Initialize and validate global metadata DB config
        if (clp::GlobalMetadataDBConfig::MetadataDBType::MySQL
            != metadata_db_config.get_metadata_db_type())
        {
            SPDLOG_ERROR(
                    "Invalid metadata database type for {}; only supported type is MySQL.",
                    m_program_name
            );
            return ParsingResult::Failure;
        }
        metadata_db_config.read_credentials_from_env_if_needed();
        metadata_db_config.validate();
        m_metadata_db_config = std::move(metadata_db_config);
    } catch (std::exception& e) {
        SPDLOG_ERROR("{}", e.what());
        print_basic_usage();
        return ParsingResult::Failure;
    }

    return ParsingResult::Success;
}

void CommandLineArguments::print_basic_usage() const {
    std::cerr << "Usage: " << get_program_name() << " [OPTIONS] DATASET_NAME ARCHIVE_PATH\n"
              << "       " << get_program_name() << " [OPTIONS] --dataset-id ID ARCHIVE_PATH"
              << std::endl;
}
}  // namespace clp_s::indexer
