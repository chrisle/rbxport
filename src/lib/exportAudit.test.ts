import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import { PERFORMANCE_KEYMAP } from "./fixtures/performanceKeymap";
import { KEYMAP } from "./keymap";
import { chordFromText } from "./keyPresets";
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
    expect(result.different).toEqual([]);
    expect(result.same).toHaveLength(110);
    expect(result.unbound).toHaveLength(68);
    expect(result.notBuilt).toEqual([
      "7000", "7005", "7001", "7002", "301d", "301a", "301b", "u1/64", "u1/32", "u1/16", "u1/8", "u1/4",
      "u1/2", "u64", "303c", "3046", "3047", "311d", "ub1/64", "ub1/32", "ub1/16", "ub1/8", "ub1/4",
      "ub1/2", "ub64", "1001", "b137", "b138",
    ]);
    expect(result.same.length + result.unbound.length + result.notBuilt.length)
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
