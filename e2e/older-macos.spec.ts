import process from "node:process";
import { expect, test } from "@playwright/test";

const preview = `http://localhost:${(Number(process.env.E2E_PORT) || 1420) + 1}/`;

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem("rbl.preferences", JSON.stringify({ advanced: { protectLibrary: false } }));
    Reflect.deleteProperty(window, "BigInt");
    Reflect.deleteProperty(Array.prototype, "at");
    Reflect.deleteProperty(Object, "hasOwn");
    Reflect.deleteProperty(String.prototype, "replaceAll");
    Reflect.deleteProperty(Crypto.prototype, "randomUUID");
    Reflect.deleteProperty(HTMLDialogElement.prototype, "showModal");
    Reflect.deleteProperty(HTMLDialogElement.prototype, "close");
    Reflect.deleteProperty(HTMLElement.prototype, "inert");
  });
});

test("production bootstrap precedes the app and fallback dialog isolates and restores focus", async ({ page }) => {
  const requests: string[] = [];
  page.on("request", request => { requests.push(request.url()); });
  await page.goto(preview + "?writable=1");
  const row = page.locator('[role="gridcell"][data-col="title"]').nth(3);
  await row.click();
  expect(requests.some(url => url.includes("/assets/resize-observer-"))).toBe(false);
  await page.evaluate(() => document.activeElement?.setAttribute("data-return-focus", ""));
  await page.keyboard.press("Shift+Meta+A");
  const dialog = page.getByRole("dialog", { name: "Analysis Setting" });
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveAttribute("data-modal-fallback", "");
  await expect(page.locator("#root")).toHaveAttribute("aria-hidden", "true");
  await page.evaluate(() => {
    const extra = document.createElement("button");
    extra.id = "later";
    extra.setAttribute("aria-hidden", "false");
    document.body.append(extra);
    extra.focus();
  });
  await expect(page.locator("#later")).toHaveAttribute("aria-hidden", "true");
  await expect(page.locator("#later")).toHaveCSS("pointer-events", "none");
  await expect(dialog.locator(":focus")).toHaveCount(1);
  await dialog.getByRole("button", { name: "Cancel" }).focus();
  await page.keyboard.press("Tab");
  await expect(dialog.locator(":focus")).toHaveCount(1);
  await page.keyboard.press("Shift+Tab");
  await expect(dialog.locator(":focus")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page.locator("#later")).toHaveAttribute("aria-hidden", "false");
  await expect(page.locator("[data-return-focus]")).toBeFocused();
  await expect(page.locator("[data-modal-blocked]")).toHaveCount(0);
});

test("the beat count stays left of the animated playhead", async ({ page }) => {
  await page.goto(preview);
  await page.locator('[role="gridcell"][data-col="title"]').nth(3).dblclick();
  const bars = page.getByTestId("player-bars");
  await expect(bars).toContainText("Bars");
  await expect.poll(() => bars.evaluate(label => {
    const parent = label.parentElement!.getBoundingClientRect();
    return Math.abs(label.getBoundingClientRect().right - (parent.left + parent.width / 2));
  })).toBeLessThan(2);
});

test("a failed application import paints a localized startup error", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("rbl.preferences", JSON.stringify({ view: { locale: "de" } })));
  await page.route("**/assets/application-*.js", route => route.abort());
  await page.goto(preview + "#preferences/analysis");
  const catalog = await page.request.get(preview + "locales/de.json");
  const messages = await catalog.json() as Record<string, string>;
  await expect(page.getByRole("alert")).toHaveText(messages["An error occurred. Please try later."]!);
});

test("independent pane breakpoints follow visibility and resizing", async ({ page }) => {
  await page.addInitScript(() => { Reflect.deleteProperty(window, "ResizeObserver"); });
  const observer = page.waitForResponse(/\/assets\/resize-observer-.*\.js$/);
  await page.goto(preview);
  expect((await observer).ok()).toBe(true);
  const pane = page.locator('[data-browser-side="main"][data-browser-pane="list"]');
  // The initial library load replaces the empty pane. Resize the populated list.
  await expect(pane.locator('[role="gridcell"][data-col="title"]').nth(3)).toBeVisible();
  await pane.evaluate(el => { el.style.display = "none"; el.style.width = "268px"; });
  await expect(pane).toBeHidden();
  await pane.evaluate(el => { el.style.display = ""; });
  await expect(pane).toHaveAttribute("data-narrow", "");
  await pane.evaluate(el => { el.style.width = "300px"; });
  await expect(pane).not.toHaveAttribute("data-narrow", "");
  await expect(pane).toHaveAttribute("data-compact", "");
  await pane.evaluate(el => { el.style.width = "480px"; });
  await expect(pane).not.toHaveAttribute("data-compact", "");
});

test("log copy without the async clipboard stays in the user gesture", async ({ page }) => {
  await page.addInitScript(() => {
    Reflect.deleteProperty(Navigator.prototype, "clipboard");
    document.execCommand = (command) => {
      if (command !== "copy" || !(document.activeElement instanceof HTMLTextAreaElement)) return false;
      document.body.dataset.copied = document.activeElement.value;
      return true;
    };
  });
  await page.goto(preview + "#log");
  await page.getByRole("button", { name: "Copy" }).click();
  await expect(page.locator("body")).toHaveAttribute("data-copied", /logging to the browser preview/);
  await expect(page.locator("textarea")).toHaveCount(0);
});

test("numeric My Tags work in Intelligent Playlists without BigInt", async ({ page }) => {
  await page.goto(preview + "?writable=1");
  await page.getByRole("tree").first().getByRole("treeitem").filter({ hasText: "CURRENT" }).first().click({ button: "right" });
  await page.getByRole("menuitem", { name: "Create New Intelligent Playlist" }).click();
  const dialog = page.getByRole("dialog", { name: "Create New Intelligent Playlist" });
  await dialog.getByLabel("Property", { exact: true }).selectOption("myTag");
  const value = dialog.getByLabel("Value", { exact: true });
  await value.selectOption({ label: "Peak" });
  await expect(value).toHaveValue("4294967295");
  await value.selectOption({ label: "Warm-up" });
  await expect(value).toHaveValue("102");
  await expect(page.locator("[data-startup-failure]")).toHaveCount(0);
});
