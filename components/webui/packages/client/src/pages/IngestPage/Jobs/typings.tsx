import {QuestionCircleOutlined} from "@ant-design/icons";
import {
    CLP_STORAGE_ENGINES,
    STORAGE_TYPE,
} from "@webui/common/config";
import {
    Badge,
    Button,
    type TableProps,
    Tooltip,
    Typography,
} from "antd";

import type {IngestionMetadata} from "../../../api/ingest";
import {
    SETTINGS_LOGS_INPUT_TYPE,
    SETTINGS_STORAGE_ENGINE,
} from "../../../config";


const {Text} = Typography;


/**
 * Compression job statuses, matching the `CompressionJobStatus` class in
 * `job_orchestration.scheduler.constants`.
 */
enum CompressionJobStatus {
    PENDING = 0,
    RUNNING,
    SUCCEEDED,
    FAILED,
}

/**
 * Structure of job data displayed in the table.
 */
interface JobData {
    key: string;
    status: CompressionJobStatus;
    statusMessage: string;
    jobId: string;
    speed: string;
    dataIngested: string;
    compressedSize: string;
    dataset: string | null;
    paths: string[];
}

/**
 * Columns configuration for the job table.
 */
const showDatasetColumn = CLP_STORAGE_ENGINES.CLP_S === SETTINGS_STORAGE_ENGINE;
// eslint-disable-next-line no-warning-comments
// TODO: Add support to parse S3 paths; may need a bucket prefix from the CLP config.
const showPathsColumn = STORAGE_TYPE.FS === SETTINGS_LOGS_INPUT_TYPE;
const PATHS_COLUMN_WIDTH = 360;

/**
 * Keeps the failure reason accessible without changing the row height.
 *
 * @param reason
 * @return
 */
const renderFailedStatus = (reason?: string | null) => (
    <>
        <Badge
            status={"error"}
            text={"failed"}/>
        {reason && (
            <Tooltip
                title={reason}
                styles={{container: {
                    maxHeight: "40vh",
                    overflowWrap: "anywhere",
                    overflowY: "auto",
                    userSelect: "text",
                    whiteSpace: "pre-wrap",
                }}}
                trigger={["hover",
                    "focus"]}
            >
                <Button
                    aria-label={"Failure reason"}
                    color={"danger"}
                    icon={<QuestionCircleOutlined/>}
                    size={"small"}
                    variant={"text"}/>
            </Tooltip>
        )}
    </>
);

/**
 * Renders the compression status shared by both job tables.
 *
 * @param status
 * @param reason
 * @return
 */
const renderCompressionStatus = (status: CompressionJobStatus, reason?: string) => {
    switch (status) {
        case CompressionJobStatus.PENDING:
            return (
                <Badge
                    status={"warning"}
                    text={"submitted"}/>
            );
        case CompressionJobStatus.RUNNING:
            return (
                <Badge
                    status={"processing"}
                    text={"running"}/>
            );
        case CompressionJobStatus.SUCCEEDED:
            return (
                <Badge
                    status={"success"}
                    text={"succeeded"}/>
            );
        case CompressionJobStatus.FAILED:
            return renderFailedStatus(reason);
        default:
            return null;
    }
};

/**
 * Keeps compression failures visible when the ingestion job is collapsed.
 *
 * @param job
 * @return
 */
const renderIngestionStatus = (job: IngestionMetadata) => {
    const {status, num_failed_batches: failed} = job;
    const running = "running" === status;
    const waiting = running && !job.has_compression_jobs && 0 === job.num_files_buffered;
    return (
        <>
            {"failed" === status ?
                renderFailedStatus(job.status_msg) :
                <Badge
                    text={status}
                    status={running ?
                        "processing" :
                        "default"}/>}
            {waiting && (
                <div>
                    <Text type={"secondary"}>No files yet</Text>
                </div>
            )}
            {0 < failed && (
                <div>
                    <Text type={"danger"}>
                        {`${failed} failed ${1 === failed ?
                            "batch" :
                            "batches"}`}
                    </Text>
                </div>
            )}
        </>
    );
};

const jobColumns: NonNullable<TableProps<JobData>["columns"]> = [
    {
        dataIndex: "jobId",
        key: "jobId",
        title: "Job ID",
    },
    {
        dataIndex: "status",
        key: "status",
        render: (_, job) => renderCompressionStatus(job.status, job.statusMessage),
        title: "Status",
    },
    ...(showDatasetColumn ?
        [{
            dataIndex: "dataset",
            key: "dataset",
            title: "Dataset",
        }] :
        []),
    ...(showPathsColumn ?
        [
            {
                dataIndex: "paths",
                key: "paths",
                render: (paths: string[]) => {
                    const joinedPaths = paths.join(", ");
                    return (
                        <Text
                            copyable={{text: joinedPaths}}
                            ellipsis={{tooltip: joinedPaths}}
                        >
                            {joinedPaths}
                        </Text>
                    );
                },
                title: "Paths",
                width: PATHS_COLUMN_WIDTH,
            },
        ] :
        []),
    {
        dataIndex: "speed",
        key: "speed",
        title: "Speed",
    },
    {
        dataIndex: "dataIngested",
        key: "dataIngested",
        title: "Data Ingested",
    },
    {
        dataIndex: "compressedSize",
        key: "compressedSize",
        title: "Compressed Size",
    },
];

export type {JobData};

export {
    CompressionJobStatus,
    jobColumns,
    renderCompressionStatus,
    renderIngestionStatus,
};
