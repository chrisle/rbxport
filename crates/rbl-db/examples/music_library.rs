//! Reads the Music app's library through the iTunesLibrary framework, as the
//! Sync Manager's iTunes column does, and prints what it found: the track and
//! playlist counts and the top of the playlist tree. Nothing is written.
//!
//! macOS asks for the Media & Apple Music permission on the first read, for
//! the app the command runs in (Terminal, an IDE…).
//!
//! `cargo run -p rbl-db --example music_library`

#![allow(clippy::print_stdout, clippy::print_stderr)]

#[cfg(target_os = "macos")]
fn main() {
    let started = std::time::Instant::now();
    let music = match rbl_db::itunes::framework::read() {
        Ok(music) => music,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    let read_in = started.elapsed();
    let (all_tracks, all_lists) = (music.tracks.len(), music.playlists.len());
    let with_file = music.tracks.iter().filter(|t| t.location.is_some()).count();
    let collection = music.into_collection();
    let folders = collection.nodes.iter().filter(|n| n.folder).count();
    println!("read in {read_in:?}");
    println!("tracks: {all_tracks} ({with_file} with a local file)");
    println!("playlists from the framework: {all_lists} (built-in ones included)");
    println!(
        "in the iTunes column: {} ({} playlists, {} folders)",
        collection.nodes.len(),
        collection.nodes.len() - folders,
        folders
    );
    for node in collection.nodes.iter().take(15) {
        println!(
            "  {}{}{} ({} tracks)",
            "  ".repeat(node.depth),
            node.name,
            if node.folder { "/" } else { "" },
            node.track_ids.len()
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The iTunesLibrary framework is macOS only.");
}
