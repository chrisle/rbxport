/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { __setBackend } from "@/ipc/client";
import type { Backend, MappedPathWritePlan } from "@/ipc/types";
import { PathMappingWriteDialog } from "./PathMappingWriteDialog";

const PLAN: MappedPathWritePlan = {
  tracks: 5,
  samples: [{ id: "1", before: "E:/Music/a.mp3", after: "/home/me/Music/a.mp3" }],
  skipped: { noFile: 2, cloudShared: 1, unstorable: 0 },
};

let host: HTMLDivElement;
let root: Root;
let planMappedPathWrite: ReturnType<typeof vi.fn>;
let writeMappedPaths: ReturnType<typeof vi.fn>;
let onClose: ReturnType<typeof vi.fn>;

const flush = () => act(async () => { await Promise.resolve(); await Promise.resolve(); });
const button = (name: string) => [...host.querySelectorAll("button")].find((b) => b.textContent === name);
const backup = () => host.querySelector<HTMLInputElement>("input[type=checkbox]");
const click = async (target: Element | undefined) => {
  if (!target) throw new Error("missing control");
  await act(async () => { (target as HTMLElement).click(); await Promise.resolve(); });
  await flush();
};
async function mount(props: { readOnly?: boolean; protectedLibrary?: boolean } = {}) {
  act(() => {
    root.render(<PathMappingWriteDialog readOnly={props.readOnly ?? false} protectedLibrary={props.protectedLibrary ?? false} onClose={onClose} />);
  });
  await flush();
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  planMappedPathWrite = vi.fn().mockResolvedValue(PLAN);
  writeMappedPaths = vi.fn();
  onClose = vi.fn();
  __setBackend({ planMappedPathWrite, writeMappedPaths } as unknown as Backend);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

describe("PathMappingWriteDialog", () => {
  it("only plans on open and shows the affected, skipped and sample paths", async () => {
    await mount();
    expect(planMappedPathWrite).toHaveBeenCalledTimes(1);
    expect(writeMappedPaths).not.toHaveBeenCalled();
    expect(host.textContent).toContain("Tracks that would change: 5");
    expect(host.textContent).toContain("Tracks that would be skipped: 3");
    expect(host.textContent).toContain("No file at the mapped path: 2");
    expect(host.textContent).toContain("Shared through the cloud: 1");
    expect(host.textContent).toContain("E:/Music/a.mp3 → /home/me/Music/a.mp3");
  });

  it("keeps confirm disabled until the plan has loaded with tracks", async () => {
    let finish: (plan: MappedPathWritePlan) => void = () => {};
    planMappedPathWrite.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
    await mount();
    expect(button("Write mapped paths")?.disabled).toBe(true);
    await act(async () => { finish(PLAN); await Promise.resolve(); });
    await flush();
    expect(button("Write mapped paths")?.disabled).toBe(false);
  });

  it("keeps confirm disabled when nothing would change", async () => {
    planMappedPathWrite.mockResolvedValue({ ...PLAN, tracks: 0 });
    await mount();
    expect(button("Write mapped paths")?.disabled).toBe(true);
    expect(host.textContent).toContain("No tracks would change.");
  });

  it("offers Create a backup first, checked by default, and sends it", async () => {
    writeMappedPaths.mockResolvedValue({ written: 5, skipped: 0, skippedBy: { noFile: 0, cloudShared: 0, unstorable: 0, changed: 0 }, backup: "/b/x.zip" });
    await mount();
    expect(host.textContent).toContain("Create a backup first");
    expect(backup()?.checked).toBe(true);
    await click(button("Write mapped paths"));
    expect(writeMappedPaths).toHaveBeenCalledWith({ confirm: true, backup: true, expectedTracks: 5 });
    expect(host.textContent).toContain("Tracks written: 5 of 5");
    expect(host.textContent).toContain("All planned tracks were written.");
    expect(host.textContent).toContain("Backup saved: /b/x.zip");
    expect(host.textContent).toContain("Edit > Undo puts the previous paths back.");
  });

  it("sends backup:false when unchecked", async () => {
    writeMappedPaths.mockResolvedValue({ written: 5, skipped: 0, skippedBy: { noFile: 0, cloudShared: 0, unstorable: 0, changed: 0 }, backup: null });
    await mount();
    await click(backup() ?? undefined);
    expect(backup()?.checked).toBe(false);
    await click(button("Write mapped paths"));
    expect(writeMappedPaths).toHaveBeenCalledWith({ confirm: true, backup: false, expectedTracks: 5 });
    expect(host.textContent).toContain("No backup was taken.");
  });

  it("never writes on Cancel", async () => {
    await mount();
    await click(button("Cancel"));
    expect(onClose).toHaveBeenCalled();
    expect(writeMappedPaths).not.toHaveBeenCalled();
  });

  it("is refused while read-only or protected, with the refusal text", async () => {
    await mount({ readOnly: true, protectedLibrary: true });
    expect(button("Write mapped paths")?.disabled).toBe(true);
    expect(host.textContent).toContain("Editing is locked by Library Protection.");
    await click(button("Write mapped paths"));
    expect(writeMappedPaths).not.toHaveBeenCalled();
  });

  it("reports a partial write honestly with the reasons", async () => {
    writeMappedPaths.mockResolvedValue({ written: 3, skipped: 2, skippedBy: { noFile: 1, cloudShared: 0, unstorable: 0, changed: 1 }, backup: null });
    await mount();
    await click(button("Write mapped paths"));
    expect(host.textContent).toContain("Tracks written: 3 of 5");
    expect(host.textContent).toContain("Not everything was written. Tracks skipped: 2");
    expect(host.textContent).toContain("Changed since the plan: 1");
    expect(host.textContent).not.toContain("All planned tracks were written.");
  });

  it("does not claim success when fewer were written than expected even with nothing skipped", async () => {
    writeMappedPaths.mockResolvedValue({ written: 4, skipped: 0, skippedBy: { noFile: 0, cloudShared: 0, unstorable: 0, changed: 0 }, backup: null });
    await mount();
    await click(button("Write mapped paths"));
    expect(host.textContent).toContain("Tracks written: 4 of 5");
    expect(host.textContent).not.toContain("All planned tracks were written.");
  });

  it("shows a refusal as the backend said it", async () => {
    writeMappedPaths.mockRejectedValue({ kind: "readOnly", message: "Editing is locked while rekordbox is running. Quit rekordbox to enable editing." });
    await mount();
    await click(button("Write mapped paths"));
    expect(host.querySelector("[role=alert]")?.textContent).toBe("Editing is locked while rekordbox is running. Quit rekordbox to enable editing.");
    expect(host.textContent).not.toContain("Tracks written");
  });
});
