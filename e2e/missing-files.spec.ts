import { expect, test, type Page } from "@playwright/test";

/**
 * Missing files, as rekordbox 7.2.14 shows them [OBS Winrig chris-win11
 * 2026-10-08, issue #201]: an orange [!] in the Attribute column, a short
 * "File is Missing" menu, and File › Display All Missing Files opening the
 * Missing File Manager. `?missing=7` takes the files of rows 2, 9, 16, …
 */

async function open(page: Page, query = "?missing=7&writable=1") {
  await page.goto(`/${query}`);
  await page.getByRole("treeitem", { name: /All Tracks/ }).click();
  await expect(page.getByTestId("browser-title")).toContainText("All Tracks");
}

/** Shows the Attribute column, where the [!] is drawn. */
async function showAttribute(page: Page) {
  await page.getByRole("columnheader", { name: "Track Title" }).click({ button: "right" });
  await page.getByRole("menu", { name: "Columns" }).getByRole("menuitemcheckbox", { name: "Attribute" }).click();
  await page.keyboard.press("Escape");
}

/** The mock's track at `index`, in the Collection's default order. */
const rowOf = (page: Page, index: number) => page.getByRole("row").filter({ has: page.locator('[data-col="title"]') }).nth(index);

test("a missing track's menu is rekordbox's short one under its heading", async ({ page }) => {
  await open(page);
  // The second row is missing; the first is not.
  await rowOf(page, 1).locator('[data-col="title"]').click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Track" });
  await expect(menu).toBeVisible();
  await expect(menu).toContainText("File is Missing");
  await expect(menu.getByRole("menuitem")).toHaveText(["Auto Relocate", "Relocate", "Remove from Collection"]);
  await page.keyboard.press("Escape");

  await rowOf(page, 0).locator('[data-col="title"]').click({ button: "right" });
  await expect(menu).not.toContainText("File is Missing");
  await expect(menu.getByRole("menuitem", { name: "Analyze Track" })).toBeVisible();
});

test("a missing track's menu cannot write while rekordbox holds the library", async ({ page }) => {
  await open(page, "?missing=7");
  await rowOf(page, 1).locator('[data-col="title"]').click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Track" });
  for (const name of ["Auto Relocate", "Relocate", "Remove from Collection"]) {
    await expect(menu.getByRole("menuitem", { name, exact: true })).toBeDisabled();
  }
});

test("Relocate from the menu clears the track's [!]", async ({ page }) => {
  await open(page);
  await showAttribute(page);
  const row = rowOf(page, 1);
  await expect(rowOf(page, 0).getByRole("img", { name: "File is Missing" })).toHaveCount(0);
  await expect(row.getByRole("img", { name: "File is Missing" })).toHaveCount(1);
  await row.locator('[data-col="title"]').click({ button: "right" });
  await page.getByRole("menu", { name: "Track" }).getByRole("menuitem", { name: "Relocate", exact: true }).click();
  await expect(row.getByRole("img", { name: "File is Missing" })).toHaveCount(0);
});

test("Auto Relocate shows Searching... and analysis asked for meanwhile waits for it (#286)", async ({ page }) => {
  await open(page);
  await page.evaluate(() => { (window as unknown as { __relocateHeld: boolean }).__relocateHeld = true; });
  const status = page.getByRole("contentinfo");
  await rowOf(page, 1).locator('[data-col="title"]').click({ button: "right" });
  await page.getByRole("menu", { name: "Track" }).getByRole("menuitem", { name: "Auto Relocate" }).click();
  // [OBS rekordbox 7.2.19 static] rekordbox's own word for the search.
  const search = status.locator("[data-state='running']");
  await expect(search).toHaveText("Searching...");
  // The delayed search window owns Cancel. The status bar has no separate Stop.
  await expect(search.getByRole("button")).toHaveCount(0);

  await rowOf(page, 0).locator('[data-col="title"]').click();
  await page.keyboard.press("Shift+Meta+A");
  const dialog = page.getByRole("dialog", { name: "Analysis Setting" });
  await dialog.getByRole("button", { name: "OK", exact: true }).click();
  await expect(status).toContainText("Analyzing 1 trackQueued");
  await expect(status.getByRole("progressbar", { name: "Analysis progress" })).toHaveCount(0);

  await page.evaluate(() => { (window as unknown as { __releaseRelocate: () => void }).__releaseRelocate(); });
  await expect(search).toHaveCount(0);
  await expect(status).toContainText(/relocated/);
  await expect(status).not.toContainText("Queued");
  await expect(status.getByRole("button", { name: "Stop" })).toHaveCount(0, { timeout: 15_000 });
});

/** File › Display All Missing Files. */
async function openManager(page: Page) {
  await page.waitForFunction(() => "__menu" in window);
  await page.evaluate(() => (window as unknown as { __menu: (id: string) => void }).__menu("missing"));
  const manager = page.getByRole("dialog", { name: "Missing File Manager" });
  await expect(manager).toBeVisible();
  return manager;
}

test("Auto Relocate searches Music, Movies and Desktop by default", async ({ page }) => {
  await open(page);
  // [OBS rekordbox 7.2.19 static, DetailAutoRelocate] Music, Movies and
  // Desktop start ticked and Specified user folders does not.
  const manager = await openManager(page);
  await manager.getByRole("button", { name: "Auto Relocate" }).click();
  await expect(manager).toContainText("143 Track");
  const searched = await page.evaluate(() => (window as unknown as { __relocateSearch: unknown[] }).__relocateSearch);
  expect(searched).toEqual([{ folders: [], music: true, video: true, desktop: true }]);
});

test("Relocate over several tracks asks for the first file, then finds the rest from its location", async ({ page }) => {
  await open(page, "?missing=2&writable=1");
  await showAttribute(page);
  // Rows 1 and 3 are missing; select rows 0 to 3.
  await rowOf(page, 0).locator('[data-col="title"]').click();
  await rowOf(page, 3).locator('[data-col="title"]').click({ modifiers: ["Shift"] });
  await rowOf(page, 1).locator('[data-col="title"]').click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Track" });
  await expect(menu.getByRole("menuitem", { name: "Analyze Track" })).toBeVisible();
  await expect(menu.getByRole("menuitem", { name: "Relocate" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  // The native Track menu can still relocate the missing part of a mixed selection.
  await expect.poll(() => page.evaluate(() => (window as unknown as { __menuEnabled: Record<string, boolean> }).__menuEnabled.relocate)).toBe(true);
  await page.evaluate(() => (window as unknown as { __menu: (item: string) => void }).__menu("relocate"));
  // One chooser, for the first missing track, titled with its file name.
  await expect.poll(() => page.evaluate(() => (window as unknown as { __told?: string[] }).__told ?? [])).toHaveLength(1);
  const asked = await page.evaluate(() => {
    const w = window as unknown as { __relocateChooser: string[]; __confirmed: string[]; __confirmTitles: (string | null)[]; __confirmLabels: (string | null)[]; __told: string[]; __relocatedBy: string[] };
    return { chooser: w.__relocateChooser, confirmed: w.__confirmed, titles: w.__confirmTitles, labels: w.__confirmLabels, told: w.__told, by: w.__relocatedBy };
  });
  expect(asked.chooser).toHaveLength(1);
  expect(asked.chooser[0]).toMatch(/^Choose a new fullpath for : \d+\.mp3 \| $/);
  expect(asked.confirmed).toHaveLength(1);
  expect(asked.confirmed[0]).toMatch(/^Would you like RBXport to find other missing file using the location of this track \?\n./);
  expect(asked.titles).toEqual(["Missing File Manager"]);
  expect(asked.labels).toEqual(["Yes/No"]);
  expect(asked.told).toEqual(["Missing File Manager: RBXport found 1 files."]);
  expect(asked.by).toHaveLength(1);
  // Both [!] are gone.
  for (const at of [1, 3]) await expect(rowOf(page, at).getByRole("img", { name: "File is Missing" })).toHaveCount(0);
});

test("the manager's Relocate over every row reaches every missing track past the first page", async ({ page }) => {
  // 286 missing, three pages of the list. Each relocate saves, and the list
  // is scanned again without the track, so the run must not page through it
  // as it goes.
  await open(page);
  const manager = await openManager(page);
  await expect(manager).toContainText("286 Track");
  await manager.getByRole("button", { name: "Relocate", exact: true }).click();
  await expect(manager.locator("[aria-live=polite]")).toHaveText("0 Track");
  const told = await page.evaluate(() => (window as unknown as { __told: string[] }).__told);
  expect(told).toEqual(["Missing File Manager: RBXport found 285 files."]);
});

test("the manager's Relocate by hand, track by track, reaches every missing track past the first page", async ({ page }) => {
  test.setTimeout(60_000);
  await open(page);
  const manager = await openManager(page);
  await expect(manager).toContainText("286 Track");
  // No to every "find the others?": a chooser for each of the 286.
  await page.evaluate(() => { (window as unknown as { __confirmAnswer: boolean }).__confirmAnswer = false; });
  await manager.getByRole("button", { name: "Relocate", exact: true }).click();
  await expect(manager.locator("[aria-live=polite]")).toHaveText("0 Track");
  const chosen = await page.evaluate(() => (window as unknown as { __relocateChooser: string[] }).__relocateChooser.length);
  expect(chosen).toBe(286);
});

test("a missing track does not load:the deck keeps its track and the status bar says why", async ({ page }) => {
  // Read-only, so a double-click loads rather than edits.
  await open(page, "?missing=7");
  await rowOf(page, 0).locator('[data-col="title"]').dblclick();
  const title = page.getByTestId("player-title").first();
  const loaded = await rowOf(page, 0).locator('[data-col="title"]').innerText();
  await expect(title).toHaveText(loaded);
  await rowOf(page, 1).locator('[data-col="title"]').dblclick();
  await expect(page.getByRole("alert")).toHaveText("Load error. The file could not be found.");
  await expect(title).toHaveText(loaded);
});

test("a cached missing row loads after its audio file returns at the same path (#644)", async ({ page }) => {
  await open(page, "?missing=7");
  await showAttribute(page);
  await rowOf(page, 0).locator('[data-col="title"]').dblclick();
  const title = page.getByTestId("player-title").first();
  const recovered = rowOf(page, 1);
  const recoveredTitle = await recovered.locator('[data-col="title"]').innerText();
  await recovered.locator('[data-col="title"]').click();
  await expect(recovered.getByRole("img", { name: "File is Missing" })).toHaveCount(1);

  // This changes the mock's file status without refetching the browser row.
  await page.evaluate(() => {
    (window as unknown as { __setFileMissing: (id: string, missing: boolean) => void })
      .__setFileMissing("100001", false);
  });
  await expect(recovered.getByRole("img", { name: "File is Missing" })).toHaveCount(1);
  await recovered.locator('[data-col="title"]').dblclick();
  await expect(title).toHaveText(recoveredTitle);
  await expect(page.getByRole("alert")).not.toHaveText("Load error. The file could not be found.");
});

test("a file gone since row fetch leaves the current deck loaded (#644)", async ({ page }) => {
  await open(page, "?missing=7");
  await rowOf(page, 0).locator('[data-col="title"]').dblclick();
  const title = page.getByTestId("player-title").first();
  const loaded = await title.innerText();
  const next = rowOf(page, 2);
  await next.locator('[data-col="title"]').click();
  await page.evaluate(() => {
    (window as unknown as { __setFileMissing: (id: string, missing: boolean) => void })
      .__setFileMissing("100002", true);
  });
  await next.locator('[data-col="title"]').dblclick();
  await expect(page.getByRole("alert")).toHaveText("Load error. The file could not be found.");
  await expect(title).toHaveText(loaded);
});

test("eject cancels a file check pending for the same deck (#644)", async ({ page }) => {
  await open(page, "?missing=7");
  const title = page.getByTestId("player-title").first();
  await rowOf(page, 0).locator('[data-col="title"]').dblclick();
  await expect(title).not.toHaveText("");
  await page.evaluate(() => {
    (window as unknown as { __holdFileCheck: (id: string) => void }).__holdFileCheck("100002");
  });
  await rowOf(page, 2).locator('[data-col="title"]').dblclick();
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __pendingFileChecks: (id: string) => number }).__pendingFileChecks("100002"),
  )).toBeGreaterThan(0);
  const pending = await page.evaluate(() =>
    (window as unknown as { __pendingFileChecks: (id: string) => number }).__pendingFileChecks("100002"),
  );
  await page.getByRole("button", { name: "Eject" }).first().click();
  await expect(title).toHaveText("");
  await page.evaluate(() => {
    (window as unknown as { __releaseFileCheck: (id: string) => void }).__releaseFileCheck("100002");
  });
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __completedFileChecks: () => number }).__completedFileChecks(),
  )).toBe(pending);
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect(title).toHaveText("");
});

test("the latest load wins when file checks finish in reverse order (#644)", async ({ page }) => {
  await open(page, "?missing=7");
  const title = page.getByTestId("player-title").first();
  const secondTitle = await rowOf(page, 2).locator('[data-col="title"]').innerText();
  await page.evaluate(() => {
    const hooks = window as unknown as { __holdFileCheck: (id: string) => void };
    hooks.__holdFileCheck("100000");
    hooks.__holdFileCheck("100002");
  });
  await rowOf(page, 0).locator('[data-col="title"]').dblclick();
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __pendingFileChecks: (id: string) => number }).__pendingFileChecks("100000"),
  )).toBeGreaterThan(0);
  const firstPending = await page.evaluate(() =>
    (window as unknown as { __pendingFileChecks: (id: string) => number }).__pendingFileChecks("100000"),
  );
  await rowOf(page, 2).locator('[data-col="title"]').dblclick();
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __pendingFileChecks: (id: string) => number }).__pendingFileChecks("100002"),
  )).toBeGreaterThan(0);
  const secondPending = await page.evaluate(() =>
    (window as unknown as { __pendingFileChecks: (id: string) => number }).__pendingFileChecks("100002"),
  );
  await page.evaluate(() => {
    (window as unknown as { __releaseFileCheck: (id: string) => void }).__releaseFileCheck("100002");
  });
  await expect(title).toHaveText(secondTitle);
  await page.evaluate(() => {
    (window as unknown as { __releaseFileCheck: (id: string) => void }).__releaseFileCheck("100000");
  });
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __completedFileChecks: () => number }).__completedFileChecks(),
  )).toBe(firstPending + secondPending);
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect(title).toHaveText(secondTitle);
});

test("the Missing File Manager lists every missing track and relocates them", async ({ page }) => {
  // The manager, then three rescans: longer than one view.
  test.setTimeout(60_000);
  await open(page);
  const manager = await openManager(page);

  // 2000 mock tracks, every seventh from the second: 286.
  await expect(manager).toContainText("286 Track");
  const grid = manager.getByRole("grid", { name: "Missing files" });
  await expect(grid.getByRole("columnheader")).toHaveText(["Track Title", "artist", "album", "location"]);
  // Every row is selected when it opens, as rekordbox's are.
  const first = grid.getByRole("row", { selected: true }).first();
  await expect(first).toBeVisible();
  await expect(grid.getByRole("row", { selected: false })).toHaveCount(1); // the header

  // The mock's default search folders hold every other missing file.
  await manager.getByRole("button", { name: "Auto Relocate" }).click();
  await expect(manager).toContainText("143 Track");
  await expect(manager).toContainText("143 relocated, 143 not found in the search folders.");
  expect(await page.evaluate(() => (window as unknown as { __relocateSearch: unknown[] }).__relocateSearch))
    .toEqual([{ folders: [], music: true, video: true, desktop: true }]);

  // One row, then Delete: rekordbox's question, then only that one goes.
  await grid.getByRole("row").nth(1).click();
  await manager.getByRole("button", { name: "Delete" }).click();
  await expect(manager).toContainText("142 Track");
  const asked = await page.evaluate(() => {
    const w = window as unknown as { __confirmed: string[]; __confirmTitles: (string | null)[]; __confirmLabels: (string | null)[] };
    return { message: w.__confirmed.at(-1), title: w.__confirmTitles.at(-1), labels: w.__confirmLabels.at(-1) };
  });
  expect(asked).toEqual({
    message: expect.stringMatching(/^Are you sure you want to remove the selected tracks\?\nPress (Command|Ctrl) \+ Delete to remove immediately$/),
    title: "Remove", labels: "OK/Cancel",
  });

  // The Delete key asks the same; Cancel keeps the row.
  await page.evaluate(() => { (window as unknown as { __confirmAnswer: boolean }).__confirmAnswer = false; });
  await grid.getByRole("row").nth(1).click();
  await page.keyboard.press("Delete");
  await expect.poll(() => page.evaluate(() => (window as unknown as { __confirmed: string[] }).__confirmed.length)).toBe(2);
  await expect(manager).toContainText("142 Track");

  await manager.getByRole("button", { name: "OK" }).click();
  await expect(manager).toHaveCount(0);
});

/** The Track Title cells of the rows drawn, top to bottom. */
async function titles(manager: ReturnType<Page["getByRole"]>) {
  const rows = manager.getByRole("grid", { name: "Missing files" }).locator("[role=row]:has([role=gridcell])");
  const all = await rows.evaluateAll((elements) => elements
    .map((row) => ({ top: parseFloat((row as HTMLElement).style.top), title: row.firstElementChild?.textContent ?? "" }))
    .sort((a, b) => a.top - b.top)
    .map((row) => row.title));
  return all;
}

test("a heading sorts the Missing File Manager forwards, then backwards (#541)", async ({ page }) => {
  await open(page);
  const manager = await openManager(page);
  await expect(manager).toContainText("286 Track");
  const grid = manager.getByRole("grid", { name: "Missing files" });
  const heading = grid.getByRole("columnheader", { name: "Track Title" });
  // [OBS rekordbox 7.2.14] Nothing is sorted when it opens.
  await expect(heading).toHaveAttribute("aria-sort", "none");

  // Pick the third row: after a sort the selection stays on the third row.
  await grid.getByRole("row").nth(3).click();
  const collator = new Intl.Collator("en-US");
  await heading.click();
  await expect(heading).toHaveAttribute("aria-sort", "ascending");
  await expect(heading.locator("svg")).toHaveCount(1);
  await expect.poll(async () => {
    const shown = await titles(manager);
    return shown.length > 5 && shown.every((title, at) => at === 0 || collator.compare(shown[at - 1] ?? "", title) <= 0);
  }).toBe(true);
  const ascending = await titles(manager);
  await expect(grid.getByRole("row", { selected: true })).toHaveCount(1);
  await expect(grid.getByRole("row", { selected: true }).getByRole("gridcell").first()).toHaveText(ascending[2] ?? "");

  await heading.click();
  await expect(heading).toHaveAttribute("aria-sort", "descending");
  await expect.poll(async () => {
    const shown = await titles(manager);
    return shown.length > 5 && shown.every((title, at) => at === 0 || collator.compare(shown[at - 1] ?? "", title) >= 0);
  }).toBe(true);
  // Another column starts forwards, and only one heading shows an arrow.
  const artist = grid.getByRole("columnheader", { name: "artist" });
  await artist.click();
  await expect(artist).toHaveAttribute("aria-sort", "ascending");
  await expect(heading).toHaveAttribute("aria-sort", "none");
  await expect(grid.locator("[role=columnheader] svg")).toHaveCount(1);
});

test("the Missing File Manager title bar moves the window without resizing it (#869)", async ({ page }) => {
  await open(page);
  const manager = await openManager(page);
  const before = (await manager.boundingBox())!;
  const title = (await manager.getByRole("heading", { name: "Missing File Manager" }).boundingBox())!;
  const x = title.x + title.width / 2;
  const y = title.y + title.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + 120, y + 70, { steps: 5 });
  await page.mouse.up();
  const moved = (await manager.boundingBox())!;
  expect(moved.x).toBeCloseTo(before.x + 120, 0);
  expect(moved.y).toBeCloseTo(before.y + 70, 0);
  expect(moved.width).toBeCloseTo(before.width, 0);
  expect(moved.height).toBeCloseTo(before.height, 0);
});

test("the Missing File Manager and its columns resize (#541)", async ({ page }) => {
  await open(page);
  const manager = await openManager(page);
  await expect(manager).toContainText("286 Track");
  const grid = manager.getByRole("grid", { name: "Missing files" });

  // A column from its heading's right edge; the others keep their widths.
  const title = grid.getByRole("columnheader", { name: "Track Title" });
  const artist = grid.getByRole("columnheader", { name: "artist" });
  const before = { title: (await title.boundingBox())!.width, artist: (await artist.boundingBox())!.width };
  const grip = title.getByRole("separator", { name: "Resize Track Title" });
  const at = (await grip.boundingBox())!;
  await page.mouse.move(at.x + at.width / 2, at.y + at.height / 2);
  await page.mouse.down();
  await page.mouse.move(at.x + at.width / 2 + 80, at.y + at.height / 2, { steps: 5 });
  await page.mouse.up();
  expect((await title.boundingBox())!.width).toBeCloseTo(before.title + 80, 0);
  expect((await artist.boundingBox())!.width).toBeCloseTo(before.artist, 0);
  // Dragging an edge does not sort.
  await expect(title).toHaveAttribute("aria-sort", "none");

  // The window from its bottom-right corner, up to rekordbox's 1024 x 768.
  const box = (await manager.boundingBox())!;
  await page.mouse.move(box.x + box.width - 3, box.y + box.height - 3);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width + 100, box.y + box.height + 50, { steps: 5 });
  await page.mouse.up();
  const grown = (await manager.boundingBox())!;
  expect(grown.x).toBeCloseTo(box.x, 0);
  expect(grown.width).toBeCloseTo(box.width + 103, 0);
  expect(grown.height).toBeCloseTo(box.height + 53, 0);
  await page.mouse.move(grown.x + grown.width - 3, grown.y + grown.height - 3);
  await page.mouse.down();
  await page.mouse.move(grown.x + grown.width + 1000, grown.y + grown.height + 1000, { steps: 5 });
  await page.mouse.up();
  const largest = (await manager.boundingBox())!;
  expect(largest.width).toBe(1024);
  expect(largest.height).toBe(768);
  // And down to 400 x 300.
  await page.mouse.move(largest.x + largest.width - 3, largest.y + largest.height - 3);
  await page.mouse.down();
  await page.mouse.move(largest.x, largest.y, { steps: 5 });
  await page.mouse.up();
  const smallest = (await manager.boundingBox())!;
  expect(smallest.width).toBe(400);
  expect(smallest.height).toBe(300);
});

test("the missing marker follows the user's columns and explains recovery", async ({ page }) => {
  await page.addInitScript(() => {
    const saved = JSON.parse(localStorage.getItem("rbl.preferences") ?? "{}");
    localStorage.setItem("rbl.preferences", JSON.stringify({ ...saved, view: { tooltips: true } }));
  });
  await open(page);
  const row = rowOf(page, 1);
  const marker = row.getByRole("img", { name: "File is Missing" });
  await expect(marker).toBeVisible();
  await expect(marker).toHaveAttribute("title", /registered location.*Relocate/s);
  await expect(row.locator('[data-col="attr"]')).toHaveCount(0);
  await showAttribute(page);
  await expect(marker).toHaveCount(1);
  await expect(row.locator('[data-col="attr"]').getByRole("img", { name: "File is Missing" })).toBeVisible();
});

test("right-click with two missing rows repairs both, and respects library protection", async ({ page }) => {
  await open(page, "?missing=2");
  const first = rowOf(page, 1).locator('[data-col="title"]');
  await first.click();
  await rowOf(page, 3).locator('[data-col="title"]').click({ modifiers: ["ControlOrMeta"] });
  await first.click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Track" });
  await expect(menu.getByRole("menuitem", { name: "Relocate", exact: true })).toBeDisabled();
  await page.keyboard.press("Escape");
  await open(page, "?missing=2&writable=1");
  await first.click();
  await rowOf(page, 3).locator('[data-col="title"]').click({ modifiers: ["ControlOrMeta"] });
  await first.click({ button: "right" });
  await menu.getByRole("menuitem", { name: "Relocate", exact: true }).click();
  for (const index of [1, 3]) await expect(rowOf(page, index).getByRole("img", { name: "File is Missing" })).toHaveCount(0);
  await expect(rowOf(page, 5).getByRole("img", { name: "File is Missing" })).toBeVisible();
});

for (const [action, remaining] of [["Delete", 36], ["Auto Relocate", 161], ["Relocate", 36]] as const) {
  test(`a sorted Shift-click across an unfetched page includes every row for ${action}`, async ({ page }) => {
    await open(page);
    const manager = await openManager(page);
    await expect(manager).toContainText("286 Track");
    const grid = manager.getByRole("grid");
    const title = grid.getByRole("columnheader", { name: "Track Title" });
    await title.click();
    await expect(title).toHaveAttribute("aria-sort", "ascending");
    const first = grid.locator('[aria-rowindex="1"]');
    await first.click();
    // Jump directly to the third page without rendering page two.
    await first.evaluate(row => { row.parentElement!.parentElement!.scrollTop = 245 * 25; });
    const last = grid.locator('[aria-rowindex="250"]');
    await expect(last).not.toHaveText("");
    await last.click({ modifiers: ["Shift"] });
    await expect(last).toHaveAttribute("aria-selected", "true");
    await manager.getByRole("button", { name: action, exact: true }).click();
    await expect(manager).toContainText(`${remaining} Track`);
    await expect(grid.getByRole("row", { selected: true })).toHaveCount(0);
    await expect(manager.getByRole("button", { name: "Delete" })).toBeDisabled();
    await page.keyboard.press("Delete");
    await expect(manager).toContainText(`${remaining} Track`);
  });
}

test("Select All can exclude a row, Escape dismisses only the row menu, and Cancel keeps the selection", async ({ page }) => {
  await open(page);
  const manager = await openManager(page);
  const grid = manager.getByRole("grid");
  const first = grid.locator('[aria-rowindex="1"]');
  const second = grid.locator('[aria-rowindex="2"]');
  await first.click({ modifiers: ["ControlOrMeta"] });
  await expect(first).toHaveAttribute("aria-selected", "false");
  await expect(second).toHaveAttribute("aria-selected", "true");
  await second.click({ button: "right" });
  const menu = manager.getByRole("menu", { name: "Track" });
  await expect(menu.getByRole("menuitem")).toHaveText(["Auto Relocate", "Relocate", "Remove from Collection"]);
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(manager).toBeVisible();
  await page.evaluate(() => { (window as unknown as { __confirmAnswer: boolean }).__confirmAnswer = false; });
  await second.click({ button: "right" });
  await menu.getByRole("menuitem", { name: "Remove from Collection" }).click();
  await expect.poll(() => page.evaluate(() => (window as unknown as { __confirmed?: string[] }).__confirmed?.length)).toBe(1);
  await expect(manager).toContainText("286 Track");
  await expect(first).toHaveAttribute("aria-selected", "false");
  await expect(second).toHaveAttribute("aria-selected", "true");
  const mac = await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.platform + navigator.userAgent));
  await grid.press(`${mac ? "Meta" : "Control"}+Delete`);
  await expect(manager).toContainText("1 Track");
  await expect(first).toHaveAttribute("aria-selected", "false");
  await grid.press("ControlOrMeta+a");
  await expect(first).toHaveAttribute("aria-selected", "true");
  await grid.click({ position: { x: 30, y: 150 } });
  await expect(first).toHaveAttribute("aria-selected", "false");
  await grid.press("Home");
  await expect(first).toHaveAttribute("aria-selected", "true");
  await grid.press(" ");
  await expect(first).toHaveAttribute("aria-selected", "false");
});

test("the manager row menu relocates only the clicked track and clears selection after a chooser cancel", async ({ page }) => {
  await open(page, "?tracks=20&missing=2&writable=1");
  const manager = await openManager(page);
  const grid = manager.getByRole("grid");
  const second = grid.locator('[aria-rowindex="2"]');
  await grid.locator('[aria-rowindex="1"]').click();
  await second.click({ button: "right" });
  await manager.getByRole("menuitem", { name: "Relocate", exact: true }).click();
  await expect(manager).toContainText("9 Track");
  await expect(manager.getByRole("button", { name: "Delete" })).toBeDisabled();
  await second.click();
  await grid.press("Shift+ArrowDown");
  await expect(grid.getByRole("row", { selected: true })).toHaveCount(2);
  await page.evaluate(() => { (window as unknown as { __relocatePicks: null[] }).__relocatePicks = [null]; });
  await manager.getByRole("button", { name: "Relocate", exact: true }).click();
  await expect(grid.getByRole("row", { selected: true })).toHaveCount(0);
  await expect(manager).toContainText("9 Track");
  await expect(manager.getByRole("button", { name: "Delete" })).toBeDisabled();
});

test("a clean scan reports success, a protected scan cannot write", async ({ page }) => {
  await open(page, "?writable=1");
  const manager = await openManager(page);
  await expect(manager.getByRole("status")).toHaveText("All files exist.");
  await expect(manager.getByRole("grid")).toHaveCount(0);
  await manager.getByRole("button", { name: "OK" }).click();
  await open(page, "?missing=7");
  await openManager(page);
  const grid = manager.getByRole("grid");
  await grid.locator('[aria-rowindex="1"]').click({ button: "right" });
  for (const item of ["Auto Relocate", "Relocate", "Remove from Collection"]) {
    await expect(manager.getByRole("menuitem", { name: item, exact: true })).toBeDisabled();
  }
  await page.keyboard.press("Escape");
  await grid.press("Backspace");
  await expect(manager).toContainText("286 Track");
  expect(await page.evaluate(() => (window as unknown as { __confirmed?: string[] }).__confirmed ?? [])).toEqual([]);
});

for (const action of ["Delete", "Auto Relocate", "Relocate"]) {
  test(`${action} never expands a scan when one drive returns and another disconnects`, async ({ page }) => {
    await open(page, "?tracks=3&missing=3&writable=1");
    const manager = await openManager(page);
    await expect(manager).toContainText("1 Track");
    const row = manager.locator('[aria-rowindex="1"]');
    const path = row.getByRole("gridcell").last();
    await expect(path).toHaveText(/2\.mp3$/);
    await page.evaluate(() => {
      const { __setFileMissing: setMissing } = window as unknown as { __setFileMissing: (id: string, missing: boolean) => void };
      setMissing("100001", false);
      setMissing("100002", true);
    });
    await manager.getByRole("button", { name: action, exact: true }).click();
    // The old track was restored, the newly missing one belongs to the
    // next scan. Neither was a valid target of this operation.
    await expect(path).toHaveText(/3\.mp3$/);
    await expect(row).toHaveAttribute("aria-selected", "false");
    await manager.getByRole("button", { name: "OK" }).click();
    await expect(rowOf(page, 1).getByRole("img", { name: "File is Missing" })).toHaveCount(0);
    await expect(rowOf(page, 2).getByRole("img", { name: "File is Missing" })).toBeVisible();
  });
}

test("the Track menu can repair a missing file whose browser page was never displayed", async ({ page }) => {
  await open(page, "?tracks=650&missing=450&writable=1");
  // 2.mp3 and 452.mp3 are missing. Excluding 2.mp3 leaves only the
  // off-screen, uncached file eligible in a mixed selection.
  const first = rowOf(page, 0);
  const second = rowOf(page, 1);
  await first.locator('[data-col="title"]').click();
  await page.keyboard.press("ControlOrMeta+a");
  await expect(second).toHaveAttribute("aria-selected", "true");
  await second.locator('[data-col="title"]').click({ modifiers: ["ControlOrMeta"] });
  await expect(second).toHaveAttribute("aria-selected", "false");
  await expect(first).toHaveAttribute("aria-selected", "true");
  await expect.poll(() => page.evaluate(() => (window as unknown as { __menuEnabled: Record<string, boolean> }).__menuEnabled.relocate)).toBe(true);
  await page.evaluate(() => (window as unknown as { __menu: (id: string) => void }).__menu("relocate"));
  await expect.poll(() => page.evaluate(() => (window as unknown as { __relocateChooser?: string[] }).__relocateChooser))
    .toEqual([expect.stringContaining("452.mp3")]);
  await expect(second.getByRole("img", { name: "File is Missing" })).toBeVisible();
});

test("an all-missing selection extending beyond the browser cache gets the short menu", async ({ page }) => {
  await open(page, "?tracks=650&missing=1&writable=1");
  const first = rowOf(page, 0).locator('[data-col="title"]');
  const second = rowOf(page, 1);
  await first.click();
  await page.keyboard.press("ControlOrMeta+a");
  await expect(second).toHaveAttribute("aria-selected", "true");
  await first.click({ modifiers: ["ControlOrMeta"] });
  await expect(rowOf(page, 0)).toHaveAttribute("aria-selected", "false");
  await second.locator('[data-col="title"]').click({ button: "right" });
  await expect(page.getByRole("menu", { name: "Track" }).getByRole("menuitem"))
    .toHaveText(["Auto Relocate", "Relocate", "Remove from Collection"]);
});

test("an offline drive refusal stays readable inside the manager and disarms Delete", async ({ page }) => {
  await page.route("**/src/main.tsx*", async route => {
    const response = await route.fetch();
    const setup = `
      import { getBackend as repairBackend } from "/src/ipc/client.ts";
      const backend = await repairBackend();
      backend.removeMissingTracks = async () => {
        throw { kind: "conflict", message: "Reconnect the missing drive before removing tracks from the collection." };
      };
    `;
    await route.fulfill({ response, body: setup + await response.text() });
  });
  await open(page);
  const manager = await openManager(page);
  await manager.getByRole("button", { name: "Delete" }).click();
  await expect(manager.getByRole("status")).toHaveText("Reconnect the missing drive before removing tracks from the collection.");
  await expect(manager).toContainText("286 Track");
  await expect(manager.getByRole("button", { name: "Delete" })).toBeDisabled();
});
