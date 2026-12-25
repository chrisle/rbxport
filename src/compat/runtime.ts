// Keep this module independent of React and vendor chunks. It must evaluate first.
export function installRuntime() {
  if (typeof Array.prototype.at !== "function") {
    Object.defineProperty(Array.prototype, "at", {
      configurable: true, writable: true,
      value(this: unknown[], index: number) {
        const offset = Math.trunc(+index) || 0;
        const position = offset < 0 ? this.length + offset : offset;
        return position < 0 || position >= this.length ? undefined : this[position];
      },
    });
  }
  if (typeof Object.hasOwn !== "function") {
    Object.defineProperty(Object, "hasOwn", {
      configurable: true, writable: true,
      value: (object: object, key: PropertyKey) => Object.prototype.hasOwnProperty.call(object, key),
    });
  }
}

export function randomUUID(source: Crypto = crypto): string {
  if (typeof source.randomUUID === "function") return source.randomUUID();
  const bytes = source.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6]! & 15) | 64;
  bytes[8] = (bytes[8]! & 63) | 128;
  return Array.from(bytes, (byte, i) =>
    ([4, 6, 8, 10].includes(i) ? "-" : "") + byte.toString(16).padStart(2, "0")).join("");
}

export function hasFlexGap() {
  const probe = document.createElement("div");
  probe.style.cssText = "position:absolute;display:flex;flex-direction:column;row-gap:1px;visibility:hidden";
  probe.append(document.createElement("div"), document.createElement("div"));
  document.body.append(probe);
  const supported = probe.scrollHeight === 1;
  probe.remove();
  return supported;
}
