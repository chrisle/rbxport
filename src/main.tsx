import { hasFlexGap, installRuntime } from "./compat/runtime";
import { startupFailure } from "./compat/startupFailure";

async function start() {
  installRuntime();
  if (!hasFlexGap()) document.documentElement.dataset.noFlexGap = "";
  // Some older WebKit views lack the observer used by the virtual list and
  // waveform canvases. Install it before any component or vendor code runs.
  if (typeof window.ResizeObserver !== "function") {
    const { ResizeObserver } = await import("@juggle/resize-observer");
    window.ResizeObserver = ResizeObserver;
  }
  const { ready } = await import("./application");
  await ready;
}

void start().catch(startupFailure);
