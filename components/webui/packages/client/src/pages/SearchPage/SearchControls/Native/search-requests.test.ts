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
        vi.mocked(cancelQuery).mockImplementation(() => Promise.resolve());
        vi.mocked(submitQuery).mockResolvedValue(2);
        useSearchStore.setState({...SEARCH_STATE_DEFAULT, hitsComplete: true});
        useSearchStore.getState().setNativeSearchJob("1", 1);
    });

    it.each([
        {limit: {maxNumResults: 1}, expected: 1},
        {limit: {}, expected: SEARCH_STATE_DEFAULT.submittedMaxNumResults},
    ])("can cancel while the timeline runs and resubmit with $limit", async ({limit, expected}) => {
        handleQueryCancel(1);
        expect(cancelQuery).toHaveBeenCalledWith(1);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
        await Promise.resolve();
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.CANCELLED);

        handleQuerySubmit({
            datasets: ["default"],
            ignoreCase: false,
            ...limit,
            queryString: "*",
            timeRangeBucketSizeMillis: 1,
            timestampBegin: null,
            timestampEnd: null,
        });
        await Promise.resolve();
        expect(useSearchStore.getState()).toMatchObject({
            aggregationJobId: "2",
            hitsComplete: false,
            searchJobId: "2",
            searchUiState: SEARCH_UI_STATE.QUERYING,
            submittedMaxNumResults: expected,
        });
    });

    it("ignores a cancellation response after another job becomes active", async () => {
        handleQueryCancel(1);
        useSearchStore.getState().setNativeSearchJob("2", 1);
        await Promise.resolve();
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
    });
});
