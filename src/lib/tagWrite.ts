/**
 * "Write metadata edits to the audio file's tags" (#1238): what an edit sends
 * the backend, and what it says back about the files.
 */
import type { EditHistoryState } from "@/ipc/types";
import type { Preferences } from "@/lib/preferences";

type Translate = (text: string, values?: Readonly<Record<string, string | number>>) => string;

/**
 * The tag options of one field edit. The metadata setting is off unless
 * stored on, and off under Library Protection, which refuses the edit before
 * it is sent: a protected library never has a file written for it.
 */
export function tagWriteOptions(
  preferences: Pick<Preferences, "advanced" | "analysis">,
  field: string,
): { writeKeyTag: boolean; writeMetadataTags: boolean } {
  const { writeMetadataTags, protectLibrary } = preferences.advanced;
  return {
    writeKeyTag: field === "key" && preferences.analysis.writeKeyTag,
    writeMetadataTags: writeMetadataTags === true && !protectLibrary,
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
