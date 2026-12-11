//! A fake CLP database for the tests of the crates that look up its metadata.

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetConfig;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::TimeRange;

use crate::ArchiveForView;
use crate::ArchiveLookup;
use crate::ArchiveTimestampRange;
use crate::ArchiveToQuery;
use crate::Dataset;
use crate::DatasetLookup;
use crate::Error;

/// A CLP database that answers lookups from canned metadata and records the calls it receives.
///
/// The datasets in [`Self::datasets`] are the live ones. A lookup returns the canned metadata for
/// its arguments as it is, without applying the lookup's other conditions, and never fails. A
/// lookup returns copies and leaves the canned metadata unchanged.
#[derive(Default)]
pub struct FakeClpDb {
    /// The live datasets.
    pub datasets: Vec<Dataset>,

    /// The archives that [`ArchiveLookup::find_archives_for_query`] returns, by dataset.
    pub archives_for_query: HashMap<DatasetId, Vec<ArchiveToQuery>>,

    /// The archives that [`ArchiveLookup::find_archives_by_time_range`] returns, by dataset.
    pub archives_by_time_range: HashMap<DatasetId, Vec<ArchiveForView>>,

    /// The archives that [`ArchiveLookup::find_archives_by_ids`] returns, by ID.
    pub archives_by_id: HashMap<ArchiveId, ArchiveForView>,

    /// The archive IDs that [`ArchiveLookup::find_archive_ids_by_uuids`] returns, by dataset and
    /// UUID.
    pub archive_ids_by_uuid: HashMap<DatasetId, HashMap<ArchiveUuid, ArchiveId>>,

    /// The calls received, in order.
    pub calls: Vec<Call>,
}

#[async_trait]
impl DatasetLookup for FakeClpDb {
    async fn get_datasets(&mut self) -> Result<Vec<Dataset>, Error> {
        self.calls.push(Call::GetDatasets);
        Ok(self.datasets.iter().map(copy_dataset).collect())
    }

    async fn get_dataset_by_name(&mut self, name: &DatasetName) -> Result<Option<Dataset>, Error> {
        self.calls
            .push(Call::GetDatasetByName { name: name.clone() });
        Ok(self
            .datasets
            .iter()
            .find(|dataset| dataset.name == *name)
            .map(copy_dataset))
    }

    async fn get_dataset_ids_by_names(
        &mut self,
        names: &[DatasetName],
    ) -> Result<HashMap<DatasetName, DatasetId>, Error> {
        self.calls.push(Call::GetDatasetIdsByNames {
            names: names.to_vec(),
        });
        Ok(self
            .datasets
            .iter()
            .filter(|dataset| names.contains(&dataset.name))
            .map(|dataset| (dataset.name.clone(), dataset.id))
            .collect())
    }
}

#[async_trait]
impl ArchiveLookup for FakeClpDb {
    async fn find_archives_for_query(
        &mut self,
        dataset_id: DatasetId,
        time_range: &TimeRange,
        retention_cutoff_millisecs: Option<i64>,
    ) -> Result<Vec<ArchiveToQuery>, Error> {
        self.calls.push(Call::FindArchivesForQuery {
            dataset_id,
            time_range: *time_range,
            retention_cutoff_millisecs,
        });
        Ok(self
            .archives_for_query
            .get(&dataset_id)
            .into_iter()
            .flatten()
            .map(copy_archive_to_query)
            .collect())
    }

    async fn find_archives_by_time_range(
        &mut self,
        dataset_id: DatasetId,
        time_range: &TimeRange,
    ) -> Result<Vec<ArchiveForView>, Error> {
        self.calls.push(Call::FindArchivesByTimeRange {
            dataset_id,
            time_range: *time_range,
        });
        Ok(self
            .archives_by_time_range
            .get(&dataset_id)
            .into_iter()
            .flatten()
            .map(copy_archive_for_view)
            .collect())
    }

    async fn find_archives_by_ids(
        &mut self,
        ids: &[ArchiveId],
    ) -> Result<HashMap<ArchiveId, ArchiveForView>, Error> {
        self.calls
            .push(Call::FindArchivesByIds { ids: ids.to_vec() });
        Ok(ids
            .iter()
            .filter_map(|id| Some((*id, copy_archive_for_view(self.archives_by_id.get(id)?))))
            .collect())
    }

    async fn find_archive_ids_by_uuids(
        &mut self,
        dataset_id: DatasetId,
        uuids: &[ArchiveUuid],
    ) -> Result<HashMap<ArchiveUuid, ArchiveId>, Error> {
        self.calls.push(Call::FindArchiveIdsByUuids {
            dataset_id,
            uuids: uuids.to_vec(),
        });
        let Some(archive_ids) = self.archive_ids_by_uuid.get(&dataset_id) else {
            return Ok(HashMap::new());
        };
        Ok(uuids
            .iter()
            .filter_map(|uuid| Some((*uuid, *archive_ids.get(uuid)?)))
            .collect())
    }
}

/// A call that a [`FakeClpDb`] received, with its arguments.
#[derive(Debug, Eq, PartialEq)]
pub enum Call {
    /// A [`DatasetLookup::get_datasets`] call.
    GetDatasets,

    /// A [`DatasetLookup::get_dataset_by_name`] call.
    GetDatasetByName { name: DatasetName },

    /// A [`DatasetLookup::get_dataset_ids_by_names`] call.
    GetDatasetIdsByNames { names: Vec<DatasetName> },

    /// An [`ArchiveLookup::find_archives_for_query`] call.
    FindArchivesForQuery {
        dataset_id: DatasetId,
        time_range: TimeRange,
        retention_cutoff_millisecs: Option<i64>,
    },

    /// An [`ArchiveLookup::find_archives_by_time_range`] call.
    FindArchivesByTimeRange {
        dataset_id: DatasetId,
        time_range: TimeRange,
    },

    /// An [`ArchiveLookup::find_archives_by_ids`] call.
    FindArchivesByIds { ids: Vec<ArchiveId> },

    /// An [`ArchiveLookup::find_archive_ids_by_uuids`] call.
    FindArchiveIdsByUuids {
        dataset_id: DatasetId,
        uuids: Vec<ArchiveUuid>,
    },
}

/// # Returns
///
/// A copy of `dataset`.
fn copy_dataset(dataset: &Dataset) -> Dataset {
    let Dataset { id, name, config } = dataset;
    let DatasetConfig {
        archive_storage_path,
        retention_period_minutes,
    } = config;
    Dataset {
        id: *id,
        name: name.clone(),
        config: DatasetConfig {
            archive_storage_path: archive_storage_path.clone(),
            retention_period_minutes: *retention_period_minutes,
        },
    }
}

/// # Returns
///
/// A copy of `archive`.
const fn copy_archive_to_query(archive: &ArchiveToQuery) -> ArchiveToQuery {
    let ArchiveToQuery {
        id,
        uuid,
        num_uncompressed_bytes,
        end_timestamp_millisecs,
    } = archive;
    ArchiveToQuery {
        id: *id,
        uuid: *uuid,
        num_uncompressed_bytes: *num_uncompressed_bytes,
        end_timestamp_millisecs: *end_timestamp_millisecs,
    }
}

/// # Returns
///
/// A copy of `archive`.
fn copy_archive_for_view(archive: &ArchiveForView) -> ArchiveForView {
    let ArchiveForView {
        id,
        dataset_id,
        uuid,
        timestamp_range,
    } = archive;
    ArchiveForView {
        id: *id,
        dataset_id: *dataset_id,
        uuid: *uuid,
        timestamp_range: copy_timestamp_range(timestamp_range),
    }
}

/// # Returns
///
/// A copy of `range`.
///
/// # Panics
///
/// Panics if `range`'s begin timestamp exceeds its end timestamp, which its constructor rules out.
fn copy_timestamp_range(range: &ArchiveTimestampRange) -> ArchiveTimestampRange {
    ArchiveTimestampRange::new(
        range.begin_timestamp_millisecs(),
        range.end_timestamp_millisecs(),
    )
    .expect("a copy of a valid timestamp range should be valid")
}
