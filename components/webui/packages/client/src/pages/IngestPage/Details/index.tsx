import {useQuery} from "@tanstack/react-query";
import dayjs from "dayjs";

import {apiClient} from "../../../api/search";
import {createApiError} from "../../../api/utils";
import QueryErrorAlert from "../QueryErrorAlert";
import styles from "./index.module.css";
import TimeRange from "./TimeRange";


/**
 * Renders grid with compression details.
 *
 * @return
 */
const Details = () => {
    const {data, error, isError, isPending, refetch} = useQuery({
        queryKey: ["details"],
        queryFn: async () => {
            // eslint-disable-next-line new-cap
            const result = await apiClient.GET("/metadata/ingested_time_range", {});
            if ("undefined" === typeof result.data) {
                throw createApiError("Failed to fetch details", result.response, result.error);
            }

            return result.data;
        },
    });

    if (isError && "undefined" === typeof data) {
        return (
            <div className={styles["detailsGrid"]}>
                <QueryErrorAlert
                    error={error}
                    hasPreviousData={false}
                    onRetry={() => {
                        refetch().catch(console.error);
                    }}/>
            </div>
        );
    }

    return (
        <div className={styles["detailsGrid"]}>
            {isError && (
                <QueryErrorAlert
                    error={error}
                    hasPreviousData={true}
                    onRetry={() => {
                        refetch().catch(console.error);
                    }}/>
            )}
            <div className={styles["timeRange"]}>
                <TimeRange
                    beginDate={dayjs.utc(data?.begin_timestamp_millisecs ?? null)}
                    endDate={dayjs.utc(data?.end_timestamp_millisecs ?? null)}
                    isLoading={isPending}/>
            </div>
        </div>
    );
};

export default Details;
