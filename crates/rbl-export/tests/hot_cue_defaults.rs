//! Existing revision-5 outputs must gain the missing default cue RGB.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use rbl_export::{export, incremental, Manifest, SourceTrack};

fn colours(file: &rbl_anlz::Anlz) -> Vec<[u8; 3]> {
    let hot=file.sections.iter().find(|section|section.tag==rbl_core::FourCc::new(b"PCO2") && section.header.get(..4)==Some(1_u32.to_be_bytes().as_slice())).unwrap();
    hot.payload.chunks_exact(88).map(|entry|entry[45..48].try_into().unwrap()).collect()
}

fn historical_receipts(track: &SourceTrack, older: &Manifest, old_layout: bool) -> (String,String) {
    // Reconstruct the actual transform-5 recipe/request tuples instead of
    // relabelling a current recipe. Layout 4 isolates RGB; layout 3 combines
    // the historical property/analysis-flags metadata with the old RGB.
    let options=rbl_export::ExportOptions::default();
    let lists:&[rbl_export::SourcePlaylist]=&[];
    let tags:&[rbl_export::SourceMyTag]=&[];
    let request=incremental::digest(&(std::slice::from_ref(track),lists,tags,
        options.compatibility,options.keep_unlisted,format!("{:?}",options.sync),
        options.db_id_override,options.my_tag_master_db_id_override,format!("{:?}",options.defaults),
        5_u32,if old_layout {3_u32} else {4_u32})).unwrap();
    let revisions=track.analysis_source.as_ref().map(|base|["DAT","EXT","2EX"].into_iter()
        .map(|extension|(extension,incremental::revision(&base.with_extension(extension)).unwrap())).collect::<Vec<_>>());
    let audio_revision=incremental::revision(&track.source_path).unwrap();
    let recipe_for=|version|incremental::digest(&(older.tracks[0].audio.as_str(),&track.cues,
        &track.analysis,&track.analysis_source,&revisions,&audio_revision,version)).unwrap();
    let current_recipe=recipe_for(incremental::TRANSFORM_VERSION);
    let generation=older.generation.as_ref().unwrap();
    assert_eq!(generation.request,incremental::request(std::slice::from_ref(track),lists,tags,&options).unwrap());
    assert_eq!(generation.analysis_recipes.len(),1);
    assert_eq!(generation.analysis_recipes.values().next().unwrap(),&current_recipe);
    let historical_recipe=recipe_for(5_u32);

    (request,historical_recipe)
}

#[test]
fn revision_five_defaults_refresh_without_copying_audio_or_changing_the_source() {
    upgrade_old_receipt(false,false);
}

#[test]
fn historical_transform_five_layout_three_refreshes_metadata_and_default_rgb() {
    upgrade_old_receipt(true,false);
}

#[test]
fn historical_hot_loops_refresh_without_copying_audio_or_changing_loop_fields() {
    upgrade_old_receipt(false,true);
}

#[test]
fn historical_hot_loops_and_old_layout_refresh_metadata_and_rgb() {
    upgrade_old_receipt(true,true);
}

fn upgrade_old_receipt(old_layout: bool, hot_loops: bool) {
    let source=tempfile::tempdir().unwrap();let dest=tempfile::tempdir().unwrap();
    let audio=source.path().join("track.mp3");std::fs::write(&audio,[1_u8;1024]).unwrap();
    let original=rbl_anlz::AnlzBuilder::new().path("/track.mp3").finish();
    let dat=source.path().join("library.DAT");let ext=source.path().join("library.EXT");
    std::fs::write(&dat,&original).unwrap();std::fs::write(&ext,&original).unwrap();
    let slots:Vec<u8>=if hot_loops {(1..=16).collect()} else {vec![5,6,7,8,13,14,15,16]};
    let cues=slots.iter().map(|&slot|rbl_anlz::cues::ExportCue {
        kind:if slot<=3 {slot} else {slot+1},time_ms:u32::from(slot)*1000,
        loop_time_ms:hot_loops.then_some(u32::from(slot)*1000+1000),
        loop_numerator:if hot_loops {2} else {0},loop_denominator:u16::from(hot_loops),
        ..Default::default()
    }).collect();
    let mut track=SourceTrack{id:1,source_path:audio.clone(),title:"Default colours".into(),duration_sec:300,
        bpm_x100:12000,analysis_source:Some(dat.clone()),cues:Some(cues),..Default::default()};
    track.metadata.analysed=0xe9;
    export(dest.path(),std::slice::from_ref(&track),&[]).unwrap();
    let mut older=Manifest::load(dest.path()).unwrap();
    let database=dest.path().join("PIONEER/rekordbox/exportLibrary.db");
    if old_layout {
        let db=rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        db.execute_batch("UPDATE property SET dbVersion='1000'; UPDATE content SET analysedBits=169").unwrap();
    }
    let guarded=[audio.clone(),dat.clone(),ext.clone(),dest.path().join(older.tracks[0].audio.trim_start_matches('/'))];
    let before:Vec<_>=guarded.iter().map(|path|(std::fs::read(path).unwrap(),std::fs::metadata(path).unwrap().modified().unwrap())).collect();
    let (request,historical_recipe)=historical_receipts(&track,&older,old_layout);

    let folder=dest.path().join(older.tracks[0].anlz_dir.trim_start_matches('/'));
    let saved=folder.join("ANLZ0000.EXT");let mut stale=rbl_anlz::Anlz::read(&saved).unwrap();
    for section in &mut stale.sections {
        if section.tag==rbl_core::FourCc::new(b"PCO2") {
            for (index,entry) in section.payload.chunks_exact_mut(88).enumerate() {
                let old=if hot_loops {[[255,0,23],[0,196,255],[51,255,0],[77,0,255],[0,0,0],[0,0,0],[0,0,0],[0,0,0]][index%8]} else {[0,0,0]};
                entry[45..48].copy_from_slice(&old);
            }
        }
    }
    std::fs::write(&saved,stale.to_bytes()).unwrap();
    let analysis:Vec<_>=["DAT","EXT"].into_iter().map(|extension|(extension.to_owned(),std::fs::read(folder.join(format!("ANLZ0000.{extension}"))).unwrap())).collect();
    older.tracks[0].analysis=rbl_export::snapshot::analysis_hash(&analysis);
    older.tracks[0].analysis_hashes=analysis.iter().map(|(extension,bytes)|(extension.clone(),rbl_export::manifest::hash(bytes))).collect();
    let outputs=incremental::output_revisions(dest.path(),&older.tracks).unwrap();
    let structure=incremental::manifest_structure(&older).unwrap();
    let generation=older.generation.as_mut().unwrap();
    generation.transform_version=5;generation.outputs=outputs;generation.structure=structure;
    generation.request=request;
    *generation.analysis_recipes.values_mut().next().unwrap()=historical_recipe;
    generation.databases=incremental::databases(dest.path()).unwrap();
    older.save(dest.path()).unwrap();
    let refreshed=export(dest.path(),std::slice::from_ref(&track),&[]).unwrap();
    let saved_file=rbl_anlz::Anlz::read(&saved).unwrap();
    let expected=if hot_loops {vec![[255,140,0];16]} else {vec![[0,255,48],[255,94,0],[0,0,255],[255,232,0],[0,255,48],[255,94,0],[0,0,255],[255,232,0]]};
    assert_eq!(colours(&saved_file),expected);
    let hot=saved_file.sections.iter().find(|section|section.tag==rbl_core::FourCc::new(b"PCO2") && section.header.get(..4)==Some(1_u32.to_be_bytes().as_slice())).unwrap();
    for (entry,cue) in hot.payload.chunks_exact(88).zip(track.cues.as_ref().unwrap()) {
        assert_eq!(entry[16],if hot_loops {2} else {1});
        assert_eq!(&entry[20..24],cue.time_ms.to_be_bytes());
        assert_eq!(&entry[24..28],cue.loop_time_ms.unwrap_or(u32::MAX).to_be_bytes());
        assert_eq!(&entry[36..38],cue.loop_numerator.to_be_bytes());
        assert_eq!(&entry[38..40],cue.loop_denominator.to_be_bytes());assert_eq!(entry[44],0);
    }
    assert_eq!(refreshed.bytes_copied,0);
    assert!(refreshed.metrics.analysis_bytes_read>0);
    assert_eq!(std::fs::read(&dat).unwrap(),original);assert_eq!(std::fs::read(&ext).unwrap(),original);
    assert_eq!(std::fs::read(&audio).unwrap(),[1_u8;1024]);
    assert_eq!(Manifest::load(dest.path()).unwrap().generation.unwrap().transform_version,incremental::TRANSFORM_VERSION);
    {
        let db=rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
        let version:String=db.connection().query_row("SELECT dbVersion FROM property",[],|row|row.get(0)).unwrap();
        let flags:u32=db.connection().query_row("SELECT analysedBits FROM content",[],|row|row.get(0)).unwrap();
        assert_eq!((version.as_str(),flags),("10000",41));
    }
    let again=export(dest.path(),&[track],&[]).unwrap();
    assert!(again.up_to_date);
    for (path,(bytes,stamp)) in guarded.iter().zip(before) {
        assert_eq!(std::fs::read(path).unwrap(),bytes);
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(),stamp);
    }
    assert_eq!((again.bytes_copied,again.analysis_files),(0,0));
}

/// rekordbox 7.3 with HOT CUE color set to CDJ exported an uncoloured A and B
/// as colour code 0 with RGB `1AFF00` and no cue row in `exportLibrary.db`; a
/// CDJ-3000 3.20 then drew them green. RBXport keeps its cue rows, at
/// `colorTableIndex` 0, and a CDJ-3000 then draws the EXT's RGB [OBS `AtEmu`,
/// 17 Dec 2026]. A change of HOT CUE color rewrites the analysis only.
#[test]
fn an_uncoloured_hot_cue_is_exported_in_the_hot_cue_color_chosen() {
    let source=tempfile::tempdir().unwrap();let dest=tempfile::tempdir().unwrap();
    let audio=source.path().join("track.mp3");std::fs::write(&audio,[1_u8;1024]).unwrap();
    let original=rbl_anlz::AnlzBuilder::new().path("/track.mp3").finish();
    let dat=source.path().join("library.DAT");std::fs::write(&dat,&original).unwrap();
    std::fs::write(source.path().join("library.EXT"),&original).unwrap();
    let cues=|colour:rbl_anlz::cues::HotCueColourType|[1_u8,2].into_iter().map(|kind|{
        let cue=rbl_anlz::cues::ExportCue{kind,time_ms:u32::from(kind)*1000,..Default::default()};
        rbl_anlz::cues::ExportCue{default_colour:colour.export_default(&cue),..cue}
    }).collect::<Vec<_>>();
    let track=|colour|SourceTrack{id:1,source_path:audio.clone(),title:"Uncoloured".into(),duration_sec:300,
        bpm_x100:12000,analysis_source:Some(dat.clone()),cues:Some(cues(colour)),..Default::default()};
    export(dest.path(),&[track(rbl_anlz::cues::HotCueColourType::Colorful)],&[]).unwrap();
    let ext=||{
        let manifest=Manifest::load(dest.path()).unwrap();
        rbl_anlz::Anlz::read(&dest.path().join(manifest.tracks[0].anlz_dir.trim_start_matches('/')).join("ANLZ0000.EXT")).unwrap()
    };
    assert_eq!(colours(&ext()),[[255,0,23],[0,196,255]]);
    assert!(export(dest.path(),&[track(rbl_anlz::cues::HotCueColourType::Colorful)],&[]).unwrap().up_to_date);

    let cdj=export(dest.path(),&[track(rbl_anlz::cues::HotCueColourType::Cdj)],&[]).unwrap();
    assert_eq!(colours(&ext()),[[0x1a,0xff,0],[0x1a,0xff,0]]);
    assert_eq!(cdj.bytes_copied,0,"only the analysis changes");
    let db=rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let indices:Vec<i64>=db.connection().prepare("SELECT colorTableIndex FROM cue ORDER BY kind").unwrap()
        .query_map([],|row|row.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(indices,[0,0],"the stick still records no colour of its own");
}
