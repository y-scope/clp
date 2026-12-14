import {Type} from "@sinclair/typebox";


/**
 * Dataset name validation constants matching `clp_package_utils.general.validate_dataset_name`.
 * - Pattern: only alphanumeric characters and underscores.
 * - Max length: matching `DATASET_NAME_MAX_LEN` in `clp_package_utils.general`.
 */
const DATASET_NAME_PATTERN = "^\\w+$";
const DATASET_NAME_MAX_LEN = 44;

/**
 * TypeBox schema for dataset name validation.
 */
const DatasetNameSchema = Type.String({
    pattern: DATASET_NAME_PATTERN,
    maxLength: DATASET_NAME_MAX_LEN,
});

/**
 * Matching the `InputType` class in `job_orchestration.scheduler.job_config`.
 */
enum CompressionJobInputType {
    FS = "fs",
    S3 = "s3",
    S3_OBJECT_METADATA = "s3_object_metadata",
}

export {
    CompressionJobInputType,
    DATASET_NAME_MAX_LEN,
    DATASET_NAME_PATTERN,
    DatasetNameSchema,
};
