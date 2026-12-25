// React and the catalog provider may themselves have failed to load. Paint
// immediately, then use the same local catalog as useTranslation if available.
export function startupFailure(error: unknown) {
  // Multiple failed refs in a single commit can report the same error.
  if (document.querySelector("[data-startup-failure]")) return;
  const message = "An error occurred. Please try later.";
  const alert = document.createElement("p");
  alert.dataset.startupFailure = "";
  alert.setAttribute("role", "alert");
  alert.style.cssText = "position:fixed;top:0;left:0;right:0;padding:16px;background:#111;color:white;z-index:2147483647";
  alert.textContent = message;
  document.body.append(alert);
  console.error("Startup failed", error);
  if ("__TAURI_INTERNALS__" in window) {
    void import("../ipc/invoke").then(({ tauriInvoke }) => tauriInvoke())
      .then(invoke => Promise.all([
        invoke("show_window"),
        invoke("log_status_message", { failed: true, text: `Startup failed: ${String(error)}` }),
      ]))
      .catch(() => {});
  }
  void Promise.resolve().then(async () => {
    const preferences = JSON.parse(localStorage.getItem("rbl.preferences") ?? "{}") as { view?: { locale?: string } };
    const locale = preferences.view?.locale;
    if (!locale || locale === "en" || !/^[a-z]{2}(-[A-Z]{2})?$/.test(locale)) return;
    const response = await fetch(new URL(`locales/${locale}.json`, document.baseURI));
    const catalog = await response.json() as Record<string, string>;
    alert.textContent = catalog[message] ?? message;
  }).catch(() => {});
}
