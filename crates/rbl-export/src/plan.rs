//! One reconciliation and accounting model for previews and execution.
use std::path::Path;
use crate::{incremental, snapshot::Snapshot, ExportOptions, Manifest, SourceTrack, SourcePlaylist, SourceMyTag, Result};

#[derive(Debug)]
pub struct SyncPlan {
    pub tracks: Vec<SourceTrack>,
    pub playlists: Vec<SourcePlaylist>,
    pub estimate: crate::estimate::Estimate,
    pub database_bytes: u64,
    pub asset_bytes: u64,
    pub peak_bytes: u64,
    /// Temporary staging of relocations whose source is replaced by this sync.
    pub overlap_bytes: u64,
    pub net_additional_bytes: i64,
    pub approximate: bool,
    pub unknown_size: bool,
    pub kept_existing: usize,
    /// The selected playlists edited on the stick that this sync writes on
    /// purpose; see [`crate::reconcile::Prepared::device_additions`].
    pub device_additions: std::collections::BTreeSet<u32>,
}

pub fn preview(destination: &Path, tracks: &[SourceTrack], playlists: &[SourcePlaylist], tags: &[SourceMyTag], options: &ExportOptions<'_>) -> Result<SyncPlan> {
    crate::fat_limit::check(destination, tracks, options, &|| false)?;
    let _inspection = incremental::Inspection::new();
    let _lease = rbl_core::durable::read_lease(destination)?;
    if destination.join(crate::PUBLICATION).exists() {
        return Err(crate::ExportError::Conflict("This USB requires recovery before its space can be estimated. Sync it to recover.".into()));
    }
    let db_id = options.db_id_override.unwrap_or_else(|| options.sync.map_or(0, |s| s.db_id));
    let mut previous = Manifest::load(destination).filter(|m| !m.superseded_by(destination, db_id));
    crate::r1::protect(destination, previous.as_ref())?;
    let signatures = incremental::databases_at(destination, crate::export_root_name_with(destination, options.root)?)?;
    let generation_matches = incremental::generation_matches(previous.as_ref(), &signatures);
    if let Some(manifest) = previous.as_ref().filter(|m| m.generation.as_ref().is_some_and(|g| {
        generation_matches && !g.needs_source_analysis_recovery()
            && incremental::inputs(tracks).is_ok_and(|inputs| {
                g.inputs_match(&inputs) && incremental::request_for_sources(tracks, playlists, tags, options, &inputs)
                    .is_ok_and(|request| request == g.request)
            })
            && incremental::receipts_match(destination, g).unwrap_or(false)
    }) && options.settings_files.is_empty()) {
        return Ok(SyncPlan { tracks: tracks.to_vec(), playlists: playlists.to_vec(),
            estimate: crate::estimate::Estimate { tracks_kept: manifest.tracks.len(), reuse_bytes: manifest.tracks.iter().map(|t| t.copy_stamp.map_or(t.size, |s| s.0)).sum(), ..Default::default() },
            database_bytes: 0, asset_bytes: 0, peak_bytes: 0, overlap_bytes: 0, net_additional_bytes: 0,
            approximate: false, unknown_size: false, kept_existing: manifest.generation.as_ref().map_or(0, |g| g.kept_existing),
            device_additions: std::collections::BTreeSet::new() });
    }
    let pre_sync_core = incremental::pre_sync_core(&signatures);
    let requested_ratings = crate::rating_sync::requested(tracks, db_id);
    let mut before = Snapshot::read_for_export(destination, previous.as_mut(), db_id, generation_matches, pre_sync_core, &requested_ratings)?;
    if let Some(old) = &mut previous {
        old.verify_legacy_owner(destination, db_id);
    }
    let playlist_record = crate::reconcile::playlist_namespace(destination, &mut before, previous.as_ref(), db_id);
    let rewritten = crate::reconcile::rewritten(playlist_record.as_ref(), &before, previous.as_ref(), tracks, playlists, db_id);
    before.check_baseline_except_at(previous.as_ref(), db_id, &rewritten, Some(destination))?;
    crate::rating_sync::reconcile(&before, previous.as_ref(), db_id, &requested_ratings, generation_matches, pre_sync_core)?;
    from_baseline(destination, &before, previous.as_ref(), tracks, playlists, options, playlist_record.as_ref())
}

pub(crate) fn from_baseline(destination: &Path, before: &Snapshot, previous: Option<&Manifest>, tracks: &[SourceTrack], playlists: &[SourcePlaylist], options: &ExportOptions<'_>, record: Option<&crate::sync_record::SyncRecord>) -> Result<SyncPlan> {
    from_baseline_in(destination, before, previous, tracks, playlists, options, record, allocation_unit(destination))
}

/// [`from_baseline`] for a stick that stores files in `unit`-byte clusters.
#[allow(clippy::too_many_arguments, reason = "from_baseline's inputs and the allocation unit it measured")]
fn from_baseline_in(destination: &Path, before: &Snapshot, previous: Option<&Manifest>, tracks: &[SourceTrack], playlists: &[SourcePlaylist], options: &ExportOptions<'_>, record: Option<&crate::sync_record::SyncRecord>, unit: u64) -> Result<SyncPlan> {
    crate::r1::protect(destination, previous)?;
    crate::check_carried_my_tag_owner(destination, before, options)?;
    let on_disk = |bytes: u64| allocation(bytes, unit);
    let db_id = options.db_id_override.unwrap_or_else(|| options.sync.map_or(0, |s| s.db_id));
    let crate::reconcile::Prepared { tracks, playlists, device_additions } = crate::reconcile::prepare(destination, before, previous, tracks, playlists, db_id, options, record)?;
    if !before.hot_cue_banks.is_empty() {
        before.hot_cue_banks.protect(&tracks, &crate::assign_ids(&tracks, previous))?;
        crate::retained_bank_artwork(destination, &before.hot_cue_banks)?;
    }
    let estimate = crate::estimate::estimate_inspected(
        destination, db_id, &tracks, false, options.compatibility, previous, Some(before), options.cache, unit,
    );
    let trusted = incremental::trusted_paths(destination, previous)?;
    let recorded: std::collections::HashMap<_, _> = previous.into_iter().flat_map(|m| &m.tracks).map(|t| (t.key(), t)).collect();
    let selected: std::collections::HashSet<_> = tracks.iter().map(|t| crate::track_key(t.id, &t.source_path.to_string_lossy())).collect();
    let mut asset_bytes = 0_u64;
    let mut artwork_sources = std::collections::HashSet::new();
    let root = crate::export_root(destination);
    let root_name = root.file_name().map_or_else(|| "PIONEER".to_owned(), |n| n.to_string_lossy().into_owned());
    // The folders the sync writes into. On FAT32 and exFAT a folder takes a
    // cluster of its own, which on a large stick is 128 KiB each.
    let mut folders: std::collections::BTreeSet<std::path::PathBuf> = ["rekordbox", "rbxport"].iter().map(|f| Path::new("/").join(&root_name).join(f)).collect();
    folders.insert(Path::new("/").join(&root_name));
    // The files it writes, each of which macOS gives an AppleDouble
    // companion on FAT32 and exFAT: first the ones every sync writes, its
    // `DATABASE_FILES` and its lock.
    let mut new_files = DATABASE_FILES + 1;
    let mut new_artwork = 0_u64;
    for track in &tracks {
        let key = crate::track_key(track.id, &track.source_path.to_string_lossy());
        let old = recorded.get(&key).copied();
        if old.is_none() && estimate.actions.get(&key).is_some_and(|a| matches!(a, crate::estimate::AudioAction::Copy | crate::estimate::AudioAction::Convert)) {
            let audio = crate::layout(track, 0).audio;
            let album = Path::new(&audio).parent().map(Path::to_path_buf).unwrap_or_default();
            folders.extend(album.ancestors().filter(|f| f.parent().is_some()).map(Path::to_path_buf));
            new_files += 1;
            if track.analysis_source.is_some() || !track.analysis.is_empty() {
                let analysis = std::path::PathBuf::from(crate::analysis_directory(&audio, &root_name));
                folders.extend(analysis.ancestors().filter(|f| f.parent().is_some()).map(Path::to_path_buf));
            }
        }
        let unchanged = old.is_some_and(|c| {
            incremental::analysis_recipe(track, &c.audio).is_ok_and(|r| previous.and_then(|m| m.generation.as_ref()).is_some_and(|g| {
                g.analysis_recipes.get(&key) == Some(&r) && !g.has_source_analysis_warning(track.id)
            }))
                && c.analysis_extensions.iter().all(|e| trusted.contains(&format!("{}/ANLZ0000.{e}", c.anlz_dir.trim_start_matches('/'))))
        });
        if !unchanged {
            if let Some(base) = &track.analysis_source {
                for (_, path) in incremental::analysis_paths(base) {
                    if let Ok(m) = std::fs::metadata(path) { asset_bytes += on_disk(m.len() + 256); new_files += 1; }
                }
            } else {
                asset_bytes += track.analysis.iter().map(|(_, b)| on_disk(b.len() as u64 + 256)).sum::<u64>();
                new_files += track.analysis.len() as u64;
            }
        }
        if let Some(image) = &track.artwork {
            if !artwork_sources.insert(image.clone()) { continue; }
            let source_unchanged = previous.and_then(|m| m.generation.as_ref()).is_some_and(|g| {
                g.inputs.get(&image.to_string_lossy().into_owned()).is_some_and(|old| incremental::revision(image).is_ok_and(|r| r == *old))
                    && old.is_some_and(|c| !c.artwork.is_empty() && trusted.contains(c.artwork.trim_start_matches('/')))
            });
            if !source_unchanged {
                new_artwork += 1;
                for (_, medium) in crate::artwork_names(1) {
                    if let Ok(m) = std::fs::metadata(crate::artwork_source(image, medium)) { asset_bytes += on_disk(m.len()); new_files += 1; }
                }
            }
        }
    }
    if new_artwork > 0 {
        // An estimate: counts folders as if new covers were numbered from 1,
        // a folder per `ARTWORK_PER_FOLDER` images. Kept covers hold their
        // ids and new ones fill the gaps, so the real folders can differ.
        let artwork = Path::new("/").join(&root_name).join("Artwork");
        folders.extend((1..=new_artwork.div_ceil(u64::from(crate::ARTWORK_PER_FOLDER))).map(|n| artwork.join(format!("{n:05}"))));
        folders.insert(artwork);
    }
    let mut r1_artwork_folders = 0;
    if options.xdj_r1_support {
        folders.insert(Path::new("/PIONEER").to_owned());
        folders.insert(Path::new("/PIONEER/DBH").to_owned());
        new_files += 6;
        for track in &tracks {
            let audio = crate::layout(track, 0).audio;
            let analysis = std::path::PathBuf::from(crate::analysis_directory(&audio, "PIONEER"));
            folders.extend(analysis.ancestors().filter(|f| f.parent().is_some()).map(Path::to_path_buf));
            // Conservatively count an R1 DAT even when shared with classic.
            new_files += 1;
        }
        let covers = tracks.iter().filter_map(|t| t.artwork.as_ref()).collect::<std::collections::HashSet<_>>().len() as u64;
        if covers > 0 {
            folders.insert(Path::new("/PIONEER/Artwork").to_owned());
            // A folder per cover is an upper bound when retained image IDs
            // leave gaps. Include the small fallback for a non-PIONEER root.
            r1_artwork_folders = covers;
            new_files += 2 * covers;
        }
    }
    // Folders new to the stick stay; every folder written into is made again
    // inside the publication's staging folder first, and both are there at
    // once until it is published.
    let new_folders = folders.iter().filter(|folder| !crate::under(destination, &folder.to_string_lossy()).is_dir()).count() as u64 + r1_artwork_folders;
    let staging_folders = folders.len() as u64 + r1_artwork_folders + 2;
    asset_bytes += unit * new_folders;
    // macOS writes an AppleDouble `._` companion beside each file and folder
    // it creates on FAT32 and exFAT, a cluster each (#591).
    let companions = if appledouble(destination) { unit } else { 0 };
    asset_bytes += companions * (new_files + new_folders);
    let old_database_bytes: u64 = ["rekordbox/export.pdb", "rekordbox/exportExt.pdb", "rekordbox/exportLibrary.db", "rbxport/manifest.json"].iter()
        .map(|p| std::fs::metadata(root.join(p)).map_or(0, |m| on_disk(m.len()))).sum();
    let entry_count: usize = playlists.iter().map(|p| p.track_indices.len()).sum();
    // Each of the files takes at least a cluster, and part of one more at its end.
    let mut database_bytes = old_database_bytes.max(256 * 1024 + tracks.len() as u64 * 4096 + entry_count as u64 * 32 + playlists.len() as u64 * 1024)
        .saturating_add(DATABASE_FILES * unit);
    if options.xdj_r1_support {
        database_bytes = database_bytes.saturating_add(6 * 40_028 + 4096 + 416 + tracks.len() as u64 * (2552 + 6 * 24 + 4 * 416) + playlists.len() as u64 * 416 + entry_count as u64 * 24);
        database_bytes = database_bytes.saturating_add(6 * unit);
        // Every R1 base DAT and each distinct 320-square JPEG is staged.
        let mut r1_artwork_sources = std::collections::HashSet::new();
        for track in &tracks {
            asset_bytes = asset_bytes.saturating_add(track.analysis.iter().map(|(_, b)| on_disk(b.len() as u64 + 256)).sum::<u64>() + on_disk(8192));
            if let Some(base) = &track.analysis_source {
                asset_bytes = asset_bytes.saturating_add(std::fs::metadata(base.with_extension("DAT")).map_or(0, |m| on_disk(m.len())));
            }
            if let Some(image) = track.artwork.as_ref().filter(|image| r1_artwork_sources.insert((*image).clone())) {
                asset_bytes = asset_bytes.saturating_add(on_disk(512 * 1024) + std::fs::metadata(crate::artwork_source(image, false)).map_or(0, |m| on_disk(m.len())));
            }
        }
    }
    let old_replacements: u64 = previous.into_iter().flat_map(|m| &m.tracks).filter(|c| {
        selected.contains(&c.key()) && estimate.actions.get(&c.key()).is_some_and(|action| matches!(action, crate::estimate::AudioAction::Copy | crate::estimate::AudioAction::Convert))
    }).map(|c| std::fs::metadata(crate::under(destination, &c.audio)).map_or(0, |m| on_disk(m.len()))).sum();
    let staged = estimate.copy_allocated.saturating_add(asset_bytes).saturating_add(database_bytes);
    let reclaimed = estimate.free_allocated.saturating_add(old_database_bytes).saturating_add(old_replacements);
    // The staging folders, the publication's journal and lock files, and a
    // second copy of the databases: each is written through a temporary file
    // or journal, which is there beside it until it is renamed into place.
    let staging = (unit + companions).saturating_mul(staging_folders).saturating_add((64 * 1024).max(16 * unit)).saturating_add(database_bytes);
    let (overlap_bytes, uncertain_overlap) = crate::prepared_audio::preview_overlap(destination, &tracks, previous, &root_name, &estimate, options, &trusted, unit)?;
    let peak_bytes = staged.saturating_add(staging).saturating_add(estimate.uncertain_adoption_bytes).saturating_add(overlap_bytes);
    let net = i128::from(staged) - i128::from(reclaimed);
    let kept_existing = tracks.iter().filter(|t| t.source_unavailable).count();
    let uncertain_revisions = tracks.iter().any(|t| {
        let key = crate::track_key(t.id, &t.source_path.to_string_lossy());
        recorded.get(&key).is_some_and(|old| estimate.actions.get(&key).is_some_and(|a| matches!(a, crate::estimate::AudioAction::Copy | crate::estimate::AudioAction::Convert))
            && incremental::revision(&t.source_path).is_ok_and(|r| r.is_some_and(|r| r.size == old.size)))
    });
    let unknown_size = uncertain_overlap || uncertain_revisions || estimate.uncertain_adoption_bytes > 0 || estimate.approximate;
    Ok(SyncPlan { tracks, playlists, approximate: true, estimate, database_bytes, asset_bytes, peak_bytes, overlap_bytes,
        net_additional_bytes: i64::try_from(net).unwrap_or(if net < 0 { i64::MIN } else { i64::MAX }), unknown_size, kept_existing, device_additions })
}

/// The files a sync writes whatever it copies: the three databases, the two
/// playlist sync records, the four player settings files and rbxport's
/// manifest.
const DATABASE_FILES: u64 = 10;

/// The space a file of `bytes` takes on a filesystem that stores files in
/// `unit`-byte clusters. An empty file takes none.
pub(crate) fn allocation(bytes: u64, unit: u64) -> u64 { bytes.div_ceil(unit.max(1)).saturating_mul(unit.max(1)) }

/// The allocation unit (cluster) of the filesystem `destination` is on, at
/// least 4 KiB, which is what the estimate assumed before it asked.
///
/// A stick formatted with a large cluster stores every file in whole
/// clusters: exFAT on a stick over 32 GB uses 128 KiB by default, so each of
/// a track's three analysis files and its artwork takes 128 KiB however small
/// it is. A rekordbox export on a 62 GB FAT32 stick (64 KiB clusters) takes
/// 41.2 GB on disk for 40.5 GB of files [OBS #591, TRIODE2]. Counting 4 KiB
/// let a sync start that could not finish (#591).
pub fn allocation_unit(destination: &Path) -> u64 {
    // exFAT's largest cluster is 32 MiB; anything larger is not a cluster.
    fs2::allocation_granularity(destination).ok()
        .filter(|unit| unit.is_power_of_two() && *unit <= 32 << 20)
        .map_or(4096, |unit| unit.max(4096))
}

/// Whether macOS keeps an `AppleDouble` `._` companion for each file and folder
/// written to `destination`: it does on FAT32 and exFAT, which cannot hold
/// extended attributes, and every file an app writes carries one
/// (`com.apple.provenance`) [OBS macOS 26, #591].
#[cfg(target_os = "macos")]
#[allow(clippy::cast_sign_loss, reason = "a C name's bytes, whichever sign c_char has")]
fn appledouble(destination: &Path) -> bool {
    rustix::fs::statfs(destination).is_ok_and(|stat| {
        let name: Vec<u8> = stat.f_fstypename.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
        matches!(name.as_slice(), b"msdos" | b"exfat")
    })
}

#[cfg(not(target_os = "macos"))]
fn appledouble(_: &Path) -> bool { false }

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_file_takes_whole_clusters() {
        assert_eq!(allocation(0, 131_072), 0);
        assert_eq!(allocation(1, 131_072), 131_072);
        assert_eq!(allocation(131_072, 131_072), 131_072);
        assert_eq!(allocation(131_073, 131_072), 262_144);
        assert_eq!(allocation(5000, 4096), 8192);
    }

    #[test]
    fn the_unit_is_the_filesystems_and_at_least_4_kib() {
        let dir = tempfile::tempdir().unwrap();
        let unit = allocation_unit(dir.path());
        assert!(unit >= 4096 && unit.is_power_of_two(), "{unit}");
        assert_eq!(allocation_unit(&dir.path().join("not there")), 4096);
    }

    fn track(root: &Path, id: u64, audio: usize) -> SourceTrack {
        let source = root.join(format!("track-{id}.mp3"));
        std::fs::write(&source, vec![1_u8; audio]).unwrap();
        let base = root.join(format!("analysis-{id}/ANLZ0000.DAT"));
        std::fs::create_dir_all(base.parent().unwrap()).unwrap();
        std::fs::write(&base, vec![2_u8; 3000]).unwrap();
        std::fs::write(base.with_extension("EXT"), vec![3_u8; 20_000]).unwrap();
        std::fs::write(base.with_extension("2EX"), vec![4_u8; 150_000]).unwrap();
        SourceTrack { id, source_path: source, title: format!("Track {id}"), artist: "Artist".into(), album: "Album".into(),
            duration_sec: 120, sample_rate: 44_100, analysis_source: Some(base), ..Default::default() }
    }

    fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn legacy_owner_preview_uses_a_matching_stock_sync_record_without_writing() {
        let root = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let source_path = source.path().join("track.mp3");
        let audio = "/Contents/Artist/Album/track.mp3";
        let copy = crate::under(root.path(), audio);
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&source_path, vec![1_u8; 4096]).unwrap();
        std::fs::copy(&source_path, &copy).unwrap();
        let (size, modified) = crate::source_stamp(&std::fs::metadata(&source_path).unwrap());
        let catalog = root.path().join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
        let mut builder = rbl_onelibrary::build::Builder::create(&catalog).unwrap();
        builder.add_track(&rbl_onelibrary::build::Track {
            content_id: 1, title: "Track".into(), path: audio.into(), file_name: "track.mp3".into(),
            ..Default::default()
        }).unwrap();
        builder.add_playlist_node(1, "Set", 0, 1, false).unwrap();
        builder.add_to_playlist(1, 1, 1).unwrap();
        builder.finish("Device", "2026-11-30", 124).unwrap();
        let record = catalog.with_file_name("playlists3Plus.sync");
        std::fs::write(&record, b"<Sync DBID=\"123\" AutomaticSync=\"0\"><Playlists><NODE Id=\"A\" Dev_ID=\"1\" Attribute=\"0\" CheckType=\"1\"/></Playlists></Sync>").unwrap();
        let manifest: Manifest = serde_json::from_value(serde_json::json!({
            "version": 1, "written": "", "playlists": [{"export_id": 1, "library_id": 10, "name": "Set"}],
            "tracks": [{"export_id": 1, "library_id": 42, "source": source_path, "audio": audio,
                "anlz_dir": "", "analysis": 0, "size": size, "modified": modified, "copy_stamp": crate::copy_stamp(&copy).unwrap()}],
        })).unwrap();
        manifest.save(root.path()).unwrap();
        let receipt = Manifest::path(root.path());
        let before = [&catalog, &record, &receipt, &copy].map(|path| std::fs::read(path).unwrap());
        let selected = [SourcePlaylist { id: 10, name: "Set".into(), track_indices: vec![0], ..Default::default() }];
        let tracks = [SourceTrack { id: 42, source_path, title: "Track".into(), ..Default::default() }];
        let estimate = |db_id| preview(root.path(), &tracks, &selected, &[], &ExportOptions {
            sync: Some(&crate::SyncSource { db_id, ..Default::default() }), ..Default::default()
        });
        let unverified = |error: crate::ExportError| {
            assert!(matches!(error, crate::ExportError::Conflict(ref message)
                if message.starts_with("This USB belongs to a different or older unverified master library.")), "{error}");
        };

        let plan = estimate(123).unwrap();
        assert_eq!(plan.playlists[0].device_id, 1);
        assert_eq!((plan.estimate.copy_bytes, plan.estimate.reuse_bytes), (0, size));
        assert!(!plan.unknown_size);
        let standalone = crate::estimate::estimate(root.path(), 123, &tracks, false, None);
        assert_eq!((standalone.copy_bytes, standalone.reuse_bytes), (size, 0));
        unverified(estimate(456).unwrap_err());
        assert_eq!([&catalog, &record, &receipt, &copy].map(|path| std::fs::read(path).unwrap()), before);

        let classic_record = catalog.with_file_name("playlists3.sync");
        std::fs::write(&classic_record, &before[1]).unwrap();
        assert_eq!(estimate(123).unwrap().estimate.copy_bytes, 0);
        let sync = crate::SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        for conflicting_record in [&classic_record, &record] {
            let other_owner = b"<Sync DBID=\"456\" AutomaticSync=\"0\"></Sync>";
            std::fs::write(conflicting_record, other_owner).unwrap();
            let paths = [&catalog, &classic_record, &record, &receipt, &copy];
            let after_edit = paths.map(|path| std::fs::read(path).unwrap());
            unverified(estimate(123).unwrap_err());
            unverified(estimate(456).unwrap_err());
            unverified(crate::export_with_options(root.path(), &tracks, &selected, &[], &options, &mut |_| {}).unwrap_err());
            assert_eq!(paths.map(|path| std::fs::read(path).unwrap()), after_edit);
            std::fs::write(conflicting_record, &before[1]).unwrap();
        }
        std::fs::remove_file(&classic_record).unwrap();

        std::fs::remove_file(&record).unwrap();
        unverified(estimate(123).unwrap_err());
        assert!(!record.exists());
        std::fs::write(&record, &before[1]).unwrap();
        // #842: RBXport exported from 456, then rekordbox synced the USB from 123.
        Manifest { db_id: 456, ..manifest }.save(root.path()).unwrap();
        // A receipt naming a third library beside the selected master's proves nothing.
        std::fs::write(&classic_record, b"<Sync DBID=\"789\" AutomaticSync=\"0\"></Sync>").unwrap();
        let third = [&catalog, &classic_record, &record, &receipt, &copy].map(|path| std::fs::read(path).unwrap());
        unverified(estimate(123).unwrap_err());
        unverified(crate::export_with_options(root.path(), &tracks, &selected, &[], &options, &mut |_| {}).unwrap_err());
        assert_eq!([&catalog, &classic_record, &record, &receipt, &copy].map(|path| std::fs::read(path).unwrap()), third);
        // rekordbox replaced only `playlists3.sync` (whether any rekordbox leaves `Plus` alone is
        // [UNKNOWN]), so the other still holds RBXport's own receipt for 456, the manifest's owner.
        // Only a sync from 123 can have written the first, so the stick is 123's as it is when both
        // receipts agree, and a sync writes both receipts again.
        std::fs::write(&classic_record, &before[1]).unwrap();
        std::fs::write(&record, b"<Sync DBID=\"456\" AutomaticSync=\"0\"></Sync>").unwrap();
        let mixed = [&catalog, &classic_record, &record, &receipt, &copy].map(|path| std::fs::read(path).unwrap());
        let plan = estimate(123).unwrap();
        assert_eq!(plan.estimate.reuse_bytes, 0, "the earlier owner's record is not adopted");
        unverified(estimate(789).unwrap_err());
        assert_eq!([&catalog, &classic_record, &record, &receipt, &copy].map(|path| std::fs::read(path).unwrap()), mixed);
        // The sync itself, on a copy so the stick the test continues with stays as it is.
        let twin = tempfile::tempdir().unwrap();
        copy_tree(root.path(), twin.path());
        let healed = crate::export_with_options(twin.path(), &tracks, &selected, &[], &options, &mut |_| {}).unwrap();
        assert!(healed.verified);
        assert_eq!(Manifest::load(twin.path()).unwrap().db_id, 123);
        assert_eq!(crate::sync_record::read_for_owner(twin.path(), 123).unwrap().db_id, 123);
        assert_eq!(std::fs::read(crate::under(twin.path(), audio)).unwrap(), mixed[4]);
        std::fs::write(&record, &before[1]).unwrap();
        let paths = [&catalog, &classic_record, &record, &receipt, &copy];
        let unchanged = paths.map(|path| std::fs::read(path).unwrap());
        let foreign = crate::SyncSource { db_id: 789, ..Default::default() };
        unverified(estimate(789).unwrap_err());
        unverified(crate::export_with_options(root.path(), &tracks, &selected, &[], &ExportOptions {
            sync: Some(&foreign), ..Default::default()
        }, &mut |_| {}).unwrap_err());
        let plan = estimate(123).unwrap();
        assert_eq!(plan.playlists[0].device_id, 1, "the rekordbox receipt still maps the playlist");
        assert_eq!(plan.estimate.reuse_bytes, 0, "the earlier owner's receipt is not adopted");
        assert_eq!(paths.map(|path| std::fs::read(path).unwrap()), unchanged);

        let report = crate::export_with_options(root.path(), &tracks, &selected, &[], &options, &mut |_| {}).unwrap();
        assert!(report.verified);
        let owned = Manifest::load(root.path()).unwrap();
        assert_eq!(owned.db_id, 123);
        // The device row names no master ID, so the sync keeps it as the device's.
        let kept: Vec<_> = owned.tracks.iter().map(|track| (track.library_id, track.preserved)).collect();
        assert_eq!(kept, [(42, Some(false)), (0, Some(true))]);
        assert!(owned.tracks.iter().any(|track| track.audio == audio), "{kept:?}");
        assert_eq!(std::fs::read(&copy).unwrap(), unchanged[4]);
        assert_eq!(crate::sync_record::read_for_owner(root.path(), 123).unwrap().db_id, 123);
    }

    #[test]
    fn invalid_entry_timestamps_protect_first_adoption_and_allow_an_owned_empty_retry() {
        let device = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let track = track(source.path(), 42, 4096);
        let selected = SourcePlaylist { id: 10, name: "Set".into(), track_indices: vec![0], ..Default::default() };
        let sync = crate::SyncSource { db_id: 123, ..Default::default() };
        let invalid = [selected.id].into();
        let options = ExportOptions { sync: Some(&sync), invalid_playlist_timestamps: Some(&invalid), ..Default::default() };
        let tracks = &[track];
        let playlists = std::slice::from_ref(&selected);
        let preview_device = || preview(device.path(), tracks, playlists, &[], &options);
        let write_device = || crate::export_with_options(device.path(), tracks, playlists, &[], &options, &mut |_| {});

        assert_eq!(preview_device().unwrap().playlists[0].device_id, 0);
        let empty = SourcePlaylist { track_indices: vec![], ..selected.clone() };
        let first = crate::export_with_options(device.path(), &[], &[empty], &[], &options, &mut |_| {}).unwrap();
        assert!(first.verified);
        assert!(Manifest::load(device.path()).unwrap().baseline.is_some());
        assert_ne!(preview_device().unwrap().playlists[0].device_id, 0);

        let foreign = tempfile::tempdir().unwrap();
        let catalog = foreign.path().join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
        let mut builder = rbl_onelibrary::build::Builder::create(&catalog).unwrap();
        builder.add_playlist_node(1, "Set", 0, 1, false).unwrap();
        let audio = "/Contents/Device-only.mp3";
        let media = crate::under(foreign.path(), audio);
        std::fs::create_dir_all(media.parent().unwrap()).unwrap();
        std::fs::write(&media, [1_u8; 128]).unwrap();
        builder.add_track(&rbl_onelibrary::build::Track {
            content_id: 1, title: "Device only".into(), path: audio.into(), file_name: "Device-only.mp3".into(),
            ..Default::default()
        }).unwrap();
        builder.add_to_playlist(1, 1, 1).unwrap();
        builder.finish("Device", "2026-11-30", 124).unwrap();
        let record = catalog.with_file_name("playlists3Plus.sync");
        std::fs::write(&record, b"<Sync DBID=\"123\" AutomaticSync=\"0\"><Playlists><NODE Id=\"A\" Dev_ID=\"1\" Attribute=\"0\" CheckType=\"1\" Timestamp=\"1791846371399\"/></Playlists></Sync>").unwrap();
        let before = [&catalog, &record, &media].map(|path| std::fs::read(path).unwrap());
        let refused = |error: crate::ExportError| {
            assert!(matches!(error, crate::ExportError::Conflict(ref message)
                if message.contains("existing USB copy because the library entry timestamps could not be read")), "{error}");
        };
        let check_foreign = || {
            let receipt = std::fs::read(Manifest::path(foreign.path())).ok();
            refused(preview(foreign.path(), tracks, playlists, &[], &options).unwrap_err());
            refused(crate::export_with_options(foreign.path(), tracks, playlists, &[], &options, &mut |_| {}).unwrap_err());
            assert_eq!([&catalog, &record, &media].map(|path| std::fs::read(path).unwrap()), before);
            assert_eq!(std::fs::read(Manifest::path(foreign.path())).ok(), receipt);
        };
        check_foreign();
        let legacy: Manifest = serde_json::from_value(serde_json::json!({
            "version": 1, "db_id": 123, "written": "",
            "playlists": [{"export_id": 1, "library_id": 10, "name": "Set"}],
        })).unwrap();
        legacy.save(foreign.path()).unwrap();
        check_foreign();

        let report = write_device().unwrap();
        assert!(report.verified);
        assert_eq!(report.tracks, 1);
    }

    #[test]
    fn cold_pcm_estimate_uses_the_converter_frame_count() {
        let root = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-audio/tests/fixtures/stereo-96k.flac");
        let target = crate::CompatibilityFormat::Wav;
        let track = SourceTrack { id: 1, source_path: source.clone(), ..Default::default() };
        let plan = preview(root.path(), &[track], &[], &[], &ExportOptions {
            compatibility: Some(target), ..Default::default()
        }).unwrap();

        let written = rbl_audio::compatibility::convert(&source, &root.path().join("output.wav"), target.audio()).unwrap();
        assert!(!plan.unknown_size);
        assert_eq!(plan.estimate.copy_bytes, written);
        assert_eq!(plan.estimate.copy_allocated, allocation(written, allocation_unit(root.path())));
    }

    #[test]
    fn cold_aac_conversion_does_not_require_guessed_capacity() {
        let root = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-db/tests/fixtures/silent.m4a");
        let destination = root.path().join("destination");
        std::fs::create_dir(&destination).unwrap();
        let cache = crate::cache::PreparationCache::new(root.path().join("cache"));
        let target = crate::CompatibilityFormat::Aiff;
        let track = SourceTrack { id: 1, source_path: source.clone(), duration_sec: 1, ..Default::default() };
        let options = ExportOptions { compatibility: Some(target), cache: Some(&cache), ..Default::default() };
        let estimate = || preview(&destination, std::slice::from_ref(&track), &[], &[], &options).unwrap();
        let cold = estimate();
        assert!(cold.unknown_size, "cold AAC metadata cannot provide a hard capacity requirement");
        let actual = cache.with_converted(&source, rbl_audio::compatibility::inspect(&source).unwrap().target(target.audio()), &mut |_, _| {}, &|| false, |_, size, _| Ok(size)).unwrap();
        let measured = estimate();
        assert!(!measured.unknown_size);
        assert_eq!(measured.estimate.copy_bytes, actual);
        assert!(cold.peak_bytes > measured.peak_bytes);
    }

    #[test]
    fn r1_files_and_analysis_use_large_cluster_accounting() {
        const UNIT: u64 = 128 * 1024;
        let source = tempfile::tempdir().unwrap();
        let usb = tempfile::tempdir().unwrap();
        let tracks = vec![track(source.path(), 1, 3000)];
        let before = Snapshot::read(usb.path()).unwrap();
        let options = ExportOptions { xdj_r1_support: true, ..Default::default() };
        let at = |unit| from_baseline_in(usb.path(), &before, None, &tracks, &[], &options, None, unit).unwrap();
        let (small, large) = (at(4096), at(UNIT));
        assert_eq!(large.database_bytes - small.database_bytes, (DATABASE_FILES + 6) * (UNIT - 4096));
        assert!(large.asset_bytes > small.asset_bytes);
        assert!(large.asset_bytes >= 5 * UNIT); // classic analysis plus R1 DAT and folders
        assert!(large.peak_bytes > small.peak_bytes);
    }

    /// What a fresh sync of two tracks takes on an exFAT stick with 128 KiB
    /// clusters, worked out by hand from the cluster rule: the stick holds the
    /// whole of every cluster a file starts.
    #[test]
    fn a_large_cluster_stick_counts_every_file_in_whole_clusters() {
        const UNIT: u64 = 128 * 1024;
        let source = tempfile::tempdir().unwrap();
        let usb = tempfile::tempdir().unwrap();
        let tracks = vec![track(source.path(), 1, 3_000_000), track(source.path(), 2, 5_000_001)];
        let playlists = vec![SourcePlaylist { id: 10, name: "Playlist".into(), track_indices: vec![0, 1], ..Default::default() }];
        let sync = crate::SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let before = Snapshot::read(usb.path()).unwrap();
        let at = |unit| from_baseline_in(usb.path(), &before, None, &tracks, &playlists, &options, None, unit).unwrap();
        let (small, large) = (at(4096), at(UNIT));

        // Audio: 3,000,000 B is 23 clusters, 5,000,001 B is 39.
        assert_eq!(large.estimate.copy_bytes, 8_000_001);
        assert_eq!(large.estimate.copy_allocated, (23 + 39) * UNIT);
        assert_eq!(small.estimate.copy_allocated, (733 + 1221) * 4096);
        // Analysis: DAT, EXT and 2EX (each 256 bytes longer once written for
        // the stick's path) are 1 + 1 + 2 clusters a track. Folders: PIONEER
        // with its rekordbox, rbxport and USBANLZ; Contents with the artist's
        // and the album's; each track's analysis folder and the shard folder
        // above it.
        let shards = tracks.iter().map(|t| {
            let audio = crate::layout(t, 0).audio;
            Path::new(&crate::analysis_directory(&audio, "PIONEER")).parent().unwrap().to_path_buf()
        }).collect::<std::collections::BTreeSet<_>>().len() as u64;
        let folders = 4 + 3 + shards + 2;
        assert_eq!(large.asset_bytes, (2 * (1 + 1 + 2) + folders) * UNIT);
        assert_eq!(small.asset_bytes, 2 * (1 + 5 + 37) * 4096 + folders * 4096);
        // The databases' estimate, plus a cluster for each of their 10 files.
        assert_eq!(large.database_bytes - small.database_bytes, DATABASE_FILES * (UNIT - 4096));
        let staged = (23 + 39 + 8 + folders) * UNIT + large.database_bytes;
        assert_eq!(large.net_additional_bytes, i64::try_from(staged).unwrap());
        // While staging: every folder again inside the staging folder, which
        // with the journal is two more; 16 clusters for the journal's files;
        // the databases' temporary copies.
        assert_eq!(large.peak_bytes, staged + (folders + 2) * UNIT + 16 * UNIT + large.database_bytes);
        assert!(large.peak_bytes > small.peak_bytes);
    }
}
