import {
    expect,
    it,
    vi,
} from "vitest";

import {apiClient} from "../search";
import {submitExtractStreamJob} from "./index";


it("gives a safe retry message after extraction times out", async ({onTestFinished}) => {
    const post = vi.spyOn(apiClient, "POST").mockResolvedValueOnce({
        response: new Response(null, {status: 504}),
        error: {type: "about:blank", title: "Gateway Timeout", status: 504, detail: "private"},
    });

    onTestFinished(() => {
        post.mockRestore();
    });

    await expect(submitExtractStreamJob({
        archiveId: "3f1c1a5e-5b6e-4a43-9d6b-0f2b2f5a8c11",
        dataset: null,
        logEventIdx: 0,
    })).rejects.toThrow("Failed to extract stream file: Request timed out. Try again later.");
});
