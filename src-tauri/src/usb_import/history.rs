//! Resolve history plays only through the catalog that supplied them.
use std::collections::{HashMap, HashSet};

use rbl_export::{
    snapshot::{HistoryFormat, HistoryImport, HistorySource, Snapshot, Track},
    Manifest, ManifestTrack,
};

pub(super) struct Matches {
    one: HashMap<u32, String>,
    legacy: HashMap<u32, String>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Recording {
    pub(super) path: String,
    pub(super) master: Option<(u64, u64)>,
    pub(super) fallback: Option<(u64, String)>,
}

pub(super) struct Recordings {
    one: HashMap<u32, Recording>,
    legacy: HashMap<u32, Recording>,
}

impl Recordings {
    pub(super) fn from_catalogs(
        catalogs: &Snapshot,
        manifest: Option<&Manifest>,
        db_id: u64,
    ) -> Self {
        let entries = manifest
            .filter(|row| row.db_id == 0 || row.db_id == db_id)
            .map_or(&[][..], |row| row.tracks.as_slice());
        let receipts = unique_rows(entries, |row| row.export_id);
        let rows = |library: Option<&rbl_export::snapshot::Library>,
                    identities: &std::collections::BTreeMap<u32, (u64, u64)>| {
            unique_rows(
                library.map_or(&[][..], |library| library.tracks.as_slice()),
                |track| track.id,
            )
            .into_iter()
            .filter_map(|(id, row)| {
                let track = row?;
                let master = identities.get(&id).copied();
                let fallback = master.and_then(|(owner, content)| {
                    if (owner != 0 && owner != db_id) || (owner != 0 && content != 0) {
                        return None;
                    }
                    let entry = receipts
                        .get(&id)
                        .copied()
                        .flatten()
                        .filter(|entry| manifest_matches(track, content, entry))?;
                    Some((entry.library_id, entry.source.clone()))
                });
                Some((
                    id,
                    Recording {
                        path: stick_path(&track.path)?.to_owned(),
                        master,
                        fallback,
                    },
                ))
            })
            .collect()
        };
        Self {
            one: rows(catalogs.one.as_ref(), &catalogs.identity),
            legacy: rows(catalogs.legacy.as_ref(), &catalogs.legacy_identity),
        }
    }

    pub(super) fn for_source(&self, source: &HistorySource) -> &HashMap<u32, Recording> {
        match source.format {
            HistoryFormat::OneLibrary => &self.one,
            HistoryFormat::DeviceLibrary => &self.legacy,
        }
    }
}

impl Matches {
    pub(super) fn for_source(&self, source: &HistorySource) -> &HashMap<u32, String> {
        match source.format {
            HistoryFormat::OneLibrary => &self.one,
            HistoryFormat::DeviceLibrary => &self.legacy,
        }
    }

    // The display merger groups equal names and raw USB IDs. Those IDs are
    // local to each database, so only verified collection matches prove aliasing.
    pub(super) fn aliases_match(
        &self,
        source: &HistorySource,
        aliases: &[HistorySource],
        recordings: Option<&Recordings>,
    ) -> bool {
        aliases.iter().all(|alias| {
            alias.format != source.format
                && alias.has_ordered_ordinals()
                && alias.plays.len() == source.plays.len()
                && source.plays.iter().zip(&alias.plays).all(|(left, right)| {
                    match (
                        self.for_source(source).get(&left.content_id),
                        self.for_source(alias).get(&right.content_id),
                    ) {
                        (Some(left), Some(right)) => left == right,
                        (None, None) => recordings.is_some_and(|recordings| {
                            let left = recordings.for_source(source).get(&left.content_id);
                            let right = recordings.for_source(alias).get(&right.content_id);
                            left.is_some() && left == right
                        }),
                        _ => false,
                    }
                })
        })
    }
}

fn unique_rows<T>(rows: &[T], id: impl Fn(&T) -> u32) -> HashMap<u32, Option<&T>> {
    let mut indexed = HashMap::new();
    for row in rows {
        indexed
            .entry(id(row))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(row));
    }
    indexed
}

fn stick_path(path: &str) -> Option<&str> {
    let relative = path.strip_prefix('/').unwrap_or(path);
    (!relative.contains(['\\', ':', '\0'])
        && relative
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..")))
    .then_some(relative)
}

fn manifest_matches(track: &Track, content: u64, entry: &ManifestTrack) -> bool {
    let Some(audio) = stick_path(&track.path) else {
        return false;
    };
    // Older receipts deliberately omit analysis for nonstandard ANLZ slots.
    let analysis = entry.anlz_dir.is_empty()
        || stick_path(&track.analysis)
            .and_then(|path| path.rsplit_once('/'))
            .is_some_and(|(dir, name)| {
                name == "ANLZ0000.DAT" && stick_path(&entry.anlz_dir) == Some(dir)
            });
    entry.library_id != 0
        && !entry.source.is_empty()
        && (content == 0 || content == entry.library_id)
        && stick_path(&entry.audio) == Some(audio)
        && analysis
}

pub(super) fn matches_manifest_source(live: &str, saved: &str) -> bool {
    if live == saved {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        use std::path::Path;
        use unicode_normalization::UnicodeNormalization;

        // The exact receipt still works for offline audio. A Unicode alias
        // needs proof from the local filesystem, outside the cloud namespace.
        if !Path::new(live).is_absolute()
            || !Path::new(saved).is_absolute()
            || live.starts_with("/contents_")
            || saved.starts_with("/contents_")
            || !live.nfc().eq(saved.nfc())
        {
            return false;
        }
        let Ok(live) = std::fs::metadata(live) else {
            return false;
        };
        let Ok(saved) = std::fs::metadata(saved) else {
            return false;
        };
        live.is_file()
            && saved.is_file()
            && live.ino() != 0
            && live.ino() == saved.ino()
            && live.dev() == saved.dev()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub(super) fn match_tracks<E>(
    catalogs: &Snapshot,
    sessions: &[HistoryImport],
    manifest: Option<&Manifest>,
    db_id: u64,
    mut is_live: impl FnMut(u64, Option<&str>) -> Result<bool, E>,
) -> Result<Matches, E> {
    let mut one_ids = HashSet::new();
    let mut legacy_ids = HashSet::new();
    for session in sessions {
        for source in std::iter::once(&session.source).chain(&session.aliases) {
            let ids = match source.format {
                HistoryFormat::OneLibrary => &mut one_ids,
                HistoryFormat::DeviceLibrary => &mut legacy_ids,
            };
            ids.extend(source.plays.iter().map(|play| play.content_id));
        }
    }
    let entries = manifest
        .filter(|row| row.db_id == 0 || row.db_id == db_id)
        .map_or(&[][..], |row| row.tracks.as_slice());
    let receipts = unique_rows(entries, |row| row.export_id);
    let mut match_catalog = |library: Option<&rbl_export::snapshot::Library>,
                             identities: &std::collections::BTreeMap<u32, (u64, u64)>,
                             needed: &HashSet<u32>|
     -> Result<HashMap<u32, String>, E> {
        let mut matched = HashMap::new();
        for (id, track) in unique_rows(
            library.map_or(&[][..], |library| library.tracks.as_slice()),
            |row| row.id,
        ) {
            if !needed.contains(&id) {
                continue;
            }
            let Some(track) = track else {
                continue;
            };
            let Some(&(owner, content)) = identities.get(&id) else {
                continue;
            };
            if owner != 0 && owner != db_id {
                continue;
            }
            let (master, source) = if owner != 0 && content != 0 {
                (content, None)
            } else {
                let Some(entry) = receipts
                    .get(&id)
                    .copied()
                    .flatten()
                    .filter(|entry| manifest_matches(track, content, entry))
                else {
                    continue;
                };
                (entry.library_id, Some(entry.source.as_str()))
            };
            if is_live(master, source)? {
                matched.insert(id, master.to_string());
            }
        }
        Ok(matched)
    };
    Ok(Matches {
        one: match_catalog(catalogs.one.as_ref(), &catalogs.identity, &one_ids)?,
        legacy: match_catalog(
            catalogs.legacy.as_ref(),
            &catalogs.legacy_identity,
            &legacy_ids,
        )?,
    })
}
