import type {components} from "@webui/api-client";
import {CLP_DEFAULT_DATASET_NAME} from "@webui/common/config";
import type {
    S3ScannerConfig,
    S3ScannerCreation,
    S3ScannerJob,
} from "@webui/common/schemas/ingestion";
import axios, {isAxiosError} from "axios";

import {apiClient} from "../search";
import {createApiError} from "../utils";


type IngestionMetadata = components["schemas"]["IngestionMetadata"];

type CompressionBatch = components["schemas"]["CompressionBatch"];

type BatchPage = components["schemas"]["CompressionBatchPage"];

/**
 * Retrieves ingestion jobs, newest first.
 *
 * @return
 */
const fetchIngestionJobs = async (): Promise<IngestionMetadata[]> => {
    // eslint-disable-next-line new-cap
    const {data, error, response} = await apiClient.GET("/metadata/ingestion_jobs", {});
    if ("undefined" === typeof data) {
        throw createApiError("Failed to fetch ingestion jobs", response, error);
    }

    return data;
};

/**
 * Retrieves a page anchored at the last displayed compression job.
 *
 * @param jobId
 * @param beforeId
 * @return One page of the ingestion job's compression jobs.
 */
const fetchCompressionBatches = async (jobId: number, beforeId?: number): Promise<BatchPage> => {
    // eslint-disable-next-line new-cap
    const {data, error, response} = await apiClient.GET(
        "/metadata/ingestion_jobs/{job_id}/compression_jobs",
        {params: {
            path: {job_id: jobId},
            query: "undefined" === typeof beforeId ?
                {} :
                {before_id: beforeId},
        }},
    );

    if ("undefined" === typeof data) {
        throw createApiError(`Failed to fetch compression jobs for #${jobId}`, response, error);
    }

    return data;
};

/**
 * Submits one scanner request without retrying an uncertain creation outcome.
 *
 * @param payload
 * @return The created scanner's ID.
 */
const submitS3Scanner = async (payload: S3ScannerCreation): Promise<S3ScannerJob> => {
    const config: S3ScannerConfig = {
        bucket_name: payload.bucket,
        dataset: payload.dataset || CLP_DEFAULT_DATASET_NAME,
        key_prefix: payload.keyPrefix,
        region: payload.region,
        ...(true !== payload.unstructured && payload.timestampKey ?
            {timestamp_key: payload.timestampKey} :
            {}),
        unstructured: payload.unstructured ?? false,
    };

    try {
        const {data} = await axios.post<S3ScannerJob>("/api/log-ingestor/s3_scanner", config);

        return data;
    } catch (error: unknown) {
        if (isAxiosError<{message?: string}>(error) && error.response?.data.message) {
            throw new Error(error.response.data.message);
        }

        throw new Error("Could not confirm scanner creation. Check the ingestor before retrying.");
    }
};


export type {
    CompressionBatch, IngestionMetadata,
};
export {
    fetchCompressionBatches, fetchIngestionJobs, submitS3Scanner,
};
