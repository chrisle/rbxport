import { useCallback, type ComponentProps } from "react";
import { createPortal } from "react-dom";

const stack: { dialog: HTMLDialogElement; previous: Element | null }[] = [];
const hidden = new Map<Element, string | null>();
let observer: MutationObserver | undefined;
const top = () => stack[stack.length - 1]?.dialog;

// All fallback dialogs are body portals, so isolation also covers content
// mounted later inside #root and other portals added while a modal is open.
function isolate() {
  const active = top();
  for (const [node, value] of hidden) {
    if (active && node !== active && node.isConnected) continue;
    if (value === null) node.removeAttribute("aria-hidden");
    else node.setAttribute("aria-hidden", value);
    node.removeAttribute("data-modal-blocked");
    hidden.delete(node);
  }
  if (!active) return;
  for (const node of document.body.children) {
    if (node === active || hidden.has(node)) continue;
    hidden.set(node, node.getAttribute("aria-hidden"));
    node.setAttribute("aria-hidden", "true");
    node.setAttribute("data-modal-blocked", "");
  }
}

function stops(dialog: HTMLDialogElement) {
  return Array.from(dialog.querySelectorAll<HTMLElement>("input,select,textarea,button,a[href],[tabindex]"))
    .filter(el => el.tabIndex >= 0 && !el.matches(":disabled") && el.getClientRects().length && getComputedStyle(el).visibility !== "hidden");
}

function contain(event: FocusEvent) {
  const dialog = top();
  if (dialog && !dialog.contains(event.target as Node)) (stops(dialog)[0] ?? dialog).focus();
}

function keyboard(event: KeyboardEvent) {
  const dialog = top();
  if (!dialog || event.defaultPrevented) return;
  if (event.key === "Escape") {
    // Let window-level shortcuts (notably ConfirmHost) consume Escape first.
    setTimeout(() => {
      if (top() === dialog && !event.defaultPrevented &&
        dialog.dispatchEvent(new Event("cancel", { cancelable: true }))) dialog.close();
    }, 0);
  } else if (event.key === "Tab") {
    const items = stops(dialog);
    const i = items.findIndex(item => item === document.activeElement);
    event.preventDefault();
    const next = event.shiftKey ? (i <= 0 ? items.length - 1 : i - 1) : (i + 1) % items.length;
    (items[next] ?? dialog).focus();
  }
}

function adapt(dialog: HTMLDialogElement) {
  dialog.showModal = () => {
    if (dialog.hasAttribute("open")) return;
    if (!stack.length) {
      observer = new MutationObserver(isolate);
      observer.observe(document.body, { childList: true });
      document.addEventListener("focusin", contain, true);
      document.addEventListener("keydown", keyboard, true);
    }
    stack.push({ dialog, previous: document.activeElement });
    dialog.setAttribute("open", "");
    dialog.style.zIndex = String(100000 + stack.length);
    isolate();
    (stops(dialog)[0] ?? dialog).focus();
  };
  dialog.close = (value) => {
    const i = stack.findIndex(item => item.dialog === dialog);
    if (i < 0) return;
    const previous = stack[i]!.previous;
    stack.splice(i, 1);
    if (stack[i]) stack[i].previous = previous;
    if (value !== undefined) dialog.returnValue = value;
    dialog.removeAttribute("open");
    isolate();
    if (!stack.length) {
      observer?.disconnect();
      document.removeEventListener("focusin", contain, true);
      document.removeEventListener("keydown", keyboard, true);
    }
    if (i === stack.length && previous instanceof HTMLElement) previous.focus();
    dialog.dispatchEvent(new Event("close"));
  };
}

export function Modal({ ref, ...props }: ComponentProps<"dialog">) {
  const fallback = useCallback((element: HTMLDialogElement | null) => {
    if (!element) return;
    adapt(element);
    if (typeof ref === "function") ref(element);
    else if (ref) ref.current = element;
    return () => {
      element.close();
      if (typeof ref === "function") ref(null);
      else if (ref) ref.current = null;
    };
  }, [ref]);
  if (typeof HTMLDialogElement !== "undefined" && typeof HTMLDialogElement.prototype.showModal === "function") {
    return <dialog {...props} ref={ref} />;
  }
  return createPortal(
    <dialog role="dialog" {...props} aria-modal="true" tabIndex={-1} data-modal-fallback="" ref={fallback} />,
    document.body,
  );
}
