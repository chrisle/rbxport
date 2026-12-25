import { Modal } from "@/components/Modal";
import { useEffect, useId, useRef, useState } from "react";

import { useTranslation } from "@/i18n";
import type { CatalogInspection, Device } from "@/ipc/types";
import { DeviceCatalogStatus } from "@/views/devices/DevicePanel";
import styles from "./MissingFilesDialog.module.css";

export function PlaylistMigrationDialog({ device, inspection, onChoose }: {
  device: Device;
  inspection: CatalogInspection;
  onChoose: (catalogRevision: string | null) => void;
}) {
  const t = useTranslation();
  const title = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  const live = useRef(false);
  const [working, setWorking] = useState(false);
  const choose = useRef(onChoose);
  choose.current = onChoose;
  useEffect(() => {
    live.current = true;
    const element = dialog.current;
    element?.showModal();
    return () => {
      live.current = false;
      element?.close();
      queueMicrotask(() => { if (!live.current) choose.current(null); });
    };
  }, []);
  return (
    <Modal ref={dialog} className={styles.dialog} aria-labelledby={title}
      onCancel={event => { event.preventDefault(); if (!working) onChoose(null); }}
      onKeyDown={event => event.stopPropagation()}>
      <h2 id={title} className={styles.title}>{t("Review playlists on {device}", { device: device.name })}</h2>
      <p className={styles.summary}>{t("Export will continue after the reviewed playlists are saved and the selected devices are checked again.")}</p>
      <DeviceCatalogStatus device={device} busy={false} initialReview={inspection} onWorking={setWorking}
        onMigrationApplied={onChoose} onRestored={() => {}} />
      <div className={styles.buttons}>
        <button type="button" disabled={working} onClick={() => onChoose(null)}>{t("Cancel export")}</button>
      </div>
    </Modal>
  );
}
