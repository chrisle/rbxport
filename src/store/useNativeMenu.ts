import { useEffect, useRef, useState } from "react";
import { getBackend } from "@/ipc/client";
import { nativeMenuLabels } from "@/lib/nativeMenu";

/** Main window owns the menu; serialize language and active key updates together. */
export function useNativeMenu(t: (source: string) => string, releasedKey: string): boolean {
  const pending = useRef(Promise.resolve());
  const [applied, setApplied] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    pending.current = pending.current.catch(() => undefined).then(async () => {
      if (!live) return;
      const backend = await getBackend();
      if (!live) return;
      await backend.setMenuLabels(nativeMenuLabels(t), releasedKey === "" ? [] : releasedKey.split(","));
      if (live) setApplied(releasedKey);
    }).catch(() => undefined);
    return () => { live = false; };
  }, [t, releasedKey]);
  return applied === releasedKey;
}
