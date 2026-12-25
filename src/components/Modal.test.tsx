/** @vitest-environment jsdom */
import { act, createRef } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { Modal } from "./Modal";

it("isolates stacked fallback dialogs and restores the original accessibility tree on unmount", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("HTMLDialogElement", undefined);
  const host = document.createElement("div");
  host.setAttribute("aria-hidden", "false");
  document.body.append(host);
  const root = createRoot(host);
  const first = createRef<HTMLDialogElement>();
  const second = createRef<HTMLDialogElement>();
  const closed = vi.fn();
  const cancel = vi.fn();
  try {
    act(() => root.render(<>
      <Modal ref={first}><button>First</button></Modal>
      <Modal ref={second} role="alertdialog" onCancel={cancel} onClose={closed}><button>Second</button></Modal>
    </>));
    first.current!.showModal();
    first.current!.querySelector("button")!.focus();
    second.current!.showModal();
    expect(second.current!.getAttribute("role")).toBe("alertdialog");
    expect(first.current!.getAttribute("aria-hidden")).toBe("true");
    expect(second.current!.hasAttribute("aria-hidden")).toBe(false);
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await vi.waitFor(() => expect(closed).toHaveBeenCalledOnce());
    expect(cancel).toHaveBeenCalledOnce();
    expect(first.current!.contains(document.activeElement)).toBe(true);
    expect(host.getAttribute("aria-hidden")).toBe("true");
  } finally {
    act(() => root.unmount());
    vi.unstubAllGlobals();
    host.remove();
  }
  expect(host.getAttribute("aria-hidden")).toBe("false");
  expect(document.querySelector("[data-modal-blocked]")).toBeNull();
});
