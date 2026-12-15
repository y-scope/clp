import {useEffect} from "react";

import VirtualTable from "../../../../../../components/VirtualTable";
import useSearchStore from "../../../../SearchState/index";
import type {SearchResult} from "../typings";
import {searchResultsTableColumns} from "./typings";
import {useSearchResults} from "./useSearchResults";


interface SearchResultsVirtualTableProps {
    tableHeight: number;
}

/**
 * Renders search results in a virtual table and syncs its row count to the search store.
 *
 * @param props
 * @param props.tableHeight
 * @return
 */
const SearchResultsVirtualTable = ({tableHeight}: SearchResultsVirtualTableProps) => {
    const searchJobId = useSearchStore((state) => state.searchJobId);
    const hits = useSearchStore((state) => state.hits);
    const partialResults = useSearchResults(null === hits ?
        searchJobId :
        null);
    const searchResults = "done" === hits?.status ?
        hits.results :
        partialResults;

    useEffect(() => {
        const state = useSearchStore.getState();
        if (searchJobId === state.searchJobId && null === state.hits) {
            state.updateNumSearchResultsTable(searchResults?.length ?? 0);
        }
    }, [
        searchJobId,
        searchResults,
    ]);

    return (
        <VirtualTable<SearchResult>
            columns={searchResultsTableColumns}
            dataSource={searchResults || []}
            pagination={false}
            rowKey={(record) => record._id}
            scroll={{y: tableHeight}}/>
    );
};

export default SearchResultsVirtualTable;
