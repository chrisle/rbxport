//! The Music app's library through Apple's iTunesLibrary framework
//! (`ITLibrary`), for a Mac whose Music no longer writes a shared
//! `Library.xml` (Music on recent macOS versions dropped "Share Library XML with other
//! applications").
//!
//! The framework is loaded when first asked for, not linked, so a build or a
//! Mac without it still runs and simply finds no library this way. Reading it
//! needs the Media & Apple Music permission (TCC's media library service):
//! the first read shows the system prompt with the bundle's
//! `NSAppleMusicUsageDescription`. A non-sandboxed app needs no entitlement for
//! it; a sandboxed one would need `com.apple.security.assets.music.read-only`.
//! When the permission is denied the framework fails to make a library, and
//! [`read`] says so in its error rather than guessing an empty library.
//!
//! The framework talks to the system's `AMPLibraryAgent`. When the agent's
//! last client disconnects it starts a 180-second idle timer, and a library
//! asked for while that timer runs is answered only when it expires — so a
//! read soon after another one (this process's or any other app's, Siri's
//! included) took up to three minutes. The first library [`read`] opens is
//! therefore kept open for the life of the process, only so the agent always
//! has a client; every read still opens a library of its own, so it sees the
//! Music library as it is then. Reads are serialized, so a second one waits
//! for the first rather than adding a connection. The first read of a run
//! can still wait for a timer some other client started.
//!
//! Only plain message sends to the framework's documented properties are made
//! here; what they return is turned into a [`MusicLibrary`] at once, and
//! [`MusicLibrary::into_collection`] makes the collection from it as it does
//! for the XML.

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, sel};
use objc2_foundation::{NSError, NSString};

use super::{MusicLibrary, MusicPlaylist, MusicTrack};

/// Where macOS keeps the framework.
const FRAMEWORK_PATH: &str = "/System/Library/Frameworks/iTunesLibrary.framework";

/// `ITLibPlaylistKindFolder`.
const KIND_FOLDER: usize = 3;
/// `ITLibDistinguishedPlaylistKindNone`.
const DISTINGUISHED_NONE: usize = 0;

/// Why the framework gave no library.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameworkError {
    /// The framework is not on this Mac, or would not load.
    #[error("the iTunesLibrary framework is not available")]
    Unavailable,
    /// `ITLibrary` would not make a library — most often because the Media &
    /// Apple Music permission is denied. The framework's own description.
    #[error("the Music library could not be read: {0}")]
    Refused(String),
}

/// The `ITLibrary` class, the framework loaded first if it is not yet.
fn library_class() -> Option<&'static AnyClass> {
    if let Some(class) = AnyClass::get(c"ITLibrary") {
        return Some(class);
    }
    let bundle_class = AnyClass::get(c"NSBundle")?;
    let path = NSString::from_str(FRAMEWORK_PATH);
    // SAFETY: `+[NSBundle bundleWithPath:]` takes an NSString and returns a
    // nullable NSBundle; `-[NSBundle load]` returns BOOL.
    let bundle: Option<Retained<AnyObject>> = unsafe { msg_send![bundle_class, bundleWithPath: &*path] };
    let bundle = bundle?;
    let loaded: bool = unsafe { msg_send![&*bundle, load] };
    if !loaded {
        return None;
    }
    AnyClass::get(c"ITLibrary")
}

/// The library kept open so the agent always has a client (see the module
/// documentation). `None` until a read succeeds.
struct KeptOpen(Option<Retained<AnyObject>>);

// SAFETY: the kept `ITLibrary` is never messaged after it is stored, and it
// is never released, so no thread but the one that made it ever uses it.
unsafe impl Send for KeptOpen {}

/// Held for the whole of a [`read`], so reads run one at a time.
static READING: Mutex<KeptOpen> = Mutex::new(KeptOpen(None));

/// Reads the current user's Music library through the framework.
///
/// # Errors
/// [`FrameworkError::Unavailable`] when the framework cannot be loaded,
/// [`FrameworkError::Refused`] when it will not open the library (the
/// permission denied, or no library).
pub fn read() -> Result<MusicLibrary, FrameworkError> {
    let class = library_class().ok_or(FrameworkError::Unavailable)?;
    let mut kept = READING.lock().unwrap_or_else(PoisonError::into_inner);
    autoreleasepool(|_| {
        let version = NSString::from_str("1.0");
        // SAFETY: `+[ITLibrary libraryWithAPIVersion:error:]` takes an
        // NSString and an `NSError **`, and returns a nullable ITLibrary.
        let library: Result<Retained<AnyObject>, Retained<NSError>> =
            unsafe { msg_send![class, libraryWithAPIVersion: &*version, error: _] };
        let library = library.map_err(|error| FrameworkError::Refused(error.localizedDescription().to_string()))?;
        let music = collect(&library);
        if kept.0.is_none() {
            kept.0 = Some(library);
        }
        Ok(music)
    })
}

/// Everything the importer reads, out of an `ITLibrary`.
fn collect(library: &AnyObject) -> MusicLibrary {
    // SAFETY: `allMediaItems` and `allPlaylists` are nonnull NSArrays of
    // ITLibMediaItem and ITLibPlaylist.
    let items: Retained<AnyObject> = unsafe { msg_send![library, allMediaItems] };
    let playlists: Retained<AnyObject> = unsafe { msg_send![library, allPlaylists] };

    let mut music = MusicLibrary::default();
    for_each(&items, |item| music.tracks.push(track(item)));
    for_each(&playlists, |list| music.playlists.push(playlist(list)));
    music
}

/// Calls `f` with each element of an `NSArray`, in order.
fn for_each(array: &AnyObject, mut f: impl FnMut(&AnyObject)) {
    // SAFETY: `-[NSArray count]` is an NSUInteger, and `objectAtIndex:` below
    // it returns a nonnull element.
    let count: usize = unsafe { msg_send![array, count] };
    for index in 0..count {
        autoreleasepool(|_| {
            let element: Retained<AnyObject> = unsafe { msg_send![array, objectAtIndex: index] };
            f(&element);
        });
    }
}

/// An `ITLibMediaEntity`'s or playlist's `persistentID`, in hex as the XML writes it.
fn persistent_id(number: Option<Retained<AnyObject>>) -> String {
    number.map_or_else(String::new, |number| {
        // SAFETY: an NSNumber answers `unsignedLongLongValue`.
        let value: u64 = unsafe { msg_send![&*number, unsignedLongLongValue] };
        format!("{value:016X}")
    })
}

fn text(string: Option<Retained<NSString>>) -> String {
    string.map(|s| s.to_string()).unwrap_or_default()
}

fn track(item: &AnyObject) -> MusicTrack {
    // SAFETY: the ITLibMediaItem properties, typed as the framework's header
    // declares them: `persistentID` a nonnull NSNumber, `title` a nonnull
    // NSString, `artist` a nullable ITLibArtist whose `name` is a nullable
    // NSString, `location` a nullable NSURL, `rating` an NSInteger and
    // `comments` a nullable NSString.
    unsafe {
        let id = persistent_id(msg_send![item, persistentID]);
        let title = text(msg_send![item, title]);
        let artist_entity: Option<Retained<AnyObject>> = msg_send![item, artist];
        let artist = artist_entity.map(|a| text(msg_send![&*a, name])).unwrap_or_default();
        let location: Option<Retained<AnyObject>> = msg_send![item, location];
        let location = location.and_then(|url| {
            let file: bool = msg_send![&*url, isFileURL];
            if !file {
                return None;
            }
            let path = text(msg_send![&*url, path]);
            (!path.is_empty()).then(|| PathBuf::from(path))
        });
        let rating: isize = msg_send![item, rating];
        let comments = text(msg_send![item, comments]);
        MusicTrack { id, title, artist, location, rating: u32::try_from(rating).unwrap_or(0), comments }
    }
}

fn playlist(list: &AnyObject) -> MusicPlaylist {
    // SAFETY: the ITLibPlaylist properties as the header declares them:
    // `name` a nonnull NSString, `persistentID` a nonnull and `parentID` a
    // nullable NSNumber, `kind` and `distinguishedKind` NSUIntegers,
    // `isPrimary` (macOS 12) and the older `isMaster` BOOLs, and `items` a
    // nonnull NSArray of ITLibMediaItem.
    unsafe {
        let name = text(msg_send![list, name]);
        let id = persistent_id(msg_send![list, persistentID]);
        let parent_id = persistent_id(msg_send![list, parentID]);
        let kind: usize = msg_send![list, kind];
        let distinguished: usize = msg_send![list, distinguishedKind];
        let master: bool = if list.class().responds_to(sel!(isPrimary)) {
            msg_send![list, isPrimary]
        } else {
            msg_send![list, isMaster]
        };
        let folder = kind == KIND_FOLDER;
        let mut track_ids = Vec::new();
        // The master list holds every track, and a folder every track below
        // it: neither is imported as a list, so their items are not read.
        if !folder && !master && distinguished == DISTINGUISHED_NONE {
            let items: Retained<AnyObject> = msg_send![list, items];
            for_each(&items, |item| track_ids.push(persistent_id(msg_send![item, persistentID])));
        }
        MusicPlaylist {
            id,
            parent_id,
            name,
            folder,
            master,
            distinguished: distinguished != DISTINGUISHED_NONE,
            track_ids,
        }
    }
}
