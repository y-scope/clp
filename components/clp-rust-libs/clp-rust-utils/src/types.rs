//! Shared types and extensions used across CLP components.

use std::fmt::Display;
use std::fmt::Formatter;
use std::num::NonZeroU64;
use std::str::FromStr;

use serde::Deserialize;
use serde::Serialize;
use sqlx::MySql;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::mysql::MySqlTypeInfo;
use sqlx::mysql::MySqlValueRef;

/// The 16 bytes of a UUID.
pub type UuidBytes = uuid::Bytes;

/// An archive's ID in the metadata database (`clp_archives.id`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ArchiveId {
    value: u64,
}

crate::impl_sqlx_type!(ArchiveId => u64);

impl sqlx::Encode<'_, MySql> for ArchiveId {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <u64 as sqlx::Encode<MySql>>::encode_by_ref(&self.value, buf)
    }
}

impl<'decode> sqlx::Decode<'decode, MySql> for ArchiveId {
    fn decode(value: MySqlValueRef<'decode>) -> Result<Self, BoxDynError> {
        Ok(Self {
            value: <u64 as sqlx::Decode<MySql>>::decode(value)?,
        })
    }
}

/// An archive's UUID. External storage keys and its [`sqlx`] encoding use its canonical text form.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ArchiveUuid {
    value: uuid::Uuid,
}

impl ArchiveUuid {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The archive UUID made of `bytes`.
    #[must_use]
    pub const fn from_bytes(bytes: UuidBytes) -> Self {
        Self {
            value: uuid::Uuid::from_bytes(bytes),
        }
    }

    /// # Returns
    ///
    /// The 16 bytes of the archive UUID.
    #[must_use]
    pub const fn as_bytes(&self) -> &UuidBytes {
        self.value.as_bytes()
    }
}

impl FromStr for ArchiveUuid {
    type Err = ParseArchiveUuidError;

    /// Creates an archive UUID from a UUID string accepted by [`uuid::Uuid::parse_str`].
    ///
    /// # Returns
    ///
    /// The parsed archive UUID on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    ///
    /// * [`ParseArchiveUuidError`] if `value` is not a valid UUID.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let uuid = uuid::Uuid::parse_str(value).map_err(|source| ParseArchiveUuidError {
            value: value.to_owned(),
            source,
        })?;
        Ok(Self { value: uuid })
    }
}

impl Display for ArchiveUuid {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(formatter)
    }
}

impl sqlx::Type<MySql> for ArchiveUuid {
    fn type_info() -> MySqlTypeInfo {
        <str as sqlx::Type<MySql>>::type_info()
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        <str as sqlx::Type<MySql>>::compatible(ty)
    }
}

impl sqlx::Encode<'_, MySql> for ArchiveUuid {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <String as sqlx::Encode<MySql>>::encode(self.to_string(), buf)
    }
}

impl<'decode> sqlx::Decode<'decode, MySql> for ArchiveUuid {
    fn decode(value: MySqlValueRef<'decode>) -> Result<Self, BoxDynError> {
        let value = <&str as sqlx::Decode<MySql>>::decode(value)?;
        value.parse::<Self>().map_err(Into::into)
    }
}

/// An error returned when parsing an invalid external archive UUID string.
#[derive(Debug, thiserror::Error)]
#[error("invalid archive UUID {value:?}: {source}")]
pub struct ParseArchiveUuidError {
    value: String,
    source: uuid::Error,
}

/// A dataset's ID in the metadata database (`clp_datasets.id`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct DatasetId {
    value: u16,
}

crate::impl_sqlx_type!(DatasetId => u16);

impl sqlx::Encode<'_, MySql> for DatasetId {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <u16 as sqlx::Encode<MySql>>::encode_by_ref(&self.value, buf)
    }
}

impl<'decode> sqlx::Decode<'decode, MySql> for DatasetId {
    fn decode(value: MySqlValueRef<'decode>) -> Result<Self, BoxDynError> {
        Ok(Self {
            value: <u16 as sqlx::Decode<MySql>>::decode(value)?,
        })
    }
}

/// The token that identifies a session to the query tasks streaming results to it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct SessionToken {
    // Serialized as a string so stored query job configs stay JSON-shaped.
    #[serde(with = "uuid::serde::hyphenated")]
    value: uuid::Uuid,
}

impl SessionToken {
    /// Factory function.
    ///
    /// Generates a random session token.
    ///
    /// # Returns
    ///
    /// The newly generated token.
    #[must_use]
    pub fn generate() -> Self {
        Self {
            value: uuid::Uuid::new_v4(),
        }
    }
}

impl From<uuid::Uuid> for SessionToken {
    fn from(value: uuid::Uuid) -> Self {
        Self { value }
    }
}

impl FromStr for SessionToken {
    type Err = ParseSessionTokenError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let token = uuid::Uuid::parse_str(value).map_err(|source| ParseSessionTokenError {
            value: value.to_owned(),
            source,
        })?;
        Ok(Self { value: token })
    }
}

impl Display for SessionToken {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(formatter)
    }
}

/// An error returned when parsing an invalid session token string.
#[derive(Debug, thiserror::Error)]
#[error("invalid session token {value:?}: {source}")]
pub struct ParseSessionTokenError {
    value: String,
    source: uuid::Error,
}

/// A strictly positive `i64`, in the range `[1, i64::MAX]`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "NonZeroU64", into = "i64")]
pub struct PositiveI64 {
    value: i64,
}

impl PositiveI64 {
    /// # Returns
    ///
    /// The wrapped value if `value` is positive, or `None` otherwise.
    #[must_use]
    pub const fn new(value: i64) -> Option<Self> {
        if value > 0 {
            Some(Self { value })
        } else {
            None
        }
    }

    /// # Returns
    ///
    /// The wrapped value.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.value
    }
}

impl TryFrom<NonZeroU64> for PositiveI64 {
    type Error = PositiveI64OverflowError;

    fn try_from(value: NonZeroU64) -> Result<Self, Self::Error> {
        let converted =
            i64::try_from(value.get()).map_err(|_| PositiveI64OverflowError { value })?;
        Ok(Self { value: converted })
    }
}

impl From<PositiveI64> for i64 {
    fn from(value: PositiveI64) -> Self {
        value.value
    }
}

/// An error returned when a [`NonZeroU64`] exceeds `i64::MAX`.
#[derive(Debug, thiserror::Error)]
#[error("{value} exceeds i64::MAX")]
pub struct PositiveI64OverflowError {
    value: NonZeroU64,
}

pub mod non_empty_string {
    use non_empty_string::NonEmptyString;

    /// Trait for creating [`NonEmptyString`] instances from an expected non-empty string.
    pub trait ExpectedNonEmpty {
        /// # Returns
        ///
        /// A [`NonEmptyString`] of the provided static string slice.
        ///
        /// # Panics
        ///
        /// Panics if the provided static string slice is empty.
        #[must_use]
        fn from_static_str(str: &'static str) -> NonEmptyString {
            NonEmptyString::new(str.to_owned()).expect("static &str shouldn't be empty")
        }

        /// # Returns
        ///
        /// A [`NonEmptyString`] of the provided string.
        ///
        /// # Panics
        ///
        /// Panics if the provided string is empty.
        #[must_use]
        fn from_string(str: String) -> NonEmptyString {
            NonEmptyString::new(str).expect("string shouldn't be empty")
        }
    }

    impl ExpectedNonEmpty for NonEmptyString {}
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::*;

    #[test]
    fn archive_uuid_encodes_as_mysql_text() {
        const ARCHIVE_UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";
        let archive_uuid = ARCHIVE_UUID
            .parse::<ArchiveUuid>()
            .expect("valid UUID should parse");
        let mut buffer = Vec::new();
        let is_null =
            <ArchiveUuid as sqlx::Encode<sqlx::MySql>>::encode_by_ref(&archive_uuid, &mut buffer)
                .expect("archive UUID should encode");
        assert!(matches!(is_null, sqlx::encode::IsNull::No));
        assert_eq!(usize::from(buffer[0]), ARCHIVE_UUID.len());
        assert_eq!(&buffer[1..], ARCHIVE_UUID.as_bytes());
        assert!(<ArchiveUuid as sqlx::Type<sqlx::MySql>>::compatible(
            &<str as sqlx::Type<sqlx::MySql>>::type_info()
        ));
        assert!(!<ArchiveUuid as sqlx::Type<sqlx::MySql>>::compatible(
            &<[u8] as sqlx::Type<sqlx::MySql>>::type_info()
        ));
    }

    #[test]
    fn archive_uuid_converts_to_and_from_its_bytes_in_text_order() -> anyhow::Result<()> {
        const ARCHIVE_UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";
        const ARCHIVE_UUID_BYTES: UuidBytes = [
            0x01, 0x8e, 0x90, 0xe5, 0x8b, 0x2a, 0x4a, 0x61, 0xa2, 0xfc, 0xca, 0xc7, 0x99, 0x93,
            0x6c, 0xaf,
        ];
        assert_eq!(
            ArchiveUuid::from_bytes(ARCHIVE_UUID_BYTES).to_string(),
            ARCHIVE_UUID
        );
        assert_eq!(
            ARCHIVE_UUID.parse::<ArchiveUuid>()?.as_bytes(),
            &ARCHIVE_UUID_BYTES
        );
        Ok(())
    }

    #[test]
    fn parse_archive_uuid_accepts_valid_uuid_representations() {
        const ARCHIVE_UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";
        for value in [
            ARCHIVE_UUID.to_owned(),
            ARCHIVE_UUID.to_ascii_uppercase(),
            ARCHIVE_UUID.replace('-', ""),
            format!("{{{ARCHIVE_UUID}}}"),
            format!("urn:uuid:{ARCHIVE_UUID}"),
        ] {
            let parsed = value
                .parse::<ArchiveUuid>()
                .expect("valid UUID should parse");
            assert_eq!(parsed.to_string(), ARCHIVE_UUID);
        }
    }

    #[test]
    fn parse_archive_uuid_rejects_invalid_uuids() {
        for value in ["", "not-a-uuid", "018e90e5-8b2a-4a61-a2fc-cac799936cag"] {
            let error = value
                .parse::<ArchiveUuid>()
                .expect_err("invalid UUID should be rejected");
            assert_eq!(error.value, value);
            assert!(
                error.to_string().contains(&format!("{value:?}")),
                "parse error should include the invalid archive UUID"
            );
        }
    }

    #[test]
    fn parse_session_token_rejects_invalid_uuids() {
        const VALUE: &str = "not-a-uuid";
        let error = VALUE
            .parse::<SessionToken>()
            .expect_err("invalid UUID should be rejected");
        assert_eq!(error.value, VALUE);
    }

    #[test]
    fn positive_i64_new_accepts_only_positive_values() {
        for value in [1, i64::MAX] {
            let positive = PositiveI64::new(value).expect("positive value should be accepted");
            assert_eq!(positive.get(), value);
        }
        for value in [0, -1, i64::MIN] {
            assert_eq!(PositiveI64::new(value), None);
        }
    }

    #[test]
    fn positive_i64_try_from_non_zero_u64_rejects_values_above_i64_max() {
        for value in [1, i64::MAX] {
            let non_zero = NonZeroU64::new(value.cast_unsigned()).expect("value should be nonzero");
            let positive =
                PositiveI64::try_from(non_zero).expect("value within range should convert");
            assert_eq!(positive.get(), value);
        }
        for value in [i64::MAX.cast_unsigned() + 1, u64::MAX] {
            let non_zero = NonZeroU64::new(value).expect("value should be nonzero");
            let error = PositiveI64::try_from(non_zero)
                .expect_err("value above i64::MAX should be rejected");
            assert_eq!(error.value, non_zero);
            assert_eq!(error.to_string(), format!("{value} exceeds i64::MAX"));
        }
    }

    #[test]
    fn positive_i64_round_trips_as_msgpack_integer() {
        for value in [1, i64::MAX] {
            let positive = PositiveI64::new(value).expect("positive value should be accepted");
            let serialized = rmp_serde::to_vec(&positive).expect("positive i64 should serialize");
            assert_eq!(
                serialized,
                rmp_serde::to_vec(&value).expect("i64 should serialize")
            );
            let deserialized = rmp_serde::from_slice::<PositiveI64>(&serialized)
                .expect("positive i64 should deserialize");
            assert_eq!(deserialized, positive);
        }
    }

    #[test]
    fn positive_i64_msgpack_deserialization_rejects_out_of_range_values() {
        for serialized in [
            rmp_serde::to_vec(&0_i64),
            rmp_serde::to_vec(&-1_i64),
            rmp_serde::to_vec(&(i64::MAX.cast_unsigned() + 1)),
        ] {
            let serialized = serialized.expect("integer should serialize");
            rmp_serde::from_slice::<PositiveI64>(&serialized)
                .expect_err("out-of-range integer should be rejected");
        }
    }
}
