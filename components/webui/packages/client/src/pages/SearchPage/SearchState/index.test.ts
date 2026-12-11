import {message} from "antd";
import {
    beforeEach,
    describe,
    expect,
    it,
    vi,
} from "vitest";

import {downloadTextFile} from "../../../utils/download";
import type {SearchResult} from "../SearchResults/SearchResultsTable/Native/typings";
import useSearchStore, {SEARCH_STATE_DEFAULT} from "./index";
import {SEARCH_UI_STATE} from "./typings";


vi.mock("antd", () => ({message: {success: vi.fn()}}));
vi.mock("../../../utils/download", () => ({downloadTextFile: vi.fn()}));

const RESULT: SearchResult = {
    _id: "event",
    archive_id: "archive",
    dataset: "default",
    filePath: "",
    log_event_idx: 0,
    message: "test event",
    orig_file_id: "",
    orig_file_path: "",
    timestamp: 0,
};
const HITS_OUTPUT = {type: "hits" as const, results: [RESULT]};
const TIMELINE_OUTPUT = {type: "timeline"} as const;

beforeEach(() => {
    vi.clearAllMocks();
    useSearchStore.setState({
        ...SEARCH_STATE_DEFAULT,
        aggregationJobId: "1",
        searchJobId: "1",
        searchUiState: SEARCH_UI_STATE.QUERYING,
    });
});

describe("native search output completion", () => {
    it.each([
        [
            HITS_OUTPUT,
            TIMELINE_OUTPUT,
        ],
        [
            TIMELINE_OUTPUT,
            HITS_OUTPUT,
        ],
    ])("allows %s to complete first", (first, second) => {
        const {completeNativeOutput} = useSearchStore.getState();
        completeNativeOutput("1", first);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
        completeNativeOutput("1", second);
        expect(useSearchStore.getState()).toMatchObject({
            hitsComplete: true,
            searchUiState: SEARCH_UI_STATE.DONE,
            timelineComplete: true,
        });
    });

    it.each([
        SEARCH_UI_STATE.FAILED,
        SEARCH_UI_STATE.CANCELLED,
    ])("preserves terminal state %s when published hits arrive", (outcome) => {
        const {completeNativeOutput, failNativeOutput} = useSearchStore.getState();
        if (SEARCH_UI_STATE.FAILED === outcome) {
            failNativeOutput("1");
        } else {
            useSearchStore.setState({searchUiState: outcome});
        }
        completeNativeOutput("1", HITS_OUTPUT);
        expect(useSearchStore.getState()).toMatchObject({
            hitsComplete: true,
            searchResults: [RESULT],
            searchUiState: outcome,
        });
    });
});

it("resets both outputs and ignores stale callbacks after resubmission", () => {
    const {
        completeNativeOutput,
        failNativeOutput,
        startNativeSearch,
    } = useSearchStore.getState();

    completeNativeOutput("1", HITS_OUTPUT);
    completeNativeOutput("1", TIMELINE_OUTPUT);
    startNativeSearch();
    useSearchStore.setState({
        aggregationJobId: "2",
        searchJobId: "2",
        searchUiState: SEARCH_UI_STATE.QUERYING,
    });

    completeNativeOutput("1", HITS_OUTPUT);
    completeNativeOutput("1", TIMELINE_OUTPUT);
    failNativeOutput("1");
    expect(useSearchStore.getState()).toMatchObject({
        hitsComplete: false,
        numSearchResultsTable: 0,
        searchResults: null,
        searchUiState: SEARCH_UI_STATE.QUERYING,
        timelineComplete: false,
    });
});

describe("native search export", () => {
    it("exports final rows while the timeline is still running", () => {
        const {completeNativeOutput, handleSearchResultsExport} = useSearchStore.getState();

        handleSearchResultsExport();
        expect(downloadTextFile).not.toHaveBeenCalled();

        completeNativeOutput("1", HITS_OUTPUT);
        handleSearchResultsExport();
        expect(downloadTextFile).toHaveBeenCalledWith(
            ['{"timestamp":"1970-01-01T00:00:00.000Z","message":"test event"}\n'],
            expect.stringMatching(/^clp-search-results-.*\.jsonl$/)
        );
        expect(message.success).toHaveBeenCalledOnce();
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
    });

    it("does not export empty results", () => {
        const {completeNativeOutput, handleSearchResultsExport} = useSearchStore.getState();
        completeNativeOutput("1", {type: "hits", results: []});
        handleSearchResultsExport();
        expect(downloadTextFile).not.toHaveBeenCalled();
    });
});
