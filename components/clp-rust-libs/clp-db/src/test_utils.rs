//! A fake CLP database for the tests of the crates that look up its metadata.

use std::collections::HashMap;

use async_trait::async_trait;
use clp_rust_utils::archive::ArchiveId;
use clp_rust_utils::archive::ArchiveUuid;
use clp_rust_utils::dataset::DatasetId;
use clp_rust_utils::dataset::DatasetName;
use clp_rust_utils::job_config::TimeRange;

use crate::ArchiveForView;
use crate::ArchiveLookup;
use crate::ArchiveToQuery;
use crate::Dataset;
use crate::DatasetLookup;
use crate::Error;

/// A CLP database that answers lookups from canned metadata and records the calls it receives.
///
/// The datasets in [`Self::datasets`] are the live ones. A lookup returns the canned metadata for
/// its arguments as it is, without applying the lookup's other conditions, and never fails. A
/// lookup that returns a dataset or an archive moves it out of the fake, so later lookups don't
/// find it.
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
        Ok(std::mem::take(&mut self.datasets))
    }

    async fn get_dataset_by_name(&mut self, name: &DatasetName) -> Result<Option<Dataset>, Error> {
        self.calls
            .push(Call::GetDatasetByName { name: name.clone() });
        let index = self
            .datasets
            .iter()
            .position(|dataset| dataset.name == *name);
        Ok(index.map(|index| self.datasets.remove(index)))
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
            .remove(&dataset_id)
            .unwrap_or_default())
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
            .remove(&dataset_id)
            .unwrap_or_default())
    }

    async fn find_archives_by_ids(
        &mut self,
        ids: &[ArchiveId],
    ) -> Result<HashMap<ArchiveId, ArchiveForView>, Error> {
        self.calls
            .push(Call::FindArchivesByIds { ids: ids.to_vec() });
        Ok(ids
            .iter()
            .filter_map(|id| self.archives_by_id.remove_entry(id))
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
