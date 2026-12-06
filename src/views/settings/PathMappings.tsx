/**
 * Path mappings (#1057): explicit rules that say where a stored source root
 * lives on this computer. They are kept in a machine-local file by the
 * backend, applied only here, and never change the stored library paths; only
 * the separate, confirmed "Write mapped paths to library…" action writes.
 */
import { useEffect, useRef, useState } from "react";

import { getBackend } from "@/ipc/client";
import type { PathMappingPreview, PathMappingsState, PathOverlap, PathRoot, PathRule } from "@/ipc/types";
import { useTranslation } from "@/i18n";
import { errorMessage } from "@/lib/errorMessage";
import { refusal } from "@/lib/menu";
import { Button, Note, Section, Sub } from "./controls";
import { PathMappingWriteDialog } from "./PathMappingWriteDialog";
import styles from "./PathMappings.module.css";

type Translate = ReturnType<typeof useTranslation>;

/** The comparison form of a source: slashes, no trailing slash, case folded. */
export const sourceKey = (path: string): string => path.trim().replace(/\\/g, "/").replace(/(.)\/+$/, "$1").toLowerCase();

interface Editor { index: number | null; source: string; target: string }

export interface PathMappingsProps {
  /** The library is read-only (rekordbox running) or Library Protection is on. */
  readOnly: boolean;
  protectedLibrary: boolean;
  /** The native folder dialog; the backend's by default. */
  pickFolder?: (title: string) => Promise<string | null>;
}

export function PathMappings({ readOnly, protectedLibrary, pickFolder }: PathMappingsProps) {
  const t = useTranslation();
  const [saved, setSaved] = useState<PathMappingsState | null>(null);
  const [rules, setRules] = useState<PathRule[]>([]);
  const [preview, setPreview] = useState<PathMappingPreview | null>(null);
  const [previewOpen, setPreviewOpen] = useState(false);
  const [editor, setEditor] = useState<Editor | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [writeOpen, setWriteOpen] = useState(false);
  const request = useRef(0);

  useEffect(() => {
    let live = true;
    void getBackend().then((backend) => backend.getPathMappings()).then((state) => {
      if (!live) return;
      setSaved(state);
      setRules(state.rules);
    }).catch((e: unknown) => { if (live) setError(errorMessage(e)); });
    return () => { live = false; };
  }, []);

  // The draft's preview follows the draft, so overlaps and per-rule counts are
  // shown before anything is saved. It reads; it never saves or writes.
  useEffect(() => {
    const mine = ++request.current;
    if (rules.length === 0) { setPreview(null); return; }
    void getBackend().then((backend) => backend.previewPathMappings(rules)).then((result) => {
      if (mine === request.current) setPreview(result);
    }).catch((e: unknown) => { if (mine === request.current) { setPreview(null); setError(errorMessage(e)); } });
  }, [rules]);

  const dirty = saved === null || JSON.stringify(saved.rules) !== JSON.stringify(rules);
  const overlaps: PathOverlap[] = rules.length === 0 ? [] : preview?.overlaps ?? (dirty ? [] : saved?.overlaps ?? []);

  const save = async () => {
    setBusy(true); setError(""); setMessage("");
    try {
      const keys = rules.map((rule) => sourceKey(rule.source));
      if (new Set(keys).size !== keys.length) throw new Error(t("Two mappings use the same source folder."));
      const backend = await getBackend();
      const state = await backend.savePathMappings(rules);
      setSaved(state);
      setRules(state.rules);
      setMessage(t("Mappings saved and applied on this computer. Stored library paths were not changed."));
    } catch (e) { setError(errorMessage(e)); }
    finally { setBusy(false); }
  };

  const commit = (edit: Editor) => {
    const key = sourceKey(edit.source);
    if (!edit.source.trim() || !edit.target.trim()) { setError(t("Choose a source folder and a local folder.")); return; }
    if (rules.some((rule, index) => index !== edit.index && sourceKey(rule.source) === key)) {
      setError(t("A mapping for this source folder already exists."));
      return;
    }
    const rule = { source: edit.source.trim(), target: edit.target.trim() };
    setRules((all) => edit.index === null ? [...all, rule] : all.map((one, index) => index === edit.index ? rule : one));
    setEditor(null); setError(""); setMessage("");
  };

  const counts = preview?.perRule;
  const canWrite = !readOnly && !dirty && (saved?.rules.length ?? 0) > 0;
  return <Section title={t("Path mappings")}>
    <Note>{t("Mappings are local and non-destructive. Stored library paths are not changed, and mappings apply only on this computer.")}</Note>
    <Note>{t("Automatic mapping keeps working for everything a mapping does not cover.")}</Note>
    {saved?.warning ? <Note failed>{saved.warning}</Note> : null}
    {error ? <Note failed>{error}</Note> : null}
    {message ? <Note>{message}</Note> : null}
    <div className={styles.box}>
      {rules.length === 0 ? <p className={styles.dim}>{t("No mappings. Automatic mapping is used for every track.")}</p> : <ul className={styles.list} aria-label={t("Path mappings")}>
        {rules.map((rule, index) => <li key={`${rule.source}-${index}`} className={styles.rule}>
          <span className={styles.ruleText}>
            <span><strong>{rule.source}</strong> <span className={styles.arrow} aria-hidden>→</span> {rule.target}</span>
            {counts?.[index] ? <span className={styles.dim}>{t("{tracks} tracks: {found} found, {missing} missing", { ...counts[index] })}</span> : null}
          </span>
          <span className={styles.buttons}>
            <Button disabled={busy} onClick={() => { setError(""); setEditor({ index, ...rule }); }}>{t("Edit")}</Button>
            <Button disabled={busy} onClick={() => { setRules((all) => all.filter((_, at) => at !== index)); setError(""); setMessage(""); }}>{t("Remove")}</Button>
          </span>
        </li>)}
      </ul>}
      {overlaps.length > 0 ? <div role="group" aria-label={t("Overlapping mappings")}>
        <Sub>{t("Overlapping mappings")}</Sub>
        <p className={styles.warn}>{t("When one mapping's source is inside another's, the more specific (narrower) mapping wins for its tracks. The broader mapping covers the rest.")}</p>
        <ul className={styles.list}>
          {overlaps.map((overlap) => <li key={`${overlap.broad.source}>${overlap.narrow.source}`}>
            {t("{narrow} wins over {broad}", { narrow: `${overlap.narrow.source} → ${overlap.narrow.target}`, broad: `${overlap.broad.source} → ${overlap.broad.target}` })}
          </li>)}
        </ul>
      </div> : null}
      {editor ? <MappingEditor t={t} editor={editor} onChange={setEditor} onCommit={commit} onCancel={() => { setEditor(null); setError(""); }} pickFolder={pickFolder} /> : null}
      <div className={styles.buttons}>
        <Button disabled={busy || editor !== null} onClick={() => { setError(""); setMessage(""); setEditor({ index: null, source: "", target: "" }); }}>{t("Add mapping…")}</Button>
        <Button disabled={busy || rules.length === 0} onClick={() => setPreviewOpen((open) => !open)}>{t("Preview")}</Button>
        <Button disabled={busy || !dirty} onClick={() => { void save(); }}>{t("Save and apply")}</Button>
      </div>
      {previewOpen && preview ? <PreviewPanel t={t} preview={preview} /> : null}
      <Sub>{t("Stored paths")}</Sub>
      <p className={styles.dim}>{t("Writing the mapped paths into the library is a separate step. It changes the stored paths, asks you to confirm first, and Edit > Undo can reverse it.")}</p>
      {readOnly ? <Note failed>{t(refusal(protectedLibrary))}</Note> : null}
      {!readOnly && dirty && rules.length > 0 ? <Note>{t("Save and apply your changes before writing them to the library.")}</Note> : null}
      <div className={styles.buttons}>
        <Button disabled={!canWrite} onClick={() => setWriteOpen(true)}>{t("Write mapped paths to library…")}</Button>
      </div>
    </div>
    {writeOpen ? <PathMappingWriteDialog readOnly={readOnly} protectedLibrary={protectedLibrary} onClose={() => setWriteOpen(false)} /> : null}
  </Section>;
}

function PreviewPanel({ t, preview }: { t: Translate; preview: PathMappingPreview }) {
  return <section aria-label={t("Preview")} className={styles.box}>
    <p>{t("This is a preview of the unsaved mappings. Nothing is saved or changed until you choose Save and apply.")}</p>
    <table className={styles.counts}>
      <thead><tr><th /><th>{t("Before")}</th><th>{t("After")}</th></tr></thead>
      <tbody>
        <tr><th>{t("Found")}</th><td>{preview.foundBefore}</td><td>{preview.foundAfter}</td></tr>
        <tr><th>{t("Missing")}</th><td>{preview.missingBefore}</td><td>{preview.missingAfter}</td></tr>
      </tbody>
    </table>
    <p>{t("{mapped} of {total} tracks are covered by a mapping: {found} found, {missing} missing.", {
      mapped: preview.mapped, total: preview.total, found: preview.mappedFound, missing: preview.mappedMissing,
    })}</p>
    <ul className={styles.list} aria-label={t("Sample translations")}>
      {preview.samples.map((sample) => <li key={sample.stored} className={styles.sample}>
        {sample.stored} <span className={styles.arrow} aria-hidden>→</span> {sample.local}
        {" "}<span className={sample.found ? styles.dim : styles.warn}>({sample.found ? t("found") : t("missing")})</span>
      </li>)}
    </ul>
  </section>;
}

function MappingEditor({ t, editor, onChange, onCommit, onCancel, pickFolder }: {
  t: Translate;
  editor: Editor;
  onChange: (editor: Editor) => void;
  onCommit: (editor: Editor) => void;
  onCancel: () => void;
  pickFolder: ((title: string) => Promise<string | null>) | undefined;
}) {
  const [roots, setRoots] = useState<PathRoot[] | null>(null);
  const [failed, setFailed] = useState("");
  useEffect(() => {
    let live = true;
    void getBackend().then((backend) => backend.discoverPathRoots()).then((found) => { if (live) setRoots(found); })
      .catch((e: unknown) => { if (live) { setRoots([]); setFailed(errorMessage(e)); } });
    return () => { live = false; };
  }, []);

  const choose = async () => {
    const title = t("Choose the local folder");
    try {
      const folder = await (pickFolder ?? (async (name: string) => (await getBackend()).pickFolder(name)))(title);
      if (folder) onChange({ ...editor, target: folder });
    } catch (e) { setFailed(errorMessage(e)); }
  };

  return <section className={styles.editor} aria-label={editor.index === null ? t("Add mapping") : t("Edit mapping")}>
    <div className={styles.field}>
      <strong>{t("Source folders not found on this computer")}</strong>
      {roots === null ? <span className={styles.dim}>{t("Loading folders…")}</span> : roots.length === 0
        ? <span className={styles.dim}>{t("Every stored folder is already found. You can still type a source folder below.")}</span>
        : <ul className={styles.roots}>{roots.map((root) => <RootRow key={root.source} t={t} root={root} onUse={(source) => onChange({ ...editor, source })} />)}</ul>}
    </div>
    <label className={styles.field}>
      <span>{t("Source folder (as stored in the library)")}</span>
      <input className={styles.input} aria-label={t("Source folder")} value={editor.source} onChange={(e) => onChange({ ...editor, source: e.target.value })} />
    </label>
    <div className={styles.field}>
      <span>{t("Local folder on this computer")}</span>
      <div className={styles.fieldRow}>
        <input className={styles.input} aria-label={t("Local folder")} value={editor.target} readOnly placeholder={t("No folder chosen")} />
        <Button onClick={() => { void choose(); }}>{t("Choose folder…")}</Button>
      </div>
    </div>
    {failed ? <Note failed>{failed}</Note> : null}
    <div className={styles.buttons}>
      <Button onClick={() => onCommit(editor)}>{editor.index === null ? t("Add") : t("Update")}</Button>
      <Button onClick={onCancel}>{t("Cancel")}</Button>
    </div>
  </section>;
}

function RootRow({ t, root, onUse }: { t: Translate; root: PathRoot; onUse: (source: string) => void }) {
  const [children, setChildren] = useState<PathRoot[] | null>(null);
  const [open, setOpen] = useState(false);
  const [failed, setFailed] = useState("");
  const toggle = () => {
    if (open) { setOpen(false); return; }
    setOpen(true);
    if (children !== null) return;
    void getBackend().then((backend) => backend.discoverPathRoots(root.source))
      .then(setChildren).catch((e: unknown) => { setChildren([]); setFailed(errorMessage(e)); });
  };
  return <li className={styles.root}>
    <div className={styles.rootHead}>
      <span><strong>{root.source}</strong> <span className={styles.dim}>{t("{tracks} tracks, {missing} missing", { tracks: root.tracks, missing: root.missing })}</span></span>
      <span className={styles.buttons}>
        <Button onClick={toggle}>{open ? t("Hide folders") : t("Show folders")}</Button>
        <Button onClick={() => onUse(root.source)}>{t("Use this source")}</Button>
      </span>
    </div>
    {root.samples.length > 0 ? <span className={styles.samples}>{root.samples.join(", ")}</span> : null}
    {failed ? <Note failed>{failed}</Note> : null}
    {open ? children === null ? <span className={styles.dim}>{t("Loading folders…")}</span> : children.length === 0
      ? <span className={styles.dim}>{t("No folders inside to choose from.")}</span>
      : <ul className={`${styles.roots} ${styles.children}`}>{children.map((child) => <RootRow key={child.source} t={t} root={child} onUse={onUse} />)}</ul> : null}
  </li>;
}
