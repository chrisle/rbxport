/**
 * The confirmation step for "Write mapped paths to library…" (#1057). Opening
 * it only plans; the one call that writes is the confirm button, which stays
 * disabled until the plan has loaded with tracks in it and while the library
 * is read-only or protected. The result is reported as the backend gave it.
 */
import { useEffect, useRef, useState } from "react";

import { getBackend } from "@/ipc/client";
import type { MappedPathWritePlan, MappedPathWriteReport } from "@/ipc/types";
import { useTranslation } from "@/i18n";
import { errorMessage } from "@/lib/errorMessage";
import { refusal } from "@/lib/menu";
import { Button, Checkbox, Note } from "./controls";
import styles from "./PathMappings.module.css";

export function PathMappingWriteDialog({ readOnly, protectedLibrary, onClose }: {
  readOnly: boolean;
  protectedLibrary: boolean;
  onClose: () => void;
}) {
  const t = useTranslation();
  const [plan, setPlan] = useState<MappedPathWritePlan | null>(null);
  const [backup, setBackup] = useState(true);
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<MappedPathWriteReport | null>(null);
  const [error, setError] = useState("");
  const [loadError, setLoadError] = useState("");
  const dialog = useRef<HTMLElement>(null);
  const writing = useRef(false);

  useEffect(() => { dialog.current?.focus(); }, []);
  useEffect(() => {
    let live = true;
    void getBackend().then((backend) => backend.planMappedPathWrite())
      .then((planned) => { if (live) setPlan(planned); })
      .catch((e: unknown) => { if (live) setLoadError(errorMessage(e)); });
    return () => { live = false; };
  }, []);

  const skipped = plan ? plan.skipped.noFile + plan.skipped.cloudShared + plan.skipped.unstorable : 0;
  const canConfirm = plan !== null && plan.tracks > 0 && !readOnly && !busy && report === null;

  const submit = async () => {
    if (!plan || !canConfirm || writing.current) return;
    writing.current = true;
    setBusy(true); setError("");
    try {
      const backend = await getBackend();
      setReport(await backend.writeMappedPaths({ confirm: true, backup, expectedTracks: plan.tracks }));
    } catch (e) { setError(errorMessage(e)); }
    finally { writing.current = false; setBusy(false); }
  };

  return <div className={styles.backdrop} role="presentation">
    <section
      ref={dialog}
      className={styles.dialog}
      role="dialog"
      aria-modal="true"
      aria-label={t("Write mapped paths to library")}
      tabIndex={-1}
      onKeyDown={(event) => {
        if (event.key === "Escape" && !busy) { event.stopPropagation(); onClose(); }
      }}
    >
      <h3>{t("Write mapped paths to library")}</h3>
      <p>{t("This changes the paths stored in your library so they match your mappings. Nothing is written until you confirm.")}</p>
      {readOnly ? <Note failed>{t(refusal(protectedLibrary))}</Note> : null}
      {loadError ? <p role="alert" className={styles.warn}>{loadError}</p> : null}
      {!plan && !loadError ? <p role="status">{t("Checking which tracks would change…")}</p> : null}
      {plan ? <>
        <p>{t("Tracks that would change: {tracks}", { tracks: plan.tracks })}</p>
        {plan.tracks === 0 ? <p>{t("No tracks would change.")}</p> : null}
        {skipped > 0 ? <p>{t("Tracks that would be skipped: {skipped}", { skipped })}</p> : null}
        <SkipReasons t={t} counts={plan.skipped} />
        {plan.samples.length > 0 ? <ul className={styles.changes} aria-label={t("Sample changes")}>
          {plan.samples.map((sample) => <li key={sample.id} className={styles.change}>
            {sample.before} <span className={styles.arrow} aria-hidden>→</span> {sample.after}
          </li>)}
        </ul> : null}
      </> : null}
      {report === null ? <Checkbox label={t("Create a backup first")} checked={backup} disabled={busy} onChange={setBackup} /> : null}
      {error ? <>
        <p role="alert" className={styles.warn}>{error}</p>
        <p>{t("The write did not complete. Check the library, and use Edit > Undo if anything changed.")}</p>
      </> : null}
      {report && plan ? <Result t={t} report={report} expected={plan.tracks} /> : null}
      <div className={styles.dialogActions}>
        <Button disabled={busy} onClick={onClose}>{report || error ? t("Close") : t("Cancel")}</Button>
        {report === null ? <Button disabled={!canConfirm} onClick={() => { void submit(); }}>{busy ? t("Writing…") : t("Write mapped paths")}</Button> : null}
      </div>
    </section>
  </div>;
}

function SkipReasons({ t, counts }: { t: ReturnType<typeof useTranslation>; counts: { noFile: number; cloudShared: number; unstorable: number; changed?: number } }) {
  const lines = [
    counts.noFile > 0 ? t("No file at the mapped path: {n}", { n: counts.noFile }) : null,
    counts.cloudShared > 0 ? t("Shared through the cloud: {n}", { n: counts.cloudShared }) : null,
    counts.unstorable > 0 ? t("Path cannot be stored: {n}", { n: counts.unstorable }) : null,
    (counts.changed ?? 0) > 0 ? t("Changed since the plan: {n}", { n: counts.changed ?? 0 }) : null,
  ].filter((line): line is string => line !== null);
  return lines.length > 0 ? <ul className={styles.changes}>{lines.map((line) => <li key={line}>{line}</li>)}</ul> : null;
}

function Result({ t, report, expected }: { t: ReturnType<typeof useTranslation>; report: MappedPathWriteReport; expected: number }) {
  const complete = report.written === expected && report.skipped === 0;
  return <section role="status" aria-label={t("Result")}>
    <p>{t("Tracks written: {written} of {expected}", { written: report.written, expected })}</p>
    {complete
      ? <p>{t("All planned tracks were written.")}</p>
      : <p className={styles.warn}>{t("Not everything was written. Tracks skipped: {skipped}", { skipped: report.skipped })}</p>}
    <SkipReasons t={t} counts={report.skippedBy} />
    <p>{report.backup ? t("Backup saved: {path}", { path: report.backup }) : t("No backup was taken.")}</p>
    {report.written > 0 ? <p>{t("Edit > Undo puts the previous paths back.")}</p> : null}
  </section>;
}
