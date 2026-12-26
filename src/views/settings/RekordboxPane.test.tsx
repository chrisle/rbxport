/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { DEFAULT_PREFERENCES, WRITABLE_AUDIO_TAGS } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { RekordboxPane } from "./RekordboxPane";

it("supports individual fields, select all, clear all, and independent analysis writeback", () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const update = vi.fn();

  const mount = (patch: Partial<typeof DEFAULT_PREFERENCES.rekordbox> = {}) => {
    const preferences = {
      ...DEFAULT_PREFERENCES,
      rekordbox: { ...DEFAULT_PREFERENCES.rekordbox, ...patch },
    };
    act(() => root.render(
      <PreferencesProvider value={{ preferences, update, reset: vi.fn() }}>
        <RekordboxPane />
      </PreferencesProvider>,
    ));
  };

  function control(label: string) {
    const row = [...host.querySelectorAll("label")].find(element => element.textContent === label);
    const input = row?.querySelector("input");
    if (!input) throw new Error(`Missing audio tag control "${label}"`);
    return input;
  }

  try {
    mount();
    const selectAll = control("Select All");
    const artist = control("Artist");
    const detectedKey = control("Write keys detected during analysis");
    expect(selectAll.checked).toBe(false);
    expect(detectedKey.checked).toBe(false);
    act(() => artist.click());
    expect(update).toHaveBeenLastCalledWith("rekordbox", { audioTagFields: ["artist"] });

    mount({ audioTagFields: ["artist"] });
    expect(artist.checked).toBe(true);
    expect(selectAll.indeterminate).toBe(true);
    act(() => selectAll.click());
    expect(update).toHaveBeenLastCalledWith("rekordbox", { audioTagFields: WRITABLE_AUDIO_TAGS });

    mount({ audioTagFields: WRITABLE_AUDIO_TAGS });
    expect(selectAll.checked).toBe(true);
    expect(selectAll.indeterminate).toBe(false);
    act(() => selectAll.click());
    expect(update).toHaveBeenLastCalledWith("rekordbox", { audioTagFields: [] });
    act(() => detectedKey.click());
    expect(update).toHaveBeenLastCalledWith("rekordbox", { writeDetectedKey: true });
  } finally {
    act(() => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  }
});
