//! Viewport hit index, independent of the window system.
use crate::globe::Screen;
const HIT_CELL: f32 = 28.0;

pub(crate) struct Hit {
    pub(crate) a: Screen,
    pub(crate) b: Screen,
    pub(crate) feature: usize,
    pub(crate) reach: f32,
    pub(crate) depth: f32,
    pub(crate) marker: bool,
}

#[derive(Default)]
pub(crate) struct HitIndex {
    hits: Vec<Hit>,
    bins: Vec<Vec<u32>>,
    cols: usize,
    rows: usize,
}

impl HitIndex {
    pub(crate) fn reset(&mut self, size: Screen) {
        self.hits.clear();
        self.cols = ((size[0] / HIT_CELL).ceil() as usize).clamp(1, 384);
        self.rows = ((size[1] / HIT_CELL).ceil() as usize).clamp(1, 384);
        self.bins.resize_with(self.cols * self.rows, Vec::new);
        self.bins.iter_mut().for_each(Vec::clear);
    }

    fn cell(value: f32, n: usize) -> usize {
        ((value / HIT_CELL).floor() as usize).min(n - 1)
    }

    pub(crate) fn add(&mut self, h: Hit, size: Screen) {
        let r = f64::from(h.reach);
        let clip = [-r, -r, f64::from(size[0]) + r, f64::from(size[1]) + r];
        let Some((a, b)) = crate::clip::clip_segment(h.a.map(f64::from), h.b.map(f64::from), &clip) else {
            return;
        };
        let (a, b) = (a.map(|p| p as f32), b.map(|p| p as f32));
        let id = self.hits.len() as u32;
        let max_d = (b[0] - a[0]).abs().max((b[1] - a[1]).abs());
        // Thin strips cross O(length) cells; a giant bounding box would use
        // O(length²) space for long diagonal tracks at high zoom.
        let steps = ((max_d / HIT_CELL).ceil() as usize).clamp(1, 768);
        let mut from = a;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let to: Screen = std::array::from_fn(|j| a[j] + (b[j] - a[j]) * t);
            let x0 = Self::cell(from[0].min(to[0]) - h.reach, self.cols);
            let x1 = Self::cell(from[0].max(to[0]) + h.reach, self.cols);
            let y0 = Self::cell(from[1].min(to[1]) - h.reach, self.rows);
            let y1 = Self::cell(from[1].max(to[1]) + h.reach, self.rows);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let bin = &mut self.bins[x + y * self.cols];
                    if bin.last() != Some(&id) {
                        bin.push(id);
                    }
                }
            }
            from = to;
        }
        self.hits.push(h);
    }

    pub(crate) fn pick(&self, p: Screen) -> Option<usize> {
        if self.bins.is_empty() {
            return None;
        }
        let bin = Self::cell(p[0], self.cols) + Self::cell(p[1], self.rows) * self.cols;
        pick_candidates(p, self.bins[bin].iter().map(|id| &self.hits[*id as usize]))
    }
}

fn pick_candidates<'a>(p: Screen, candidates: impl IntoIterator<Item = &'a Hit>) -> Option<usize> {
    let mut best: Option<(f32, f32, usize)> = None;
    for h in candidates {
        let ab = [h.b[0] - h.a[0], h.b[1] - h.a[1]];
        let rel = [p[0] - h.a[0], p[1] - h.a[1]];
        let denom = ab[0] * ab[0] + ab[1] * ab[1];
        let u = if denom > 0.0 { ((rel[0] * ab[0] + rel[1] * ab[1]) / denom).clamp(0.0, 1.0) } else { 0.0 };
        let d2 = (rel[0] - u * ab[0]).powi(2) + (rel[1] - u * ab[1]).powi(2);
        // Prefer an equally close visible point over a line, then the nearer rendered surface.
        let distance = d2 - if h.marker { 1.0 } else { 0.0 };
        if d2 <= h.reach * h.reach
            && best.is_none_or(|(old, depth, _)| distance < old || (distance == old && h.depth >= depth))
        {
            best = Some((distance, h.depth, h.feature));
        }
    }
    best.map(|(_, _, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picking_resolves_row_on_mark_and_stem() {
        let mut index = HitIndex::default();
        let size = [500.0, 400.0];
        index.reset(size);
        index.add(
            Hit { a: [10.0, 50.0], b: [10.0, 10.0], feature: 42, reach: 7.0, depth: 0.6, marker: true },
            size,
        );
        index.add(
            Hit { a: [10.0, 50.0], b: [10.0, 10.0], feature: 59, reach: 7.0, depth: 0.5, marker: true },
            size,
        );
        index.add(
            Hit {
                a: [-900.0, -900.0],
                b: [1100.0, 1100.0],
                feature: 80,
                reach: 7.0,
                depth: 0.5,
                marker: false,
            },
            size,
        );
        assert_eq!(index.pick([10.0, 31.0]), Some(42));
        assert_eq!(index.pick([9.0, 10.0]), Some(42));
        assert_eq!(index.pick([21.0, 39.0]), None);
        assert_eq!(index.pick([37.0, 37.0]), Some(80));
        for x in (0..500).step_by(7) {
            for y in (0..400).step_by(7) {
                let p = [x as f32, y as f32];
                assert_eq!(index.pick(p), pick_candidates(p, &index.hits), "{p:?}");
            }
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "timing report; run with an optimized build"]
fn benchmark_batched_hover_against_linear_reference() {
    use std::hint::black_box;
    use std::time::Instant;
    let size = [1200.0, 800.0];
    let mut index = HitIndex::default();
    index.reset(size);
    let now = Instant::now();
    for i in 0..6000 {
        let a = [(i * 173 % 1199) as f32, (i * 73 % 799) as f32];
        let b = [a[0] + (i % 7) as f32, a[1] - (i % 51) as f32];
        index.add(Hit { a, b, feature: i, reach: 7.0, depth: 1.0, marker: true }, size);
    }
    let build = now.elapsed();
    let samples: Vec<_> = (0..4096).map(|i| [(i * 23 % 1199) as f32, (i * 13 % 799) as f32]).collect();
    let now = Instant::now();
    let reference: Vec<_> =
        samples.iter().map(|p| black_box(pick_candidates(black_box(*p), &index.hits))).collect();
    let linear = now.elapsed();
    let now = Instant::now();
    let indexed: Vec<_> = samples.iter().map(|p| black_box(index.pick(black_box(*p)))).collect();
    let cached = now.elapsed();
    assert_eq!(reference, indexed);
    eprintln!("6000 visible bars; hit index {build:?}, 4096 searches linear {linear:?}, indexed {cached:?}");
}
