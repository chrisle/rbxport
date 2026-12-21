// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { DjSystemPane } from "./DjSystemPane";

vi.mock("@/ipc/client", () => ({
  getBackend: () => Promise.resolve({
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    referenceStickSettings: () => Promise.resolve({ categories: [], sorts: [] }),
  }),
}));

it("directs users to Devices to change an existing USB on every browse defaults tab", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  const root = createRoot(host);
  try {
    for (const [tab, title] of [["category", "Category"], ["sort", "Sort"], ["column", "Column"]] as const) {
      await act(async () => {
        root.render(
          <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
            <DjSystemPane tab={tab} />
          </PreferencesProvider>,
        );
        await Promise.resolve();
      });
      expect(host.querySelector("section")?.getAttribute("aria-label")).toBe(title);
      expect(host.querySelector("section")?.textContent).toContain(
        "These settings are defaults for new USB libraries. To change an existing USB, select it under Devices and open the same tab.",
      );
    }
  } finally {
    act(() => root.unmount());
    vi.unstubAllGlobals();
  }
});

it("places the jog preference last after Key display format", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  const root = createRoot(host);
  try {
    await act(async () => {
      root.render(
        <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
          <DjSystemPane tab="general" />
        </PreferencesProvider>,
      );
      await Promise.resolve();
    });
    expect(Array.from(host.querySelectorAll("section"), section => section.getAttribute("aria-label")).slice(-2))
      .toEqual(["Key display format", "Image On-Jog Display"]);
  } finally {
    act(() => root.unmount());
    vi.unstubAllGlobals();
  }
});
