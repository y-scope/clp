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
 * Converts a failed API response into a user-facing error.
 *
 * @param action
 * @param response
 * @param error
 * @return An error safe to display to the user.
 */
const createApiError = (action: string, response: Response, error: unknown): Error => {
    const mediaType = response.headers.get("content-type")?.split(";", 1)[0]?.trim().toLowerCase();

    if (HTTP_STATUS_BAD_REQUEST <= response.status &&
        HTTP_STATUS_INTERNAL_SERVER_ERROR > response.status &&
        "application/problem+json" === mediaType &&
        null !== error && "object" === typeof error && "detail" in error &&
        "string" === typeof error.detail && "" !== error.detail
    ) {
        return new Error(`${action}: ${error.detail}`);
    }

    return new Error(`${action}: HTTP ${response.status}`);
};

export type {
    ApiClient,
    components,
    paths,
};
export {
    createApiClient,
    createApiError,
};
