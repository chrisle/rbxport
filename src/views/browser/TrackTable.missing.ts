import { useEffect, useMemo, useState } from "react";
import { getBackend } from "@/ipc/client";
import type { RowDto } from "@/ipc/types";
import { reportPlaylistError } from "@/store/useTrackPlaylists";

export type MissingState = "none" | "some" | "all";

/**
 * [OBS rekordbox 7.2.19] The browser's short menu (0x100115764) requires
 * every selected row to be missing. The Track menu (0x1003dc540) needs
 * just one. Stop asking for off-screen rows as soon as both are known.
 */
export async function classifySelection(
  ids: ReadonlySet<string>,
  cached: ReadonlyMap<string, Pick<RowDto, "missing">>,
  fetch: (ids: string[]) => Promise<readonly unknown[]>,
  current: () => boolean,
): Promise<MissingState | null> {
  const unseen = [...ids].filter(id => !cached.has(id));
  let missing = 0;
  for (const row of cached.values()) if (row.missing) missing++;
  let present = cached.size - missing;
  for (let at = 0; at < unseen.length; at += 128) {
    if (missing && present) break;
    if (!current()) return null;
    const page = unseen.slice(at, at + 128);
    const count = (await fetch(page)).length;
    missing += count;
    present += page.length - count;
  }
  return missing === 0 ? "none" : present ? "some" : "all";
}

export function useMissingSelection(
  ids: ReadonlySet<string>, cached: ReadonlyMap<string, Pick<RowDto, "missing">>, owner: string, enabled: boolean,
): MissingState | null {
  const request = useMemo(() => ({ ids, owner }), [ids, owner]);
  const [result, setResult] = useState<{ request: object; state: MissingState }>();
  let missing = 0;
  for (const row of cached.values()) if (row.missing) missing++;
  const known = !enabled || !ids.size ? "none" : missing && missing < cached.size ? "some"
    : cached.size === ids.size ? (missing ? "all" : "none") : null;
  const answer = known ?? (request === result?.request ? result.state : null);
  useEffect(() => {
    if (answer !== null) return;
    let live = true;
    void getBackend().then(backend =>
      classifySelection(ids, cached, page => backend.relocationTargets(page), () => live),
    ).then(state => {
      if (live && state) setResult({ request, state });
    }).catch(error => {
      if (!live) return;
      setResult({ request, state: "none" });
      reportPlaylistError(error);
    });
    return () => { live = false; };
  }, [answer, ids, cached, request]);
  return answer;
}
