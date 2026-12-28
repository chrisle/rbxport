/** @vitest-environment jsdom */
import { act, type ComponentProps } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Permission, PermissionAccess } from "@/ipc/types";
import { PermissionsDialog } from "./PermissionsDialog";

declare global { var IS_REACT_ACT_ENVIRONMENT: boolean; }

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

function render(overrides: Partial<ComponentProps<typeof PermissionsDialog>> = {}) {
  const props = {
    wanted: ["folders", "drives", "network"] as const,
    onRequest: vi.fn<(permission: Permission) => Promise<PermissionAccess>>().mockResolvedValue("allowed"),
    onOpenSettings: vi.fn().mockResolvedValue(undefined),
    onDone: vi.fn(),
    ...overrides,
  };
  act(() => root.render(<PermissionsDialog {...props} />));
  return props;
}

const button = (name: string) => [...host.querySelectorAll("button")].find((item) => item.textContent === name);
async function click(name: string) {
  await act(async () => {
    button(name)?.click();
    for (let turn = 0; turn < 12; turn++) await Promise.resolve();
  });
}

it("asks for nothing until Allow Access is clicked", async () => {
  const props = render();
  expect(props.onRequest).not.toHaveBeenCalled();
  await click("Not Now");
  expect(props.onRequest).not.toHaveBeenCalled();
  expect(props.onDone).toHaveBeenCalledOnce();
});

it("asks one at a time, waiting for each answer, then closes", async () => {
  const answers: ((access: PermissionAccess) => void)[] = [];
  const onRequest = vi.fn<(permission: Permission) => Promise<PermissionAccess>>(
    () => new Promise((resolve) => { answers.push(resolve); }));
  const props = render({ onRequest });
  await click("Allow Access");
  expect(onRequest.mock.calls).toEqual([["folders"]]);
  expect(host.querySelector("[data-permission=folders]")?.textContent).toContain("Waiting for your answer…");
  expect(button("Allow Access")?.disabled).toBe(true);

  for (const next of [["drives"], ["network"]]) {
    await act(async () => { answers.at(-1)?.("allowed"); for (let i = 0; i < 6; i++) await Promise.resolve(); });
    expect(onRequest.mock.calls.at(-1)).toEqual(next);
  }
  expect(props.onDone).not.toHaveBeenCalled();
  await act(async () => { answers.at(-1)?.("unknown"); for (let i = 0; i < 6; i++) await Promise.resolve(); });
  expect(props.onDone).toHaveBeenCalledOnce();
});

it("a refusal stays open, says where to change it, and asks again for that one only", async () => {
  const onRequest = vi.fn<(permission: Permission) => Promise<PermissionAccess>>(
    (permission) => Promise.resolve(permission === "network" ? "denied" : "allowed"));
  const props = render({ onRequest });
  await click("Allow Access");
  expect(props.onDone).not.toHaveBeenCalled();
  expect(host.querySelector("[data-permission=network]")?.textContent).toContain("Not allowed");
  await click("Open System Settings");
  expect(props.onOpenSettings).toHaveBeenCalledExactlyOnceWith("network");

  onRequest.mockClear();
  onRequest.mockResolvedValue("allowed");
  await click("Try Again");
  expect(onRequest.mock.calls).toEqual([["network"]]);
  expect(props.onDone).toHaveBeenCalledOnce();
});
