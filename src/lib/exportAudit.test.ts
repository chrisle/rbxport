import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import { PERFORMANCE_KEYMAP } from "./fixtures/performanceKeymap";
import { KEYMAP } from "./keymap";
import { chordFromText, presetChord } from "./keyPresets";
import { BINDINGS, sameChord } from "./shortcuts";

/**
 * The #412 audit of rekordbox's Export key map against this app's bindings,
 * as the issue asks: every entry is implemented on the same default chord,
 * implemented unbound (rekordbox binds no key by default), implemented on a
 * different chord, or not built. The follow-up list lives in
 * docs/reference/shortcut-commands.md ("Keyboard audit"); this test keeps
 * that list and the code from drifting apart.
 */
const DOC = readFileSync(new URL("../../docs/reference/shortcut-commands.md", import.meta.url), "utf8");

function audit() {
  const out = { same: [] as string[], unbound: [] as string[], different: [] as string[], notBuilt: [] as string[] };
  for (const rows of Object.values(KEYMAP)) {
    for (const row of rows) {
      const binding = BINDINGS.find((b) => b.command === row.id);
      if (binding === undefined) {
        out.notBuilt.push(row.id);
      } else if (row.key === null) {
        out.unbound.push(row.id);
      } else {
        const chord = chordFromText(row.key);
        (chord !== null && sameChord(chord, binding.chord) ? out.same : out.different).push(row.id);
      }
    }
  }
  return out;
}

describe("the Export key map audit (#412)", () => {
  it("builds every row on rekordbox's own default chord, or leaves it unbound as rekordbox does", () => {
    const result = audit();
    // Next and Previous Track are built but unbound in Export: rekordbox's
    // command + cursor down/up is this app's Cursor to Bottom/Top alias, and a
    // key must never do two things. The Performance presets still key them.
    expect(result.different).toEqual(["301a", "301b"]);
    for (const id of result.different) {
      expect(BINDINGS.find((b) => b.command === id)?.chord.key).toBe("");
    }
    expect(result.same).toHaveLength(110);
    expect(result.unbound).toHaveLength(68);
    expect(result.notBuilt).toEqual([
      "7000", "7005", "7001", "7002", "301d", "u1/64", "u1/32", "u1/16", "u1/8", "u1/4",
      "u1/2", "u64", "303c", "3046", "3047", "311d", "ub1/64", "ub1/32", "ub1/16", "ub1/8", "ub1/4",
      "ub1/2", "ub64", "1001", "b137", "b138",
    ]);
    expect(result.same.length + result.unbound.length + result.different.length + result.notBuilt.length)
      .toBe(Object.values(KEYMAP).flat().length);
  });

  it("documents every command that is not built, in the Keyboard audit section", () => {
    expect(DOC).toContain("## Keyboard audit (#412)");
    const section = DOC.slice(DOC.indexOf("## Keyboard audit (#412)"));
    for (const id of audit().notBuilt) {
      // The fractional and 64 beat loops are listed once, as a range.
      if (id.startsWith("u") || id.startsWith("ub")) continue;
      expect(section, id).toContain(`\`${id}\``);
    }
    expect(section).toContain("`u1/64`");
  });

  it("names every Performance command this app does not build, per group", () => {
    const section = DOC.slice(DOC.indexOf("## Keyboard audit (#412)"));
    const missing = PERFORMANCE_KEYMAP.filter((row) => !BINDINGS.some((b) => b.command === row.id));
    const byGroup: Record<string, number> = {};
    for (const row of missing) byGroup[row.group] = (byGroup[row.group] ?? 0) + 1;
    expect(byGroup).toMatchSnapshot();
    for (const row of missing) expect(section, `${row.group} ${row.id} ${row.name}`).toContain(`\`${row.id}\``);
  });
});

describe("the commands built from the #412 audit", () => {
  const built: Record<string, string[]> = {
    // command id on Player A, the action it runs
    "301a": ["nextTrack"], "301b": ["previousTrack"], "3057": ["returnToStart"],
    "30ac": ["halveBpm"], "30ad": ["doubleBpm"],
    "3000": ["zoomIn"], "3001": ["zoomOut"], "3002": ["zoomReset"],
  };
  it("binds each to its rekordbox command, unbound in Export, with Performance keys", () => {
    for (const [command, [action]] of Object.entries(built)) {
      const binding = BINDINGS.find((b) => b.command === command);
      expect(binding?.action, command).toBe(action);
      expect(binding?.chord.key, command).toBe("");
    }
    expect(BINDINGS.find((b) => b.command === "3157")?.deck).toBe("b");
    // rekordbox's Deck 2 has no halve/double BPM command, so Player B's rows are app-owned.
    for (const command of ["31ac", "31ad"]) expect(BINDINGS.some((b) => b.command === command), command).toBe(false);
    for (const id of ["b.halveBpm", "b.doubleBpm"]) {
      const row = BINDINGS.find((b) => b.id === id);
      expect(row?.pane, id).toBe("Player B");
      expect(row?.chord.key, id).toBe("");
    }
    // Player B has no list to continue, so no Next or Previous Track row.
    expect(BINDINGS.some((b) => b.command === "311a" || b.command === "311b")).toBe(false);
  });
  it("takes each Performance preset's own key and never a key the menus hold", () => {
    const keyed = (preset: "performance1" | "performance2", command: string) =>
      presetChord(BINDINGS.find((b) => b.command === command)!, preset);
    expect(keyed("performance1", "301a").chord).toEqual({ key: "a", altKey: true });
    expect(keyed("performance2", "301b").chord).toEqual({ key: "q", altKey: true });
    expect(keyed("performance1", "3057").chord).toEqual({ key: "a", shiftKey: true });
    expect(keyed("performance1", "3000").chord).toEqual({ key: "=" });
    expect(keyed("performance1", "3001").chord).toEqual({ key: "-" });
    expect(keyed("performance2", "30ac").chord).toEqual({ key: "ArrowDown", altKey: true });
    expect(keyed("performance1", "30ac").chord.key).toBe("");
    for (const command of Object.keys(built)) {
      for (const preset of ["performance1", "performance2"] as const) {
        expect(keyed(preset, command).shell, `${preset} ${command}`).toBe(false);
      }
    }
  });
  it("lists the follow-up ticket drafts for what still needs a feature", () => {
    const section = DOC.slice(DOC.indexOf("## Follow-up ticket drafts (#412)"));
    for (const id of ["7000", "7005", "300f", "3010", "3011", "3060", "30a5", "304c", "311a", "b04c", "f000"]) {
      expect(section, id).toContain(`\`${id}\``);
    }
  });
});
