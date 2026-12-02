import { describe, expect, it } from "vitest";

import { INITIAL_SYNC, deckStartedPlaying, isFollowing, masterOutputOnAir, pressMaster, selectSyncMaster, toggleBeatSync } from "./syncMaster";
import { KNOB_TOP, knobToGain } from "./volume";

describe("two-deck sync master (#615)", () => {
  it("names no master until a deck plays, then the first to play", () => {
    // rekordbox 7 Export, both decks loaded and stopped: MASTER unlit on both.
    expect(INITIAL_SYNC.master).toBeNull();
    // "The Player which starts the playback first becomes the Sync Master."
    const b = deckStartedPlaying(INITIAL_SYNC, "b");
    expect(b.master).toBe("b");
    expect(deckStartedPlaying(b, "a").master).toBe("b");
  });

  it("lets deck A sync to B when B played first", () => {
    let s = deckStartedPlaying(INITIAL_SYNC, "b");
    s = toggleBeatSync(s, "a");
    expect(s.on.a).toBe(true);
    expect(isFollowing(s, "a")).toBe(true);
    expect(isFollowing(s, "b")).toBe(false);
  });

  it("lets the master's own BEAT SYNC light without following", () => {
    let s = deckStartedPlaying(INITIAL_SYNC, "a");
    s = toggleBeatSync(s, "a");
    expect(s.on.a).toBe(true);
    expect(isFollowing(s, "a")).toBe(false);
    // MASTER handed to B: A's BEAT SYNC stays lit and A now follows B.
    s = pressMaster(s, "b");
    expect(s.on.a).toBe(true);
    expect(isFollowing(s, "a")).toBe(true);
  });

  it("keeps a deck's BEAT SYNC when it takes MASTER", () => {
    let s = toggleBeatSync(deckStartedPlaying(INITIAL_SYNC, "a"), "b");
    expect(isFollowing(s, "b")).toBe(true);
    s = pressMaster(s, "b");
    expect(s.on.b).toBe(true);
    expect(isFollowing(s, "b")).toBe(false);
    expect(isFollowing(s, "a")).toBe(false);
  });

  it("lights BEAT SYNC before either deck plays, and follows once the other deck takes MASTER", () => {
    let s = toggleBeatSync(INITIAL_SYNC, "b");
    expect(s.on.b).toBe(true);
    expect(isFollowing(s, "b")).toBe(false);
    s = deckStartedPlaying(s, "a");
    expect(isFollowing(s, "b")).toBe(true);
  });
});

describe("automatic two-deck handoff (#625)", () => {
  const air = { a: true, b: true };
  const older = { order: 1, gridReady: false };
  const first = { a: { order: 2, gridReady: true }, b: older };

  it("elects the first confirmed start even before its grid is ready", () => {
    expect(selectSyncMaster(INITIAL_SYNC, first, air).master).toBe("b");
    expect(selectSyncMaster(INITIAL_SYNC, { a: null, b: null }, air)).toBe(INITIAL_SYNC);
  });

  it("gates automatic pairing at the stock master slider cutoff", () => {
    const boundary = KNOB_TOP * 22.5 / 1023;
    expect(masterOutputOnAir(0)).toBe(false);
    expect(masterOutputOnAir(knobToGain(boundary - 0.0001))).toBe(false);
    expect(masterOutputOnAir(knobToGain(boundary))).toBe(false);
    expect(masterOutputOnAir(knobToGain(boundary + 0.0001))).toBe(true);
    expect(masterOutputOnAir(knobToGain(11))).toBe(true);
  });

  it("retains a qualified incumbent and only hands off to a playing on-air deck with a grid", () => {
    const a = toggleBeatSync(pressMaster(INITIAL_SYNC, "a"), "b");
    const both = { a: first.a, b: { ...older, gridReady: true } };
    const onlyB = { a: null, b: both.b };
    expect(selectSyncMaster(a, both, air)).toBe(a);
    expect(selectSyncMaster(a, { a: null, b: older }, air)).toBe(a);
    expect(selectSyncMaster(a, onlyB, { a: true, b: false })).toBe(a);
    expect(selectSyncMaster(a, onlyB, { a: false, b: false })).toBe(a);
    const b = selectSyncMaster(a, onlyB, air);
    expect(b.master).toBe("b");
    expect(b.on).toBe(a.on);
    expect(isFollowing(b, "b")).toBe(false);
  });
});
