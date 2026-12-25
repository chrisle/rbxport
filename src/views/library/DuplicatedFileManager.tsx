import { Modal } from "@/components/Modal";
/**
 * The Duplicated File Manager: File › Display All Duplicated Files.
 *
 * [OBS rekordbox v7 FAQ, "Merge Duplicate Files"] rekordbox lists tracks
 * with the same Title and Artist in a Duplicated File Manager; the user
 * selects tracks and Merge opens Select Representative File. One file stays;
 * the others are deleted from the rekordbox library; the music files are not
 * deleted. [OBS alphatheta-docs platform/rekordbox-auto-relocate.md:68] the
 * menu item sits after Display All Missing Files, and the duplicated-file
 * dialogs refresh each row's missing state (:690-695).
 *
 * [OBS rekordbox 7, static, `DuplicatedFileMergeDialog::merge`] every
 * playlist that holds a merged copy and not the representative gets the
 * representative added; one that already holds it gets nothing more; the
 * copies are then deleted from the collection with their entries.
 * [ASSUME] the representative goes on the end: rekordbox adds it through
 * `ListViewer::addTrackToList`, which takes no position, and no runtime
 * observation has confirmed where it lands. The merge here does the same,
 * as one step of Edit › Undo (#1377), and the confirmation says so. No file
 * on disk is ever deleted.
 *
 * [UNKNOWN] rekordbox's column layout and its per-row controls beyond
 * selection, so the layout here is RBXport's own.
 */
import { useCallback, useEffect, useRef, useState } from "react";

import { getBackend } from "@/ipc/client";
import type { DuplicateGroup, DuplicateTrack, Duplicates } from "@/ipc/types";
import { useTranslation } from "@/i18n";
import styles from "./DuplicatedFileManager.module.css";

/** Groups listed at once; the count over all of them is shown beside it. */
const GROUPS = 100;

/** A track's length as minutes and seconds. */
export function lengthOf(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds));
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, "0")}`;
}

/** The copy a group starts with as its representative: the first whose file is there. */
export function defaultRepresentative(tracks: readonly DuplicateTrack[]): string {
  return (tracks.find((track) => track.present) ?? tracks[0])?.id ?? "";
}

type Choice = { chosen: ReadonlySet<string>; representative: string };

const initialChoice = (group: DuplicateGroup): Choice => ({
  chosen: new Set(group.tracks.map((track) => track.id)),
  representative: defaultRepresentative(group.tracks),
});

const keyOf = (group: DuplicateGroup) => group.tracks.map((track) => track.id).join(",");

export function DuplicatedFileManager({ readOnly, onWrote, onFailed, onClose, onReady }: {
  /** rekordbox holds the library, or Library Protection is on: nothing is written. */
  readOnly: boolean;
  /** A merge was saved: the status line says so and the tree is re-read. */
  onWrote: (said: string) => void;
  onFailed: (said: string) => void;
  onClose: () => void;
  onReady?: () => void;
}) {
  const t = useTranslation();
  const dialog = useRef<HTMLDialogElement>(null);
  const [found, setFound] = useState<Duplicates | null>(null);
  const [choices, setChoices] = useState<ReadonlyMap<string, Choice>>(new Map());
  const [busy, setBusy] = useState(false);
  const failed = useRef(onFailed);
  failed.current = onFailed;

  const scan = useCallback(async () => {
    const backend = await getBackend();
    const next = await backend.findDuplicates(GROUPS);
    setFound(next);
    setChoices((current) => new Map(next.shown.map((group) => [keyOf(group), current.get(keyOf(group)) ?? initialChoice(group)])));
  }, []);

  useEffect(() => {
    const element = dialog.current;
    const previous = document.activeElement;
    element?.showModal();
    if (element?.open) onReady?.();
    return () => {
      element?.close();
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, [onReady]);

  useEffect(() => {
    let live = true;
    scan().catch((error: unknown) => { if (live) failed.current(error instanceof Error ? error.message : String(error)); });
    return () => { live = false; };
  }, [scan]);

  const change = (group: DuplicateGroup, update: (choice: Choice) => Choice) => {
    const key = keyOf(group);
    setChoices((current) => new Map(current).set(key, update(current.get(key) ?? initialChoice(group))));
  };

  const merge = async (group: DuplicateGroup) => {
    const choice = choices.get(keyOf(group)) ?? initialChoice(group);
    const others = group.tracks.filter((track) => choice.chosen.has(track.id) && track.id !== choice.representative);
    if (readOnly || busy || others.length === 0 || !choice.chosen.has(choice.representative)) return;
    setBusy(true);
    try {
      const backend = await getBackend();
      // The confirmation names what leaves and what stays: the tracks go from
      // the library, the representative is added to every playlist that
      // held them, the music files stay, and Undo brings it all back.
      const sure = await backend.confirm(
        t("Merge {count} into the representative file of \"{title}\"? The other copies are removed from the library and from their playlists, and each of those playlists gets the representative added at the end unless it already holds it. The music files stay on disk. Edit > Undo puts the copies back.", {
          count: others.length,
          title: group.title,
        }),
        { yes: t("Merge"), no: t("Cancel"), title: t("Merge Duplicate Files") },
      );
      if (!sure) return;
      await backend.edits.mergeDuplicates(choice.representative, others.map((track) => track.id));
      await scan();
      onWrote(others.length === 1
        ? t("Merged {count} duplicate.", { count: others.length })
        : t("Merged {count} duplicates.", { count: others.length }));
    } catch (error) {
      onFailed(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  const shown = found?.shown ?? [];
  return (
    <Modal
      ref={dialog}
      className={styles.dialog}
      aria-labelledby="duplicated-file-manager-title"
      onCancel={(event) => { event.preventDefault(); onClose(); }}
      onKeyDown={(event) => event.stopPropagation()}
    >
      <h2 id="duplicated-file-manager-title" className={styles.title}>{t("Duplicated File Manager")}</h2>
      <div className={styles.list} aria-label={t("Duplicated files")}>
        {found !== null && shown.length === 0 ? <p className={styles.empty}>{t("No duplicated files.")}</p> : null}
        {shown.map((group) => {
          const choice = choices.get(keyOf(group)) ?? initialChoice(group);
          const others = group.tracks.filter((track) => choice.chosen.has(track.id) && track.id !== choice.representative);
          return (
            <section key={keyOf(group)} className={styles.group} aria-label={`${group.title} ${group.artist}`.trim()}>
              <header className={styles.groupHead}>
                <span className={styles.groupName}>{group.title}{group.artist ? ` — ${group.artist}` : ""}</span>
                <button
                  type="button"
                  disabled={readOnly || busy || others.length === 0 || !choice.chosen.has(choice.representative)}
                  onClick={() => { void merge(group); }}
                >{t("Merge")}</button>
              </header>
              {group.tracks.map((track) => (
                <div key={track.id} className={styles.row} data-missing={!track.present}>
                  <input
                    type="checkbox"
                    aria-label={t("Select {path}", { path: track.path })}
                    checked={choice.chosen.has(track.id)}
                    onChange={(event) => change(group, (current) => {
                      const chosen = new Set(current.chosen);
                      if (event.target.checked) chosen.add(track.id); else chosen.delete(track.id);
                      return { ...current, chosen };
                    })}
                  />
                  <input
                    type="radio"
                    name={`representative-${keyOf(group)}`}
                    aria-label={t("Representative {path}", { path: track.path })}
                    checked={choice.representative === track.id}
                    onChange={() => change(group, (current) => ({
                      chosen: new Set(current.chosen).add(track.id),
                      representative: track.id,
                    }))}
                  />
                  <span className={styles.path} title={track.path}>{track.path}</span>
                  <span className={styles.length}>{lengthOf(track.durationSec)}</span>
                  <span className={styles.flag}>{track.present ? "" : t("Missing")}</span>
                </div>
              ))}
            </section>
          );
        })}
      </div>
      <footer className={styles.footer}>
        <span className={styles.count}>
          {found === null ? "" : t("{groups} groups, {extra} extra copies", { groups: found.groups, extra: found.extra })}
        </span>
        <button type="button" onClick={onClose}>{t("OK")}</button>
      </footer>
    </Modal>
  );
}
