import { expect, test, type Page } from "@playwright/test";

async function migrationFixture(page: Page, outcome: "resume" | "cancel" | "swap" | "switch" | "repair" = "resume") {
  await page.route("**/src/main.tsx*", async route => {
    const response = await route.fetch();
    await route.fulfill({ response, body: `
      import { getBackend as loadMigrationFixture } from "/src/ipc/client.ts";
      const backend = await loadMigrationFixture();
      const migrationRead = backend.deviceSyncState.bind(backend);
      const migrationSync = backend.syncDevices.bind(backend);
      const listMigrationDevices = backend.listDevices.bind(backend);
      const snapshotMigrationLibrary = backend.playlistTreeSnapshot.bind(backend);
      const directPlaylist = backend.exportPlaylist.bind(backend);
      const directTracks = backend.exportTracksToDevice.bind(backend);
      let published = false;
      window.migrationRepairDone = false;
      window.migrationCalls = [];
      if (${JSON.stringify(outcome)} === "repair") {
        backend.validateExportFiles = async () => window.migrationRepairDone ? [] : [{
          id: "101", title: "Migration repair fixture", path: "/missing/fixture.wav", playlists: [],
        }];
        backend.missingTracks = async () => ({ snapshot: "repair", total: 1, tracks: [{
          id: "101", title: "Migration repair fixture", artist: "Generated", album: "", path: "/missing/fixture.wav",
        }] });
      }
      backend.listDevices = async () => (await listMigrationDevices()).map(device =>
        published && ${JSON.stringify(outcome)} === "swap" ? { ...device, volumeId: "replacement" } : device);
      backend.playlistTreeSnapshot = async () => {
        const snapshot = await snapshotMigrationLibrary();
        return published && ${JSON.stringify(outcome)} === "switch" ? { ...snapshot, context: "another-library" } : snapshot;
      };
      backend.deviceSyncState = async path => ({
        ...await migrationRead(path),
        catalogState: "beforeSyncCore",
        catalogDifferences: published ? [] : ["playerPlaylists"],
      });
      backend.inspectDeviceCatalogs = async () => ({
        state: "beforeSyncCore", syncCore: null, differences: ["playerPlaylists"],
        files: [{ name: "export.pdb", bytes: 1, coordination: false }],
        oneLibrary: { dbVersion: "1000", appName: null, appVersion: null, recognized73: false, tracks: 1, playlists: 1 },
        proposedRenames: [], migrationRevision: "reviewed",
        migrationConflicts: [{
          name: "Friday", parent: ["Sets"], versions: [
            { catalog: "deviceLibrary", id: 1, keepAllName: "Friday", tracks: [] },
            { catalog: "oneLibrary", id: 2, keepAllName: "Friday (2)", tracks: [{ id: 1, title: "Opener", path: null }] },
          ],
        }],
      });
      backend.confirm = async () => true;
      backend.applyDevicePlaylistMigration = async (_path, _id, revision, excluded) => {
        window.migrationCalls.push({ revision, excluded });
        published = true;
        return "published-catalogs";
      };
      backend.syncDevices = (playlists, ...args) => {
        window.migrationCalls.push({ playlists, boundVolumes: args[8], migration: args[9] });
        return migrationSync(playlists, ...args);
      };
      backend.exportPlaylist = (playlist, ...args) => {
        window.migrationCalls.push({ playlist, binding: args.at(-1) });
        return directPlaylist(playlist, ...args);
      };
      backend.exportTracksToDevice = (tracks, ...args) => {
        window.migrationCalls.push({ tracks, binding: args.at(-1) });
        return directTracks(tracks, ...args);
      };
    ` + await response.text() });
  });
  await page.goto("/?writable=1");
}

const calls = (page: Page) => page.evaluate(() => (window as unknown as { migrationCalls: unknown[] }).migrationCalls);

test("Sync Manager waits for reviewed playlists before exporting the original selection", async ({ page }) => {
  await migrationFixture(page);
  await page.getByRole("button", { name: "Sync Manager", exact: true }).click();
  const manager = page.getByRole("dialog", { name: "Sync Manager", exact: true });
  await manager.getByRole("checkbox", { name: "Melodic Vox", exact: true }).check();
  await manager.getByRole("checkbox", { name: "DJ STICK", exact: true }).check();
  await expect(manager.getByText("Device catalogs have pending differences").first()).toBeVisible();
  await manager.getByRole("button", { name: "SYNC", exact: true }).click();

  const review = page.getByRole("dialog", { name: "Review playlists on DJ STICK", exact: true });
  await expect(review.getByText("Sets / Friday")).toBeVisible();
  expect(await calls(page)).toEqual([]);
  await review.getByRole("checkbox", { name: "Device Library", exact: true }).uncheck();
  await review.getByRole("button", { name: "Preview selected playlists" }).click();
  await review.getByRole("button", { name: "Apply playlist changes" }).click();
  await expect(review).toHaveCount(0);
  await expect.poll(() => calls(page)).toEqual([
    { revision: "reviewed", excluded: [{ catalog: "deviceLibrary", id: 1 }] },
    { playlists: [expect.any(String)], boundVolumes: expect.any(Object), migration: {
      libraryContext: expect.any(String), catalogRevisions: { "/Volumes/DJ STICK": "published-catalogs" },
    } },
  ]);
  await expect(manager.getByRole("checkbox", { name: "Melodic Vox", exact: true })).toBeChecked();
});

test("repairing a missing file keeps the exact catalog revision from playlist review", async ({ page }) => {
  await migrationFixture(page, "repair");
  const open = page.getByRole("button", { name: "Sync Manager", exact: true });
  await open.click();
  const manager = page.getByRole("dialog", { name: "Sync Manager", exact: true });
  const playlist = manager.getByRole("checkbox", { name: "Melodic Vox", exact: true });
  const device = manager.getByRole("checkbox", { name: "DJ STICK", exact: true });
  const sync = manager.getByRole("button", { name: "SYNC", exact: true });
  await playlist.check();
  await device.check();
  await sync.click();
  const review = page.getByRole("dialog", { name: "Review playlists on DJ STICK", exact: true });
  await review.getByRole("button", { name: "Preview selected playlists" }).click();
  await review.getByRole("button", { name: "Apply playlist changes" }).click();
  await page.getByRole("button", { name: "Display All Missing Files", exact: true }).click();
  const repair = page.getByRole("dialog", { name: "Missing File Manager", exact: true });
  await expect(repair).toBeVisible();
  expect(await calls(page)).toEqual([{ revision: "reviewed", excluded: [] }]);
  await page.evaluate(() => Object.assign(window, { migrationRepairDone: true }));
  await repair.getByRole("button", { name: "OK", exact: true }).click();
  await open.click();
  await expect(playlist).toBeChecked();
  await expect(device).toBeChecked();
  await sync.click();
  await expect.poll(() => calls(page)).toEqual([
    { revision: "reviewed", excluded: [] },
    { playlists: [expect.any(String)], boundVolumes: expect.any(Object), migration: {
      libraryContext: expect.any(String), catalogRevisions: { "/Volumes/DJ STICK": "published-catalogs" },
    } },
  ]);
});

for (const [kind, outcome] of [
  ["playlist", "resume"], ["track", "resume"], ["playlist", "cancel"], ["playlist", "swap"], ["playlist", "switch"],
] as const) {
  test(`direct ${kind} export keeps its original selection through playlist review (${outcome})`, async ({ page }) => {
    await migrationFixture(page, outcome);
    await expect(page.getByTestId("browser-title")).toContainText("Tracks)");
    const target = kind === "track"
      ? page.locator('[role="row"] [data-col="title"]').first()
      : page.locator('nav[data-browser-side="main"] [role="treeitem"][data-kind="playlist"]').first();
    await target.click({ button: "right" });
    await page.getByRole("menuitem", { name: kind === "track" ? "Export Track" : "Export Playlist", exact: true }).hover();
    await page.getByRole("menuitem", { name: "TEST", exact: true }).click();
    const review = page.getByRole("dialog", { name: "Review playlists on TEST", exact: true });
    await expect(review.getByText("Sets / Friday")).toBeVisible();
    expect(await calls(page)).toEqual([]);
    if (outcome === "cancel") {
      await review.getByRole("button", { name: "Cancel export" }).click();
      await expect(page.getByRole("contentinfo")).toContainText("Export stopped");
      expect(await calls(page)).toEqual([]);
      return;
    }
    await review.getByRole("button", { name: "Preview selected playlists" }).click();
    await review.getByRole("button", { name: "Apply playlist changes" }).click();
    await expect(review).toHaveCount(0);
    if (outcome !== "resume") {
      await expect(page.getByRole("contentinfo")).toContainText(outcome === "swap" ? "The selected USB device changed" : "The library changed");
      expect(await calls(page)).toEqual([{ revision: "reviewed", excluded: [] }]);
      return;
    }
    await expect.poll(() => calls(page)).toEqual([
      { revision: "reviewed", excluded: [] },
      {
        ...(kind === "track" ? { tracks: [expect.any(String)] } : { playlist: expect.any(String) }),
        binding: { volumeId: expect.any(String), libraryContext: expect.any(String), catalogRevision: "published-catalogs" },
      },
    ]);
  });
}
