import { expect, test } from "@playwright/test";

test("the search fields show a Clear button only while they hold text, and it clears and refocuses", async ({ page }) => {
  await page.goto("/");
  for (const field of [page.getByRole("search").first(), page.getByRole("search").last()]) {
    const input = field.getByRole("searchbox");
    const clear = field.getByRole("button", { name: "Clear search" });
    await expect(clear).toHaveCount(0);
    await input.fill("abc");
    await expect(clear).toBeVisible();
    const box = (await field.boundingBox())!;
    const x = (await clear.boundingBox())!;
    expect(x.x).toBeGreaterThanOrEqual(box.x);
    expect(x.x + x.width).toBeLessThanOrEqual(box.x + box.width + 0.5);
    await clear.click();
    await expect(input).toHaveValue("");
    await expect(input).toBeFocused();
    await expect(clear).toHaveCount(0);
  }
});
