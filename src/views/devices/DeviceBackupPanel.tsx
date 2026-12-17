import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { useTranslation } from "@/i18n";
import { getBackend } from "@/ipc/client";
import type { Device, LocalDeviceBackups } from "@/ipc/types";
import { errorMessage } from "@/lib/errorMessage";
import styles from "./DevicePanel.module.css";

export function DeviceBackupPanel({ device, busy, onRestored }: {
  device: Device;
  busy: boolean;
  onRestored: () => void;
}) {
  const t = useTranslation();
  const [open, setOpen] = useState(false);
  const [data, setData] = useState<LocalDeviceBackups | null>(null);
  const [working, setWorking] = useState(false);
  const [selected, setSelected] = useState("");
  const [audioFolder, setAudioFolder] = useState<string | null>(null);
  const [problem, setProblem] = useState("");
  const [message, setMessage] = useState("");
  const active = useRef(false);
  const inFlight = useRef(false);
  const { path, volumeId } = device;

  useLayoutEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);

  const update = (next: LocalDeviceBackups) => {
    setData(next);
    setSelected((id) => next.backups.some((backup) => backup.id === id) ? id : next.backups[0]?.id ?? "");
  };

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setProblem("");
    void getBackend()
      .then((backend) => backend.deviceLibraryBackups(path, volumeId))
      .then((next) => { if (!cancelled && !inFlight.current) update(next); })
      .catch((error: unknown) => { if (!cancelled && !inFlight.current) setProblem(t(errorMessage(error))); });
    return () => { cancelled = true; };
  }, [open, path, t, volumeId]);

  const perform = async (action: "enable" | "disable" | "backup" | "restore" | "folder") => {
    if (inFlight.current || busy || device.busy || device.accessDenied) return;
    inFlight.current = true;
    setWorking(true);
    setProblem("");
    setMessage("");
    try {
      const backend = await getBackend();
      if (!active.current) return;
      switch (action) {
        case "enable":
        case "disable":
          await backend.setDeviceLibraryBackupOnEject(path, volumeId, action === "enable");
          break;
        case "backup":
          await backend.backupDeviceLibrary(path, volumeId);
          if (active.current) setMessage(t("Device library backup saved."));
          break;
        case "folder": {
          const folder = await backend.pickFolder(t("Choose the original device music folder"));
          if (folder && active.current) setAudioFolder(folder);
          return;
        }
        case "restore": {
          const revision = await backend.previewDeviceCatalogRestore(path, volumeId);
          if (!active.current || !await backend.confirm(t("Replace the device library on {device} with this backup?", { device: device.name }), {
            yes: t("Restore"), no: t("Cancel"),
          }) || !active.current) return;
          await backend.restoreDeviceLibrary(path, volumeId, selected, revision, audioFolder);
          if (active.current) {
            setMessage(t("Device library restored."));
            onRestored();
          }
          break;
        }
      }
      if (active.current) {
        const next = await backend.deviceLibraryBackups(path, volumeId);
        if (active.current) update(next);
      }
    } catch (error) {
      if (active.current) setProblem(t(errorMessage(error)));
    } finally {
      inFlight.current = false;
      if (active.current) setWorking(false);
    }
  };

  const disabled = busy || device.busy || device.accessDenied || working;
  const latest = data?.backups.find((backup) => backup.currentDevice);
  const date = (seconds: number) => new Date(seconds * 1000).toLocaleString();
  return (
    <details className={styles.catalogStatus} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>{t("Device library backup")}</summary>
      {open && <>
        {data && <>
          <label>
            <input type="checkbox" checked={data.onEject} disabled={disabled}
              onChange={(event) => void perform(event.currentTarget.checked ? "enable" : "disable")} />
            {t("Back up before ejecting in RBXport")}
          </label>
          <p>{latest ? t("Last backup · {date}", { date: date(latest.createdUnixSeconds) }) : t("No backup for this device yet.")}</p>
          <button type="button" className={styles.button} disabled={disabled}
            onClick={() => void perform("backup")}>{t("Back up device library")}</button>
          {data.backups.length > 0 && <div>
            <label>
              {t("Restore from a local backup")}
              <select value={selected} disabled={disabled} onChange={(event) => setSelected(event.currentTarget.value)}>
                {data.backups.map((backup) => (
                  <option key={backup.id} value={backup.id}>{t("{device} · {date}", { device: backup.deviceName, date: date(backup.createdUnixSeconds) })}</option>
                ))}
              </select>
            </label>
            <p>{t("Restore uses the original audio. If needed, choose a copy of the original device’s music folders.")}</p>
            <button type="button" className={styles.button} disabled={disabled}
              onClick={() => void perform("folder")}>{t("Choose audio folder")}</button>
            {audioFolder && <>
              <span title={audioFolder}>{audioFolder}</span>
              <button type="button" className={styles.button} disabled={disabled}
                onClick={() => setAudioFolder(null)}>{t("Clear audio folder")}</button>
            </>}
            <button type="button" className={styles.button} disabled={disabled || !selected}
              onClick={() => void perform("restore")}>{t("Restore device library")}</button>
          </div>}
        </>}
        {!data && !problem && <p role="status">{t("Checking for local device backups…")}</p>}
        {working && <p role="status">{t("Working on the device backup…")}</p>}
        {message && <p role="status">{message}</p>}
        {problem && <p role="alert">{problem}</p>}
      </>}
    </details>
  );
}
