/** Preferences › Path Mappings: a missing folder is located, saved and cleared in a few clicks. */
import { expect, test } from "@playwright/test";

test("locates a missing folder from its own pane and saves the mapping", async ({ page }) => {
  await page.addInitScript(() => {
    (window as unknown as { __mockPickedFolder: string }).__mockPickedFolder = "/Users/mock/Imported";
  });
  await page.goto("/?writable=1");
  await page.getByRole("banner").getByRole("button", { name: "Settings" }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await dialog.getByRole("tab", { name: "Advanced", exact: true }).click();
  await expect(dialog.getByRole("heading", { name: "Path mappings" })).toHaveCount(0);

  await dialog.getByRole("tab", { name: "Path Mappings", exact: true }).click();
  const missing = dialog.getByRole("list", { name: "Missing folders" });
  const row = missing.getByRole("listitem").filter({ hasText: "E:/Music" });
  await expect(row).toContainText("4 tracks missing");

  // Every row's button is in one column, on its row's one line.
  const buttons = await missing.getByRole("button", { name: "Locate…" }).all();
  const boxes = await Promise.all(buttons.map((button) => button.boundingBox()));
  expect(new Set(boxes.map((box) => Math.round(box?.x ?? -1))).size).toBe(1);

  await row.getByRole("button", { name: "Locate…" }).click();
  await expect(dialog.getByRole("list", { name: "Path mappings" })).toContainText("/Users/mock/Imported");
  await expect(dialog.getByRole("group", { name: "Unsaved changes" })).toContainText("after saving");
  await dialog.getByRole("button", { name: "Save and apply" }).click();
  await expect(dialog.getByRole("group", { name: "Unsaved changes" })).toHaveCount(0);
  await expect(row).toHaveCount(0);
  await expect(dialog.getByRole("button", { name: "Write mapped paths to library…" })).toBeEnabled();
});
