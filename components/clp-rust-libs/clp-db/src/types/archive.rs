//! The archives that the CLP database stores, and their timestamp ranges.

use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;

/// An archive's inclusive range of timestamps, in Unix epoch milliseconds.
///
/// The begin timestamp never exceeds the end timestamp. An archive without timestamps has the range
/// [`ArchiveTimestampRange::WITHOUT_TIMESTAMPS`], since `clp_archives` stores both timestamps as
/// `NOT NULL` columns (the begin timestamp is part of its primary and partition keys). An archive
/// whose events all have timestamp 0 has the same range, so the two can't be told apart.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveTimestampRange {
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

impl ArchiveTimestampRange {
    /// The range of an archive without timestamps.
    pub const WITHOUT_TIMESTAMPS: Self = Self {
        begin_timestamp_millisecs: 0,
        end_timestamp_millisecs: 0,
    };

    /// Factory function.
    ///
    /// # Returns
    ///
    /// The range between the given inclusive timestamps on success.
    ///
    /// # Errors
    ///
    /// ## Returned directly
    ///
    /// * [`InvalidArchiveTimestampRangeError`] if `begin_timestamp_millisecs` exceeds
    ///   `end_timestamp_millisecs`.
    pub const fn new(
        begin_timestamp_millisecs: i64,
        end_timestamp_millisecs: i64,
    ) -> Result<Self, InvalidArchiveTimestampRangeError> {
        if begin_timestamp_millisecs > end_timestamp_millisecs {
            return Err(InvalidArchiveTimestampRangeError {
                begin_timestamp_millisecs,
                end_timestamp_millisecs,
            });
        }
        Ok(Self {
            begin_timestamp_millisecs,
            end_timestamp_millisecs,
        })
    }

    #[must_use]
    pub const fn begin_timestamp_millisecs(&self) -> i64 {
        self.begin_timestamp_millisecs
    }

    #[must_use]
    pub const fn end_timestamp_millisecs(&self) -> i64 {
        self.end_timestamp_millisecs
    }

    /// # Returns
    ///
    /// Whether the range isn't [`Self::WITHOUT_TIMESTAMPS`].
    #[must_use]
    pub const fn has_timestamps(&self) -> bool {
        self.begin_timestamp_millisecs != Self::WITHOUT_TIMESTAMPS.begin_timestamp_millisecs
            || self.end_timestamp_millisecs != Self::WITHOUT_TIMESTAMPS.end_timestamp_millisecs
    }

    /// # Returns
    ///
    /// The span of the range, `end - begin`. It never overflows.
    #[must_use]
    pub const fn span_millisecs(&self) -> u64 {
        self.end_timestamp_millisecs
            .abs_diff(self.begin_timestamp_millisecs)
    }
}

/// An error returned when an archive's begin timestamp exceeds its end timestamp.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "archive begin timestamp {begin_timestamp_millisecs} is greater than end timestamp \
     {end_timestamp_millisecs}"
)]
pub struct InvalidArchiveTimestampRangeError {
    begin_timestamp_millisecs: i64,
    end_timestamp_millisecs: i64,
}

/// The metadata of an archive to insert. The database assigns its ID and creation time.
#[derive(Debug)]
pub struct NewArchive {
    pub uuid: ArchiveUuid,
    pub timestamp_range: ArchiveTimestampRange,
    pub num_uncompressed_bytes: u64,
    pub num_compressed_bytes: u64,
}

/// The metadata of an archive as the archive manager selects it.
#[derive(Clone, Debug)]
pub struct ArchiveForView {
    pub id: ArchiveId,
    pub dataset_id: DatasetId,
    pub uuid: ArchiveUuid,
    pub timestamp_range: ArchiveTimestampRange,
}

/// The metadata of an archive selected for a query.
#[derive(Clone, Debug)]
pub struct ArchiveToQuery {
    pub id: ArchiveId,
    pub uuid: ArchiveUuid,
    pub num_uncompressed_bytes: u64,
    pub end_timestamp_millisecs: i64,
}

#[cfg(test)]
mod tests {
    use super::ArchiveTimestampRange;
    use super::InvalidArchiveTimestampRangeError;

    #[test]
    fn archive_timestamp_range_rejects_only_a_begin_after_the_end() -> anyhow::Result<()> {
        for (begin, end) in [(0, 0), (-1, 1), (5, 5), (i64::MIN, i64::MAX)] {
            let range = ArchiveTimestampRange::new(begin, end)?;
            assert_eq!(range.begin_timestamp_millisecs(), begin);
            assert_eq!(range.end_timestamp_millisecs(), end);
        }
        for (begin, end) in [(1, 0), (i64::MAX, i64::MIN)] {
            assert_eq!(
                ArchiveTimestampRange::new(begin, end),
                Err(InvalidArchiveTimestampRangeError {
                    begin_timestamp_millisecs: begin,
                    end_timestamp_millisecs: end,
                })
            );
        }
        Ok(())
    }

    #[test]
    fn has_timestamps_is_false_only_for_the_range_without_timestamps() -> anyhow::Result<()> {
        assert!(!ArchiveTimestampRange::WITHOUT_TIMESTAMPS.has_timestamps());
        for (begin, end) in [(0, 1), (-1, 0), (1, 1), (-1, -1), (i64::MIN, i64::MAX)] {
            assert!(ArchiveTimestampRange::new(begin, end)?.has_timestamps());
        }
        Ok(())
    }

    #[test]
    fn span_millisecs_covers_every_valid_range_without_overflow() -> anyhow::Result<()> {
        for (begin, end, span) in [
            (0, 0, 0),
            (-5, 5, 10),
            (i64::MIN, i64::MIN, 0),
            (i64::MAX, i64::MAX, 0),
            (i64::MIN, 0, i64::MIN.unsigned_abs()),
            (0, i64::MAX, i64::MAX.cast_unsigned()),
            (i64::MIN, i64::MAX, u64::MAX),
        ] {
            assert_eq!(
                ArchiveTimestampRange::new(begin, end)?.span_millisecs(),
                span
            );
        }
        Ok(())
    }
}
