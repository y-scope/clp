#include <cstdlib>
#include <string>
#include <string_view>
#include <variant>
#include <vector>

#include <catch2/catch_message.hpp>
#include <catch2/catch_test_macros.hpp>
#include <catch2/generators/catch_generators.hpp>

#include <clp_s/indexer/CommandLineArguments.hpp>
#include <clp_s/indexer/DatasetIdentifier.hpp>

#include "LogSuppressor.hpp"

namespace clp_s::indexer::test {
namespace {
constexpr std::string_view cProgramName{"indexer"};
constexpr std::string_view cDatasetName{"test_dataset"};
constexpr std::string_view cArchivePath{"/archives/test-archive"};

/**
 * Sets the database credentials' environment variables so long as it's instantiated.
 */
class DbCredentialsEnvSetter {
public:
    // Constructors
    DbCredentialsEnvSetter() {
        // Silence the check since this class won't be used in a multithreaded context.
        // NOLINTBEGIN(concurrency-mt-unsafe)
        setenv("CLP_DB_USER", "test-user", 1);
        setenv("CLP_DB_PASS", "test-pass", 1);
        // NOLINTEND(concurrency-mt-unsafe)
    }

    // Delete copy constructor and assignment operator
    DbCredentialsEnvSetter(DbCredentialsEnvSetter const&) = delete;
    auto operator=(DbCredentialsEnvSetter const&) -> DbCredentialsEnvSetter& = delete;

    // Delete move constructor and assignment operator
    DbCredentialsEnvSetter(DbCredentialsEnvSetter&&) = delete;
    auto operator=(DbCredentialsEnvSetter&&) -> DbCredentialsEnvSetter& = delete;

    // Destructor
    ~DbCredentialsEnvSetter() {
        // Silence the check since this class won't be used in a multithreaded context.
        // NOLINTBEGIN(concurrency-mt-unsafe)
        unsetenv("CLP_DB_USER");
        unsetenv("CLP_DB_PASS");
        // NOLINTEND(concurrency-mt-unsafe)
    }
};

/**
 * Parses the given arguments, in addition to the program name and `--db-type mysql`.
 *
 * @param command_line_arguments
 * @param args
 * @return Forwards `CommandLineArguments::parse_arguments`'s return values.
 */
[[nodiscard]] auto
parse_args(CommandLineArguments& command_line_arguments, std::vector<std::string> const& args)
        -> CommandLineArguments::ParsingResult;

auto parse_args(CommandLineArguments& command_line_arguments, std::vector<std::string> const& args)
        -> CommandLineArguments::ParsingResult {
    std::vector<char const*> argv{cProgramName.data(), "--db-type", "mysql"};
    for (auto const& arg : args) {
        argv.emplace_back(arg.c_str());
    }

    DbCredentialsEnvSetter const db_credentials_env_setter;
    LogSuppressor const log_suppressor;
    return command_line_arguments.parse_arguments(static_cast<int>(argv.size()), argv.data());
}
}  // namespace

TEST_CASE("indexer-command-line-arguments-dataset-name", "[indexer][CommandLineArguments]") {
    std::string const dataset_name{cDatasetName};
    std::string const archive_path{cArchivePath};
    auto const should_create_table{GENERATE(false, true)};

    std::vector<std::string> args{dataset_name, archive_path};
    if (should_create_table) {
        args.emplace_back("--create-table");
    }

    CommandLineArguments command_line_arguments{std::string{cProgramName}};
    REQUIRE((
            CommandLineArguments::ParsingResult::Success == parse_args(command_line_arguments, args)
    ));
    REQUIRE((DatasetIdentifier{dataset_name} == command_line_arguments.get_dataset()));
    REQUIRE((archive_path == command_line_arguments.get_archive_path().path));
    REQUIRE((should_create_table == command_line_arguments.should_create_table()));
}

TEST_CASE("indexer-command-line-arguments-dataset-id", "[indexer][CommandLineArguments]") {
    std::string const archive_path{cArchivePath};
    auto const dataset_id{GENERATE(DatasetId{1}, DatasetId{42}, DatasetId{65'535})};
    auto const raw_dataset_id{std::to_string(dataset_id)};
    auto const args{GENERATE_COPY(
            std::vector<std::string>{"--dataset-id", raw_dataset_id, archive_path},
            std::vector<std::string>{"--dataset-id=" + raw_dataset_id, archive_path},
            std::vector<std::string>{archive_path, "--dataset-id", raw_dataset_id}
    )};

    CommandLineArguments command_line_arguments{std::string{cProgramName}};
    REQUIRE((
            CommandLineArguments::ParsingResult::Success == parse_args(command_line_arguments, args)
    ));
    REQUIRE((DatasetIdentifier{dataset_id} == command_line_arguments.get_dataset()));
    REQUIRE((archive_path == command_line_arguments.get_archive_path().path));
    REQUIRE_FALSE(command_line_arguments.should_create_table());
}

TEST_CASE("indexer-command-line-arguments-invalid-dataset-id", "[indexer][CommandLineArguments]") {
    std::string const raw_dataset_id{GENERATE(
            "",
            "0",
            "-1",
            "-65535",
            "+1",
            "65536",
            "18446744073709551617",
            "1.0",
            "0x1",
            "1a",
            " 1",
            "1 ",
            "test_dataset"
    )};
    CAPTURE(raw_dataset_id);
    std::string const archive_path{cArchivePath};
    auto const args{GENERATE_COPY(
            std::vector<std::string>{"--dataset-id", raw_dataset_id, archive_path},
            std::vector<std::string>{"--dataset-id=" + raw_dataset_id, archive_path}
    )};

    CommandLineArguments command_line_arguments{std::string{cProgramName}};
    REQUIRE((
            CommandLineArguments::ParsingResult::Failure == parse_args(command_line_arguments, args)
    ));
}

TEST_CASE(
        "indexer-command-line-arguments-invalid-combinations",
        "[indexer][CommandLineArguments]"
) {
    std::string const dataset_name{cDatasetName};
    std::string const archive_path{cArchivePath};
    auto const args{GENERATE_COPY(
            // No dataset name
            std::vector<std::string>{archive_path},
            // No archive path
            std::vector<std::string>{"--dataset-id", "1"},
            // A dataset ID and a dataset name
            std::vector<std::string>{"--dataset-id", "1", dataset_name, archive_path},
            std::vector<std::string>{
                    "--dataset-id",
                    "1",
                    "--dataset-name",
                    dataset_name,
                    archive_path
            },
            // A dataset ID and `--create-table`
            std::vector<std::string>{"--dataset-id", "1", "--create-table", archive_path}
    )};

    CommandLineArguments command_line_arguments{std::string{cProgramName}};
    REQUIRE((
            CommandLineArguments::ParsingResult::Failure == parse_args(command_line_arguments, args)
    ));
}
}  // namespace clp_s::indexer::test
