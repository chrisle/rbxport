//! Receipt-bound repair for loose files analysed before their preview registration.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
};

use crate::{Manifest, SourceTrack};

const POINT_BYTES: u32 = 6;
const POINT_COUNT: u32 = 1200;

pub(crate) struct Candidate {
    audio: String,
    analysis: PathBuf,
    source_revision: crate::incremental::FileRevision,
}

pub(crate) fn candidates(
    root: &Path,
    previous: Option<&Manifest>,
    cancelled: &dyn Fn() -> bool,
) -> BTreeMap<u32, Candidate> {
    let Some(previous) = previous else {
        return BTreeMap::new();
    };
    let Some(generation) = &previous.generation else {
        return BTreeMap::new();
    };
    previous
        .tracks
        .iter()
        .filter(|entry| {
            entry.library_id == 0
                && entry.in_place
                && entry.preserved == Some(false)
                && entry.analysis_hashes.len() == 3
                && entry.analysis_extensions.len() == 3
                && generation
                    .device_sources
                    .get(&entry.export_id)
                    .is_some_and(|source| {
                        source.metadata.content_link == 0
                            && source.id == 0
                            && source.device.as_ref().is_some_and(|device| {
                                device.id == entry.export_id && device.audio == entry.audio
                            })
                    })
        })
        .filter_map(|entry| {
            // Missing or changed evidence never grants a repair. Other normal
            // export/reconcile checks retain their existing refusal behavior.
            let valid = (|| -> crate::Result<bool> {
                if cancelled() {
                    return Ok(false);
                }
                let source = &generation.device_sources[&entry.export_id];
                let audio = crate::checked_under(root, &entry.audio)?;
                let Some(Some(source_receipt)) = generation.inputs.get(&entry.source) else {
                    return Ok(false);
                };
                // In-place audio deliberately has no byte hash. Only a still-bound
                // input from the same mounted file can authorize this repair.
                if source_receipt.identity.is_none()
                    || crate::incremental::revision_fresh(&audio)?.as_ref() != Some(source_receipt)
                    || source.source_path != Path::new(entry.audio.trim_start_matches('/'))
                    || crate::copy_stamp(&audio)? != Some((entry.size, entry.modified))
                {
                    return Ok(false);
                }
                let dat_relative =
                    format!("{}/ANLZ0000.DAT", entry.anlz_dir.trim_start_matches('/'));
                if source.analysis_source.as_deref() != Some(Path::new(&dat_relative)) {
                    return Ok(false);
                }
                if !companions_match(root, entry, generation, Path::new(&dat_relative))? {
                    return Ok(false);
                }
                Ok(crate::incremental::revision_fresh(&audio)?.as_ref() == Some(source_receipt))
            })()
            .unwrap_or(false);
            if valid {
                Some((
                    entry.export_id,
                    Candidate {
                        audio: entry.audio.clone(),
                        analysis: root
                            .join(entry.anlz_dir.trim_start_matches('/'))
                            .join("ANLZ0000.DAT"),
                        source_revision: generation.inputs[&entry.source].as_ref()?.clone(),
                    },
                ))
            } else {
                None
            }
        })
        .collect()
}

fn companions_match(
    root: &Path,
    entry: &crate::ManifestTrack,
    generation: &crate::incremental::Generation,
    dat: &Path,
) -> crate::Result<bool> {
    for (extension, relative) in crate::incremental::analysis_paths(dat) {
        if !entry
            .analysis_extensions
            .iter()
            .any(|value| value == extension)
        {
            return Ok(false);
        }
        let relative = relative.to_string_lossy().into_owned();
        let path = crate::checked_under(root, &relative)?;
        let Some(Some(receipt)) = generation.outputs.get(&relative) else {
            return Ok(false);
        };
        if crate::incremental::copy_revision(&path)? != Some(receipt.clone()) {
            return Ok(false);
        }
        // Bound reads to the recorded image, including a trailing byte
        // so a file that grew cannot match the receipt.
        let mut bytes = Vec::new();
        std::fs::File::open(&path)?
            .take(receipt.size.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if u64::try_from(bytes.len()).ok() != Some(receipt.size)
            || entry.analysis_hashes.get(extension) != Some(&crate::manifest::hash(&bytes))
        {
            return Ok(false);
        }
        let parsed = rbl_anlz::parse(&bytes).map_err(std::io::Error::other)?;
        if parsed.path().as_deref() != Some(entry.audio.as_str()) {
            return Ok(false);
        }
        if extension == "EXT" {
            let previews: Vec<_> = parsed
                .sections
                .iter()
                .filter(|section| section.tag == rbl_core::FourCc::new(b"PWV4"))
                .collect();
            if previews.len() != 1 {
                return Ok(false);
            }
            let preview = previews[0];
            let field = |offset: usize| {
                preview
                    .header
                    .get(offset..offset + 4)
                    .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
                    .map(u32::from_be_bytes)
            };
            if field(0) != Some(POINT_BYTES)
                || field(4) != Some(POINT_COUNT)
                || u32::try_from(preview.payload.len()).ok() != Some(POINT_COUNT * POINT_BYTES)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn apply(
    root: &Path,
    tracks: &mut [SourceTrack],
    candidates: &BTreeMap<u32, Candidate>,
) -> BTreeSet<u32> {
    let mut applied = BTreeSet::new();
    if candidates.is_empty() {
        return applied;
    }
    for track in tracks {
        if track.id == 0
            && track.metadata.content_link == 0
            && track.device.as_ref().is_some_and(|device| {
                candidates.get(&device.id).is_some_and(|candidate| {
                    device.exported
                        && device.audio == candidate.audio
                        && track.source_path == root.join(candidate.audio.trim_start_matches('/'))
                        && track.analysis_source.as_ref() == Some(&candidate.analysis)
                })
            })
        {
            track.metadata.content_link =
                rbl_core::device_content_link(rbl_core::CONTENT_LINK_LOCAL);
            if let Some(device) = &track.device {
                applied.insert(device.id);
            }
        }
    }
    applied
}

pub(crate) fn recheck(
    root: &Path,
    candidates: &BTreeMap<u32, Candidate>,
    applied: &BTreeSet<u32>,
) -> crate::Result<()> {
    for id in applied {
        let candidate = &candidates[id];
        let path = crate::checked_under(root, &candidate.audio)?;
        if crate::incremental::revision_fresh(&path)?.as_ref() != Some(&candidate.source_revision) {
            return Err(crate::ExportError::Conflict(
                "Loose audio changed while its preview registration was being prepared.".into(),
            ));
        }
    }
    Ok(())
}
