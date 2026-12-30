/**
 * The browser mock of explicit path mappings (#1057): a small fixed library,
 * prefix translation and an in-memory rule list. Deterministic, and it writes
 * nothing: the write returns counts like the real command would.
 */
import type {
  MappedPathChange, MappedPathWritePlan, MappedPathWriteReport, PathMappingPreview, PathMappingsState,
  PathOverlap, PathRoot, PathRule, PathRuleCount, PathTranslation,
} from "./types";

interface FakeTrack { id: string; path: string; cloud?: boolean }

const TRACKS: FakeTrack[] = [
  { id: "m1", path: "E:/Music/House/Alpha.mp3" },
  { id: "m2", path: "E:/Music/House/Bravo.mp3" },
  { id: "m3", path: "E:/Music/Techno/Charlie.mp3" },
  { id: "m4", path: "E:/Music/Techno/Delta.mp3", cloud: true },
  { id: "m5", path: "/Volumes/Old/Set/Echo.mp3" },
  { id: "m6", path: "/Volumes/Old/Set/Foxtrot.mp3" },
  { id: "m7", path: "/Users/mock/Music/Golf.mp3" },
];

/** Local folders whose files "exist" in the mock. */
const EXISTING = ["/Users/mock/Music", "/Users/mock/Imported"];

const slashes = (path: string) => path.replace(/\\/g, "/").replace(/(.)\/+$/, "$1");
const inside = (path: string, root: string) => {
  const p = slashes(path), r = slashes(root);
  return p === r || p.startsWith(`${r}/`);
};
const exists = (path: string) => EXISTING.some((root) => inside(path, root));

function translate(path: string, rules: readonly PathRule[]): { local: string; rule: number } | null {
  let best = -1;
  rules.forEach((rule, index) => {
    if (inside(path, rule.source) && (best < 0 || slashes(rule.source).length > slashes(rules[best]!.source).length)) best = index;
  });
  if (best < 0) return null;
  const rule = rules[best]!;
  return { local: `${slashes(rule.target)}${slashes(path).slice(slashes(rule.source).length)}`, rule: best };
}

function overlapsOf(rules: readonly PathRule[]): PathOverlap[] {
  const found: PathOverlap[] = [];
  for (const broad of rules) for (const narrow of rules) {
    if (broad !== narrow && slashes(broad.source) !== slashes(narrow.source) && inside(narrow.source, broad.source)) found.push({ broad, narrow });
  }
  return found;
}

export function createMockPathMappings() {
  let rules: PathRule[] = [];
  const state = (): PathMappingsState => ({ rules: rules.map((rule) => ({ ...rule })), overlaps: overlapsOf(rules), warning: null });
  const parentOf = (path: string) => slashes(path).replace(/\/[^/]*$/, "");

  const unresolved = () => TRACKS.filter((track) => !exists(track.path) && !translate(track.path, rules));
  const rootOf = (track: FakeTrack) => track.path.startsWith("E:/") ? "E:/Music" : parentOf(track.path);

  const rootsFrom = (tracks: FakeTrack[], keyOf: (track: FakeTrack) => string | null): PathRoot[] => {
    const groups = new Map<string, FakeTrack[]>();
    for (const track of tracks) {
      const key = keyOf(track);
      if (key !== null) groups.set(key, [...(groups.get(key) ?? []), track]);
    }
    return [...groups].sort(([a], [b]) => a.localeCompare(b)).map(([source, members]) => ({
      source, tracks: members.length, missing: members.length, samples: members.slice(0, 2).map((track) => track.path),
    }));
  };

  const planned = () => TRACKS.map((track) => ({ track, mapped: translate(track.path, rules) }))
    .filter((entry): entry is { track: FakeTrack; mapped: { local: string; rule: number } } => entry.mapped !== null);

  return {
    /** `path` as the library shows it, and the part a saved rule put there. */
    shown: (path: string): { path: string; mappedRoot?: string } => {
      const mapped = translate(path, rules);
      return mapped ? { path: mapped.local, mappedRoot: slashes(rules[mapped.rule]!.target) } : { path };
    },
    getPathMappings: (): PathMappingsState => state(),
    discoverPathRoots: (parent?: string | null): PathRoot[] => {
      const candidates = unresolved();
      if (!parent) return rootsFrom(candidates, rootOf);
      const base = slashes(parent);
      return rootsFrom(candidates.filter((track) => inside(track.path, base) && slashes(track.path) !== base), (track) => {
        const rest = slashes(track.path).slice(base.length + 1);
        return rest.includes("/") ? `${base}/${rest.split("/")[0]}` : null;
      });
    },
    previewPathMappings: (draft: PathRule[]): PathMappingPreview => {
      const perRule: PathRuleCount[] = draft.map(() => ({ tracks: 0, found: 0, missing: 0 }));
      const samples: PathTranslation[] = [];
      let mappedFound = 0, mappedMissing = 0, foundBefore = 0, foundAfter = 0;
      for (const track of TRACKS) {
        const before = exists(track.path);
        if (before) foundBefore++;
        const mapped = translate(track.path, draft);
        const now = mapped ? exists(mapped.local) : before;
        if (now) foundAfter++;
        if (!mapped) continue;
        const count = perRule[mapped.rule]!;
        count.tracks++;
        if (now) { count.found++; mappedFound++; } else { count.missing++; mappedMissing++; }
        samples.push({ stored: track.path, local: mapped.local, found: now });
      }
      return {
        total: TRACKS.length, mapped: mappedFound + mappedMissing, mappedFound, mappedMissing,
        foundBefore, missingBefore: TRACKS.length - foundBefore, foundAfter, missingAfter: TRACKS.length - foundAfter,
        samples: samples.slice(0, 5), perRule, overlaps: overlapsOf(draft),
      };
    },
    savePathMappings: (next: PathRule[]): PathMappingsState => {
      const seen = new Set<string>();
      for (const rule of next) {
        if (!rule.source.trim() || !rule.target.trim()) throw Object.assign(new Error("A mapping needs a source and a local folder."), { kind: "invalid" });
        const key = slashes(rule.source).toLowerCase();
        if (seen.has(key)) throw Object.assign(new Error(`Two mappings use the same source: ${rule.source}`), { kind: "invalid" });
        seen.add(key);
      }
      rules = next.map((rule) => ({ source: rule.source, target: rule.target }));
      return state();
    },
    planMappedPathWrite: (): MappedPathWritePlan => {
      const entries = planned();
      const skipped = { noFile: 0, cloudShared: 0, unstorable: 0 };
      const samples: MappedPathChange[] = [];
      let tracks = 0;
      for (const { track, mapped } of entries) {
        if (track.cloud) skipped.cloudShared++;
        else if (!exists(mapped.local)) skipped.noFile++;
        else { tracks++; if (samples.length < 5) samples.push({ id: track.id, before: track.path, after: mapped.local }); }
      }
      return { tracks, samples, skipped };
    },
    writeMappedPaths: (request: { confirm: boolean; backup: boolean; expectedTracks: number }): MappedPathWriteReport => {
      if (!request.confirm) throw Object.assign(new Error("Writing mapped paths needs an explicit confirmation."), { kind: "invalid" });
      const plan = (() => { const entries = planned(); return entries.filter(({ track, mapped }) => !track.cloud && exists(mapped.local)).length; })();
      if (plan !== request.expectedTracks) {
        throw Object.assign(new Error(`The library changed since the plan: expected ${request.expectedTracks} tracks, found ${plan}. Review the plan again.`), { kind: "conflict" });
      }
      return {
        written: plan, skipped: 0, skippedBy: { noFile: 0, cloudShared: 0, unstorable: 0, changed: 0 },
        backup: request.backup ? "/Users/mock/Backups/rbexport-20260101-0000.zip" : null,
      };
    },
  };
}
