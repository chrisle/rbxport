// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const { invoke, onDragDropEvent, scaleFactor, unlisten } = vi.hoisted(() => ({
  invoke: vi.fn(),
  onDragDropEvent: vi.fn(),
  scaleFactor: vi.fn(),
  unlisten: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent }),
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ scaleFactor }),
}));

beforeEach(() => {
  vi.resetModules();
  invoke.mockReset();
  onDragDropEvent.mockReset();
  scaleFactor.mockReset();
  unlisten.mockReset();
  Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
  delete (window as { chrome?: unknown }).chrome;
});

afterEach(() => vi.restoreAllMocks());

/** A stand-in for WebView2's `window.chrome.webview` and its host. */
function fakeWebView2(answer: (request: Record<string, unknown>, files: File[]) => Record<string, unknown> | undefined) {
  const listeners = new Set<(event: { data: unknown }) => void>();
  const webview = {
    postMessageWithAdditionalObjects: vi.fn((message: Record<string, unknown>, files: File[]) => {
      const reply = answer(message, files);
      // The host answers asynchronously, after other pages' traffic.
      queueMicrotask(() => {
        for (const listener of [...listeners]) listener({ data: { unrelated: true } });
        if (reply) for (const listener of [...listeners]) listener({ data: reply });
      });
    }),
    addEventListener: vi.fn((_: "message", listener: (event: { data: unknown }) => void) => listeners.add(listener)),
    removeEventListener: vi.fn((_: "message", listener: (event: { data: unknown }) => void) => listeners.delete(listener)),
  };
  Object.defineProperty(window, "chrome", { value: { webview }, configurable: true });
  return { webview, listeners };
}

it("resolves Explorer drops through WebView2's additional objects on Windows", async () => {
  const { webview, listeners } = fakeWebView2((request, files) => ({
    ...request,
    paths: files.map((file) => `C:\\Users\\dj\\Music\\${file.name}`),
  }));
  const { droppedFilePaths } = await import("./client");
  const files = [new File([], "é #.mp3"), new File([], "b.mp3")];
  expect(await droppedFilePaths(files)).toEqual(["C:\\Users\\dj\\Music\\é #.mp3", "C:\\Users\\dj\\Music\\b.mp3"]);
  const [request, posted] = webview.postMessageWithAdditionalObjects.mock.calls[0] ?? [];
  // An object, not a string, so wry hands it to neither Tauri nor its IPC.
  expect(request).toEqual({ rbxportDroppedFiles: expect.any(String) });
  expect(posted).toBe(files);
  expect(invoke).not.toHaveBeenCalled();
  expect(listeners.size).toBe(0);
});

it("reports the host's refusal of a WebView2 drop", async () => {
  fakeWebView2((request) => ({ ...request, error: "This platform did not provide the dropped files' locations." }));
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow("did not provide");
});

it("refuses a WebView2 answer that leaves a file without a path", async () => {
  fakeWebView2((request) => ({ ...request, paths: ["C:\\Music\\a.mp3"] }));
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3"), new File([], "b.mp3")])).rejects.toThrow("did not provide");
});

it("gives up on a WebView2 host that never answers", async () => {
  vi.useFakeTimers();
  try {
    const { listeners } = fakeWebView2(() => undefined);
    const { droppedFilePaths } = await import("./client");
    const result = droppedFilePaths([new File([], "a.mp3")]);
    const settled = expect(result).rejects.toThrow("did not provide");
    await vi.advanceTimersByTimeAsync(10_000);
    await settled;
    expect(listeners.size).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});

const BASE = "This platform did not provide the dropped files' locations.";

function windowsHost() {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64) WebView2");
}

it.each([
  ["no paths", { paths: [] }, "WebView2 returned 0 paths for 1 files"],
  ["an empty path", { paths: [""] }, "WebView2 returned 1 paths for 1 files"],
  ["a host refusal that repeats the generic text", { error: BASE }, "WebView2 host reported no paths"],
])("names the WebView2 host and platform when it replies with %s", async (_, answer, source) => {
  windowsHost();
  fakeWebView2((request) => ({ ...request, ...answer }));
  const { droppedFilePaths } = await import("./client");
  const error = await droppedFilePaths([new File([], "private-name.mp3")]).catch((e: Error) => e);
  expect(error).toBeInstanceOf(Error);
  const message = (error as Error).message;
  expect(message.startsWith(BASE)).toBe(true);
  expect(message).toContain(`(${source}; Windows)`);
  expect(message).not.toContain("private-name");
  expect(invoke).not.toHaveBeenCalled();
});

it("keeps a specific WebView2 host error unchanged", async () => {
  windowsHost();
  fakeWebView2((request) => ({ ...request, error: "WebView2 Runtime is too old" }));
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow(/^WebView2 Runtime is too old$/);
});

it("ignores replies for another request and still resolves its own", async () => {
  const { webview } = fakeWebView2((request, files) => ({ ...request, paths: files.map((f) => `C:\\Music\\${f.name}`) }));
  const { droppedFilePaths } = await import("./client");
  const first = droppedFilePaths([new File([], "a.mp3")]);
  const second = droppedFilePaths([new File([], "b.mp3")]);
  expect(await first).toEqual(["C:\\Music\\a.mp3"]);
  expect(await second).toEqual(["C:\\Music\\b.mp3"]);
  expect(webview.removeEventListener).toHaveBeenCalledTimes(2);
});

it("names the refused request when WebView2 throws while posting", async () => {
  windowsHost();
  const { webview, listeners } = fakeWebView2(() => undefined);
  webview.postMessageWithAdditionalObjects.mockImplementation(() => { throw new Error("C:\\Users\\private\\a.mp3"); });
  const { droppedFilePaths } = await import("./client");
  const error = await droppedFilePaths([new File([], "a.mp3")]).catch((e: Error) => e);
  expect((error as Error).message).toBe(`${BASE} (WebView2 refused the drop request; Windows)`);
  expect(listeners.size).toBe(0);
});

it("names the silent WebView2 host in the timeout error", async () => {
  vi.useFakeTimers();
  try {
    windowsHost();
    fakeWebView2(() => undefined);
    const { droppedFilePaths } = await import("./client");
    const settled = expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow(
      `${BASE} (WebView2 host did not answer; Windows)`,
    );
    await vi.advanceTimersByTimeAsync(10_000);
    await settled;
  } finally {
    vi.useRealTimers();
  }
});

it("falls back to the native command when WebView2 cannot post files", async () => {
  windowsHost();
  Object.defineProperty(window, "chrome", {
    value: { webview: { addEventListener: vi.fn(), removeEventListener: vi.fn() } },
    configurable: true,
  });
  invoke.mockRejectedValue(new Error(BASE));
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow(
    `${BASE} (native drop command; Windows)`,
  );
  expect(invoke).toHaveBeenCalledWith("dropped_file_paths", { names: ["a.mp3"] });
});

it("tags the native command refusal with the Linux platform", async () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64)");
  invoke.mockRejectedValue(new Error(BASE));
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow(`(native drop command; Linux)`);
});

it("passes a macOS pasteboard refusal through unchanged", async () => {
  const text = "The dropped files' locations could not be resolved. Please drag them from Finder again.";
  invoke.mockRejectedValue(new Error(text));
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow(new RegExp(`^${text.replace(/[.']/g, "\\$&")}$`));
});

it("refuses outside the desktop host without asking it", async () => {
  delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow("Drop files in the desktop app");
  expect(invoke).not.toHaveBeenCalled();
});

it.each([1, 2, 3])("keeps Linux GTK-local drop coordinates at scale %s", async (scale) => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64)");
  let handler: ((event: { payload: unknown }) => void) | undefined;
  scaleFactor.mockResolvedValue(scale);
  onDragDropEvent.mockImplementation((next) => {
    handler = next;
    return Promise.resolve(unlisten);
  });
  const { subscribeNativeFileDrops } = await import("./client");
  const received = vi.fn();
  const stop = subscribeNativeFileDrops(received);
  await vi.waitFor(() => expect(handler).toBeTypeOf("function"));
  // Pinned Wry's GTK transport forwards widget-local logical coordinates,
  // even though Tauri labels the payload PhysicalPosition.
  handler?.({ payload: { type: "over", paths: ["/fixture/folder"], position: { x: 240, y: 100 } } });
  handler?.({ payload: { type: "drop", paths: [], position: { x: 240, y: 100 } } });
  expect(received).not.toHaveBeenCalled();
  handler?.({ payload: { type: "drop", paths: ["/fixture/folder"], position: { x: 240, y: 100 } } });
  expect(received).toHaveBeenLastCalledWith({ paths: ["/fixture/folder"], x: 240, y: 100 });
  // Moving between outputs cannot change this widget-local coordinate space.
  scaleFactor.mockResolvedValue(scale + 1);
  handler?.({ payload: { type: "drop", paths: ["/fixture/folder"], position: { x: 240, y: 120 } } });
  expect(received).toHaveBeenLastCalledWith({ paths: ["/fixture/folder"], x: 240, y: 120 });
  stop();
  expect(unlisten).toHaveBeenCalledOnce();
});

it.each(["Win32", "MacIntel"])("retains the existing native-drop conversion on %s", async (platform) => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(platform);
  let handler: ((event: { payload: unknown }) => void) | undefined;
  scaleFactor.mockResolvedValue(2);
  onDragDropEvent.mockImplementation((next) => {
    handler = next;
    return Promise.resolve(unlisten);
  });
  const { subscribeNativeFileDrops } = await import("./client");
  const received = vi.fn();
  const stop = subscribeNativeFileDrops(received);
  await vi.waitFor(() => expect(handler).toBeTypeOf("function"));
  handler?.({ payload: { type: "drop", paths: ["/fixture/a.mp3"], position: { x: 480, y: 200 } } });
  expect(received).toHaveBeenCalledWith({ paths: ["/fixture/a.mp3"], x: 240, y: 100 });
  stop();
  expect(unlisten).toHaveBeenCalledOnce();
});

it("resolves ordinary WKWebView Files through the native bridge", async () => {
  const { droppedFilePaths } = await import("./client");
  invoke.mockResolvedValue(["/Music/é #.mp3", "/Music/b.mp3"]);
  const files = [new File([], "é #.mp3"), new File([], "b.mp3")];
  expect(await droppedFilePaths(files)).toEqual(["/Music/é #.mp3", "/Music/b.mp3"]);
  expect(invoke).toHaveBeenCalledWith("dropped_file_paths", { names: ["é #.mp3", "b.mp3"] });
});

it("never silently drops files whose paths are missing", async () => {
  const { droppedFilePaths } = await import("./client");
  invoke.mockRejectedValue(new Error("Could not resolve the drop"));
  const withPath = Object.assign(new File([], "a.mp3"), { path: "/a.mp3" });
  await expect(droppedFilePaths([withPath, new File([], "b.mp3")])).rejects.toThrow("Could not resolve");
  expect(invoke).toHaveBeenCalledWith("dropped_file_paths", { names: ["a.mp3", "b.mp3"] });
});

it("preserves paths supplied by other desktop hosts", async () => {
  const { droppedFilePaths } = await import("./client");
  const file = Object.assign(new File([], "a.mp3"), { path: "C:\\Music\\a.mp3" });
  expect(await droppedFilePaths([file])).toEqual(["C:\\Music\\a.mp3"]);
  expect(invoke).not.toHaveBeenCalled();
});

it("does not read the pasteboard for an empty drop", async () => {
  const { droppedFilePaths } = await import("./client");
  await expect(droppedFilePaths([])).rejects.toThrow("No files");
  expect(invoke).not.toHaveBeenCalled();
});

it("uses native track drags only in the macOS desktop host", async () => {
  Object.defineProperty(navigator, "platform", { value: "MacIntel", configurable: true });
  const { nativeTrackDragging } = await import("./client");
  expect(nativeTrackDragging()).toBe(true);
  Object.defineProperty(navigator, "platform", { value: "Win32", configurable: true });
  expect(nativeTrackDragging()).toBe(false);
});

it("passes the complete track selection to the native copy drag", async () => {
  const { dragTracksToDesktop } = await import("./client");
  invoke.mockResolvedValue(undefined);
  await dragTracksToDesktop(["12", "34"]);
  expect(invoke).toHaveBeenCalledWith("drag_tracks", { ids: ["12", "34"] });
});

it("reports native drag errors as readable errors", async () => {
  const { dragTracksToDesktop } = await import("./client");
  invoke.mockRejectedValue("The audio file is missing");
  await expect(dragTracksToDesktop(["12"])).rejects.toThrow("The audio file is missing");
});

/** A drop's data, as WebKitGTK hands it: pathless `File`s and a `text/uri-list`. */
function pathlessDrop(names: string[], uriList: string) {
  const files = names.map((name) => new File([], name));
  return { files, data: { files, getData: (type: string) => (type === "text/uri-list" ? uriList : "") } as unknown as DataTransfer };
}

it("resolves pathless files from the same drop's uri list without asking the host (#576)", async () => {
  const { droppedFilePaths, rememberDroppedFileLocations } = await import("./client");
  const { files, data } = pathlessDrop(
    ["b.mp3", "é #.mp3"],
    "# a comment\r\nfile:///home/dj/Music/%C3%A9%20%23.mp3\r\nfile://localhost/home/dj/Music/b.mp3\r\n",
  );
  rememberDroppedFileLocations(data);
  await expect(droppedFilePaths(files)).resolves.toEqual(["/home/dj/Music/b.mp3", "/home/dj/Music/é #.mp3"]);
  expect(invoke).not.toHaveBeenCalled();
});

it("maps a Windows drive uri and a folder from the uri list", async () => {
  const { droppedFilePaths, rememberDroppedFileLocations } = await import("./client");
  const { files, data } = pathlessDrop(["a.mp3", "Set"], "file:///C:/Users/dj/a.mp3\nfile:///C:/Users/dj/Set/\n");
  rememberDroppedFileLocations(data);
  await expect(droppedFilePaths(files)).resolves.toEqual(["C:\\Users\\dj\\a.mp3", "C:\\Users\\dj\\Set"]);
});

it("matches a decomposed file name to a precomposed uri", async () => {
  const { droppedFilePaths, rememberDroppedFileLocations } = await import("./client");
  const { files, data } = pathlessDrop(["E\u{301}ire.mp3"], "file:///m/%C3%89ire.mp3");
  rememberDroppedFileLocations(data);
  await expect(droppedFilePaths(files)).resolves.toEqual(["/m/\u{c9}ire.mp3"]);
});

it("ignores a uri list that does not account for every dropped file", async () => {
  for (const list of [
    "",
    "file:///m/a.mp3",
    "file:///m/a.mp3\nfile:///m/c.mp3",
    "file:///m/a.mp3\nhttps://example.com/b.mp3",
    "file://nas/share/a.mp3\nfile:///m/b.mp3",
    "file:///m/a.mp3\nfile:///m/a.mp3",
    "file:///m/a.mp3\nfile:///m/b%ZZ.mp3",
  ]) {
    invoke.mockReset();
    invoke.mockRejectedValue(new Error(BASE));
    vi.resetModules();
    const { droppedFilePaths, rememberDroppedFileLocations } = await import("./client");
    const { files, data } = pathlessDrop(["a.mp3", "b.mp3"], list);
    rememberDroppedFileLocations(data);
    await expect(droppedFilePaths(files), list).rejects.toThrow(BASE);
    expect(invoke).toHaveBeenCalledWith("dropped_file_paths", { names: ["a.mp3", "b.mp3"] });
  }
});

it("does not use a uri list for files the page did not drop with it", async () => {
  const { droppedFilePaths, rememberDroppedFileLocations } = await import("./client");
  rememberDroppedFileLocations(pathlessDrop(["a.mp3"], "file:///m/a.mp3").data);
  invoke.mockRejectedValue(new Error(BASE));
  await expect(droppedFilePaths([new File([], "a.mp3")])).rejects.toThrow(BASE);
});

it("remembers nothing for an empty drop or an unreadable data transfer", async () => {
  const { rememberDroppedFileLocations } = await import("./client");
  expect(() => rememberDroppedFileLocations(null)).not.toThrow();
  expect(() => rememberDroppedFileLocations({ files: [] as unknown as FileList, getData: () => "x" })).not.toThrow();
  const throwing = { files: [new File([], "a.mp3")] as unknown as FileList, getData: () => { throw new Error("denied"); } };
  expect(() => rememberDroppedFileLocations(throwing)).not.toThrow();
});
