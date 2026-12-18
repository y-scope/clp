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
    log_event_idx: 0,
    message: "test event",
    orig_file_id: "",
    orig_file_path: "",
    timestamp: 0,
};
const SECOND_RESULT = {...RESULT, _id: "second", log_event_idx: 1};
const THIRD_RESULT = {...RESULT, _id: "third", log_event_idx: 2};
const TWO_RESULTS = [
    RESULT,
    SECOND_RESULT,
];
const HITS_OUTPUT = {hits: {status: "done" as const, results: [RESULT]}};
const TIMELINE_OUTPUT = {timeline: {status: "done" as const, results: [{timestamp: 0, count: 1}]}};
const HITS_FAILED = {hits: {status: "failed" as const, results: []}};
const TIMELINE_FAILED = {timeline: {status: "failed"}} as const;

beforeEach(() => {
    vi.clearAllMocks();
    useSearchStore.setState(SEARCH_STATE_DEFAULT);
    useSearchStore.getState().setNativeSearchJob("1", 3);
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
        const {finishNativeStream} = useSearchStore.getState();
        finishNativeStream("1", first);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
        finishNativeStream("1", second);
        expect(useSearchStore.getState()).toMatchObject({
            ...HITS_OUTPUT,
            ...TIMELINE_OUTPUT,
            numSearchResultsTable: 1,
            searchUiState: SEARCH_UI_STATE.DONE,
        });
    });

    it.each([
        [
            HITS_FAILED,
            TIMELINE_OUTPUT,
        ],
        [
            TIMELINE_FAILED,
            HITS_OUTPUT,
        ],
        [
            TIMELINE_FAILED,
            HITS_FAILED,
        ],
    ])("waits for the other stream after %s", (first, second) => {
        const {finishNativeStream} = useSearchStore.getState();
        finishNativeStream("1", first);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
        finishNativeStream("1", second);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.FAILED);
    });

    it("preserves a cancellation request when both streams finish", () => {
        const {finishNativeStream, updateSearchUiState} = useSearchStore.getState();
        updateSearchUiState(SEARCH_UI_STATE.CANCELLATION_REQUESTED);
        finishNativeStream("1", HITS_OUTPUT);
        finishNativeStream("1", TIMELINE_OUTPUT);
        expect(useSearchStore.getState()).toMatchObject({
            ...HITS_OUTPUT,
            ...TIMELINE_OUTPUT,
            searchUiState: SEARCH_UI_STATE.CANCELLATION_REQUESTED,
        });
    });
});

it("keeps partial rows visible without allowing export after an interruption", () => {
    const {finishNativeStream, handleSearchResultsExport, updateNativeHits} =
        useSearchStore.getState();

    updateNativeHits("1", [RESULT]);
    finishNativeStream("1", TIMELINE_OUTPUT);
    expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
    handleSearchResultsExport();

    finishNativeStream("1", HITS_FAILED);
    updateNativeHits("1", TWO_RESULTS);
    expect(useSearchStore.getState()).toMatchObject({
        hits: {status: "failed", results: [RESULT]},
        numSearchResultsTable: 1,
        searchUiState: SEARCH_UI_STATE.FAILED,
    });
    handleSearchResultsExport();
    expect(downloadTextFile).not.toHaveBeenCalled();
});

it.each([
    {visible: [], buffered: [RESULT], expected: [RESULT]},
    {visible: [RESULT], buffered: TWO_RESULTS, expected: TWO_RESULTS},
    {visible: TWO_RESULTS, buffered: [RESULT], expected: TWO_RESULTS},
])(
    "keeps the most rows on failure with $visible.length visible and $buffered.length parsed",
    ({visible, buffered, expected}) => {
        const {finishNativeStream, handleSearchResultsExport, updateNativeHits} =
            useSearchStore.getState();

        updateNativeHits("1", visible);
        finishNativeStream("1", {hits: {status: "failed", results: buffered}});
        expect(useSearchStore.getState()).toMatchObject({
            hits: {status: "failed", results: expected},
            numSearchResultsTable: expected.length,
        });
        handleSearchResultsExport();
        expect(downloadTextFile).not.toHaveBeenCalled();
    }
);

it("keeps visible rows until a reconnected hit stream catches up", () => {
    const {updateNativeHits} = useSearchStore.getState();
    updateNativeHits("1", TWO_RESULTS);
    updateNativeHits("1", [RESULT]);
    expect(useSearchStore.getState()).toMatchObject({
        hits: {status: "streaming", results: TWO_RESULTS},
        numSearchResultsTable: 2,
    });

    updateNativeHits("1", [...TWO_RESULTS]);
    expect(useSearchStore.getState().hits?.results).toBe(TWO_RESULTS);

    const longer = [
        ...TWO_RESULTS,
        THIRD_RESULT,
    ];

    updateNativeHits("1", longer);
    expect(useSearchStore.getState()).toMatchObject({
        hits: {status: "streaming", results: longer},
        numSearchResultsTable: 3,
    });
});

it("resets both outputs and ignores stale callbacks after resubmission", () => {
    const {
        finishNativeStream,
        startNativeSearch,
        setNativeSearchJob,
        updateNativeHits,
    } = useSearchStore.getState();

    finishNativeStream("1", HITS_OUTPUT);
    finishNativeStream("1", TIMELINE_OUTPUT);
    startNativeSearch();
    setNativeSearchJob("2", 2);

    finishNativeStream("1", HITS_OUTPUT);
    finishNativeStream("1", TIMELINE_OUTPUT);
    finishNativeStream("1", HITS_FAILED);
    updateNativeHits("1", [RESULT]);
    expect(useSearchStore.getState()).toMatchObject({
        hits: {status: "streaming", results: []},
        numSearchResultsTable: 0,
        searchUiState: SEARCH_UI_STATE.QUERYING,
        timeline: null,
    });

    updateNativeHits("2", [SECOND_RESULT]);
    updateNativeHits("1", TWO_RESULTS);
    expect(useSearchStore.getState()).toMatchObject({
        hits: {status: "streaming", results: [SECOND_RESULT]},
        numSearchResultsTable: 1,
    });
});

describe("native search export", () => {
    it("exports final rows while the timeline is still running", () => {
        const {finishNativeStream, handleSearchResultsExport} = useSearchStore.getState();

        useSearchStore.getState().updateNativeHits("1", [SECOND_RESULT]);
        handleSearchResultsExport();
        expect(downloadTextFile).not.toHaveBeenCalled();

        finishNativeStream("1", HITS_OUTPUT);
        useSearchStore.getState().updateNativeHits("1", TWO_RESULTS);
        expect(useSearchStore.getState()).toMatchObject({...HITS_OUTPUT, numSearchResultsTable: 1});
        handleSearchResultsExport();
        expect(downloadTextFile).toHaveBeenCalledWith(
            ['{"timestamp":"1970-01-01T00:00:00.000Z","message":"test event"}\n'],
            expect.stringMatching(/^clp-search-results-.*\.jsonl$/)
        );
        expect(message.success).toHaveBeenCalledOnce();
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
    });

    it.each([
        [
            HITS_OUTPUT,
            TIMELINE_FAILED,
        ],
        [
            TIMELINE_FAILED,
            HITS_OUTPUT,
        ],
    ])("exports completed hits despite a timeline failure with %s first", (first, second) => {
        const {finishNativeStream, handleSearchResultsExport} = useSearchStore.getState();
        finishNativeStream("1", first);
        finishNativeStream("1", second);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.FAILED);
        handleSearchResultsExport();
        expect(downloadTextFile).toHaveBeenCalledOnce();
    });

    it("does not export empty results", () => {
        const {finishNativeStream, handleSearchResultsExport} = useSearchStore.getState();
        useSearchStore.getState().updateNativeHits("1", [RESULT]);
        finishNativeStream("1", {hits: {status: "done", results: []}});
        expect(useSearchStore.getState()).toMatchObject({
            hits: {status: "done", results: []},
            numSearchResultsTable: 0,
        });
        handleSearchResultsExport();
        expect(downloadTextFile).not.toHaveBeenCalled();
    });
});
