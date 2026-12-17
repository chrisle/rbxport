import { expect, test } from "@playwright/test";

test("the device root opens the duplicate playlist review from another settings tab", async ({ page }) => {
  await page.goto("/?writable=1");
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  const device = page.locator('[role="treeitem"][data-kind="device"]').filter({ hasText: "TEST" });
  await device.click();
  await page.getByRole("tab", { name: "Color" }).click();
  await device.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Find duplicate playlists" }).click();
  await expect(device).toHaveAttribute("aria-selected", "true");
  await expect(page.getByRole("tab", { name: "General" })).toHaveAttribute("aria-selected", "true");
  await expect(page.getByText("No duplicate playlists were found in the same folder.")).toBeVisible();
});

test("duplicate cleanup keeps the chosen copy in the logical tree and both diagnostics", async ({ page }) => {
  await page.route("**/src/main.tsx*", async route => {
    const response = await route.fetch();
    await route.fulfill({ response, body: `
      import { getBackend as loadDuplicateFixture } from "/src/ipc/client.ts";
      const fixture = await loadDuplicateFixture();
      const path = "/Volumes/TEST";
      const formats = ["deviceLibrary", "oneLibrary"];
      const name = "Duplicate test set";
      const listCatalogs = fixture.deviceLibraries.bind(fixture);
      for (const format of formats) {
        const tracks = await fixture.devicePlaylistCollectionTracks(path, format, ["100000", "100001", "100000"]);
        for (let copy = 0; copy < 2; copy++) {
          const list = await fixture.devicePlaylistEdit(path, format, { kind: "create", parent: "0", name, folder: false });
          await fixture.devicePlaylistEdit(path, format, { kind: "add", playlist: list.id, tracks, duplicates: true });
        }
      }
      let revision = 1;
      const copies = async () => (await listCatalogs(path)).find(library => library.format === "oneLibrary")
        .nodes.flatMap((node, index) => node.name === name ? [{ id: Number(node.id), position: index + 1 }] : []);
      fixture.deviceLibraries = async path => (await listCatalogs(path)).map(library => library.format === "oneLibrary"
        ? { ...library, logical: true, editRevision: String(revision) }
        : library);
      fixture.reviewDeviceDuplicates = async () => {
        const playlists = await copies();
        const tracks = ["B2ME (feat. JordinLaine) (Original Mix)", "Spectrum (Extended Mix)", "B2ME (feat. JordinLaine) (Original Mix)"];
        return { revision: String(revision), canRemove: true, groups: playlists.length > 1 ? [{ name, parent: [], playlists, tracks }] : [] };
      };
      fixture.removeDeviceDuplicates = async (target, volume, expected, selected) => {
        const device = (await fixture.listDevices()).find(device => device.path === path);
        const playlists = await copies();
        if (target !== path || volume !== device.volumeId || expected !== String(revision)
          || selected.length !== 1 || selected[0] !== playlists[1]?.id) throw new Error("Unexpected duplicate removal request.");
        for (const format of formats) await fixture.devicePlaylistEdit(path, format, { kind: "delete", id: String(selected[0]) });
        revision++;
        return 1;
      };
    ` + await response.text() });
  });
  await page.addInitScript(() => Object.assign(window, { __confirmAnswers: [false, true] }));
  await page.goto("/?writable=1");
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  const device = page.locator('[role="treeitem"][data-kind="device"]').filter({ hasText: "TEST" });
  const copies = page.locator('[role="treeitem"][data-kind="devicePlaylist"]').filter({ hasText: "Duplicate test set" });
  await expect(copies).toHaveCount(2);
  await device.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Find duplicate playlists" }).click();

  const review = page.getByRole("region", { name: "Duplicate playlists" });
  await review.getByText("Track order", { exact: true }).click();
  await expect(review.getByRole("listitem")).toHaveText([
    "B2ME (feat. JordinLaine) (Original Mix)", "Spectrum (Extended Mix)", "B2ME (feat. JordinLaine) (Original Mix)",
  ]);
  const choices = review.getByRole("checkbox");
  await choices.last().check();
  await expect(choices.first()).toBeDisabled();
  const remove = review.getByRole("button", { name: "Remove selected playlists" });
  await remove.click();
  await expect(remove).toBeEnabled();
  await expect(copies).toHaveCount(2);
  await remove.click();
  await expect(page.getByText("Selected duplicate playlists removed.")).toBeVisible();
  await expect(copies).toHaveCount(1);

  await page.getByRole("button", { name: "Expand Catalog diagnostics" }).dispatchEvent("mousedown");
  await expect(copies).toHaveCount(3);
  const rows = page.getByRole("row").filter({ has: page.getByRole("gridcell") });
  for (const copy of await copies.all()) {
    await copy.click();
    await expect(rows).toContainText(["B2ME", "Spectrum (Extended Mix)", "B2ME"]);
  }
  await device.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Find duplicate playlists" }).click();
  await expect(page.getByText("No duplicate playlists were found in the same folder.")).toBeVisible();
});

test("logical playlist selection follows external catalog updates and coordinated edits", async ({ page }) => {
  await page.route("**/src/main.tsx*", async route => {
    const response = await route.fetch();
    await route.fulfill({ response, body: `
      import { getBackend as loadLogicalFixture } from "/src/ipc/client.ts";
      const fixture = await loadLogicalFixture();
      const nativeList = fixture.deviceLibraries.bind(fixture);
      const nativeEdit = fixture.devicePlaylistEdit.bind(fixture);
      let revision = 1;
      window.addEventListener("fixture-catalog-changed", async event => {
        const path = "/Volumes/TEST";
        const catalogs = await nativeList(path);
        for (const catalog of catalogs) {
          if (event.detail === "delete") {
            const selected = catalog.nodes.find(node => node.name === "Logical Sunday");
            await nativeEdit(path, catalog.format, { kind: "delete", id: selected.id });
          } else {
            const sibling = catalog.nodes.find(node => node.name === "Now Playing Test");
            await nativeEdit(path, catalog.format, { kind: "rename", id: sibling.id, name: "Now Playing Updated" });
          }
        }
        revision++;
        window.dispatchEvent(new Event("fixture-catalog-updated"));
      });
      fixture.deviceLibraries = async path => (await nativeList(path)).map(library => library.format === "oneLibrary"
        ? { ...library, logical: true, editRevision: String(revision) }
        : library);
      fixture.devicePlaylistEdit = async (path, format, edit, expected) => {
        if (expected !== String(revision)) throw new Error("The device catalogs changed.");
        const result = await nativeEdit(path, format, edit);
        await nativeEdit(path, format === "oneLibrary" ? "deviceLibrary" : "oneLibrary", edit);
        revision++;
        return result;
      };
    ` + await response.text() });
  });
  await page.goto("/?writable=1");
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
  await page.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  const playlists = page.locator('[role="treeitem"][data-kind="devicePlaylist"]');
  await expect(playlists).toHaveCount(3);
  const externalChange = (detail: "rename" | "delete") => page.evaluate(detail => new Promise<void>(resolve => {
    window.addEventListener("fixture-catalog-updated", () => resolve(), { once: true });
    window.dispatchEvent(new CustomEvent("fixture-catalog-changed", { detail }));
  }), detail);

  const target = playlists.filter({ hasText: "NP3-TEST-MP3" });
  await target.click();
  const renameTarget = async () => {
    await target.locator("span").filter({ hasText: "NP3-TEST-MP3" }).last().click();
    const rename = page.getByRole("textbox", { name: "Rename NP3-TEST-MP3" });
    await expect(rename).toBeVisible();
    await rename.fill("Logical Sunday");
    await rename.press("Enter");
  };
  await externalChange("rename");
  await renameTarget();
  await expect(page.getByText("The device catalogs changed.")).toBeVisible();
  await expect(target).toHaveAttribute("aria-selected", "true");

  await page.getByRole("button", { name: "Collapse TEST" }).dispatchEvent("mousedown");
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  const last = playlists.filter({ hasText: "Now Playing Updated" });
  await expect(last).toHaveCount(1);
  await expect(target).toHaveAttribute("aria-selected", "true");
  await renameTarget();
  const renamed = playlists.filter({ hasText: "Logical Sunday" });
  await expect(renamed).toHaveCount(1);
  await expect(renamed).toHaveAttribute("aria-selected", "true");
  await expect(page.getByTestId("browser-title")).toContainText("Logical Sunday");

  const dropAt = await renamed.boundingBox();
  if (!dropAt) throw new Error("The target playlist is not visible.");
  const transfer = await page.evaluateHandle(() => new DataTransfer());
  await last.dispatchEvent("dragstart", { dataTransfer: transfer });
  const drag = { dataTransfer: transfer, clientX: dropAt.x + 40, clientY: dropAt.y + 2 };
  await renamed.dispatchEvent("dragover", drag);
  await expect(renamed).toHaveAttribute("data-move", "above");
  await renamed.dispatchEvent("drop", drag);
  await expect(playlists.nth(0)).toContainText("Now Playing Updated");
  await expect(playlists.nth(1)).toContainText("Logical Sunday");

  await page.getByRole("button", { name: "Expand Catalog diagnostics" }).dispatchEvent("mousedown");
  await expect(renamed).toHaveCount(3);
  await renamed.last().click({ button: "right" });
  await expect(page.getByRole("menuitem", { name: "Delete Playlist" })).toBeDisabled();
  await page.keyboard.press("Escape");
  await renamed.first().click();
  await expect(renamed.first()).toHaveAttribute("aria-selected", "true");

  await externalChange("delete");
  await page.getByRole("button", { name: "Collapse TEST" }).dispatchEvent("mousedown");
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  await expect(renamed).toHaveCount(0);
  const heading = page.locator('[role="treeitem"][data-kind="devicePlaylists"]').first();
  await expect(heading).toHaveAttribute("aria-selected", "true");
  await expect(page.getByTestId("browser-title")).toContainText("Playlists");
});
