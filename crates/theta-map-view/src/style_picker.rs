//! Only mutually exclusive ways of drawing a layer belong in the gallery.
//! Marker shape, fields, labels and clustering are edited independently.
use crate::{
    classify::Method,
    layer_rows::PanelInfo,
    ramp::PaletteId,
    style::{ColorBy, ColorScheme, ColorSpec, LayerKind, LayerStyle},
};

pub(crate) fn colour_spec(column: &str, numeric: bool) -> ColorSpec {
    let (scheme, palette) = if numeric {
        (ColorScheme::Numeric { method: Method::Quantile, classes: 5 }, PaletteId::Viridis)
    } else {
        (ColorScheme::Categorical { top_n: 8 }, PaletteId::Tableau10)
    };
    ColorSpec::ByColumn(ColorBy { column: column.to_owned(), scheme, palette, reversed: false })
}

impl PanelInfo {
    pub fn only_points(&self) -> bool {
        !self.geometry.lines && !self.geometry.polygons
    }

    fn native_kind(&self) -> LayerKind {
        if self.only_points() {
            LayerKind::Points
        } else if self.geometry.lines && !self.geometry.points && !self.geometry.polygons {
            LayerKind::Lines
        } else {
            LayerKind::Auto
        }
    }

    pub fn drawing(&self, kind: LayerKind) -> LayerKind {
        match kind {
            LayerKind::Auto | LayerKind::Labels => self.native_kind(),
            LayerKind::Clusters => LayerKind::Points,
            _ => kind,
        }
    }

    pub fn drawings(&self, kind: LayerKind) -> Vec<LayerKind> {
        let native = self.native_kind();
        let mut choices = vec![native];
        if native != LayerKind::Points {
            choices.push(LayerKind::Points);
        }
        if self.geometry.lines && native != LayerKind::Lines {
            choices.push(LayerKind::Lines);
        }
        let bins = if kind == LayerKind::Grid { LayerKind::Grid } else { LayerKind::Hexagons };
        choices.extend([LayerKind::Heatmap, bins]);
        if self.geometry.lines || !self.other_layers.is_empty() || kind == LayerKind::Arcs {
            choices.push(LayerKind::Arcs);
        }
        choices
    }

    pub fn drawing_name(&self, kind: LayerKind) -> &'static str {
        match kind {
            LayerKind::Auto if self.geometry.polygons && !self.geometry.lines && !self.geometry.points => {
                "Areas"
            }
            LayerKind::Auto => "Features",
            LayerKind::Points if self.only_points() => "Markers",
            LayerKind::Points => "Centres",
            LayerKind::Hexagons | LayerKind::Grid => "Bins",
            _ => kind.label(),
        }
    }

    pub fn draw_as(&self, s: &mut LayerStyle, kind: LayerKind) {
        if self.drawing(s.kind) == kind && s.kind != LayerKind::Labels {
            return;
        }
        if kind == LayerKind::Arcs
            && !self.geometry.lines
            && !s.arcs.dest.as_ref().is_some_and(|d| self.other_layers.contains(d))
        {
            s.arcs.dest = self.other_layers.first().cloned();
        }
        if s.kind == LayerKind::Labels {
            s.labels.feature_name = s.labels.column.is_none();
        }
        s.kind = kind;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::Kinds;

    #[test]
    fn gallery_contains_only_distinct_drawings_and_preserves_bindings() {
        for bits in 1..8 {
            let info = PanelInfo {
                geometry: Kinds { points: bits & 1 != 0, lines: bits & 2 != 0, polygons: bits & 4 != 0 },
                ..Default::default()
            };
            let mut style = LayerStyle { color: colour_spec("cost", true), ..Default::default() };
            style.labels.column = Some("name".into());
            let choices = info.drawings(style.kind);
            assert_eq!(choices.contains(&LayerKind::Arcs), info.geometry.lines);
            assert!(!choices.contains(&LayerKind::Labels));
            assert!(!choices.contains(&LayerKind::Clusters));
            for (i, &kind) in choices.iter().enumerate() {
                assert!(!choices[..i].contains(&kind));
                info.draw_as(&mut style, kind);
                assert_eq!(info.drawing(style.kind), kind);
                assert_eq!(style.color, colour_spec("cost", true));
                assert_eq!(style.labels.column.as_deref(), Some("name"));
            }
        }
    }
}
