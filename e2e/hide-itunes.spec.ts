/** Preferences › USB Export › Hide iTunes panel takes the iTunes column out of Sync Manager. */
import { expect, test } from "@playwright/test";

test("hides the iTunes column in Sync Manager", async ({ page }) => {
  // The panel, and so the switch, is not on Linux at all.
  await page.addInitScript(() => Object.defineProperty(navigator, "platform", { configurable: true, get: () => "MacIntel" }));
  await page.goto("/");
  const manager = page.getByRole("dialog", { name: "Sync Manager" });
  await page.getByRole("button", { name: "Sync Manager", exact: true }).click();
  await expect(manager.getByRole("region", { name: "iTunes" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(manager).toHaveCount(0);

  await page.getByRole("banner").getByRole("button", { name: "Settings" }).click();
  const prefs = page.getByRole("dialog", { name: "Preferences" });
  await prefs.getByRole("tab", { name: "USB Export", exact: true }).click();
  const hide = prefs.getByRole("switch", { name: "Hide iTunes panel" });
  await expect(hide).not.toBeChecked();
  await hide.check();
  await page.keyboard.press("Escape");

  await page.getByRole("button", { name: "Sync Manager", exact: true }).click();
  await expect(manager.getByRole("region", { name: "Device" })).toBeVisible();
  await expect(manager.getByRole("region", { name: "iTunes" })).toHaveCount(0);
});
