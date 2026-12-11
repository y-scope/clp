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
        onDone: (jobId) => {
            useSearchStore.getState().completeNativeOutput(jobId, {type: "timeline"});
        },
        onError: (err, jobId) => {
            console.error("Failed to stream aggregation results:", err);
            useSearchStore.getState().failNativeOutput(jobId);
        },
    });
};

export {useAggregationResults};
