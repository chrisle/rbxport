/**
 * @vitest-environment jsdom
 *
 * Each list keeps its own scroll position, and command + L locates the
 * track a deck holds, as rekordbox 7.2.19 does (#338; see
 * `src/lib/locateLoaded.ts` for the functions read).
 */
import { locateLoadedTrack } from "@/lib/locateLoaded";
import { hasCommand, runCommand } from "@/lib/commands";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { DuplicateTracksDialog } from "@/components/DuplicateTracksDialog";

import type { RowDto, ViewSpec } from "@/ipc/types";
import { __setBackend } from "@/ipc/client";
import { createMockBackend } from "@/ipc/backend-mock";
import { PreferencesProvider } from "@/store/usePreferences";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { defaultLayout, resolve } from "@/lib/columns";
import { TrackTable } from "./TrackTable";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

let host: HTMLDivElement;
let viewHeight = 600;
let root: Root;

const COLLECTION: ViewSpec = { source: { kind: "collection" }, sort: "trackNo", descending: false, query: "" };
const PLAYLIST: ViewSpec = { source: { kind: "playlist", id: "cue" }, sort: "trackNo", descending: false, query: "" };
const columns = resolve(defaultLayout());
const noop = () => {};

/** The mock answers on the microtask queue; a timer lets a chain of them land. */
const settle = async () => {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
};

interface Props {
  spec?: ViewSpec;
  keyboard?: typeof DEFAULT_PREFERENCES.keyboard;
  centerSelectedTrack?: boolean;
  duplicateDialog?: boolean;
  libraryGeneration?: number;
  pendingEdits?: Map<string, { rating: number }>;
  deckTrackIds?: readonly (string | null)[];
  onShowCollection?: () => void;
  onSelectedRow?: (row: RowDto | null) => void;
  onShowInFinder?: (row: RowDto) => void;
}

function render(props: Props) {
  act(() => {
    root.render(
      <PreferencesProvider value={{ preferences: {
        ...DEFAULT_PREFERENCES,
        view: { ...DEFAULT_PREFERENCES.view, centerSelectedTrack: props.centerSelectedTrack ?? false },
        keyboard: props.keyboard ?? DEFAULT_PREFERENCES.keyboard,
      }, update: noop, reset: noop }}>
        <TrackTable
          spec={props.spec ?? COLLECTION}
          onSortChange={noop}
          title="Collection"
          query=""
          onQueryChange={noop}
          columns={columns}
          onColumnMove={noop}
          onColumnResize={noop}
          onColumnToggle={noop}
          onColumnAutoSize={noop}
          onColumnAutoSizeAll={noop}
          libraryGeneration={props.libraryGeneration ?? 0}
          {...(props.pendingEdits ? { pendingEdits: props.pendingEdits } : {})}
          onRate={noop}
          {...(props.onShowInFinder ? { onShowInFinder: props.onShowInFinder } : {})}
          {...(props.deckTrackIds ? { deckTrackIds: props.deckTrackIds } : {})}
          {...(props.onShowCollection ? { onShowCollection: props.onShowCollection } : {})}
          {...(props.onSelectedRow ? { onSelectedRow: props.onSelectedRow } : {})}
        />
        {props.duplicateDialog ? <DuplicateTracksDialog playlist="Playlist" duplicates={1} total={1} onAnswer={noop} /> : null}
      </PreferencesProvider>,
    );
  });
}


beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  // The virtualizer sizes its window from the scroller's offset box, which
  // jsdom leaves at zero; a screen's worth of rows needs a screen.
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", { configurable: true, get: () => 600 });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", { configurable: true, get: () => 1200 });
  viewHeight = 600;
  // jsdom has no scrolling of its own: the virtualizer's scrollToIndex lands
  // through scrollTo, so move the scroller as a browser would.
  HTMLElement.prototype.scrollTo = function scrollTo(this: HTMLElement, options?: ScrollToOptions | number) {
    if (typeof options === "object" && options.top !== undefined) this.scrollTop = options.top;
    this.dispatchEvent(new Event("scroll"));
  };
  Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => viewHeight });
  // The heading plus 400 rows: how far the virtualizer may scroll.
  Object.defineProperty(HTMLElement.prototype, "scrollHeight", { configurable: true, get: () => 24 + 400 * 24 });
  // The waveform cells paint onto a canvas jsdom cannot draw; nothing here
  // reads the paint.
  HTMLCanvasElement.prototype.getContext = (() => null) as typeof HTMLCanvasElement.prototype.getContext;
  const mock = createMockBackend({ trackCount: 400, latencyMs: 0, writable: true });
  __setBackend(mock);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

describe("TrackTable scroll position per list", () => {
  it("returns to where a list was left after visiting another", async () => {
    render({});
    await settle();
    await settle();
    const scroller = host.querySelector('[data-testid="track-scroll"]') as HTMLElement;
    act(() => {
      scroller.scrollTop = 3000;
      scroller.dispatchEvent(new Event("scroll"));
    });
    render({ spec: PLAYLIST });
    await settle();
    await settle();
    expect(scroller.scrollTop).toBe(0);
    render({});
    await settle();
    await settle();
    expect(scroller.scrollTop).toBe(3000);
  });

  async function scrollAway() {
    render({});
    await settle();
    await settle();
    const scroller = host.querySelector('[data-testid="track-scroll"]') as HTMLElement;
    act(() => {
      scroller.scrollTop = 3000;
      scroller.dispatchEvent(new Event("scroll"));
    });
    render({ spec: PLAYLIST });
    await settle();
    await settle();
    return scroller;
  }

  it("opens a list at the top when it is sorted differently from when it was left", async () => {
    const scroller = await scrollAway();
    render({ spec: { ...COLLECTION, sort: "bpm" } });
    await settle();
    await settle();
    expect(scroller.scrollTop).toBe(0);
  });

  it("opens a list at the top when the list area is not as tall as it was", async () => {
    const scroller = await scrollAway();
    viewHeight = 400;
    render({});
    await settle();
    await settle();
    expect(scroller.scrollTop).toBe(0);
  });
});

describe("Locate track loaded on deck (command + L)", () => {
  const ROW_H = 24;
  const defaultChord = { key: "l", code: "KeyL", ctrlKey: true };
  const press = (chord: KeyboardEventInit = defaultChord, target: EventTarget = window) => {
    const event = new KeyboardEvent("keydown", { ...chord, bubbles: true, cancelable: true });
    act(() => { target.dispatchEvent(event); });
    return event;
  };
  const selected = () => [...host.querySelectorAll('[role="row"][aria-selected="true"]')].length;

  it.each([
    { platform: "MacIntel", modifier: { metaKey: true } },
    { platform: "Linux x86_64", modifier: { ctrlKey: true } },
    { platform: "Win32", modifier: { ctrlKey: true } },
  ])("uses the default and customized chord on $platform", async ({ platform, modifier }) => {
    const navigatorPlatform = vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
    const rows: (RowDto | null)[] = [];
    const onSelectedRow = (row: RowDto | null) => rows.push(row);
    const chord = { key: "l", code: "KeyL", ...modifier };
    try {
      render({ deckTrackIds: ["100003", null], onSelectedRow });
      await settle();
      expect(press(chord).defaultPrevented).toBe(true);
      await settle();
      expect(rows.at(-1)?.id).toBe("100003");

      render({ deckTrackIds: ["100005", null], onSelectedRow,
        keyboard: { preset: "export", overrides: { locateLoaded: { key: "j", metaKey: true, shiftKey: true } } } });
      expect(press(chord).defaultPrevented).toBe(false);
      expect(rows.at(-1)?.id).toBe("100003");
      expect(press({ key: "j", code: "KeyJ", shiftKey: true, ...modifier }).defaultPrevented).toBe(true);
      await settle();
      expect(rows.at(-1)?.id).toBe("100005");
    } finally {
      navigatorPlatform.mockRestore();
    }
  });

  it("leaves the loaded track alone when a control already handled the key", async () => {
    render({ deckTrackIds: ["100003", null] });
    await settle();
    const control = document.createElement("button");
    control.addEventListener("keydown", (event) => event.preventDefault(), { once: true });
    host.append(control);
    expect(press(defaultChord, control).defaultPrevented).toBe(true);
    await settle();
    expect(selected()).toBe(0);
  });

  it("leaves a customized Locate chord alone while the duplicate dialog has focus", async () => {
    render({ deckTrackIds: ["100003", null], duplicateDialog: true,
      keyboard: { preset: "export", overrides: { locateLoaded: { key: "j", metaKey: true, shiftKey: true } } } });
    await settle();
    const focused = document.activeElement;
    expect(focused?.closest('[role="alertdialog"]')).not.toBeNull();
    const event = press({ key: "j", code: "KeyJ", shiftKey: true, ctrlKey: true }, focused ?? window);
    await settle();
    expect(selected()).toBe(0);
    expect(event.defaultPrevented).toBe(false);
  });

  it("does not consume Locate from a table that does not own the decks", async () => {
    render({});
    await settle();
    expect(press().defaultPrevented).toBe(false);
  });

  it("selects the deck's track and scrolls it to the middle when it is off screen", async () => {
    const rows: (RowDto | null)[] = [];
    render({ deckTrackIds: ["100300", null], onSelectedRow: (row) => rows.push(row) });
    await settle();
    await settle();
    const scroller = host.querySelector('[data-testid="track-scroll"]') as HTMLElement;
    press();
    await settle();
    await settle();
    expect(rows.at(-1)?.id).toBe("100300");
    // Scrolled to the row (where in the view is the virtualizer's
    // `align: "center"`, which jsdom's zero-sized boxes cannot show).
    expect(scroller.scrollTop).toBeGreaterThan(24 + 300 * ROW_H - 600);
    expect(selected()).toBe(1);
  });

  it("does the same when the Track menu runs the shared command", async () => {
    const rows: (RowDto | null)[] = [];
    render({ deckTrackIds: ["100300", null], onSelectedRow: (row) => rows.push(row) });
    await settle();
    await settle();
    act(() => {
      expect(locateLoadedTrack()).toBe(true);
    });
    await settle();
    await settle();
    expect(rows.at(-1)?.id).toBe("100300");
    expect(selected()).toBe(1);
  });

  it("leaves the list where it is when the row is already on screen", async () => {
    const rows: (RowDto | null)[] = [];
    render({ deckTrackIds: ["100003", null], onSelectedRow: (row) => rows.push(row) });
    await settle();
    await settle();
    const scroller = host.querySelector('[data-testid="track-scroll"]') as HTMLElement;
    press();
    await settle();
    expect(rows.at(-1)?.id).toBe("100003");
    expect(scroller.scrollTop).toBe(0);
  });

  it("takes the loaded decks in turn, Deck 1 first", async () => {
    const rows: (RowDto | null)[] = [];
    render({ deckTrackIds: ["100001", "100002"], onSelectedRow: (row) => rows.push(row) });
    await settle();
    await settle();
    const seen: (string | undefined)[] = [];
    for (let i = 0; i < 3; i++) {
      press();
      await settle();
      seen.push(rows.at(-1)?.id);
    }
    expect(seen).toEqual(["100001", "100002", "100001"]);
  });

  it("opens All Tracks for a track the open list lacks, and selects it there", async () => {
    const mock = createMockBackend({ trackCount: 400, latencyMs: 0, writable: true });
    __setBackend(mock);
    const view = await mock.openView(PLAYLIST);
    const inPlaylist = new Set(await mock.viewIdsInRange(view.viewId, 0, view.len));
    const missing = Array.from({ length: 400 }, (_, i) => String(100000 + i)).find((id) => !inPlaylist.has(id));
    expect(missing).toBeDefined();
    const rows: (RowDto | null)[] = [];
    let shown = 0;
    const deckTrackIds = [missing ?? null, null];
    const onSelectedRow = (row: RowDto | null) => rows.push(row);
    const onShowCollection = () => {
      shown += 1;
    };
    render({ spec: PLAYLIST, deckTrackIds, onShowCollection, onSelectedRow });
    await settle();
    await settle();
    press();
    await settle();
    expect(shown).toBe(1);
    expect(selected()).toBe(0);
    render({ deckTrackIds, onShowCollection, onSelectedRow });
    await settle();
    await settle();
    await settle();
    expect(rows.at(-1)?.id).toBe(missing);
  });

  it("does nothing for an empty deck or one playing a file the collection lacks", async () => {
    let shown = 0;
    render({ spec: PLAYLIST, deckTrackIds: ["file:/Music/loose.mp3", null], onShowCollection: () => { shown += 1; } });
    await settle();
    await settle();
    press();
    await settle();
    expect(shown).toBe(0);
    expect(selected()).toBe(0);
  });
});

describe("the list's commands, from a key and from anywhere else (#431)", () => {
  const key = (init: KeyboardEventInit) => {
    const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
    act(() => {
      window.dispatchEvent(event);
    });
    return event;
  };
  const selectedIds = () =>
    [...host.querySelectorAll('[role="row"][aria-selected="true"]')].map((row) => row.textContent);

  it("reveals one selected playlist track once per press, leaving typing and multiple selections alone", async () => {
    const revealed: string[] = [];
    const rows: (RowDto | null)[] = [];
    render({ spec: PLAYLIST, onShowInFinder: (row) => revealed.push(row.id), onSelectedRow: (row) => rows.push(row) });
    await settle();
    await settle();
    const chord = { key: "r", code: "KeyR", ctrlKey: true };
    expect(key(chord).defaultPrevented).toBe(false);
    key({ key: "ArrowDown" });
    await settle();
    expect(key(chord).defaultPrevented).toBe(true);
    expect(revealed).toEqual([rows.at(-1)?.id]);
    expect(key({ ...chord, repeat: true }).defaultPrevented).toBe(true);
    expect(revealed).toHaveLength(1);
    const input = document.createElement("input");
    host.append(input);
    act(() => { input.dispatchEvent(new KeyboardEvent("keydown", { ...chord, bubbles: true })); });
    input.remove();
    expect(revealed).toHaveLength(1);
    key({ key: "a", ctrlKey: true });
    await settle();
    expect(key(chord).defaultPrevented).toBe(false);
    expect(revealed).toHaveLength(1);
  });

  it("moves the cursor the same way for Cursor Down and its command", async () => {
    const rows: (RowDto | null)[] = [];
    render({ onSelectedRow: (row) => rows.push(row) });
    await settle();
    await settle();
    expect(key({ key: "ArrowDown", code: "ArrowDown" }).defaultPrevented).toBe(true);
    await settle();
    const byKey = rows.at(-1)?.id;
    expect(key({ key: "ArrowDown", code: "ArrowDown" }).defaultPrevented).toBe(true);
    await settle();
    const secondByKey = rows.at(-1)?.id;
    act(() => {
      expect(runCommand("moveUp", { scope: "main" })).toBe(true);
    });
    await settle();
    expect(rows.at(-1)?.id).toBe(byKey);
    act(() => {
      expect(runCommand("moveDown", { scope: "main" })).toBe(true);
    });
    await settle();
    expect(rows.at(-1)?.id).toBe(secondByKey);
  });

  it.each([false, true])("scrolls at the selected cursor with centering=%s", async (centerSelectedTrack) => {
    render({ centerSelectedTrack, spec: { ...COLLECTION, sort: "title", descending: true } });
    await settle();
    key({ key: "ArrowDown", code: "ArrowDown" });
    for (let each = 0; each < 15; each++) {
      key({ key: "ArrowDown", code: "ArrowDown", shiftKey: true });
      await settle();
    }
    expect(selectedIds()).toHaveLength(16);
    const scroll = host.querySelector<HTMLElement>('[data-testid="track-scroll"]');
    expect(scroll).not.toBeNull();
    if (centerSelectedTrack) expect(scroll?.scrollTop).toBeGreaterThan(0);
    else expect(scroll?.scrollTop).toBe(0);
    key({ key: "Home", code: "Home" });
    await settle();
    expect(scroll?.scrollTop).toBe(0);
  });

  it("selects the whole list the same way for Select All and its command", async () => {
    render({});
    await settle();
    await settle();
    expect(key({ key: "a", code: "KeyA", ctrlKey: true }).defaultPrevented).toBe(true);
    await settle();
    const byKey = selectedIds();
    expect(byKey.length).toBeGreaterThan(1);
    // Home rather than Down: after Select All the cursor is on the last row,
    // as rekordbox's is, so Down would scroll the list to its end.
    key({ key: "Home", code: "Home" });
    await settle();
    expect(selectedIds()).toHaveLength(1);
    act(() => {
      expect(runCommand("selectAll", { scope: "main" })).toBe(true);
    });
    await settle();
    expect(selectedIds()).toEqual(byKey);
  });

  it("extends and shrinks the selection the same way for shift + cursor and its commands (#514)", async () => {
    render({});
    await settle();
    await settle();
    key({ key: "ArrowDown", code: "ArrowDown" });
    await settle();
    const first = selectedIds();
    expect(first).toHaveLength(1);
    expect(key({ key: "ArrowDown", code: "ArrowDown", shiftKey: true }).defaultPrevented).toBe(true);
    await settle();
    expect(key({ key: "ArrowDown", code: "ArrowDown", shiftKey: true }).defaultPrevented).toBe(true);
    await settle();
    const three = selectedIds();
    expect(three).toHaveLength(3);
    expect(three[0]).toBe(first[0]);
    // Reversing shrinks back toward the row it started from.
    expect(key({ key: "ArrowUp", code: "ArrowUp", shiftKey: true }).defaultPrevented).toBe(true);
    await settle();
    expect(selectedIds()).toEqual(three.slice(0, 2));
    act(() => {
      expect(runCommand("extendDown", { scope: "main" })).toBe(true);
    });
    await settle();
    expect(selectedIds()).toEqual(three);
    act(() => {
      expect(runCommand("extendUp", { scope: "main" })).toBe(true);
      expect(runCommand("extendUp", { scope: "main" })).toBe(true);
    });
    await settle();
    expect(selectedIds()).toEqual(first);
  });

  const listRows = () => [...host.querySelectorAll('[role="row"][aria-selected]')];
  const mouse = (row: Element | undefined, init: MouseEventInit = {}) => {
    act(() => {
      row?.firstElementChild?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, ...init }));
    });
  };

  it("makes shift + cursor a plain cursor move when no row of the list is selected (#514)", async () => {
    render({});
    await settle();
    await settle();
    key({ key: "ArrowDown", code: "ArrowDown" });
    await settle();
    const picked = selectedIds();
    expect(picked).toHaveLength(1);
    // The row picked in All Tracks stays selected, but the playlist lacks it.
    render({ spec: PLAYLIST });
    await settle();
    await settle();
    expect(selectedIds()).toEqual([]);
    expect(key({ key: "ArrowDown", code: "ArrowDown", shiftKey: true }).defaultPrevented).toBe(true);
    await settle();
    const moved = selectedIds();
    expect(moved).toHaveLength(1);
    expect(moved).not.toEqual(picked);
    // The plain move is not an extension: a later Select All, whose cursor is
    // the last row, must not scroll the list there.
    const scroller = host.querySelector('[data-testid="track-scroll"]') as HTMLElement;
    const top = scroller.scrollTop;
    act(() => {
      expect(runCommand("selectAll", { scope: "main" })).toBe(true);
    });
    await settle();
    expect(selectedIds().length).toBeGreaterThan(1);
    expect(scroller.scrollTop).toBe(top);
  });

  it("puts the cursor keys on the top selected row after the cursor row is ⌘-clicked off (#514)", async () => {
    render({});
    await settle();
    await settle();
    const before = listRows().map((row) => row.textContent);
    mouse(listRows()[2]);
    mouse(listRows()[5], { metaKey: true, ctrlKey: true });
    mouse(listRows()[6], { metaKey: true, ctrlKey: true });
    mouse(listRows()[6], { metaKey: true, ctrlKey: true });
    await settle();
    expect(selectedIds()).toEqual([before[2], before[5]]);
    key({ key: "ArrowDown", code: "ArrowDown" });
    await settle();
    expect(selectedIds()).toEqual([before[3]]);
  });

  it("asks for the view's ids once for a run of shift + cursor presses (#514)", async () => {
    const mock = createMockBackend({ trackCount: 400, latencyMs: 0, writable: true });
    let asked = 0;
    __setBackend({
      ...mock,
      viewIdsInRange: (viewId: number, from: number, to: number) => {
        if (from === 0 && to >= 400) asked += 1;
        return mock.viewIdsInRange(viewId, from, to);
      },
    });
    render({});
    await settle();
    await settle();
    key({ key: "ArrowDown", code: "ArrowDown" });
    await settle();
    for (let i = 0; i < 4; i++) {
      key({ key: "ArrowDown", code: "ArrowDown", shiftKey: true });
      await settle();
    }
    expect(selectedIds()).toHaveLength(5);
    expect(asked).toBe(1);
  });

  it("answers only for the list it is, and not once the list has gone", async () => {
    render({});
    await settle();
    expect(hasCommand("selectAll", "main")).toBe(true);
    expect(hasCommand("selectAll", "sub")).toBe(false);
    act(() => {
      root.render(<></>);
    });
    expect(hasCommand("selectAll", "main")).toBe(false);
  });
});
