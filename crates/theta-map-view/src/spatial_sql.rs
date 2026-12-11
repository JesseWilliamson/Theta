//! Build a copyable PostGIS predicate from a bounded, simple geographic sketch.
use theta_geo::Coord;

pub const MAX_VERTICES: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Box,
    Polygon,
}

#[derive(Clone)]
pub struct Sketch {
    pub shape: Shape,
    pub points: Vec<Coord>,
}

impl Sketch {
    pub fn new(shape: Shape) -> Self {
        Self { shape, points: Vec::new() }
    }

    pub fn point_limit(&self) -> usize {
        match self.shape {
            Shape::Box => 2,
            Shape::Polygon => MAX_VERTICES,
        }
    }

    /// Return the unclosed ring used for the overlay and for SQL.
    pub fn ring(&self) -> Result<Vec<Coord>, &'static str> {
        let min_len = if self.shape == Shape::Box { 2 } else { 3 };
        if self.points.len() < min_len || self.points.len() > self.point_limit() {
            return Err(if self.shape == Shape::Box {
                "Choose two opposite corners."
            } else {
                "Choose at least three vertices (up to 128)."
            });
        }
        if !self
            .points
            .iter()
            .all(|[x, y]| (-180.0..180.0).contains(x) && (-85.051_13..=85.051_13).contains(y))
        {
            return Err("Draw inside the geographic map.");
        }
        // Conservatively rule out any region for which wraparound changes its meaning.
        let (min, max) =
            self.points.iter().fold((180.0_f64, -180.0_f64), |(lo, hi), p| (lo.min(p[0]), hi.max(p[0])));
        if max - min >= 180.0 {
            return Err("Draw a smaller area that does not cross the antimeridian.");
        }

        let mut ring = self.points.clone();
        if self.shape == Shape::Box {
            let (a, b) = (ring[0], ring[1]);
            ring = vec![a, [b[0], a[1]], b, [a[0], b[1]]];
        } else if ring.first() == ring.last() {
            ring.pop();
        }
        if ring.len() < 3 || ring.iter().enumerate().any(|(i, v)| ring[..i].contains(v)) {
            return Err("The area needs three or more distinct corners.");
        }

        let n = ring.len();
        let mut twice_area = 0.0;
        for i in 0..n {
            let a = ring[i];
            let b = ring[(i + 1) % n];
            twice_area += turn(ring[0], a, b);
            // Reject a retraced edge along consecutive collinear segments.
            let c = ring[(i + 2) % n];
            if turn(a, b, c) == 0.0 && (a[0] - b[0]) * (c[0] - b[0]) + (a[1] - b[1]) * (c[1] - b[1]) > 0.0 {
                return Err("The outline overlaps itself.");
            }
            for j in i + 2..n {
                if i == 0 && j == n - 1 {
                    continue;
                }
                if intersects(a, b, ring[j], ring[(j + 1) % n]) {
                    return Err("The outline crosses or touches itself.");
                }
            }
        }
        if twice_area == 0.0 {
            return Err("The area has no width or height.");
        }
        Ok(ring)
    }
}

fn turn(a: Coord, b: Coord, c: Coord) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn intersects(a: Coord, b: Coord, c: Coord, d: Coord) -> bool {
    let on = |p: Coord, u: Coord, v: Coord| {
        turn(u, v, p) == 0.0
            && (u[0].min(v[0])..=u[0].max(v[0])).contains(&p[0])
            && (u[1].min(v[1])..=u[1].max(v[1])).contains(&p[1])
    };
    let opp = |x: f64, y: f64| x < 0.0 && y > 0.0 || x > 0.0 && y < 0.0;
    on(a, c, d)
        || on(b, c, d)
        || on(c, a, b)
        || on(d, a, b)
        || (opp(turn(a, b, c), turn(a, b, d)) && opp(turn(c, d, a), turn(c, d, b)))
}

/// A read-only snippet; the user explicitly chooses where/whether to run it.
/// The layer name is a single SQL identifier, never a qualified name or syntax.
pub fn predicate(sketch: &Sketch, column: &str) -> Result<(Vec<Coord>, String), &'static str> {
    let ring = sketch.ring()?;
    let column = if column.is_empty() || column.chars().any(char::is_control) {
        "geom".to_string()
    } else {
        column.replace('"', "\"\"")
    };
    let shape = match sketch.shape {
        Shape::Box => {
            let (a, b) = (sketch.points[0], sketch.points[1]);
            format!(
                "ST_MakeEnvelope({}, {}, {}, {}, 4326)",
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[0].max(b[0]),
                a[1].max(b[1])
            )
        }
        Shape::Polygon => {
            let coords = ring
                .iter()
                .chain(ring.first())
                .map(|[lon, lat]| format!("{lon} {lat}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("ST_GeomFromText('POLYGON(({coords}))', 4326)")
        }
    };
    Ok((ring, format!(r#"ST_Intersects(q."{column}", ST_Transform({shape}, 4326))"#)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_orders_lon_and_lat_and_escapes_one_identifier() {
        let s = Sketch { shape: Shape::Box, points: vec![[152., -32.], [151., -33.]] };
        let (ring, sql) = predicate(&s, "a.b\"c").unwrap();
        assert_eq!(ring, [[152., -32.], [151., -32.], [151., -33.], [152., -33.]]);
        assert_eq!(
            sql,
            r#"ST_Intersects(q."a.b""c", ST_Transform(ST_MakeEnvelope(151, -33, 152, -32, 4326), 4326))"#
        );
    }

    #[test]
    fn polygon_closes_the_ring_in_wkt() {
        let s = Sketch { shape: Shape::Polygon, points: vec![[1., 2.], [4., 3.], [2., 4.]] };
        let (_, sql) = predicate(&s, "shape").unwrap();
        assert!(sql.contains("POLYGON((1 2, 4 3, 2 4, 1 2))"));
    }

    #[test]
    fn rejects_wrapping_invalid_and_self_crossing_shapes() {
        for points in [
            vec![[179., 20.], [-179., 20.], [175., 21.]],
            vec![[1., 2.], [f64::NAN, 3.], [2., 4.]],
            vec![[1., 1.], [2., 2.], [1., 2.], [2., 1.]],
            vec![[1., 1.], [5., 1.], [3., 1.], [2., 2.]],
            vec![[1., 1.], [2., 1.], [3., 1.]],
        ] {
            assert!(predicate(&Sketch { shape: Shape::Polygon, points }, "shape").is_err());
        }
    }

    #[test]
    fn accepts_concave_but_simple_polygons() {
        let s =
            Sketch { shape: Shape::Polygon, points: vec![[1., 1.], [5., 1.], [5., 5.], [3., 3.], [1., 5.]] };
        assert!(predicate(&s, "").is_ok());
    }
}
