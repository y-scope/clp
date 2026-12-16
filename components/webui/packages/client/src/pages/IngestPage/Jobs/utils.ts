import {CLP_STORAGE_ENGINES} from "@webui/common/config";
import {CompressionJobInputType} from "@webui/common/schemas/compression";
import dayjs from "dayjs";
import relativeTime from "dayjs/plugin/relativeTime";

import type {
    CompressionMetadata,
    CompressionMetadataDisplayConfig,
} from "../../../api/compress-metadata";
import type {
    CompressionBatch,
    IngestionMetadata,
} from "../../../api/ingest";
import {SETTINGS_STORAGE_ENGINE} from "../../../config";
import {JobData} from "../Jobs/typings";
import {formatSizeInBytes} from "./units";


dayjs.extend(relativeTime);

/**
 * Formats the source and buffer age as of the last successful refresh.
 *
 * @param job
 * @param updatedAt
 * @return
 */
const mapIngestionJobResponseToTableData = (job: IngestionMetadata, updatedAt: number) => {
    const {config, id, oldest_buffered_ts: oldest} = job;
    const scanner = "S3Scanner" in config;
    const source = scanner ?
        config.S3Scanner :
        config.SqsListener;

    return {
        ...job,
        dataset: source.dataset,
        jobName: `${scanner ?
            "S3 scanner" :
            "SQS listener"} #${id}`,
        path: `s3://${source.bucket_name}/${source.key_prefix}`,
        waitTime: oldest ?
            dayjs(oldest).from(updatedAt, true) :
            null,
    };
};

/**
 * Remove the provided prefix from a path if present.
 *
 * @param path
 * @param prefix
 * @return
 */
const stripPrefix = (path: string, prefix: string): string => {
    if (false === path.startsWith(prefix)) {
        return path;
    }

    const trimmedPath = path.slice(prefix.length);
    return trimmedPath;
};

/**
 * Extract an array of paths/keys from the IO input config.
 *
 * @param clpIoConfig
 * @return
 */
const extractPathsFromInput = (clpIoConfig: CompressionMetadataDisplayConfig): string[] => {
    const {input} = clpIoConfig;

    if (CompressionJobInputType.FS === input.type ||

        // Fallback for legacy/partial payloads that include paths but omit the FS type
        ("undefined" !== typeof input.paths_to_compress && null !== input.paths_to_compress)) {
        const paths = input.paths_to_compress ?? [];
        const prefixToRemove = input.path_prefix_to_remove;
        if (prefixToRemove) {
            return paths.map((path) => stripPrefix(path, prefixToRemove));
        }

        return paths;
    }

    // eslint-disable-next-line no-warning-comments
    // TODO: Add support to parse S3 paths; may need a bucket prefix from the CLP config.

    return [];
};

/**
 * Extracts dataset and paths from a job's display config.
 *
 * @param clpIoConfig
 * @return
 */
const extractDataFromIoConfig = (clpIoConfig: CompressionMetadataDisplayConfig): {
    dataset: string | null;
    paths: string[];
} => {
    const dataset = CLP_STORAGE_ENGINES.CLP_S === SETTINGS_STORAGE_ENGINE ?
        clpIoConfig.input.dataset ?? null :
        null;
    const paths = extractPathsFromInput(clpIoConfig);
    return {dataset, paths};
};

/**
 * Uses elapsed time for jobs still running.
 *
 * @param props
 * @param props.compressed_size
 * @param props.duration
 * @param props.start_time
 * @param props.uncompressed_size
 * @return Display sizes and throughput for a compression job.
 */
const formatCompressionStats = ({
    compressed_size: compressedSize,
    duration,
    start_time: startTime,
    uncompressed_size: uncompressedSize,
}: Pick<CompressionBatch, "compressed_size" | "duration" | "start_time" | "uncompressed_size">) => {
    let uncompressedSizeText = "";
    let compressedSizeText = "";
    let speedText = "";

    let jobDuration = duration ?? null;
    if (null === jobDuration) {
        if ("undefined" !== typeof startTime && null !== startTime) {
            jobDuration = dayjs().unix() - dayjs(startTime).unix();
        } else {
            speedText = "N/A";
        }
    }

    if (false === isNaN(uncompressedSize) && 0 !== uncompressedSize) {
        uncompressedSizeText = formatSizeInBytes(uncompressedSize, false);
    }

    if (false === isNaN(compressedSize) && 0 !== compressedSize) {
        compressedSizeText = formatSizeInBytes(compressedSize, false);
    }

    if (false === isNaN(uncompressedSize) &&
        0 !== uncompressedSize &&
        null !== jobDuration &&
        0 < jobDuration
    ) {
        speedText = `${formatSizeInBytes(uncompressedSize / jobDuration, false)}/s`;
    }

    return {
        compressedSize: compressedSizeText,
        dataIngested: uncompressedSizeText,
        speed: speedText,
    };
};

/**
 * Converts compression metadata to a table row.
 *
 * @param job
 * @return The compression job table row.
 */
const mapCompressionJobResponseToTableData = (job: CompressionMetadata): JobData => ({
    ...extractDataFromIoConfig(job.clp_config),
    ...formatCompressionStats(job),
    jobId: String(job._id),
    key: String(job._id),
    status: job.status,
    statusMessage: job.status_msg,
});

export {
    formatCompressionStats,
    mapCompressionJobResponseToTableData,
    mapIngestionJobResponseToTableData,
};
