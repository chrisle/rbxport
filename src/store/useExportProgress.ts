import { useEffect, useState } from "react";
import { getBackend } from "@/ipc/client";
import type { ExportProgress } from "@/ipc/types";
import { isExportActive } from "@/lib/exportProgress";

export function exportPercent(progress: ExportProgress): number {
  return progress.state === "done" ? 100 : progress.total > 0
    ? Math.min(99, Math.max(0, Math.floor(progress.done / progress.total * 100))) : 0;
}

function progressOrder(incoming: ExportProgress, previous: ExportProgress): number | undefined {
  if (!incoming.jobId || !previous.jobId) return undefined;
  return incoming.jobId === previous.jobId
    ? (incoming.sequence ?? 0) - (previous.sequence ?? 0)
    : Number(incoming.jobId) - Number(previous.jobId);
}

/** All windows follow the backend job, independently of the initiating view. */
export function useExportProgress() {
  const [jobs, setJobs] = useState<ReadonlyMap<string, ExportProgress>>(new Map());
  useEffect(() => {
    let live = true;
    let batchStarted = false;
    let stop: (() => void) | undefined;
    let retry: number | undefined;
    void getBackend().then(async backend => {
      if (!live) return;
      const updated = new Set<string>();
      const subscription = backend.onExportProgress(progress => {
        updated.add(progress.path);
        if (progress.state === "preparing") batchStarted = true;
        if (live) setJobs(current => {
          const previous = current.get(progress.path);
          if (previous && (progressOrder(progress, previous) ?? 1) <= 0) return current;
          const active = [...current.values()].some(isExportActive);
          const next = progress.state === "preparing" && !active ? new Map<string, ExportProgress>() : new Map(current);
          return next.set(progress.path, progress);
        });
      });
      stop = subscription;
      // Wait for native listening to begin so an export that completes
      // during registration appears in the snapshot or delivers its event.
      const listening = subscription.ready
        ? await subscription.ready.then(() => true, () => false)
        : true;
      if (!live) return;
      if (!listening) {
        // A single snapshot can leave a finished export looking active.
        // Follow native snapshots until any visible export has finished.
        let hasActiveJobs = false;
        const refresh = async () => {
          const snapshot = await backend.exportProgress().catch(() => undefined);
          if (!live) return;
          if (snapshot) {
            setJobs(current => new Map(snapshot.map(job => {
              const previous = current.get(job.path);
              // The details timer starts from the last actual progress event.
              if (job.jobId && previous?.jobId === job.jobId && previous.sequence === job.sequence) {
                return [job.path, previous];
              }
              return [job.path, job];
            })));
            hasActiveJobs = snapshot.some(isExportActive);
          }
          if (hasActiveJobs) retry = window.setTimeout(() => void refresh(), 1000);
        };
        await refresh();
        return;
      }
      const snapshot = await backend.exportProgress();
      if (live) setJobs(current => {
        const next = new Map(current);
        for (const job of snapshot) {
          const previous = current.get(job.path);
          // Once a batch starts, do not bring back unseen jobs from a prior
          // batch. A newer snapshot for a known job can still complete it.
          if ((!batchStarted && !updated.has(job.path)) ||
              (previous && (progressOrder(job, previous) ?? 0) > 0)) {
            next.set(job.path, job);
          }
        }
        return next;
      });
    }).catch(() => {});
    return () => {
      live = false;
      stop?.();
      window.clearTimeout(retry);
    };
  }, []);
  return jobs;
}
