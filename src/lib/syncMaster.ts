/**
 * Which deck is the sync master in the two-deck layouts, and which decks
 * follow it, as rekordbox's EXPORT mode decides them.
 *
 * - No deck is the master until one plays: "The Player which starts the
 *   playback first becomes the Sync Master" [rekordbox 7.2.18 manual p.121,
 *   EXPORT mode]. Both decks loaded and stopped show MASTER unlit on both
 *   [OBS rekordbox 7 Export 2 PLAYER, chris-win11,
 *   parity/issue-128/rekordbox-loaded-both.png], and A's MASTER lights once A
 *   plays [rekordbox-b1.png]. rekordbox ranks a deck as a master candidate
 *   only while it is playing with a beat grid
 *   [static, rekordbox 7.2.19 arm64:
 *   rbxfrm::DjSyncMasterBehavior::getSubPriorityAsSyncMaster @0x102b6c0a4].
 * - BEAT SYNC is the deck's own on/off state, lit or not whichever deck is
 *   the master: the button's lit flag comes from the player's sync state and
 *   the master flag never disables it [static:
 *   djplay::SyncButtonSpecification::getButtonState @0x100f2fb70, called from
 *   djplay::TrackInfoView::updateSyncButtonDrawing @0x101a5324c, which never
 *   calls setEnabled]. The master's BEAT SYNC is drawn at full strength like
 *   the other deck's [OBS rekordbox-b1.png].
 * - A deck only follows while some other deck is the master.
 *
 * Automatic handoff prefers an on-air deck playing with a beat grid.
 * An equally eligible incumbent keeps MASTER. With no eligible on-air
 * candidate, the current assignment is retained.
 */

import type { DeckId } from "@/ipc/types";
import { gainToKnob, KNOB_TOP } from "./volume";

export interface SyncState {
  /** The sync master, or null before either deck has played. */
  master: DeckId | null;
  /** BEAT SYNC lit, per deck. */
  on: Record<DeckId, boolean>;
}

export const INITIAL_SYNC: SyncState = { master: null, on: { a: false, b: false } };

/** A deck started playing: the first to do so takes MASTER. */
export function deckStartedPlaying(state: SyncState, deck: DeckId): SyncState {
  return state.master === null ? { ...state, master: deck } : state;
}

/** The stock mixer's rounded 10-bit endpoint bands. */
export function fadedOutDeck(position: number): DeckId | null {
  const step = Math.round(position * 1023);
  if (step <= 3) return "b";
  if (step >= 1020) return "a";
  return null;
}

/** The mixer keeps the faded deck on air during its first endpoint hold. */
export function crossfaderAirReporter(report: (offAir: DeckId | null) => void) {
  let hold: ReturnType<typeof setTimeout> | undefined;
  const stop = () => {
    clearTimeout(hold);
    hold = undefined;
  };
  return {
    move(position: number) {
      const faded = fadedOutDeck(position);
      if (hold !== undefined || faded === null) {
        stop();
        report(faded);
        return;
      }
      report(null);
      hold = setTimeout(() => {
        hold = undefined;
        report(faded);
      }, 300);
    },
    reset() {
      stop();
      report(null);
    },
  };
}

/** Stock On Air uses the normalized slider coordinate, before the gain taper. */
export function masterOutputOnAir(gain: number): boolean {
  const position = Math.min(gainToKnob(gain) / KNOB_TOP, 1);
  // Stock rounds to nearest even. 22.5 still belongs to step 22, off air.
  return Math.fround(Math.fround(position) * 1023) > 22.5;
}

export interface MasterPlayback {
  order: number;
  gridReady: boolean;
}

/** Preserve first play, then reconsider MASTER when its playback or routing changes. */
export function selectSyncMaster(
  state: SyncState,
  playing: Readonly<Record<DeckId, MasterPlayback | null>>,
  onAir: Readonly<Record<DeckId, boolean>>,
): SyncState {
  if (state.master === null) {
    const a = playing.a?.order ?? Infinity;
    const b = playing.b?.order ?? Infinity;
    // One snapshot cannot establish intra-tick order. Prefer A on that tie.
    if (Number.isFinite(Math.min(a, b))) return pressMaster(state, a <= b ? "a" : "b");
    return state;
  }
  if (playing[state.master]?.gridReady && onAir[state.master]) return state;
  const other = state.master === "a" ? "b" : "a";
  return playing[other]?.gridReady && onAir[other] ? pressMaster(state, other) : state;
}

/** MASTER pressed on a deck. Neither deck's BEAT SYNC changes. */
export function pressMaster(state: SyncState, deck: DeckId): SyncState {
  return state.master === deck ? state : { ...state, master: deck };
}

/** BEAT SYNC pressed on a deck, the master included. */
export function toggleBeatSync(state: SyncState, deck: DeckId): SyncState {
  return { ...state, on: { ...state.on, [deck]: !state.on[deck] } };
}

/** Whether a deck follows the master's tempo and beat now. */
export function isFollowing(state: SyncState, deck: DeckId): boolean {
  return state.on[deck] && state.master !== null && state.master !== deck;
}
