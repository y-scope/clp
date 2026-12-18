import {useEffect} from "react";

import {useQuery} from "@tanstack/react-query";
import {message} from "antd";

import {apiClient} from "../../../../api/search";
import {createApiError} from "../../../../api/utils";


interface QueryDurationProps {
    jobId: string;
}

/**
 * Displays the recorded query duration in seconds.
 *
 * @param props
 * @param props.jobId
 * @return
 */
const QueryDuration = ({jobId}: QueryDurationProps) => {
    const [messageApi, contextHolder] = message.useMessage();
    const {data: durationSeconds, error: durationError} = useQuery({
        queryKey: [
            "query-duration",
            jobId,
        ],
        queryFn: async () => {
            // eslint-disable-next-line new-cap
            const {data, error, response} = await apiClient.GET("/metadata/query_duration", {
                params: {query: {query_job_id: Number(jobId)}},
            });

            if ("undefined" === typeof data) {
                throw createApiError("Failed to fetch query duration", response, error);
            }

            return data;
        },
        refetchInterval: false,
        staleTime: Infinity,
    });

    useEffect(() => {
        if (durationError) {
            console.error(durationError);
            messageApi.error(durationError.message);
        }
    }, [
        durationError,
        messageApi,
    ]);

    return (
        <>
            {contextHolder}
            {"number" === typeof durationSeconds && ` in ${durationSeconds.toFixed(3)} seconds`}
        </>
    );
};

export default QueryDuration;
