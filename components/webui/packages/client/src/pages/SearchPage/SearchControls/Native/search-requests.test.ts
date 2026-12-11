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
        useSearchStore.setState({
            ...SEARCH_STATE_DEFAULT,
            aggregationJobId: "1",
            hitsComplete: true,
            searchJobId: "1",
            searchUiState: SEARCH_UI_STATE.QUERYING,
        });
    });

    it("can cancel while the timeline is running and submit a new query", async () => {
        handleQueryCancel(1);
        expect(cancelQuery).toHaveBeenCalledWith(1);
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
        await Promise.resolve();
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.CANCELLED);

        handleQuerySubmit({
            datasets: ["default"],
            ignoreCase: false,
            maxNumResults: 1,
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
        });
    });

    it("ignores a cancellation response after another job becomes active", async () => {
        handleQueryCancel(1);
        useSearchStore.setState({
            aggregationJobId: "2",
            searchJobId: "2",
            searchUiState: SEARCH_UI_STATE.QUERYING,
        });
        await Promise.resolve();
        expect(useSearchStore.getState().searchUiState).toBe(SEARCH_UI_STATE.QUERYING);
    });
});
