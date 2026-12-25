import styles from "./StatusBar.module.css";
import { Bug, Heart } from "lucide-react";
import type { ReactNode } from "react";
import { useTooltip } from "@/store/usePreferences";
import { refusal } from "@/lib/menu";
import type { ExportProgress } from "@/ipc/types";
import type { JobView } from "@/lib/jobQueue";
import { useTranslation } from "@/i18n";
import { stageLabel, stagePercent } from "@/lib/exportProgress";

export interface StatusBarProps {
  /** Long library operations: the running one first, then those waiting. */
  jobs?: readonly JobView[];
  onStopJob?: ((id: number) => void) | undefined;
  exports?: readonly (ExportProgress & { name: string })[];
  /** The build's version, shown beside the name; null until it is read. */
  version?: string | null;
  /** General status text; empty when idle. */
  activity?: string;
  /** `waiting`: nothing is being analysed yet, a library job holds the run. */
  analysisProgress?: { completed: number; total: number; waiting?: boolean } | undefined;
  backupActivity?: string;
  backupProgress?: { phase: string; copiedBytes: number; totalBytes: number } | undefined;
  /**
   * Something went wrong, said in red.
   *
   * Errors belong here rather than over the thing that raised them: the
   * player used to print its own across the pad row and the tree beneath it.
   */
  error?: string | null;
  /** "Selected: 4 Tracks", or the open playlist's "61 Tracks, 5 hours 2 minutes, 759.7 MB"; empty otherwise. */
  selection?: string;
  readOnly?: boolean;
  /** Library Protection in Preferences is why, rather than rekordbox running. */
  protectedLibrary?: boolean;
  onExplainReadOnly?: (() => void) | undefined;
  onDisableReadOnly?: (() => void) | undefined;
  onOpenProtection?: (() => void) | undefined;
  onReportBug?: (() => void) | undefined;
  onSupport?: (() => void) | undefined;
  /** Opens the current application log with the OS default handler. */
  onOpenLog?: (() => void) | undefined;
  /** Opens the Log window; the status and error messages are its way in. */
  onShowLog?: (() => void) | undefined;
  /** Present only while analysis is running, so it can be stopped. */
  onCancelAnalysis?: (() => void) | undefined;
  /** Tracks that failed analysis in the current run. */
  analysisFailures?: number;
  /** Which tracks failed and why, listed in the failure badge's tooltip. */
  analysisFailed?: readonly { title: string; reason: string }[];
  /** A short-lived status-bar action, such as a downloaded update. */
  updateNotice?: ReactNode;
}

export function StatusBar({
  jobs = [],
  onStopJob,
  exports = [],
  version = null,
  activity = "",
  analysisProgress,
  backupActivity = "",
  backupProgress,
  error = null,
  selection = "",
  readOnly = false,
  protectedLibrary = false,
  onExplainReadOnly,
  onDisableReadOnly,
  onOpenProtection,
  onReportBug,
  onSupport,
  onOpenLog,
  onShowLog,
  onCancelAnalysis,
  analysisFailures = 0,
  analysisFailed = [],
  updateNotice,
}: StatusBarProps) {
  const tip = useTooltip();
  const t = useTranslation();
  const analysisPercent = analysisProgress && analysisProgress.total > 0
    ? Math.min(100, Math.max(0, Math.floor(analysisProgress.completed / analysisProgress.total * 100))) : 0;
  const backupPercent = backupProgress && backupProgress.totalBytes > 0
    ? Math.min(100, Math.max(0, Math.floor(backupProgress.copiedBytes / backupProgress.totalBytes * 100))) : 0;
  const measured = exports.map(stagePercent);
  const exportPercent = measured.length > 0 && measured.every((n): n is number => n !== undefined)
    ? Math.floor(measured.reduce((sum, n) => sum + n, 0) / measured.length) : undefined;
  const activeExportStates = new Set(exports.filter(job => job.state !== "done").map(job => job.state));
  const exportNoun = `${exports.length} ${exports.length === 1 ? "USB" : "USBs"}`;
  const exportLabel = exports.length === 1 && exports[0] ? `${stageLabel(exports[0], t)} · ${exports[0].name}` : activeExportStates.size !== 1 ? t("Syncing {devices}", { devices: exportNoun })
    : activeExportStates.has("preparing") ? `Preparing ${exportNoun}`
    : activeExportStates.has("checking") ? `Checking ${exportNoun}`
    : activeExportStates.has("copying") ? `Exporting ${exportNoun}`
    : activeExportStates.has("database") ? `Building databases for ${exportNoun}`
    : activeExportStates.has("verifying-all") ? t("Verifying all files on {devices}", { devices: exportNoun })
    : activeExportStates.has("verifying") ? `Verifying ${exportNoun}`
    : activeExportStates.has("publishing") ? `Publishing ${exportNoun}`
    : activeExportStates.has("ejecting") ? `Ejecting ${exportNoun}`
    : `Syncing ${exportNoun}`;
  return (
    <footer className={styles.statusBar}>
      <span
        className={`${styles.logo} ${onOpenLog ? styles.logLink : ""}`}
        title={onOpenLog ? "Right-click to open the application log" : undefined}
        onContextMenu={onOpenLog ? (event) => {
          event.preventDefault();
          onOpenLog();
        } : undefined}
      >
        rbxport
        {version === null ? null : <> <span className={styles.version}>{version}</span></>}
      </span>
      {readOnly ? (
        <button type="button" className={styles.readOnly} title={refusal(protectedLibrary)}
          onClick={onExplainReadOnly} onDoubleClick={onDisableReadOnly}>
          Library read-only
        </button>
      ) : null}
      {/*
        Stop comes before the progress text, not after it. After it the button
        slides left and right as the counter's width changes, which makes it
        hard to hit — a moving target for a person, and unclickable for a test.
      */}
      {onCancelAnalysis ? (
        <button type="button" className={styles.stop} onClick={onCancelAnalysis}>
          Stop
        </button>
      ) : null}
      {jobs.map((job) => {
        const percent = job.total > 0 ? Math.min(100, Math.floor(job.done / job.total * 100)) : 0;
        return (
          <span key={job.id} className={styles.jobMeter} data-state={job.state}>
            {onStopJob && job.stoppable ? (
              <button type="button" className={styles.stop} onClick={() => onStopJob(job.id)}
                disabled={job.state === "stopping"} aria-label={`${t("Stop")}: ${job.label}`}>
                {job.state === "stopping" ? t("Stopping…") : t("Stop")}
              </button>
            ) : null}
            <span className={styles.jobLabel}>{job.label}</span>
            {job.state === "queued" ? <span className={styles.jobQueued}>{t("Queued")}</span> : <>
              <progress className={styles.backupProgress} aria-label={job.label} max={100}
                value={job.total > 0 ? percent : undefined} />
              <span className={styles.backupPercent}>{job.total > 0 ? `(${percent}%)` : ""}</span>
            </>}
          </span>
        );
      })}
      {error === null || error === "" ? null : (
        <span className={styles.error} role="alert">
          {onShowLog ? (
            <button type="button" className={styles.messageLink} title={t("Show the log")} onClick={onShowLog}>{error}</button>
          ) : error}
          {onOpenProtection ? (
            <button type="button" className={styles.warningAction} onClick={onOpenProtection}>
              Open Preferences
            </button>
          ) : null}
        </span>
      )}
      {exports.length > 0 ? <span className={styles.backupMeter}>
        <span>{exportLabel}</span>
        <progress className={styles.backupProgress} aria-label={`Exporting ${exports.length} ${exports.length === 1 ? "USB" : "USBs"}`} max={100} value={exportPercent} />
        {exportPercent === undefined ? null : <span className={styles.backupPercent}>({exportPercent}%)</span>}
      </span> : null}
      {backupProgress ? <span className={styles.backupMeter} title={backupActivity}>
        <span>Backup</span>
        <progress className={styles.backupProgress} aria-label="Backup progress"
          max={100} value={backupProgress.totalBytes > 0 ? backupPercent : undefined} />
        <span className={styles.backupPercent}>({backupPercent}%)</span>
      </span>
        : backupActivity ? <span className={styles.backupActivity} role="status">{backupActivity}</span> : null}
      {analysisProgress ? <span className={styles.analysisMeter}>
        <span>Analyzing {analysisProgress.total} {analysisProgress.total === 1 ? "track" : "tracks"}</span>
        {analysisProgress.waiting === true ? <span className={styles.jobQueued}>{t("Queued")}</span> : <>
          <progress className={styles.backupProgress} aria-label="Analysis progress"
            max={100} value={analysisPercent} />
          <span className={styles.backupPercent}>({analysisPercent}%)</span>
        </>}
      </span> : <span className={styles.activity}>{onShowLog && activity ? (
        <button type="button" className={styles.messageLink} title={t("Show the log")} onClick={onShowLog}>{activity}</button>
      ) : activity}</span>}
      {analysisFailures > 0 ? (
        <span
          className={styles.failures}
          // The names are the only way to find what to fix, so they show even
          // with tooltips switched off.
          title={analysisFailed.length > 0
            ? ["These tracks could not be analysed; the run carried on past them",
              ...analysisFailed.map(f => `${f.title}: ${f.reason}`)].join("\n")
            : tip("These tracks could not be analysed; the run carried on past them")}
        >
          {analysisFailures} failed
        </span>
      ) : null}
      <span className={styles.selection}>{selection}</span>
      <span className={styles.actions}>
        {updateNotice}
        {onSupport ? <button type="button" className={`${styles.reportBug} ${styles.support}`} onClick={onSupport}><Heart size="1em" aria-hidden="true" /><span>Support rbxport</span></button> : null}
        {onReportBug ? <button type="button" className={`${styles.reportBug} ${styles.report}`} onClick={onReportBug}><Bug size="1em" aria-hidden="true" /><span>Report bug</span></button> : null}
      </span>
    </footer>
  );
}
