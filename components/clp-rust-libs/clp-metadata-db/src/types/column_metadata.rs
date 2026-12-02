//! The columns of the datasets that the metadata database stores.

/// The type of a dataset's column.
///
/// Mirror of `clp_s::NodeType` in `components/core/src/clp_s/SchemaTree.hpp`. Must be kept in sync.
#[derive(Debug, sqlx::Type)]
#[repr(u8)]
pub enum ColumnType {
    Integer = 0,
    Float = 1,
    ClpString = 2,
    VarString = 3,
    Boolean = 4,
    Object = 5,
    UnstructuredArray = 6,
    NullValue = 7,
    DeprecatedDateString = 8,
    StructurizedArray = 9,
    Metadata = 10,
    DeltaInteger = 11,
    FormattedFloat = 12,
    DictionaryFloat = 13,
    Timestamp = 14,
    StructurizedText = 15,
    ParentRule = 16,
    UnstructurizedText = 17,
    Unknown = 18,
}
