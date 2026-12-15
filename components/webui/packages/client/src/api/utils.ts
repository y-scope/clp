import {getProblemDetail} from "@webui/api-client";


const HTTP_STATUS_GATEWAY_TIMEOUT = 504;

/**
 * Converts a failed API response into a user-facing error.
 *
 * @param action
 * @param response
 * @param error
 * @return An error safe to display to the user.
 */
const createApiError = (action: string, response: Response, error: unknown): Error => {
    if (HTTP_STATUS_GATEWAY_TIMEOUT === response.status) {
        return new Error(`${action}: Request timed out. Try again later.`);
    }
    const detail = getProblemDetail(response, error);

    return new Error(detail ?
        `${action}: ${detail}` :
        `${action}: HTTP ${response.status}`);
};

export {createApiError};
