/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Duplicates } from "@/ipc/types";
import { DuplicatedFileManager, defaultRepresentative, lengthOf } from "./DuplicatedFileManager";

declare global { var IS_REACT_ACT_ENVIRONMENT: boolean; }

const backend = {
  findDuplicates: vi.fn(),
  edits: { mergeDuplicates: vi.fn() },
  confirm: vi.fn(),
};
vi.mock("@/ipc/client", () => ({ getBackend: () => Promise.resolve(backend) }));

const TWO: Duplicates = {
  groups: 1,
  extra: 2,
  shown: [{
    title: "Été",
    artist: "DJ Alpha",
    tracks: [
      { id: "1", path: "/Music/gone.mp3", durationSec: 305, present: false },
      { id: "2", path: "/Music/here.mp3", durationSec: 304, present: true },
      { id: "3", path: "/Music/other.mp3", durationSec: 61, present: true },
    ],
  }],
};

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  backend.findDuplicates.mockReset().mockResolvedValue(TWO);
  backend.edits.mergeDuplicates.mockReset().mockResolvedValue({});
  backend.confirm.mockReset().mockResolvedValue(true);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

const settle = () => act(async () => { for (let i = 0; i < 6; i += 1) await Promise.resolve(); });
const button = (name: string) => [...host.querySelectorAll("button")].find((item) => item.textContent === name);

async function render(readOnly = false) {
  const spies = { onWrote: vi.fn(), onFailed: vi.fn(), onClose: vi.fn() };
  act(() => root.render(<DuplicatedFileManager readOnly={readOnly} {...spies} />));
  await settle();
  return spies;
}

it("lists each group's copies with path, length and a missing flag", async () => {
  await render();
  const rows = [...host.querySelectorAll("[data-missing]")];
  expect(rows).toHaveLength(3);
  expect(rows[0]?.textContent).toContain("/Music/gone.mp3");
  expect(rows[0]?.textContent).toContain("5:05");
  expect(rows[0]?.textContent).toContain("Missing");
  expect(rows[1]?.textContent).not.toContain("Missing");
  expect(host.textContent).toContain("Été — DJ Alpha");
  expect(host.textContent).toContain("1 groups, 2 extra copies");
});

it("starts with a copy whose file is there as the representative", () => {
  expect(defaultRepresentative(TWO.shown[0]!.tracks)).toBe("2");
  expect(defaultRepresentative([{ id: "9", path: "", durationSec: 0, present: false }])).toBe("9");
  expect(lengthOf(61)).toBe("1:01");
});

it("says so when nothing is duplicated", async () => {
  backend.findDuplicates.mockResolvedValue({ groups: 0, extra: 0, shown: [] });
  await render();
  expect(host.textContent).toContain("No duplicated files.");
});

it("merges the other selected copies into the chosen representative after a confirmation that says what happens to the playlists and files", async () => {
  const { onWrote } = await render();
  backend.findDuplicates.mockResolvedValue({ groups: 0, extra: 0, shown: [] });
  act(() => button("Merge")!.click());
  await settle();
  const asked = backend.confirm.mock.calls[0]![0] as string;
  expect(asked).toContain("music files stay on disk");
  expect(asked).toContain("from their playlists");
  expect(asked).toContain("representative added at the end unless it already holds it");
  expect(asked).toContain("Undo");
  expect(backend.edits.mergeDuplicates).toHaveBeenCalledWith("2", ["1", "3"]);
  expect(onWrote).toHaveBeenCalledWith("Merged 2 duplicates.");
  expect(host.textContent).toContain("No duplicated files.");
});

it("merges only the copies ticked, around a representative picked by the user", async () => {
  await render();
  const boxes = [...host.querySelectorAll<HTMLInputElement>("input[type=checkbox]")];
  act(() => boxes[2]!.click());
  const radios = [...host.querySelectorAll<HTMLInputElement>("input[type=radio]")];
  act(() => radios[0]!.click());
  act(() => button("Merge")!.click());
  await settle();
  expect(backend.edits.mergeDuplicates).toHaveBeenCalledWith("1", ["2"]);
});

it("does nothing when the confirmation is declined", async () => {
  backend.confirm.mockResolvedValue(false);
  const { onWrote } = await render();
  act(() => button("Merge")!.click());
  await settle();
  expect(backend.edits.mergeDuplicates).not.toHaveBeenCalled();
  expect(onWrote).not.toHaveBeenCalled();
});

it("cannot merge while Library Protection or rekordbox holds the library", async () => {
  await render(true);
  const merge = button("Merge") as HTMLButtonElement;
  expect(merge.disabled).toBe(true);
  act(() => merge.click());
  await settle();
  expect(backend.confirm).not.toHaveBeenCalled();
  expect(backend.edits.mergeDuplicates).not.toHaveBeenCalled();
});

it("reports a refused merge and keeps the list", async () => {
  backend.edits.mergeDuplicates.mockRejectedValue(new Error("Those tracks no longer share a title and artist."));
  const { onFailed, onWrote } = await render();
  act(() => button("Merge")!.click());
  await settle();
  expect(onFailed).toHaveBeenCalledWith("Those tracks no longer share a title and artist.");
  expect(onWrote).not.toHaveBeenCalled();
});
