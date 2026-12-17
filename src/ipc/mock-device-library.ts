/**
 * The mock's USB libraries: what the TEST stick rekordbox wrote holds, in
 * both of its libraries, so the Devices tree can be browsed and edited in a
 * browser. Edits change one library and leave the other, as the real
 * backend's do.
 */
import type {
  DeviceFormat, DeviceLibrary, DevicePlaylistEdit, DevicePlaylistEditResult, RowDto,
} from "./types";

interface MockNode {
  id: number;
  parent: number;
  name: string;
  folder: boolean;
  sequence: number;
  tracks: number[];
}

interface MockLibrary {
  format: DeviceFormat;
  nodes: MockNode[];
}

interface MockTrack {
  id: number;
  title: string;
  artist: string;
  bpmX100: number;
  key: string;
  durationSec: number;
  /**
   * The mock collection's id for the track this one was exported from, as
   * a stick's `masterContentId` names it; null for a track the collection
   * does not have.
   */
  masterContentId: string | null;
  path?: string;
}

/**
 * Stand-in tracks. The playlists' names, ids and order are the real TEST
 * stick's [OBS: read-only copy, 2026-10-08]; the tracks are made up.
 */
const TRACKS: readonly MockTrack[] = [
  { id: 1, title: "B2ME (feat. JordinLaine) (Original Mix)", artist: "atDusk", bpmX100: 12_800, key: "Bbm", durationSec: 390, masterContentId: "100000" },
  { id: 2, title: "Spectrum (Extended Mix)", artist: "Arty", bpmX100: 13_200, key: "Fm", durationSec: 402, masterContentId: "100001" },
  { id: 3, title: "Lost Without You", artist: "Ferry Corsten", bpmX100: 13_800, key: "Am", durationSec: 365, masterContentId: "100002" },
  { id: 4, title: "Gravity", artist: "Gareth Emery", bpmX100: 13_000, key: "Gm", durationSec: 344, masterContentId: "100003" },
  { id: 5, title: "Mirage", artist: "Tinlicker", bpmX100: 12_300, key: "Dm", durationSec: 421, masterContentId: null },
  { id: 6, title: "Cold Blooded", artist: "Ilan Bluestone", bpmX100: 12_600, key: "Ebm", durationSec: 377, masterContentId: "100005" },
];

function testLibrary(format: DeviceFormat): MockLibrary {
  return {
    format,
    nodes: [
      { id: 3, parent: 0, name: "NP3-TEST-MP3", folder: false, sequence: 0, tracks: [5, 6] },
      { id: 2, parent: 0, name: "Melodic Vox", folder: false, sequence: 1, tracks: [2, 3, 4] },
      { id: 1, parent: 0, name: "Now Playing Test", folder: false, sequence: 2, tracks: [1, 2, 3, 4] },
    ],
  };
}

/**
 * One entry of a stick playlist for Import Playlist: the collection track it
 * was exported from (null when the collection does not have it) and the
 * stick's row for it.
 */
export interface MockImportEntry {
  master: string | null;
  row: RowDto;
}

export interface MockDeviceLibraries {
  libraries(path: string): DeviceLibrary[];
  collectionTracks(path: string, format: DeviceFormat, ids: string[], exportedIds?: readonly string[]): (string | null)[];
  edit(path: string, format: DeviceFormat, edit: DevicePlaylistEdit): DevicePlaylistEditResult;
  addFiles(path: string, format: DeviceFormat, playlist: string, files: readonly string[]): DevicePlaylistEditResult;
  /** The rows whose track `playlist` already holds, each once. */
  duplicates(path: string, format: DeviceFormat, playlist: string, tracks: string[]): string[];
  /** A playlist's rows in its order, or every track for `"0"`. */
  rows(path: string, format: DeviceFormat, playlist: string): RowDto[];
  /**
   * A playlist's name and, for each entry in order, the collection track it
   * was exported from (null when the collection does not have it), for
   * Import Playlist.
   */
  playlist(path: string, format: DeviceFormat, playlist: string): { name: string; entries: MockImportEntry[] };
  /**
   * The tempo and length of the stick track a row id names, for its beat
   * grid; null when no stick holds it. Every track here is analysed, as
   * an exported track is.
   */
  setTempo(row: string, bpmX100: number): boolean;
  track(row: string): { bpmX100: number; durationSec: number } | null;
}

/** Depth first from the top level, siblings by sequence then id. */
function inTreeOrder(nodes: readonly MockNode[]): { node: MockNode; depth: number }[] {
  const out: { node: MockNode; depth: number }[] = [];
  const visit = (parent: number, depth: number) => {
    const children = nodes
      .filter((n) => n.parent === parent)
      .sort((a, b) => a.sequence - b.sequence || a.id - b.id);
    for (const node of children) {
      out.push({ node, depth });
      if (node.folder) visit(node.id, depth + 1);
    }
  };
  visit(0, 0);
  return out;
}

function trackRow(path: string, track: MockTrack, position: number): RowDto {
  const fileName = track.path?.split("/").pop() ?? `${track.title}.mp3`;
  return {
    id: `file:${track.path ?? `${path}/Contents/${track.artist}/${fileName}`}`,
    trackNo: position,
    title: track.title,
    artist: track.artist,
    album: "",
    genre: "Trance",
    label: "",
    comment: "",
    bpmX100: track.bpmX100,
    key: track.key,
    durationSec: track.durationSec,
    rating: 0,
    analysed: 1,
    dateAdded: "2026-10-08",
    releaseDate: "",
    hotCues: [],
    artworkHue: 0,
    hasArtwork: false,
    fileName,
  };
}

export function createMockDeviceLibraries(): MockDeviceLibraries {
  const deviceTracks: MockTrack[] = TRACKS.map((track) => ({ ...track }));
  const sticks = new Map<string, MockLibrary[]>([
    ["/Volumes/TEST", [testLibrary("deviceLibrary"), testLibrary("oneLibrary")]],
  ]);
  const libraryOf = (path: string, format: DeviceFormat): MockLibrary => {
    const library = sticks.get(path)?.find((l) => l.format === format);
    if (!library) throw new Error("That device is no longer connected.");
    return library;
  };
  const trackByRow = (path: string, row: string): number => {
    const track = deviceTracks.find((t) => trackRow(path, t, 0).id === row);
    if (!track) throw new Error("Only tracks of this library on the device can go into its playlists.");
    return track.id;
  };

  return {
    setTempo: (row, bpmX100) => {
      for (const path of sticks.keys()) {
        const track = deviceTracks.find(t => trackRow(path, t, 0).id === row);
        if (track && track.bpmX100 !== bpmX100) { track.bpmX100 = bpmX100; return true; }
      }
      return false;
    },
    track: (row) => {
      for (const path of sticks.keys()) {
        const track = deviceTracks.find((t) => trackRow(path, t, 0).id === row);
        if (track) return { bpmX100: track.bpmX100, durationSec: track.durationSec };
      }
      return null;
    },
    libraries: (path) =>
      (sticks.get(path) ?? []).map((library) => ({
        format: library.format,
        tracks: deviceTracks.length,
        nodes: inTreeOrder(library.nodes).map(({ node, depth }) => ({
          id: String(node.id),
          parentId: String(node.parent),
          name: node.name,
          folder: node.folder,
          depth,
          count: node.folder ? library.nodes.filter((n) => n.parent === node.id).length : node.tracks.length,
        })),
      })),
    collectionTracks: (path, _format, ids, exportedIds = []) => ids.map((id) => {
      const track = deviceTracks.find((candidate) => candidate.masterContentId === id)
        ?? (exportedIds.includes(id) ? deviceTracks.find((candidate) => candidate.id === 5) : undefined);
      return track ? trackRow(path, track, 0).id : null;
    }),
    duplicates: (path, format, playlist, rows) => {
      const node = libraryOf(path, format).nodes.find((n) => String(n.id) === playlist && !n.folder);
      if (!node) throw new Error("That playlist is no longer on the device.");
      const held = new Set<number>();
      return rows.filter((row) => {
        const track = trackByRow(path, row);
        if (!node?.tracks.includes(track) || held.has(track)) return false;
        held.add(track);
        return true;
      });
    },
    rows: (path, format, playlist) => {
      const library = libraryOf(path, format);
      const ids = playlist === "0"
        ? deviceTracks.map((t) => t.id)
        : library.nodes.find((n) => String(n.id) === playlist)?.tracks ?? [];
      return ids.flatMap((id, at) => {
        const track = deviceTracks.find((t) => t.id === id);
        return track ? [{ ...trackRow(path, track, at + 1), deviceSource: { path, format, trackId: id } }] : [];
      });
    },
    playlist: (path, format, playlist) => {
      const node = libraryOf(path, format).nodes.find((n) => String(n.id) === playlist && !n.folder);
      if (!node) throw new Error("That playlist is no longer on the device.");
      return {
        name: node.name,
        entries: node.tracks.flatMap((id) => {
          const track = deviceTracks.find((t) => t.id === id);
          return track ? [{ master: track.masterContentId, row: trackRow(path, track, 0) }] : [];
        }),
      };
    },
    addFiles: (path, format, playlist, files) => {
      const libraries = sticks.get(path);
      if (!libraries || libraries.length !== 2) throw new Error("This device needs both libraries for a USB-only playlist edit.");
      const [legacy, one] = libraries;
      if (!legacy || !one || JSON.stringify(legacy.nodes) !== JSON.stringify(one.nodes)) {
        throw new Error("This device's two libraries differ; a full export would overwrite a device-only edit. Nothing was changed.");
      }
      const target = libraryOf(path, format).nodes.find((node) => String(node.id) === playlist && !node.folder);
      if (!target) throw new Error("That playlist is no longer on the device.");
      const incoming = files.map((file) => {
        if (!file.startsWith(`file:${path}/`) || file.includes("/../")) {
          throw new Error("Only audio files on this device can go into its playlist.");
        }
        return file;
      });
      let changed = 0;
      for (const file of incoming) {
        let track = deviceTracks.find((candidate) => trackRow(path, candidate, 0).id === file);
        if (!track) {
          const source = file.slice("file:".length);
          const fileName = source.split("/").pop() ?? "";
          track = { id: Math.max(0, ...deviceTracks.map((candidate) => candidate.id)) + 1,
            title: fileName.replace(/\.[^.]+$/, ""), artist: "", bpmX100: 0, key: "", durationSec: 0,
            masterContentId: null, path: source };
          deviceTracks.push(track);
        }
        if (!target.tracks.includes(track.id)) {
          for (const library of libraries) library.nodes.find((node) => node.id === target.id)?.tracks.push(track.id);
          changed += 1;
        }
      }
      return { id: playlist, changed };
    },
    edit: (path, format, edit) => {
      const library = libraryOf(path, format);
      const nodes = library.nodes;
      const find = (id: string) => nodes.find((n) => String(n.id) === id);
      const gone = () => new Error("That playlist is no longer on the device.");
      switch (edit.kind) {
        case "create": {
          const parent = Number(edit.parent);
          if (parent !== 0 && find(edit.parent)?.folder !== true) throw new Error("That folder is no longer on the device.");
          const name = edit.name.trim();
          if (name === "") throw new Error("A playlist needs a name.");
          // At the top of its parent, the others moved down one, as
          // rekordbox does [OBS 7.2.14, Winrig 2026-10-08].
          const id = Math.max(0, ...nodes.map((n) => n.id)) + 1;
          for (const sibling of nodes) if (sibling.parent === parent) sibling.sequence += 1;
          nodes.push({ id, parent, name, folder: edit.folder, sequence: 0, tracks: [] });
          return { id: String(id), changed: 1 };
        }
        case "rename": {
          const node = find(edit.id);
          if (!node) throw gone();
          const name = edit.name.trim();
          if (name === "") throw new Error("A playlist needs a name.");
          const changed = node.name === name ? 0 : 1;
          node.name = name;
          return { id: edit.id, changed };
        }
        case "move": {
          const node = find(edit.id);
          if (!node) throw gone();
          const parent = Number(edit.parent);
          if (parent !== 0 && find(edit.parent)?.folder !== true) throw new Error("That folder is no longer on the device.");
          const ordered = (id: number) => nodes.filter((item) => item !== node && item.parent === id)
            .sort((a, b) => a.sequence - b.sequence || a.id - b.id);
          const siblings = ordered(parent);
          const at = Math.min(edit.index, siblings.length);
          if (node.parent === parent && siblings.filter((item) =>
            item.sequence < node.sequence || (item.sequence === node.sequence && item.id < node.id)).length === at) {
            return { id: edit.id, changed: 0 };
          }
          if (node.parent !== parent) ordered(node.parent).forEach((item, position) => { item.sequence = position; });
          node.parent = parent;
          siblings.splice(at, 0, node);
          siblings.forEach((item, position) => { item.sequence = position; });
          return { id: edit.id, changed: 1 };
        }
        case "delete": {
          if (!find(edit.id)) throw gone();
          const doomed = new Set([Number(edit.id)]);
          for (let grew = true; grew;) {
            grew = false;
            for (const n of nodes) {
              if (doomed.has(n.parent) && !doomed.has(n.id)) {
                doomed.add(n.id);
                grew = true;
              }
            }
          }
          const parent = find(edit.id)?.parent ?? 0;
          library.nodes = nodes.filter((n) => !doomed.has(n.id));
          library.nodes
            .filter((n) => n.parent === parent)
            .sort((a, b) => a.sequence - b.sequence || a.id - b.id)
            .forEach((n, at) => { n.sequence = at; });
          return { id: edit.id, changed: doomed.size };
        }
        case "reorder": {
          const node = find(edit.playlist);
          if (!node || node.folder) throw gone();
          const ordered = edit.tracks.map((row) => trackByRow(path, row));
          const previous = [...node.tracks].sort();
          if (ordered.length !== previous.length || [...ordered].sort().some((id, index) => id !== previous[index])) {
            throw new Error("The playlist contents changed. Reopen the playlist and try again.");
          }
          const changed = Number(ordered.some((id, index) => id !== node.tracks[index]));
          node.tracks = ordered;
          return { id: edit.playlist, changed };
        }
        case "add":
        case "remove": {
          const node = find(edit.playlist);
          if (!node) throw gone();
          if (node.folder) throw new Error("A folder holds playlists, not tracks.");
          const tracks = edit.tracks.map((row) => trackByRow(path, row));
          const before = node.tracks.length;
          if (edit.kind === "add") {
            // rekordbox's Add puts a held track on the end again; Skip
            // leaves it [OBS 7.2.14, Winrig 2026-10-12, parity/issue-186].
            for (const track of tracks) if (edit.duplicates === true || !node.tracks.includes(track)) node.tracks.push(track);
            return { id: edit.playlist, changed: node.tracks.length - before };
          }
          node.tracks = node.tracks.filter((t) => !tracks.includes(t));
          return { id: edit.playlist, changed: before - node.tracks.length };
        }
      }
    },
  };
}
