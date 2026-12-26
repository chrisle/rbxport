import { useId } from "react";
import { useTranslation } from "@/i18n";
import { WRITABLE_AUDIO_TAGS } from "@/lib/preferences";
import { FIELD_LABEL } from "@/views/info/fieldLabel";
import { usePreferencesContext } from "@/store/usePreferences";
import { Section, Toggle } from "./controls";
import layout from "./PaneLayout.module.css";
import controls from "./Preferences.module.css";
import option from "./UsbExportPane.module.css";
import tags from "./RekordboxPane.module.css";

export function RekordboxPane() {
  const { preferences, update } = usePreferencesContext();
  const id = useId();
  const t = useTranslation();
  const { audioTagFields, writeDetectedKey } = preferences.rekordbox;
  const allSelected = audioTagFields.length === WRITABLE_AUDIO_TAGS.length;
  const partiallySelected = audioTagFields.length > 0 && !allSelected;
  return (
    <>
    <Section title="Browse settings">
      <p className={`${layout.help} ${option.intro}`}>Choose how RBXport uses rekordbox browse settings.</p>
      <label className={`${layout.summary} ${option.option}`}>
        <span className={option.details}>
          <strong id={`${id}-sync`}>Keep browse settings synchronized</strong>
          <span id={`${id}-sync-help`} className={option.description}>
            Import supported column visibility, order, and widths, plus browser pane widths, from rekordbox when RBXport starts.
          </span>
          <span className={option.default}>Default: On</span>
        </span>
        <input type="checkbox" role="switch" className={controls.toggle}
          aria-labelledby={`${id}-sync`} aria-describedby={`${id}-sync-help`}
          checked={preferences.rekordbox.syncBrowseSettings}
          onChange={(event) => update("rekordbox", { syncBrowseSettings: event.target.checked })} />
      </label>
    </Section>
    <Section title="Color settings">
      <label className={`${layout.summary} ${option.option}`}>
        <span className={option.details}>
          <strong id={`${id}-colours`}>Keep color settings synchronized</strong>
          <span id={`${id}-colours-help`} className={option.description}>
            Import the waveform color and the HOT CUE color from rekordbox when RBXport starts. USB exports draw hot cues without a color of their own in the HOT CUE color.
          </span>
          <span className={option.default}>Default: On</span>
        </span>
        <input type="checkbox" role="switch" className={controls.toggle}
          aria-labelledby={`${id}-colours`} aria-describedby={`${id}-colours-help`}
          checked={preferences.rekordbox.syncColorSettings}
          onChange={(event) => update("rekordbox", { syncColorSettings: event.target.checked })} />
      </label>
    </Section>
    <Section title={t("Audio file tags")}>
      <p className={layout.help}>{t("Write selected changes back to MP3, AIFF, and FLAC files.")}</p>
      <fieldset className={tags.fields}>
        <legend>{t("Manual edits")}</legend>
        <label className={tags.selectAll}>
          <input type="checkbox"
            checked={allSelected}
            ref={(input) => { if (input) input.indeterminate = partiallySelected; }}
            onChange={(event) => update("rekordbox", {
              audioTagFields: event.target.checked ? WRITABLE_AUDIO_TAGS : [],
            })} />
          {t("Select All")}
        </label>
        <div className={tags.grid}>
          {WRITABLE_AUDIO_TAGS.map((field) => (
            <label key={field}>
              <input type="checkbox" checked={audioTagFields.includes(field)}
                onChange={(event) => update("rekordbox", {
                  audioTagFields: event.target.checked
                    ? [...audioTagFields, field]
                    : audioTagFields.filter(tag => tag !== field),
                })} />
              {t(FIELD_LABEL[field])}
            </label>
          ))}
        </div>
      </fieldset>
      <Toggle label={t("Write keys detected during analysis")} checked={writeDetectedKey}
        onChange={(writeDetectedKey) => update("rekordbox", { writeDetectedKey })} />
    </Section>
    </>
  );
}
