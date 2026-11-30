//! Decoders of column values that `sqlx` can't decode into their Rust types directly.

use std::string::FromUtf8Error;

use clp_rust_utils::types::ArchiveUuid;
use clp_rust_utils::types::UuidBytes;

/// An archive UUID as stored in a `BINARY(16)` column.
pub struct StoredArchiveUuid {
    pub value: ArchiveUuid,
}

impl TryFrom<Vec<u8>> for StoredArchiveUuid {
    type Error = InvalidStoredUuidLengthError;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        let bytes = UuidBytes::try_from(bytes).map_err(|bytes| InvalidStoredUuidLengthError {
            num_bytes: bytes.len(),
        })?;
        Ok(Self {
            value: ArchiveUuid::from_bytes(bytes),
        })
    }
}

/// A UTF-8 string as stored in a binary column (e.g. `VARBINARY`, or a `utf8mb4_bin` column, which
/// the server reports as binary).
pub struct StoredString {
    pub value: String,
}

impl TryFrom<Vec<u8>> for StoredString {
    type Error = FromUtf8Error;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        Ok(Self {
            value: String::from_utf8(bytes)?,
        })
    }
}

/// An error returned when a stored UUID doesn't have exactly 16 bytes.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("stored UUID has {num_bytes} bytes instead of {}", size_of::<UuidBytes>())]
pub struct InvalidStoredUuidLengthError {
    num_bytes: usize,
}

#[cfg(test)]
mod tests {
    use clp_rust_utils::types::UuidBytes;

    use super::InvalidStoredUuidLengthError;
    use super::StoredArchiveUuid;
    use super::StoredString;

    #[test]
    fn stored_archive_uuid_accepts_only_sixteen_bytes() -> anyhow::Result<()> {
        let bytes: UuidBytes = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let stored = StoredArchiveUuid::try_from(bytes.to_vec())?;
        assert_eq!(stored.value.as_bytes(), &bytes);

        for num_bytes in [0, 15, 17, 36] {
            assert_eq!(
                StoredArchiveUuid::try_from(vec![0; num_bytes]).err(),
                Some(InvalidStoredUuidLengthError { num_bytes })
            );
        }
        Ok(())
    }

    #[test]
    fn stored_string_keeps_valid_utf8_exactly_and_rejects_invalid_utf8() -> anyhow::Result<()> {
        for value in ["ts", "ts ", " 日志\t", ""] {
            let stored = StoredString::try_from(value.as_bytes().to_vec())?;
            assert_eq!(stored.value, value);
        }

        let invalid_bytes = vec![b't', b's', 0xff];
        let error = StoredString::try_from(invalid_bytes.clone())
            .err()
            .expect("invalid UTF-8 should be rejected");
        assert_eq!(error.as_bytes(), invalid_bytes.as_slice());
        Ok(())
    }
}
