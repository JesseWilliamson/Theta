//! Query features use the same curved Mercator surface as the native tile shader.
use crate::camera::Transform;
use theta_geo::{BBox, Coord};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Surface {
    pub camera: meridian_map::Camera,
}

impl Surface {
    pub fn new(camera: meridian_map::Camera) -> Self {
        Self { camera }
    }
    pub fn project(self, w: Coord) -> Option<Coord> {
        self.camera
            .project_globe(meridian_map::Key(0, 0, 0), w.map(|v| (v * 512.) as f32))
            .map(|p| p.map(f64::from))
    }
    pub fn unproject(self, p: Coord) -> Option<Coord> {
        self.camera.world_at_globe(p[0], p[1])
    }
    pub fn scale(self) -> f64 {
        let v = self.camera;
        let lat = crate::world::frac_to_lat(v.virtual_y(v.y)).to_radians();
        std::f64::consts::TAU * v.radius() * v.curvature() * lat.cos()
    }
    pub fn transform(self) -> Transform {
        let c = self.camera;
        Transform::linear([c.x, c.y], [c.w as f64 * 0.5, c.h as f64 * 0.5], [self.scale(); 2])
    }
    pub fn bounds(self) -> BBox {
        // A curved field of view can cross either pole and the date line.
        let x = self.camera.x;
        BBox { min: [x - 0.5, -3.], max: [x + 0.5, 4.] }
    }
    fn edge(self, mut front: Coord, mut back: Coord) -> Coord {
        for _ in 0..15 {
            let mid = [front[0].midpoint(back[0]), front[1].midpoint(back[1])];
            if self.project(mid).is_some() { front = mid } else { back = mid }
        }
        self.project(front).unwrap()
    }
    fn pieces(self, path: &[Coord], closed: bool) -> Vec<Vec<Coord>> {
        let Some(&first) = path.first() else { return vec![] };
        let mut a = first;
        let mut previous = self.project(a);
        let mut part: Vec<_> = previous.into_iter().collect();
        let mut result = vec![];
        for &end in path.iter().skip(1).chain(closed.then_some(&first)) {
            let start = a;
            let dx = end[0] - start[0];
            let dx = dx - dx.round();
            let dy = end[1] - start[1];
            let count = ((dx.hypot(dy) * self.scale() / 16.).ceil() as usize).clamp(1, 128);
            for i in 1..=count {
                let t = i as f64 / count as f64;
                let b = [start[0] + dx * t, start[1] + dy * t];
                let next = self.project(b);
                match (previous, next) {
                    (Some(_), None) => {
                        part.push(self.edge(a, b));
                        result.push(std::mem::take(&mut part));
                    }
                    (None, Some(p)) => {
                        part.push(self.edge(b, a));
                        part.push(p);
                    }
                    (Some(_), Some(p)) => part.push(p),
                    _ => {}
                }
                previous = next;
                a = b;
            }
        }
        if !part.is_empty() {
            result.push(part)
        }
        result
    }
    pub fn line(self, path: &[Coord]) -> Vec<Vec<Coord>> {
        self.pieces(path, false)
    }
    pub fn ring(self, path: &[Coord]) -> Vec<Coord> {
        self.pieces(path, true).into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlay_stays_pinned_through_flattening() {
        for z in [2., 4.2, 5.7, 5.99] {
            let mut camera = meridian_map::Camera::new([151., -33.], z, 0, 15);
            camera.rotate(31., -68.);
            let s = Surface::new(camera);
            for p in [[640., 400.], [665., 412.], [606., 390.]] {
                let w = s.unproject(p).unwrap();
                let q = s.project(w).unwrap();
                assert!((p[0] - q[0]).hypot(p[1] - q[1]) < 0.005, "{p:?} {q:?}");
            }
        }
    }
    #[test]
    fn paths_stop_at_hidden_hemisphere() {
        let s = Surface::new(meridian_map::Camera::new([0., 0.], 2., 0, 15));
        assert_eq!(s.line(&[[0.5, 0.5], [0.9, 0.5], [0.5, 0.55]]).len(), 2);
        assert!(s.unproject([0., 0.]).is_none());
    }
}
