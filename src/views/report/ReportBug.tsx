import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "@/i18n";
import { getBackend } from "@/ipc/client";
import {
  BugReportSubmissionError, formatBugReportAttachment, submitBugReport, type BugReportReceipt,
  type BugReportSubmission,
} from "@/lib/bugReport";
import { loadPreferences } from "@/lib/preferences";
import { startWindowDrag } from "@/lib/windowDrag";
import styles from "./ReportBug.module.css";
import { useShowWindowWhenReady } from "@/lib/windowReady";

/**
 * The report Worker's Turnstile page, framed out of sight.
 *
 * Turnstile cannot run on the app's own pages: under `tauri://localhost` its
 * challenge fails with 600010. On an https page it passes, including inside a
 * frame whose parent is the app, so the widget lives on the Worker
 * (`report-worker/src/index.ts`, `/verify`) and hands each token to the origin
 * named here — this one.
 */
// Never put a draft, email, log or private retry receipt in the public URL.
const BUG_FORM = "https://github.com/chrisle/rbxport/issues/new?template=bug.yml";
const VERIFY_ORIGIN = "https://report.rbxport.com";

/** How long without a word from the page before verification counts as failed. */
const VERIFY_SILENCE_MS = 20_000;

type VerifyMessage =
  | { source: "rbxport-verify"; type: "token"; token: string }
  | { source: "rbxport-verify"; type: "expired" }
  | { source: "rbxport-verify"; type: "error"; code: string };

function isVerifyMessage(data: unknown): data is VerifyMessage {
  if (!data || typeof data !== "object") return false;
  const message = data as { source?: unknown; type?: unknown; token?: unknown };
  if (message.source !== "rbxport-verify") return false;
  return (message.type === "token" && typeof message.token === "string") || message.type === "expired" || message.type === "error";
}

function Turnstile({ onToken, onError, resetCount }: { onToken: (token: string) => void; onError: (code: string) => void; resetCount: number }) {
  const frame = useRef<HTMLIFrameElement>(null);
  const silence = useRef<number | undefined>(undefined);
  const waitForToken = useCallback(() => {
    window.clearTimeout(silence.current);
    silence.current = window.setTimeout(() => onError("timeout"), VERIFY_SILENCE_MS);
  }, [onError]);
  useEffect(() => {
    // A page that never loads (offline, blocked) sends nothing at all, and a
    // frame reports no load error; say so rather than leave Send disabled.
    waitForToken();
    const onMessage = (event: MessageEvent) => {
      if (event.origin !== VERIFY_ORIGIN || event.source !== frame.current?.contentWindow || !isVerifyMessage(event.data)) return;
      window.clearTimeout(silence.current);
      if (event.data.type === "token") onToken(event.data.token);
      else if (event.data.type === "expired") { onToken(""); waitForToken(); }
      else onError(event.data.code);
    };
    window.addEventListener("message", onMessage);
    return () => {
      window.clearTimeout(silence.current);
      window.removeEventListener("message", onMessage);
    };
  }, [onError, onToken, waitForToken]);
  // A token is spent by one submission; ask the page for the next.
  useEffect(() => {
    if (!resetCount) return;
    waitForToken();
    frame.current?.contentWindow?.postMessage({ source: "rbxport-verify", type: "reset" }, VERIFY_ORIGIN);
  }, [resetCount, waitForToken]);
  return (
    <iframe
      ref={frame}
      className={styles.turnstile}
      src={`${VERIFY_ORIGIN}/verify?origin=${encodeURIComponent(window.location.origin)}`}
      title="Human verification"
    />
  );
}

/** What the reporter sees once the report is in: where to follow it. */
function ReportSent({ receipt, onClose }: { receipt: BugReportReceipt; onClose: () => void }) {
  const [error, setError] = useState("");
  const { url } = receipt;
  return (
    <div className={styles.form}>
      <div className={styles.fields}>
        <p className={styles.thanks}>Thank you for your report.</p>
        {url ? (
          <label><span>Bookmark this URL and check back to get updates of your report.</span>
            <input readOnly value={url} onFocus={e => e.currentTarget.select()} autoFocus />
          </label>
        ) : <p>Report {receipt.key} submitted.</p>}
        {receipt.attachmentAdded ? null : <p>The log attachment could not be added.</p>}
        {error ? <p className={styles.error} role="alert">{error}</p> : null}
      </div>
      <footer className={styles.sentFooter}>
        {url ? <button type="button" className={styles.open} onClick={() => {
          setError("");
          void getBackend().then(backend => backend.openUrl(url))
            .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
        }}>Open in browser</button> : null}
        <button type="button" className={styles.save} onClick={onClose}>Close</button>
      </footer>
    </div>
  );
}

export function ReportBug({ onClose, windowed = false }: { onClose: () => void; windowed?: boolean }) {
  const t = useTranslation();
  const [verificationAttempt, setVerificationAttempt] = useState(0);
  const [email, setEmail] = useState("");
  const [description, setDescription] = useState("");
  const [include, setInclude] = useState(true);
  const [attachment, setAttachment] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [diagnosticError, setDiagnosticError] = useState("");
  const diagnosticGeneration = useRef(0);
  const [turnstileToken, setTurnstileToken] = useState("");
  const [receipt, setReceipt] = useState<BugReportReceipt | null>(null);
  const [resetCount, setResetCount] = useState(0);
  const [verificationError, setVerificationError] = useState("");
  const [retry, setRetry] = useState<Omit<BugReportSubmission, "turnstileToken"> | null>(null);
  const [retryUnavailable, setRetryUnavailable] = useState(false);
  const receiveTurnstileToken = useCallback((token: string) => {
    setTurnstileToken(token);
    if (token) setVerificationError("");
  }, []);
  // Turnstile's own code, so a report of this message says which failure it was.
  const reportTurnstileError = useCallback((code: string) => {
    setTurnstileToken("");
    setVerificationError(code || "unknown");
  }, []);
  useEffect(() => {
    const generation = ++diagnosticGeneration.current;
    setOpening(false);
    if (!include) {
      setAttachment(null);
      setDiagnosticError("");
    } else {
      void getBackend().then(backend => backend.reportAttachment()).then(text => {
        if (diagnosticGeneration.current === generation) { setAttachment(text); setDiagnosticError(""); }
      }).catch((e: unknown) => {
        if (diagnosticGeneration.current === generation) setDiagnosticError(e instanceof Error ? e.message : String(e));
      });
    }
    return () => { diagnosticGeneration.current = generation + 1; };
  }, [include]);
  const currentError = [error, verificationError && t("Verification failed ({code}).", { code: verificationError })].filter(Boolean).join(" ");
  const body = (
    <section className={styles.dialog} role="dialog" aria-label="Report bug" aria-modal={windowed ? undefined : true}>
      <header className={styles.title} data-window-titlebar={windowed ? "" : undefined}
        onMouseDown={windowed ? startWindowDrag : undefined}>
        Report bug
        {windowed ? null : <button type="button" aria-label="Close report" onClick={onClose}>×</button>}
      </header>
      {receipt ? <ReportSent receipt={receipt} onClose={onClose} /> : <form className={styles.form} onSubmit={event => {
        event.preventDefault();
        if (busy || retryUnavailable || !turnstileToken || (include && attachment === null)) return;
        setBusy(true); setError(""); setReceipt(null);
        const submittedAttachment = include && attachment !== null
          ? formatBugReportAttachment(attachment, email, loadPreferences())
          : "";
        const submission = retry ?? { email, description, attachment: submittedAttachment };
        void submitBugReport({ ...submission, turnstileToken }).then(setReceipt).catch((e: unknown) => {
          if (e instanceof BugReportSubmissionError) {
            if (e.retryReceipt) setRetry({ ...submission, retryReceipt: e.retryReceipt });
            if (e.retryUnavailable) setRetryUnavailable(true);
          }
          setError(e instanceof Error ? e.message : String(e));
        }).finally(() => { setBusy(false); setTurnstileToken(""); setResetCount(count => count + 1); });
      }}>
        <div className={styles.fields}>
          <label className={styles.email}>
            <span>Your email <span className={styles.optional}>(optional)</span></span>
            <input type="email" autoComplete="email" placeholder="you@example.com" maxLength={320} disabled={busy || retry !== null} value={email} onChange={e => setEmail(e.target.value)} />
          </label>
          <label className={styles.description}><span>What happened?</span>
            <textarea required maxLength={30000} rows={7} placeholder="What were you doing, what went wrong, and what did you expect?" disabled={busy || retry !== null} value={description} onChange={e => setDescription(e.target.value)} />
          </label>
          <p className={styles.hint}>What you write here is posted publicly on GitHub. Your email and the log are kept private.</p>
          <div className={styles.attachments}>
            <div className={styles.attachmentControls}>
              <label className={styles.toggle}><input type="checkbox" disabled={busy || retry !== null} checked={include} onChange={e => setInclude(e.target.checked)} /><span>Attach log and system information</span></label>
              <button type="button" className={styles.previewToggle} disabled={!include || attachment === null || opening} onClick={() => {
                if (attachment === null) return;
                const generation = diagnosticGeneration.current;
                setOpening(true);
                setDiagnosticError("");
                const preview = formatBugReportAttachment(attachment, email, loadPreferences());
                void getBackend().then(backend => backend.openReportAttachment(preview))
                  .catch((e: unknown) => {
                    if (diagnosticGeneration.current === generation) setDiagnosticError(e instanceof Error ? e.message : String(e));
                  })
                  .finally(() => { if (diagnosticGeneration.current === generation) setOpening(false); });
              }}>
                {opening ? "Opening…" : "Show log"}
              </button>
            </div>
            <p className={styles.hint}>The log may include library paths and track titles.</p>
          </div>
          <Turnstile key={verificationAttempt} onToken={receiveTurnstileToken} onError={reportTurnstileError} resetCount={resetCount} />
          {diagnosticError ? <p className={styles.error} role="alert">{diagnosticError}</p> : null}
          {currentError ? <p className={styles.error} role="alert">{currentError}</p> : null}
          {verificationError && !busy ? (
            <div className={styles.fallback}>
              <button type="button" onClick={() => {
                setVerificationError("");
                setResetCount(0);
                setVerificationAttempt(n => n + 1);
              }}>{t("Retry verification")}</button>
              {retry ? null : <>
                <button type="button" onClick={() => {
                  void getBackend().then(backend => backend.openUrl(BUG_FORM))
                    .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
                }}>{t("Open GitHub bug form")}</button>
                <p className={styles.hint}>{t("Copy your description into the public form. Your email and log stay here.")}</p>
              </>}
            </div>
          ) : null}
        </div>
        <footer>
          <span className={styles.hint}>Reports are sent to TRIODE. I read every report, but please don’t expect a personal reply.</span>
          <button type="button" onClick={onClose}>Close</button>
          <button className={styles.save} type="submit" disabled={busy || retryUnavailable || !turnstileToken || !description.trim() || (include && attachment === null)}>{busy ? "Sending…" : "Send report"}</button>
        </footer>
      </form>}
    </section>
  );
  return windowed ? body : <div className={styles.backdrop}>{body}</div>;
}

export function ReportWindow() {
  useShowWindowWhenReady();
  return <ReportBug windowed onClose={() => { void getBackend().then(backend => backend.closeWindow()); }} />;
}
