//! Pure layout + hit-testing for the app drawer's categorized view. No Win32 / Direct2D
//! here — just turning (entry keys, categories) into ordered sections and cell rectangles
//! in the drawer's content coordinate space, so the geometry can be unit-tested on its
//! own. The drawer renders these rects and routes clicks / drops back through them.

use crate::categories::Categories;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SectionKind {
    Custom(usize), // index into Categories.categories
    Uncategorized,
}

pub struct Section {
    pub name: String,
    pub kind: SectionKind,
    pub entries: Vec<usize>, // indices into the drawer's entry list
}

/// Resolve (entry keys, categories) into ordered sections. Custom categories come first
/// in saved order (members in saved drag order, with keys whose program is gone skipped);
/// the "未分类" catch-all holds the rest in incoming (alphabetical) order. The catch-all is
/// always present when any custom category exists (so it stays a drop target), and
/// otherwise only when it actually has members.
pub fn sectionize(entry_keys: &[String], categories: &Categories) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    let mut claimed = vec![false; entry_keys.len()];

    for (ci, cat) in categories.categories.iter().enumerate() {
        let mut entries = Vec::new();
        for key in &cat.items {
            if let Some(idx) = entry_keys.iter().position(|k| k == key) {
                if !claimed[idx] {
                    claimed[idx] = true;
                    entries.push(idx);
                }
            }
        }
        sections.push(Section {
            name: cat.name.clone(),
            kind: SectionKind::Custom(ci),
            entries,
        });
    }

    let leftovers: Vec<usize> = (0..entry_keys.len()).filter(|&i| !claimed[i]).collect();
    if !leftovers.is_empty() || !categories.categories.is_empty() {
        sections.push(Section {
            name: "未分类".to_string(),
            kind: SectionKind::Uncategorized,
            entries: leftovers,
        });
    }
    sections
}

/// Pixel dimensions (device px) the geometry is laid out with.
pub struct Metrics {
    pub width: f32,
    pub cols: usize,
    pub lpad: f32,
    pub cell_w: f32,
    pub cell_h: f32, // minimum row height, also reserved for an empty section
    pub gap_x: f32,
    pub gap_y: f32,
    pub header_h: f32,
    pub section_gap: f32,
}

#[derive(Clone, Copy)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub struct Cell {
    pub entry: usize,
    pub rect: Rect,
}

/// One section's vertical span: its header plus the grid band below it.
pub struct Band {
    pub section: usize,
    pub header: Rect,
    pub grid_bottom: f32,
    first_cell: usize,
}

pub struct Layout {
    pub cells: Vec<Cell>,
    pub bands: Vec<Band>,
    pub content_h: f32,
}

/// Lay sections out top-to-bottom in content space (y = 0 at the first header).
pub fn compute(sections: &[Section], m: &Metrics, cell_height: impl Fn(usize) -> f32) -> Layout {
    let mut cells = Vec::new();
    let mut bands = Vec::new();
    let mut y = 0.0f32;
    for (si, sec) in sections.iter().enumerate() {
        let header = Rect {
            left: m.lpad,
            top: y,
            right: m.width - m.lpad,
            bottom: y + m.header_h,
        };
        let first_cell = cells.len();
        let mut top = header.bottom;
        let mut grid_bottom = top + m.cell_h;
        for row in sec.entries.chunks(m.cols) {
            let height = row
                .iter()
                .copied()
                .map(&cell_height)
                .fold(m.cell_h, f32::max);
            grid_bottom = top + height;
            for (col, &entry) in row.iter().enumerate() {
                let left = m.lpad + col as f32 * (m.cell_w + m.gap_x);
                cells.push(Cell {
                    entry,
                    rect: Rect {
                        left,
                        top,
                        right: left + m.cell_w,
                        bottom: grid_bottom,
                    },
                });
            }
            top = grid_bottom + m.gap_y;
        }
        bands.push(Band {
            section: si,
            header,
            grid_bottom,
            first_cell,
        });
        y = grid_bottom + m.section_gap;
    }
    Layout {
        cells,
        bands,
        content_h: y,
    }
}

/// The (section index, insertion index) a content-space point maps to for a drop:
/// the section whose band contains `y` (clamped to the nearest), and the grid slot the
/// cursor is over. Insertion index is in the section's own entry order, 0..=len.
pub fn drop_target(
    sections: &[Section],
    layout: &Layout,
    m: &Metrics,
    x: f32,
    y: f32,
) -> Option<(usize, usize)> {
    if layout.bands.is_empty() {
        return None;
    }
    let mut chosen = layout.bands.len() - 1;
    for (bi, band) in layout.bands.iter().enumerate() {
        if y < band.grid_bottom + m.section_gap * 0.5 {
            chosen = bi;
            break;
        }
    }
    let band = &layout.bands[chosen];
    let count = sections[band.section].entries.len();
    // Drop on a cell's right half inserts after it (the +cell_w*0.5 bias).
    let col = (((x - m.lpad + m.cell_w * 0.5) / (m.cell_w + m.gap_x)).floor() as i32)
        .clamp(0, m.cols as i32) as usize;
    // The gap below a row belongs to that row until the next row starts.
    let cells = &layout.cells[band.first_cell..band.first_cell + count];
    let row_start = cells.partition_point(|cell| cell.rect.bottom + m.gap_y <= y);
    let index = (row_start + col).min(count);
    Some((band.section, index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::categories::Categories;

    fn metrics() -> Metrics {
        Metrics {
            width: 100.0,
            cols: 5,
            lpad: 0.0,
            cell_w: 20.0,
            cell_h: 20.0,
            gap_x: 0.0,
            gap_y: 0.0,
            header_h: 10.0,
            section_gap: 0.0,
        }
    }

    #[test]
    fn sectionize_orders_custom_first_then_uncategorized() {
        let keys: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        let mut cats = Categories::default();
        let g = cats.add("games");
        cats.move_item("c", Some(g), 0);
        cats.move_item("a", Some(g), 1);

        let sections = sectionize(&keys, &cats);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].kind, SectionKind::Custom(0));
        assert_eq!(sections[0].entries, vec![2, 0]); // c, a in saved order
        assert_eq!(sections[1].kind, SectionKind::Uncategorized);
        assert_eq!(sections[1].entries, vec![1, 3]); // b, d leftover
    }

    #[test]
    fn empty_uncategorized_kept_as_drop_target_when_categories_exist() {
        let keys: Vec<String> = vec!["a".to_string()];
        let mut cats = Categories::default();
        let g = cats.add("games");
        cats.move_item("a", Some(g), 0);
        let sections = sectionize(&keys, &cats);
        assert_eq!(sections.len(), 2);
        assert!(sections[1].entries.is_empty());
    }

    #[test]
    fn drop_target_maps_into_the_right_section_and_slot() {
        let keys: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let cats = Categories::default(); // all uncategorized
        let sections = sectionize(&keys, &cats);
        let m = metrics();
        let layout = compute(&sections, &m, |_| m.cell_h);
        // Header is y in [0,10), grid starts at 10. First cell center ~ (10,20).
        let (sec, idx) = drop_target(&sections, &layout, &m, 5.0, 20.0).unwrap();
        assert_eq!(sec, 0);
        assert_eq!(idx, 0); // left half of first cell → before it
        let (_, idx_after) = drop_target(&sections, &layout, &m, 18.0, 20.0).unwrap();
        assert_eq!(idx_after, 1); // right half of first cell → after it
    }

    #[test]
    fn wrapped_labels_expand_only_their_row_and_drops_follow_the_drawn_bounds() {
        let keys: Vec<String> = (0..6).map(|i| i.to_string()).collect();
        let mut categories = Categories::default();
        let group = categories.add("games");
        categories.add("empty");
        for (slot, entry) in [2, 0, 4, 1, 3].into_iter().enumerate() {
            categories.move_item(&keys[entry], Some(group), slot);
        }
        let sections = sectionize(&keys, &categories);
        let m = Metrics {
            cols: 2,
            gap_y: 2.0,
            section_gap: 6.0,
            ..metrics()
        };
        let heights = [42.0, 10.0, 24.0, 28.0, 9.0, 20.0];
        let layout = compute(&sections, &m, |entry| heights[entry]);
        let bounds: Vec<_> = layout
            .cells
            .iter()
            .map(|cell| (cell.entry, cell.rect.top, cell.rect.bottom))
            .collect();
        assert_eq!(
            bounds,
            [
                (2, 10.0, 52.0),
                (0, 10.0, 52.0),
                (4, 54.0, 74.0),
                (1, 54.0, 74.0),
                (3, 76.0, 104.0),
                (5, 156.0, 176.0)
            ]
        );
        assert_eq!(layout.content_h, 182.0);

        let drop_at = |x, y| drop_target(&sections, &layout, &m, x, y).unwrap();
        assert_eq!(drop_at(0.0, 51.0), (0, 0));
        assert_eq!(drop_at(18.0, 53.0), (0, 1));
        assert_eq!(drop_at(0.0, 54.0), (0, 2));
        assert_eq!(drop_at(99.0, 80.0), (0, 5));
        assert_eq!(drop_at(0.0, 106.0), (0, 5));
        assert_eq!(drop_at(0.0, 107.0), (1, 0));
        assert_eq!(drop_at(30.0, 132.0), (1, 0));
        assert_eq!(drop_at(0.0, 156.0), (2, 0));
        assert_eq!(drop_at(0.0, 200.0), (2, 1));
    }
}
