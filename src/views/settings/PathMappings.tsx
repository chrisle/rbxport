/**
 * Path mappings (#1057): explicit rules that say where a stored source root
 * lives on this computer. They are kept in a machine-local file by the
 * backend, applied only here, and never change the stored library paths; only
 * the separate, confirmed "Write mapped paths to library…" action writes.
 *
 * The pane is in the order the job is done: the folders that are missing,
 * each with the one button that says where it is now; the mappings that
 * makes; and, while they are unsaved, what saving them would do.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { ArrowRight, ChevronRight } from "lucide-react";

import { getBackend } from "@/ipc/client";
import type { PathMappingPreview, PathMappingsState, PathOverlap, PathRoot, PathRule } from "@/ipc/types";
import { useTranslation } from "@/i18n";
import { errorMessage } from "@/lib/errorMessage";
import { refusal } from "@/lib/menu";
import { Button, Note, Section } from "./controls";
import { PathMappingWriteDialog } from "./PathMappingWriteDialog";
import styles from "./PathMappings.module.css";

type Translate = ReturnType<typeof useTranslation>;

/** The comparison form of a source: slashes, no trailing slash, case folded. */
export const sourceKey = (path: string): string => path.trim().replace(/\\/g, "/").replace(/(.)\/+$/, "$1").toLowerCase();

/** How many missing folders are listed before "Show all". */
const ROOTS_SHOWN = 8;

const missingCount = (t: Translate, count: number): string =>
  t(count === 1 ? "{count} track missing" : "{count} tracks missing", { count: count.toLocaleString() });

const foundCount = (t: Translate, count: number): string =>
  t(count === 1 ? "{count} track found" : "{count} tracks found", { count: count.toLocaleString() });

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
  const [roots, setRoots] = useState<PathRoot[] | null>(null);
  const [allRoots, setAllRoots] = useState(false);
  const [preview, setPreview] = useState<PathMappingPreview | null>(null);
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

  // The missing folders are found through the saved mappings, so they are
  // read again whenever those change.
  useEffect(() => {
    if (saved === null) return;
    let live = true;
    void getBackend().then((backend) => backend.discoverPathRoots())
      .then((found) => { if (live) setRoots([...found].sort((a, b) => b.missing - a.missing)); })
      .catch((e: unknown) => { if (live) { setRoots([]); setError(errorMessage(e)); } });
    return () => { live = false; };
  }, [saved]);

  // The draft's preview follows the draft, so overlaps and per-rule counts are
  // shown before anything is saved. It reads; it never saves or writes.
  useEffect(() => {
    const mine = ++request.current;
    setPreview(null);
    if (rules.length === 0) return;
    void getBackend().then((backend) => backend.previewPathMappings(rules)).then((result) => {
      if (mine === request.current) setPreview(result);
    }).catch((e: unknown) => { if (mine === request.current) setError(errorMessage(e)); });
  }, [rules]);

  const dirty = saved !== null && JSON.stringify(saved.rules) !== JSON.stringify(rules);
  const overlaps: PathOverlap[] = rules.length === 0 ? [] : preview?.overlaps ?? (dirty ? [] : saved?.overlaps ?? []);
  const mapped = useMemo(() => new Set(rules.map((rule) => sourceKey(rule.source))), [rules]);

  const draft = (next: PathRule[]) => { setRules(next); setEditor(null); setError(""); setMessage(""); };

  const pick = async (): Promise<string | null> => {
    try {
      return await (pickFolder ?? (async (name: string) => (await getBackend()).pickFolder(name)))(t("Choose the local folder"));
    } catch (e) { setError(errorMessage(e)); return null; }
  };

  const locate = async (source: string) => {
    const target = await pick();
    if (target) draft([...rules, { source, target }]);
  };

  const save = async () => {
    setBusy(true); setError(""); setMessage("");
    try {
      const backend = await getBackend();
      const state = await backend.savePathMappings(rules);
      setSaved(state);
      setRules(state.rules);
      setMessage(t("Mappings saved. Your library was not changed."));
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
    draft(edit.index === null ? [...rules, rule] : rules.map((one, index) => index === edit.index ? rule : one));
  };

  // A folder with a mapping is listed under the mappings, with its own count.
  const unmapped = roots?.filter((root) => !mapped.has(sourceKey(root.source))) ?? null;
  const shown = allRoots ? unmapped : unmapped?.slice(0, ROOTS_SHOWN);
  const form = editor ? (
    <MappingEditor t={t} editor={editor} onChange={setEditor} onCommit={commit} onCancel={() => { setEditor(null); setError(""); }} pick={pick} error={error} />
  ) : null;

  return <>
    <Section title={t("Missing folders")}>
      <p className={styles.intro}>{t("These folders are in your library but not on this computer. Locate each one to tell rbxport where its files are now.")}</p>
      {saved?.warning ? <Note failed>{saved.warning}</Note> : null}
      {shown === undefined || shown === null || unmapped === null ? <p className={styles.empty}>{t("Loading folders…")}</p>
        : unmapped.length === 0 ? <p className={styles.empty}>{t("No missing folders left to map.")}</p>
          : <ul className={styles.list} aria-label={t("Missing folders")}>
            {shown.map((root) => <RootRow key={root.source} t={t} root={root} mapped={mapped} disabled={busy} onLocate={(source) => { void locate(source); }} />)}
          </ul>}
      <div className={styles.foot}>
        {unmapped !== null && unmapped.length > ROOTS_SHOWN ? <Button onClick={() => setAllRoots((all) => !all)}>
          {allRoots ? t("Show fewer") : t("Show all {count}", { count: unmapped.length })}
        </Button> : null}
        <Button disabled={busy || editor !== null} onClick={() => { setError(""); setMessage(""); setEditor({ index: null, source: "", target: "" }); }}>{t("Add by path…")}</Button>
      </div>
      {editor?.index === null ? form : null}
    </Section>

    <Section title={t("Path mappings")}>
      <p className={styles.intro}>{t("Used on this computer only. Folders without a mapping are still matched automatically.")}</p>
      {rules.length === 0 ? <p className={styles.empty}>{t("No mappings yet.")}</p> : <ul className={styles.list} aria-label={t("Path mappings")}>
        {rules.map((rule, index) => {
          const count = preview?.perRule[index];
          return <li key={`${rule.source}-${index}`}>
            {editor?.index === index ? form : <div className={styles.row}>
              <span className={styles.rule}>
                <Path path={rule.source} />
                <span className={styles.target}><ArrowRight size={13} aria-hidden /><Path path={rule.target} /></span>
                <span className={styles.dim}>{count ? <>
                  {foundCount(t, count.found)}
                  {count.missing > 0 ? <> · <span className={styles.warn}>{missingCount(t, count.missing)}</span></> : null}
                </> : "…"}</span>
              </span>
              <span className={styles.buttons}>
                <Button disabled={busy} onClick={() => { setError(""); setEditor({ index, ...rule }); }}>{t("Edit")}</Button>
                <Button disabled={busy} onClick={() => draft(rules.filter((_, at) => at !== index))}>{t("Remove")}</Button>
              </span>
            </div>}
          </li>;
        })}
      </ul>}
      {overlaps.length > 0 ? <div className={styles.notice} role="group" aria-label={t("Overlapping mappings")}>
        <p>{t("Some mappings overlap. The more specific folder is used for its own tracks.")}</p>
        <ul>
          {overlaps.map((overlap) => <li key={`${overlap.broad.source}>${overlap.narrow.source}`}>
            {t("{narrow} is used before {broad}", { narrow: overlap.narrow.source, broad: overlap.broad.source })}
          </li>)}
        </ul>
      </div> : null}
      {error && !editor ? <p className={styles.error} role="alert">{error}</p> : null}
      {message ? <p className={styles.saved} role="status">{message}</p> : null}
      {dirty ? <div className={styles.pending} role="group" aria-label={t("Unsaved changes")}>
        <div className={styles.pendingHead}>
          <span>
            <strong>{t("Unsaved changes")}</strong>
            {preview ? <span className={styles.dim}>{t("Tracks found: {before} now, {after} after saving", {
              before: preview.foundBefore.toLocaleString(), after: preview.foundAfter.toLocaleString(),
            })}</span> : null}
          </span>
          <span className={styles.buttons}>
            <Button disabled={busy} onClick={() => draft(saved.rules)}>{t("Discard")}</Button>
            <Button disabled={busy || editor !== null} onClick={() => { void save(); }}>{t("Save and apply")}</Button>
          </span>
        </div>
        {preview && preview.samples.length > 0 ? <details className={styles.details}>
          <summary>{t("Show examples")}</summary>
          <ul>
            {preview.samples.map((sample) => <li key={sample.stored}>
              <Path path={sample.stored} />
              <span className={styles.target}><ArrowRight size={13} aria-hidden /><Path path={sample.local} />
                <span className={sample.found ? styles.dim : styles.warn}>{sample.found ? t("found") : t("missing")}</span></span>
            </li>)}
          </ul>
        </details> : null}
      </div> : null}
    </Section>

    {saved !== null && saved.rules.length > 0 ? <Section title={t("Update the library")}>
      <p className={styles.intro}>{t("Optional. Replaces the old paths stored in your library with the mapped ones. You confirm first, and Edit > Undo reverses it.")}</p>
      <div className={styles.foot}>
        <Button disabled={readOnly || dirty} onClick={() => setWriteOpen(true)}>{t("Write mapped paths to library…")}</Button>
        {readOnly ? <span className={styles.dim}>{t(refusal(protectedLibrary))}</span>
          : dirty ? <span className={styles.dim}>{t("Save your changes first.")}</span> : null}
      </div>
    </Section> : null}
    {writeOpen ? <PathMappingWriteDialog readOnly={readOnly} protectedLibrary={protectedLibrary} onClose={() => setWriteOpen(false)} /> : null}
  </>;
}

/** A path on one line, cut at its end, whole in its tooltip. */
function Path({ path, name }: { path: string; name?: string }) {
  return <span className={styles.path} title={path} data-i18n-ignore>{name ?? path}</span>;
}

function MappingEditor({ t, editor, onChange, onCommit, onCancel, pick, error }: {
  t: Translate;
  editor: Editor;
  onChange: (editor: Editor) => void;
  onCommit: (editor: Editor) => void;
  onCancel: () => void;
  pick: () => Promise<string | null>;
  error: string;
}) {
  const choose = async () => {
    const target = await pick();
    if (target) onChange({ ...editor, target });
  };
  return <div className={styles.editor} role="group" aria-label={editor.index === null ? t("Add mapping") : t("Edit mapping")}>
    <label className={styles.field}>
      <span>{t("Folder in the library")}</span>
      <input className={styles.input} aria-label={t("Source folder")} value={editor.source} onChange={(e) => onChange({ ...editor, source: e.target.value })} />
    </label>
    <div className={styles.field}>
      <span>{t("Folder on this computer")}</span>
      <input className={styles.input} aria-label={t("Local folder")} value={editor.target} readOnly placeholder={t("No folder chosen")} />
      <Button onClick={() => { void choose(); }}>{t("Choose folder…")}</Button>
    </div>
    {error ? <p className={styles.error} role="alert">{error}</p> : null}
    <div className={styles.editorActions}>
      <Button onClick={onCancel}>{t("Cancel")}</Button>
      <Button disabled={!editor.source.trim() || !editor.target.trim()} onClick={() => onCommit(editor)}>{editor.index === null ? t("Add") : t("Update")}</Button>
    </div>
  </div>;
}

/** A missing folder. It opens to the folders inside it, each of which can be located on its own. */
function RootRow({ t, root, parent, mapped, disabled, onLocate }: {
  t: Translate;
  root: PathRoot;
  parent?: string;
  mapped: ReadonlySet<string>;
  disabled: boolean;
  onLocate: (source: string) => void;
}) {
  const [children, setChildren] = useState<PathRoot[] | null>(null);
  const [open, setOpen] = useState(false);
  const [failed, setFailed] = useState("");
  const toggle = () => {
    setOpen(!open);
    if (open || children !== null) return;
    void getBackend().then((backend) => backend.discoverPathRoots(root.source))
      .then(setChildren).catch((e: unknown) => { setChildren([]); setFailed(errorMessage(e)); });
  };
  const inside = children?.filter((child) => !mapped.has(sourceKey(child.source)));
  const name = parent !== undefined && root.source.startsWith(parent) ? root.source.slice(parent.length).replace(/^[\\/]+/, "") : root.source;
  return <li>
    <div className={styles.row}>
      <button type="button" className={styles.disclose} aria-expanded={open} aria-label={t("Folders in {folder}", { folder: root.source })} onClick={toggle}>
        <ChevronRight size={14} aria-hidden />
      </button>
      <Path path={root.source} name={name} />
      <span className={styles.count}>{missingCount(t, root.missing)}</span>
      <Button disabled={disabled} onClick={() => onLocate(root.source)}>{t("Locate…")}</Button>
    </div>
    {open ? <div className={styles.inside}>
      {failed ? <p className={styles.error}>{failed}</p> : null}
      {inside === undefined ? <p className={styles.dim}>{t("Loading folders…")}</p>
        : inside.length > 0 ? <ul className={styles.children}>
          {inside.map((child) => <RootRow key={child.source} t={t} root={child} parent={root.source} mapped={mapped} disabled={disabled} onLocate={onLocate} />)}
        </ul>
          : root.samples.map((sample) => <p key={sample} className={styles.sample}><Path path={sample} name={sample.split(/[\\/]/).pop() ?? sample} /></p>)}
    </div> : null}
  </li>;
}
