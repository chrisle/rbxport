import { expect, test, type Locator, type Page } from "@playwright/test";

/**
 * A stick's own playlists, browsed and edited from the Devices tree, against
 * the mock's TEST stick: both of its libraries hold the real stick's three
 * playlists. Each edit changes the library it is made in and not the other,
 * as rekordbox's Devices tree does.
 */

async function openStick(page: Page) {
  await page.goto("/?writable=1");
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  await expect(kind(page, "deviceLibrary")).toHaveCount(2);
}

function kind(page: Page, which: string): Locator {
  return page.locator(`[role="treeitem"][data-kind="${which}"]`);
}

/** The nth library's node by name: 0 is Device Library, 1 OneLibrary. */
function inLibrary(page: Page, library: 0 | 1, name: string): Locator {
  return page.locator('[role="treeitem"]').filter({ hasText: new RegExp(`^\\s*${name}`) }).nth(library);
}

const rows = (page: Page) => page.getByRole("row").filter({ has: page.getByRole("gridcell") });

test("a loose file on the TEST USB joins a playlist on that USB once", async ({ page }) => {
  await page.goto("/?writable=1&usbOnlyFixture=1");
  await expect(page.getByRole("grid")).toBeVisible();
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Explorer" }).click();
  await page.getByRole("button", { name: "Expand TEST USB" }).click();
  await page.getByRole("treeitem", { name: /Music$/ }).last().click();
  await expect(rows(page)).toHaveCount(1);
  const dataTransfer = await page.evaluateHandle(() => new DataTransfer());
  await rows(page).first().dispatchEvent("dragstart", { dataTransfer });
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await page.getByRole("button", { name: "Expand TEST" }).click();
  const target = inLibrary(page, 0, "Melodic Vox");
  await target.dispatchEvent("dragenter", { dataTransfer });
  await target.dispatchEvent("dragover", { dataTransfer });
  await target.dispatchEvent("drop", { dataTransfer });
  await expect(page.getByRole("contentinfo")).toContainText("Added to Melodic Vox.");
  await target.click();
  await expect(rows(page)).toHaveCount(4);
  await inLibrary(page, 1, "Melodic Vox").click();
  await expect(rows(page)).toHaveCount(4);
});

test("a stick lists each of its libraries with its own playlists, and a playlist opens its tracks", async ({ page }) => {
  await openStick(page);
  await expect(kind(page, "deviceLibrary")).toHaveText(["Device Library", "OneLibrary"]);
  // The real stick's order: the newest playlist sits first.
  const names = await page.locator('[role="treeitem"][data-kind="devicePlaylist"]').allTextContents();
  expect(names.map((n) => n.trim().replace(/\(\d+\)$/, ""))).toEqual([
    "NP3-TEST-MP3", "Melodic Vox", "Now Playing Test", "NP3-TEST-MP3", "Melodic Vox", "Now Playing Test",
  ]);

  await inLibrary(page, 0, "Melodic Vox").click();
  await expect(page.getByTestId("browser-title")).toContainText("Melodic Vox");
  await expect(rows(page)).toHaveCount(3);
  await kind(page, "deviceAllTracks").first().click();
  await expect(rows(page)).toHaveCount(6);
});

test("a playlist made, filled and deleted on the stick changes only its own library", async ({ page }) => {
  await openStick(page);

  // Create New Playlist from the Device Library's Playlists heading.
  await kind(page, "devicePlaylists").first().click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Playlists" });
  await expect(menu.getByRole("menuitem", { name: "Delete All" })).toBeDisabled();
  await menu.getByRole("menuitem", { name: "Create New Playlist" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Created Untitled Playlist.");
  // At the top of the heading, as rekordbox puts it, and in that library alone.
  const lists = page.locator('[role="treeitem"][data-kind="devicePlaylist"]');
  await expect(lists.first()).toHaveText(/^\s*Untitled Playlist/);
  await expect(lists.filter({ hasText: "Untitled Playlist" })).toHaveCount(1);

  // Add To Playlist from the library's All Tracks.
  await kind(page, "deviceAllTracks").first().click();
  await rows(page).first().click();
  await rows(page).first().click({ button: "right" });
  const trackMenu = page.getByRole("menu", { name: "Track" });
  await trackMenu.getByRole("menuitem", { name: "Add To Playlist" }).hover();
  await page.getByRole("menuitem", { name: "Untitled Playlist" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Added to Untitled Playlist.");
  await inLibrary(page, 0, "Untitled Playlist").click();
  await expect(rows(page)).toHaveCount(1);

  // Remove from Playlist inside it, asked first in rekordbox's words:
  // Cancel keeps the track, OK takes it out.
  type Asked = { __confirmAnswer?: boolean; __confirmed?: string[] };
  const removeOne = async () => {
    await rows(page).first().click();
    await rows(page).first().click({ button: "right" });
    await page.getByRole("menu", { name: "Track" }).getByRole("menuitem", { name: "Remove from Playlist" }).click();
  };
  await page.evaluate(() => { (window as unknown as Asked).__confirmAnswer = false; });
  await removeOne();
  await expect.poll(() => page.evaluate(() => (window as unknown as Asked).__confirmed ?? [])).toContain(
    "Are you sure you want to remove the selected track(s) from the playlist?\nTrack(s) will be removed from the playlists of all synced devices.",
  );
  await expect(rows(page)).toHaveCount(1);
  await page.evaluate(() => { (window as unknown as Asked).__confirmAnswer = true; });
  await removeOne();
  await expect(rows(page)).toHaveCount(0);
  // The note counts the entries that went.
  await expect(page.getByRole("contentinfo")).toContainText("Removed 1 track.");

  // And Delete Playlist from its own menu, which has no Rename row: as in
  // rekordbox, a stick's playlist renames by clicking it once selected.
  await inLibrary(page, 0, "Untitled Playlist").click({ button: "right" });
  const playlistMenu = page.getByRole("menu", { name: "Playlist" });
  await expect(playlistMenu.getByRole("menuitem", { name: /^Rename/ })).toHaveCount(0);
  await playlistMenu.getByRole("menuitem", { name: "Delete Playlist" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Deleted Untitled Playlist.");
  await expect(lists.filter({ hasText: "Untitled Playlist" })).toHaveCount(0);
  await expect(lists).toHaveCount(6);
});

test("device playlist actions work from the secondary Devices tree", async ({ page }) => {
  await page.goto("/?writable=1");
  await page.getByRole("button", { name: "Sub-Browser Window" }).click();
  const panel = page.getByRole("region", { name: "Sub-Browser" });
  await panel.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await panel.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");

  await panel.locator('[role="treeitem"][data-kind="devicePlaylists"]').first().click({ button: "right" });
  const create = page.getByRole("menu", { name: "Playlists" }).getByRole("menuitem", { name: "Create New Playlist" });
  await expect(create).toBeEnabled();
  await create.click();
  await expect(page.getByRole("contentinfo")).toContainText("Created Untitled Playlist.");

  const created = panel.locator('[role="treeitem"][data-kind="devicePlaylist"]').filter({ hasText: "Untitled Playlist" });
  await expect(created).toHaveCount(1);
  await created.click();
  await created.press("F2");
  const rename = panel.getByRole("textbox", { name: "Rename Untitled Playlist" });
  await rename.fill("Secondary Set");
  await rename.press("Enter");
  await expect(page.getByRole("contentinfo")).toContainText("Renamed to Secondary Set.");
  await expect(created).toHaveCount(0);
  const renamed = panel.locator('[role="treeitem"][data-kind="devicePlaylist"]').filter({ hasText: "Secondary Set" });
  await expect(renamed).toHaveCount(1);

  await renamed.click({ button: "right" });
  await page.getByRole("menu", { name: "Playlist" }).getByRole("menuitem", { name: "Delete Playlist" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Deleted Secondary Set.");
  await expect(renamed).toHaveCount(0);

  // Import a populated playlist through the secondary Devices menu. The
  // collection already has Melodic Vox inside CURRENT, so the import adds one.
  await panel.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  const expand = panel.getByRole("button", { name: "Expand TEST" });
  if (await expand.count()) await expand.dispatchEvent("mousedown");
  const imported = panel.locator('[role="treeitem"][data-kind="devicePlaylist"]').filter({ hasText: /^\s*Melodic Vox/ }).first();
  await imported.click({ button: "right" });
  await page.getByRole("menu", { name: "Playlist" }).getByRole("menuitem", { name: "Import Playlist" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Imported Melodic Vox.");
  await panel.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Playlists" }).click();
  await expect(panel.locator('[role="treeitem"][data-kind="playlist"]').filter({ hasText: /^\s*Melodic Vox\s*(\(\d+\))?\s*$/ })).toHaveCount(2);
});

test("adding a track a stick playlist already holds asks Add or Skip, as rekordbox does", async ({ page }) => {
  await openStick(page);
  // Melodic Vox holds the stick's tracks 2 to 4; tracks 1 and 2 are picked.
  const addTo = async (count: number) => {
    await kind(page, "deviceAllTracks").first().click();
    await rows(page).first().click();
    if (count > 1) await rows(page).nth(count - 1).click({ modifiers: ["Shift"] });
    await rows(page).first().click({ button: "right" });
    await page.getByRole("menu", { name: "Track" }).getByRole("menuitem", { name: "Add To Playlist" }).hover();
    await page.getByRole("menuitem", { name: "Melodic Vox" }).first().click();
    return page.getByRole("alertdialog", { name: "Duplicate tracks" });
  };

  // Skip: only the track it does not hold goes on.
  let asked = await addTo(2);
  await expect(asked).toContainText("1 of the 2 selected tracks are already in Melodic Vox.");
  await asked.getByRole("button", { name: "Skip duplicates" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Added to Melodic Vox.");
  await inLibrary(page, 0, "Melodic Vox").click();
  await expect(rows(page)).toHaveCount(4);

  // Cancel stops the add.
  asked = await addTo(1);
  await asked.getByRole("button", { name: "Cancel" }).click();
  await expect(asked).toHaveCount(0);
  await inLibrary(page, 0, "Melodic Vox").click();
  await expect(rows(page)).toHaveCount(4);

  // Add: the held track goes on the end again.
  asked = await addTo(2);
  await asked.getByRole("button", { name: "Add duplicates" }).click();
  await expect(page.getByRole("contentinfo")).toContainText("Added to Melodic Vox.");
  await inLibrary(page, 0, "Melodic Vox").click();
  await expect(rows(page)).toHaveCount(6);
  // The other library is left as it was.
  await inLibrary(page, 1, "Melodic Vox").click();
  await expect(rows(page)).toHaveCount(3);
});

test("a stick's playlists cannot be changed while rekordbox holds the library", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  await kind(page, "devicePlaylists").first().click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Playlists" });
  await expect(menu.getByRole("menuitem", { name: "Create New Playlist" })).toBeDisabled();
});

test("conflicting device roots explain why playlists cannot be listed (#631)", async ({ page }) => {
  await page.goto("/?writable=1&deviceConflictFixture=1");
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await page.getByRole("button", { name: "Expand TEST" }).click();
  await expect(page.getByTestId("body").getByRole("alert")).toContainText("Both PIONEER and .PIONEER contain libraries. Reconcile them before syncing.");
  await expect(kind(page, "deviceLibrary")).toHaveCount(0);
});
