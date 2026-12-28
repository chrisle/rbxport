/** The macOS permissions the first launch asks for, before anything needs one. */
import { expect, test } from "@playwright/test";

const title = "Allow access on this Mac";

test("the first launch asks once, before the question about a missing library", async ({ page }) => {
  await page.goto("/?permissions&nolibrary");
  const dialog = page.getByRole("dialog", { name: title });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("listitem")).toHaveCount(3);
  await expect(page.getByRole("dialog", { name: "No rekordbox Library" })).toHaveCount(0);

  // Every one is allowed, so the window closes by itself.
  await dialog.getByRole("button", { name: "Allow Access" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("dialog", { name: "No rekordbox Library" })).toBeVisible();

  await page.reload();
  await expect(page.getByRole("dialog", { name: "No rekordbox Library" })).toBeVisible();
  await expect(page.getByRole("dialog", { name: title })).toHaveCount(0);
});

test("LINK does not join by itself until access has been asked for", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("rbl.preferences", JSON.stringify({ djSystem: { autoJoinLink: true } })));
  await page.goto("/?permissions&link=detected");
  const dialog = page.getByRole("dialog", { name: title });
  await expect(dialog).toBeVisible();
  const link = page.getByTestId("link-button");
  await expect(page.locator('[role="row"] [data-col="title"]').first()).toBeVisible();
  await expect(link).toHaveAttribute("aria-pressed", "false");
  await dialog.getByRole("button", { name: "Allow Access" }).click();
  await expect(link).toHaveAttribute("aria-pressed", "true");
});

test("a refusal says where to change it", async ({ page }) => {
  await page.goto("/?permissions=denied");
  const dialog = page.getByRole("dialog", { name: title });
  await dialog.getByRole("button", { name: "Allow Access" }).click();
  const network = dialog.getByRole("listitem").filter({ hasText: "Local network" });
  await expect(network).toContainText("Not allowed");
  await expect(network.getByRole("button", { name: "Open System Settings" })).toBeVisible();
  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(dialog).toHaveCount(0);
});

test("a computer with nothing to ask shows no window", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator('[role="row"] [data-col="title"]').first()).toBeVisible();
  await expect(page.getByRole("dialog", { name: title })).toHaveCount(0);
});
