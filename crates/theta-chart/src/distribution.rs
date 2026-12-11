//! Distribution summaries for SQL results. Bins count every usable row, and boxes use exact
//! interpolated quartiles for the rows available to the chart, never a random sample.

use crate::shape::{ChartData, ChartError, MAX_ROWS, Point, Series, XKind};
use crate::spec::{ChartKind, ChartSpec, is_numeric, is_plottable, number};
use std::collections::HashMap;
use theta_core::{ResultSet, Value};

const MAX_BOXES: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Bins {
    #[default]
    Auto,
    Ten,
    Twenty,
    Forty,
    Eighty,
}

impl Bins {
    pub const ALL: [Self; 5] = [Self::Auto, Self::Ten, Self::Twenty, Self::Forty, Self::Eighty];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Ten => "10",
            Self::Twenty => "20",
            Self::Forty => "40",
            Self::Eighty => "80",
        }
    }

    fn count(self, n: usize) -> usize {
        match self {
            Self::Auto => (n as f64).sqrt().ceil() as usize,
            Self::Ten => 10,
            Self::Twenty => 20,
            Self::Forty => 40,
            Self::Eighty => 80,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Distribution {
    /// N+1 edges for N bins; bins are left-inclusive and only the final edge is right-inclusive.
    Histogram(Vec<f64>),
    /// In category order. Each box spans Q1 to Q3, with whiskers at the most extreme in-fence values.
    Boxes(Vec<BoxStats>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxStats {
    pub lower: f64,
    pub q1: f64,
    pub median: f64,
    pub q3: f64,
    pub upper: f64,
    pub count: usize,
    pub outliers: usize,
}

fn usable(cell: Option<&Value>) -> Option<f64> {
    cell.and_then(number)
}

/// Convex interpolation without overflowing for two finite bounds around zero.
pub(crate) fn lerp(lo: f64, hi: f64, t: f64) -> f64 {
    if t <= 0.0 {
        lo
    } else if t >= 1.0 {
        hi
    } else if (hi - lo).is_finite() {
        lo + (hi - lo) * t
    } else {
        lo * (1.0 - t) + hi * t
    }
}

pub(crate) fn build(rs: &ResultSet, spec: &ChartSpec, bins: Bins) -> Result<ChartData, ChartError> {
    let metric = &rs.columns[spec.x];
    if !is_numeric(metric) {
        return Err(ChartError::NothingToPlot("Choose a numeric value column.".into()));
    }
    let sampled = rs.rows.len().min(MAX_ROWS);
    let mut skipped;
    let mut chart = ChartData {
        kind: spec.kind,
        x_kind: XKind::Number,
        x_title: metric.name.clone(),
        y_title: "Rows per bin".into(),
        categories: Vec::new(),
        series: Vec::new(),
        x_range: (0.0, 0.0),
        y_range: (0.0, 0.0),
        notes: Vec::new(),
        distribution: None,
    };
    if spec.kind == ChartKind::Histogram {
        let (mut lo, mut hi, mut n) = (f64::INFINITY, f64::NEG_INFINITY, 0);
        let values = || rs.rows[..sampled].iter().filter_map(|row| usable(row.get(spec.x)));
        // Two passes avoid allocating one value per row; bin edges are bounded by the UI cap.
        for v in values() {
            lo = lo.min(v);
            hi = hi.max(v);
            n += 1;
        }
        if n == 0 {
            return Err(ChartError::NothingToPlot("No finite numeric values to chart.".into()));
        }
        skipped = sampled - n;
        let count = match bins {
            Bins::Auto => bins.count(n).clamp(1, 64),
            _ => bins.count(n),
        };
        let mut edges: Vec<_> = (0..=count).map(|i| lerp(lo, hi, i as f64 / count as f64)).collect();
        // Extremely narrow floating point ranges may not contain distinct representable edges.
        edges.dedup();
        if edges.len() == 1 {
            edges.push(edges[0]);
        }
        let mut counts = vec![0_usize; edges.len() - 1];
        if counts.len() == 1 {
            counts[0] = n;
        } else {
            let last = counts.len() - 1;
            let span = hi - lo;
            // The direct bin lookup is linear-time in rows. Check the computed bin against
            // the real edges for roundoff and for the adjacent-value case where edges collapsed.
            for v in values() {
                let ratio = if span.is_finite() {
                    (v - lo) / span
                } else {
                    (v * 0.5 - lo * 0.5) / (hi * 0.5 - lo * 0.5)
                };
                let guess = ((ratio * count as f64) as usize).min(last);
                let i = if v >= edges[guess] && (v < edges[guess + 1] || guess == last) {
                    guess
                } else {
                    edges.partition_point(|&edge| edge <= v).saturating_sub(1).min(last)
                };
                counts[i] += 1;
            }
        }
        chart.x_range = (lo, hi);
        chart.y_range = (0.0, counts.iter().copied().max().unwrap_or(1) as f64);
        chart.notes.push(format!(
            "{} {} · {} values",
            counts.len(),
            if counts.len() == 1 { "bin" } else { "bins" },
            crate::ticks::format_exact(n as f64),
        ));
        chart.series.push(Series {
            name: metric.name.clone(),
            points: counts
                .into_iter()
                .enumerate()
                .map(|(i, c)| Point { x: lerp(edges[i], edges[i + 1], 0.5), y: c as f64 })
                .collect(),
        });
        chart.distribution = Some(Distribution::Histogram(edges));
    } else {
        let group = spec.series.filter(|&i| is_plottable(&rs.columns[i]));
        let mut groups: Vec<(String, Vec<f64>)> = Vec::new();
        // Borrow text categories directly; a repeat of a text category does not allocate.
        let mut text_index: HashMap<&str, usize> = HashMap::new();
        let mut other_index: HashMap<(u8, String), usize> = HashMap::new();
        let mut ungrouped = Vec::new();
        skipped = 0;
        for row in &rs.rows[..sampled] {
            let Some(v) = usable(row.get(spec.x)) else {
                skipped += 1;
                continue;
            };
            let Some(g) = group else {
                ungrouped.push(v);
                continue;
            };
            let cell = row.get(g).unwrap_or(&Value::Null);
            let vacancy = |key_name: &str, groups: &mut Vec<(String, Vec<f64>)>| {
                if groups.len() >= MAX_BOXES {
                    return Err(ChartError::NothingToPlot(format!(
                        "More than {MAX_BOXES} groups. Filter or group in SQL, or set Group to None."
                    )));
                }
                let i = groups.len();
                groups.push((key_name.into(), Vec::new()));
                Ok(i)
            };
            let i = if let Value::Text(s) = cell {
                match text_index.entry(s.as_str()) {
                    std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                    std::collections::hash_map::Entry::Vacant(e) => *e.insert(vacancy(s, &mut groups)?),
                }
            } else {
                let (kind, label) =
                    if cell.is_null() { (0, "(SQL NULL)".into()) } else { (1, cell.display()) };
                match other_index.entry((kind, label)) {
                    std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let i = vacancy(&e.key().1, &mut groups)?;
                        *e.insert(i)
                    }
                }
            };
            groups[i].1.push(v);
        }
        if !ungrouped.is_empty() {
            groups.push((metric.name.clone(), ungrouped));
        }
        if groups.is_empty() {
            return Err(ChartError::NothingToPlot("No finite numeric values to chart.".into()));
        }
        let mut stats = Vec::with_capacity(groups.len());
        let mut points = Vec::with_capacity(groups.len());
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (i, (name, mut values)) in groups.into_iter().enumerate() {
            let b = box_stats(&mut values);
            lo = lo.min(b.lower.min(b.q1));
            hi = hi.max(b.upper.max(b.q3));
            chart.categories.push(name);
            points.push(Point { x: i as f64, y: b.median });
            stats.push(b);
        }
        chart.x_kind = XKind::Category;
        chart.x_title = group.map_or("All rows".into(), |i| rs.columns[i].name.clone());
        chart.y_title.clone_from(&metric.name);
        chart.x_range = (0.0, points.len().saturating_sub(1) as f64);
        chart.y_range = (lo, hi);
        chart.notes.push("Median and middle 50% · 1.5× IQR whiskers · outliers counted".into());
        chart.series.push(Series { name: metric.name.clone(), points });
        chart.distribution = Some(Distribution::Boxes(stats));
    }
    if skipped > 0 {
        chart.notes.push(format!("{skipped} missing or non-finite values excluded"));
    }
    if rs.rows.len() > MAX_ROWS {
        chart.notes.push(format!("First {MAX_ROWS} of {} result rows", rs.rows.len()));
    }
    if rs.truncated {
        chart.notes.push("Query results were truncated before charting".into());
    }
    if matches!(metric.kind, theta_core::TypeKind::Integer | theta_core::TypeKind::Decimal)
        && (metric.kind == theta_core::TypeKind::Decimal
            || chart
                .x_range
                .0
                .abs()
                .max(chart.x_range.1.abs())
                .max(chart.y_range.0.abs())
                .max(chart.y_range.1.abs())
                >= 9_007_199_254_740_992.0)
    {
        chart.notes.push("Numeric axes use floating-point precision".into());
    }
    Ok(chart)
}

fn box_stats(values: &mut [f64]) -> BoxStats {
    let count = values.len();
    // Select the six order statistics in increasing rank. Already partitioned values are not
    // revisited, and repeated ranks (common for tiny groups) reuse the preceding selection.
    // Interpolation matches R type 7 / SQL PERCENTILE_CONT.
    let ranks = [0.25f64, 0.5, 0.75].map(|q| (count - 1) as f64 * q);
    let mut requests: [(usize, usize); 6] = std::array::from_fn(|slot| {
        let rank = ranks[slot / 2];
        (if slot % 2 == 0 { rank.floor() } else { rank.ceil() } as usize, slot)
    });
    requests.sort_unstable();
    let mut ordered = [0.0; 6];
    let mut start = 0;
    let mut previous = 0.0;
    for (rank, slot) in requests {
        if rank >= start {
            let (_, value, _) = values[start..].select_nth_unstable_by(rank - start, f64::total_cmp);
            previous = *value;
            start = rank + 1;
        }
        ordered[slot] = previous;
    }
    let [q1, median, q3] =
        std::array::from_fn(|i| lerp(ordered[i * 2], ordered[i * 2 + 1], ranks[i].fract()));
    // Scale the fence comparison for extreme mixed-sign values so IQR arithmetic stays finite.
    let scale = if q1.abs().max(q3.abs()) > f64::MAX / 8.0 { 8.0 } else { 1.0 };
    let d = (q3 / scale - q1 / scale) * 1.5;
    let (low_fence, high_fence) = (q1 / scale - d, q3 / scale + d);
    let mut lower = f64::INFINITY;
    let mut upper = f64::NEG_INFINITY;
    let mut outliers = 0;
    for &v in values.iter() {
        let sv = v / scale;
        if sv < low_fence || sv > high_fence {
            outliers += 1;
        } else {
            lower = lower.min(v);
            upper = upper.max(v);
        }
    }
    BoxStats { lower, q1, median, q3, upper, count, outliers }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Layout, Target};
    use crate::spec::{Aggregate, suggest};
    use theta_core::{Column, TypeKind};

    fn data(points: impl Iterator<Item = (Value, Value)>) -> ResultSet {
        ResultSet {
            columns: vec![
                Column {
                    name: "latency_ms".into(),
                    type_name: "real".into(),
                    kind: TypeKind::Float,
                    origin: None,
                },
                Column {
                    name: "region".into(),
                    type_name: "text".into(),
                    kind: TypeKind::Text,
                    origin: None,
                },
            ],
            rows: points.map(|(v, g)| vec![v, g]).collect(),
            truncated: false,
        }
    }

    fn spec(kind: ChartKind, series: Option<usize>) -> ChartSpec {
        ChartSpec { x: 0, ys: Vec::new(), series, kind, aggregate: Aggregate::Sum }
    }

    #[test]
    fn histogram_assigns_internal_edges_right_and_final_edge_left() {
        let points = [0., 1., 1., 9., 10.]
            .into_iter()
            .map(|f| (Value::Float(f), Value::Null))
            .chain([(Value::Null, Value::Null), (Value::Float(f64::NAN), Value::Null)]);
        let chart = build(&data(points), &spec(ChartKind::Histogram, None), Bins::Ten).unwrap();
        let Distribution::Histogram(edges) = chart.distribution.as_ref().unwrap() else { panic!() };
        assert_eq!(edges, &(0..=10).map(f64::from).collect::<Vec<_>>());
        let counts: Vec<_> = chart.series[0].points.iter().map(|p| p.y as u32).collect();
        assert_eq!(counts, [1, 2, 0, 0, 0, 0, 0, 0, 0, 2]);
        assert!(chart.notes.iter().any(|s| s.contains("2 missing")));
        let l = Layout::new(&chart, 850., 300.);
        let r = l.histogram_rect(edges, 1, &chart.series[0].points[1]).unwrap();
        let target = Target { series: 0, point: 1 };
        assert_eq!(l.hit(&chart, r.x, l.plot.y + 1.), Some(target));
        assert_eq!(l.readout(&chart, target).unwrap().title, "[1, 2)");
        let last = l.readout(&chart, Target { series: 0, point: 9 }).unwrap();
        assert_eq!(last.title, "[9, 10]");
        assert!(last.rows[0].2.contains("40.0%"));
    }

    #[test]
    fn lone_numeric_column_suggests_histogram_and_constant_counts_once() {
        let mut rs = data(std::iter::repeat_n((Value::Float(17.5), Value::Null), 13));
        rs.columns.pop();
        for row in &mut rs.rows {
            row.pop();
        }
        rs.truncated = true;
        let spec = suggest(&rs).unwrap();
        assert_eq!(spec.kind, ChartKind::Histogram);
        let chart = build(&rs, &spec, Bins::Eighty).unwrap();
        assert_eq!(chart.series[0].points, [Point { x: 17.5, y: 13. }]);
        let layout = Layout::new(&chart, 720., 300.);
        assert!(layout.hit(&chart, layout.plot.x + layout.plot.w * 0.5, 30.).is_some());
        assert!(layout.hit(&chart, layout.plot.x + 1., 30.).is_none());
        assert_eq!(
            layout.readout(&chart, Target { series: 0, point: 0 }).unwrap().title,
            "latency_ms = 17.5"
        );
        assert!(chart.notes.iter().any(|n| n.contains("truncated")));
    }

    #[test]
    fn grouped_boxes_distinguish_null_and_display_labels_and_report_whiskers() {
        let points = [1., 2., 3., 4., 5., 100.]
            .into_iter()
            .map(|v| (Value::Float(v), Value::Text("NULL".into())))
            .chain([(Value::Float(7.), Value::Null), (Value::Null, Value::Null)]);
        let chart = build(&data(points), &spec(ChartKind::BoxPlot, Some(1)), Bins::Auto).unwrap();
        assert_eq!(chart.categories, ["NULL", "(SQL NULL)"]);
        let Distribution::Boxes(boxes) = chart.distribution.as_ref().unwrap() else { panic!() };
        assert_eq!(
            boxes[0],
            BoxStats { lower: 1., q1: 2.25, median: 3.5, q3: 4.75, upper: 5., count: 6, outliers: 1 }
        );
        assert_eq!((boxes[1].median, boxes[1].count, boxes[1].outliers), (7., 1, 0));
        let l = Layout::new(&chart, 850., 300.);
        let p = l.point_px(&chart.series[0].points[0]);
        let hit = l.hit(&chart, p.0, p.1).unwrap();
        assert_eq!(l.readout(&chart, hit).unwrap().rows[3].2, "1 of 6");
    }

    #[test]
    fn whiskers_can_be_inside_interpolated_quartiles_without_clipping_boxes() {
        let chart = build(
            &data([0., 10., 11., 12.].into_iter().map(|f| (Value::Float(f), Value::Null))),
            &spec(ChartKind::BoxPlot, None),
            Bins::Auto,
        )
        .unwrap();
        let Distribution::Boxes(boxes) = chart.distribution.unwrap() else { panic!() };
        assert_eq!(boxes[0].lower, 10.);
        assert_eq!(boxes[0].q1, 7.5);
        assert!(chart.y_range.0 <= boxes[0].q1);
    }

    #[test]
    fn unbounded_cardinality_is_reported_without_arbitrary_discard() {
        let rs = data((0..=MAX_BOXES).map(|i| (Value::Float(i as f64), Value::Text(format!("region {i}")))));
        assert!(
            build(&rs, &spec(ChartKind::BoxPlot, Some(1)), Bins::Auto)
                .unwrap_err()
                .to_string()
                .contains("32 groups")
        );
        assert!(build(&rs, &spec(ChartKind::BoxPlot, None), Bins::Auto).is_ok());
    }

    #[test]
    fn extreme_and_adjacent_finite_values_create_finite_screen_geometry() {
        for values in [
            [-f64::MAX, 0., f64::MAX],
            [2.0, 2.0_f64.next_up(), 2.0_f64.next_up().next_up()],
            [1e-307, 2e-307, 3e-307],
        ] {
            let rs = data(values.into_iter().map(|f| (Value::Float(f), Value::Null)));
            for kind in [ChartKind::Histogram, ChartKind::BoxPlot] {
                let chart = build(&rs, &spec(kind, None), Bins::Eighty).unwrap();
                let layout = Layout::new(&chart, 850., 260.);
                assert!(layout.x_ticks.iter().chain(&layout.y_ticks).all(|tick| tick.at.is_finite()));
                assert!(chart.series[0].points.iter().all(|p| {
                    let (x, y) = layout.point_px(p);
                    x.is_finite() && y.is_finite()
                }));
                if let Some(Distribution::Histogram(edges)) = &chart.distribution {
                    assert!(edges.windows(2).all(|w| w[0] < w[1]));
                    assert_eq!(chart.series[0].points.iter().map(|p| p.y as usize).sum::<usize>(), 3);
                }
            }
        }
    }

    #[test]
    fn rank_selection_agrees_with_full_sort_across_sizes_and_duplicate_values() {
        let mut seed = 34_567_u32;
        for n in 1..=512 {
            let mut values: Vec<f64> = (0..n)
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    if i % 4 == 0 { 11.0 } else { f64::from((seed % 5_000) as i32 - 2_500) }
                })
                .collect();
            let mut reference = values.clone();
            reference.sort_unstable_by(f64::total_cmp);
            let mut quantiles = Vec::new();
            for q in [0.25f64, 0.5, 0.75] {
                let i = (n - 1) as f64 * q;
                let (a, b) = (reference[i.floor() as usize], reference[i.ceil() as usize]);
                quantiles.push(a + (b - a) * i.fract());
            }
            let actual = box_stats(&mut values);
            assert_eq!([actual.q1, actual.median, actual.q3], quantiles.as_slice());
            assert!(actual.lower.is_finite() && actual.upper.is_finite());
        }
    }

    #[test]
    fn half_a_million_rows_keep_all_counts_and_only_bounded_marks() {
        let rs = data((0..=(MAX_ROWS + 5)).map(|i| (Value::Int((i % 100) as i64), Value::Null)));
        let chart = build(&rs, &spec(ChartKind::Histogram, None), Bins::Auto).unwrap();
        assert_eq!(chart.series[0].points.len(), 64);
        assert_eq!(chart.series[0].points.iter().map(|p| p.y as usize).sum::<usize>(), MAX_ROWS);
        assert!(chart.notes.iter().any(|n| n.contains("First 500000")));
        let box_chart = build(&rs, &spec(ChartKind::BoxPlot, None), Bins::Auto).unwrap();
        let Distribution::Boxes(b) = box_chart.distribution.unwrap() else { panic!() };
        assert_eq!((b[0].median, b[0].count), (49.5, MAX_ROWS));
    }
}
