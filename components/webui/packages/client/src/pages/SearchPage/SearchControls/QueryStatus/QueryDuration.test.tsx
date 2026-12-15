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
    it("shows recorded seconds, including zero, and hides missing durations", () => {
        const client = new QueryClient();
        const duration = 1.234;
        const setDuration = (jobId: string, seconds: number | null) => client.setQueryData(
            [
                "query-duration",
                jobId,
            ],
            seconds
        );

        setDuration("1", duration);
        setDuration("2", 0);
        setDuration("3", null);

        const render = (jobId: string) => renderToStaticMarkup(
            <QueryClientProvider client={client}>
                <QueryDuration jobId={jobId}/>
            </QueryClientProvider>
        );

        expect(render("1")).toContain(" in 1.234 seconds<");
        expect(render("2")).toContain(" in 0.000 seconds<");
        expect(render("3")).toBe("");
        expect(render("4")).toBe("");
    });
});
