import { expect, test, type Locator, type Page } from "@playwright/test";

/**
 * Exporting a chosen few tracks or one playlist by dropping it on a stick in
 * the Devices tree (#580), as rekordbox does: "Drag tracks from [Collection]
 * to [the device] in [Devices]" and "Drag a playlist to [Devices]"
 * (rekordbox 7.2.18 manual p. 108). The tree shows one section at a time, so
 * the collection is in the Sub-Browser and the stick in the main tree.
 */

test.use({ viewport: { width: 1800, height: 1130 } });

/** What an export to the TEST stick says once it is done. */
const exported = (page: Page) => page.getByText(/^TEST: Updated/);

/**
 * Drags `row` onto `target` with the drag events themselves:
 * `dragTo` aims at the row's middle, which a stick's row gives to its Eject
 * button.
 */
async function dropRow(page: Page, row: Locator, target: Locator, beforeDrop?: () => Promise<void>) {
  const transfer = await page.evaluateHandle(() => new DataTransfer());
  await row.dispatchEvent("dragstart", { dataTransfer: transfer });
  await beforeDrop?.();
  await target.dispatchEvent("dragenter", { dataTransfer: transfer });
  await target.dispatchEvent("dragover", { dataTransfer: transfer });
  await target.dispatchEvent("drop", { dataTransfer: transfer });
  await row.dispatchEvent("dragend", { dataTransfer: transfer });
}

async function stickBesideCollection(page: Page, url: string) {
  await page.goto(url);
  await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
  await page.getByRole("button", { name: "Sub-Browser Window" }).click();
  const panel = page.getByRole("region", { name: "Sub-Browser" });
  await expect(panel).toBeVisible();
  await page.getByRole("tablist", { name: "Library sources" }).first().getByRole("tab", { name: "Devices" }).click();
  const stick = page.getByRole("tree").first().locator('[role="treeitem"][data-kind="device"]').filter({ hasText: "TEST" });
  await expect(stick).toBeVisible();
  return { panel, stick };
}

test("tracks dropped on a stick are exported to it, and only those", async ({ page }) => {
  const { panel, stick } = await stickBesideCollection(page, "/?writable=1");
  await panel.getByRole("tree").getByRole("treeitem").filter({ hasText: "All Tracks" }).first().click();
  const rows = panel.getByRole("grid").locator('[role="row"]:has([role="gridcell"])');
  await expect(rows.first()).toBeVisible();

  await dropRow(page, rows.first(), stick);
  await expect(exported(page)).toContainText("Updated 1 track.");
});

test("a playlist dropped on a stick is exported to it, and stays where it was", async ({ page }) => {
  const { panel, stick } = await stickBesideCollection(page, "/?writable=1");
  const playlist = panel.getByRole("tree").locator('[role="treeitem"][data-kind="playlist"]').filter({ hasText: "Melodic Vox" }).first();
  await expect(playlist).toHaveAttribute("draggable", "true");

  const depth = await playlist.getAttribute("style");
  await dropRow(page, playlist, stick);
  await expect(exported(page)).toContainText("Added 1 playlist.");
  await expect(page.getByText(/^Moved /)).toHaveCount(0);
  await expect(playlist).toHaveAttribute("style", depth ?? "");
});

test("a collection playlist track dropped onto a USB playlist in the main tree is added", async ({ page }) => {
  const { panel } = await stickBesideCollection(page, "/?writable=1&tracks=4");
  await page.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  const onStick = page.locator('[role="treeitem"][data-kind="devicePlaylist"]').first();
  await expect(onStick).toBeVisible();
  await panel.getByRole("tree").locator('[role="treeitem"][data-kind="playlist"]').filter({ hasText: "Melodic Vox" }).first().click();
  const rows = panel.getByRole("grid").locator('[role="row"]:has([role="gridcell"])');
  await dropRow(page, rows.first(), onStick);
  await expect(page.getByRole("contentinfo")).toContainText("Added to NP3-TEST-MP3.");
  await onStick.click();
  await expect(page.getByRole("grid").first().locator('[role="row"]:has([role="gridcell"])')).toHaveCount(3);
});

test("a collection playlist track dropped onto a USB playlist in the sub-browser is added", async ({ page }) => {
  await page.goto("/?writable=1&tracks=4");
  await expect(page.getByTestId("browser-title")).toContainText("Melodic Vox");
  await page.getByRole("button", { name: "Sub-Browser Window" }).click();
  const panel = page.getByRole("region", { name: "Sub-Browser" });
  await expect(panel).toBeVisible();
  await panel.getByRole("tablist", { name: "Library sources" }).getByRole("tab", { name: "Devices" }).click();
  await panel.getByRole("button", { name: "Expand TEST" }).dispatchEvent("mousedown");
  const onStick = panel.locator('[role="treeitem"][data-kind="devicePlaylist"]').first();
  await expect(onStick).toBeVisible();
  const rows = page.getByRole("grid").first().locator('[role="row"]:has([role="gridcell"])');
  await expect(rows.first()).toBeVisible();

  const transfer = await page.evaluateHandle(() => new DataTransfer());
  await rows.first().dispatchEvent("dragstart", { dataTransfer: transfer });
  await expect(onStick).toHaveAttribute("data-device-track-drop", "true");
  await onStick.dispatchEvent("dragenter", { dataTransfer: transfer });
  await onStick.dispatchEvent("dragover", { dataTransfer: transfer });
  await expect(onStick).toHaveAttribute("data-over", "true");
  await onStick.dispatchEvent("drop", { dataTransfer: transfer });
  await rows.first().dispatchEvent("dragend", { dataTransfer: transfer });
  await expect(page.getByRole("contentinfo")).toContainText("Added to NP3-TEST-MP3.");
  await onStick.click();
  await expect(panel.getByRole("grid").locator('[role="row"]:has([role="gridcell"])')).toHaveCount(3);
  const otherLibrary = panel.locator('[role="treeitem"][data-kind="devicePlaylist"]').nth(3);
  await otherLibrary.click();
  await expect(panel.getByRole("grid").locator('[role="row"]:has([role="gridcell"])')).toHaveCount(2);
  await onStick.click();
  await expect(panel.getByRole("grid").locator('[role="row"]:has([role="gridcell"])')).toHaveCount(3);
});

for (const missingRank of [false, true]) {
  test(`a logical USB playlist drop waits for the source catalog order (missing=${missingRank})`, async ({ page }) => {
    await page.route("**/src/main.tsx*", async route => {
      const response = await route.fetch();
      await route.fulfill({ response, body: `
        import { getBackend as loadRankedDropFixture } from "/src/ipc/client.ts";
        await (async () => {
          const backend = await loadRankedDropFixture();
          const path = "/Volumes/TEST";
          const formats = ["deviceLibrary", "oneLibrary"];
          const list = backend.deviceLibraries.bind(backend);
          const open = backend.openView.bind(backend);
          const idsInRange = backend.viewIdsInRange.bind(backend);
          const edit = backend.devicePlaylistEdit.bind(backend);
          const view = await open({ source: { kind: "device", path, format: formats[0], playlist: "0" }, sort: "trackNo", descending: false, query: "" });
          const sample = await idsInRange(view.viewId, 0, 2);
          const expected = Array.from({ length: 320 }, (_, index) => sample[[2, 0, 2, 1][index % 4]]);
          let sourceId, targetId, revision = 1;
          for (const format of formats) {
            const source = await edit(path, format, { kind: "create", name: "Ranked USB source", parent: "0", folder: false });
            await edit(path, format, { kind: "add", playlist: source.id, tracks: expected, duplicates: true });
            const target = await edit(path, format, { kind: "create", name: "Ranked USB target", parent: "0", folder: false });
            await edit(path, format, { kind: "add", playlist: target.id, tracks: [sample[0]], duplicates: false });
            sourceId = source.id;
            targetId = target.id;
          }
          backend.deviceLibraries = async mount => (await list(mount)).map(library => library.format === "oneLibrary"
            ? { ...library, logical: true, editRevision: String(revision) }
            : library);
          const sourceViews = new Set();
          backend.openView = async spec => {
            const handle = await open(spec);
            if (spec.source.kind === "device" && spec.source.format === formats[0] && spec.source.playlist === sourceId) {
              sourceViews.add(handle.viewId);
            }
            return handle;
          };
          let reads = 0, release;
          backend.viewIdsInRange = async (...args) => {
            const ordered = await idsInRange(...args);
            if (sourceViews.has(args[0]) && args[1] === 0 && args[2] >= 319 && ++reads === 2) {
              return new Promise(resolve => { release = () => resolve(${missingRank} ? ordered.filter(id => id !== sample[1]) : ordered); });
            }
            return ordered;
          };
          const writes = [];
          backend.devicePlaylistEdit = async (mount, format, change, expectedRevision) => {
            if (mount !== path || format !== formats[1] || change.playlist !== targetId || expectedRevision !== String(revision)) {
              throw new Error("Unexpected logical playlist edit.");
            }
            writes.push(change.tracks);
            const result = await edit(mount, format, change);
            await edit(mount, formats[0], change);
            revision++;
            return result;
          };
          window.rankedUsbDrop = {
            expected, writes, held: () => typeof release === "function", release: () => release(),
            read: async () => Promise.all(formats.map(async format => {
              const handle = await open({ source: { kind: "device", path, format, playlist: targetId }, sort: "trackNo", descending: false, query: "" });
              return idsInRange(handle.viewId, 0, handle.len - 1);
            })),
            initial: sample[0],
          };
        })();
      ` + await response.text() });
    });
    await page.goto("/?writable=1");
    await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
    await page.getByRole("button", { name: "Sub-Browser Window" }).click();
    const panel = page.getByRole("region", { name: "Sub-Browser" });
    const main = page.locator('nav[data-browser-side="main"]');
    for (const area of [main, panel]) {
      await area.getByRole("tab", { name: "Devices" }).click();
      await area.getByRole("button", { name: "Expand TEST" }).click();
    }
    await main.getByRole("button", { name: "Expand Catalog diagnostics" }).dispatchEvent("mousedown");
    await main.locator('[data-kind="devicePlaylist"]').filter({ hasText: "Ranked USB source" }).nth(1).click();
    await expect(page.getByTestId("browser-title").first()).toContainText("Ranked USB source (320 Tracks)");
    const rows = page.getByRole("grid").first().locator('[role="row"]:has([role="gridcell"])');
    const row = rows.first();
    await row.locator('[data-col="title"]').click();
    await page.keyboard.press("ControlOrMeta+A");
    await expect(rows.nth(1)).toHaveAttribute("aria-selected", "true");
    type Fixture = { expected: string[]; writes: string[][]; initial: string; held(): boolean; release(): void; read(): Promise<string[][]> };
    const read = () => page.evaluate(async () => {
      const fixture = (window as unknown as { rankedUsbDrop: Fixture }).rankedUsbDrop;
      return { writes: fixture.writes, actual: await fixture.read(), expected: fixture.expected, initial: fixture.initial };
    });
    const target = panel.locator('[data-kind="devicePlaylist"]').filter({ hasText: "Ranked USB target" });
    await dropRow(page, row, target, async () => {
      await expect.poll(() => page.evaluate(() => (window as unknown as { rankedUsbDrop: Fixture }).rankedUsbDrop.held())).toBe(true);
    });
    const dialog = page.getByRole("alertdialog", { name: "Duplicate tracks" });
    await expect(dialog).toHaveCount(0);
    expect((await read()).writes).toEqual([]);
    await page.evaluate(() => (window as unknown as { rankedUsbDrop: Fixture }).rankedUsbDrop.release());
    if (missingRank) {
      await expect(page.getByRole("contentinfo")).toContainText("The track list changed. Start the drag again.");
      const result = await read();
      expect(result.writes).toEqual([]);
      expect(result.actual).toEqual([[result.initial], [result.initial]]);
    } else {
      await dialog.getByRole("button", { name: "Add duplicates" }).click();
      await expect(page.getByRole("contentinfo")).toContainText("Added to Ranked USB target.");
      const result = await read();
      expect(result.writes).toEqual([result.expected]);
      const membership = [result.initial, ...result.expected];
      expect(result.actual).toEqual([membership, membership]);
    }
  });
}

for (const side of ["main", "sub"] as const) {
  test(`a real HTML drag is accepted by the ${side} USB playlist in split view`, async ({ page }) => {
    await page.addInitScript(() => {
      const evidence = { accepted: [] as string[], payloads: [] as string[] };
      Object.assign(window, { deviceDropEvidence: evidence });
      document.addEventListener("dragover", (event) => {
        const row = (event.target as Element).closest('[data-kind="devicePlaylist"]');
        if (row && event.defaultPrevented) {
          evidence.accepted.push(row.closest('[data-browser-side]')?.getAttribute("data-browser-side") ?? "");
        }
      });
      document.addEventListener("drop", (event) => {
        if ((event.target as Element).closest('[data-kind="devicePlaylist"]')) {
          evidence.payloads.push(event.dataTransfer?.getData("text/plain") ?? "");
        }
      });

    });
    await page.goto("/?writable=1&tracks=4");
    await expect(page.getByTestId("browser-title")).toContainText("Melodic Vox");
    await page.getByRole("button", { name: "Sub-Browser Window" }).click();
    const panel = page.getByRole("region", { name: "Sub-Browser" });
    const targetTree = page.locator(`nav[data-browser-side="${side}"]`);
    await targetTree.getByRole("tab", { name: "Devices" }).click();
    await targetTree.getByRole("button", { name: "Expand TEST" }).click();
    const onStick = targetTree.locator('[role="treeitem"][data-kind="devicePlaylist"]').first();
    await expect(onStick).toBeVisible();
    if (side === "main") {
      await panel.getByRole("tree").locator('[data-kind="playlist"]').filter({ hasText: "Melodic Vox" }).first().click();
    }
    const sourceGrid = side === "main" ? panel.getByRole("grid") : page.getByRole("grid").first();
    const row = sourceGrid.locator('[role="row"]:has([role="gridcell"])').first();
    // Hold a native browser drag over the target before releasing, so its
    // offered/highlighted state is observed rather than racing a quick drop.
    await row.locator('[data-col="title"]').hover({ position: { x: 8, y: 8 } });
    await page.mouse.down();
    try {
      await onStick.hover({ position: { x: 100, y: 10 } });
      await onStick.hover({ position: { x: 110, y: 10 } });
      await expect(onStick).toHaveAttribute("data-device-track-drop", "true");
      await expect(onStick).toHaveAttribute("data-over", "true");
    } finally {
      await page.mouse.up();
    }
    await expect(page.getByRole("contentinfo")).toContainText("Added to NP3-TEST-MP3.");
    const evidence = await page.evaluate(() => (window as unknown as {
      deviceDropEvidence: { accepted: string[]; payloads: string[] };
    }).deviceDropEvidence);
    expect(evidence.accepted).toContain(side);
    expect(evidence.payloads).toHaveLength(1);
    expect(evidence.payloads[0]).toMatch(/^\d+$/);
    await onStick.click();
    const targetGrid = side === "main" ? page.getByRole("grid").first() : panel.getByRole("grid");
    await expect(targetGrid.locator('[role="row"]:has([role="gridcell"])')).toHaveCount(3);
    const membership = await page.evaluate(async (payloads) => {
      const moduleUrl = "/src/ipc/client.ts";
      const { getBackend } = await import(moduleUrl) as typeof import("../src/ipc/client");
      const backend = await getBackend();
      const path = (await backend.listDevices()).find((device) => device.name === "TEST")!.path;
      const mapped = await backend.devicePlaylistCollectionTracks(path, "deviceLibrary", payloads);
      const tracks = mapped.filter((id): id is string => id !== null);
      return {
        mapped,
        target: await backend.devicePlaylistDuplicates(path, "deviceLibrary", "3", tracks),
        other: await backend.devicePlaylistDuplicates(path, "oneLibrary", "3", tracks),
      };
    }, evidence.payloads);
    expect(membership.mapped).toHaveLength(1);
    expect(membership.mapped[0]).not.toBeNull();
    expect(membership.target).toEqual(membership.mapped);
    expect(membership.other).toEqual([]);
    const otherLibrary = targetTree.locator('[data-kind="devicePlaylist"]').nth(3);
    await otherLibrary.click();
    await expect(targetGrid.locator('[role="row"]:has([role="gridcell"])')).toHaveCount(2);
    await onStick.click();
    await expect(targetGrid.locator('[role="row"]:has([role="gridcell"])')).toHaveCount(3);
  });
}
