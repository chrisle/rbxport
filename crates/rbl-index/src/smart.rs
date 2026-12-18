//! Intelligent playlists: the rule in `djmdPlaylist.SmartList`, parsed and
//! evaluated over the columns.
//!
//! rekordbox stores the rule as a small XML document on one line, with no
//! XML declaration (spaced out here):
//!
//! ```xml
//! <NODE Id="-1535466113" LogicalOperator="1" AutomaticUpdate="0">
//!   <CONDITION PropertyName="genre" Operator="8" ValueUnit="" ValueLeft="House" ValueRight=""/>
//!   <CONDITION PropertyName="bpm" Operator="5" ValueUnit="0" ValueLeft="12000" ValueRight="12650"/>
//! </NODE>
//! ```
//!
//! [OBS: rekordbox 7.2.14 on chris-win11, issue #151: the `SmartList` of
//! intelligent playlists made in its Create New Intelligent Playlist dialog
//! on a scratch library; static, rekordbox 7.2.19 arm64
//! `SmartPlaylistComp::buttonClicked` builds the rule with
//! `SmartPlaylist::Node::createNode(id, logic, false)` and
//! `Condition::createCondition`, and stores
//! `XmlElement::toString` with no default header and no new-line characters
//! through `db::DatabaseIF::modifySmartListCriteria`]. `Id` is the
//! playlist's own id as a signed 32-bit integer, `AutomaticUpdate` is always
//! `0`, and a BPM is stored times 100 ([`bpm_to_stored`]).
//!
//! `LogicalOperator` 1 is "all of the following", 2 "any of". The operators
//! are numbered as rekordbox's picker lists them: equal, not equal, greater,
//! less, in range, in the last, not in the last, contains, does not contain,
//! starts with, ends with. The property names are rekordbox's own internal
//! ones (`name` is the title, `counter` the play count, `grouping` the
//! colour, `producer` the composer, `stockDate` the date added, `myTag` a
//! My Tag).
//!
//! A `myTag` condition names the tag by its `djmdMyTag.ID` in `ValueLeft`
//! and is answered from the track's tags (`djmdSongMyTag`) [OBS: static,
//! rekordbox 7.2.19 arm64 `db::getSmartlistCondition` reads `ValueLeft` with
//! `XmlElement::getIntAttribute` for `myTag`, and `db::operate` answers that
//! property only for operator 8 (the tag is among the track's) and 9 (it is
//! not, which an untagged track satisfies); every other operator is false].
//!
//! Read with `rbl_core::xml`'s scanner: the document is a flat handful of
//! elements with quoted attributes, and a rule that does not parse is
//! simply a playlist with nothing in it.
//!
//! How each property's value is written [OBS: the same rekordbox 7.2.14
//! rules, and 7.2.19 `db::getSmartlistCondition`, which reads each one]:
//! text properties (`key` among them, by its name) as typed; `bpm` as an
//! integer times 100 in `ValueLeft`, `ValueRight` and `ValueUnit`;
//! `duration` in whole seconds; `rating` in stars, with `ValueRight` `0`
//! outside a range; `grouping` as the `ColorID`, `0` for No Color; dates as
//! `YYYY-MM-DD`; "in the last" as a count with `ValueUnit` `day` or `month`,
//! the only two units rekordbox offers; `myTag` as the tag's id, printed as
//! a signed 32-bit integer ([`my_tag_value`]).

use rbl_core::xml::{tags, Tag};

use crate::strings::fold_smart;
use crate::{Library, Row, NO_ID};

/// How a group combines its conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Logic {
    /// Every condition must hold (`LogicalOperator="1"`).
    All,
    /// Any one condition suffices (`LogicalOperator="2"`).
    Any,
}

/// The comparison a condition makes, numbered as rekordbox numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Equal,
    NotEqual,
    Greater,
    Less,
    InRange,
    InLast,
    NotInLast,
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
}

impl Operator {
    /// The number rekordbox stores.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Equal => "1",
            Self::NotEqual => "2",
            Self::Greater => "3",
            Self::Less => "4",
            Self::InRange => "5",
            Self::InLast => "6",
            Self::NotInLast => "7",
            Self::Contains => "8",
            Self::NotContains => "9",
            Self::StartsWith => "10",
            Self::EndsWith => "11",
        }
    }

    /// The operator with this number.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Some(match integer(code)? {
            1 => Self::Equal,
            2 => Self::NotEqual,
            3 => Self::Greater,
            4 => Self::Less,
            5 => Self::InRange,
            6 => Self::InLast,
            7 => Self::NotInLast,
            8 => Self::Contains,
            9 => Self::NotContains,
            10 => Self::StartsWith,
            11 => Self::EndsWith,
            _ => return None,
        })
    }
}

/// What a condition looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Artist,
    Album,
    AlbumArtist,
    OriginalArtist,
    Composer,
    Remixer,
    MixName,
    Genre,
    Label,
    Key,
    Title,
    Comment,
    FileName,
    Bpm,
    Rating,
    Color,
    PlayCount,
    Duration,
    Year,
    DateAdded,
    DateCreated,
    DateReleased,
    /// A My Tag, by its `djmdMyTag.ID`.
    MyTag,
    /// A property the index does not hold. Never matches.
    Unsupported,
}

impl Property {
    /// rekordbox's internal name for the property, the one in the XML.
    /// `Unsupported` has none; it is written as an empty name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::Album => "album",
            Self::AlbumArtist => "albumArtist",
            Self::OriginalArtist => "originalArtist",
            Self::Composer => "producer",
            Self::Remixer => "remixedBy",
            Self::MixName => "mixName",
            Self::Genre => "genre",
            Self::Label => "label",
            Self::Key => "key",
            Self::Title => "name",
            Self::Comment => "comments",
            Self::FileName => "fileName",
            Self::Bpm => "bpm",
            Self::Rating => "rating",
            Self::Color => "grouping",
            Self::PlayCount => "counter",
            Self::Duration => "duration",
            Self::Year => "year",
            Self::DateAdded => "stockDate",
            Self::DateCreated => "dateCreated",
            Self::DateReleased => "dateReleased",
            Self::MyTag => "myTag",
            Self::Unsupported => "",
        }
    }

    /// The property rekordbox calls `name` in the XML.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        for (candidate, property) in [
            ("artist", Self::Artist),
            ("album", Self::Album),
            ("albumArtist", Self::AlbumArtist),
            ("originalArtist", Self::OriginalArtist),
            ("producer", Self::Composer),
            ("remixedBy", Self::Remixer),
            ("mixName", Self::MixName),
            ("genre", Self::Genre),
            ("label", Self::Label),
            ("key", Self::Key),
            ("name", Self::Title),
            ("comments", Self::Comment),
            ("fileName", Self::FileName),
            ("bpm", Self::Bpm),
            ("rating", Self::Rating),
            ("grouping", Self::Color),
            ("counter", Self::PlayCount),
            ("duration", Self::Duration),
            ("year", Self::Year),
            ("stockDate", Self::DateAdded),
            ("dateCreated", Self::DateCreated),
            ("dateReleased", Self::DateReleased),
            ("myTag", Self::MyTag),
        ] {
            if name.eq_ignore_ascii_case(candidate) {
                return property;
            }
        }

        Self::Unsupported
    }
}

/// One line of the rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub property: Property,
    pub operator: Operator,
    pub left: String,
    pub right: String,
    /// The unit of an "in the last" count: `day`, `week`, `month` or `year`.
    pub unit: String,
}

/// A group of conditions, or of groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub logic: Logic,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Condition(Condition),
    Group(Group),
}

/// A parsed rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartRule {
    pub root: Group,
}

impl SmartRule {
    /// Parses the XML. `None` when its first element is not a complete `NODE`.
    #[must_use]
    pub fn parse(xml: &str) -> Option<Self> {
        let mut tags = tags(smart_document(xml)?).into_iter();
        let Tag::Open { name, attributes, closed } = tags.next()? else {
            return None;
        };
        if !name.eq_ignore_ascii_case("NODE") {
            return None;
        }

        let logic = if integer(attribute(&attributes, "LogicalOperator")) == Some(2) {
            Logic::Any
        } else {
            Logic::All
        };
        let mut root = Group { logic, items: Vec::new() };
        if closed {
            return Some(Self { root });
        }

        let mut open = vec![name];
        for tag in tags {
            match tag {
                Tag::Open { name, attributes, closed } => {
                    if open.len() == 1 && name.eq_ignore_ascii_case("CONDITION") {
                        if let Some(condition) = condition(&attributes) {
                            root.items.push(Item::Condition(condition));
                        }
                    }

                    if !closed {
                        open.push(name);
                    }
                }
                Tag::Close { .. } if open.len() == 1 => {
                    return Some(Self { root });
                }
                Tag::Close { name } => {
                    let opened = open.pop()?;
                    if !opened.eq_ignore_ascii_case(&name) {
                        return None;
                    }
                }
            }
        }
        None
    }

    /// The rule as `djmdPlaylist.SmartList` holds it, for the playlist with
    /// `id`, byte for byte as rekordbox writes it (see the module notes):
    /// one line, `NODE Id` the playlist id as a signed 32-bit integer,
    /// `AutomaticUpdate="0"`, then one `CONDITION` per condition, its
    /// attributes in rekordbox's order and escaped as JUCE escapes them
    /// ([`escape_attribute`]). A group with no conditions closes itself
    /// (`<NODE …/>`), as JUCE writes an element with no children; the
    /// editor never saves one.
    #[must_use]
    pub fn to_xml(&self, id: u64) -> String {
        use std::fmt::Write as _;
        fn write_group(out: &mut String, group: &Group, id: Option<u64>) {
            let logic = match group.logic {
                Logic::All => "1",
                Logic::Any => "2",
            };
            match id {
                Some(id) => {
                    let id = node_id(id);
                    let _ = write!(out, "<NODE Id=\"{id}\" LogicalOperator=\"{logic}\" AutomaticUpdate=\"0\"");
                }
                None => {
                    let _ = write!(out, "<NODE LogicalOperator=\"{logic}\"");
                }
            }
            if group.items.is_empty() {
                out.push_str("/>");
                return;
            }
            out.push('>');
            for item in &group.items {
                match item {
                    Item::Condition(c) => {
                        let _ = write!(
                            out,
                            "<CONDITION PropertyName=\"{}\" Operator=\"{}\" ValueUnit=\"{}\" ValueLeft=\"{}\" ValueRight=\"{}\"/>",
                            c.property.name(),
                            c.operator.code(),
                            escape_attribute(&c.unit),
                            escape_attribute(&c.left),
                            escape_attribute(&c.right),
                        );
                    }
                    Item::Group(g) => write_group(out, g, None),
                }
            }
            out.push_str("</NODE>");
        }
        let mut out = String::with_capacity(128 + self.root.items.len() * 96);
        write_group(&mut out, &self.root, Some(id));
        out
    }

    /// How many conditions name something the index cannot answer.
    #[must_use]
    pub fn unsupported(&self) -> usize {
        fn count(group: &Group) -> usize {
            group
                .items
                .iter()
                .map(|item| match item {
                    Item::Condition(c) => usize::from(c.property == Property::Unsupported),
                    Item::Group(g) => count(g),
                })
                .sum()
        }
        count(&self.root)
    }

    /// Whether the rule admits one track, evaluated on its own.
    ///
    /// `Library::playlists_containing` asks this of each intelligent
    /// playlist, which costs the rule's conditions against one row instead
    /// of evaluating the rule over the whole library per call.
    #[must_use]
    pub fn admits(&self, library: &Library, row: Row, today: &Date) -> bool {
        CompiledGroup::from(&self.root, library, today).matches(library, row)
    }

    /// The rows of the library the rule admits, in collection order.
    #[must_use]
    pub fn evaluate(&self, library: &Library) -> Vec<Row> {
        self.evaluate_on(library, &Date::today())
    }

    /// As [`evaluate`](Self::evaluate), with the date the relative
    /// conditions count back from.
    #[must_use]
    pub fn evaluate_on(&self, library: &Library, today: &Date) -> Vec<Row> {
        let compiled = CompiledGroup::from(&self.root, library, today);
        let count = u32::try_from(library.len()).unwrap_or(u32::MAX);
        (0..count).filter(|&row| compiled.matches(library, row)).collect()
    }
}

fn smart_document(mut xml: &str) -> Option<&str> {
    loop {
        xml = xml.trim_start_matches(char::is_whitespace);
        if let Some(comment) = xml.strip_prefix("<!--") {
            let end = comment.find("-->")?;
            xml = comment.get(end + 3..)?;
            continue;
        }
        if let Some(instruction) = xml.strip_prefix("<?") {
            let end = instruction.find("?>")?;
            xml = instruction.get(end + 2..)?;
            continue;
        }

        return xml.starts_with('<').then_some(xml);
    }
}

fn condition(attributes: &[(String, String)]) -> Option<Condition> {
    let operator = Operator::from_code(attribute(attributes, "Operator"))?;
    Some(Condition {
        property: Property::from_name(attribute(attributes, "PropertyName")),
        operator,
        left: attribute(attributes, "ValueLeft").to_owned(),
        right: attribute(attributes, "ValueRight").to_owned(),
        unit: attribute(attributes, "ValueUnit").to_owned(),
    })
}

fn attribute<'a>(attributes: &'a [(String, String)], name: &str) -> &'a str {
    attributes
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .unwrap_or_default()
}

fn integer(text: &str) -> Option<i32> {
    text.trim().parse().ok()
}

// ------------------------------------------------------------------- writing

/// The `NODE Id` rekordbox writes: the playlist's id, an unsigned 32-bit
/// `djmdPlaylist.ID`, passed to `XmlElement::setAttribute(…, int)`, so an id
/// past 2^31 is written negative [OBS: rekordbox 7.2.14, playlist 2759501183
/// written `Id="-1535466113"`, 93964985 written as itself].
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "rekordbox's own int conversion of the id: keep the low 32 bits, read them signed"
)]
fn node_id(id: u64) -> i32 {
    id as u32 as i32
}

/// An attribute value escaped as JUCE's `XmlElement` escapes one, which is
/// how rekordbox writes `SmartList` [OBS: static, rekordbox 7.2.19
/// `juce::XmlOutputFunctions::escapeIllegalXmlChars` @0x1024f3014 and its
/// `legalChars` table @0x103882c84, which is JUCE's stock table
/// `{0,0,0,0,187,255,255,175,255,255,255,191,254,255,255,127}`: a printable
/// ASCII character other than `"`, `&`, `<`, `>`, `^` and `` ` `` is written
/// as it is; the function's switch covers only 0x0a..0x3e, so `"`, `&`, `<`
/// and `>` become `&quot;`, `&amp;`, `&lt;` and `&gt;`, and everything else
/// (`^`, `` ` ``, control characters, new lines — attributes are written
/// with `changeNewLines` set, `writeElementAsText` @0x1024f2b6c — and every
/// non-ASCII character) goes to the default branch and becomes a decimal
/// character reference; rekordbox 7.2.14 wrote `<&">` as
/// `&lt;&amp;&quot;&gt;`]. So `'` stays as it is, `^` becomes `&#94;`,
/// `` ` `` becomes `&#96;` and `é` becomes `&#233;`.
#[must_use]
pub fn escape_attribute(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("&quot;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            ' '..='~' if c != '^' && c != '`' => out.push(c),
            _ => {
                let _ = write!(out, "&#{};", u32::from(c));
            }
        }
    }
    out
}

/// A BPM as the editor shows it (`128`, `126.5`) turned into what
/// rekordbox stores: the BPM times 100, as text [OBS: rekordbox 7.2.14
/// stored `120` to `126.5` as `ValueLeft="12000" ValueRight="12650"`;
/// static, rekordbox 7.2.19 `SmartPlaylist::Condition::createCondition`
/// @0x102164dd8 takes the whole part times 100, plus the first digit after
/// the point times 10, plus the second, each read with `getIntValue`, and
/// does the same to `ValueUnit`, so an empty value is stored `0`].
#[must_use]
pub fn bpm_to_stored(text: &str) -> String {
    let stored = match text.find('.') {
        None => my_tag_key(text).wrapping_mul(100),
        Some(point) => {
            let whole = my_tag_key(text.get(..point).unwrap_or_default());
            let digit = |at: usize| my_tag_key(text.get(at..at + 1).unwrap_or_default());
            whole.wrapping_mul(100).wrapping_add(digit(point + 1).wrapping_mul(10)).wrapping_add(digit(point + 2))
        }
    };
    stored.to_string()
}

/// A stored BPM (`12650`) as the editor shows it (`126.5`): hundredths,
/// with trailing zeros dropped [OBS: rekordbox 7.2.14 shows a stored `120`
/// and `126` as `1.2` and `1.26`].
#[must_use]
pub fn bpm_for_editor(stored: &str) -> String {
    let value = i64::from(my_tag_key(stored));
    let sign = if value < 0 { "-" } else { "" };
    let whole = value.abs() / 100;
    let hundredths = value.abs() % 100;
    match hundredths {
        0 => format!("{sign}{whole}"),
        h if h % 10 == 0 => format!("{sign}{whole}.{}", h / 10),
        h => format!("{sign}{whole}.{h:02}"),
    }
}

impl Condition {
    /// A condition from the editor's values, stored as rekordbox's dialog
    /// stores them (see the module notes): a BPM times 100 in all three
    /// values, a rating outside a range with `ValueRight` `0`, and a My Tag
    /// as its id in signed 32-bit form ([`my_tag_value`]).
    #[must_use]
    pub fn from_editor(property: Property, operator: Operator, left: &str, right: &str, unit: &str) -> Self {
        let (left, right, unit) = match property {
            Property::Bpm => (bpm_to_stored(left), bpm_to_stored(right), bpm_to_stored(unit)),
            Property::MyTag => (my_tag_value(left), right.to_owned(), unit.to_owned()),
            // [OBS: rekordbox 7.2.14 stored "more than two stars" as
            // `ValueLeft="2" ValueRight="0"`; static, 7.2.19
            // `ConditionComp::sliderValueChanged` sets `ValueRight` to `0`
            // whenever the second slider, the range's, is hidden.]
            Property::Rating if operator != Operator::InRange => (left.to_owned(), "0".to_owned(), unit.to_owned()),
            _ => (left.to_owned(), right.to_owned(), unit.to_owned()),
        };
        Self { property, operator, left, right, unit }
    }

    /// The condition's values as the editor shows them: `(left, right,
    /// unit)`, a BPM in BPM rather than hundredths, and no unit on one.
    #[must_use]
    pub fn editor_values(&self) -> (String, String, String) {
        match self.property {
            Property::Bpm => {
                let right = if self.operator == Operator::InRange { bpm_for_editor(&self.right) } else { String::new() };
                (bpm_for_editor(&self.left), right, String::new())
            }
            Property::Rating if self.operator != Operator::InRange => {
                (self.left.clone(), String::new(), self.unit.clone())
            }
            _ => (self.left.clone(), self.right.clone(), self.unit.clone()),
        }
    }
}

// ---------------------------------------------------------------- evaluation

/// A rule with its values parsed once, so the row loop compares integers and
/// folded strings without allocating.
struct CompiledGroup {
    logic: Logic,
    items: Vec<CompiledItem>,
}

enum CompiledItem {
    Condition(CompiledCondition),
    Group(CompiledGroup),
}

struct CompiledCondition {
    property: Property,
    operator: Operator,
    /// The text value, folded, for the string properties.
    text: String,
    /// The numeric bounds, for the number and date properties: the value,
    /// or the two ends of a range, or the earliest day of "in the last".
    low: i64,
    high: i64,
    /// Whether the date operands needed by this operator converted. rekordbox
    /// excludes an invalid rule value except that a valid track date remains
    /// unequal to it.
    date_bounds_valid: bool,
}

impl CompiledGroup {
    fn from(group: &Group, library: &Library, today: &Date) -> Self {
        Self {
            logic: group.logic,
            items: group
                .items
                .iter()
                .map(|item| match item {
                    Item::Condition(c) => CompiledItem::Condition(CompiledCondition::from(c, library, today)),
                    Item::Group(g) => CompiledItem::Group(Self::from(g, library, today)),
                })
                .collect(),
        }
    }

    fn matches(&self, library: &Library, row: Row) -> bool {
        if self.items.is_empty() {
            return false;
        }

        match self.logic {
            Logic::All => self.items.iter().all(|item| item.matches(library, row)),
            Logic::Any => self.items.iter().any(|item| item.matches(library, row)),
        }
    }
}

impl CompiledItem {
    fn matches(&self, library: &Library, row: Row) -> bool {
        match self {
            Self::Condition(c) => c.matches(library, row),
            Self::Group(g) => g.matches(library, row),
        }
    }
}

impl CompiledCondition {
    fn from(condition: &Condition, library: &Library, today: &Date) -> Self {
        let mut date_bounds_valid = true;
        let (low, high) = match condition.property {
            Property::Bpm => (whole(&condition.left), whole(&condition.right)),
            Property::Duration => (seconds(&condition.left), seconds(&condition.right)),
            Property::Rating | Property::PlayCount | Property::Year => {
                (whole(&condition.left), whole(&condition.right))
            }
            Property::Color => (color_id(&condition.left), color_id(&condition.right)),
            Property::MyTag => (i64::from(my_tag_key(&condition.left)), 0),
            Property::DateAdded | Property::DateCreated | Property::DateReleased => {
                match condition.operator {
                    Operator::InLast | Operator::NotInLast => {
                        let back = relative_count(&condition.left);
                        (today.minus(back, &condition.unit).days(), today.days())
                    }
                    Operator::InRange => {
                        let low = smart_date(&condition.left);
                        let high = smart_date(&condition.right);
                        date_bounds_valid = low.is_some() && high.is_some();
                        (low.unwrap_or_default(), high.unwrap_or_default())
                    }
                    _ => {
                        let low = smart_date(&condition.left);
                        date_bounds_valid = low.is_some();
                        (low.unwrap_or_default(), 0)
                    }
                }
            }
            _ => (0, 0),
        };
        let text = match condition.property {
            // A key is picked from the library's own names, so the folded
            // name is what to compare [ASSUME: rekordbox writes the name,
            // not the `djmdKey` id, into `ValueLeft`].
            Property::Key => fold_smart(condition.left.trim()),
            _ => fold_smart(&condition.left),
        };
        let _ = library;
        Self {
            property: condition.property,
            operator: condition.operator,
            text,
            low,
            high,
            date_bounds_valid,
        }
    }

    #[inline]
    fn matches(&self, lib: &Library, row: Row) -> bool {
        let index = row as usize;
        match self.property {
            Property::Artist => self.text_matches(
                lib.artists
                    .name(lib.artist.get(index).copied().unwrap_or(NO_ID)),
            ),
            Property::Album => self.text_matches(
                lib.albums
                    .name(lib.album.get(index).copied().unwrap_or(NO_ID)),
            ),
            Property::AlbumArtist => self.text_matches(lib.search_extra[1].get(index)),
            Property::OriginalArtist => self.text_matches(lib.search_extra[3].get(index)),
            Property::Composer => self.text_matches(lib.search_extra[0].get(index)),
            Property::Remixer => self.text_matches(lib.search_extra[2].get(index)),
            Property::MixName => self.text_matches(lib.search_extra[4].get(index)),
            Property::Genre => self.text_matches(
                lib.genres
                    .name(lib.genre.get(index).copied().unwrap_or(NO_ID)),
            ),
            Property::Label => self.text_matches(
                lib.labels
                    .name(lib.label.get(index).copied().unwrap_or(NO_ID)),
            ),
            Property::Key => {
                self.text_matches(lib.keys.name(lib.key.get(index).copied().unwrap_or(NO_ID)))
            }
            Property::Title => self.text_matches(lib.title.get(index)),
            // Not folded ahead of time: comments and file names are searched
            // by the query through the haystack, not compared on their own,
            // so a rule on them folds per row. A few milliseconds over the
            // whole library, once per open, not per keystroke.
            Property::Comment => self.text_matches(lib.comment.get(index)),
            Property::FileName => self.text_matches(lib.file_name.get(index)),
            Property::Bpm => {
                self.number_matches(i64::from(lib.bpm_x100.get(index).copied().unwrap_or(0)))
            }
            Property::Rating => {
                self.number_matches(i64::from(lib.rating.get(index).copied().unwrap_or(0)))
            }
            Property::Color => {
                self.number_matches(i64::from(lib.color.get(index).copied().unwrap_or(0)))
            }
            Property::PlayCount => {
                self.number_matches(i64::from(lib.play_count.get(index).copied().unwrap_or(0)))
            }
            Property::Duration => {
                self.number_matches(i64::from(lib.length_sec.get(index).copied().unwrap_or(0)))
            }
            Property::Year => {
                self.number_matches(i64::from(lib.year.get(index).copied().unwrap_or(0)))
            }
            Property::DateAdded | Property::DateCreated => {
                self.date_matches(lib.date_added.get(index))
            }
            Property::DateReleased => self.date_matches(lib.release_date.get(index)),
            Property::MyTag => self.tag_matches(lib.my_tag_keys(index)),
            Property::Unsupported => false,
        }
    }

    fn text_matches(&self, text: &str) -> bool {
        let folded = fold_smart(text);
        let folded = folded.as_str();
        let wanted = self.text.as_str();
        match self.operator {
            Operator::Equal => folded == wanted,
            Operator::NotEqual => folded != wanted,
            Operator::Contains => {
                !folded.is_empty() && !wanted.is_empty() && folded.contains(wanted)
            }
            Operator::NotContains => {
                !folded.is_empty() && !wanted.is_empty() && !folded.contains(wanted)
            }
            Operator::StartsWith => {
                !folded.is_empty() && !wanted.is_empty() && folded.starts_with(wanted)
            }
            Operator::EndsWith => {
                !folded.is_empty() && !wanted.is_empty() && folded.ends_with(wanted)
            }
            // Ordering a name makes no sense; rekordbox does not offer it.
            Operator::Greater
            | Operator::Less
            | Operator::InRange
            | Operator::InLast
            | Operator::NotInLast => false,
        }
    }

    fn number_matches(&self, value: i64) -> bool {
        match self.operator {
            Operator::Equal => value == self.low,
            Operator::NotEqual => value != self.low,
            Operator::Greater => value > self.low,
            Operator::Less => value < self.low,
            Operator::InRange => value >= self.low && value <= self.high,
            Operator::InLast
            | Operator::NotInLast
            | Operator::Contains
            | Operator::NotContains
            | Operator::StartsWith
            | Operator::EndsWith => false,
        }
    }

    /// rekordbox's `myTag` comparison: whether the tag is among the
    /// track's. Only "contains" and "does not contain" answer; see the
    /// module notes.
    fn tag_matches(&self, keys: &[i32]) -> bool {
        let wanted = i32::try_from(self.low).unwrap_or_default();
        match self.operator {
            Operator::Contains => keys.contains(&wanted),
            Operator::NotContains => !keys.contains(&wanted),
            _ => false,
        }
    }

    fn date_matches(&self, text: &str) -> bool {
        let Some(days) = smart_date(text) else {
            return false;
        };
        if !self.date_bounds_valid {
            return self.operator == Operator::NotEqual;
        }
        match self.operator {
            Operator::Equal => days == self.low,
            Operator::NotEqual => days != self.low,
            Operator::Greater => days > self.low,
            Operator::Less | Operator::NotInLast => days < self.low,
            Operator::InRange => days >= self.low && days <= self.high,
            Operator::InLast => days >= self.low,
            Operator::Contains | Operator::NotContains | Operator::StartsWith | Operator::EndsWith => false,
        }
    }
}

/// Convert the ten-character date values used by Smart Playlists.
///
/// rekordbox reads the year, month and day from fixed positions, ignores the
/// two separators, and lets the C calendar routines normalize overflowing
/// fields. The conversion reports only positive `_mktime64` values, whose
/// supported calendar ends in 3000.
fn smart_date(text: &str) -> Option<i64> {
    if text.contains('\0') {
        return None;
    }

    let mut chars = text.chars();
    let year = positional_number(&mut chars, 4)?;
    chars.next()?;
    let month = positional_number(&mut chars, 2)?;
    chars.next()?;
    let day = positional_number(&mut chars, 2)?;
    if chars.next().is_some() {
        return None;
    }

    let total_months = year.checked_mul(12)?.checked_add(month)?.checked_sub(1)?;
    let normalized_year = total_months.div_euclid(12);
    let normalized_month = total_months.rem_euclid(12) + 1;
    let days = days_from_civil(normalized_year, normalized_month, 1).checked_add(day - 1)?;
    let normalized = Date::from_days(days);

    (days > 0 && normalized.year <= 3000).then_some(days)
}

fn positional_number(chars: &mut impl Iterator<Item = char>, width: usize) -> Option<i64> {
    (0..width).try_fold(0_i64, |value, _| {
        let character = chars.next()?;
        Some(value * 10 + i64::from(u32::from(character)) - i64::from(u32::from('0')))
    })
}

/// A duration in whole seconds, from `300` or `5:00`.
fn seconds(text: &str) -> i64 {
    let text = text.trim();
    if let Some((minutes, secs)) = text.split_once(':') {
        return whole(minutes) * 60 + whole(secs);
    }
    whole(text)
}

/// A numeric rule value, truncated and clamped to rekordbox's signed range.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the clamp defines the conversion range"
)]
fn whole(text: &str) -> i64 {
    let value = text.trim().parse::<f64>().unwrap_or(0.0);
    (value.trunc() as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
}

/// A relative-date count. Unlike the other numeric fields, rekordbox accepts
/// only a whole integer here and treats invalid or negative input as zero.
fn relative_count(text: &str) -> i64 {
    text.trim().parse::<i64>().unwrap_or(0).max(0)
}

/// A My Tag id as rekordbox compares it: the text read as a 32-bit signed
/// integer the way JUCE's `String::getIntValue` reads it — leading
/// whitespace skipped, an optional sign, then decimal digits up to the
/// first non-digit, anything unreadable 0 [OBS: static, rekordbox 7.2.19
/// reads both the rule's `ValueLeft` and compares the track's tags as
/// 32-bit integers]. Ids past 2^31 wrap, as the macOS C library's `atoi`
/// that rekordbox 7.3.0's JUCE `getIntValue` calls wraps them [OBS: static,
/// @0x1025bd51c]; on Windows `atoi` saturates them instead, which is why rbx
/// writes the signed form ([`my_tag_value`], issue #1376). rekordbox's own
/// dialog and `DatabaseMediator::fixMyTagIdsInSmartlistCriteria`
/// (@0x1019b0c08) write a rule's `ValueLeft` from an `int`, so the signed
/// form. Reading the track's `djmdSongMyTag.MyTagID` the same way is
/// [ASSUME]: where rekordbox fills a track's tag list was not traced.
#[must_use]
pub fn my_tag_key(text: &str) -> i32 {
    let mut chars = text.trim_start().chars().peekable();
    let negative = match chars.peek() {
        Some('-') => {
            chars.next();
            true
        }
        Some('+') => {
            chars.next();
            false
        }
        _ => false,
    };
    let mut value: i32 = 0;
    for c in chars {
        let Some(digit) = c.to_digit(10) else { break };
        let digit = i32::try_from(digit).unwrap_or_default();
        value = value.wrapping_mul(10).wrapping_add(digit);
    }
    if negative {
        value.wrapping_neg()
    } else {
        value
    }
}

/// A My Tag's id as rekordbox's dialog writes it into a rule's
/// `ValueLeft`: the id as a signed 32-bit integer, so a `djmdMyTag.ID` of
/// `3000000000` is stored as `-1294967296` (issue #1376).
///
/// [OBS: static, rekordbox 7.3.0 arm64.] `AppSyncDBController::addNewMyTag`
/// (@0x100ab13c4) takes the id from `juce::Random::nextInt` and keeps it as
/// an `Id(unsigned int)`, so about half of the tags rekordbox makes have an
/// id at or past 2^31 in `djmdMyTag.ID`. The dialog adds each tag to its
/// popup under the id as an `int` (`ConditionComp::ConditionComp`
/// @0x10227a850) and stores the pick with `String(int)` of
/// `ComboBox::getSelectedId` (`ConditionComp::comboBoxChanged`
/// @0x10227edd8), which prints such an id negative. It reads `ValueLeft`
/// back with `juce::String::getIntValue`, which this build of JUCE
/// implements as the C library's `atoi` (@0x1025bd51c; `getIntAttribute`
/// @0x102606f50 likewise). On Windows `atoi` returns `INT_MAX` for a value
/// past the `int` range [Microsoft's `atoi` reference], so an id written
/// unsigned matches no tag there: the dialog leaves the value empty and
/// red, and the condition admits no track [ASSUME: the Windows build reads
/// it through the same `atoi`; consistent with the reporter's screenshot].
/// The signed form reads the same through every `atoi`. An empty value — no
/// tag picked — is kept as it is, and [`my_tag_key`] still reads an
/// unsigned id that an older rbx stored.
#[must_use]
pub fn my_tag_value(text: &str) -> String {
    if text.trim().is_empty() {
        return text.to_owned();
    }
    my_tag_key(text).to_string()
}

/// A colour's `ColorID` as rekordbox reads it from a rule: the value read
/// as JUCE's `String::getIntValue` reads it, so a colour name that rbx
/// 1.6.0 and earlier stored (`"Pink"`) is `0`, No Color [OBS: static,
/// rekordbox 7.2.19 reads `grouping`'s `ValueLeft` with
/// `XmlElement::getIntAttribute`; rekordbox 7.2.14 wrote Pink as
/// `ValueLeft="1"` and No Color as `"0"`, issue #151]. rbx lists the same
/// tracks for such a rule as rekordbox does, and the editor shows it as the
/// colour it is read as (`asRead` in `SmartPlaylistEditor.tsx`).
fn color_id(text: &str) -> i64 {
    i64::from(my_tag_key(text))
}

/// A calendar day, for the date conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i64,
    pub month: i64,
    pub day: i64,
}

impl Date {
    /// The machine's local calendar date.
    #[must_use]
    pub fn today() -> Self {
        Self::parse(&rbl_core::time::local_date()).unwrap_or(Self {
            year: 1970,
            month: 1,
            day: 1,
        })
    }

    /// The first ten characters of a rekordbox date: `YYYY-MM-DD`, whatever
    /// follows.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let mut parts = text.get(..10)?.split('-');
        let year = parts.next()?.parse().ok()?;
        let month = parts.next()?.parse().ok()?;
        let day = parts.next()?.parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// Days since 1970-01-01, for comparing.
    #[must_use]
    pub fn days(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// The inclusive start of a relative-date window. A case-insensitive
    /// singular `month` starts on the last day of the month that many months
    /// back (so today's month never counts as one); every other spelling
    /// counts days, with today as the first day.
    #[must_use]
    pub fn minus(self, count: i64, unit: &str) -> Self {
        if unit.eq_ignore_ascii_case("month") {
            return self.months_back(count);
        }

        self.days_ago(count.max(1) - 1)
    }

    pub(crate) fn days_ago(self, count: i64) -> Self {
        Self::from_days(self.days() - count)
    }

    /// The last day of the month `count` months before this one (a count
    /// below one acts as one), which is the first day of the window.
    /// [OBS: static, rekordbox 7.2.19 arm64 `db::pastMonthToDay` takes
    /// `max(count - 1, 0)`, subtracts it from the current month, sets the
    /// day of month to 0 and passes the result through `mktime`, which
    /// normalises it to the last day of the month before; the five cutoffs
    /// in issue #255 fit]. `db::pastMonthToDay` then divides the `mktime`
    /// result by 86400 with no local-offset correction, so its day can be
    /// off by one around midnight [UNKNOWN: not reproduced here].
    fn months_back(self, count: i64) -> Self {
        let total = self.year * 12 + (self.month - 1) - count.max(1) + 1;
        let year = total.div_euclid(12);
        let month = total.rem_euclid(12) + 1;
        Self::from_days(days_from_civil(year, month, 1) - 1)
    }

    fn from_days(days: i64) -> Self {
        let (year, month, day) = civil_from_days(days);
        Self { year, month, day }
    }
}

/// Hinnant's days-from-civil.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Hinnant's civil-from-days.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_parses_into_its_conditions() {
        let rule = SmartRule::parse(
            r#"<NODE Id="1" LogicalOperator="2" AutomaticUpdate="1">
                 <CONDITION PropertyName="genre" Operator="8" ValueUnit="" ValueLeft="Tech &amp; House" ValueRight=""/>
                 <CONDITION PropertyName="bpm" Operator="5" ValueUnit="" ValueLeft="120" ValueRight="130"/>
               </NODE>"#,
        )
        .unwrap();
        assert_eq!(rule.root.logic, Logic::Any);
        assert_eq!(rule.root.items.len(), 2);
        let Item::Condition(first) = &rule.root.items[0] else { panic!() };
        assert_eq!(first.property, Property::Genre);
        assert_eq!(first.operator, Operator::Contains);
        assert_eq!(first.left, "Tech & House");
        assert_eq!(rule.unsupported(), 0);
    }

    #[test]
    fn only_direct_conditions_of_the_first_node_are_kept() {
        let rule = SmartRule::parse(
            r#"<?xml version="1.0"?><NODE LogicalOperator="1"><NODE LogicalOperator="2">
               <CONDITION PropertyName="myTag" Operator="1" ValueLeft="7" ValueRight=""/>
               </NODE><CONDITION PropertyName="rating" Operator="3" ValueLeft="3" ValueRight=""/></NODE>"#,
        )
        .unwrap();
        assert_eq!(rule.root.items.len(), 1);
        let Item::Condition(condition) = &rule.root.items[0] else { panic!() };
        assert_eq!(condition.property, Property::Rating);
        assert_eq!(rule.unsupported(), 0);

        let wrapped = SmartRule::parse(
            r#"<NODE LogicalOperator="1"><WRAP><CONDITION PropertyName="rating" Operator="3" ValueLeft="3"/></WRAP></NODE>"#,
        )
        .unwrap();
        assert_eq!(wrapped.root.items.len(), 0);
    }

    #[test]
    fn a_smart_document_requires_a_complete_first_node() {
        assert!(SmartRule::parse("").is_none());
        assert!(SmartRule::parse("<NODE/>").is_some());
        assert!(SmartRule::parse("\u{feff}<NODE/>").is_none());
        assert!(SmartRule::parse("leading<NODE/>").is_none());
        assert!(SmartRule::parse("\0<NODE/>").is_none());
        assert!(SmartRule::parse("<ROOT><NODE/></ROOT>").is_none());
        assert!(SmartRule::parse("<CONDITION/><NODE/>").is_none());
        assert!(SmartRule::parse("<NODE><CONDITION/>").is_none());
        assert!(SmartRule::parse("<NODE><CONDITION></NODE>").is_none());
        assert!(SmartRule::parse("<!--before--><?probe?><NODE></NODES>").is_some());
    }

    #[test]
    fn attributes_follow_rekordbox_case_and_integer_rules() {
        let rule = SmartRule::parse(
            r#"<NODE LogicalOperator="+2"><CONDITION PropertyName="GENRE" Operator="0001" ValueLeft="House"/></NODE>"#,
        )
        .unwrap();
        assert_eq!(rule.root.logic, Logic::Any);
        let Item::Condition(condition) = &rule.root.items[0] else { panic!() };
        assert_eq!(condition.property, Property::Genre);
        assert_eq!(condition.operator, Operator::Equal);

        let rule = SmartRule::parse(
            r#"<NODE logicaloperator="2"><CONDITION PropertyName=" genre " Operator="+1" ValueLeft="House"/></NODE>"#,
        )
        .unwrap();
        assert_eq!(rule.root.logic, Logic::All);
        let Item::Condition(condition) = &rule.root.items[0] else { panic!() };
        assert_eq!(condition.property, Property::Unsupported);
        assert_eq!(condition.operator, Operator::Equal);
    }

    #[test]
    fn a_rule_written_out_reads_back_the_same() {
        let rule = SmartRule {
            root: Group {
                logic: Logic::Any,
                items: vec![
                    Item::Condition(Condition {
                        property: Property::Genre,
                        operator: Operator::Contains,
                        left: "Tech & \"House\"".to_owned(),
                        right: String::new(),
                        unit: String::new(),
                    }),
                    Item::Condition(Condition {
                        property: Property::DateAdded,
                        operator: Operator::InLast,
                        left: "30".to_owned(),
                        right: String::new(),
                        unit: "day".to_owned(),
                    }),
                ],
            },
        };
        let xml = rule.to_xml(4_290_236_987);
        assert!(xml.starts_with("<NODE Id=\"-4730309\" LogicalOperator=\"2\" AutomaticUpdate=\"0\"><CONDITION PropertyName=\"genre\" Operator=\"8\""));
        assert_eq!(SmartRule::parse(&xml).unwrap(), rule);
    }

    fn one(property: Property, operator: Operator, left: &str, right: &str, unit: &str) -> SmartRule {
        SmartRule {
            root: Group {
                logic: Logic::All,
                items: vec![Item::Condition(Condition::from_editor(property, operator, left, right, unit))],
            },
        }
    }

    /// The `SmartList` bytes rekordbox 7.2.14 wrote for rules made in its own
    /// Create New Intelligent Playlist dialog on chris-win11 (issue #151,
    /// `parity/issue-151/values-rekordbox-session1-dump.txt`), with the
    /// values rbx's editor sends for the same rules.
    #[test]
    fn rules_are_written_byte_for_byte_as_rekordbox_writes_them() {
        let cases: [(u64, SmartRule, &str); 11] = [
            (2_759_501_183, one(Property::Genre, Operator::Contains, "House", "", ""),
             r#"<NODE Id="-1535466113" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="genre" Operator="8" ValueUnit="" ValueLeft="House" ValueRight=""/></NODE>"#),
            (3_213_900_474, one(Property::Bpm, Operator::InRange, "120", "126.5", ""),
             r#"<NODE Id="-1081066822" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="bpm" Operator="5" ValueUnit="0" ValueLeft="12000" ValueRight="12650"/></NODE>"#),
            (2_465_685_253, one(Property::DateAdded, Operator::InLast, "30", "", "day"),
             r#"<NODE Id="-1829282043" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="stockDate" Operator="6" ValueUnit="day" ValueLeft="30" ValueRight=""/></NODE>"#),
            (3_744_254_916, one(Property::DateAdded, Operator::InLast, "2", "", "month"),
             r#"<NODE Id="-550712380" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="stockDate" Operator="6" ValueUnit="month" ValueLeft="2" ValueRight=""/></NODE>"#),
            (3_632_566_146, one(Property::Rating, Operator::Greater, "2", "", ""),
             r#"<NODE Id="-662401150" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="rating" Operator="3" ValueUnit="" ValueLeft="2" ValueRight="0"/></NODE>"#),
            (93_964_985, one(Property::Color, Operator::Equal, "1", "", ""),
             r#"<NODE Id="93964985" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="grouping" Operator="1" ValueUnit="" ValueLeft="1" ValueRight=""/></NODE>"#),
            (4_045_890_599, one(Property::Color, Operator::Equal, "0", "", ""),
             r#"<NODE Id="-249076697" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="grouping" Operator="1" ValueUnit="" ValueLeft="0" ValueRight=""/></NODE>"#),
            (1_755_093_896, one(Property::Duration, Operator::Greater, "300", "", ""),
             r#"<NODE Id="1755093896" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="duration" Operator="3" ValueUnit="" ValueLeft="300" ValueRight=""/></NODE>"#),
            (1_473_708_092, SmartRule {
                root: Group {
                    logic: Logic::Any,
                    items: vec![
                        Item::Condition(Condition::from_editor(Property::Artist, Operator::StartsWith, "a", "", "")),
                        Item::Condition(Condition::from_editor(Property::FileName, Operator::Contains, "<&\">", "", "")),
                    ],
                },
            },
             r#"<NODE Id="1473708092" LogicalOperator="2" AutomaticUpdate="0"><CONDITION PropertyName="artist" Operator="10" ValueUnit="" ValueLeft="a" ValueRight=""/><CONDITION PropertyName="fileName" Operator="8" ValueUnit="" ValueLeft="&lt;&amp;&quot;&gt;" ValueRight=""/></NODE>"#),
            (745_864_668, one(Property::DateAdded, Operator::Greater, "2020-01-31", "", ""),
             r#"<NODE Id="745864668" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="stockDate" Operator="3" ValueUnit="" ValueLeft="2020-01-31" ValueRight=""/></NODE>"#),
            (3_975_680_467, one(Property::Key, Operator::Equal, "Am", "", ""),
             r#"<NODE Id="-319286829" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="key" Operator="1" ValueUnit="" ValueLeft="Am" ValueRight=""/></NODE>"#),
        ];
        for (id, rule, rekordbox) in cases {
            assert_eq!(rule.to_xml(id), rekordbox);
            // And what rekordbox wrote reads back as the same rule.
            assert_eq!(SmartRule::parse(rekordbox).unwrap(), rule);
        }
    }

    #[test]
    fn attribute_values_are_escaped_as_juce_escapes_them() {
        assert_eq!(escape_attribute("<&\">"), "&lt;&amp;&quot;&gt;");
        assert_eq!(escape_attribute("Tom's"), "Tom's");
        assert_eq!(escape_attribute("Caf\u{e9} \u{65e5}\u{1f600}"), "Caf&#233; &#26085;&#128512;");
        assert_eq!(escape_attribute("a\tb\nc\r"), "a&#9;b&#10;c&#13;");
        assert_eq!(escape_attribute("~ !#$%()*+,-./:;=?@[]_{|}"), "~ !#$%()*+,-./:;=?@[]_{|}");
        // JUCE's legalChars table leaves `^` and `` ` `` out, and its switch
        // has no entity for them, so they are written as numbers.
        assert_eq!(escape_attribute("a^b`c"), "a&#94;b&#96;c");
        assert_eq!(escape_attribute("\u{7f}"), "&#127;");
        // What is escaped reads back as it was.
        let rule = one(Property::Title, Operator::Contains, "Caf\u{e9} 'x' <&\">\t", "", "");
        assert_eq!(SmartRule::parse(&rule.to_xml(1)).unwrap(), rule);
    }

    #[test]
    fn an_empty_group_closes_itself() {
        let rule = SmartRule { root: Group { logic: Logic::All, items: Vec::new() } };
        assert_eq!(rule.to_xml(7), r#"<NODE Id="7" LogicalOperator="1" AutomaticUpdate="0"/>"#);
    }

    #[test]
    fn a_bpm_is_stored_in_hundredths_as_rekordbox_stores_it() {
        assert_eq!(bpm_to_stored("120"), "12000");
        assert_eq!(bpm_to_stored("126.5"), "12650");
        assert_eq!(bpm_to_stored("126.55"), "12655");
        // rekordbox reads two digits after the point and ignores the rest.
        assert_eq!(bpm_to_stored("126.559"), "12655");
        assert_eq!(bpm_to_stored("126.05"), "12605");
        assert_eq!(bpm_to_stored(".5"), "50");
        assert_eq!(bpm_to_stored("128."), "12800");
        assert_eq!(bpm_to_stored(""), "0");
        assert_eq!(bpm_to_stored(" 98"), "9800");

        assert_eq!(bpm_for_editor("12000"), "120");
        assert_eq!(bpm_for_editor("12650"), "126.5");
        assert_eq!(bpm_for_editor("12605"), "126.05");
        // A rule an earlier rbx wrote in whole BPM reads as rekordbox reads it.
        assert_eq!(bpm_for_editor("120"), "1.2");
        assert_eq!(bpm_for_editor("126"), "1.26");
        assert_eq!(bpm_for_editor("0"), "0");

        let rule = one(Property::Bpm, Operator::Equal, "128", "", "");
        let Item::Condition(c) = &rule.root.items[0] else { panic!() };
        assert_eq!((c.left.as_str(), c.right.as_str(), c.unit.as_str()), ("12800", "0", "0"));
        assert_eq!(c.editor_values(), ("128".to_owned(), String::new(), String::new()));
    }

    #[test]
    fn a_rating_outside_a_range_stores_zero_on_the_right() {
        let Item::Condition(c) = &one(Property::Rating, Operator::Equal, "3", "", "").root.items[0] else { panic!() };
        assert_eq!(c.right, "0");
        assert_eq!(c.editor_values(), ("3".to_owned(), String::new(), String::new()));
        let Item::Condition(c) = &one(Property::Rating, Operator::InRange, "1", "4", "").root.items[0] else { panic!() };
        assert_eq!((c.left.as_str(), c.right.as_str()), ("1", "4"));
        assert_eq!(c.editor_values(), ("1".to_owned(), "4".to_owned(), String::new()));
    }

    /// [OBS: issue #255, rekordbox on 2026-10-09] The first included day of
    /// "in the last N months" is the last day of the month N months back.
    #[test]
    fn months_window_starts_on_the_last_day_of_the_month_n_months_back() {
        let day = |y, m, d| Date { year: y, month: m, day: d };
        let today = day(2026, 10, 9);
        assert_eq!(today.minus(4, "month"), day(2026, 6, 30));
        assert_eq!(today.minus(6, "month"), day(2026, 4, 30));
        assert_eq!(today.minus(9, "month"), day(2026, 1, 31));
        assert_eq!(today.minus(12, "month"), day(2025, 10, 31));
        assert_eq!(today.minus(36, "month"), day(2023, 10, 31));
        // The day of the month never matters, only the month.
        assert_eq!(day(2026, 10, 1).minus(4, "month"), day(2026, 6, 30));
        assert_eq!(day(2026, 10, 31).minus(4, "month"), day(2026, 6, 30));
        // Month ends: from 31 January and 31 March, and a leap February.
        assert_eq!(day(2026, 1, 31).minus(1, "month"), day(2025, 12, 31));
        assert_eq!(day(2026, 3, 31).minus(1, "month"), day(2026, 2, 28));
        assert_eq!(day(2024, 3, 31).minus(1, "month"), day(2024, 2, 29));
        assert_eq!(day(2024, 5, 15).minus(3, "month"), day(2024, 2, 29));
        assert_eq!(day(2024, 3, 1).minus(12, "month"), day(2023, 3, 31));
        // Year rollover.
        assert_eq!(day(2026, 2, 14).minus(2, "month"), day(2025, 12, 31));
        assert_eq!(day(2026, 1, 5).minus(13, "month"), day(2024, 12, 31));
        // A count below one acts as one [OBS: `max(count - 1, 0)`].
        assert_eq!(today.minus(0, "month"), day(2026, 9, 30));
        assert_eq!(today.minus(-3, "month"), day(2026, 9, 30));
    }

    #[test]
    fn relative_dates_only_treat_singular_month_as_a_calendar_unit() {
        let d = Date::parse("2026-03-31 10:00:00").unwrap();
        assert_eq!(d.minus(1, "month"), Date { year: 2026, month: 2, day: 28 });
        assert_eq!(d.minus(2, "weeks"), Date { year: 2026, month: 3, day: 30 });
        assert_eq!(d.minus(1, "MONTH"), Date { year: 2026, month: 2, day: 28 });
        assert_eq!(d.minus(1, "year"), d);
        assert_eq!(d.minus(31, "day"), Date { year: 2026, month: 3, day: 1 });
        assert_eq!(Date::parse("2024-02-29").unwrap().days(), 19_782);
        assert!(Date::parse("not a date").is_none());
    }

    #[test]
    fn relative_date_counts_require_nonnegative_integers() {
        assert_eq!(relative_count("2"), 2);
        assert_eq!(relative_count("0"), 0);
        assert_eq!(relative_count("-1"), 0);
        assert_eq!(relative_count("1.5"), 0);
        assert_eq!(relative_count("not-a-number"), 0);
    }

    #[test]
    fn smart_dates_use_fixed_positions_and_normalize_the_calendar() {
        let january_31 = smart_date("2025-01-31").unwrap();
        assert_eq!(smart_date("2025/01/31"), Some(january_31));
        assert_eq!(smart_date("2025Ω01Ω31"), Some(january_31));
        assert_eq!(smart_date("2025-02-29"), smart_date("2025-03-01"));
        assert_eq!(smart_date("2025-13-01"), smart_date("2026-01-01"));
        assert_eq!(smart_date("2025-01-00"), smart_date("2024-12-31"));
        assert_eq!(smart_date("202A-01-31"), smart_date("2037-01-31"));
    }

    #[test]
    fn smart_dates_reject_values_outside_rekordbox_conversion() {
        assert!(smart_date("1970-01-01").is_none());
        assert!(smart_date("1969-12-31").is_none());
        assert!(smart_date("9999-12-31").is_none());
        assert!(smart_date("2025-1-31").is_none());
        assert!(smart_date("2025-01-31T00:00").is_none());
        assert!(smart_date(" 2025-01-31").is_none());
        assert!(smart_date("２０２５-０１-３１").is_none());
        assert!(smart_date("2025-0\0-31").is_none());
    }

    #[test]
    fn smart_date_comparisons_require_a_valid_track_date() {
        let condition = |operator: Operator, left: &str| {
            CompiledCondition::from(
                &Condition {
                    property: Property::DateAdded,
                    operator,
                    left: left.to_owned(),
                    right: String::new(),
                    unit: String::new(),
                },
                &Library::default(),
                &Date {
                    year: 2025,
                    month: 1,
                    day: 31,
                },
            )
        };

        assert!(!condition(Operator::NotEqual, "2025-01-31").date_matches("not-a-date"));
        assert!(condition(Operator::NotEqual, "not-a-date").date_matches("2025-01-31"));
        assert!(!condition(Operator::Equal, "not-a-date").date_matches("2025-01-31"));
    }

    #[test]
    fn my_tag_ids_are_read_as_juce_reads_an_int_attribute() {
        assert_eq!(my_tag_key("700002"), 700_002);
        assert_eq!(my_tag_key("  +42abc"), 42);
        assert_eq!(my_tag_key("-7"), -7);
        assert_eq!(my_tag_key(""), 0);
        assert_eq!(my_tag_key("tag"), 0);
        // Past 2^31 the id wraps, so the wrapped form a rewritten rule holds
        // still names the same tag.
        assert_eq!(my_tag_key("3000000000"), my_tag_key("-1294967296"));
    }

    #[test]
    fn a_my_tag_is_stored_as_rekordboxs_dialog_stores_it() {
        // Issue #1376: rekordbox's dialog writes `String(int)` of the tag's
        // id, so an id past 2^31 is stored negative; written unsigned,
        // rekordbox on Windows reads it as INT_MAX and finds no tag.
        let stored = |left: &str| Condition::from_editor(Property::MyTag, Operator::Contains, left, "", "").left;
        assert_eq!(stored("3000000000"), "-1294967296");
        assert_eq!(stored("4294967290"), "-6");
        assert_eq!(stored("2147483648"), "-2147483648");
        assert_eq!(stored("2147483647"), "2147483647");
        assert_eq!(stored("700002"), "700002");
        // Already in rekordbox's form, or not picked yet: kept.
        assert_eq!(stored("-1294967296"), "-1294967296");
        assert_eq!(stored(""), "");
        // Every stored id is in the `int` range, where all `atoi`s agree,
        // and still names the tag rbx reads it as.
        for id in ["3000000000", "2147483648", "4294967290", "5", "700002"] {
            let left = stored(id);
            assert_eq!(left.parse::<i32>().ok(), Some(my_tag_key(id)), "{id}");
        }
        let rule = SmartRule {
            root: Group {
                logic: Logic::All,
                items: vec![Item::Condition(Condition::from_editor(
                    Property::MyTag,
                    Operator::NotContains,
                    "3000000000",
                    "",
                    "",
                ))],
            },
        };
        assert!(rule.to_xml(7).contains(r#"PropertyName="myTag" Operator="9" ValueUnit="" ValueLeft="-1294967296""#));
    }

    #[test]
    fn a_my_tag_condition_answers_only_contains_and_does_not_contain() {
        let rule = SmartRule::parse(
            r#"<NODE LogicalOperator="1"><CONDITION PropertyName="myTag" Operator="8" ValueLeft="12" ValueRight=""/></NODE>"#,
        )
        .unwrap();
        let Item::Condition(condition) = &rule.root.items[0] else { panic!() };
        assert_eq!(condition.property, Property::MyTag);
        assert_eq!(rule.unsupported(), 0);

        let compiled = |operator: Operator| {
            CompiledCondition::from(
                &Condition {
                    property: Property::MyTag,
                    operator,
                    left: "12".to_owned(),
                    right: String::new(),
                    unit: String::new(),
                },
                &Library::default(),
                &Date { year: 2025, month: 1, day: 31 },
            )
        };
        assert!(compiled(Operator::Contains).tag_matches(&[3, 12]));
        assert!(!compiled(Operator::Contains).tag_matches(&[3]));
        assert!(!compiled(Operator::Contains).tag_matches(&[]));
        assert!(compiled(Operator::NotContains).tag_matches(&[]));
        assert!(compiled(Operator::NotContains).tag_matches(&[3]));
        assert!(!compiled(Operator::NotContains).tag_matches(&[12]));
        for operator in [Operator::Equal, Operator::NotEqual, Operator::Greater, Operator::StartsWith] {
            assert!(!compiled(operator).tag_matches(&[12]));
            assert!(!compiled(operator).tag_matches(&[]));
        }
    }

    #[test]
    fn values_are_read_the_way_rekordbox_writes_them() {
        assert_eq!(whole("128"), 128);
        assert_eq!(whole("128.5"), 128);
        assert_eq!(whole("12800"), 12_800);
        assert_eq!(whole("0.5"), 0);
        assert_eq!(whole("2147483648"), i64::from(i32::MAX));
        assert_eq!(seconds("5:30"), 330);
        assert_eq!(seconds("330"), 330);
        // rekordbox reads a colour with getIntAttribute: a name is 0.
        assert_eq!(color_id("Aqua"), 0);
        assert_eq!(color_id("Pink"), 0);
        assert_eq!(color_id("3"), 3);
        assert_eq!(color_id(" 3x"), 3);
        assert_eq!(rbl_core::xml::unescape("a &lt;b&gt; &#39;c&#x27; &unknown; &"), "a <b> 'c' &unknown; &");
    }
}
