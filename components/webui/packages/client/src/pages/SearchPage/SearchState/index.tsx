import {DEFAULT_MAX_NUM_SEARCH_RESULTS} from "@webui/common/schemas/search";
import {message} from "antd";
import {Dayjs} from "dayjs";
import {create} from "zustand";

import type {
    TimelineBucket,
    TimelineConfig,
} from "../../../components/ResultsTimeline/typings";
import {downloadTextFile} from "../../../utils/download";
import {
    DEFAULT_TIME_RANGE,
    DEFAULT_TIME_RANGE_OPTION,
    TIME_RANGE_OPTION,
} from "../SearchControls/TimeRangeInput/utils";
import type {SearchResult} from "../SearchResults/SearchResultsTable/Native/typings";
import {
    formatExportFilenameTimestamp,
    formatResultAsJsonl,
} from "../SearchResults/SearchResultsTable/Native/utils";
import {computeTimelineConfig} from "../SearchResults/SearchResultsTimeline/utils";
import {SEARCH_UI_STATE} from "./typings";


/**
 * Default values of the search state.
 */
const SEARCH_STATE_DEFAULT = Object.freeze({
    aggregationJobId: null,
    hits: null,
    maxNumResults: DEFAULT_MAX_NUM_SEARCH_RESULTS,
    numSearchResultsMetadata: 0,
    numSearchResultsTable: 0,
    numSearchResultsTimeline: 0,
    queryIsCaseSensitive: false,
    queryString: "",
    searchJobId: null,
    searchUiState: SEARCH_UI_STATE.DEFAULT,
    selectedDatasets: [],
    submittedMaxNumResults: DEFAULT_MAX_NUM_SEARCH_RESULTS,
    timeRange: DEFAULT_TIME_RANGE,
    timeRangeOption: DEFAULT_TIME_RANGE_OPTION,
    timeline: null,
    timelineConfig: computeTimelineConfig(DEFAULT_TIME_RANGE),
});

type NativeTimelineResult =
    {status: "done"; results: TimelineBucket[]} | {status: "failed"};

type NativeQueryOutput =
    {hits: {status: "done" | "failed"; results: SearchResult[]}} | {timeline: NativeTimelineResult};

interface NativeSearchHits {
    status: "streaming" | "done" | "failed";
    results: SearchResult[];
}

interface SearchState {
    /**
     * Unique ID from the database for the aggregation job.
     */
    aggregationJobId: string | null;

    hits: NativeSearchHits | null;

    /**
     * Maximum number of search results to retrieve.
     */
    maxNumResults: number;

    /**
     * The number of search results from server metadata.
     */
    numSearchResultsMetadata: number;

    /**
     * The number of search table results.
     */
    numSearchResultsTable: number;

    /**
     * The number of timeline results.
     */
    numSearchResultsTimeline: number;

    /**
     * Whether the query is case sensitive.
     */
    queryIsCaseSensitive: boolean;

    /**
     * The search query string.
     */
    queryString: string;

    /**
     * Unique ID from the database for the search job.
     */
    searchJobId: string | null;

    /**
     * UI state of search page.
     */
    searchUiState: SEARCH_UI_STATE;

    /**
     * Datasets currently selected in the UI dropdown.
     */
    selectedDatasets: string[];

    /**
     * Maximum number of search results submitted with the active query.
     */
    submittedMaxNumResults: number;

    /**
     * Time range for search query.
     */
    timeRange: [Dayjs, Dayjs];

    /**
     * Time range preset.
     */
    timeRangeOption: TIME_RANGE_OPTION;

    timeline: NativeTimelineResult | null;

    /**
     * Time range and bucket duration for the timeline. The timeline config should
     * only be updated when queries are submitted and not when the range picker
     * selection is changed.
     */
    timelineConfig: TimelineConfig;

    finishNativeStream: (jobId: string, output: NativeQueryOutput) => void;

    /**
     * Exports all search results as a JSONL file download.
     *
     * NOTE: Results are exported in the original cursor order (i.e., timestamp descending),
     * which may differ from the user's current table sort.
     */
    handleSearchResultsExport: () => void;

    setNativeSearchJob: (jobId: string, maxNumResults: number) => void;
    startNativeSearch: () => void;
    updateAggregationJobId: (id: string | null) => void;
    updateMaxNumResults: (max: number) => void;
    updateNativeHits: (jobId: string, results: SearchResult[]) => void;
    updateNumSearchResultsMetadata: (num: number) => void;
    updateNumSearchResultsTable: (num: number) => void;
    updateNumSearchResultsTimeline: (num: number) => void;
    updateQueryIsCaseSensitive: (newValue: boolean) => void;
    updateQueryString: (query: string) => void;
    updateSearchJobId: (id: string | null) => void;
    updateSearchUiState: (state: SEARCH_UI_STATE) => void;
    updateSelectedDatasets: (datasets: string[]) => void;
    updateTimeRange: (range: [Dayjs, Dayjs]) => void;
    updateTimeRangeOption: (option: TIME_RANGE_OPTION) => void;
    updateTimelineConfig: (config: TimelineConfig) => void;
}

const useSearchStore = create<SearchState>((set, get) => ({
    ...SEARCH_STATE_DEFAULT,

    finishNativeStream: (jobId, output) => {
        const state = get();
        if (jobId !== state.searchJobId || null === state.hits) {
            return;
        }

        let {hits, timeline, searchUiState} = state;
        if ("hits" in output) {
            const {status, results} = output.hits;
            hits = "failed" === status && results.length <= hits.results.length ?
                {...hits, status} :
                output.hits;
        } else {
            ({timeline} = output);
        }
        if (
            SEARCH_UI_STATE.QUERYING === searchUiState &&
            "streaming" !== hits.status &&
            null !== timeline
        ) {
            searchUiState = "failed" === hits.status || "failed" === timeline.status ?
                SEARCH_UI_STATE.FAILED :
                SEARCH_UI_STATE.DONE;
        }

        const numSearchResultsTable = hits.results.length;
        set({hits, numSearchResultsTable, searchUiState, timeline});
    },
    handleSearchResultsExport: () => {
        const {hits} = get();
        if ("done" !== hits?.status || 0 === hits.results.length) {
            return;
        }

        try {
            downloadTextFile(
                hits.results.map((r) => `${formatResultAsJsonl(r)}\n`),
                `clp-search-results-${formatExportFilenameTimestamp()}.jsonl`
            );
            message.success(`Exported ${hits.results.length} results`);
        } catch (e) {
            message.error("Failed to export results");
            console.error(e);
        }
    },
    setNativeSearchJob: (jobId, maxNumResults) => {
        set({
            aggregationJobId: jobId,
            hits: {status: "streaming", results: []},
            numSearchResultsTable: 0,
            searchJobId: jobId,
            searchUiState: SEARCH_UI_STATE.QUERYING,
            submittedMaxNumResults: maxNumResults,
        });
    },
    startNativeSearch: () => {
        set({
            aggregationJobId: SEARCH_STATE_DEFAULT.aggregationJobId,
            hits: SEARCH_STATE_DEFAULT.hits,
            numSearchResultsMetadata: SEARCH_STATE_DEFAULT.numSearchResultsMetadata,
            numSearchResultsTable: SEARCH_STATE_DEFAULT.numSearchResultsTable,
            numSearchResultsTimeline: SEARCH_STATE_DEFAULT.numSearchResultsTimeline,
            searchJobId: SEARCH_STATE_DEFAULT.searchJobId,
            searchUiState: SEARCH_UI_STATE.QUERY_ID_PENDING,
            timeline: SEARCH_STATE_DEFAULT.timeline,
        });
    },
    updateAggregationJobId: (id) => {
        set({aggregationJobId: id});
    },
    updateMaxNumResults: (max) => {
        set({maxNumResults: max});
    },
    updateNativeHits: (jobId, results) => {
        const {searchJobId, hits} = get();
        if (
            jobId !== searchJobId ||
            "streaming" !== hits?.status ||
            results.length <= hits.results.length
        ) {
            return;
        }

        set({
            hits: {status: "streaming", results: results},
            numSearchResultsTable: results.length,
        });
    },
    updateNumSearchResultsMetadata: (num) => {
        set({numSearchResultsMetadata: num});
    },
    updateNumSearchResultsTable: (num) => {
        set({numSearchResultsTable: num});
    },
    updateNumSearchResultsTimeline: (num) => {
        set({numSearchResultsTimeline: num});
    },
    updateQueryIsCaseSensitive: (newValue) => {
        set({queryIsCaseSensitive: newValue});
    },
    updateQueryString: (query) => {
        set({queryString: query});
    },
    updateSearchJobId: (id) => {
        set({searchJobId: id});
    },
    updateSearchUiState: (state) => {
        set({searchUiState: state});
    },
    updateSelectedDatasets: (datasets) => {
        set({selectedDatasets: datasets});
    },
    updateTimeRange: (range) => {
        set({timeRange: range});
    },
    updateTimeRangeOption: (option) => {
        set({timeRangeOption: option});
    },
    updateTimelineConfig: (config) => {
        set({timelineConfig: config});
    },
}));


export {SEARCH_STATE_DEFAULT};
export default useSearchStore;
