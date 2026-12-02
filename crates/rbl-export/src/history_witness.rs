//! Evidence for an ordinal-only rewrite performed by a managed publication.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    Manifest, incremental,
    snapshot::{HistoryFormat, HistoryImport, HistorySource, Snapshot},
};

const VERSION: u32 = 1;
const MAX_SESSIONS: usize = 128;
const MAX_PLAYS_PER_SESSION: usize = 4096;

pub(crate) fn deserialize_optional<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<OrdinalRewrite>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    // An unknown witness never invalidates the rest of a managed manifest.
    Ok(serde_json::from_value::<OrdinalRewrite>(value)
        .ok()
        .filter(OrdinalRewrite::supported))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogImage {
    one: String,
    classic: Option<String>,
}

impl CatalogImage {
    #[must_use]
    pub fn read(root: &Path) -> Option<Self> {
        let name = crate::export_root_name(root).ok()?;
        let catalog = root.join(name).join("rekordbox");
        let one = incremental::content_digest(&catalog.join("exportLibrary.db")).ok()??;
        let classic = incremental::content_digest(&catalog.join("export.pdb")).ok()?;
        let wal = incremental::content_digest(&catalog.join("exportLibrary.db-wal")).ok()?;
        Self::new(one, classic, wal.as_deref())
    }

    pub(crate) fn from_signatures(
        name: &str,
        signatures: &BTreeMap<String, Option<String>>,
    ) -> Option<Self> {
        let file = |name_part| signatures.get(&format!("{name}/rekordbox/{name_part}"));
        let one = file("exportLibrary.db")?.clone()?;
        let classic = file("export.pdb")?.clone();
        Self::new(one, classic, file("exportLibrary.db-wal")?.as_deref())
    }

    fn new(one: String, classic: Option<String>, wal: Option<&str>) -> Option<Self> {
        // A checkpointed image is enough for this path. A private WAL may
        // supply committed rows outside that image, so leave it unbound.
        (wal.is_none() || wal == Some(blake3::hash(&[]).to_hex().as_str()))
            .then_some(Self { one, classic })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Positions {
    before: Vec<i64>,
    after: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrdinalRewrite {
    version: u32,
    before: CatalogImage,
    after: CatalogImage,
    sessions: BTreeMap<i64, Positions>,
    seal: String,
}

impl OrdinalRewrite {
    pub(crate) fn capture(
        before_image: CatalogImage,
        after_image: CatalogImage,
        before: &(Snapshot, Vec<HistoryImport>),
        planned: &Snapshot,
        after: &(Snapshot, Vec<HistoryImport>),
        owner: u64,
    ) -> Option<Self> {
        let sessions = before.1.iter().filter_map(|entry| {
            if !entry.source.is_sparse() || !entry.aliases.is_empty() {
                return None;
            }
            let id = entry.source.session_id;
            if !matches!(planned.history.iter().filter(|session| session.id == id).collect::<Vec<_>>().as_slice(),
                [session] if **session == entry.history)
            {
                return None;
            }
            let mut targets = after.1.iter().filter(|target| {
                target.source.session_id == id && target.source.format == HistoryFormat::OneLibrary
            });
            let target = targets.next()?;
            let [classic] = target.aliases.as_slice() else { return None; };
            if targets.next().is_some() || target.history != entry.history
                || classic.format != HistoryFormat::DeviceLibrary
                || !same_recordings(&before.0, &entry.source, &after.0, &target.source, owner)
                || !same_recordings(&after.0, &target.source, &after.0, classic, owner)
            {
                return None;
            }
            let before = ordinals(&entry.source)?;
            let after = ordinals(&target.source)?;
            (before != after).then_some((id, Positions { before, after }))
        }).take(MAX_SESSIONS + 1).collect::<BTreeMap<_, _>>();
        (!sessions.is_empty() && sessions.len() <= MAX_SESSIONS).then(|| Self {
            version: VERSION,
            before: before_image,
            after: after_image,
            sessions,
            seal: String::new(),
        })
    }

    pub(crate) fn seal(
        mut self,
        image: Option<CatalogImage>,
        epoch: &str,
        structure: &str,
    ) -> Option<Self> {
        if image.as_ref() != Some(&self.after) {
            return None;
        }
        self.seal = self.digest(epoch, structure)?;
        Some(self)
    }

    #[must_use]
    pub fn verified<'a>(
        manifest: &'a Manifest,
        owner: u64,
        image: &CatalogImage,
    ) -> Option<&'a Self> {
        let epoch = manifest.history_epoch(owner)?;
        let generation = manifest.generation.as_ref()?;
        let candidate = generation.history_ordinal_rewrite.as_ref()?;
        (&candidate.after == image
            && candidate.digest(epoch, &generation.structure)? == candidate.seal)
            .then_some(candidate)
    }

    #[must_use]
    pub fn proves(
        &self,
        image: &CatalogImage,
        id: i64,
        before: &[Option<i64>],
        after: &[Option<i64>],
    ) -> bool {
        &self.before == image
            && self.sessions.get(&id).is_some_and(|positions| {
                before
                    .iter()
                    .copied()
                    .eq(positions.before.iter().copied().map(Some))
                    && after
                        .iter()
                        .copied()
                        .eq(positions.after.iter().copied().map(Some))
            })
    }

    fn supported(&self) -> bool {
        self.version == VERSION
            && !self.sessions.is_empty()
            && self.sessions.len() <= MAX_SESSIONS
            && self.sessions.values().all(|positions| {
                !positions.before.is_empty()
                    && positions.before.len() <= MAX_PLAYS_PER_SESSION
                    && positions.before.len() == positions.after.len()
                    && positions.before != positions.after
                    && [positions.before.as_slice(), positions.after.as_slice()]
                        .iter()
                        .all(|list| {
                            list.first().is_some_and(|first| *first >= 0)
                                && list.windows(2).all(|pair| pair[0] < pair[1])
                        })
            })
    }

    fn digest(&self, epoch: &str, structure: &str) -> Option<String> {
        incremental::digest(&(
            "usb-history-ordinal-rewrite-v1",
            epoch,
            structure,
            self.version,
            &self.before,
            &self.after,
            &self.sessions,
        ))
        .ok()
    }
}

fn ordinals(source: &HistorySource) -> Option<Vec<i64>> {
    if source.plays.len() > MAX_PLAYS_PER_SESSION || !source.has_ordered_ordinals() {
        return None;
    }
    source.plays.iter().map(|play| play.ordinal).collect()
}

fn same_recordings(
    left_catalog: &Snapshot,
    left: &HistorySource,
    right_catalog: &Snapshot,
    right: &HistorySource,
    owner: u64,
) -> bool {
    let identity = |catalog: &Snapshot, format, id| {
        match format {
            HistoryFormat::OneLibrary => catalog.identity.get(&id),
            HistoryFormat::DeviceLibrary => catalog.legacy_identity.get(&id),
        }
        .copied()
        .filter(|&(db, track)| db == owner && track != 0)
    };
    ordinals(left).is_some()
        && ordinals(right).is_some()
        && left.plays.len() == right.plays.len()
        && left.plays.iter().zip(&right.plays).all(|(a, b)| {
            let a = identity(left_catalog, left.format, a.content_id);
            a.is_some() && a == identity(right_catalog, right.format, b.content_id)
        })
}
