import {
    useEffect,
    useState,
} from "react";

import {
    useQueries,
    useQuery,
} from "@tanstack/react-query";
import {
    Button,
    Flex,
    message,
    Table,
    type TableProps,
    theme,
    Typography,
} from "antd";
import dayjs from "dayjs";
import relativeTime from "dayjs/plugin/relativeTime";

import {
    type CompressionBatch,
    fetchCompressionBatches,
    fetchIngestionJobs,
    type IngestionMetadata,
} from "../../../api/ingest";
import {DashboardCard} from "../../../components/DashboardCard";
import VirtualTable from "../../../components/VirtualTable";
import styles from "./index.module.css";
import {
    renderCompressionStatus,
    renderIngestionStatus,
} from "./typings";
import {formatCompressionStats} from "./utils";


dayjs.extend(relativeTime);

const {Text} = Typography;
const TABLE_WIDTH = 1060;

interface ExpandedJob {
    id: number;
    cursors: number[];
}

const columns: TableProps<IngestionMetadata>["columns"] = [
    {
        key: "job",
        render: (_, {config, id}) => `${"S3Scanner" in config ?
            "S3 scanner" :
            "SQS listener"} #${id}`,
        title: "Job",
        width: 185,
    },
    {
        key: "status",
        render: (_, job) => renderIngestionStatus(job),
        title: "Status",
        width: 160,
    },
    {
        key: "source",
        render: (_, {config}) => {
            const source = "S3Scanner" in config ?
                config.S3Scanner :
                config.SqsListener;
            const path = `s3://${source.bucket_name}/${source.key_prefix}`;
            return (
                <Text ellipsis={{tooltip: path}}>
                    {path}
                </Text>
            );
        },
        title: "Source",
    },
    {
        ellipsis: true,
        key: "dataset",
        render: (_, {config}) => ("S3Scanner" in config ?
            config.S3Scanner :
            config.SqsListener).dataset,
        title: "Dataset",
        width: 150,
    },
    {
        align: "right",
        key: "buffered",
        render: (_, job) => (
            <>
                {job.num_files_buffered}
                {job.oldest_buffered_ts && (
                    <div>
                        <Text type={"secondary"}>
                            {`Oldest waiting ${dayjs(job.oldest_buffered_ts).fromNow(true)}`}
                        </Text>
                    </div>
                )}
            </>
        ),
        title: "Buffered files",
        width: 155,
    },
    {
        align: "right",
        dataIndex: "num_files_compressed",
        title: "Compressed files",
        width: 170,
    },
];

type BatchRow = CompressionBatch & ReturnType<typeof formatCompressionStats>;

const batchColumns: TableProps<BatchRow>["columns"] = [
    {
        dataIndex: "id",
        render: (id: number) => `#${id}`,
        title: "Compression job",
    },
    {
        key: "status",
        render: (_, batch) => renderCompressionStatus(batch.status, batch.status_msg),
        title: "Status",
    },
    {
        key: "started",
        render: (_, batch) => {
            if (!batch.start_time) {
                return "—";
            }
            const time = dayjs(batch.start_time);
            return (
                <>
                    {time.format("HH:mm:ss")}
                    <div>
                        <Text type={"secondary"}>
                            {time.format("MMM D, YYYY")}
                        </Text>
                    </div>
                </>
            );
        },
        title: "Started",
    },
    {
        align: "right",
        key: "input",
        render: (_, batch) => batch.dataIngested || "—",
        title: "Input",
    },
    {
        align: "right",
        key: "output",
        render: (_, batch) => batch.compressedSize || "—",
        title: "Output",
    },
    {
        align: "right",
        key: "speed",
        render: (_, batch) => batch.speed || "—",
        title: "Speed",
    },
];

/**
 * Pages each expanded ingestion job independently.
 *
 * @return
 */
const IngestionJobs = () => {
    const {token} = theme.useToken();
    const [messageApi, contextHolder] = message.useMessage();
    const [expanded, setExpanded] = useState<ExpandedJob[]>([]);
    const {data, error, isPending} = useQuery({
        queryKey: ["ingestionJobs"],
        queryFn: fetchIngestionJobs,
    });
    const batches = useQueries({
        queries: expanded.map(({id, cursors}) => ({
            queryKey: ["compressionBatches",
                id,
                cursors.at(-1)],
            queryFn: () => fetchCompressionBatches(id, cursors.at(-1)),
        })),
    });
    const loadError = error ?? batches.find((query) => query.error)?.error;
    useEffect(() => {
        if (loadError) {
            console.error(loadError);
            messageApi.error({content: loadError.message, key: "ingestionJobs"});
        }
    }, [loadError,
        messageApi]);

    const renderBatches = ({id}: IngestionMetadata) => {
        const index = expanded.findIndex((item) => item.id === id);
        const page = batches[index];
        const cursors = expanded[index]?.cursors ?? [];
        const lastId = page?.data?.jobs.at(-1)?.id;
        const changePage = (next: number[]) => {
            setExpanded((prev) => prev.map((item) => (item.id === id ?
                {id: id, cursors: next} :
                item)));
        };
        const rows = page?.data?.jobs.map((batch) => ({
            ...batch,
            ...formatCompressionStats(batch),
        }));

        return (
            <div
                style={{
                    background: token.colorFillAlter,
                    minWidth: TABLE_WIDTH,
                    padding: token.padding,
                    paddingInlineStart: token.paddingXL,
                }}
            >
                <Table<BatchRow>
                    columns={batchColumns}
                    dataSource={rows ?? []}
                    loading={page?.isPending ?? false}
                    pagination={false}
                    rowKey={"id"}
                    size={"small"}
                    tableLayout={"fixed"}/>
                <Flex justify={"end"}>
                    {0 < cursors.length && (
                        <Button
                            type={"link"}
                            onClick={() => {
                                changePage(cursors.slice(0, -1));
                            }}
                        >
                            Newer
                        </Button>
                    )}
                    {page?.data?.has_more && "undefined" !== typeof lastId && (
                        <Button
                            type={"link"}
                            onClick={() => {
                                changePage([...cursors,
                                    lastId]);
                            }}
                        >
                            Older
                        </Button>
                    )}
                </Flex>
            </div>
        );
    };

    return (
        <DashboardCard
            isLoading={isPending}
            title={"Ingestion Jobs"}
        >
            {contextHolder}
            <VirtualTable<IngestionMetadata>
                className={styles["jobs"] || ""}
                columns={columns}
                dataSource={data ?? []}
                pagination={false}
                rowKey={"id"}
                scroll={{x: TABLE_WIDTH, y: 400}}
                tableLayout={"fixed"}
                expandable={{
                    columnWidth: 50,
                    expandedRowKeys: expanded.map(({id}) => id),
                    expandedRowRender: renderBatches,
                    onExpand: (open, {id}) => {
                        setExpanded((prev) => (open ?
                            [...prev,
                                {id: id, cursors: []}] :
                            prev.filter((item) => item.id !== id)));
                    },
                    rowExpandable: (job) => job.has_compression_jobs,
                }}/>
        </DashboardCard>
    );
};


export default IngestionJobs;
