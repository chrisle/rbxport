/** @vitest-environment jsdom */
import { act, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import { SearchField } from "./SearchField";

const OPTIONS = [{ value: "all", label: "All" }, { value: "title", label: "Title" }] as const;

function mount(initial: string) {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const seen: string[] = [];
  const keys: string[] = [];
  const record = (event: KeyboardEvent) => keys.push(event.key);
  document.body.addEventListener("keydown", record);
  function Harness() {
    const [value, setValue] = useState(initial);
    const ref = useRef<HTMLInputElement>(null);
    return <SearchField value={value} onChange={next => { seen.push(next); setValue(next); }} scope="all" onScopeChange={() => {}}
      options={OPTIONS} label="Search tracks" scopeLabel="Search scope" inputRef={ref} />;
  }
  act(() => root.render(<Harness />));
  const input = () => host.querySelector<HTMLInputElement>("input")!;
  const clear = () => host.querySelector<HTMLButtonElement>('button[aria-label="Clear search"]');
  const type = (text: string) => act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input(), text);
    input().dispatchEvent(new Event("input", { bubbles: true }));
  });
  return { host, root, seen, keys, input, clear, type, done: () => { act(() => root.unmount()); host.remove(); document.body.removeEventListener("keydown", record); } };
}

it("hides the clear button while the field is empty and shows it once text is typed", () => {
  const view = mount("");
  try {
    expect(view.clear()).toBeNull();
    view.type("daft");
    expect(view.clear()).not.toBeNull();
    expect(view.clear()!.type).toBe("button");
    view.type("");
    expect(view.clear()).toBeNull();
  } finally { view.done(); }
});

it("clears the query and returns focus to the input when the button is clicked", () => {
  const view = mount("daft punk");
  try {
    expect(view.input().value).toBe("daft punk");
    act(() => view.clear()!.click());
    expect(view.seen).toEqual([""]);
    expect(view.input().value).toBe("");
    expect(document.activeElement).toBe(view.input());
    expect(view.clear()).toBeNull();
  } finally { view.done(); }
});

it("keeps Escape-to-clear and stops keydown from leaving the field", () => {
  const view = mount("daft");
  try {
    act(() => { view.input().focus(); view.input().dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(view.seen).toEqual([""]);
    expect(view.keys).toEqual([]);
    act(() => { view.input().dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true })); });
    expect(view.keys).toEqual([]);
  } finally { view.done(); }
});

it("leaves the scope-menu trigger working beside the clear button", () => {
  const view = mount("daft");
  try {
    const trigger = view.host.querySelector<HTMLButtonElement>('button[aria-label="Search scope"]')!;
    act(() => trigger.click());
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    expect(document.body.querySelector('[role="menu"]')).not.toBeNull();
    expect(view.clear()).not.toBeNull();
  } finally { view.done(); }
});
