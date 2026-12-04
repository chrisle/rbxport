/**
 * @vitest-environment jsdom
 *
 * #1054: rekordbox's removal alert ends "Press Command + Delete to remove
 * immediately". The list says so by passing `immediate` to the removal of a
 * playlist, a history or the Tag List when the primary modifier is held with
 * Delete or Backspace; the Collection never gets it (its removal is
 * permanent), a key the person bound to something else wins, and a read-only
 * list blocks. [OBS] static analysis of `deleteKeyPressed`; [UNKNOWN] the main
 * list's handler; the Windows/Linux modifier is [ASSUME] Ctrl.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ViewSpec } from "@/ipc/types";
import { __setBackend } from "@/ipc/client";
import { createMockBackend } from "@/ipc/backend-mock";
import { PreferencesProvider } from "@/store/usePreferences";
import { DEFAULT_PREFERENCES, type Preferences } from "@/lib/preferences";
import { defaultLayout, resolve } from "@/lib/columns";
import { TrackTable } from "./TrackTable";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

let host: HTMLDivElement;
let root: Root;
const noop = () => {};
const columns = resolve(defaultLayout());
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
const spec = (source: ViewSpec["source"]): ViewSpec => ({ source, sort: "trackNo", descending: false, query: "" });

const removal = () => vi.fn((_ids: readonly string[], _immediate?: boolean) => Promise.resolve(true));
const remove = { collection: removal(), playlist: removal(), history: removal(), tagList: removal() };
const blocked = vi.fn();
let tagged: Promise<void>;

function render(source: ViewSpec["source"], extra: { readOnly?: boolean; preferences?: Preferences } = {}) {
  act(() => {
    root.render(
      <PreferencesProvider value={{ preferences: extra.preferences ?? DEFAULT_PREFERENCES, update: noop, reset: noop }}>
        <TrackTable
          spec={spec(source)}
          onSortChange={noop}
          title="List"
          query=""
          onQueryChange={noop}
          columns={columns}
          onColumnMove={noop}
          onColumnResize={noop}
          onColumnToggle={noop}
          onColumnAutoSize={noop}
          onColumnAutoSizeAll={noop}
          libraryGeneration={0}
          readOnly={extra.readOnly ?? false}
          onEditBlocked={blocked}
          onRemoveFromCollection={remove.collection}
          onRemoveFromPlaylist={remove.playlist}
          onRemoveFromHistory={remove.history}
          onRemoveFromTagList={remove.tagList}
        />
      </PreferencesProvider>,
    );
  });
}
const rows = () => [...host.querySelectorAll<HTMLElement>('[role="row"][aria-selected]')];
const select = async () => {
  await tagged;
  await settle();
  await settle();
  act(() => {
    rows()[0]?.firstElementChild?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
  });
  await settle();
};
const press = (init: KeyboardEventInit) => {
  act(() => {
    document.body.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  });
};

function platformIs(mac: boolean) {
  Object.defineProperty(navigator, "platform", { configurable: true, value: mac ? "MacIntel" : "Win32" });
  Object.defineProperty(navigator, "userAgent", { configurable: true, value: mac ? "Macintosh" : "Windows NT 10.0" });
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", { configurable: true, get: () => 600 });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", { configurable: true, get: () => 1200 });
  HTMLCanvasElement.prototype.getContext = (() => null) as typeof HTMLCanvasElement.prototype.getContext;
  const backend = createMockBackend({ trackCount: 5, latencyMs: 0, writable: true });
  __setBackend(backend);
  tagged = backend.edits.addToTagList(["100000", "100001"]).then(() => undefined);
  for (const fn of [...Object.values(remove), blocked]) fn.mockClear();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
  delete (navigator as unknown as Record<string, unknown>).platform;
  delete (navigator as unknown as Record<string, unknown>).userAgent;
});

describe.each([{ mac: true, mod: "metaKey" }, { mac: false, mod: "ctrlKey" }] as const)(
  "Delete in a track list, mac=$mac",
  ({ mac, mod }) => {
    const sources = [
      ["playlist", { kind: "playlist", id: "pl" }],
      ["history", { kind: "history", id: "h" }],
      ["tagList", { kind: "tagList" }],
    ] as const;

    it.each(sources)("passes immediate with the modifier in a %s", async (name, source) => {
      platformIs(mac);
      render(source);
      await select();
      press({ key: "Delete", [mod]: true });
      expect(remove[name]).toHaveBeenCalledTimes(1);
      expect(remove[name].mock.calls[0]).toEqual([expect.any(Array), true]);
    });

    it("accepts Backspace as well as Delete", async () => {
      platformIs(mac);
      render({ kind: "playlist", id: "pl" });
      await select();
      press({ key: "Backspace", [mod]: true });
      expect(remove.playlist.mock.calls[0]?.[1]).toBe(true);
    });

    it.each(sources)("passes no immediate on a plain Delete in a %s", async (name, source) => {
      platformIs(mac);
      render(source);
      await select();
      press({ key: "Delete" });
      expect(remove[name]).toHaveBeenCalledTimes(1);
      expect(remove[name].mock.calls[0]?.[1]).toBe(false);
    });

    it("does not treat the other platform's modifier as immediate", async () => {
      platformIs(mac);
      render({ kind: "playlist", id: "pl" });
      await select();
      press({ key: "Delete", [mac ? "ctrlKey" : "metaKey"]: true });
      expect(remove.playlist.mock.calls[0]?.[1]).toBe(false);
    });

    it("still asks in the Collection with the modifier", async () => {
      platformIs(mac);
      render({ kind: "collection" });
      await select();
      press({ key: "Delete", [mod]: true });
      expect(remove.collection).toHaveBeenCalledTimes(1);
      expect(remove.collection.mock.calls[0]?.[1]).toBe(false);
    });

    it("blocks a read-only list, with or without the modifier", async () => {
      platformIs(mac);
      render({ kind: "playlist", id: "pl" }, { readOnly: true });
      await select();
      press({ key: "Delete", [mod]: true });
      press({ key: "Delete" });
      expect(blocked).toHaveBeenCalledTimes(2);
      expect(remove.playlist).not.toHaveBeenCalled();
    });

    it("leaves the key to a binding the person gave it", async () => {
      platformIs(mac);
      const preferences = {
        ...DEFAULT_PREFERENCES,
        keyboard: { preset: "export" as const, overrides: { locateLoaded: { key: "Delete", metaKey: true } }  /* metaKey is the primary modifier in a bound chord */ },
      } as Preferences;
      render({ kind: "playlist", id: "pl" }, { preferences });
      await select();
      press({ key: "Delete", [mod]: true });
      expect(remove.playlist).not.toHaveBeenCalled();
    });
  },
);
