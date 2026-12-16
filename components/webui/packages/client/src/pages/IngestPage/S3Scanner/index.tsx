import {
    useMutation,
    useQueryClient,
} from "@tanstack/react-query";
import {
    type S3ScannerCreation,
    validateS3ScannerInput,
} from "@webui/common/schemas/ingestion";
import {
    Button,
    Form,
    Input,
    message,
    Typography,
} from "antd";

import {submitS3Scanner} from "../../../api/ingest";
import {DashboardCard} from "../../../components/DashboardCard";
import ClpSFormItems from "../Compress/ClpSFormItems";


const s3Inputs = [
    {label: "S3 Bucket", name: "bucket", placeholder: "my-log-bucket"},
    {label: "AWS Region", name: "region", placeholder: "us-east-2"},
    {label: "Key Prefix", name: "keyPrefix", placeholder: "logs/"},
] as const;

/**
 * Submits one continuously running S3 scanner using deployment-owned authentication.
 *
 * @return
 */
const S3Scanner = () => {
    const [form] = Form.useForm<S3ScannerCreation>();
    const queryClient = useQueryClient();
    const [messageApi, contextHolder] = message.useMessage();
    const {mutate, isPending} = useMutation({
        mutationFn: submitS3Scanner,
        onError: (error) => {
            console.error(error);
            messageApi.error(error.message);
        },
        onSettled: () => queryClient.invalidateQueries({queryKey: ["ingestionJobs"]}),
        onSuccess: ({id}) => {
            messageApi.success(`Scanner created with ID: ${id}`);
        },
        retry: false,
    });

    return (
        <DashboardCard title={"Create S3 Scanner"}>
            <Typography.Paragraph>
                Continuously ingest logs from an S3 bucket and prefix.
            </Typography.Paragraph>
            <Form
                disabled={isPending}
                form={form}
                layout={"vertical"}
                onFinish={(values) => {
                    if (!isPending) {
                        mutate(values);
                    }
                }}
            >
                {s3Inputs.map(({label, name, placeholder}) => (
                    <Form.Item
                        key={name}
                        label={label}
                        name={name}
                        required={true}
                        rules={[{
                            validator: (_, value: unknown) => {
                                const error = validateS3ScannerInput(name, value);

                                return error ?
                                    Promise.reject(new Error(error)) :
                                    Promise.resolve();
                            },
                        }]}
                    >
                        <Input placeholder={placeholder}/>
                    </Form.Item>
                ))}
                <ClpSFormItems/>
                <Form.Item>
                    <Button
                        disabled={isPending}
                        htmlType={"submit"}
                        loading={isPending}
                        type={"primary"}
                    >
                        Create Scanner
                    </Button>
                </Form.Item>
            </Form>
            {contextHolder}
        </DashboardCard>
    );
};


export default S3Scanner;
