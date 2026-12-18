import {
    DEFAULT_MAX_NUM_SEARCH_RESULTS,
    MAX_NUM_SEARCH_RESULTS,
} from "@webui/common/schemas/search";


/**
 * Available options for the maximum number of search results.
 */
/* eslint-disable no-magic-numbers */
const MAX_RESULTS_OPTIONS = [
    10,
    50,
    100,
    500,
    DEFAULT_MAX_NUM_SEARCH_RESULTS,
    5000,
    MAX_NUM_SEARCH_RESULTS,
] as const;
/* eslint-enable no-magic-numbers */

/**
 * Search UI states.
 */
enum SEARCH_UI_STATE {
    /**
     * Default state when client starts and there is no active query.
     */
    DEFAULT,

    /**
     * When query is submitted, but the server has not yet responded with a query ID.
     */
    QUERY_ID_PENDING,

    /**
     * After the client receives the query ID, while the query is running.
     */
    QUERYING,

    /**
     * When the query is complete, or a Presto query was cancelled.
     */
    DONE,

    /**
     * When the query failed due to an error.
     */
    FAILED,

    /**
     * The API accepted the cancellation request for a native query.
     */
    CANCELLATION_REQUESTED,
}

export {
    MAX_RESULTS_OPTIONS,
    SEARCH_UI_STATE,
};
