//! Types that identify CLP archives.

use std::fmt::Display;
use std::fmt::Formatter;
use std::str::FromStr;

use serde::Deserialize;
use serde::Serialize;
use sqlx::MySql;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::mysql::MySqlTypeInfo;
use sqlx::mysql::MySqlValueRef;

crate::types::define_id!(
    /// An archive's ID in the metadata database (`clp_archives.id`).
    pub ArchiveId => u64
);

/// The 16 bytes of a UUID.
pub type UuidBytes = uuid::Bytes;

/// An archive's UUID. Its [`sqlx`] encoding is its 16 bytes (`BINARY(16)`).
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

    /// Factory function.
    ///
    /// # Returns
    ///
    /// The archive UUID made of `bytes` on success.
    ///
    /// # Errors
    ///
    /// ## Forwarded from calls
    ///
    /// * [`UuidBytes::try_from`](TryFrom::try_from)'s errors, as [`InvalidArchiveUuidLengthError`],
    ///   if `bytes` doesn't have exactly 16 bytes.
    fn try_from_slice(bytes: &[u8]) -> Result<Self, InvalidArchiveUuidLengthError> {
        let uuid_bytes = UuidBytes::try_from(bytes).map_err(|_| InvalidArchiveUuidLengthError {
            num_bytes: bytes.len(),
        })?;
        Ok(Self::from_bytes(uuid_bytes))
    }
}

impl FromStr for ArchiveUuid {
    type Err = ParseArchiveUuidError;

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
        Display::fmt(&self.value, formatter)
    }
}

impl sqlx::Type<MySql> for ArchiveUuid {
    fn type_info() -> MySqlTypeInfo {
        <[u8] as sqlx::Type<MySql>>::type_info()
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        <[u8] as sqlx::Type<MySql>>::compatible(ty) && !<str as sqlx::Type<MySql>>::compatible(ty)
    }
}

impl sqlx::Encode<'_, MySql> for ArchiveUuid {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        <&[u8] as sqlx::Encode<MySql>>::encode(self.as_bytes().as_slice(), buf)
    }
}

impl<'decode> sqlx::Decode<'decode, MySql> for ArchiveUuid {
    fn decode(value: MySqlValueRef<'decode>) -> Result<Self, BoxDynError> {
        let bytes = <&[u8] as sqlx::Decode<MySql>>::decode(value)?;
        Self::try_from_slice(bytes).map_err(Into::into)
    }
}

/// An error returned when parsing an invalid archive UUID string.
#[derive(Debug, thiserror::Error)]
#[error("invalid archive UUID {value:?}: {source}")]
pub struct ParseArchiveUuidError {
    value: String,
    source: uuid::Error,
}

/// An error returned when a stored archive UUID doesn't have exactly 16 bytes.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("archive UUID has {num_bytes} bytes instead of {}", size_of::<UuidBytes>())]
struct InvalidArchiveUuidLengthError {
    num_bytes: usize,
}

#[cfg(test)]
mod tests {
    use sqlx::MySql;
    use sqlx::encode::IsNull;

    use super::ArchiveUuid;
    use super::InvalidArchiveUuidLengthError;
    use super::UuidBytes;

    const ARCHIVE_UUID: &str = "018e90e5-8b2a-4a61-a2fc-cac799936caf";

    const ARCHIVE_UUID_BYTES: UuidBytes = [
        0x01, 0x8e, 0x90, 0xe5, 0x8b, 0x2a, 0x4a, 0x61, 0xa2, 0xfc, 0xca, 0xc7, 0x99, 0x93, 0x6c,
        0xaf,
    ];

    #[test]
    fn archive_uuid_converts_to_and_from_its_bytes_in_text_order() -> anyhow::Result<()> {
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
    fn archive_uuid_encodes_as_mysql_binary() {
        let mut encoded = Vec::new();
        let is_null = <ArchiveUuid as sqlx::Encode<MySql>>::encode_by_ref(
            &ArchiveUuid::from_bytes(ARCHIVE_UUID_BYTES),
            &mut encoded,
        )
        .expect("archive UUID should encode");
        assert!(matches!(is_null, IsNull::No));

        let mut expected = Vec::new();
        let expected_is_null =
            <&[u8] as sqlx::Encode<MySql>>::encode(ARCHIVE_UUID_BYTES.as_slice(), &mut expected)
                .expect("bytes should encode");
        assert!(matches!(expected_is_null, IsNull::No));
        assert_eq!(encoded, expected);

        assert_eq!(
            <ArchiveUuid as sqlx::Type<MySql>>::type_info(),
            <[u8] as sqlx::Type<MySql>>::type_info()
        );
        assert!(<ArchiveUuid as sqlx::Type<MySql>>::compatible(
            &<[u8] as sqlx::Type<MySql>>::type_info()
        ));
        assert!(!<ArchiveUuid as sqlx::Type<MySql>>::compatible(
            &<str as sqlx::Type<MySql>>::type_info()
        ));
    }

    #[test]
    fn archive_uuid_from_slice_accepts_only_sixteen_bytes() {
        assert_eq!(
            ArchiveUuid::try_from_slice(&ARCHIVE_UUID_BYTES),
            Ok(ArchiveUuid::from_bytes(ARCHIVE_UUID_BYTES))
        );
        for num_bytes in [0, 15, 17, 36] {
            assert_eq!(
                ArchiveUuid::try_from_slice(&vec![0; num_bytes]),
                Err(InvalidArchiveUuidLengthError { num_bytes })
            );
        }
    }
}
