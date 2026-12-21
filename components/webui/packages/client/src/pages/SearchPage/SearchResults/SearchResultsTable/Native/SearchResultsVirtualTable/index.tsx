import VirtualTable from "../../../../../../components/VirtualTable";
import type {SearchResult} from "../typings";
import {searchResultsTableColumns} from "./typings";
import {useSearchResults} from "./useSearchResults";


interface SearchResultsVirtualTableProps {
    tableHeight: number;
}

/**
 * Renders search results in a virtual table.
 *
 * @param props
 * @param props.tableHeight
 * @return
 */
const SearchResultsVirtualTable = ({tableHeight}: SearchResultsVirtualTableProps) => {
    const searchResults = useSearchResults();

    return (
        <VirtualTable<SearchResult>
            columns={searchResultsTableColumns}
            dataSource={searchResults}
            pagination={false}
            rowKey={(record) => record._id}
            scroll={{y: tableHeight}}/>
    );
};

export default SearchResultsVirtualTable;
