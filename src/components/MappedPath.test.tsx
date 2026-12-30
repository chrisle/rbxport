import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";

import { MappedPath } from "./MappedPath";

const marked = (path: string, root?: unknown) =>
  /<span[^>]*data-mapped[^>]*>([^<]*)<\/span>([^<]*)/.exec(renderToStaticMarkup(<MappedPath path={path} root={root} />))?.slice(1);

it("marks the mapped folder and leaves the rest of the path", () => {
  expect(marked("/Volumes/rekordbox/RB/_2026-11/a.mp3", "/Volumes/rekordbox/RB")).toEqual(["/Volumes/rekordbox/RB", "/_2026-11/a.mp3"]);
});

it("marks nothing without a mapping, or for a path the mapping does not start", () => {
  for (const root of [undefined, null, "", "/Volumes/Other"]) expect(marked("/Volumes/rekordbox/RB/a.mp3", root)).toBeUndefined();
  expect(renderToStaticMarkup(<MappedPath path="/Volumes/rekordbox/RB/a.mp3" />)).toBe("/Volumes/rekordbox/RB/a.mp3");
});
