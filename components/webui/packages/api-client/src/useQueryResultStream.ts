import {
    useEffect,
    useRef,
    useState,
} from "react";

import {EventSourceParserStream} from "eventsource-parser/stream";

import {
    type ApiClient,
    type components,
    createApiError,
} from "./index.js";


/**
 * Minimum delay between incremental result updates while a stream is in progress. Batches
 * bursts of SSE events into a single state update to avoid excessive re-renders.
 */
const RESULTS_FLUSH_INTERVAL_MILLIS = 100;

type Problem = components["schemas"]["Problem"];

/**
 * Options for `useQueryResultStream`.
 */
interface UseQueryResultStreamOptions<T> {
    /**
     * Parses a single SSE event payload into a result item.
     */
    parse: (data: string) => T;

    /**
     * Comparator applied to the results before they're returned.
     */
    compareFn?: (a: T, b: T) => number;

    /**
     * Called with the job ID and all results when its stream ends normally.
     */
    onDone?: (jobId: string, results: T[]) => void;

    /**
     * Called with the error, job ID, and all successfully parsed results when the stream fails.
     * Not called when the stream is aborted (e.g., on unmount or when `jobId` changes).
     */
    onError?: (err: unknown, jobId: string, results: T[]) => void;

    fetchResponse: (
        apiClient: ApiClient,
        jobId: string,
        signal: AbortSignal
    ) => Promise<{error?: Problem; response: Response}>;
}

/**
 * Custom hook to reactively stream the results of a query job from the API server's Server-Sent
 * Events (SSE) endpoint. Whenever `jobId` changes, any in-flight stream is aborted and a new one
 * is started.
 *
 * @param apiClient The API server client.
 * @param jobId The query job ID, or `null` if there is no active job.
 * @param options
 * @return The results received so far, updated incrementally (throttled) while the stream is in
 * progress, or `null` while there is no active job or no results have been received yet.
 */
// eslint-disable-next-line max-lines-per-function
const useQueryResultStream = <T>(
    apiClient: ApiClient,
    jobId: string | null,
    options: UseQueryResultStreamOptions<T>
): T[] | null => {
    const [results, setResults] = useState<{jobId: string; snapshot: T[]} | null>(null);

    // Keep the latest options in a ref so that the stream isn't restarted when callers pass
    // inline callbacks.
    const optionsRef = useRef<UseQueryResultStreamOptions<T>>(options);
    useEffect(() => {
        optionsRef.current = options;
    });

    // eslint-disable-next-line max-lines-per-function
    useEffect(() => {
        setResults(null);

        if (null === jobId) {
            return () => {
            };
        }

        console.log(`Streaming query results for job ID: ${jobId}`);

        const abortController = new AbortController();
        const collected: T[] = [];
        let flushTimeout: ReturnType<typeof setTimeout> | null = null;

        const flush = (): T[] => {
            if (null !== flushTimeout) {
                clearTimeout(flushTimeout);
                flushTimeout = null;
            }

            const snapshot = [...collected];
            const {compareFn} = optionsRef.current;
            if ("undefined" !== typeof compareFn) {
                snapshot.sort(compareFn);
            }
            setResults({jobId, snapshot});

            return snapshot;
        };

        const streamResults = async (): Promise<void> => {
            const {error, response} = await optionsRef.current.fetchResponse(
                apiClient,
                jobId,
                abortController.signal
            );

            if (false === response.ok || null === response.body) {
                throw createApiError(
                    `Failed to fetch results for query job ${jobId}`,
                    response,
                    error
                );
            }

            const reader = response.body
                .pipeThrough(new TextDecoderStream())
                .pipeThrough(new EventSourceParserStream())
                .getReader();

            for (
                let chunk = await reader.read();
                false === chunk.done && false === abortController.signal.aborted;
                chunk = await reader.read()
            ) {
                collected.push(optionsRef.current.parse(chunk.value.data));
                flushTimeout ??= setTimeout(flush, RESULTS_FLUSH_INTERVAL_MILLIS);
            }
        };

        streamResults()
            .then(() => {
                if (abortController.signal.aborted) {
                    return;
                }

                const finalResults = flush();
                optionsRef.current.onDone?.(jobId, finalResults);
            })
            .catch((err: unknown) => {
                if (abortController.signal.aborted) {
                    return;
                }
                const partialResults = flush();
                optionsRef.current.onError?.(err, jobId, partialResults);
            });

        return () => {
            abortController.abort();
            if (null !== flushTimeout) {
                clearTimeout(flushTimeout);
            }
        };
    }, [
        apiClient,
        jobId,
    ]);

    return results?.jobId === jobId ?
        results.snapshot :
        null;
};

export type {UseQueryResultStreamOptions};
export {useQueryResultStream};
