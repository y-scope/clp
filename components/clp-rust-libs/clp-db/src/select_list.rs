//! The `SELECT` lists of row projections.

pub use clp_db_macros::SelectList;

/// A row projection that `sqlx::FromRow` decodes from a fixed list of columns.
///
/// Derive it with `#[derive(SelectList)]` on a struct that also derives `sqlx::FromRow`.
pub trait SelectList {
    /// The comma-separated, backtick-quoted columns that a `sqlx::FromRow` derive of the same
    /// struct decodes, in field order.
    const SELECT_LIST: &'static str;
}

#[cfg(test)]
#[expect(
    dead_code,
    reason = "the test rows exist only to derive `SelectList` on"
)]
mod tests {
    use crate::SelectList;

    #[test]
    fn select_list_lists_plain_fields_in_order() {
        #[derive(sqlx::FromRow, SelectList)]
        struct Row {
            id: u64,
            name: String,
            size: u64,
        }

        assert_eq!(Row::SELECT_LIST, "`id`, `name`, `size`");
    }

    #[test]
    fn select_list_uses_renamed_column() {
        #[derive(sqlx::FromRow, SelectList)]
        struct Row {
            id: u64,
            #[sqlx(rename = "type")]
            column_type: u8,
        }

        assert_eq!(Row::SELECT_LIST, "`id`, `type`");
    }

    #[test]
    fn select_list_ignores_try_from() {
        #[derive(sqlx::FromRow, SelectList)]
        struct Row {
            #[sqlx(try_from = "Vec<u8>")]
            name: String,
        }

        assert_eq!(Row::SELECT_LIST, "`name`");
    }

    #[test]
    fn select_list_unraws_raw_identifiers() {
        #[derive(sqlx::FromRow, SelectList)]
        struct Row {
            r#type: u8,
        }

        assert_eq!(Row::SELECT_LIST, "`type`");
    }

    #[test]
    fn select_list_escapes_backticks_in_column_names() {
        #[derive(sqlx::FromRow, SelectList)]
        struct Row {
            #[sqlx(rename = "odd`name")]
            name: String,
        }

        assert_eq!(Row::SELECT_LIST, "`odd``name`");
    }

    #[test]
    fn select_list_is_derived_for_generic_structs() {
        #[derive(sqlx::FromRow, SelectList)]
        struct Row<Value> {
            id: u64,
            value: Value,
        }

        assert_eq!(<Row<String> as SelectList>::SELECT_LIST, "`id`, `value`");
    }
}
