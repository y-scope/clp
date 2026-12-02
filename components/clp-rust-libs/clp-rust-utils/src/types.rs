//! Shared types and extensions used across CLP components.

use std::fmt::Display;
use std::fmt::Formatter;
use std::num::NonZeroU64;
use std::str::FromStr;

use serde::Deserialize;
use serde::Serialize;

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
