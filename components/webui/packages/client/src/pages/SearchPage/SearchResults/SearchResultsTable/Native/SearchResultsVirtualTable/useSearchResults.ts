import {useQueryResults} from "@webui/api-client/useQueryResults";

import {apiClient} from "../../../../../../api/search";
import useSearchStore from "../../../../SearchState/index";
import type {SearchResult} from "../typings";


interface ClpSearchResultId {
    log_event_idx: number;
    orig_file_id: string;
}

interface ClpSSearchResultId {
    archive_id: string;
    log_event_idx: number;
}

type SearchResultWithoutId = Omit<
    SearchResult,
    "_id" | "archive_id" | "log_event_idx" | "orig_file_id"
>;

type RawSearchResult =
    (SearchResultWithoutId & {
        _id: ClpSearchResultId;
    }) |
    (SearchResultWithoutId & {
        _id: ClpSSearchResultId;
    });


/**
 * Streams native search results from the API server as soon as they are available.
 *
 * @param searchJobId
 * @return
 */
const useSearchResults = (searchJobId: string | null) => {
    return useQueryResults<SearchResult>(apiClient, searchJobId, {
        // Sort by timestamp (desc) to match the previous MongoDB cursor ordering.
        compareFn: (a, b) => b.timestamp - a.timestamp,
        earlyHits: true,
        onDone: (jobId, results) => {
            useSearchStore.getState().completeNativeOutput(jobId, {type: "hits", results: results});
        },
        onError: (err, jobId) => {
            console.error("Failed to stream search results:", err);
            useSearchStore.getState().failNativeOutput(jobId);
        },
        parse: (data) => {
            const doc = JSON.parse(data) as RawSearchResult;

            if ("orig_file_id" in doc._id) {
                return {
                    ...doc,
                    _id: JSON.stringify(doc._id),
                    archive_id: "",
                    log_event_idx: doc._id.log_event_idx,
                    orig_file_id: doc._id.orig_file_id,
                };
            }

            return {
                ...doc,
                _id: JSON.stringify(doc._id),
                archive_id: doc._id.archive_id,
                log_event_idx: doc._id.log_event_idx,
                orig_file_id: "",
            };
        },
        rawDocs: true,
        sorted: true,
    });
};

export {useSearchResults};
