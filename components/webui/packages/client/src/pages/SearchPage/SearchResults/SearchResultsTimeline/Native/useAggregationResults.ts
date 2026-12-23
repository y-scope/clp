import {useTimelineResults} from "@webui/api-client/useTimelineResults";

import {apiClient} from "../../../../../api/search";
import useSearchStore from "../../../SearchState/index";


/**
 * Streams aggregation results from the API server.
 *
 * @param aggregationJobId
 * @return
 */
const useAggregationResults = (aggregationJobId: string | null) => {
    return useTimelineResults(apiClient, aggregationJobId, {
        onDone: (jobId, results) => {
            useSearchStore.getState().finishNativeStream(jobId, {
                timeline: {status: "done", results: results},
            });
        },
        onError: (err, jobId) => {
            console.error("Failed to stream aggregation results:", err);
            useSearchStore.getState().finishNativeStream(jobId, {timeline: {status: "failed"}});
        },
    });
};

export {useAggregationResults};
