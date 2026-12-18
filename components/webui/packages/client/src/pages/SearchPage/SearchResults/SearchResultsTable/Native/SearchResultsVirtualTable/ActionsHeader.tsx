import {DownloadOutlined} from "@ant-design/icons";
import {
    Button,
    Tooltip,
} from "antd";

import useSearchStore from "../../../../SearchState/index";


/**
 * Column header component with an export-all button.
 *
 * @return
 */
const ActionsHeader = () => {
    const handleSearchResultsExport = useSearchStore((state) => state.handleSearchResultsExport);
    const canExport = useSearchStore(
        (state) => "done" === state.hits?.status && 0 < state.hits.results.length
    );

    return (
        <Tooltip title={"Export all results as JSONL"}>
            <Button
                disabled={false === canExport}
                icon={<DownloadOutlined/>}
                size={"small"}
                type={"text"}
                onClick={handleSearchResultsExport}/>
        </Tooltip>
    );
};

export default ActionsHeader;
