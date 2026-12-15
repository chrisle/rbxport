import { expect, test, type Page } from "@playwright/test";

type SearchPage = Window & {
  __menu: (id: string) => void;
  __mockPickedFolder?: string;
  __relocateSearch?: unknown[];
  __relocateHeld?: boolean;
};

async function openPreferences(page: Page) {
  await page.getByRole("banner").getByRole("button", { name: "Settings" }).click();
  const preferences = page.getByRole("dialog", { name: "Preferences" });
  await preferences.getByRole("tab", { name: "Advanced", exact: true }).click();
  return preferences.getByRole("region", { name: "Auto Relocate Search Folders" });
}

async function manager(page: Page) {
  await page.waitForFunction(() => "__menu" in window);
  await page.evaluate(() => (window as unknown as SearchPage).__menu("missing"));
  const dialog = page.getByRole("dialog", { name: "Missing File Manager" });
  await expect(dialog).toContainText("286 Track");
  return dialog;
}

for (const action of ["browser picker", "Auto Relocate", "Relocate", "Delete"] as const) {
  test(`Library Protection enabled while waiting stops the next write from ${action}`, async ({ page }) => {
    await page.goto("/?missing=7&writable=1");
    await page.waitForFunction(() => "__menu" in window);
    await page.evaluate(async mode => {
      const moduleUrl = "/src/ipc/client.ts";
      const { getBackend } = await import(moduleUrl) as typeof import("../src/ipc/client");
      const backend = await getBackend();
      // Simulate the other window saving just before the picker, confirmation
      // or queued progress subscription returns, ahead of the storage event.
      const protect = () => {
        const prefs = JSON.parse(localStorage.getItem("rbl.preferences") ?? "{}");
        localStorage.setItem("rbl.preferences", JSON.stringify({ ...prefs, advanced: { ...prefs.advanced, protectLibrary: true } }));
      };
      if (mode === "browser picker") {
        backend.chooseRelocateFile = () => { protect(); return Promise.resolve("/new/track.mp3"); };
      } else if (mode === "Delete") {
        backend.confirm = () => { protect(); return Promise.resolve(true); };
      } else {
        const subscribe = backend.onRelocateProgress.bind(backend);
        backend.onRelocateProgress = listener => {
          const stop = subscribe(listener);
          return Object.assign(stop, { ready: Promise.resolve(stop.ready).then(protect) });
        };
      }
    }, action);
    if (action === "browser picker") {
      await page.getByRole("treeitem", { name: /All Tracks/ }).click();
      const marker = page.getByRole("img", { name: "File is Missing" }).first();
      await marker.click({ button: "right" });
      await page.getByRole("menuitem", { name: "Relocate", exact: true }).click();
      await expect(page.getByRole("contentinfo")).toContainText("Editing is locked by Library Protection");
      await expect((await manager(page)).getByRole("button", { name: "OK" })).toBeEnabled();
      return;
    }
    const dialog = await manager(page);
    await dialog.getByRole("button", { name: action, exact: true }).click();
    await expect(dialog).toContainText("Editing is locked by Library Protection");
    await expect(dialog.getByRole("button", { name: "OK" })).toBeEnabled();
    // The follow-up search starts only after the first manual link was saved.
    await expect(dialog).toContainText(action === "Relocate" ? "285 Track" : "286 Track");
  });
}

test("custom search roots reach the manager in priority order and survive reset", async ({ page, context }) => {
  await page.goto("/?missing=7&writable=1");
  const prefs = await context.newPage();
  await prefs.goto("/");
  const section = await openPreferences(prefs);
  const list = section.getByRole("combobox");
  const own = section.getByRole("checkbox", { name: "Specified user folders" });
  const music = section.getByRole("checkbox", { name: "Music" });
  const add = section.getByRole("button", { name: "Add", exact: true });
  const del = section.getByRole("button", { name: "Del", exact: true });
  await expect(section.getByRole("checkbox", { checked: true })).toHaveCount(3);
  await expect(list).toBeDisabled();
  await expect(add).toBeDisabled();
  await expect(del).toBeDisabled();
  await own.check();
  await music.uncheck();
  for (const folder of ["/First", "/New; Drive", "/First"]) {
    await prefs.evaluate(path => { (window as unknown as SearchPage).__mockPickedFolder = path; }, folder);
    await add.click();
    await expect(list).toHaveValue(folder);
  }
  await expect(list.locator("option")).toHaveText(["/New; Drive", "/First"]);
  const dialog = await manager(page);
  await dialog.getByRole("button", { name: "Auto Relocate" }).click();
  await expect.poll(() => page.evaluate(() => (window as unknown as SearchPage).__relocateSearch)).toEqual([
    { folders: ["/New; Drive", "/First"], music: false, video: true, desktop: true },
  ]);
  await prefs.reload();
  await openPreferences(prefs);
  await expect(list).toHaveValue("/New; Drive");
  await del.click();
  await expect(list).toHaveValue("/First");
  await prefs.getByRole("button", { name: "Reset to defaults" }).click();
  await expect(own).not.toBeChecked();
  await expect(music).toBeChecked();
  await expect(list).toBeDisabled();
  await expect(list).toHaveValue("/First");
});

for (const mode of ["Auto Relocate", "Relocate"]) {
  test(`${mode} can stop after one match and a second search runs independently`, async ({ page }) => {
    await page.goto("/?missing=7&writable=1");
    const dialog = await manager(page);
    await page.evaluate(() => { (window as unknown as SearchPage).__relocateHeld = true; });
    await dialog.getByRole("button", { name: mode, exact: true }).click();
    const progress = page.getByRole("dialog", { name: "Searching..." });
    await expect(progress).toBeVisible({ timeout: 15000 });
    await expect(progress.getByRole("progressbar")).toBeVisible();
    await expect(progress).toContainText("/Users/mock/Music");
    const auto = mode === "Auto Relocate";
    if (auto) await progress.getByRole("button", { name: "Cancel" }).click();
    else await page.keyboard.press("Escape");
    await expect(progress).toHaveCount(0);
    const remaining = auto ? 285 : 284;
    await expect(dialog).toContainText(`${remaining} Track`);
    const message = `Search cancelled. 1 relocated, ${remaining} not searched.`;
    if (auto) await expect(dialog).toContainText(message);
    else expect(await page.evaluate(() => (window as unknown as { __told: string[] }).__told)).toEqual([`Missing File Manager: ${message}`]);
    await page.evaluate(() => { (window as unknown as SearchPage).__relocateHeld = false; });
    await dialog.getByRole("row").nth(1).click();
    await dialog.getByRole("button", { name: "Auto Relocate" }).click();
    await expect(dialog).toContainText(`${remaining - 1} Track`);
    await expect(progress).toHaveCount(0);
  });
}

test("a browser search owns its cancel action and blocks a second manager until it finishes", async ({ page }) => {
  await page.goto("/?missing=7&writable=1");
  await page.getByRole("treeitem", { name: /All Tracks/ }).click();
  await page.evaluate(() => { (window as unknown as SearchPage).__relocateHeld = true; });
  const rows = page.getByRole("row").filter({ has: page.locator('[data-col="title"]') });
  await rows.nth(1).locator('[data-col="title"]').click({ button: "right" });
  await page.getByRole("menu", { name: "Track" }).getByRole("menuitem", { name: "Auto Relocate" }).click();
  const progress = page.getByRole("dialog", { name: "Searching..." });
  await expect(progress).toBeVisible({ timeout: 15000 });
  await page.evaluate(() => (window as unknown as SearchPage).__menu("missing"));
  await expect(page.getByRole("dialog", { name: "Missing File Manager" })).toHaveCount(0);
  await progress.getByRole("button", { name: "Cancel" }).click();
  await expect(progress).toHaveCount(0);
  await expect(page.getByRole("contentinfo")).toContainText("Search cancelled.");
  await expect(rows.nth(1).getByRole("img", { name: "File is Missing" })).toHaveCount(0);
});
