// A dedicated Worker; rbxport.com itself is static Cloudflare Pages content.
const REPORT_URL = "https://report.rbxport.com/";

export interface BugReportSubmission {
  email: string;
  description: string;
  attachment: string;
  turnstileToken: string;
  retryReceipt?: string;
}

export class BugReportSubmissionError extends Error {
  readonly retryReceipt: string | undefined;
  readonly retryUnavailable: boolean;

  constructor(message: string, retryReceipt?: string, retryUnavailable = false) {
    super(message);
    this.retryReceipt = retryReceipt;
    this.retryUnavailable = retryUnavailable;
  }
}

export interface BugReportReceipt {
  key: string;
  /** The report's public issue page; absent from report services that predate it. */
  url?: string;
  attachmentAdded: boolean;
}

/** Only an issue on the app's own repository is shown to the reporter or opened. */
const ISSUE_URL = /^https:\/\/github\.com\/chrisle\/rbxport\/issues\/[1-9]\d*$/;

/**
 * The report service rejected attachments of 2,000,000 bytes and more, and
 * accepted 1,999,872 bytes, when probed on 2026-12-04. That limit is observed,
 * not documented; the service source is not in this repository. The app stays
 * well under it.
 */
export const MAX_ATTACHMENT_BYTES = 1_900_000;

const LOG_HEADING = "Application log (latest file)\n";

/** Keep the newest `maxBytes` of `text` (UTF-8), starting on a whole line when one is near. */
function newestBytes(text: string, maxBytes: number): { kept: string; omittedBytes: number } {
  const bytes = new TextEncoder().encode(text);
  let start = Math.max(0, bytes.length - Math.max(0, maxBytes));
  while (start < bytes.length && (bytes[start]! & 0xc0) === 0x80) start++;
  const newline = bytes.indexOf(0x0a, start);
  if (start > 0 && newline !== -1 && newline - start < 1024) start = newline + 1;
  return { kept: new TextDecoder().decode(bytes.subarray(start)), omittedBytes: start };
}

/** Add the reporter-provided identity and current, sanitised app settings. A log too large for the report service is cut to its newest part, with a marker. */
export function formatBugReportAttachment(base: string, email: string, preferences: object): string {
  const details = JSON.stringify({
    email: email.trim() || null,
    preferences,
  }, null, 2);
  const prefix = `Report details\n${details}\n\n`;
  const byteLength = (text: string) => new TextEncoder().encode(text).length;
  if (byteLength(prefix) + byteLength(base) <= MAX_ATTACHMENT_BYTES) return prefix + base;

  const headingEnd = base.indexOf(LOG_HEADING);
  const head = headingEnd === -1 ? "" : base.slice(0, headingEnd + LOG_HEADING.length);
  const log = base.slice(head.length);
  const marker = (omitted: number) => `[... ${omitted.toLocaleString("en-US")} bytes of older log omitted to fit the report size limit ...]\n`;
  const room = MAX_ATTACHMENT_BYTES - byteLength(prefix) - byteLength(head) - byteLength(marker(byteLength(log)));
  const { kept, omittedBytes } = newestBytes(log, room);
  return prefix + head + marker(omittedBytes) + kept;
}

function isReceipt(value: unknown): value is BugReportReceipt {
  return Boolean(value) && typeof value === "object" &&
    typeof (value as { key?: unknown }).key === "string" &&
    typeof (value as { attachmentAdded?: unknown }).attachmentAdded === "boolean";
}

/** The receipt as the app uses it: an issue URL it does not recognise is dropped. */
export function readReceipt(value: unknown): BugReportReceipt | null {
  if (!isReceipt(value)) return null;
  const url = (value as { url?: unknown }).url;
  return {
    key: value.key,
    attachmentAdded: value.attachmentAdded,
    ...(typeof url === "string" && ISSUE_URL.test(url) ? { url } : {}),
  };
}

/**
 * Send a report. The email travels in its own field, whether or not the log is
 * attached: the report service keeps it in the report's private archive and
 * never puts it on the public issue, which gets only the description.
 */
export async function submitBugReport(submission: BugReportSubmission): Promise<BugReportReceipt> {
  const response = await fetch(REPORT_URL, {
    method: submission.retryReceipt ? "PATCH" : "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ ...submission, email: submission.email.trim() }),
  });
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const message = body && typeof body === "object" && "error" in body && typeof body.error === "string"
      ? body.error : "The report could not be submitted. Please try again later.";
    const retryReceipt = response.status === 502 && body && typeof body === "object" &&
      "retryReceipt" in body && typeof body.retryReceipt === "string" &&
      body.retryReceipt.length <= 512 && /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{43}$/.test(body.retryReceipt)
      ? body.retryReceipt : undefined;
    const retryUnavailable = Boolean(submission.retryReceipt) && (response.status === 405 || response.status === 409);
    throw new BugReportSubmissionError(message, retryReceipt, retryUnavailable);
  }
  const receipt = readReceipt(body);
  if (!receipt) {
    throw new Error("The report service returned an invalid response.");
  }
  return receipt;
}
