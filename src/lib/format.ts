/** Display formatting that matches rekordbox's own column rendering. */

/** `04:26` — rekordbox pads to two digits and never shows hours. */
export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "";
  const total = Math.round(seconds);
  const m = Math.floor(total / 60);
  const s = total % 60;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

/** rekordbox stores BPM x100 and renders two decimals: 12800 -> "128.00". */
export function formatBpm(bpmX100: number): string {
  if (!Number.isFinite(bpmX100) || bpmX100 <= 0) return "";
  return (bpmX100 / 100).toFixed(2);
}

/**
 * `320 kbps`, or `VBR` for a track the library holds at zero.
 *
 * rekordbox stores `BitRate` 0 for every FLAC, for VBR MP3s and for some M4A
 * files it imports, and its Bitrate column and Summary tab print `VBR` for
 * all of them [OBS: rekordbox 7.2.14 on Windows 11]. It leaves `VBR`
 * untranslated: no rekordbox 7 `.lang` file has an entry for it.
 */
export function formatBitrate(kbps: number): string {
  if (!Number.isFinite(kbps) || kbps < 0) return "";
  return kbps === 0 ? "VBR" : `${kbps} kbps`;
}

// Browser mock only. Native pages carry their OS-formatted labels instead.
let browserDate: Intl.DateTimeFormat | undefined;
function printBrowserDay(date: Date, locale?: string): string {
  const options = { dateStyle: "short", calendar: "gregory", timeZone: "UTC" } as const;
  return (locale ? new Intl.DateTimeFormat(locale, options)
    : browserDate ??= new Intl.DateTimeFormat(undefined, options)).format(date);
}

/** A stored Gregorian day stays a day, regardless of the browser's timezone. */
export function formatShortDate(iso: string | null | undefined, locale?: string): string {
  const match = /^(\d{4})-(\d{2})-(\d{2})/.exec(iso ?? "");
  if (!match) return "";
  const year = Number(match[1]), month = Number(match[2]), day = Number(match[3]);
  if (year < 1) return "";
  // Adapted from Bradley Wood's PR #881: setUTCFullYear avoids 0–99's
  // JavaScript constructor reinterpretation; validate before formatting.
  const date = new Date(0);
  date.setUTCFullYear(year, month - 1, day);
  if (date.getUTCFullYear() !== year || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return "";
  return printBrowserDay(date, locale);
}

/** Epoch timestamps first select their local day; formatting cannot shift it. */
export function formatEpochDate(seconds: number | null | undefined, locale?: string): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds)) return "";
  const date = new Date(seconds * 1000);
  if (Number.isNaN(date.getTime())) return "";
  return formatShortDate(`${String(date.getFullYear()).padStart(4, "0")}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`, locale);
}

/** `144.8 GB` / `15.2 MB` — status-bar totals. */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  const gb = bytes / 1024 ** 3;
  if (gb >= 1) return `${gb.toFixed(1)} GB`;
  return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
}

type Translate = (text: string, values?: Readonly<Record<string, string | number>>) => string;

/**
 * `5 hours 2 minutes` / `18 minutes`, as rekordbox's status bar says a
 * list's time [OBS: rekordbox 7.2.19 `common::selectedTracksInfo` at
 * `0x1004cd05c`]: whole hours and minutes, seconds dropped, and the words
 * always plural — English has no singular entry, so one minute is
 * `1 minutes` there too.
 */
export function formatStatusTime(seconds: number, t: Translate): string {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.floor(seconds) : 0;
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  if (hours === 0) return `${minutes} ${t("minutes")}`;
  return `${hours} ${t("hours")} ${minutes} ${t("minutes")}`;
}

/**
 * `759.7 MB` / `161 MB` / `1.9 GB`, as rekordbox's status bar sizes a list
 * [OBS: rekordbox 7.2.19 `descriptionOfSizeInBytes` at `0x10160bed8`]: binary
 * units, switched at 1024, and at most one decimal in the language's own
 * number format, so a whole number shows none.
 */
export function formatStatusSize(bytes: number, t: Translate, locale = "en"): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  const number = (value: number) => new Intl.NumberFormat(locale, { maximumFractionDigits: 1 }).format(value);
  if (bytes === 1) return `1 ${t("byte")}`;
  if (bytes < 1024) return `${number(bytes)} ${t("bytes")}`;
  if (bytes < 1024 ** 2) return `${number(bytes / 1024)} ${t("KB")}`;
  if (bytes < 1024 ** 3) return `${number(bytes / 1024 ** 2)} ${t("MB")}`;
  return `${number(bytes / 1024 ** 3)} ${t("GB")}`;
}

/**
 * `61 Tracks, 5 hours 2 minutes, 759.7 MB`: an open playlist's tally on the
 * right of rekordbox's status bar. An empty playlist is `0 Tracks`, with no
 * time or size [OBS: `common::StatusBarComponent::setPlaylistTracks` at
 * `0x1004cda74`].
 */
export function formatListTotals(totals: { tracks: number; seconds: number; bytes: number }, t: Translate, locale = "en"): string {
  if (totals.tracks <= 0) return `0 ${t("Tracks")}`;
  return `${totals.tracks} ${t("Tracks")}, ${formatStatusTime(totals.seconds, t)}, ${formatStatusSize(totals.bytes, t, locale)}`;
}

/**
 * What the right of the status bar says about the open list. rekordbox has
 * one label there, written by whichever changed last [OBS: rekordbox 7.2.19]:
 *
 * - picking the list in the tree writes its tally, or clears the label for
 *   the collection and histories (`changedSelectedFolItem`), so `picked` is
 *   false and `totals` is what `formatListTotals` says, or nothing;
 * - picking tracks in it writes the selection
 *   (`ListViewer::selectedRowsChanged` -> `updateStatusBarWithSelectedTrackNum`
 *   at `0x10040c9b8`), which counts fewer than two rows as none
 *   (`cmp w8, #0x2; b.lt` at `0x10040cab8`), and `setSelectedTracks` writes an
 *   empty label for none (`cbz w1` at `0x1004ccaa0`). So one track selected,
 *   or the selection let go, leaves the bar blank until the list is picked in
 *   the tree again; two or more read `Selected: N Tracks`.
 *
 * rekordbox goes on with the selection's time and size
 * (`common::selectedTracksInfo`); rbx goes on with its time, `seconds`, once
 * the backend has summed it, and leaves the size out.
 */
export function statusBarListText(
  state: {
    picked: boolean;
    selected: number;
    seconds?: number | undefined;
    totals: { tracks: number; seconds: number; bytes: number } | undefined;
  },
  t: Translate,
  locale = "en",
): string {
  if (state.picked) {
    if (state.selected < 2) return "";
    const count = `${t("Selected")}: ${state.selected} ${t("Tracks")}`;
    return state.seconds === undefined ? count : `${count}, ${formatStatusTime(state.seconds, t)}`;
  }
  return state.totals ? formatListTotals(state.totals, t, locale) : "";
}
