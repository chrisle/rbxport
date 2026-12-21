/**
 * The Playlist Palette's row: between the player and the browser, its four
 * playlists over the list and its controls over the tree, as the user's
 * rekordbox 7.2.11 draws it and its manual (p. 55-57) describes it.
 */
import { expect, test, type Page } from "@playwright/test";

test.use({ viewport: { width: 1800, height: 1130 } });

const toggle = (page: Page) => page.getByRole("button", { name: "Playlist Palette", exact: true });
const row = (page: Page) => page.getByRole("region", { name: "Playlist Palette", exact: true });
const slot = (page: Page, n: number) => row(page).getByRole("region", { name: `Palette ${n}`, exact: true });
const bar = (page: Page) => page.getByRole("toolbar", { name: "Playlist Palette controls" });
const playlist = (page: Page, i: number) => page.getByRole("navigation", { name: "Library" }).first().locator('[data-kind="playlist"]').nth(i);

async function nameOf(page: Page, i: number): Promise<string> {
  return (await playlist(page, i).getByRole("treeitem").or(playlist(page, i)).first().innerText()).split("\n")[0]!.trim();
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
});

test("the button beside the search shows and hides a row between the player and the browser", async ({ page }) => {
  const head = await page.getByRole("search").last().boundingBox();
  const at = await toggle(page).boundingBox();
  expect((at?.y ?? 0) + (at?.height ?? 0) / 2).toBeCloseTo((head?.y ?? 0) + (head?.height ?? 0) / 2, 0);

  const body = await page.getByTestId("body").boundingBox();
  const before = await page.getByRole("grid").first().boundingBox();
  await toggle(page).click();
  const box = await row(page).boundingBox();
  const after = await page.getByRole("grid").first().boundingBox();
  const tree = await page.getByRole("navigation", { name: "Library" }).boundingBox();
  const controls = await bar(page).boundingBox();
  expect(box?.y).toBeCloseTo(body?.y ?? -1, 0);
  expect((after?.y ?? 0) - (before?.y ?? 0)).toBeCloseTo(box?.height ?? 0, 0);
  expect(box?.x).toBeCloseTo(after?.x ?? 0, 0);
  expect(box?.width).toBeCloseTo(after?.width ?? 0, 0);
  expect(controls?.x).toBeCloseTo(tree?.x ?? 0, 0);
  expect(controls?.width).toBeCloseTo(tree?.width ?? 0, 0);
  expect((tree?.y ?? 0) - (controls?.y ?? 0)).toBeCloseTo(22, 0);
  for (const n of [1, 2, 3, 4]) await expect(slot(page, n)).toContainText("blank list");

  await toggle(page).click();
  await expect(row(page)).toBeHidden();
  expect(await page.getByRole("grid").first().boundingBox()).toEqual(before);
});

test("a playlist dragged on is opened by a click, sorted and removed from its menu, and kept", async ({ page }) => {
  await toggle(page).click();
  const name = await nameOf(page, 1);
  await playlist(page, 1).dragTo(slot(page, 2));
  await expect(slot(page, 2)).toContainText(name);

  await playlist(page, 0).click();
  await slot(page, 2).getByRole("button", { name }).click();
  await expect(page.getByTestId("browser-title").first()).toContainText(name);
  await expect(playlist(page, 1)).toHaveAttribute("data-selected", "true");

  // Each bank holds its own four.
  await bar(page).getByRole("button", { name: "Palette bank 2" }).click();
  await expect(slot(page, 2)).toContainText("blank list");
  await bar(page).getByRole("button", { name: "Palette bank 1" }).click();

  await page.reload();
  await expect(slot(page, 2)).toContainText(name);

  await bar(page).getByRole("button", { name: "Show the palette's tracks" }).click();
  const titles = slot(page, 2).locator('[data-col="title"]');
  await expect(titles.first()).toBeVisible();
  await slot(page, 2).getByRole("button", { name: "Palette 2: Menu" }).click();
  await page.getByRole("menuitem", { name: "Sort" }).hover();
  await page.getByRole("menuitem", { name: "Track Title" }).click();
  await expect.poll(async () => {
    const shown = (await titles.allInnerTexts()).map((text) => text.trim().toLowerCase());
    return shown.length > 1 && shown.every((text, i) => i === 0 || shown[i - 1]! <= text);
  }).toBe(true);
  const ascending = await titles.first().innerText();
  await slot(page, 2).getByRole("button", { name: /Sorted ascending/ }).click();
  await expect(titles.first()).not.toHaveText(ascending);

  await slot(page, 2).getByRole("button", { name: "Palette 2: Menu" }).click();
  await page.getByRole("menuitem", { name: "Remove from Palette" }).click();
  await expect(slot(page, 2)).toContainText("blank list");
});

test("the split button moves the sub-browser below and back beside the list, with the palette above both", async ({ page }) => {
  await toggle(page).click();
  const split = bar(page).getByRole("button", { name: "Split the sub-browser horizontally" });
  const sub = page.getByRole("region", { name: "Sub-Browser" });
  const list = page.getByRole("grid").first();
  await split.click();
  await expect(split).toHaveAttribute("aria-pressed", "true");
  const below = await sub.boundingBox();
  const main = await list.boundingBox();
  expect(below?.y).toBeGreaterThanOrEqual((main?.y ?? 0) + (main?.height ?? 0) - 1);
  await split.click();
  await expect(split).toHaveAttribute("aria-pressed", "false");
  const beside = await sub.boundingBox();
  const palette = await row(page).boundingBox();
  expect(beside?.x).toBeGreaterThan(main?.x ?? 0);
  expect(beside?.y).toBeCloseTo((palette?.y ?? 0) + (palette?.height ?? 0), 0);
  const width = beside?.width;
  await toggle(page).click();
  expect((await sub.boundingBox())?.width).toBeCloseTo(width ?? 0, 0);
});

test("TAG puts the Tag List in the row, and takes a track dragged to it", async ({ page }) => {
  // Read-only, as the browser opens, it takes no tracks.
  await page.goto("/?writable=1");
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
  await toggle(page).click();
  await bar(page).getByRole("button", { name: "Tag List" }).click();
  const tag = row(page).getByRole("region", { name: "Tag List" });
  await bar(page).getByRole("button", { name: "Show the palette's tracks" }).click();
  const title = page.getByRole("grid").last().locator('[data-col="title"]').nth(2);
  const text = (await title.innerText()).trim();
  await title.dragTo(tag.getByRole("grid"));
  await expect(tag.locator('[data-col="title"]').filter({ hasText: text })).toHaveCount(1);
  await tag.getByRole("button", { name: "Tag List" }).click();
  await expect(page.getByTestId("browser-title").first()).toContainText("Tag List");
});

test("the line under the palette drags its lists taller, shut and open again, and the height is kept", async ({ page }) => {
  await toggle(page).click();
  const line = row(page).getByRole("separator", { name: "Resize the palette" });
  const height = async () => (await row(page).boundingBox())?.height ?? 0;
  const drag = async (by: number) => {
    const box = await line.boundingBox();
    const x = (box?.x ?? 0) + 200, y = (box?.y ?? 0) + (box?.height ?? 0) / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x, y + by, { steps: 5 });
    await page.mouse.up();
  };
  const names = await height();
  // Down from the names opens the lists at what was dragged.
  await drag(100);
  await expect.poll(height).toBeCloseTo(names + 100, 0);
  await drag(80);
  await expect.poll(height).toBeCloseTo(names + 180, 0);
  const grid = await page.getByRole("grid").last().boundingBox();
  const palette = await row(page).boundingBox();
  expect(grid?.y ?? 0).toBeGreaterThan((palette?.y ?? 0) + (palette?.height ?? 0));

  // However far it is dragged, the track list keeps its room.
  await drag(900);
  const body = await page.getByTestId("body").boundingBox();
  await expect.poll(height).toBeLessThanOrEqual((body?.height ?? 0) - 200);

  await page.waitForTimeout(600);
  const tall = await height();
  await page.reload();
  await expect.poll(height).toBeCloseTo(tall, 0);
  await drag(-900);
  await expect.poll(height).toBeCloseTo(names, 0);
});

test("the stacked divider is wider than the side divider and both match their drag handles", async ({ page }) => {
  const gutter = await page.evaluate(() =>
    Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--s-tree-gutter-w")));
  const gap = await page.evaluate(() =>
    Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--s-horizontal-split-gap")));
  expect(gap).toBeGreaterThan(gutter);
  await toggle(page).click();
  await page.getByRole("toolbar", { name: "Browser panels" }).getByRole("button", { name: "Sub-Browser Window", exact: true }).click();
  const edge = page.getByRole("separator", { name: "Resize the sub-browser", exact: true });
  const nav = page.getByRole("region", { name: "Sub-Browser" }).getByRole("navigation");
  await expect(edge).toBeVisible();
  const side = await edge.boundingBox();
  expect(side?.width).toBeCloseTo(gutter, 1);
  expect((await nav.boundingBox())?.x).toBeCloseTo((side?.x ?? 0) + gutter, 0);
  await bar(page).getByRole("button", { name: "Split the sub-browser horizontally" }).click();
  await expect.poll(async () => (await edge.boundingBox())?.height).toBeCloseTo(gap, 1);
  const below = await edge.boundingBox();
  expect((await nav.boundingBox())?.y).toBeCloseTo((below?.y ?? 0) + gap, 0);
});

test("narrow split panes keep the rail clickable and scrollbars inside their panes", async ({ page }) => {
  const rail = page.getByRole("toolbar", { name: "Browser panels" });
  await toggle(page).click();
  await bar(page).getByRole("button", { name: "Show the palette's tracks" }).click();
  await rail.getByRole("button", { name: "Sub-Browser Window", exact: true }).click();
  const split = page.getByRole("button", { name: "Split the sub-browser horizontally" });
  await expect(split).toHaveCount(1);
  const trees = page.getByRole("navigation", { name: "Library" }).getByRole("tree");
  await expect(trees).toHaveCount(2);
  const lists = page.getByTestId("track-scroll");
  await expect(lists).toHaveCount(2);
  for (const width of [1148, 900, 1100]) {
    if (width === 1100) await rail.getByRole("button", { name: "My Tag", exact: true }).click();
    await page.setViewportSize({ width, height: 1000 });
    await expect.poll(() => rail.evaluate(el => el.getBoundingClientRect().right)).toBeCloseTo(width, 0);
    for (const button of await rail.getByRole("button").all()) {
      await expect(button).toBeInViewport({ ratio: 1 });
      await button.click({ trial: true });
    }
    // A long header used to make the list's scrollbar paint over the next tree.
    await expect.poll(() => lists.evaluateAll(nodes => nodes.every(node =>
      node instanceof HTMLElement && node.offsetWidth > 0 && node.offsetWidth === node.parentElement!.clientWidth,
    ))).toBe(true);
    await expect.poll(() => trees.evaluateAll(nodes => nodes.every(node => {
      const box = node.getBoundingClientRect();
      const nav = node.closest("nav")!.getBoundingClientRect();
      return box.width > 0 && box.height > 0 && Math.abs(box.right - nav.right) <= 1 &&
        box.bottom <= nav.bottom + 1 && getComputedStyle(node).overflowY === "auto";
    }))).toBe(true);
  }
  await page.getByRole("button", { name: "Traffic Light deck", exact: true }).click();
  await expect(page.getByRole("menu", { name: "Traffic Light deck" })).toBeVisible();
});
