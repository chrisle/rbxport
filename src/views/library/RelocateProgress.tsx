import { Modal } from "@/components/Modal";
import { useEffect, useImperativeHandle, useRef, useState, type Ref } from "react";
import { useTranslation } from "@/i18n";
import { getBackend } from "@/ipc/client";
import type { RelocateProgress } from "@/ipc/types";
import styles from "./RelocateProgress.module.css";

export type Search = <T>(work: () => Promise<T>) => Promise<T>;

// [OBS 7.2.19 UpdateMissingFiles] Keep quick searches in the status bar.
// Only the progress window re-renders for each new path on a slow drive.
export function RelocateWindow({ ref }: { ref: Ref<Search> }) {
  const t = useTranslation();
  const dialog = useRef<HTMLDialogElement>(null);
  const [progress, setProgress] = useState<RelocateProgress>();
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState(false);
  useImperativeHandle(ref, () => async <T,>(work: () => Promise<T>): Promise<T> => {
    const backend = await getBackend();
    let current: RelocateProgress | undefined;
    let visible = false;
    const stop = backend.onRelocateProgress(next => {
      if (current && current.id !== next.id) return;
      current = next;
      if (visible) setProgress(next);
    });
    const delay = window.setTimeout(() => {
      visible = true;
      setProgress(current);
    }, 5000);
    try {
      await stop.ready;
      return await work();
    } finally {
      window.clearTimeout(delay);
      stop();
      setProgress(undefined);
      setStopping(false);
      setError(false);
    }
  }, []);
  const active = progress !== undefined;
  useEffect(() => {
    const element = dialog.current;
    if (!active || !element) return;
    element.showModal();
    return () => element.close();
  }, [active]);
  if (!progress) return null;
  const { saving, done, total, path, id } = progress;
  const cancel = () => {
    if (saving || stopping) return;
    setStopping(true);
    void getBackend().then(backend => backend.cancelAutoRelocate(id)).catch(() => {
      setStopping(false);
      setError(true);
    });
  };
  const title = saving ? t("Saving...") : t("Searching...");
  return (
    <Modal className={styles.window} ref={dialog} aria-label={title} data-relocate-progress=""
      onCancel={event => { event.preventDefault(); cancel(); }}>
      <header>{title}</header>
      <progress aria-label={title} max={Math.max(1, total - 1)}
        value={saving || total < 2 ? undefined : done} />
      <div title={path}>{path}</div>
      {error ? <span role="alert">{t("Could not stop the search. Try again.")}</span> : null}
      <button type="button" disabled={saving || stopping} onClick={cancel}>
        {stopping ? t("Cancelling...") : t("Cancel")}
      </button>
    </Modal>
  );
}
