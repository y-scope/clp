import {
    describe,
    expect,
    it,
} from "vitest";

import {createApiError} from "./utils";


describe("createApiError", () => {
    it("shows the problem detail for an invalid request", () => {
        const response = new Response(null, {
            status: 400,
            headers: {"content-type": "application/problem+json"},
        });
        const problem = {
            type: "about:blank",
            status: 400,
            title: "Bad Request",
            detail: "Invalid dataset name",
        };

        expect(
            createApiError("Failed to fetch time range", response, problem).message,
        ).toBe("Failed to fetch time range: Invalid dataset name");
    });

    it("does not show internal API response details", () => {
        const response = new Response(null, {
            status: 500,
            headers: {"content-type": "application/problem+json"},
        });

        expect(
            createApiError("Failed to fetch details", response, {detail: "database failure"})
                .message,
        ).toBe("Failed to fetch details: HTTP 500");
    });

    it("gives a safe retry message after extraction times out", () => {
        const response = new Response(null, {status: 504});

        expect(
            createApiError("Failed to extract stream file", response, {detail: "private"})
                .message,
        ).toBe("Failed to extract stream file: Request timed out. Try again later.");
    });
});
