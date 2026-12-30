import { describe, expect, it } from "vitest";

import {
  DEFAULT_SESSION,
  DEFAULT_SUB_HEIGHT,
  DEFAULT_SUB_TREE_WIDTH,
  DEFAULT_SUB_WIDTH,
  DEFAULT_TREE_WIDTH,
  sanitiseSession,
  SEEDED_NODES,
  SEEDED_ROWS,
} from "./session";
import { JUMP_SIZE_ID } from "./player";
import { DEFAULT_SORT } from "./viewSpec";
import { CATALOGUE } from "./columns";
import { assignSlot, DEFAULT_PALETTE, setBank } from "./palette";

describe("sanitiseSession palette", () => {
  it("opens with the Playlist Palette closed and empty", () => {
    const session = sanitiseSession({});
    expect(session.paletteOpen).toBe(false);
    expect(session.palette).toEqual(DEFAULT_PALETTE);
    expect(sanitiseSession({ paletteOpen: "yes", palette: 4 }).palette).toEqual(DEFAULT_PALETTE);
  });
});

describe("sanitiseSession", () => {
  it("accepts a session it wrote itself", () => {
    const session = {
      treeWidth: 420,
      selectedNodeId: "pl-7",
      treeExpansion: { collapsed: ["folder-1"], expanded: ["dir:0:/Music"] },
      sort: { column: "bpm", descending: true },
      infoOpen: true,
      myTagOpen: false,
      subOpen: false,
      paletteOpen: true,
      palette: assignSlot(setBank(DEFAULT_PALETTE, 1), 2, "pl-7"),
      subLayout: "below",
      subHeight: 410,
      filterOpen: true,
      tree: [{ id: "pl-7", name: "Set", kind: "playlist", depth: 1 }],
      rows: [{ id: "100", title: "One" }],
      count: 14,
      layout: "two",
      subWidth: 700,
      subTreeWidth: 240,
      infoWidth: 420,
      myTagWidth: 380,
      trafficLight: "b",
      artworkMode: "full",
      waveformZoom: { a: 4, b: 32 },
      jumpSize: { a: "8bars", b: "fine" },
      dualControl: true,
    };
    expect(sanitiseSession(session)).toEqual(session);
  });

  it("opens on the upper part of the artwork unless the whole was chosen", () => {
    // rekordbox's ArtworkStatus starts at mode 0, "Show the upper part of the
    // artwork.", until the other button is clicked and saved.
    expect(DEFAULT_SESSION.artworkMode).toBe("partial");
    expect(sanitiseSession({}).artworkMode).toBe("partial");
    expect(sanitiseSession({ artworkMode: "whole" }).artworkMode).toBe("partial");
    expect(sanitiseSession({ artworkMode: "full" }).artworkMode).toBe("full");
  });

  it("gives a session from before the sub-browser had widths the measured ones", () => {
    const session = sanitiseSession({ treeWidth: 300, subWidth: "wide" });
    expect(session.subWidth).toBe(DEFAULT_SUB_WIDTH);
    expect(session.subTreeWidth).toBe(DEFAULT_SUB_TREE_WIDTH);
  });

  it("keeps the sub-browser beside the main browser unless below was chosen", () => {
    expect(DEFAULT_SESSION.subLayout).toBe("side");
    expect(sanitiseSession({}).subLayout).toBe("side");
    expect(sanitiseSession({ subLayout: "sideways" }).subLayout).toBe("side");
    expect(sanitiseSession({ subLayout: "below" }).subLayout).toBe("below");
    expect(sanitiseSession({}).subHeight).toBe(DEFAULT_SUB_HEIGHT);
    expect(sanitiseSession({ subHeight: -1 }).subHeight).toBe(DEFAULT_SUB_HEIGHT);
    expect(sanitiseSession({ subHeight: 400.2 }).subHeight).toBe(400);
  });

  it("leaves the My Tag panel at its default unless a usable width was stored", () => {
    expect(DEFAULT_SESSION.myTagWidth).toBeNull();
    expect(sanitiseSession({}).myTagWidth).toBeNull();
    expect(sanitiseSession({ myTagWidth: "wide" }).myTagWidth).toBeNull();
    expect(sanitiseSession({ myTagWidth: -5 }).myTagWidth).toBeNull();
    expect(sanitiseSession({ myTagWidth: 400.4 }).myTagWidth).toBe(400);
  });

  it("leaves the information panel at its default unless a usable width was stored", () => {
    expect(DEFAULT_SESSION.infoWidth).toBeNull();
    expect(sanitiseSession({}).infoWidth).toBeNull();
    expect(sanitiseSession({ infoWidth: "wide" }).infoWidth).toBeNull();
    expect(sanitiseSession({ infoWidth: -5 }).infoWidth).toBeNull();
    expect(sanitiseSession({ infoWidth: NaN }).infoWidth).toBeNull();
    expect(sanitiseSession({ infoWidth: 400.4 }).infoWidth).toBe(400);
  });

  it("keeps only records that could be drawn", () => {
    // The opening screen is written by us but read back as untrusted: a row
    // without an id cannot be keyed, and a keyed list is the one thing the
    // table needs.
    const session = sanitiseSession({
      tree: [{ id: "a" }, "nope", null, { name: "no id" }],
      rows: [{ id: "1" }, 7],
      count: -3,
    });
    expect(session.tree).toHaveLength(1);
    expect(session.rows).toHaveLength(1);
    expect(session.count).toBe(0);
  });

  it("caps what it will store, so one library cannot fill the disk", () => {
    const many = Array.from({ length: 9000 }, (_, i) => ({ id: String(i) }));
    const session = sanitiseSession({ tree: many, rows: many });
    expect(session.tree.length).toBeLessThanOrEqual(SEEDED_NODES);
    expect(session.rows.length).toBeLessThanOrEqual(SEEDED_ROWS);
  });

  it("falls back on anything that is not a session", () => {
    // A working window matters more than honouring whatever was stored.
    for (const bad of [null, undefined, 7, "x", [], true]) {
      expect(sanitiseSession(bad)).toEqual(DEFAULT_SESSION);
    }
  });

  it("rejects a width that would collapse or explode the tree", () => {
    expect(sanitiseSession({ treeWidth: 0 }).treeWidth).toBe(DEFAULT_TREE_WIDTH);
    expect(sanitiseSession({ treeWidth: -5 }).treeWidth).toBe(DEFAULT_TREE_WIDTH);
    expect(sanitiseSession({ treeWidth: Number.NaN }).treeWidth).toBe(DEFAULT_TREE_WIDTH);
    expect(sanitiseSession({ treeWidth: "wide" }).treeWidth).toBe(DEFAULT_TREE_WIDTH);
    // A width from a wider screen is kept; the splitter clamps it to the window.
    expect(sanitiseSession({ treeWidth: 4000 }).treeWidth).toBe(4000);
  });

  it("rejects a sort column that is not one", () => {
    expect(sanitiseSession({ sort: { column: "nope" } }).sort).toEqual(DEFAULT_SORT);
    expect(sanitiseSession({ sort: "bpm" }).sort).toEqual(DEFAULT_SORT);
    expect(sanitiseSession({ sort: { column: "bpm" } }).sort).toEqual({
      column: "bpm",
      descending: false,
    });
    expect(sanitiseSession({ sort: { column: "djPlayCount", descending: true } }).sort).toEqual({
      column: "djPlayCount",
      descending: true,
    });
  });

  it("restores a sort by every sortable heading", () => {
    for (const column of CATALOGUE.filter((spec) => spec.sortable).map((spec) => spec.key)) {
      expect(sanitiseSession({ sort: { column, descending: true } }).sort, column)
        .toEqual({ column, descending: true });
    }
    expect(sanitiseSession({ sort: { column: "hotCue" } }).sort).toEqual(DEFAULT_SORT);
  });

  it("treats a missing panel flag as closed", () => {
    const session = sanitiseSession({ infoOpen: "yes" });
    expect(session.infoOpen).toBe(false);
    expect(session.subOpen).toBe(false);
    expect(session.filterOpen).toBe(false);
  });

  it("keeps a selected node only when it is an id", () => {
    expect(sanitiseSession({ selectedNodeId: "pl-1" }).selectedNodeId).toBe("pl-1");
    expect(sanitiseSession({ selectedNodeId: 42 }).selectedNodeId).toBeNull();
  });

  it("keeps only bounded, unambiguous tree expansion ids", () => {
    const session = sanitiseSession({
      treeExpansion: {
        collapsed: ["closed", "closed", 7],
        expanded: ["open", "closed", null],
      },
    });
    expect(session.treeExpansion).toEqual({ collapsed: ["closed"], expanded: ["open"] });
    expect(sanitiseSession({ treeExpansion: "wide open" }).treeExpansion)
      .toEqual(DEFAULT_SESSION.treeExpansion);
  });

  it("restores only waveform zoom levels the player can select", () => {
    expect(sanitiseSession({ waveformZoom: { a: 0.5, b: 64 } }).waveformZoom).toEqual({
      a: 0.5,
      b: 64,
    });
    expect(sanitiseSession({ waveformZoom: { a: 3, b: "close" } }).waveformZoom).toEqual(
      DEFAULT_SESSION.waveformZoom,
    );
    expect(sanitiseSession({}).waveformZoom).toEqual(DEFAULT_SESSION.waveformZoom);
  });

  it("restores only beat-jump sizes the menu offers, per deck", () => {
    expect(sanitiseSession({ jumpSize: { a: "8bars", b: "16beats" } }).jumpSize).toEqual({
      a: "8bars",
      b: "16beats",
    });
    expect(sanitiseSession({ jumpSize: { a: "3beats", b: "8bars" } }).jumpSize).toEqual({
      a: JUMP_SIZE_ID,
      b: "8bars",
    });
    expect(sanitiseSession({ jumpSize: { a: 4, b: null } }).jumpSize).toEqual(
      DEFAULT_SESSION.jumpSize,
    );
    expect(sanitiseSession({ jumpSize: "8bars" }).jumpSize).toEqual(DEFAULT_SESSION.jumpSize);
    expect(sanitiseSession({}).jumpSize).toEqual(DEFAULT_SESSION.jumpSize);
    expect(DEFAULT_SESSION.jumpSize).toEqual({ a: JUMP_SIZE_ID, b: JUMP_SIZE_ID });
  });

  it("remembers DUAL CONTROL across sessions, off unless it was left on", () => {
    expect(sanitiseSession({ dualControl: true }).dualControl).toBe(true);
    expect(sanitiseSession({}).dualControl).toBe(false);
    expect(sanitiseSession({ dualControl: "yes" }).dualControl).toBe(false);
    expect(DEFAULT_SESSION.dualControl).toBe(false);
  });
});

it("drops cached OS date labels from a previous process but preserves the stored day", () => {
  const restored = sanitiseSession({ rows: [{ id: "one", dateAdded: "2025-03-04", dateLabels: { dateAdded: "old OS pattern" } }] });
  expect(restored.rows[0]?.dateAdded).toBe("2025-03-04");
  expect(restored.rows[0]?.dateLabels).toBeUndefined();
});

describe("Summary header restoration", () => {
  it("keeps independent valid Summary ownership without inferring it for ordinary sorts", () => {
    const main = { column: "artist", descending: true, summary: true };
    const sub = { column: "key", descending: false, summary: true };
    expect(sanitiseSession({ sort: main, subSummarySort: sub })).toMatchObject({ sort: main, subSummarySort: sub });
    expect(sanitiseSession({ sort: { column: "artist" }, subSummarySort: { column: "key" } })).toMatchObject({ sort: { column: "artist", descending: false }, subSummarySort: null });
    expect(sanitiseSession({ sort: { column: "comment", summary: true }, subSummarySort: { column: "trackNo", summary: true } })).toMatchObject({ sort: { column: "comment", descending: false }, subSummarySort: null });
    expect(sanitiseSession({ subSummarySort: null }).subSummarySort).toBeNull();
  });
});
