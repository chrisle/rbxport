import { Modal } from "@/components/Modal";
import { useEffect, useRef, useState } from "react";
import type { AnalysisSettings, AnalysisStageDescriptor } from "@/ipc/types";
import { useTranslation } from "@/i18n";
import { BPM_RANGES, bpmRangeLimits, type AnalysisMode, type BpmRange } from "@/lib/preferences";
import { lastAnalysisChoice, rememberAnalysisChoice } from "@/lib/analysisChoice";
import { getBackend } from "@/ipc/client";
import { BUILTIN_ANALYSIS_STAGES, selectedStageOrder, analysisDependencyError } from "@/lib/analysisStages";
import styles from "./AnalysisDialog.module.css";

export type AnalysisChoice = AnalysisSettings & { mode: AnalysisMode };

/**
 * rekordbox's Analysis Setting window.
 *
 * Opened two ways, as in rekordbox. From Analyze Track it names how many
 * tracks are selected and warns that their results are overwritten. At launch
 * with Auto Analysis on it says "Auto Analysis is starting." instead, with
 * BPM / Grid ticked and greyed, since every track it covers has never been
 * analysed [OBS: rekordbox 7.2.14, chris-win11].
 */
export function AnalysisDialog({ count, auto = false, initialMode, initialBpmRange, initialFirstBeatCue, stageOrder = [], initialKey = true, onConfirm, onCancel }: {
  count: number;
  /** The launch prompt for never-analysed Collection tracks. */
  auto?: boolean;
  initialMode: AnalysisMode;
  /** The Preferences BPM Range; changing it here applies to this batch only. */
  initialBpmRange: BpmRange;
  /** The Preferences switch, which this window has no box for. */
  initialFirstBeatCue: boolean;
  stageOrder?: string[] | undefined;
  /**
   * The Preferences "Analyze key" switch. Off starts KEY unticked whatever was
   * last confirmed, so keys from Mixed In Key are not overwritten by accident;
   * the box can still be ticked for this batch.
   */
  initialKey?: boolean;
  onConfirm: (settings: AnalysisChoice) => void;
  onCancel: () => void;
}) {
  // The launch prompt always starts from its defaults; Analyze Track starts
  // from what it was last confirmed with. The first-beat cue is always the
  // Preferences switch as it stands now (#343).
  const [settings, setSettings] = useState<AnalysisChoice>(() => ({
    mode: initialMode, bpmGrid: true, key: true, highPrecision: true,
    ...(auto ? {} : lastAnalysisChoice()),
    ...(initialKey ? {} : { key: false }),
    ...bpmRangeLimits(initialBpmRange),
    firstBeatCue: initialFirstBeatCue,
  }));
  const [stages, setStages] = useState<AnalysisStageDescriptor[]>(BUILTIN_ANALYSIS_STAGES);
  const [stageLoadFailed, setStageLoadFailed] = useState(false);
  useEffect(() => {
    let active = true;
    void getBackend().then(backend => backend.analysisStages()).then(descriptors => {
      if (active) {
        setStages(descriptors); setStageLoadFailed(false);
        setSettings(current => current.extensionStages !== undefined ? current : {
          ...current,
          extensionStages: descriptors.filter(stage => stage.defaultEnabled && !["grid", "key", "waveform"].includes(stage.id)).map(stage => stage.id),
        });
      }
    }).catch(() => { if (active) setStageLoadFailed(true); });
    return () => { active = false; };
  }, []);
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = dialog.current;
    const previous = document.activeElement;
    element?.showModal();
    return () => {
      element?.close();
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, []);
  const t = useTranslation();
  const update = (patch: Partial<AnalysisChoice>) => setSettings(current => ({ ...current, ...patch }));
  const order = selectedStageOrder({ ...settings, stageOrder }, stages);
  const dependency = analysisDependencyError(order, stages);
  const canAnalyse = order.length > 0 && !dependency && !stageLoadFailed;

  return (
    <Modal ref={dialog} className={styles.dialog} aria-labelledby="analysis-title"
      onCancel={event => { event.preventDefault(); onCancel(); }}
      onKeyDown={event => event.stopPropagation()}>
      <form onSubmit={event => { event.preventDefault(); if (!canAnalyse) return; const chosen = { ...settings, stageOrder: order }; if (!auto) rememberAnalysisChoice(chosen); onConfirm(chosen); }}>
        <h2 id="analysis-title" className={styles.title}>{t("Analysis Setting")}</h2>
        {auto ? null : (
          <p className={styles.selection}>{count} {count === 1 ? t("track selected") : t("tracks selected")}</p>
        )}
        <div className={styles.options}>
          <label className={styles.check} data-disabled={auto || undefined}>
            <input type="checkbox" checked={settings.bpmGrid} disabled={auto}
              onChange={event => update({ bpmGrid: event.target.checked })} />
            <span>{t("BPM / Grid")}</span>
          </label>
          <fieldset className={styles.gridOptions} disabled={!settings.bpmGrid}>
            <label className={styles.check}>
              <input type="checkbox" checked={settings.highPrecision} onChange={event => update({ highPrecision: event.target.checked })} />
              <span>{t("High precision analysis")}</span>
            </label>
            <label className={styles.field}>
              <span>{t("Analysis Mode")}</span>
              <select value={settings.mode} onChange={event => update({ mode: event.target.value as AnalysisMode })}>
                <option value="rekordbox">{t("Normal")}</option>
                <option value="rbxport">{t("RBXport (Electronic Music)")}</option>
              </select>
            </label>
            <p className={styles.modeBlurb}>
              {settings.mode === "rbxport"
                ? t("Allows tempo changes and builds a variable beat grid. Intended for electronic music.")
                : t("Analyses the track as one steady BPM with a single, constant beat grid.")}
            </p>
            <label className={styles.field}>
              <span>{t("BPM Range")}</span>
              <select value={`${settings.minBpm}-${settings.maxBpm}`}
                onChange={event => update(bpmRangeLimits(event.target.value as BpmRange))}>
                {BPM_RANGES.map(range => <option key={range} value={range}>{range}</option>)}
              </select>
            </label>
          </fieldset>
          <label className={styles.check}>
            <input type="checkbox" checked={settings.key} onChange={event => update({ key: event.target.checked })} />
            <span>{t("KEY")}</span>
          </label>
          {stages.filter(stage => !["grid", "key", "waveform"].includes(stage.id)).map(stage => (
            <div key={stage.id}>
              <label className={styles.check}>
                <input type="checkbox" checked={settings.extensionStages?.includes(stage.id) ?? false}
                  onChange={event => update({ extensionStages: event.target.checked ? [...(settings.extensionStages ?? []), stage.id] : (settings.extensionStages ?? []).filter(id => id !== stage.id) })} />
                <span>{t(stage.label)}</span>
              </label>
              {stage.description && <p className={styles.stageDescription}>{t(stage.description)}</p>}
            </div>
          ))}
          {dependency && <p role="alert">{t("{stage} requires {requirement} earlier in the analysis order.", { stage: t(dependency.stage), requirement: t(dependency.requirement) })}</p>}
          {stageLoadFailed && <p role="alert">{t("Analysis options could not be loaded. Close this dialog and try again.")}</p>}
        </div>
        {auto ? (
          <p className={styles.note}>{t("Auto Analysis is starting.")}</p>
        ) : (
          <p className={styles.note}>
            {t("Selected analysis results will be overwritten.")}<br />{t("Locked tracks will not be analyzed.")}
          </p>
        )}
        <div className={styles.buttons}>
          <button type="submit" disabled={!canAnalyse}>{t("OK")}</button>
          <button type="button" onClick={onCancel}>{t("Cancel")}</button>
        </div>
      </form>
    </Modal>
  );
}
