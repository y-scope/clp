import {
    beforeEach,
    describe,
    expect,
    it,
    vi,
} from "vitest";

import {
    cancelQuery,
    submitQuery,
} from "../../../../api/search";
import useSearchStore, {SEARCH_STATE_DEFAULT} from "../../SearchState/index";
import {SEARCH_UI_STATE} from "../../SearchState/typings";
import {
    handleQueryCancel,
    handleQuerySubmit,
} from "./search-requests";


vi.mock("../../../../api/search", () => ({
    cancelQuery: vi.fn(),
    submitQuery: vi.fn(),
}));
vi.mock("../../../../config", () => ({SETTINGS_STORAGE_ENGINE: "clp-s"}));

describe("native search cancellation", () => {
    beforeEach(() => {
        vi.clearAllMocks();
        useSearchStore.setState(SEARCH_STATE_DEFAULT);
        const store = useSearchStore.getState();
        store.setNativeSearchJob("1", 1);
        store.finishNativeStream("1", {hits: {status: "done", results: []}});
    });

    it.each([
        {limit: {maxNumResults: 1}, expected: 1},
        {limit: {}, expected: SEARCH_STATE_DEFAULT.submittedMaxNumResults},
    ])("can cancel while the timeline runs and resubmit with $limit", async ({limit, expected}) => {
        const cancellation = Promise.resolve();
        vi.mocked(cancelQuery).mockReturnValueOnce(cancellation);
        handleQueryCancel(1);
        expect(cancelQuery).toHaveBeenCalledWith(1);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
        await cancellation;
        expect(useSearchStore.getState().searchUiState)
            .toBe(SEARCH_UI_STATE.CANCELLATION_REQUESTED);

        const submission = Promise.resolve(2);
        vi.mocked(submitQuery).mockReturnValueOnce(submission);
        handleQuerySubmit({
            datasets: ["default"],
            ignoreCase: false,
            ...limit,
            queryString: "*",
            timeRangeBucketSizeMillis: 1,
            timestampBegin: null,
            timestampEnd: null,
        });
        await submission;
        expect(useSearchStore.getState()).toMatchObject({
            aggregationJobId: "2",
            hits: {status: "streaming", results: []},
            numSearchResultsTable: 0,
            searchJobId: "2",
            searchUiState: SEARCH_UI_STATE.QUERYING,
            submittedMaxNumResults: expected,
        });
    });

    it("ignores a cancellation response after another job becomes active", async () => {
        let resolveCancellation!: () => void;
        const cancellation = new Promise<void>((resolve) => {
            resolveCancellation = resolve;
        });

        vi.mocked(cancelQuery).mockReturnValueOnce(cancellation);
        handleQueryCancel(1);
        useSearchStore.getState().setNativeSearchJob("2", 1);
        resolveCancellation();
        await cancellation;
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
    });
});
