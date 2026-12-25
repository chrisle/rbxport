import { hasFlexGap, installRuntime } from "./compat/runtime";
import { startupFailure } from "./compat/startupFailure";

async function start() {
  installRuntime();
  if (!hasFlexGap()) document.documentElement.dataset.noFlexGap = "";
  const { ready } = await import("./application");
  await ready;
}

void start().catch(startupFailure);
