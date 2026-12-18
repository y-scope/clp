import {createApiError} from "@webui/api-client";
import {
    describe,
    expect,
    it,
} from "vitest";


describe("createApiError", () => {
    it("shows the problem detail for an invalid request", () => {
        const response = new Response(null, {
            status: 400,
            headers: {"content-type": "Application/Problem+Json ; charset=utf-8"},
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

    it.each([
        {contentType: "application/problem+json", detail: ""},
        {contentType: "application/problem+json-extra", detail: "Unrelated detail"},
    ])("falls back to the HTTP status for $contentType and '$detail'", ({contentType, detail}) => {
        const response = new Response(null, {
            status: 400,
            headers: {"content-type": contentType},
        });

        expect(createApiError("Search failed", response, {detail}).message)
            .toBe("Search failed: HTTP 400");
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
});
