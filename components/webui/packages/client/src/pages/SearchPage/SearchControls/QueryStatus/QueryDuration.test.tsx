import {renderToStaticMarkup} from "react-dom/server";

import {
    QueryClient,
    QueryClientProvider,
} from "@tanstack/react-query";
import {
    describe,
    expect,
    it,
} from "vitest";

import QueryDuration from "./QueryDuration";


describe("QueryDuration", () => {
    const renderDuration = (durationSeconds?: number | null) => {
        const client = new QueryClient();
        const jobId = "1";
        if ("undefined" !== typeof durationSeconds) {
            client.setQueryData([
                "query-duration",
                jobId,
            ], durationSeconds);
        }

        return renderToStaticMarkup(
            <QueryClientProvider client={client}>
                <QueryDuration jobId={jobId}/>
            </QueryClientProvider>
        );
    };

    it("rounds the duration to three decimal places", () => {
        const durationSeconds = 1.23456;
        expect(renderDuration(durationSeconds)).toBe(" in 1.235 seconds");
    });

    it("shows a recorded duration of zero", () => {
        expect(renderDuration(0)).toBe(" in 0.000 seconds");
    });

    it("shows nothing while loading or when no duration was recorded", () => {
        expect(renderDuration()).toBe("");
        expect(renderDuration(null)).toBe("");
    });
});
