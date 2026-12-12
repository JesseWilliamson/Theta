//! Find a short, readable stretch of screen-space line and render a whole shaped SVG text path.
//! GPUI's ordinary glyph painter cannot rotate glyphs. Its native SVG renderer shapes text
//! (including ligatures, marks and bidi text) and caches the raster mask in its sprite atlas.

use crate::clip::P;
use crate::labels::Candidate;
use gpui_kit::{App, DevicePixels, RenderImage, SvgSize, Window, size};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;

const MAX_PATH_POINTS: usize = 96;
const MAX_LABEL_WIDTH: f64 = 360.0;

pub(crate) struct PathLabel {
    path: Vec<P>,
    /// Local sprite bounds, in screen px relative to the map pane.
    pub bounds: Candidate,
}

fn length(a: P, b: P) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

fn sample(pts: &[P], distance: &[f64], t: f64) -> P {
    let i = distance.partition_point(|d| *d <= t).min(distance.len() - 1).max(1);
    let fraction = (t - distance[i - 1]) / (distance[i] - distance[i - 1]);
    [
        pts[i - 1][0] + fraction * (pts[i][0] - pts[i - 1][0]),
        pts[i - 1][1] + fraction * (pts[i][1] - pts[i - 1][1]),
    ]
}

/// The longest suitable span of a visible line. Never reconstruct custom glyph order.
pub(crate) fn plan(line: &[P], text_width: f64, size: f64, view: P) -> Option<PathLabel> {
    if line.len() < 2 || !(1.0..=MAX_LABEL_WIDTH).contains(&text_width) {
        return None;
    }
    let mut pts = vec![line[0]];
    let mut cumulative = vec![0.0];
    for &b in &line[1..] {
        let last = *pts.last()?;
        let step = length(last, b);
        // Subpixel wiggles aren't useful to the label and can destabilize tangent estimates.
        if step >= 0.75 {
            pts.push(b);
            cumulative.push(cumulative.last()? + step);
        }
    }
    let total = *cumulative.last()?;
    let span = text_width * 1.18 + size;
    if !total.is_finite() || total < span {
        return None;
    }
    for fraction in [0.5, 0.33, 0.67] {
        let start = (fraction * total - span / 2.0).clamp(0.0, total - span);
        let end = start + span;
        let first = cumulative.partition_point(|d| *d <= start);
        let last = cumulative.partition_point(|d| *d < end);
        if last.saturating_sub(first) + 2 > MAX_PATH_POINTS {
            continue;
        }
        let mut path = vec![sample(&pts, &cumulative, start)];
        path.extend_from_slice(&pts[first..last]);
        path.push(sample(&pts, &cumulative, end));
        let dx = path.last()?[0] - path[0][0];
        let dy = path.last()?[1] - path[0][1];
        // A nearly vertical path reads from bottom to top, independent of digitized direction.
        if dx < -1.0 || dx.abs() <= 1.0 && dy > 0.0 {
            path.reverse();
        }
        let chord = length(path[0], *path.last()?);
        if chord < span * 0.78 {
            continue;
        }
        let mut previous: Option<P> = None;
        // Limit both local angle changes and the span's overall turn. Use the full line
        // geometry, not a fitted spline: a spline could place labels away from the road.
        let mut min_angle: f64 = f64::INFINITY;
        let mut max_angle: f64 = f64::NEG_INFINITY;
        let chord_vec = [path.last()?[0] - path[0][0], path.last()?[1] - path[0][1]];
        let mut readable = true;
        for pair in path.windows(2) {
            let step = length(pair[0], pair[1]);
            if step < 0.25 {
                continue;
            }
            let tangent = [(pair[1][0] - pair[0][0]) / step, (pair[1][1] - pair[0][1]) / step];
            if previous.is_some_and(|p| p[0] * tangent[0] + p[1] * tangent[1] < 0.707) {
                readable = false;
                break;
            }
            let dot = chord_vec[0] * tangent[0] + chord_vec[1] * tangent[1];
            let cross = chord_vec[0] * tangent[1] - chord_vec[1] * tangent[0];
            let angle = cross.atan2(dot);
            min_angle = min_angle.min(angle);
            max_angle = max_angle.max(angle);
            previous = Some(tangent);
        }
        if !readable || max_angle - min_angle > 1.25 {
            continue;
        }
        let pad = size + 4.0;
        let lo = [
            path.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min) - pad,
            path.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min) - pad,
        ];
        let hi = [
            path.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max) + pad,
            path.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max) + pad,
        ];
        // Normalize to the actual subpixel minimum so panning alone does not churn the
        // sprite cache. Round the span (not the absolute endpoints) to avoid a rounding flip
        // from floating-point noise when an identical path is translated.
        let extent = |span: f64| ((span * 64.0).round() / 64.0).ceil() + 1.0;
        let w = extent(hi[0] - lo[0]);
        let h = extent(hi[1] - lo[1]);
        if lo[0] < 0.0 || lo[1] < 0.0 || lo[0] + w > view[0] || lo[1] + h > view[1] {
            continue;
        }
        return Some(PathLabel { path, bounds: Candidate { x: lo[0], y: lo[1], w, h } });
    }
    None
}

fn xml(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Stop controls (including newlines) from producing invalid XML or multiline labels.
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push(' '),
            c => out.push(c),
        }
    }
}

impl PathLabel {
    pub(crate) fn svg(
        &self,
        text: &str,
        family: &str,
        size: f32,
        ink: &str,
        halo: &str,
        alpha: f32,
    ) -> String {
        let Candidate { x, y, w, h, .. } = self.bounds;
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{w}\" height=\"{h}\"><defs><path id=\"p\" d=\""
        );
        for (i, p) in self.path.iter().enumerate() {
            let command = if i == 0 { 'M' } else { 'L' };
            let _ = write!(svg, "{command}{:.0},{:.0} ", p[0] - x, p[1] - y);
        }
        svg.push_str("\"/></defs>");
        let _ = write!(svg, "<g opacity=\"{alpha:.3}\">");
        // Separate halo and fill for renderers that do not support SVG paint-order.
        for is_halo in [true, false] {
            svg.push_str("<text font-family=\"");
            xml(family, &mut svg);
            let fill = if is_halo { halo } else { ink };
            let _ = write!(svg, ",sans-serif\" font-size=\"{size}\" fill=\"");
            xml(fill, &mut svg);
            svg.push_str("\" text-anchor=\"middle\" xml:space=\"preserve\"");
            if is_halo {
                svg.push_str(" stroke=\"");
                xml(halo, &mut svg);
                svg.push_str("\" stroke-width=\"2.5\" stroke-linejoin=\"round\"");
            }
            svg.push_str("><textPath xlink:href=\"#p\" startOffset=\"50%\">");
            xml(text, &mut svg);
            svg.push_str("</textPath></text>");
        }
        svg.push_str("</g></svg>");
        svg
    }
}

/// Render at most 80k device pixels per sprite, even on high-DPI screens.
fn raster_size(bounds: Candidate, dpi: f32) -> [i32; 2] {
    let scale = f64::from(dpi.clamp(1.0, 3.0)).min((78_000.0 / (bounds.w * bounds.h)).sqrt());
    [(bounds.w * scale).ceil() as i32, (bounds.h * scale).ceil() as i32]
}

#[derive(Eq, PartialEq, Hash, Clone)]
struct RasterKey {
    svg: Arc<str>,
    dimensions: [i32; 2],
}

/// Explicitly retire image atlas entries. Unique SVG path strings on zoom must not cause
/// unbounded growth in either the CPU cache or GPUI's atlas.
#[derive(Default)]
pub(crate) struct RasterCache {
    images: HashMap<RasterKey, Option<Arc<RenderImage>>>,
    insertion_order: VecDeque<RasterKey>,
}

impl RasterCache {
    pub(crate) fn retire_all(&mut self, retired: &mut Vec<Arc<RenderImage>>) {
        retired.extend(self.images.drain().filter_map(|(_, image)| image));
        self.insertion_order.clear();
    }

    pub(crate) fn get_or_render(
        &mut self,
        svg: String,
        bounds: Candidate,
        remaining: &mut usize,
        deferred: &mut bool,
        window: &mut Window,
        app: &App,
    ) -> Option<Arc<RenderImage>> {
        let dimensions = raster_size(bounds, window.scale_factor());
        let key = RasterKey { svg: svg.into(), dimensions };
        if let Some(image) = self.images.get(&key) {
            // Promote used entries so eviction can't retire a sprite drawn this frame.
            if let Some(i) = self.insertion_order.iter().position(|k| k == &key) {
                self.insertion_order.remove(i);
            }
            self.insertion_order.push_back(key);
            return image.clone();
        }
        if *remaining == 0 {
            *deferred = true;
            return None;
        }
        *remaining -= 1;
        let renderer = app.svg_renderer();
        let image = renderer.parse_svg(key.svg.as_bytes()).ok().and_then(|parsed| {
            let [w, h] = dimensions;
            renderer.render_parsed(&parsed, SvgSize::ExactSize(size(DevicePixels(w), DevicePixels(h)))).ok()
        });
        self.images.insert(key.clone(), image.clone());
        self.insertion_order.push_back(key);
        while self.images.len() > 80 {
            if let Some(old) = self.insertion_order.pop_front()
                && let Some(Some(image)) = self.images.remove(&old)
            {
                let _ = window.drop_image(image);
            }
        }
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: P = [500.0, 350.0];

    #[test]
    fn reverses_digitization_not_unicode_text() {
        let l = plan(&[[190.0, 130.0], [140.0, 106.0], [80.0, 108.0]], 40.0, 12.0, VIEW).unwrap();
        assert!(l.path[0][0] < l.path.last().unwrap()[0]);
        let svg = l.svg("Cafe\u{0301} & <河>", "UI Sans", 12.0, "#fff", "#000", 1.0);
        assert!(svg.contains("Cafe\u{0301} &amp; &lt;河&gt;"));
        assert!(svg.contains("startOffset=\"50%\""));
    }

    #[test]
    fn svg_rasterizer_draws_escaped_and_unicode_text_on_the_line() {
        use gpui_kit::SvgRenderer;
        let source = "Cafe\u{0301} & <شارع>";
        let l = plan(&[[50.0, 90.0], [150.0, 90.0], [270.0, 135.0]], 160.0, 14.0, VIEW).unwrap();
        let svg = l.svg(source, "sans-serif", 14.0, "#ffffff", "#000000", 1.0);
        let renderer = SvgRenderer::new(Arc::new(()));
        let image =
            renderer.render_single_frame(svg.as_bytes(), 1.0).expect("native rasterizer parses textPath");
        assert!(image.as_bytes(0).unwrap().chunks_exact(4).any(|px| px[3] > 100));
    }

    #[test]
    fn stable_sprite_during_subpixel_pan() {
        let path = [[80.0, 80.0], [130.0, 80.0], [190.0, 107.0]];
        let panned = path.map(|[x, y]| [x + 0.27, y + 0.61]);
        let a = plan(&path, 55.0, 12.0, VIEW).unwrap();
        let b = plan(&panned, 55.0, 12.0, VIEW).unwrap();
        let svg = |label: PathLabel| label.svg("Example", "sans-serif", 12.0, "#fff", "#000", 1.0);
        assert_eq!(svg(a), svg(b));
    }

    #[test]
    fn high_dpi_rasters_stay_bounded() {
        let l = plan(&[[50.0, 50.0], [200.0, 185.0], [350.0, 260.0]], 200.0, 24.0, VIEW).unwrap();
        let [w, h] = raster_size(l.bounds, 4.0);
        assert!(w > 0 && h > 0 && w * h <= 80_000);
        let b = Candidate { x: 0.0, y: 0.0, w: 100.0, h: 24.0 };
        assert_eq!(raster_size(b, 2.0), [200, 48]);
    }

    #[test]
    fn filters_outside_short_hairpin_and_duplicate_segments() {
        let a = [60.0, 80.0];
        assert!(plan(&[a, a, [68.0, 80.0]], 30.0, 12.0, VIEW).is_none());
        assert!(plan(&[a, [105.0, 81.0], [61.0, 82.0]], 55.0, 12.0, VIEW).is_none());
        assert!(plan(&[[15.0, 8.0], [250.0, 8.0]], 40.0, 12.0, VIEW).is_none());
        assert!(plan(&[a, a, [250.0, 100.0]], 55.0, 12.0, VIEW).is_some());
    }

    #[test]
    fn uses_arc_length_and_keeps_meaningful_bend() {
        let l = plan(&[[80.0, 80.0], [130.0, 80.0], [190.0, 107.0]], 55.0, 12.0, VIEW).unwrap();
        assert_eq!(l.path[1], [130.0, 80.0]);
        let actual: f64 = l.path.windows(2).map(|p| length(p[0], p[1])).sum();
        assert!((actual - (55.0 * 1.18 + 12.0)).abs() < 1e-8);
    }

    #[test]
    fn tests_placement_collision_using_its_entire_sprite_box() {
        let l = plan(&[[80.0, 80.0], [130.0, 80.0], [190.0, 107.0]], 55.0, 12.0, VIEW).unwrap();
        let collision = Candidate { x: l.bounds.x, y: l.bounds.y, w: 10.0, h: 10.0 };
        assert_eq!(crate::labels::place(&[l.bounds, collision], VIEW, 3.0, 120), vec![0]);
    }
}
