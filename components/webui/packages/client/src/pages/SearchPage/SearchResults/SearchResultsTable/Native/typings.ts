/**
 * Structure of search results displayed in the table and exported as JSONL.
 */
interface SearchResult {
    _id: string;
    archive_id: string;
    dataset: string;
    filePath: string;
    log_event_idx: number;
    message: string;
    orig_file_id: string;
    orig_file_path: string;
    timestamp: number;
}

export type {SearchResult};
