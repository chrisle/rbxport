/** Two animation frames leave a paint opportunity after React commits.
 * Native elapsed time includes process/webview startup and IPC delivery;
 * this is a paint proxy, not a measurement of the display compositor.
 */
const reported = new Set<string>();

/** How long after the shell paints the first rows may take before a stall is
 * reported. The usual start paints them in under a second. */
export const FIRST_ROWS_STALL_MS = 5000;

/** What the first-rows milestone is waiting on. Fixed names only: they are
 * logged by the backend and must never carry track or path data (#486). */
export type FirstRowsGate = "table-not-mounted" | "no-handler" | "loading" | "empty" | "stale" | "ready";

let gate: FirstRowsGate = "table-not-mounted";
export function setFirstRowsGate(next: FirstRowsGate): void { gate = next; }
export function firstRowsGate(): FirstRowsGate { return gate; }

type Sender = (phase: string, detail?: string) => void;
const tauriSender: Sender = (phase, detail) => {
  if (!("__TAURI_INTERNALS__" in window)) return;
  void import("@tauri-apps/api/core")
    .then(({ invoke }) => invoke("startup_milestone", { phase, detail }))
    .catch(() => { /* Diagnostics must never affect startup. */ });
};
let send: Sender = tauriSender;
/** Replaces how milestones leave the page; for tests. */
export function setStartupSender(next: Sender): void { send = next; }

/** Once the shell is up, names the gate still holding the first rows back if
 * they have not painted within [`FIRST_ROWS_STALL_MS`]. */
function watchFirstRows(): void {
  setTimeout(() => {
    if (reported.has("first-rows-painted")) return;
    send("first-rows-stalled", gate);
  }, FIRST_ROWS_STALL_MS);
}

export function reportStartupPaint(phase: "shell-painted" | "first-rows-painted"): void {
  if (reported.has(phase)) return;
  reported.add(phase);
  if (phase === "shell-painted") watchFirstRows();
  requestAnimationFrame(() => requestAnimationFrame(() => {
    performance.mark(`startup:${phase}`);
    send(phase);
  }));
}
