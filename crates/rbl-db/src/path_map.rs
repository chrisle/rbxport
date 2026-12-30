//! Explicit path mappings: a stored library root paired with a local folder.
//!
//! A library made on another machine keeps the paths of that machine in
//! `FolderPath` (`E:/Music/a.flac`, `/Volumes/Old/a.flac`). rekordbox's own
//! drive substitution only swaps `BaseDBDrive` for `CurrentDBDrive`
//! ([`crate::DriveMapping`]) and cannot name an arbitrary drive (issue
//! #1057). A [`PathRule`] says where one stored root lives on this machine.
//!
//! Rules are local and non-destructive: they translate a stored path when it
//! is read ([`PathRules::translate`], applied by [`crate::TrackPaths`], the
//! one resolver every audio-path reader goes through) and never change the
//! stored column. Writing mapped paths back into the library is a separate,
//! explicit action (`write::Writer::write_mapped_paths`).
//!
//! Matching rules:
//! - A rule's source matches a stored path when it is a prefix on a
//!   component boundary: `E:/Music` matches `E:/Music/a.flac`, not
//!   `E:/Music Old/a.flac`.
//! - `/` and `\` both separate components in a drive (`E:`) or UNC
//!   (`\\server\share`) path; a POSIX path separates on `/` only.
//! - Drive and UNC paths compare ignoring case, as Windows does; POSIX
//!   paths compare exactly.
//! - The rule with the most components wins (the most specific), so a child
//!   rule overrides its parent. Two rules naming the same source are refused
//!   ([`RuleError::Duplicate`]).
//!
//! [ASSUME] Case handling of macOS volumes follows POSIX (exact) here;
//! rekordbox's `replaceDrivePath` ignores case, which still applies to the
//! automatic substitution a rule does not claim.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, RwLock};

use serde::{Deserialize, Serialize};

/// One explicit mapping: the root as the library stores it, and the folder
/// this machine finds it in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathRule {
    pub source: String,
    pub target: String,
}

/// Why a rule set is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleError {
    /// The stored side is empty or not an absolute path of any platform.
    BadSource(String),
    /// The local side is empty or not an absolute path.
    BadTarget(String),
    /// Two rules name the same stored root (indexes into the list given).
    Duplicate(usize, usize),
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadSource(s) => write!(f, "{s:?} is not an absolute stored path (like E:/Music or /Volumes/Music)"),
            Self::BadTarget(s) => write!(f, "{s:?} is not an absolute local folder"),
            Self::Duplicate(a, b) => write!(f, "rules {} and {} map the same stored folder", a + 1, b + 1),
        }
    }
}

impl std::error::Error for RuleError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// `E:` — compared ignoring case.
    Drive,
    /// `//server/share` — compared ignoring case.
    Unc,
    /// `/…` — compared exactly.
    Posix,
}

/// A path split into its flavour and components.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Parsed {
    flavor: Flavor,
    /// Drive: `["E:"]` first; UNC: `["server", "share"]` first two.
    parts: Vec<String>,
}

impl Parsed {
    /// Components that identify the volume (drive letter, UNC server+share).
    fn anchor_len(&self) -> usize {
        match self.flavor {
            Flavor::Drive => 1,
            Flavor::Unc => 2,
            Flavor::Posix => 0,
        }
    }

    fn key(&self, index: usize) -> String {
        match self.flavor {
            Flavor::Posix => self.parts[index].clone(),
            _ => self.parts[index].to_lowercase(),
        }
    }

    fn starts_with(&self, prefix: &Parsed) -> bool {
        self.flavor == prefix.flavor
            && prefix.parts.len() <= self.parts.len()
            && (0..prefix.parts.len()).all(|i| self.key(i) == prefix.key(i))
    }
}

fn parse(raw: &str) -> Option<Parsed> {
    let raw = raw.trim();
    // `\\?\C:\x` and `\\?\UNC\server\share` (the long-path prefix).
    let raw = raw.strip_prefix("\\\\?\\").map_or_else(
        || raw.to_owned(),
        |rest| {
            rest.strip_prefix("UNC\\").map_or_else(|| rest.to_owned(), |unc| format!("\\\\{unc}"))
        },
    );
    let raw = raw.as_str();
    let split = |text: &str, both: bool| -> Vec<String> {
        text.split(|c| c == '/' || (both && c == '\\'))
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_owned)
            .collect()
    };
    let mut chars = raw.chars();
    let (first, second) = (chars.next()?, chars.next());
    if first.is_ascii_alphabetic() && second == Some(':') {
        let rest = &raw[2..];
        if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')) {
            return None;
        }
        let mut parts = vec![format!("{}:", first.to_ascii_uppercase())];
        parts.extend(split(rest, true));
        return Some(Parsed { flavor: Flavor::Drive, parts });
    }
    let unc = raw.starts_with("\\\\") || (raw.starts_with("//") && !raw.starts_with("///"));
    if unc {
        let parts = split(raw, true);
        return (parts.len() >= 2).then_some(Parsed { flavor: Flavor::Unc, parts });
    }
    if raw.starts_with('/') {
        return Some(Parsed { flavor: Flavor::Posix, parts: split(raw, false) });
    }
    None
}

/// `path` in one canonical spelling (`/` separators, no trailing one), for
/// showing and comparing; `None` for a relative or unrecognised path.
#[must_use]
pub fn normalize(path: &str) -> Option<String> {
    parse(path).map(|p| render(&p, &p.parts, "/"))
}

fn render(parsed: &Parsed, parts: &[String], sep: &str) -> String {
    match parsed.flavor {
        Flavor::Drive => {
            if parts.len() == 1 { format!("{}{sep}", parts[0]) } else { parts.join(sep) }
        }
        Flavor::Unc => format!("{sep}{sep}{}", parts.join(sep)),
        Flavor::Posix => format!("{sep}{}", parts.join(sep)),
    }
}

#[derive(Debug, Clone)]
struct Compiled {
    rule: PathRule,
    source: Parsed,
    /// The local folder without a trailing separator ("" for `/`).
    target_base: String,
    sep: char,
}

/// A validated, specificity-ordered rule set. Empty by default: no explicit
/// rules, which leaves the automatic mapping exactly as it was.
#[derive(Debug, Clone, Default)]
pub struct PathRules {
    /// Most specific first.
    compiled: Vec<Compiled>,
    /// The rules as given.
    original: Vec<PathRule>,
}

impl PathRules {
    /// Validates and orders `rules`.
    ///
    /// # Errors
    /// [`RuleError`] for an unusable side or a repeated stored root.
    pub fn new(rules: &[PathRule]) -> Result<Self, RuleError> {
        let mut compiled: Vec<(usize, Compiled)> = Vec::with_capacity(rules.len());
        for (index, rule) in rules.iter().enumerate() {
            let source = parse(&rule.source).ok_or_else(|| RuleError::BadSource(rule.source.clone()))?;
            let target = rule.target.trim();
            parse(target).ok_or_else(|| RuleError::BadTarget(rule.target.clone()))?;
            let sep = if target.contains('\\') && !target.contains('/') { '\\' } else { '/' };
            let target_base = target.trim_end_matches(['/', '\\']).to_owned();
            if let Some((other, _)) = compiled.iter().find(|(_, c)| {
                c.source.flavor == source.flavor
                    && c.source.parts.len() == source.parts.len()
                    && source.starts_with(&c.source)
            }) {
                return Err(RuleError::Duplicate(*other, index));
            }
            compiled.push((
                index,
                Compiled {
                    rule: PathRule { source: normalize(&rule.source).unwrap_or_else(|| rule.source.clone()), target: rule.target.clone() },
                    source,
                    target_base,
                    sep,
                },
            ));
        }
        let mut ordered: Vec<Compiled> = compiled.into_iter().map(|(_, c)| c).collect();
        // Stable: equal depth keeps the given order, but equal-depth rules
        // cannot both match one path unless they are the same root.
        ordered.sort_by_key(|c| std::cmp::Reverse(c.source.parts.len()));
        Ok(Self { compiled: ordered, original: rules.to_vec() })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.compiled.is_empty()
    }

    /// The rules as given, in the order given.
    #[must_use]
    pub fn rules(&self) -> &[PathRule] {
        &self.original
    }

    fn find<'a>(&'a self, parsed: &Parsed) -> Option<&'a Compiled> {
        self.compiled.iter().find(|c| parsed.starts_with(&c.source))
    }

    /// The most specific rule that covers `stored`, if any.
    #[must_use]
    pub fn matching(&self, stored: &str) -> Option<&PathRule> {
        if self.compiled.is_empty() {
            return None;
        }
        let parsed = parse(stored)?;
        self.find(&parsed).map(|c| &c.rule)
    }

    /// `stored` placed under the local folder of the most specific rule
    /// that covers it; `None` when no rule does.
    #[must_use]
    pub fn translate(&self, stored: &str) -> Option<String> {
        if self.compiled.is_empty() {
            return None;
        }
        let parsed = parse(stored)?;
        let rule = self.find(&parsed)?;
        let rest = &parsed.parts[rule.source.parts.len()..];
        let sep = rule.sep.to_string();
        let mut out = rule.target_base.clone();
        for part in rest {
            out.push_str(&sep);
            out.push_str(part);
        }
        if out.is_empty() {
            out.push_str(&sep);
        }
        Some(out)
    }

    /// The local folder [`Self::translate`] puts `stored` under, spelled as
    /// the translated path starts; `None` when no rule covers it.
    #[must_use]
    pub fn local_root(&self, stored: &str) -> Option<&str> {
        if self.compiled.is_empty() {
            return None;
        }
        self.find(&parse(stored)?).map(|rule| rule.target_base.as_str())
    }

    /// Every pair of rules where one covers the other, narrower rule last.
    /// The narrower rule wins for the paths it covers.
    #[must_use]
    pub fn overlaps(&self) -> Vec<Overlap> {
        let mut found = Vec::new();
        for (i, narrow) in self.compiled.iter().enumerate() {
            for broad in &self.compiled[i + 1..] {
                if narrow.source.starts_with(&broad.source) && narrow.source.parts.len() > broad.source.parts.len() {
                    found.push(Overlap { broad: broad.rule.clone(), narrow: narrow.rule.clone() });
                }
            }
        }
        found
    }
}

/// Two rules where the `narrow` source lies inside the `broad` one: the
/// narrow rule takes precedence for its own tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlap {
    pub broad: PathRule,
    pub narrow: PathRule,
}

static ACTIVE: LazyLock<RwLock<Arc<PathRules>>> = LazyLock::new(|| RwLock::new(Arc::new(PathRules::default())));

/// The rules every [`crate::Library::track_paths`] resolver applies.
#[must_use]
pub fn active() -> Arc<PathRules> {
    ACTIVE.read().map_or_else(|poisoned| Arc::clone(&poisoned.into_inner()), |rules| Arc::clone(&rules))
}

/// Makes `rules` the ones every resolver applies from now on.
pub fn set_active(rules: PathRules) {
    match ACTIVE.write() {
        Ok(mut slot) => *slot = Arc::new(rules),
        Err(poisoned) => *poisoned.into_inner() = Arc::new(rules),
    }
}

// ------------------------------------------------------------- discovery

/// A stored folder worth a rule, and what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootCandidate {
    /// Canonical spelling (`E:/Music`).
    pub source: String,
    /// Tracks stored under it (counted among those given).
    pub tracks: u32,
    /// Of those, how many have no file at their resolved path.
    pub missing: u32,
    /// A few stored paths, as examples.
    pub samples: Vec<String>,
}

const SAMPLES: usize = 3;

/// How many leading components of a POSIX path name the volume or home:
/// `/Volumes/<n>`, `/mnt/<n>`, `/media/<user>/<n>`, `/run/media/<user>/<n>`,
/// `/Users/<n>`, `/home/<n>`; otherwise the first component.
fn posix_volume_len(parts: &[String]) -> usize {
    let at = |i: usize| parts.get(i).map(String::as_str);
    match (at(0), at(1)) {
        (Some("Volumes" | "mnt" | "Users" | "home"), _) => 2,
        (Some("media"), _) => 3,
        (Some("run"), Some("media")) => 4,
        _ => 1,
    }
}

/// The highest useful root of one stored path: its volume plus the first
/// folder below it, or the volume itself for a file that sits in it.
fn root_parts(parsed: &Parsed) -> Option<usize> {
    let volume = match parsed.flavor {
        Flavor::Posix => posix_volume_len(&parsed.parts),
        _ => parsed.anchor_len(),
    };
    let folders = parsed.parts.len().saturating_sub(1); // the last part is the file
    if folders == 0 {
        return None;
    }
    // A file directly in the volume: the volume is the root.
    Some(if folders <= volume { folders } else { volume + 1 })
}

/// Groups stored paths into the highest useful roots, in first-seen order.
///
/// `tracks` yields each track's stored path and whether its file is there
/// today. Only tracks whose file is missing count towards discovery: a root
/// whose files are all found needs no rule. The result lists a root once
/// however many tracks sit below it, and separate top-level folders of one
/// drive separately.
#[must_use]
pub fn discover_roots<'a>(tracks: impl IntoIterator<Item = (&'a str, bool)>) -> Vec<RootCandidate> {
    group(tracks, root_parts)
}

/// The folders one level below `root` that hold missing tracks, so a narrower
/// override can be added for one of them.
#[must_use]
pub fn child_roots<'a>(root: &str, tracks: impl IntoIterator<Item = (&'a str, bool)>) -> Vec<RootCandidate> {
    let Some(base) = parse(root) else { return Vec::new() };
    let depth = base.parts.len();
    group(
        tracks.into_iter().filter(|(path, _)| parse(path).is_some_and(|p| p.starts_with(&base))),
        |parsed| (parsed.parts.len().saturating_sub(1) > depth).then_some(depth + 1),
    )
}

fn group<'a>(
    tracks: impl IntoIterator<Item = (&'a str, bool)>,
    depth: impl Fn(&Parsed) -> Option<usize>,
) -> Vec<RootCandidate> {
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, RootCandidate> = HashMap::new();
    for (path, found) in tracks {
        if found {
            continue;
        }
        let Some(parsed) = parse(path) else { continue };
        let Some(take) = depth(&parsed) else { continue };
        let root = Parsed { flavor: parsed.flavor, parts: parsed.parts[..take].to_vec() };
        let key = (0..root.parts.len()).map(|i| root.key(i)).collect::<Vec<_>>().join("/");
        let key = format!("{:?}:{key}", root.flavor);
        let entry = map.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            RootCandidate { source: render(&root, &root.parts, "/"), tracks: 0, missing: 0, samples: Vec::new() }
        });
        entry.tracks += 1;
        entry.missing += 1;
        if entry.samples.len() < SAMPLES {
            entry.samples.push(path.to_owned());
        }
    }
    order.into_iter().filter_map(|key| map.remove(&key)).collect()
}

// --------------------------------------------------------------- preview

/// One example translation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Translation {
    pub stored: String,
    pub local: String,
    /// Whether a file is at `local`.
    pub found: bool,
}

/// How a rule set would resolve a library, counted before it is turned on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub total: u32,
    /// Tracks a rule covers.
    pub mapped: u32,
    /// Of the mapped tracks: file found / not found at the translated path.
    pub mapped_found: u32,
    pub mapped_missing: u32,
    /// Files found / missing across the whole library as it resolves today
    /// (without these rules).
    pub found_before: u32,
    pub missing_before: u32,
    /// The same, with these rules applied.
    pub found_after: u32,
    pub missing_after: u32,
    pub samples: Vec<Translation>,
    /// Per rule (in the order given): tracks covered, found, missing.
    pub per_rule: Vec<RuleCount>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleCount {
    pub tracks: u32,
    pub found: u32,
    pub missing: u32,
}

/// Counts what `rules` would do to a library whose tracks are `tracks`:
/// each track's stored path, the path it resolves to without these rules
/// and the path it resolves to with them. `exists` says whether a file is at
/// a path. Looks at, never changes, anything; `sample_limit` caps the
/// example translations.
pub fn preview<'a>(
    rules: &PathRules,
    tracks: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    exists: impl Fn(&str) -> bool,
    sample_limit: usize,
) -> Preview {
    let mut out = Preview { per_rule: vec![RuleCount::default(); rules.original.len()], ..Preview::default() };
    // Which entry of `original` each compiled rule is, by its source+target.
    let by_rule: BTreeMap<(String, String), usize> = rules
        .original
        .iter()
        .enumerate()
        .map(|(i, r)| ((normalize(&r.source).unwrap_or_else(|| r.source.clone()), r.target.clone()), i))
        .collect();
    for (stored, automatic, effective) in tracks {
        out.total += 1;
        let before = exists(automatic);
        if before {
            out.found_before += 1;
        } else {
            out.missing_before += 1;
        }
        let rule = rules.matching(stored);
        if rule.is_none() && effective == automatic {
            if before {
                out.found_after += 1;
            } else {
                out.missing_after += 1;
            }
            continue;
        }
        let found = exists(effective);
        out.mapped += 1;
        if found {
            out.mapped_found += 1;
            out.found_after += 1;
        } else {
            out.mapped_missing += 1;
            out.missing_after += 1;
        }
        if let Some(rule) = rule {
            if let Some(&i) = by_rule.get(&(rule.source.clone(), rule.target.clone())) {
                let count = &mut out.per_rule[i];
                count.tracks += 1;
                if found {
                    count.found += 1;
                } else {
                    count.missing += 1;
                }
            }
        }
        if out.samples.len() < sample_limit {
            out.samples.push(Translation { stored: stored.to_owned(), local: effective.to_owned(), found });
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rule(source: &str, target: &str) -> PathRule {
        PathRule { source: source.into(), target: target.into() }
    }

    fn rules(list: &[(&str, &str)]) -> PathRules {
        PathRules::new(&list.iter().map(|(s, t)| rule(s, t)).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn normalization_unifies_separators_and_drive_and_unc_forms() {
        assert_eq!(normalize(r"E:\Music\a.flac").as_deref(), Some("E:/Music/a.flac"));
        assert_eq!(normalize("e:/Music/").as_deref(), Some("E:/Music"));
        assert_eq!(normalize("E:").as_deref(), Some("E:/"));
        assert_eq!(normalize(r"\\nas\share\Music").as_deref(), Some("//nas/share/Music"));
        assert_eq!(normalize("//nas/share/Music/").as_deref(), Some("//nas/share/Music"));
        assert_eq!(normalize(r"\\?\C:\Users\dj").as_deref(), Some("C:/Users/dj"));
        assert_eq!(normalize(r"\\?\UNC\nas\share\x").as_deref(), Some("//nas/share/x"));
        assert_eq!(normalize("/Volumes/Music//Techno/./a").as_deref(), Some("/Volumes/Music/Techno/a"));
        assert_eq!(normalize("/").as_deref(), Some("/"));
        assert_eq!(normalize("Music/a.flac"), None);
        assert_eq!(normalize("EE:/x"), None);
        assert_eq!(normalize("//onlyserver"), None);
        assert_eq!(normalize(""), None);
    }

    #[test]
    fn a_rule_matches_on_a_component_boundary() {
        let r = rules(&[("E:/Music", "/mnt/data/Music")]);
        assert_eq!(r.translate("E:/Music/a.flac").as_deref(), Some("/mnt/data/Music/a.flac"));
        assert_eq!(r.translate("E:/Music").as_deref(), Some("/mnt/data/Music"));
        assert_eq!(r.translate("E:/Music Old/a.flac"), None);
        assert_eq!(r.translate("D:/Music/a.flac"), None);
        assert_eq!(r.translate("/Music/a.flac"), None);
    }

    #[test]
    fn windows_forms_ignore_case_and_separator_but_posix_is_exact() {
        let r = rules(&[(r"e:\music", "/mnt/m"), (r"\\NAS\Share", "/mnt/nas"), ("/Volumes/Old", "/mnt/old")]);
        assert_eq!(r.translate(r"E:\MUSIC\Sub\a.flac").as_deref(), Some("/mnt/m/Sub/a.flac"));
        assert_eq!(r.translate("//nas/share/x/a.flac").as_deref(), Some("/mnt/nas/x/a.flac"));
        assert_eq!(r.translate("/Volumes/Old/a.flac").as_deref(), Some("/mnt/old/a.flac"));
        assert_eq!(r.translate("/volumes/old/a.flac"), None);
    }

    #[test]
    fn the_local_side_keeps_its_own_separator_style() {
        let linux = rules(&[("/Volumes/Music", "/mnt/music/")]);
        assert_eq!(linux.translate("/Volumes/Music/a/b.mp3").as_deref(), Some("/mnt/music/a/b.mp3"));
        let windows = rules(&[("/Volumes/Music", r"D:\DJ\Music")]);
        assert_eq!(windows.translate("/Volumes/Music/a/b.mp3").as_deref(), Some(r"D:\DJ\Music\a\b.mp3"));
        let root = rules(&[("E:/", "/")]);
        assert_eq!(root.translate("E:/a.mp3").as_deref(), Some("/a.mp3"));
        let drive = rules(&[("/mnt/x", r"D:\")]);
        assert_eq!(drive.translate("/mnt/x/a.mp3").as_deref(), Some(r"D:\a.mp3"));
    }

    #[test]
    fn the_most_specific_rule_wins_whatever_the_order() {
        let list = [("E:/", "/mnt/e"), ("E:/Music/Techno", "/srv/techno"), ("E:/Music", "/mnt/music")];
        let forward = rules(&list);
        let mut reversed = list;
        reversed.reverse();
        let reversed = rules(&reversed);
        for r in [&forward, &reversed] {
            assert_eq!(r.translate("E:/Music/Techno/a.mp3").as_deref(), Some("/srv/techno/a.mp3"));
            assert_eq!(r.translate("E:/Music/House/a.mp3").as_deref(), Some("/mnt/music/House/a.mp3"));
            assert_eq!(r.translate("E:/Other/a.mp3").as_deref(), Some("/mnt/e/Other/a.mp3"));
            assert_eq!(r.matching("E:/Music/Techno/a.mp3").unwrap().source, "E:/Music/Techno");
        }
    }

    #[test]
    fn overlapping_rules_are_reported_with_the_narrow_one_winning() {
        let r = rules(&[("E:/", "/mnt/e"), ("E:/Music", "/mnt/music"), ("D:/Music", "/mnt/d")]);
        let overlaps = r.overlaps();
        assert_eq!(overlaps.len(), 1);
        assert_eq!(overlaps[0].broad.source, "E:/");
        assert_eq!(overlaps[0].narrow.source, "E:/Music");
        assert_eq!(rules(&[("E:/A", "/a"), ("E:/B", "/b")]).overlaps().len(), 0);
    }

    #[test]
    fn bad_and_repeated_rules_are_refused() {
        let err = |list: &[(&str, &str)]| PathRules::new(&list.iter().map(|(s, t)| rule(s, t)).collect::<Vec<_>>()).unwrap_err();
        assert_eq!(err(&[("Music", "/m")]), RuleError::BadSource("Music".into()));
        assert_eq!(err(&[("", "/m")]), RuleError::BadSource(String::new()));
        assert_eq!(err(&[("E:/", "")]), RuleError::BadTarget(String::new()));
        assert_eq!(err(&[("E:/", "music")]), RuleError::BadTarget("music".into()));
        assert_eq!(err(&[("E:/Music", "/a"), (r"e:\music\", "/b")]), RuleError::Duplicate(0, 1));
        assert!(PathRules::new(&[]).unwrap().is_empty());
    }

    #[test]
    fn an_empty_rule_set_translates_nothing() {
        let none = PathRules::default();
        assert!(none.is_empty());
        assert_eq!(none.translate("E:/Music/a.flac"), None);
        assert!(none.matching("E:/Music/a.flac").is_none());
        assert_eq!(none.overlaps().len(), 0);
    }

    fn stored<'a>(paths: &'a [&'a str], found: &'a [&str]) -> Vec<(&'a str, bool)> {
        paths.iter().map(|p| (*p, found.contains(p))).collect()
    }

    #[test]
    fn discovery_lists_the_highest_useful_roots_not_every_child() {
        let paths = [
            "E:/Music/Techno/a.mp3",
            "E:/Music/House/b.mp3",
            "E:/Music/House/Deep/c.mp3",
            "E:/Samples/d.wav",
            "E:/loose.mp3",
            r"D:\Crates\e.mp3",
            "//nas/share/Pool/f.mp3",
            "/Volumes/Old/Set/g.mp3",
            "/Volumes/Old/h.mp3",
            "/home/dj/Music/i.mp3",
            "/data/Tracks/j.mp3",
            "/media/dj/USB/Tracks/k.mp3",
        ];
        let roots = discover_roots(stored(&paths, &[]));
        let names: Vec<_> = roots.iter().map(|r| r.source.as_str()).collect();
        assert_eq!(
            names,
            [
                "E:/Music",
                "E:/Samples",
                "E:/",
                "D:/Crates",
                "//nas/share/Pool",
                "/Volumes/Old/Set",
                "/Volumes/Old",
                "/home/dj/Music",
                "/data/Tracks",
                "/media/dj/USB/Tracks",
            ]
        );
        assert_eq!(roots[0].tracks, 3);
        assert_eq!(roots[0].missing, 3);
        assert_eq!(roots[0].samples.len(), 3);
    }

    #[test]
    fn discovery_ignores_tracks_whose_files_are_found() {
        let paths = ["E:/Music/a.mp3", "E:/Music/b.mp3", "E:/Other/c.mp3"];
        let roots = discover_roots(stored(&paths, &["E:/Music/a.mp3", "E:/Music/b.mp3"]));
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].source, "E:/Other");
        assert_eq!(discover_roots(stored(&paths, &paths)).len(), 0);
        assert_eq!(discover_roots([("relative/a.mp3", false)]).len(), 0);
    }

    #[test]
    fn discovery_merges_spellings_of_one_root() {
        let roots = discover_roots([(r"E:\Music\a.mp3", false), ("e:/music/b.mp3", false)]);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].tracks, 2);
    }

    #[test]
    fn children_of_a_root_support_a_narrower_override() {
        let paths = ["E:/Music/Techno/a.mp3", "E:/Music/Techno/Sub/b.mp3", "E:/Music/House/c.mp3", "E:/Music/d.mp3", "E:/Other/e.mp3"];
        let kids = child_roots("E:/Music", stored(&paths, &[]));
        let names: Vec<_> = kids.iter().map(|r| (r.source.as_str(), r.tracks)).collect();
        assert_eq!(names, [("E:/Music/Techno", 2), ("E:/Music/House", 1)]);
        assert_eq!(child_roots("E:/Nowhere", stored(&paths, &[])).len(), 0);
    }

    #[test]
    fn preview_counts_found_and_missing_and_samples() {
        let r = rules(&[("E:/Music", "/mnt/music"), ("E:/Music/Techno", "/srv/techno")]);
        let tracks = [
            ("E:/Music/House/a.mp3", "E:/Music/House/a.mp3", "/mnt/music/House/a.mp3"),
            ("E:/Music/Techno/b.mp3", "E:/Music/Techno/b.mp3", "/srv/techno/b.mp3"),
            ("E:/Music/Techno/c.mp3", "E:/Music/Techno/c.mp3", "/srv/techno/c.mp3"),
            ("/home/dj/d.mp3", "/home/dj/d.mp3", "/home/dj/d.mp3"),
            ("/home/dj/gone.mp3", "/home/dj/gone.mp3", "/home/dj/gone.mp3"),
        ];
        let there = ["/mnt/music/House/a.mp3", "/srv/techno/b.mp3", "/home/dj/d.mp3"];
        let p = preview(&r, tracks.iter().copied(), |path| there.contains(&path), 2);
        assert_eq!((p.total, p.mapped, p.mapped_found, p.mapped_missing), (5, 3, 2, 1));
        assert_eq!((p.found_before, p.missing_before), (1, 4));
        assert_eq!((p.found_after, p.missing_after), (3, 2));
        assert_eq!(p.samples.len(), 2);
        assert_eq!(p.samples[0], Translation { stored: "E:/Music/House/a.mp3".into(), local: "/mnt/music/House/a.mp3".into(), found: true });
        assert_eq!(p.per_rule[0], RuleCount { tracks: 1, found: 1, missing: 0 });
        assert_eq!(p.per_rule[1], RuleCount { tracks: 2, found: 1, missing: 1 });
    }

    #[test]
    fn the_active_rules_start_empty_and_can_be_replaced() {
        // Other tests never set the global, so this is the only writer.
        assert!(active().is_empty());
        set_active(rules(&[("E:/", "/mnt/e")]));
        assert_eq!(active().translate("E:/a").as_deref(), Some("/mnt/e/a"));
        set_active(PathRules::default());
        assert!(active().is_empty());
    }
}
