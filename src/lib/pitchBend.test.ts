import { describe, expect, it } from "vitest";

import { bendKeyOf, endBend, PITCH_BEND, startBend, steadyTempo } from "./pitchBend";
import { MAX_TEMPO, MIN_TEMPO } from "./sync";

describe("Pitch Bend (#622)", () => {
  it("bends from the tempo the key went down at, and the release puts it back", () => {
    const up = startBend(1.02, 1, null);
    expect(up).toEqual({ direction: 1, base: 1.02, bent: 1.02 * (1 + PITCH_BEND) });
    expect(endBend(up, 1, up.bent)).toEqual({ bend: null, restore: 1.02 });

    const down = startBend(1, -1, null);
    expect(down.bent).toBeCloseTo(1 - PITCH_BEND);
    expect(endBend(down, -1, down.bent)).toEqual({ bend: null, restore: 1 });
  });

  it("restores across the engine's f32 rounding of the bent tempo", () => {
    const up = startBend(1, 1, null);
    expect(endBend(up, 1, Math.fround(up.bent)).restore).toBe(1);
  });

  it("does not stack the two directions: the second press bends from the same base", () => {
    const up = startBend(1, 1, null);
    const down = startBend(up.bent, -1, up);
    expect(down).toEqual({ direction: -1, base: 1, bent: 1 - PITCH_BEND });
    // The first direction's release no longer ends the bend.
    expect(endBend(down, 1, down.bent)).toEqual({ bend: down, restore: null });
    expect(endBend(down, -1, down.bent)).toEqual({ bend: null, restore: 1 });
  });

  it("leaves a tempo set during the bend alone on release", () => {
    const up = startBend(1, 1, null);
    // The fader, BPM +/-, Tempo Reset or SYNC moved the tempo while it was held.
    expect(endBend(up, 1, 1.1)).toEqual({ bend: null, restore: null });
    expect(endBend(null, 1, 1.1)).toEqual({ bend: null, restore: null });
  });

  it("stays inside the fader's range", () => {
    expect(startBend(MAX_TEMPO, 1, null).bent).toBe(MAX_TEMPO);
    expect(startBend(MIN_TEMPO, -1, null).bent).toBe(MIN_TEMPO);
  });

  it("reports the unbent tempo to sync while the bend holds, and the live tempo otherwise", () => {
    const up = startBend(1.05, 1, null);
    expect(steadyTempo(up.bent, up)).toBe(1.05);
    expect(steadyTempo(1.1, up)).toBe(1.1);
    expect(steadyTempo(1.05, null)).toBe(1.05);
  });

  it("matches the release by the physical key, whatever the modifiers", () => {
    expect(bendKeyOf({ key: "F5", code: "F5" })).toBe("F5");
    expect(bendKeyOf({ key: "E", code: "KeyE" })).toBe(bendKeyOf({ key: "e", code: "KeyE" }));
    expect(bendKeyOf({ key: "E" })).toBe("e");
    expect(bendKeyOf({ key: "E", code: "" })).toBe("e");
  });
});
