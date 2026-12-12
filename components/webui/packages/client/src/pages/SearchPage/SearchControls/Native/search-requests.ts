import {CLP_STORAGE_ENGINES} from "@webui/common/config";
import {type QueryJobCreation} from "@webui/common/schemas/search";
import {message} from "antd";

import {
    cancelQuery,
    type QueryConfig,
    submitQuery,
} from "../../../../api/search";
import {SETTINGS_STORAGE_ENGINE} from "../../../../config";
import useSearchStore, {SEARCH_STATE_DEFAULT} from "../../SearchState";
import {SEARCH_UI_STATE} from "../../SearchState/typings";
import {unquoteString} from "./utils";


/**
 * Builds an API server query config from a query job creation payload.
 *
 * @param payload
 * @return
 */
const buildQueryConfig = (payload: QueryJobCreation): QueryConfig => ({
    // Buffer results in the results cache (MongoDB) so that the results contain structured metadata
    // (e.g., timestamps and original file paths).
    output: {
        aggregation: {
            bucket_size_millisecs: payload.timeRangeBucketSizeMillis,
            type: "count_by_time",
        },
        max_num_results: payload.maxNumResults ?? null,
        type: "results_cache",
    },
    query: {
        datasets: payload.datasets,
        ignore_case: payload.ignoreCase,
        query_string: payload.queryString,
        time_range: {
            begin_timestamp_millisecs: payload.timestampBegin,
            end_timestamp_millisecs: payload.timestampEnd,
        },
    },
});

/**
 * Submits a query job that produces search results and count-by-time timeline buckets.
 *
 * @param payload
 */
const handleQuerySubmit = (payload: QueryJobCreation) => {
    const store = useSearchStore.getState();

    if (
        SEARCH_UI_STATE.QUERY_ID_PENDING === store.searchUiState ||
        SEARCH_UI_STATE.QUERYING === store.searchUiState
    ) {
        console.error("Cannot submit query while existing query is in progress.");

        return;
    }

    if (CLP_STORAGE_ENGINES.CLP === SETTINGS_STORAGE_ENGINE) {
        try {
            // Some users wrap their query strings in double quotes (perhaps for clarity or because
            // they think it's required to keep spaces in the query string), so we need to unquote
            // the query string if it's quoted.
            payload.queryString = unquoteString(payload.queryString, '"', "\\");
            if ("" === payload.queryString) {
                message.error("Query string cannot be empty.");

                return;
            }
        } catch (e: unknown) {
            message.error(`Error processing query string: ${e instanceof Error ?
                e.message :
                String(e)}`);

            return;
        }
    }

    store.startNativeSearch();

    submitQuery(buildQueryConfig(payload))
        .then((jobId) => {
            useSearchStore.setState({
                aggregationJobId: jobId.toString(),
                searchJobId: jobId.toString(),
                searchUiState: SEARCH_UI_STATE.QUERYING,
                submittedMaxNumResults:
                    payload.maxNumResults ?? SEARCH_STATE_DEFAULT.submittedMaxNumResults,
            });
            console.debug("Search and timeline job created:", jobId);
        })
        .catch((err: unknown) => {
            console.error("Failed to submit query:", err);
            store.updateSearchUiState(SEARCH_UI_STATE.FAILED);
        });
};

/**
 * Cancels an ongoing search query on the API server.
 *
 * @param jobId
 */
const handleQueryCancel = (jobId: number) => {
    const store = useSearchStore.getState();

    if (
        SEARCH_UI_STATE.QUERYING !== store.searchUiState ||
        jobId.toString() !== store.searchJobId
    ) {
        console.error("Cannot cancel query if there is no ongoing query.");

        return;
    }

    cancelQuery(jobId)
        .then(() => {
            if (jobId.toString() === useSearchStore.getState().searchJobId) {
                store.updateSearchUiState(SEARCH_UI_STATE.CANCELLED);
            }
            console.debug("Query cancelled successfully");
        })
        .catch((err: unknown) => {
            console.error("Failed to cancel query:", err);
        });
};


export {
    handleQueryCancel,
    handleQuerySubmit,
};
