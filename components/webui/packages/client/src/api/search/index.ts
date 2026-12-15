import {
    type components,
    createApiClient,
    type paths,
} from "@webui/api-client";

import {createApiError} from "../utils";


type Aggregation = components["schemas"]["Aggregation"];

type QueryConfig = paths["/query"]["post"]["requestBody"]["content"]["application/json"];

const API_SERVER_BASE_URL = "/api/v1";

const apiClient = createApiClient({baseUrl: API_SERVER_BASE_URL});

/**
 * Submits a query job to the API server.
 *
 * @param queryConfig
 * @return The ID of the newly created query job.
 * @throws {Error} If the request fails or the API server returns an unexpected response.
 */
const submitQuery = async (queryConfig: QueryConfig): Promise<number> => {
    console.log("Submitting query:", JSON.stringify(queryConfig));

    // eslint-disable-next-line new-cap
    const {data, error, response} = await apiClient.POST("/query", {body: queryConfig});
    if ("undefined" === typeof data) {
        throw createApiError("Failed to submit query", response, error);
    }

    const jobId = Number(data.query_results_uri.split("/").pop());
    if (false === Number.isInteger(jobId)) {
        throw new Error(`Unexpected query results URI: ${data.query_results_uri}`);
    }

    return jobId;
};

/**
 * Cancels a previously submitted query job on the API server.
 *
 * @param queryJobId
 * @throws {Error} If the request fails.
 */
const cancelQuery = async (queryJobId: number): Promise<void> => {
    console.log("Cancelling query job:", queryJobId);

    // eslint-disable-next-line new-cap
    const {error, response} = await apiClient.DELETE("/query/{query_job_id}", {
        params: {path: {query_job_id: queryJobId}},
    });

    if (false === response.ok) {
        throw createApiError(`Failed to cancel query job ${queryJobId}`, response, error);
    }
};

export type {
    Aggregation,
    QueryConfig,
};
export {
    apiClient,
    cancelQuery,
    submitQuery,
};
