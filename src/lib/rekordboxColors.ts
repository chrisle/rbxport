/**
 * Follow rekordbox's Preferences › View › Color: its Waveform color and
 * HOT CUE color become RBXport's when RBXport starts.
 *
 * A value is taken only when it differs from the one taken last time, so a
 * choice made in RBXport stays until rekordbox's own changes.
 */
import { getBackend } from "@/ipc/client";
import type { RekordboxViewColors, WaveformColor } from "@/ipc/types";
import {
  loadPreferences, savePreferences, storedPreferences,
  type HotCueColor, type ViewPreferences,
} from "./preferences";

const IMPORTED_KEY = "rbl.rekordboxColors.imported";

/**
 * rekordbox3.settings' numbers [OBS rekordbox 7.3.0, M2 test login, 17 Dec
 * 2026: CDJ wrote `HotCueColorType` 1, COLORFUL is 4; BLUE, RGB and 3Band
 * wrote `ColorTypeV600` 0, 1 and 3]. COLD1 and COLD2 are 2 and 3 [OBS static,
 * rekordbox 7.2.19: `ListViewer` picks their tables for 2 and 3]. Any other
 * number is left alone rather than guessed.
 */
const HOT_CUE: Readonly<Record<number, HotCueColor>> = { 1: "cdj", 2: "cold1", 3: "cold2", 4: "colorful" };
const WAVEFORM: Readonly<Record<number, WaveformColor>> = { 0: "blue", 1: "rgb", 3: "3band" };

type Imported = { hotCueColor?: HotCueColor; waveformColor?: WaveformColor };

function loadImported(): Imported {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(IMPORTED_KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object") return {};
    const { hotCueColor, waveformColor } = parsed as Record<string, unknown>;
    const hot = Object.values(HOT_CUE).find((value) => value === hotCueColor);
    const wave = Object.values(WAVEFORM).find((value) => value === waveformColor);
    return { ...(hot ? { hotCueColor: hot } : {}), ...(wave ? { waveformColor: wave } : {}) };
  } catch {
    return {};
  }
}

/** The View settings rekordbox's values give, or nothing for none. */
export function rekordboxViewColours(colours: RekordboxViewColors): Partial<Pick<ViewPreferences, "hotCueColor" | "waveformColor">> {
  const hotCueColor = colours.hotCueColorType === null ? undefined : HOT_CUE[colours.hotCueColorType];
  const waveformColor = colours.waveformColorType === null ? undefined : WAVEFORM[colours.waveformColorType];
  return { ...(hotCueColor ? { hotCueColor } : {}), ...(waveformColor ? { waveformColor } : {}) };
}

/** Applies rekordbox's colours, leaving alone each one already taken. */
export function applyRekordboxColours(colours: RekordboxViewColors): void {
  const imported = loadImported();
  const next: Imported = { ...imported };
  const theirs = rekordboxViewColours(colours);
  const change: Partial<ViewPreferences> = {};
  if (theirs.hotCueColor && theirs.hotCueColor !== imported.hotCueColor) {
    change.hotCueColor = next.hotCueColor = theirs.hotCueColor;
  }
  if (theirs.waveformColor && theirs.waveformColor !== imported.waveformColor) {
    change.waveformColor = next.waveformColor = theirs.waveformColor;
  }
  if (Object.keys(change).length === 0) return;
  const preferences = storedPreferences() ?? loadPreferences();
  savePreferences({ ...preferences, view: { ...preferences.view, ...change } });
  try {
    localStorage.setItem(IMPORTED_KEY, JSON.stringify(next));
  } catch {
    // Taking it again next time is harmless.
  }
}

/** Run before the main window mounts, so it starts in rekordbox's colours. */
export async function syncRekordboxColoursAtStartup(): Promise<void> {
  if (!loadPreferences().rekordbox.syncColorSettings) return;
  try {
    applyRekordboxColours(await (await getBackend()).rekordboxViewColors());
  } catch {
    // A missing or unreadable rekordbox install leaves RBXport's own choice.
  }
}
