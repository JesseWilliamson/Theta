//! Label placement: greedy, collision-avoided, in screen space. Pure; the painter shapes and
//! draws the labels this module accepts.

use std::collections::HashMap;

/// A label that wants a place on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    /// Caller's id (returned for the placed ones).
    pub id: usize,
    /// Top-left of the label's box, px.
    pub x: f64,
    /// Top of the box.
    pub y: f64,
    /// Width of the box.
    pub w: f64,
    /// Height of the box.
    pub h: f64,
}

/// Estimated width of `text` set `size_px` tall, from the character count: placement must not
/// depend on font shaping (it runs for every candidate, every frame).
pub fn text_width(text: &str, size_px: f32) -> f64 {
    text.chars().count() as f64 * f64::from(size_px) * 0.56 + 4.0
}

const BUCKET: f64 = 64.0;

/// Pick the labels to show, in the order given (the caller sorts by importance). A label is
/// dropped when it would overlap one already placed (with `gap` px of air), leaves `view`
/// (`[width, height]`) entirely, or when `max` labels are placed.
pub fn place(cands: &[Candidate], view: [f64; 2], gap: f64, max: usize) -> Vec<usize> {
    let mut placed: Vec<Candidate> = Vec::new();
    let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    let mut out = Vec::new();
    for c in cands {
        if out.len() >= max {
            break;
        }
        if c.x + c.w < 0.0 || c.y + c.h < 0.0 || c.x > view[0] || c.y > view[1] {
            continue;
        }
        let (x0, y0, x1, y1) = (c.x - gap, c.y - gap, c.x + c.w + gap, c.y + c.h + gap);
        let (bx0, bx1) = ((x0 / BUCKET).floor() as i64, (x1 / BUCKET).floor() as i64);
        let (by0, by1) = ((y0 / BUCKET).floor() as i64, (y1 / BUCKET).floor() as i64);
        let mut clash = false;
        'scan: for bx in bx0..=bx1 {
            for by in by0..=by1 {
                for &i in grid.get(&(bx, by)).into_iter().flatten() {
                    let p = &placed[i];
                    if x0 < p.x + p.w && x1 > p.x && y0 < p.y + p.h && y1 > p.y {
                        clash = true;
                        break 'scan;
                    }
                }
            }
        }
        if clash {
            continue;
        }
        let idx = placed.len();
        placed.push(*c);
        let (cx0, cx1) = ((c.x / BUCKET).floor() as i64, ((c.x + c.w) / BUCKET).floor() as i64);
        let (cy0, cy1) = ((c.y / BUCKET).floor() as i64, ((c.y + c.h) / BUCKET).floor() as i64);
        for bx in cx0..=cx1 {
            for by in cy0..=cy1 {
                grid.entry((bx, by)).or_default().push(idx);
            }
        }
        out.push(c.id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: usize, x: f64, y: f64) -> Candidate {
        Candidate { id, x, y, w: 50.0, h: 14.0 }
    }

    #[test]
    fn overlapping_labels_keep_the_first() {
        let got = place(&[c(0, 10.0, 10.0), c(1, 30.0, 12.0), c(2, 200.0, 10.0)], [800.0, 600.0], 2.0, 100);
        assert_eq!(got, vec![0, 2]);
    }

    #[test]
    fn labels_that_only_touch_within_the_gap_collide() {
        // 1 px apart horizontally: closer than the 2 px gap.
        assert_eq!(place(&[c(0, 0.0, 0.0), c(1, 51.0, 0.0)], [800.0, 600.0], 2.0, 100), vec![0]);
        assert_eq!(place(&[c(0, 0.0, 0.0), c(1, 53.0, 0.0)], [800.0, 600.0], 2.0, 100), vec![0, 1]);
    }

    #[test]
    fn labels_outside_the_view_are_dropped_and_the_cap_applies() {
        let got = place(&[c(0, -100.0, 5.0), c(1, 900.0, 5.0), c(2, 10.0, 5.0)], [800.0, 600.0], 2.0, 100);
        assert_eq!(got, vec![2]);
        let many: Vec<Candidate> = (0..50).map(|i| c(i, f64::from(i as u32) * 60.0 % 780.0, (i / 13) as f64 * 40.0)).collect();
        assert_eq!(place(&many, [800.0, 600.0], 2.0, 5).len(), 5);
    }

    #[test]
    fn a_label_spanning_buckets_still_collides_with_a_neighbour_in_another_bucket() {
        let wide = Candidate { id: 0, x: 10.0, y: 10.0, w: 300.0, h: 14.0 };
        let hit = Candidate { id: 1, x: 250.0, y: 12.0, w: 40.0, h: 14.0 };
        assert_eq!(place(&[wide, hit], [800.0, 600.0], 0.0, 10), vec![0]);
    }

    #[test]
    fn width_estimate_grows_with_text() {
        assert!(text_width("Amsterdam", 12.0) > text_width("Ams", 12.0));
        assert!(text_width("", 12.0) > 0.0);
    }
}
