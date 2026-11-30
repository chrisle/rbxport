import { useEffect, useState } from "react";
import { getBackend } from "@/ipc/client";
import type { ExportProgress } from "@/ipc/types";
import { isExportActive } from "@/lib/exportProgress";

export function exportPercent(progress: ExportProgress): number {
  return progress.state === "done" ? 100 : progress.total > 0
    ? Math.min(99, Math.max(0, Math.floor(progress.done / progress.total * 100))) : 0;
}

/** All windows follow the backend job, independently of the initiating view. */
export function useExportProgress() {
  const [jobs, setJobs] = useState<ReadonlyMap<string, ExportProgress>>(new Map());
  useEffect(() => {
    let live = true;
    let batchStarted = false;
    let stop: (() => void) | undefined;
    void getBackend().then(async backend => {
      if (!live) return;
      const updated = new Set<string>();
      const subscription = backend.onExportProgress(progress => {
        updated.add(progress.path);
        if (progress.state === "preparing") batchStarted = true;
        if (live) setJobs(current => {
          const previous = current.get(progress.path);
          if (previous?.jobId && progress.jobId) {
            if (Number(previous.jobId) > Number(progress.jobId)) return current;
            if (previous.jobId === progress.jobId && (previous.sequence ?? 0) >= (progress.sequence ?? 0)) return current;
          }
          const active = [...current.values()].some(isExportActive);
          const next = progress.state === "preparing" && !active ? new Map<string, ExportProgress>() : new Map(current);
          return next.set(progress.path, progress);
        });
      });
      stop = subscription;
      // Wait for native listening to begin so an export that completes
      // during registration appears in the snapshot or delivers its event.
      if (subscription.ready) await subscription.ready.catch(() => {});
      if (!live) return;
      const snapshot = await backend.exportProgress();
      if (live) setJobs(current => {
        // A preparing event is newer than this startup snapshot. Merging
        // the snapshot would resurrect terminal jobs from the prior batch
        // and make one selected stick read as two in the aggregate meter.
        if (batchStarted) return current;
        const next = new Map(current);
        for (const job of snapshot) if (!updated.has(job.path)) next.set(job.path, job);
        return next;
      });
    }).catch(() => {});
    return () => { live = false; stop?.(); };
  }, []);
  return jobs;
}
