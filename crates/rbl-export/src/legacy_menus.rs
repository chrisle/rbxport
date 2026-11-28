//! Carry Device Library menu and color settings when no `OneLibrary` exists.
use std::{collections::BTreeSet, path::Path};
use std::ops::Bound::{Excluded, Unbounded};
use rbl_onelibrary::{build::reference::MENU_ITEMS, settings::{ColorName, MenuSlot, StickSettings}};
use rbl_pdb::{PageType, Pdb, TableRef, build::{PAGE_HEADER_LEN, ROW_GROUP_LEN}};
use crate::{ExportError, Result};

fn invalid() -> ExportError {
    ExportError::Conflict("The Device Library's category, sort or column settings are malformed or unsupported; its settings were left unchanged.".into())
}

fn invalid_colors() -> ExportError {
    ExportError::Conflict("The Device Library's color settings are malformed or unsupported; its settings were left unchanged.".into())
}

fn u16_at(bytes: &[u8], at: usize) -> u16 { u16::from_le_bytes([bytes[at], bytes[at + 1]]) }
fn u32_at(bytes: &[u8], at: usize) -> u32 { u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) }

/// Unlike the observational PDB reader, a writer must not silently drop an
/// unreadable page or borrow bytes from the next row.
fn rows<'a>(pdb: &Pdb<'a>, bytes: &'a [u8], table: &TableRef) -> Result<Vec<&'a [u8]>> {
    let (kind, width, invalid): (u32, usize, fn() -> ExportError) = match table.page_type {
        PageType::Categories => (17, 8, invalid),
        PageType::Sorts => (18, 8, invalid),
        PageType::Colors => (6, 9, invalid_colors),
        _ => return Err(invalid()),
    };
    let variable_width = table.page_type == PageType::Colors;
    let size = usize::try_from(pdb.page_size).map_err(|_| invalid())?;
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    let mut index = table.first_page;
    loop {
        // Keep the same traversal bound as the existing PDB reader.
        if !seen.insert(index) || seen.len() > 100_000 { return Err(invalid()); }
        let offset = usize::try_from(index).ok().and_then(|n| n.checked_mul(size)).ok_or_else(invalid)?;
        let page = bytes.get(offset..offset.checked_add(size).ok_or_else(invalid)?).ok_or_else(invalid)?;
        if u32_at(page, 8) != kind { return Err(invalid()); }
        if page[0x1b] & 0x40 == 0 {
            let packed = u32_at(page, 0x18) & 0x1fff;
            // Old RBXport pages used the unpacked count beyond 255 rows.
            let old = u32::from(u16_at(page, 0x22));
            let count = if packed == 0xff && old > packed && old != 0x1fff { old } else { packed };
            let count = usize::try_from(count).map_err(|_| invalid())?;
            let groups = count.div_ceil(16);
            // A partial last group only uses the index through its last
            // declared offset. The remaining padding is not active index.
            let index_bytes = if variable_width && count > 0 {
                (groups - 1) * ROW_GROUP_LEN + 6 + 2 * ((count - 1) % 16)
            } else {
                groups * ROW_GROUP_LEN
            };
            let heap_end = PAGE_HEADER_LEN + usize::from(u16_at(page, 0x1e));
            if heap_end > size.checked_sub(index_bytes).ok_or_else(invalid)? { return Err(invalid()); }
            let mut starts = BTreeSet::new();
            let mut row_order = Vec::new();
            // Decode every PRESENT entry here. The observational reader skips
            // offsets beyond the file, which would silently erase a setting.
            for group in 0..groups {
                let base = size - group * ROW_GROUP_LEN;
                let present = u16_at(page, base - 4);
                for row in 0..16.min(count - group * 16) {
                    if present & (1 << row) == 0 { continue; }
                    let start = PAGE_HEADER_LEN + usize::from(u16_at(page, base - 6 - 2 * row));
                    if start + width > heap_end || !starts.insert(start) { return Err(invalid()); }
                    row_order.push(start);
                }
            }
            for start in row_order {
                let end = starts.range((Excluded(start), Unbounded)).next().copied().unwrap_or(heap_end);
                if start + width > end { return Err(invalid()); }
                // Menu rows are fixed-width. Color strings may extend up to
                // the next present row or the end of this page's used heap.
                let end = if variable_width { end } else { start + width };
                result.push(page.get(start..end).ok_or_else(invalid)?);
            }
        } else if variable_width && index != table.first_page {
            return Err(invalid());
        }
        if index == table.last_page { break; }
        index = u32_at(page, 0x0c);
        if index == 0 { return Err(invalid()); }
    }
    Ok(result)
}

fn color_name(field: &[u8]) -> Result<String> {
    let tag = *field.first().ok_or_else(invalid_colors)?;
    let text = match tag {
        0x40 | 0x90 => {
            let header = field.get(..4).ok_or_else(invalid_colors)?;
            let end = usize::from(u16_at(header, 1));
            field.get(4..end).ok_or_else(invalid_colors)?
        }
        short if short >= 3 && short % 2 == 1 => {
            let end = usize::from((short - 1) / 2);
            field.get(1..end).ok_or_else(invalid_colors)?
        }
        _ => return Err(invalid_colors()),
    };
    let name = if tag == 0x90 {
        let (pairs, extra) = text.as_chunks::<2>();
        if !extra.is_empty() { return Err(invalid_colors()); }
        let units = pairs.iter().copied().map(u16::from_le_bytes).collect::<Vec<_>>();
        // Older RBXport writers counted one trailing UTF-16 NUL.
        String::from_utf16(units.strip_suffix(&[0]).unwrap_or(&units)).map_err(|_| invalid_colors())?
    } else {
        std::str::from_utf8(text).map_err(|_| invalid_colors())?.to_owned()
    };
    if name.contains('\0') { return Err(invalid_colors()); }
    Ok(name)
}

fn decode_colors(rows: &[&[u8]]) -> Result<Vec<ColorName>> {
    if rows.is_empty() { return Ok(Vec::new()); }
    let mut seen = BTreeSet::new();
    let mut colors: Vec<_> = (1..).zip(crate::COLORS)
        .map(|(id, stock)| ColorName { id, name: stock.into() })
        .collect();
    for row in rows {
        let id = u16_at(row, 5);
        if !(1..=8).contains(&id) || !seen.insert(id) { return Err(invalid_colors()); }
        let name = color_name(&row[8..])?;
        // A legacy source may use larger pages than this exporter does.
        if rbl_pdb::rows::color_row(id, &name).len() > rbl_pdb::build::max_row_len(crate::PAGE_SIZE) {
            return Err(invalid_colors());
        }
        colors[usize::from(id - 1)].name = name;
    }
    Ok(colors)
}

fn decode(rows: &[&[u8]], category: bool) -> Result<(Vec<MenuSlot>, Option<i64>)> {
    let mut ids = BTreeSet::new();
    let mut items = BTreeSet::new();
    let mut positions = BTreeSet::new();
    let mut selected = None;
    let mut slots = Vec::new();
    for row in rows {
        let menu_item = i64::from(u16_at(row, 0));
        let id = i64::from(u16_at(row, 2));
        let name = MENU_ITEMS.iter().find(|(item, _, _)| *item == menu_item).map(|(_, _, name)| *name).ok_or_else(invalid)?;
        if !ids.insert(id) || !items.insert(menu_item) { return Err(invalid()); }
        let (visible, seq) = if category {
            let reference = rbl_pdb::reference::CATEGORIES.iter().find(|known| known[..2] == row[..2]).ok_or_else(invalid)?;
            if row[4] != reference[4] || row[5] & !1 != reference[5] & !1 { return Err(invalid()); }
            (row[5] & 1 == 0, i64::from(u16_at(row, 6)))
        } else {
            if row[4] & !3 != 0 || row[6..8] != [0, 0] { return Err(invalid()); }
            if row[4] & 2 != 0 && selected.replace(menu_item).is_some() { return Err(invalid()); }
            (row[4] & 1 == 0, i64::from(row[5]))
        };
        if (visible && (seq == 0 || !positions.insert(seq))) || (!visible && seq != 0) { return Err(invalid()); }
        slots.push(MenuSlot { id, menu_item, name: name.into(), seq, visible });
    }
    Ok((slots, selected))
}

pub(crate) fn read(path: &Path, defaults: Option<&StickSettings>) -> Result<Option<StickSettings>> {
    if !path.try_exists()? { return Ok(None); }
    read_bytes(&std::fs::read(path)?, defaults)
}

fn read_bytes(bytes: &[u8], defaults: Option<&StickSettings>) -> Result<Option<StickSettings>> {
    let pdb = parse(bytes)?;
    let menus = read_menus(&pdb, bytes)?;
    let mut colors = Vec::new();
    if let Some(table) = find_table(&pdb, PageType::Colors, invalid_colors)? {
        colors = decode_colors(&rows(&pdb, bytes, table)?)?;
    }
    if menus.is_none() && colors.is_empty() { return Ok(None); }

    let mut settings = defaults.cloned().unwrap_or_default();
    if let Some(menus) = menus {
        settings.categories = menus.categories;
        settings.sorts = menus.sorts;
        settings.sub_column = menus.sub_column;
    }
    if !colors.is_empty() { settings.colors = colors; }
    Ok(Some(settings))
}

fn parse(bytes: &[u8]) -> Result<Pdb<'_>> {
    let pdb = Pdb::parse(bytes).map_err(|_| invalid())?;
    let tables = usize::try_from(u32_at(bytes, 8)).map_err(|_| invalid())?;
    if tables != pdb.tables.len() { return Err(invalid()); }
    Ok(pdb)
}

fn find_table<'a>(pdb: &'a Pdb<'_>, kind: PageType, invalid: fn() -> ExportError) -> Result<Option<&'a TableRef>> {
    let mut tables = pdb.tables.iter().filter(|table| table.page_type == kind);
    let first = tables.next();
    if tables.next().is_some() { Err(invalid()) } else { Ok(first) }
}

fn read_menus(pdb: &Pdb<'_>, bytes: &[u8]) -> Result<Option<DeviceMenus>> {
    let category = find_table(pdb, PageType::Categories, invalid)?;
    let sort = find_table(pdb, PageType::Sorts, invalid)?;
    // Minimal old libraries with neither table own no menu choices.
    let (category, sort) = match (category, sort) {
        (None, None) => return Ok(None),
        (Some(category), Some(sort)) => (category, sort),
        _ => return Err(invalid()),
    };
    let (categories, _) = decode(&rows(pdb, bytes, category)?, true)?;
    let (sorts, sub_column) = decode(&rows(pdb, bytes, sort)?, false)?;
    if categories.is_empty() || sorts.is_empty() { return Err(invalid()); }
    Ok(Some(DeviceMenus { categories, sorts, sub_column }))
}

/// Only the settings owned by Device Library category and sort tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMenus {
    pub categories: Vec<MenuSlot>,
    pub sorts: Vec<MenuSlot>,
    pub sub_column: Option<i64>,
}

/// Decode owned menu rows from one snapshot, without granting ownership of names or colours.
pub fn read_owned(bytes: &[u8]) -> Result<Option<DeviceMenus>> {
    read_menus(&parse(bytes)?, bytes)
}

impl DeviceMenus {
    /// Preserve the existing owned rows; only their visibility/order and selected
    /// sub-column may change. Check before the serializer can clamp/filter rows.
    pub fn validate_change(&self, previous: &Self) -> Result<()> {
        for (next, old, max) in [(&self.categories, &previous.categories, i64::from(u16::MAX)), (&self.sorts, &previous.sorts, i64::from(u8::MAX))] {
            if next.len() != old.len() { return Err(invalid()); }
            let mut ids = BTreeSet::new();
            let mut positions = BTreeSet::new();
            for slot in next {
                if !ids.insert(slot.id) || !old.iter().any(|known| known.id == slot.id && known.menu_item == slot.menu_item && known.name == slot.name)
                    || (slot.visible && (slot.seq <= 0 || slot.seq > max || !positions.insert(slot.seq)))
                    || (!slot.visible && slot.seq != 0) { return Err(invalid()); }
            }
        }
        if self.sub_column.is_some_and(|item| !self.sorts.iter().any(|slot| slot.menu_item == item)) { return Err(invalid()); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{StickSettings, read_bytes, read_owned};
    use rbl_pdb::{PageType, Pdb, build::FileBuilder, rows::color_row};

    #[test]
    fn legacy_owned_colors_override_defaults_with_or_without_device_menus()
        -> Result<(), Box<dyn std::error::Error>>
    {
        let mut defaults = StickSettings::default();
        defaults.colors[0].name = "Library Pink".into();
        defaults.colors[4].name = "Library Green".into();
        let long_ascii = "A".repeat(130);
        let names = ["Device Pink", long_ascii.as_str(), "Été 🎵", ""];
        let rows = (1..).zip(names).map(|(id, name)| color_row(id, name)).collect::<Vec<_>>();
        let (categories, sorts) = crate::menu_rows(&StickSettings::default());
        for has_menus in [false, true] {
            let library = |rows: Option<&[Vec<u8>]>| {
                let mut file = FileBuilder::new(crate::PAGE_SIZE);
                if let Some(rows) = rows { file.add_table(6, rows); }
                if has_menus {
                    file.add_table(17, &categories);
                    file.add_table(18, &sorts);
                }
                file.finish()
            };
            for rows in [None, Some([].as_slice())] {
                let absent = library(rows);
                assert_eq!(read_bytes(&absent, Some(&defaults))?.is_some(), has_menus);
                if let Some(settings) = read_bytes(&absent, Some(&defaults))? {
                    assert_eq!(settings.colors, defaults.colors);
                }
            }
            let bytes = library(Some(&rows));
            let settings = read_bytes(&bytes, Some(&defaults))?.ok_or("legacy colors were discarded")?;
            for (id, name) in (1..).zip(names) {
                assert_eq!(settings.colors.iter().find(|color| color.id == id).map(|color| color.name.as_str()), Some(name));
            }
            assert_eq!(settings.colors.len(), 8);
            assert_eq!(settings.colors[4].name, "Green");
            assert_eq!(read_owned(&bytes)?.is_some(), has_menus);
        }

        // Older writers need no alignment or packed present count to make
        // a row with bounded offsets and a valid string readable.
        let mut file = FileBuilder::new(crate::PAGE_SIZE);
        let row = color_row(1, "Legacy");
        file.add_table(6, std::slice::from_ref(&row));
        let mut bytes = file.finish();
        let pdb = Pdb::parse(&bytes)?;
        let table = pdb.table(PageType::Colors).ok_or("colors table")?;
        let row_ref = *pdb.rows(table).first().ok_or("first color row")?;
        bytes.copy_within(row_ref.offset..row_ref.offset + row.len(), row_ref.offset + 1);
        bytes[row_ref.page_offset + crate::PAGE_SIZE - 6] = 1;
        bytes[row_ref.page_offset + 0x19] &= 0x1f;
        bytes[row_ref.page_offset + 0x1a] = 0;
        let settings = read_bytes(&bytes, None)?.ok_or("legacy colors were discarded")?;
        assert_eq!(settings.colors[0].name, "Legacy");
        Ok(())
    }

    #[test]
    fn legacy_owned_colors_refuse_cross_row_and_oversize_text() -> Result<(), Box<dyn std::error::Error>> {
        let mut file = FileBuilder::new(crate::PAGE_SIZE);
        file.add_table(6, &[color_row(1, "Aa"), color_row(2, "Long enough to absorb the overread")]);
        let mut bytes = file.finish();
        let pdb = Pdb::parse(&bytes)?;
        let table = pdb.table(PageType::Colors).ok_or("colors table")?;
        let row = *pdb.rows(table).first().ok_or("first color row")?;
        // A syntactically valid short string length reaches into the next row.
        let mut crossing_row = bytes.clone();
        crossing_row[row.offset + 8] = 0x41;
        assert!(read_bytes(&crossing_row, None).is_err());
        assert!(read_owned(&crossing_row)?.is_none());
        bytes[row.page_offset + 0x1e..row.page_offset + 0x20].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(read_bytes(&bytes, None).is_err());

        let mut large = FileBuilder::new(8192);
        large.add_table(6, &[color_row(1, &"A".repeat(5000))]);
        assert!(read_bytes(&large.finish(), None).is_err());
        Ok(())
    }
}
