import {DEFAULT_MAX_NUM_SEARCH_RESULTS} from "@webui/common/schemas/search";
import {message} from "antd";
import {Dayjs} from "dayjs";
import {create} from "zustand";

import {TimelineConfig} from "../../../components/ResultsTimeline/typings";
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
    hitsComplete: false,
    maxNumResults: DEFAULT_MAX_NUM_SEARCH_RESULTS,
    numSearchResultsMetadata: 0,
    numSearchResultsTable: 0,
    numSearchResultsTimeline: 0,
    queriedDatasets: [],
    queryIsCaseSensitive: false,
    queryString: "",
    searchJobId: null,
    searchResults: null as SearchResult[] | null,
    searchUiState: SEARCH_UI_STATE.DEFAULT,
    selectedDatasets: [],
    submittedMaxNumResults: DEFAULT_MAX_NUM_SEARCH_RESULTS,
    timeRange: DEFAULT_TIME_RANGE,
    timeRangeOption: DEFAULT_TIME_RANGE_OPTION,
    timelineComplete: false,
    timelineConfig: computeTimelineConfig(DEFAULT_TIME_RANGE),
});

type NativeQueryOutput =
    {type: "hits"; results: SearchResult[]} | {type: "timeline"};

interface SearchState {
    /**
     * Unique ID from the database for the aggregation job.
     */
    aggregationJobId: string | null;

    hitsComplete: boolean;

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
     * Datasets that were included in the most recently submitted query. Separate from
     * `selectedDatasets` so that post-submission UI changes don't affect in-flight query state.
     */
    queriedDatasets: string[];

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
     * Final native search results for export.
     */
    searchResults: SearchResult[] | null;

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

    timelineComplete: boolean;

    /**
     * Time range and bucket duration for the timeline. The timeline config should
     * only be updated when queries are submitted and not when the range picker
     * selection is changed.
     */
    timelineConfig: TimelineConfig;

    completeNativeOutput: (jobId: string, output: NativeQueryOutput) => void;
    failNativeOutput: (jobId: string) => void;

    /**
     * Exports all search results as a JSONL file download.
     *
     * NOTE: Results are exported in the original cursor order (i.e., timestamp descending),
     * which may differ from the user's current table sort.
     */
    handleSearchResultsExport: () => void;

    startNativeSearch: () => void;
    updateAggregationJobId: (id: string | null) => void;
    updateMaxNumResults: (max: number) => void;
    updateNumSearchResultsMetadata: (num: number) => void;
    updateNumSearchResultsTable: (num: number) => void;
    updateNumSearchResultsTimeline: (num: number) => void;
    updateQueriedDatasets: (datasets: string[]) => void;
    updateQueryIsCaseSensitive: (newValue: boolean) => void;
    updateQueryString: (query: string) => void;
    updateSearchJobId: (id: string | null) => void;
    updateSearchUiState: (state: SEARCH_UI_STATE) => void;
    updateSelectedDatasets: (datasets: string[]) => void;
    updateSubmittedMaxNumResults: (max: number) => void;
    updateTimeRange: (range: [Dayjs, Dayjs]) => void;
    updateTimeRangeOption: (option: TIME_RANGE_OPTION) => void;
    updateTimelineConfig: (config: TimelineConfig) => void;
}

const useSearchStore = create<SearchState>((set, get) => ({
    ...SEARCH_STATE_DEFAULT,

    completeNativeOutput: (jobId, output) => {
        const state = get();
        if (jobId !== state.searchJobId) {
            return;
        }

        const hitsComplete = state.hitsComplete || "hits" === output.type;
        const timelineComplete = state.timelineComplete || "timeline" === output.type;
        const searchUiState = hitsComplete && timelineComplete &&
            SEARCH_UI_STATE.QUERYING === state.searchUiState ?
            SEARCH_UI_STATE.DONE :
            state.searchUiState;

        set({
            hitsComplete,
            searchUiState,
            timelineComplete,
            ...("hits" === output.type && {
                numSearchResultsTable: output.results.length,
                searchResults: output.results,
            }),
        });
    },
    failNativeOutput: (jobId) => {
        const {searchJobId, searchUiState} = get();
        if (jobId === searchJobId && SEARCH_UI_STATE.QUERYING === searchUiState) {
            set({searchUiState: SEARCH_UI_STATE.FAILED});
        }
    },
    handleSearchResultsExport: () => {
        const {hitsComplete, searchResults} = get();
        if (false === hitsComplete || null === searchResults || 0 === searchResults.length) {
            return;
        }

        try {
            downloadTextFile(
                searchResults.map((r) => `${formatResultAsJsonl(r)}\n`),
                `clp-search-results-${formatExportFilenameTimestamp()}.jsonl`
            );
            message.success(`Exported ${searchResults.length} results`);
        } catch (e) {
            message.error("Failed to export results");
            console.error(e);
        }
    },
    startNativeSearch: () => {
        set({
            aggregationJobId: SEARCH_STATE_DEFAULT.aggregationJobId,
            hitsComplete: SEARCH_STATE_DEFAULT.hitsComplete,
            numSearchResultsMetadata: SEARCH_STATE_DEFAULT.numSearchResultsMetadata,
            numSearchResultsTable: SEARCH_STATE_DEFAULT.numSearchResultsTable,
            numSearchResultsTimeline: SEARCH_STATE_DEFAULT.numSearchResultsTimeline,
            searchJobId: SEARCH_STATE_DEFAULT.searchJobId,
            searchResults: SEARCH_STATE_DEFAULT.searchResults,
            searchUiState: SEARCH_UI_STATE.QUERY_ID_PENDING,
            timelineComplete: SEARCH_STATE_DEFAULT.timelineComplete,
        });
    },
    updateAggregationJobId: (id) => {
        set({aggregationJobId: id});
    },
    updateMaxNumResults: (max) => {
        set({maxNumResults: max});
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
    updateQueriedDatasets: (datasets) => {
        set({queriedDatasets: datasets});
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
    updateSubmittedMaxNumResults: (max) => {
        set({submittedMaxNumResults: max});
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
