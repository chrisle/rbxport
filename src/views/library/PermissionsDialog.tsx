import { useEffect, useRef, useState } from "react";

import { Modal } from "@/components/Modal";
import { useTranslation } from "@/i18n";
import type { Permission, PermissionAccess } from "@/ipc/types";
import styles from "./PermissionsDialog.module.css";

type Progress = PermissionAccess | "asking";

/**
 * Asks for macOS's permissions on the first launch, one after another, so
 * none of them interrupts loading a track or turning LINK on later.
 *
 * macOS shows each question itself; this says what is coming and why, and
 * where to change a refusal. Nothing here is required: Not Now leaves macOS
 * to ask when each is first needed.
 */
export function PermissionsDialog({ wanted, onRequest, onOpenSettings, onDone }: {
  wanted: readonly Permission[];
  onRequest: (permission: Permission) => Promise<PermissionAccess>;
  onOpenSettings: (permission: Permission) => Promise<void>;
  onDone: () => void;
}) {
  const t = useTranslation();
  const [progress, setProgress] = useState<Partial<Record<Permission, Progress>>>({});
  const [busy, setBusy] = useState(false);
  const live = useRef(true);
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    live.current = true;
    const element = dialog.current;
    element?.showModal();
    return () => {
      live.current = false;
      element?.close();
    };
  }, []);

  const about: Record<Permission, { name: string; reason: string }> = {
    folders: {
      name: t("Desktop, Documents, Downloads and Music folders"),
      reason: t("To play, analyze and export the music you keep there."),
    },
    drives: {
      name: t("External and network drives"),
      reason: t("To export to USB drives and play music stored on other drives."),
    },
    network: {
      name: t("Local network"),
      reason: t("To connect to CDJs, XDJs and mixers with LINK."),
    },
  };

  const denied = wanted.filter((permission) => progress[permission] === "denied");
  const ask = async (permissions: readonly Permission[]) => {
    setBusy(true);
    let refused = false;
    for (const permission of permissions) {
      setProgress((now) => ({ ...now, [permission]: "asking" }));
      const access = await onRequest(permission).catch((): PermissionAccess => "unknown");
      if (!live.current) return;
      refused ||= access === "denied";
      setProgress((now) => ({ ...now, [permission]: access }));
    }
    setBusy(false);
    if (!refused) onDone();
  };

  const status = (state: Progress | undefined) => {
    if (state === "asking") return t("Waiting for your answer…");
    if (state === "allowed") return t("Allowed");
    if (state === "denied") return t("Not allowed");
    return "";
  };

  return (
    <Modal ref={dialog} className={styles.dialog} aria-labelledby="permissions-title"
      aria-describedby="permissions-text"
      onCancel={(event) => event.preventDefault()}
      onKeyDown={(event) => event.stopPropagation()}>
      <h2 id="permissions-title" className={styles.title}>{t("Allow access on this Mac")}</h2>
      <p id="permissions-text" className={styles.text}>
        {t("macOS will ask you about each of these. Click Allow so RBXport can use them.")}
      </p>
      <ul className={styles.list}>
        {wanted.map((permission) => (
          <li key={permission} className={styles.item} data-permission={permission}>
            <div className={styles.about}>
              <span>{about[permission].name}</span>
              <span className={styles.reason}>{about[permission].reason}</span>
            </div>
            <div className={styles.state}>
              <span role="status">{status(progress[permission])}</span>
              {progress[permission] === "denied" ? (
                <button type="button" onClick={() => { void onOpenSettings(permission).catch(() => undefined); }}>
                  {t("Open System Settings")}
                </button>
              ) : null}
            </div>
          </li>
        ))}
      </ul>
      <div className={styles.buttons}>
        <button type="button" disabled={busy} autoFocus
          onClick={() => { void ask(denied.length > 0 ? denied : wanted); }}>
          {denied.length > 0 ? t("Try Again") : t("Allow Access")}
        </button>
        <button type="button" onClick={onDone}>{denied.length > 0 ? t("Done") : t("Not Now")}</button>
      </div>
    </Modal>
  );
}
