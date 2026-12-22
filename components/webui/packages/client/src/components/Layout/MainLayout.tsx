import {useState} from "react";
import {
    Link,
    Outlet,
} from "react-router";

import {
    CopyOutlined,
    CustomerServiceOutlined,
    SearchOutlined,
    UploadOutlined,
} from "@ant-design/icons";
import {
    Button,
    Grid,
    Layout,
    Menu,
    MenuProps,
    message,
    Popover,
    Typography,
} from "antd";

import styles from "./MainLayout.module.css";


const {Sider} = Layout;
const SUPPORT_EMAIL = "info@yscope.com";
const SUPPORT_SUBJECT = "CLP support and feedback";
const SUPPORT_LINK = `mailto:${SUPPORT_EMAIL}?subject=${encodeURIComponent(SUPPORT_SUBJECT)}`;

type MenuItem = Required<MenuProps>["items"][number];

const SIDEBAR_MENU_ITEMS: MenuItem[] = [
    {label: <Link to={"/ingest"}>Ingest</Link>, key: "/ingest", icon: <UploadOutlined/>},
    {label: <Link to={"/search"}>Search</Link>, key: "/search", icon: <SearchOutlined/>},
];

/**
 * The main layout of web ui.
 *
 * @return
 */
const MainLayout = () => {
    const [collapsed, setCollapsed] = useState(false);
    const {md} = Grid.useBreakpoint();
    const [messageApi, contextHolder] = message.useMessage();

    const copySupportEmail = () => {
        Promise.resolve()
            .then(() => navigator.clipboard.writeText(SUPPORT_EMAIL))
            .then(() => {
                messageApi.success("Email address copied");
            })
            .catch((error: unknown) => {
                console.error("Could not copy the support email address.", error);
                messageApi.error("Could not copy the email address");
            });
    };

    return (
        <Layout className={styles["mainLayout"]}>
            {contextHolder}
            <Sider
                collapsed={collapsed}
                collapsible={true}
                theme={"light"}
                width={150}
                onCollapse={(value) => {
                    setCollapsed(value);
                }}
            >
                <div className={styles["siderLogoContainer"]}>
                    <img
                        alt={"CLP Logo"}
                        className={styles["siderLogo"]}
                        src={"/clp-logo.png"}/>
                </div>
                <Menu
                    items={SIDEBAR_MENU_ITEMS}
                    mode={"inline"}/>
                <Popover
                    title={"Need help or have feedback?"}
                    trigger={"click"}
                    content={
                        <Typography.Text>
                            Email us at
                            {" "}
                            <Typography.Link href={SUPPORT_LINK}>
                                {SUPPORT_EMAIL}
                            </Typography.Link>
                            <Button
                                aria-label={"Copy email address"}
                                icon={<CopyOutlined/>}
                                size={"small"}
                                type={"text"}
                                onClick={copySupportEmail}/>
                        </Typography.Text>
                    }
                    placement={md ?
                        "right" :
                        "topLeft"}
                >
                    <Button
                        aria-label={"Support"}
                        block={true}
                        className={styles["supportButton"] || ""}
                        icon={<CustomerServiceOutlined/>}
                        size={"large"}
                        type={"text"}
                        title={collapsed ?
                            "Support" :
                            ""}
                    >
                        {false === collapsed && "Support"}
                    </Button>
                </Popover>
            </Sider>
            <Layout>
                <Outlet/>
            </Layout>
        </Layout>
    );
};


export default MainLayout;
