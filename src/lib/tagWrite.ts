import type { EditHistoryState, TrackField } from "@/ipc/types";
import type { Preferences } from "@/lib/preferences";

type Translate = (text: string, values?: Readonly<Record<string, string | number>>) => string;

/**
 * Send file writeback only for the edited field and only in a writable library.
 */
export function tagWriteOptions(
  preferences: Pick<Preferences, "advanced" | "rekordbox">,
  field: TrackField,
): { writeMetadataTags: boolean } {
  return {
    writeMetadataTags: !preferences.advanced.protectLibrary &&
      preferences.rekordbox.audioTagFields.some(tag => tag === field),
  };
}

const SHOWN = 3;

/**
 * The files an edit did not write, said once, or "" when it wrote every file
 * it was asked to (or the setting was off, so there is no report).
 */
export function tagWriteNotice(result: unknown, t: Translate): string {
  const report = (result as Partial<EditHistoryState> | null | undefined)?.tagWrite;
  if (!report || report.skipped.length === 0) return "";
  const shown = report.skipped.slice(0, SHOWN).map(({ name, reason }) => `${name} (${t(reason)})`);
  const more = report.skipped.length - shown.length;
  const files = more > 0 ? `${shown.join("; ")}; ${t("and {count} more", { count: more })}` : shown.join("; ");
  return ` ${t("Not written to the file's tags: {files}", { files })}`;
}
