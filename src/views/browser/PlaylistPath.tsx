/** The browser header's containing-playlist paths for one collection row. */
import { useTranslation } from "@/i18n";
import { useTrackPlaylists } from "@/store/useTrackPlaylists";
import styles from "./TrackTable.module.css";

/** A history session shares numeric ids with playlists, so its option value is prefixed. */
const HISTORY = "@history:";

export function PlaylistPath({ caption, track, owner, onChoose }: {
  caption: string;
  track: string | null;
  owner: string;
  /** A history session is chosen with its kind; a playlist or the collection is not. */
  onChoose: (playlist: string | null, track: string, kind?: "history") => void;
}) {
  const t = useTranslation();
  const paths = useTrackPlaylists(track, owner, true);
  return <select className={styles.playlistPath} aria-label="Playlists" value=""
    disabled={paths === null} onChange={event => {
      const playlist = event.currentTarget.value;
      if (track !== null && paths !== null) {
        if (playlist === "@collection") onChoose(null, track);
        else if (playlist.startsWith(HISTORY)) {
          const id = playlist.slice(HISTORY.length);
          if (paths.some(path => path.kind === "history" && path.id === id)) onChoose(id, track, "history");
        } else if (paths.some(path => path.kind !== "history" && path.id === playlist)) onChoose(playlist, track);
      }
    }}>
    <option value="" data-i18n-ignore>{caption}</option>
    {paths !== null ? <option value="@collection">{t("Collection")}</option> : null}
    {paths?.map(path => path.kind === "history"
      ? <option key={HISTORY + path.id} value={HISTORY + path.id} data-i18n-ignore>
        {[t("Histories"), path.path, path.name].filter(Boolean).join(" / ")}
      </option>
      : <option key={path.id} value={path.id} data-i18n-ignore>
        {[t("Playlists"), path.path, path.name].filter(Boolean).join(" / ")}
      </option>)}
  </select>;
}
