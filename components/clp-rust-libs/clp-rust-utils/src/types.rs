//! Shared types and extensions used across CLP components.

use std::cmp::Ordering;
use std::fmt::Display;
use std::fmt::Formatter;
use std::hash::Hash;
use std::hash::Hasher;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::str::FromStr;

use serde::Deserialize;
use serde::Serialize;
use sqlx::MySql;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::mysql::MySqlTypeInfo;
use sqlx::mysql::MySqlValueRef;

/// A marker that tells one kind of [`Id`] from the others and fixes its raw value's type.
pub trait IdMarker {
    /// The type of the raw ID value.
    type Raw: Copy + std::fmt::Debug + Display + Eq + Hash + Ord;
}

/// An ID typed by the kind of entity it identifies.
///
/// # Type Parameters
///
/// * `Marker` - The marker of the ID's kind, which also fixes the type of the raw ID value.
pub struct Id<Marker: IdMarker> {
    raw: Marker::Raw,
    _marker: PhantomData<Marker>,
}

impl<Marker: IdMarker> Id<Marker> {
    /// Factory function.
    ///
    /// # Returns
    ///
    /// The ID with the raw value `raw`.
    #[must_use]
    pub const fn new(raw: Marker::Raw) -> Self {
        Self {
            raw,
            _marker: PhantomData,
        }
    }
}

impl<Marker: IdMarker> std::fmt::Debug for Id<Marker> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Id")
            .field("raw", &self.raw)
            .field("_marker", &self._marker)
            .finish()
    }
}

impl<Marker: IdMarker> Display for Id<Marker> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.raw, formatter)
    }
}

impl<Marker: IdMarker> Clone for Id<Marker> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Marker: IdMarker> Copy for Id<Marker> {}

impl<Marker: IdMarker> PartialEq for Id<Marker> {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl<Marker: IdMarker> Eq for Id<Marker> {}

impl<Marker: IdMarker> PartialOrd for Id<Marker> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<Marker: IdMarker> Ord for Id<Marker> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.raw.cmp(&other.raw)
    }
}

impl<Marker: IdMarker> Hash for Id<Marker> {
    fn hash<HasherType: Hasher>(&self, state: &mut HasherType) {
        self.raw.hash(state);
    }
}

impl<Marker: IdMarker<Raw: sqlx::Type<MySql>>> sqlx::Type<MySql> for Id<Marker> {
    fn type_info() -> MySqlTypeInfo {
        <Marker::Raw as sqlx::Type<MySql>>::type_info()
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        <Marker::Raw as sqlx::Type<MySql>>::compatible(ty)
    }
}

impl<'encode, Marker: IdMarker<Raw: sqlx::Encode<'encode, MySql>>> sqlx::Encode<'encode, MySql>
    for Id<Marker>
{
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <Marker::Raw as sqlx::Encode<'encode, MySql>>::encode_by_ref(&self.raw, buf)
    }
}

impl<'decode, Marker: IdMarker<Raw: sqlx::Decode<'decode, MySql>>> sqlx::Decode<'decode, MySql>
    for Id<Marker>
{
    fn decode(value: MySqlValueRef<'decode>) -> Result<Self, BoxDynError> {
        Ok(Self {
            raw: <Marker::Raw as sqlx::Decode<'decode, MySql>>::decode(value)?,
            _marker: PhantomData,
        })
    }
}

/// An archive's UUID. External storage keys and database values use its canonical text form.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ArchiveUuid {
    value: uuid::Uuid,
}

impl From<crate::archive::ArchiveUuid> for ArchiveUuid {
    fn from(value: crate::archive::ArchiveUuid) -> Self {
        Self {
            value: uuid::Uuid::from_bytes(*value.as_bytes()),
        }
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
    /// ## Forwarded from calls
    ///
    /// * [`uuid::Uuid::parse_str`]'s errors, as [`ParseArchiveUuidError`], if `value` is not a
    ///   valid UUID.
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
        /// # Parameters
        ///
        /// * `str` - The static string slice to wrap.
        ///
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

        /// # Parameters
        ///
        /// * `str` - The string to wrap.
        ///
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

/// Defines a kind of [`Id`]: a marker enum named `<Alias>Marker` and an alias of the [`Id`] that it
/// marks.
///
/// The invocation takes the alias's docstring, which is required, followed by the visibility, the
/// alias's name and the type of the raw ID value. The visibility applies to both the marker and the
/// alias.
macro_rules! define_id {
    ($(#[doc = $doc:expr])+ $vis:vis $alias:ident => $raw:ty $(,)?) => {
        // TODO: Replace `paste` with the `${concat(...)}` meta-variable expression (feature
        // `macro_metavar_expr_concat`) once it's stable, then drop the `paste` dependency.
        ::paste::paste! {
            #[doc = concat!("The marker of [`", stringify!($alias), "`].")]
            $vis enum [<$alias Marker>] {}

            impl crate::types::IdMarker for [<$alias Marker>] {
                type Raw = $raw;
            }

            $(#[doc = $doc])+
            $vis type $alias = crate::types::Id<[<$alias Marker>]>;
        }
    };
}

pub(crate) use define_id;

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::*;

    crate::types::define_id!(
        /// An ID whose raw value is a `u64`.
        U64Id => u64
    );

    crate::types::define_id!(
        /// An ID whose raw value is a `u16`.
        U16Id => u16
    );

    #[test]
    fn id_encodes_as_its_raw_value() {
        const U64_ID_RAW: u64 = 0x0102_0304_0506_0708;
        const U16_ID_RAW: u16 = 0x0102;
        let u64_id = Id::<U64IdMarker> {
            raw: U64_ID_RAW,
            _marker: PhantomData,
        };
        let u16_id = Id::<U16IdMarker> {
            raw: U16_ID_RAW,
            _marker: PhantomData,
        };
        assert_eq!(encode_mysql(&u64_id), encode_mysql(&U64_ID_RAW));
        assert_eq!(encode_mysql(&u16_id), encode_mysql(&U16_ID_RAW));
    }

    #[test]
    fn id_displays_as_its_raw_value() {
        let u64_id = U64Id {
            raw: 1_234_567_890_123,
            _marker: PhantomData,
        };
        let u16_id = U16Id {
            raw: 42,
            _marker: PhantomData,
        };
        assert_eq!(u64_id.to_string(), "1234567890123");
        assert_eq!(u16_id.to_string(), "42");
    }

    #[test]
    fn id_sqlx_type_follows_its_raw_type() {
        assert_eq!(
            <U64Id as sqlx::Type<MySql>>::type_info(),
            <u64 as sqlx::Type<MySql>>::type_info()
        );
        assert_eq!(
            <U16Id as sqlx::Type<MySql>>::type_info(),
            <u16 as sqlx::Type<MySql>>::type_info()
        );
        assert!(<U64Id as sqlx::Type<MySql>>::compatible(
            &<u64 as sqlx::Type<MySql>>::type_info()
        ));
        assert!(!<U64Id as sqlx::Type<MySql>>::compatible(
            &<i64 as sqlx::Type<MySql>>::type_info()
        ));
        assert!(<U16Id as sqlx::Type<MySql>>::compatible(
            &<u16 as sqlx::Type<MySql>>::type_info()
        ));
        assert!(!<U16Id as sqlx::Type<MySql>>::compatible(
            &<i16 as sqlx::Type<MySql>>::type_info()
        ));
    }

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
    fn archive_uuid_from_stored_archive_uuid_keeps_its_bytes() {
        let stored = crate::archive::ArchiveUuid::from_bytes([
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
            0x0f, 0x10,
        ]);
        assert_eq!(
            ArchiveUuid::from(stored),
            "01020304-0506-0708-090a-0b0c0d0e0f10"
                .parse::<ArchiveUuid>()
                .expect("valid UUID should parse")
        );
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

    /// Encodes `value` as a `MySQL` bind argument.
    ///
    /// # Type Parameters
    ///
    /// * `Value` - The type of the value to encode.
    ///
    /// # Returns
    ///
    /// The encoded bytes.
    ///
    /// # Panics
    ///
    /// Panics if `value` fails to encode or encodes as `NULL`.
    fn encode_mysql<Value: for<'encode> sqlx::Encode<'encode, MySql>>(value: &Value) -> Vec<u8> {
        let mut buffer = Vec::new();
        let is_null = value
            .encode_by_ref(&mut buffer)
            .expect("value should encode");
        assert!(matches!(is_null, IsNull::No));
        buffer
    }
}
