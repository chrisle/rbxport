import { useCallback, useEffect, useState } from "react";

import { getBackend } from "@/ipc/client";
import type { Permission } from "@/ipc/types";

/** Set once the first launch has asked, whatever was answered. */
export const PERMISSIONS_ASKED_KEY = "rbxport.permissionsAsked";

function asked(): boolean {
  try {
    return localStorage.getItem(PERMISSIONS_ASKED_KEY) === "1";
  } catch {
    return false;
  }
}

/**
 * The macOS permissions the first launch still has to ask for.
 *
 * `settled` is false until that is known and done. LINK does not join by
 * itself before then: its first sends are what make macOS ask, and they fail
 * while the question is on screen.
 */
export function usePermissions(): { wanted: readonly Permission[]; settled: boolean; finish: () => void } {
  const [wanted, setWanted] = useState<readonly Permission[]>([]);
  const [settled, setSettled] = useState(asked);

  useEffect(() => {
    if (settled) return;
    let live = true;
    void getBackend()
      .then((backend) => backend.permissionsWanted())
      .catch((): Permission[] => [])
      .then((found) => {
        if (!live) return;
        if (found.length === 0) setSettled(true);
        else setWanted(found);
      });
    return () => { live = false; };
  }, [settled]);

  const finish = useCallback(() => {
    try {
      localStorage.setItem(PERMISSIONS_ASKED_KEY, "1");
    } catch {
      // Without storage the next launch asks again; macOS answers at once
      // for anything already decided.
    }
    setWanted([]);
    setSettled(true);
  }, []);

  return { wanted, settled, finish };
}
