/**
 * How the UI names a file's format.
 *
 * `djmdContent.FileType` carries rekordbox's own code. Ogg Vorbis and Opus
 * have no established code yet (the importer leaves the column unset), so
 * when it is absent the display falls back to the file's extension without
 * inventing a database code.
 */
const SHORT_NAMES: Readonly<Record<number, string>> = {
  1: "MP3",
  4: "M4A",
  5: "FLAC",
  6: "M4A",
  11: "WAV",
  12: "AIFF",
};

const LONG_NAMES: Readonly<Record<number, string>> = {
  1: "MP3 File",
  4: "M4A File",
  5: "FLAC File",
  11: "WAV File",
  12: "AIFF File",
};

const EXTENSION_NAMES: Readonly<Record<string, string>> = {
  aac: "AAC",
  aif: "AIFF",
  aiff: "AIFF",
  flac: "FLAC",
  m4a: "M4A",
  mp3: "MP3",
  ogg: "OGG",
  opus: "OPUS",
  wav: "WAV",
};

function extensionName(pathOrName: string | null | undefined): string {
  if (!pathOrName) return "";
  const base = pathOrName.split(/[\\/]/).pop() ?? "";
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return "";
  return EXTENSION_NAMES[base.slice(dot + 1).toLowerCase()] ?? "";
}

/** Short label for the browser's File Type column. */
export function fileTypeName(code: unknown, fileName?: string | null): string {
  if (typeof code === "number" && code !== 0) return SHORT_NAMES[code] ?? String(code);
  return extensionName(fileName);
}

/**
 * `FileType` → the label the information panel and deck INFO tab print.
 *
 * A zero/unset code falls back to the extension, which names Ogg Vorbis and
 * Opus without inventing a rekordbox database code. An unknown nonzero code
 * still prints nothing rather than a guess.
 */
export function fileTypeLabel(code: number, path?: string | null): string {
  if (code !== 0) return LONG_NAMES[code] ?? "";
  const extension = extensionName(path);
  return extension ? `${extension} File` : "";
}
