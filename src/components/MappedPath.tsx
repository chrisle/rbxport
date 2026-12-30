import styles from "./MappedPath.module.css";

/** A track's path, with the folder a path mapping put it in shown in green. */
export function MappedPath({ path, root }: { path: string; root?: unknown }) {
  if (typeof root !== "string" || root === "" || !path.startsWith(root)) return <>{path}</>;
  return <span><span className={styles.mapped} data-mapped>{root}</span>{path.slice(root.length)}</span>;
}
