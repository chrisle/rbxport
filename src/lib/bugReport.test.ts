import { afterEach, describe, expect, it, vi } from "vitest";

import { MAX_ATTACHMENT_BYTES, formatBugReportAttachment, readReceipt, submitBugReport } from "./bugReport";

describe("formatBugReportAttachment", () => {
  it("includes the current email and every supplied preference before the diagnostic log", () => {
    const preferences = {
      analysis: { auto: false, mode: "rbxport" },
      advanced: { protectLibrary: true, relocateFolders: ["/Music"] },
    };

    const attachment = formatBugReportAttachment(
      "System information\nrbxport 1.0.0\n\nApplication log\nready\n",
      "  dj@example.com  ",
      preferences,
    );

    const details = attachment.match(/^Report details\n([\s\S]+?)\n\nSystem information/)?.[1];
    expect(details).toBeDefined();
    expect(JSON.parse(details ?? "{}")).toEqual({ email: "dj@example.com", preferences });
    expect(attachment).toMatch(/Report details[\s\S]+System information[\s\S]+Application log/);
  });

  it("keeps a log that fits verbatim", () => {
    const base = `System information\nrbxport 1.0.0\n\nApplication log (latest file)\n${"line\n".repeat(1000)}`;
    expect(formatBugReportAttachment(base, "", {})).toContain(base);
  });

  it("keeps the newest log and marks the omission when the attachment would exceed the limit", () => {
    const header = "System information\nrbxport 1.0.0\n\nApplication log (latest file)\n";
    const log = `${"old line\n".repeat(400_000)}${"é日🎧\n".repeat(50)}newest line\n`;
    const attachment = formatBugReportAttachment(header + log, "dj@example.com", { a: "b" });

    expect(new TextEncoder().encode(attachment).length).toBeLessThanOrEqual(MAX_ATTACHMENT_BYTES);
    expect(attachment).toMatch(/^Report details\n[\s\S]+\n\nSystem information/);
    expect(attachment).toContain("dj@example.com");
    expect(attachment).toMatch(/\[\.\.\. [\d,]+ bytes of older log omitted/);
    expect(attachment.endsWith("newest line\n")).toBe(true);
    expect(attachment).not.toContain("\uFFFD");
  });

  it("records that an optional email was not supplied", () => {
    expect(formatBugReportAttachment("log", "   ", {})).toContain('"email": null');
  });
});

describe("readReceipt", () => {
  it("keeps the issue URL of a report on the app's repository", () => {
    expect(readReceipt({ key: "#42", url: "https://github.com/chrisle/rbxport/issues/42", attachmentAdded: true }))
      .toEqual({ key: "#42", url: "https://github.com/chrisle/rbxport/issues/42", attachmentAdded: true });
  });

  it("accepts a receipt without a URL from an older report service", () => {
    expect(readReceipt({ key: "#42", attachmentAdded: false })).toEqual({ key: "#42", attachmentAdded: false });
  });

  it("drops a URL that is not an issue on the app's repository", () => {
    for (const url of [
      "https://example.com/chrisle/rbxport/issues/42",
      "http://github.com/chrisle/rbxport/issues/42",
      "https://github.com/someone/rbxport/issues/42",
      "https://github.com/chrisle/rbxport/issues/42/../../pulls",
      "https://github.com/chrisle/rbxport/issues/0",
      42,
    ]) {
      expect(readReceipt({ key: "#42", url, attachmentAdded: true })).toEqual({ key: "#42", attachmentAdded: true });
    }
  });

  it("rejects a response that is not a receipt", () => {
    expect(readReceipt(null)).toBeNull();
    expect(readReceipt({ url: "https://github.com/chrisle/rbxport/issues/42" })).toBeNull();
  });
});

describe("submitBugReport", () => {
  afterEach(() => vi.unstubAllGlobals());

  function stubService() {
    const fetch = vi.fn((_url: string, _init: { body: string }) =>
      Promise.resolve(new Response(JSON.stringify({ key: "#42", attachmentAdded: true }), { status: 200 })));
    vi.stubGlobal("fetch", fetch);
    return () => JSON.parse(fetch.mock.calls[0]?.[1].body ?? "null") as Record<string, unknown>;
  }

  it("sends the trimmed email in its own field, apart from the public description", async () => {
    const sent = stubService();
    await submitBugReport({ email: "  dj@example.test ", description: "Playback stopped.", attachment: "", turnstileToken: "t" });
    expect(sent()).toEqual({ email: "dj@example.test", description: "Playback stopped.", attachment: "", turnstileToken: "t" });
  });

  it("does not fall back to creating a report if the Worker rejects the retry method", async () => {
    const fetch = vi.fn((_url: string, _init: { method: string }) =>
      Promise.resolve(Response.json({ error: "Method not allowed." }, { status: 405 })));
    vi.stubGlobal("fetch", fetch);
    await expect(submitBugReport({
      email: "retry@example.test", description: "Retry this report.", attachment: "",
      turnstileToken: "fresh-token", retryReceipt: "fixture-receipt",
    })).rejects.toMatchObject({ message: "Method not allowed.", retryUnavailable: true });
    expect(fetch.mock.calls.map(([, request]) => request.method)).toEqual(["PATCH"]);
  });

  it("sends a blank email as an empty string", async () => {
    const sent = stubService();
    await submitBugReport({ email: "   ", description: "Playback stopped.", attachment: "log", turnstileToken: "t" });
    expect(sent().email).toBe("");
  });
});
