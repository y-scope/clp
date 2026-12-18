import {useQuery} from "@tanstack/react-query";
import {Typography} from "antd";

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
    const {data: duration, isSuccess} = useQuery({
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

    if (false === isSuccess || null === duration) {
        return null;
    }

    return (
        <Typography.Text type={"secondary"}>
            {` in ${duration.toFixed(3)} seconds`}
        </Typography.Text>
    );
};

export default QueryDuration;
