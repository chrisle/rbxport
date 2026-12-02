/**
 * Pitch Bend + and Pitch Bend -: a speed change that lasts while the key is
 * held (#622).
 *
 * rekordbox lists both commands for each player: `304f` and `3050`, `314f`
 * and `3150` for Player B. Its Export preset binds them to F5 and F4, and
 * Player B's are the same keys with shift [OBS: `keymap.ts`]. Its tooltip
 * reads "Pitch bend : Increase or decrease the playing speed" [OBS: strings
 * in the rekordbox 7 binary]. `djplay::UiPlayer::devicePitchBend` takes a
 * `bool` and passes it to the player's control, the same shape as its other
 * held device buttons [OBS static, rekordbox 7 macOS]. [ASSUME] That `bool`
 * is the press state, so the bend lasts while the control is held. This is
 * also how the issue's maintainer note describes the reference behaviour.
 *
 * [ASSUME] The bend is a fixed `PITCH_BEND` fraction of the tempo the deck
 * had when the key went down. rekordbox's amount lives in its engine and was
 * not read. [UNKNOWN] Whether rekordbox ramps the bend while the key is held.
 */
import { MAX_TEMPO, MIN_TEMPO } from "./sync";

/** How far a held bend moves the speed, as a fraction of the tempo [ASSUME]. */
export const PITCH_BEND = 0.04;

/**
 * The engine keeps the tempo as an `f32`, so a tempo read back is the one
 * that was set only to about 1e-7. The other tempo checks in the deck use
 * the same margin. It is ten times finer than one BPM +/- step.
 */
const SAME_TEMPO = 1e-4;

/** A bend in progress. */
export interface Bend {
  /** `1` for Pitch Bend +, `-1` for Pitch Bend -. */
  direction: 1 | -1;
  /** The tempo before the bend, which the release puts back. */
  base: number;
  /** The tempo the bend set. */
  bent: number;
}

/**
 * A press of Pitch Bend + or -. With no bend held, it bends from `tempo`.
 * When the other direction is already held, the new press takes over from
 * the same base, so the bends do not stack.
 */
export function startBend(tempo: number, direction: 1 | -1, held: Bend | null): Bend {
  const base = held?.base ?? tempo;
  const bent = Math.min(Math.max(base * (1 + direction * PITCH_BEND), MIN_TEMPO), MAX_TEMPO);
  return { direction, base, bent };
}

/**
 * The release of Pitch Bend + or -. Returns the held bend after the release
 * and the tempo to restore, if one is needed.
 *
 * Only the direction that is held ends the bend. If the tempo is still the
 * one the bend set, the release restores `base`. If something else set the
 * tempo during the bend (the fader, BPM +/-, Tempo Reset or SYNC), that
 * tempo stays, and the bend just ends.
 */
export function endBend(
  held: Bend | null,
  direction: 1 | -1,
  tempo: number,
): { bend: Bend | null; restore: number | null } {
  if (held === null || held.direction !== direction) return { bend: held, restore: null };
  return { bend: null, restore: Math.abs(tempo - held.bent) < SAME_TEMPO ? held.base : null };
}

/** The tempo a deck reports for sync and MASTER: the tempo without the bend. */
export function steadyTempo(tempo: number, held: Bend | null): number {
  return held !== null && Math.abs(tempo - held.bent) < SAME_TEMPO ? held.base : tempo;
}

/**
 * The physical key a bend's release is matched against: the key's code when
 * the platform gives one, else the key it typed. A code still matches if the
 * modifiers change, so releasing shift before F5 still ends Player B's bend.
 */
export function bendKeyOf(event: { key: string; code?: string }): string {
  return event.code !== undefined && event.code !== "" ? event.code : event.key.toLowerCase();
}
