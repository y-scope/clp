import createClient, {type ClientOptions} from "openapi-fetch";

import type {
    components,
    paths,
} from "./schema.js";


const HTTP_STATUS_BAD_REQUEST = 400;
const HTTP_STATUS_INTERNAL_SERVER_ERROR = 500;

/**
 * Creates a type-safe client for the CLP API server.
 *
 * @param clientOptions
 * @return
 */
const createApiClient = (clientOptions?: ClientOptions) => createClient<paths>(clientOptions);

type ApiClient = ReturnType<typeof createApiClient>;

/**
 * Returns the client-facing detail of a rejected request.
 *
 * @param response
 * @param error
 * @return The detail of a 4xx problem, if present.
 */
const getProblemDetail = (response: Response, error: unknown): string | null => {
    if (HTTP_STATUS_BAD_REQUEST <= response.status &&
        HTTP_STATUS_INTERNAL_SERVER_ERROR > response.status &&
        response.headers.get("content-type")?.includes("application/problem+json") &&
        null !== error && "object" === typeof error && "detail" in error &&
        "string" === typeof error.detail
    ) {
        return error.detail;
    }

    return null;
};

export type {
    ApiClient,
    components,
    paths,
};
export {
    createApiClient,
    getProblemDetail,
};
