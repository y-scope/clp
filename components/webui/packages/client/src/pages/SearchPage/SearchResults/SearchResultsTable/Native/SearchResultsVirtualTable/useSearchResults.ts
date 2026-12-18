import {useEffect} from "react";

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
 * Streams native hits into the search store while the request is unfinished.
 *
 * @return The visible rows, including rows received before an interruption.
 */
const useSearchResults = () => {
    const hits = useSearchStore((state) => state.hits);
    const searchJobId = useSearchStore((state) => state.searchJobId);
    const streamJobId = "streaming" === hits?.status ?
        searchJobId :
        null;

    const snapshot = useQueryResults<SearchResult>(apiClient, streamJobId, {
        onDone: (jobId, results) => {
            useSearchStore.getState().finishNativeStream(jobId, {
                hits: {status: "done", results: results},
            });
        },
        onError: (err, jobId, results) => {
            console.error("Failed to stream search results:", err);
            useSearchStore.getState().finishNativeStream(jobId, {
                hits: {status: "failed", results: results},
            });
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

    useEffect(() => {
        if (null !== streamJobId && null !== snapshot) {
            useSearchStore.getState().updateNativeHits(streamJobId, snapshot);
        }
    }, [
        streamJobId,
        snapshot,
    ]);

    return hits?.results ?? [];
};

export {useSearchResults};
