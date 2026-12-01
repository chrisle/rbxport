import { useEffect, useRef, useState } from "react";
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

function replaceWithSnapshot(current: ReadonlyMap<string, ExportProgress>, snapshot: ExportProgress[]) {
  return new Map(snapshot.map(job => {
    const previous = current.get(job.path);
    // Retain the progress object so an unchanged snapshot does not reset the details timer.
    if (job.jobId && previous?.jobId === job.jobId && previous.sequence === job.sequence) {
      return [job.path, previous];
    }
    return [job.path, job];
  }));
}

function reconcileVisibleJobs(
  current: ReadonlyMap<string, ExportProgress>,
  atRequest: ReadonlyMap<string, ExportProgress>,
  snapshot: ExportProgress[],
) {
  const native = new Map(snapshot.map(job => [job.path, job]));
  const newestJobId = snapshot.reduce((latest, job) => Math.max(latest, Number(job.jobId) || 0), 0);
  let next: Map<string, ExportProgress> | undefined;
  for (const [path, previous] of current) {
    const job = native.get(path);
    if (job && (progressOrder(job, previous) ?? 0) > 0) {
      next ??= new Map(current);
      next.set(path, job);
    } else if (!job && previous.jobId && isExportActive(previous) &&
               atRequest.get(path) === previous && Number(previous.jobId) < newestJobId) {
      // A nonempty later batch can replace an export whose terminal event
      // never arrived. Retire the old row without reporting a result.
      next ??= new Map(current);
      next.delete(path);
    }
  }
  return next ?? current;
}

/** All windows follow the backend job, independently of the initiating view. */
export function useExportProgress() {
  const [jobs, setJobs] = useState<ReadonlyMap<string, ExportProgress>>(new Map());
  const visibleJobs = useRef(jobs);
  const [snapshotMode, setSnapshotMode] = useState<"listening" | "fallback" | null>(null);
  const hasActiveJobs = [...jobs.values()].some(isExportActive);
  useEffect(() => { visibleJobs.current = jobs; }, [jobs]);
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
      const snapshot = await backend.exportProgress().catch(() => undefined);
      if (!live) return;
      if (snapshot) setJobs(current => {
        if (!listening) return replaceWithSnapshot(current, snapshot);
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
      setSnapshotMode(listening ? "listening" : "fallback");
    }).catch(() => {});
    return () => {
      live = false;
      stop?.();
    };
  }, []);
  useEffect(() => {
    if (!hasActiveJobs || snapshotMode === null) return;
    let live = true;
    const refresh = async () => {
      const atRequest = visibleJobs.current;
      const snapshot = await getBackend().then(backend => backend.exportProgress()).catch(() => undefined);
      if (!live) return;
      if (snapshot) setJobs(current => snapshotMode === "fallback"
        ? replaceWithSnapshot(current, snapshot)
        : reconcileVisibleJobs(current, atRequest, snapshot));
      retry = window.setTimeout(() => void refresh(), 1000);
    };
    let retry = window.setTimeout(() => void refresh(), 1000);
    return () => {
      live = false;
      window.clearTimeout(retry);
    };
  }, [hasActiveJobs, snapshotMode]);

  return jobs;
}
