#ifndef CLP_S_INDEXER_DATASETIDENTIFIER_HPP
#define CLP_S_INDEXER_DATASETIDENTIFIER_HPP

#include <cstdint>
#include <string>
#include <variant>

namespace clp_s::indexer {
/**
 * A dataset's ID in the datasets table. Valid IDs start at 1.
 */
using DatasetId = uint16_t;

/**
 * Identifier of the dataset to index, which determines the table that stores its column metadata:
 * - A name selects the dataset's own column metadata table.
 * - An ID selects the column metadata table shared by all datasets.
 */
using DatasetIdentifier = std::variant<std::string, DatasetId>;
}  // namespace clp_s::indexer

#endif  // CLP_S_INDEXER_DATASETIDENTIFIER_HPP
