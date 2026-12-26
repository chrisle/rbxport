//! Resolve history plays only through the catalog that supplied them.
use std::collections::{BTreeMap, HashMap, HashSet};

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
                    if owner != 0 && (owner != db_id || content != 0) {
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

    /// A sealed publication identifies a shared history and its ordered
    /// prefix. Admit an append from one catalog and hold divergent appends.
    pub(super) fn reconcile_owned_appends(
        &self, histories: Vec<HistoryImport>, manifest: &Manifest,
    ) -> (Vec<HistoryImport>, Vec<(String, usize)>) {
        let Some(baseline) = &manifest.baseline else { return (histories, Vec::new()) };
        let owner = manifest.db_id;
        let by_recording = unique_rows(&manifest.tracks, |track| track.library_id);
        let prior_one: HashMap<_, _> = baseline.history.iter().filter(|row| !row.folder)
            .map(|row| (row.id, row)).collect();
        let prior_legacy: HashMap<_, _> = baseline.legacy_history.iter().filter(|row| !row.folder)
            .map(|row| (row.id, row)).collect();
        let mut by_source = BTreeMap::new();
        for (index, entry) in histories.iter().enumerate() {
            let key = (entry.source.format == HistoryFormat::OneLibrary, entry.source.session_id);
            by_source.entry(key).and_modify(|index| *index = None).or_insert(Some(index));
        }
        let mut histories: Vec<_> = histories.into_iter().map(Some).collect();
        let mut conflicts = Vec::new();
        for (&(is_one, id), &index) in &by_source {
            let (true, Some(index), Some(Some(other))) = (is_one, index, by_source.get(&(false, id))) else {
                continue;
            };
            let (Some(one), Some(legacy)) = (&histories[index], &histories[*other]) else { continue };
            let (Some(old_one), Some(old_legacy)) = (prior_one.get(&id), prior_legacy.get(&id)) else { continue };
            if !one.aliases.is_empty() || !legacy.aliases.is_empty()
                || old_one.name != one.history.name || old_one.name != legacy.history.name
                || old_one.name != old_legacy.name || old_one.tracks != old_legacy.tracks
                || old_one.tracks.is_empty()
            {
                continue;
            }
            let (longer, shorter) = if one.source.plays.len() > legacy.source.plays.len() {
                (index, *other)
            } else {
                (*other, index)
            };
            let (Some(long), Some(short)) = (&histories[longer], &histories[shorter]) else { continue };
            let prefix = old_one.tracks.len();
            if short.source.plays.len() < prefix || long.source.plays.len() <= prefix {
                continue;
            }
            let proves_prefix = |source: &HistorySource| {
                source.plays.iter().enumerate().all(|(index, play)| {
                    if i64::try_from(index + 1).ok() != play.ordinal {
                        return false;
                    }
                    let Some(recording) = self.for_source(source).get(&play.content_id) else { return false };
                    let Some((db_id, track)) = recording.master else { return false };
                    db_id == owner && track != 0 && by_recording.get(&track).copied().flatten()
                        .is_some_and(|row| {
                            row.preserved == Some(false)
                                && stick_path(&row.audio) == Some(recording.path.as_str())
                                && baseline.identity.get(&row.export_id) == Some(&(owner, track))
                                && old_one.tracks.get(index).is_none_or(|old| *old == row.export_id)
                        })
                })
            };
            if !proves_prefix(&short.source) || !proves_prefix(&long.source) {
                continue;
            }
            if short.source.plays.len() > prefix {
                conflicts.push((old_one.name.clone(), short.source.plays.len() + long.source.plays.len()));
                histories[shorter] = None;
                histories[longer] = None;
                continue;
            }
            let Ok([Some(long), short]) = histories.get_disjoint_mut([longer, shorter]) else { continue };
            let Some(short) = short.take() else { continue };
            long.history.id = id;
            long.aliases.push(short.source);
        }
        (histories.into_iter().flatten().collect(), conflicts)
    }
}

impl Matches {
    pub(super) fn for_source(&self, source: &HistorySource) -> &HashMap<u32, String> {
        match source.format {
            HistoryFormat::OneLibrary => &self.one,
            HistoryFormat::DeviceLibrary => &self.legacy,
        }
    }

    // The snapshot groups candidates by name and track order. Import checks
    // every association against the Collection or its recording receipt.
    pub(super) fn aliases_match(
        &self,
        source: &HistorySource,
        aliases: &[HistorySource],
        recordings: Option<&Recordings>,
    ) -> bool {
        aliases.iter().all(|alias| {
            alias.format != source.format
                && alias.has_ordered_ordinals()
                // Unequal lengths are only grouped by reconcile_owned_appends.
                && alias.plays.len() <= source.plays.len()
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

fn unique_rows<T, K: Eq + std::hash::Hash>(rows: &[T], id: impl Fn(&T) -> K) -> HashMap<K, Option<&T>> {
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

/// `live_id` gets the library id a played track names, with the manifest's
/// recorded source when the id came from there, and returns the live
/// `djmdContent.ID` it resolves to, if any.
pub(super) fn match_tracks<E>(
    catalogs: &Snapshot,
    sessions: &[HistoryImport],
    manifest: Option<&Manifest>,
    db_id: u64,
    mut live_id: impl FnMut(u64, Option<&str>) -> Result<Option<String>, E>,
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
            if let Some(library) = live_id(master, source)? {
                matched.insert(id, library);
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
