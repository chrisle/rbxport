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

test("Location shows the mapped folder in green, in the list and in the Info panel", async ({ page }) => {
  await page.addInitScript(() => {
    (window as unknown as { __mockPickedFolder: string }).__mockPickedFolder = "/Volumes/New/Music";
    for (const context of ["collection", "playlist"]) {
      localStorage.setItem(`rbl.columns.v2.${context}`, JSON.stringify({ order: ["title", "location"], widths: {} }));
    }
  });
  await page.goto("/?writable=1");
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
  const cell = page.locator('[role="gridcell"][data-col="location"]').nth(3);
  await expect(cell).toContainText("/Users/mock/Music/");
  await expect(page.locator("[data-mapped]")).toHaveCount(0);

  // The list's rows and the panel's record have a folder each in the mock.
  await page.getByRole("banner").getByRole("button", { name: "Settings" }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await dialog.getByRole("tab", { name: "Path Mappings", exact: true }).click();
  for (const source of ["/Users/mock/Music", "/Volumes/MUSIC"]) {
    await dialog.getByRole("button", { name: "Add by path…" }).click();
    const editor = dialog.getByRole("group", { name: "Add mapping" });
    await editor.getByRole("textbox", { name: "Source folder" }).fill(source);
    await editor.getByRole("button", { name: "Choose folder…" }).click();
    await editor.getByRole("button", { name: "Add", exact: true }).click();
  }
  await dialog.getByRole("button", { name: "Save and apply" }).click();
  await expect(dialog.getByRole("group", { name: "Unsaved changes" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  // The mock does not announce a reload, so the list is opened again.
  await page.locator('[role="columnheader"]', { hasText: /^Location$/ }).click();
  await expect(cell).toContainText("/Volumes/New/Music/");
  await expect(cell.locator("[data-mapped]")).toHaveText("/Volumes/New/Music");
  await expect(cell.locator("[data-mapped]")).toHaveCSS("color", "rgb(102, 221, 66)");

  await page.locator('[role="gridcell"][data-col="title"]').nth(3).click();
  await page.waitForFunction(() => "__menu" in window);
  await page.evaluate(() => (window as unknown as { __menu: (id: string) => void }).__menu("info"));
  const panel = page.getByRole("complementary", { name: "Information" });
  await expect(panel.locator("[data-mapped]")).toHaveText("/Volumes/New/Music");
  await expect(panel.locator("[data-mapped]")).toHaveCSS("color", "rgb(102, 221, 66)");
});
