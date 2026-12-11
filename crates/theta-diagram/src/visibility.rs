//! A bounding-box tree built when layout changes, not during pan/zoom.
//! Layout indices are returned in paint order, including edges that cross the
//! viewport even when neither of their endpoints is visible.

use crate::Layout;

#[derive(Clone, Copy, Debug)]
pub struct Rect(pub f32, pub f32, pub f32, pub f32);

impl Rect {
    fn intersects(self, rhs: Self) -> bool {
        self.0 <= rhs.2 && self.2 >= rhs.0 && self.1 <= rhs.3 && self.3 >= rhs.1
    }

    fn union(self, rhs: Self) -> Self {
        Self(self.0.min(rhs.0), self.1.min(rhs.1), self.2.max(rhs.2), self.3.max(rhs.3))
    }

    fn centre(self, x: bool) -> f32 {
        if x { self.0 + self.2 } else { self.1 + self.3 }
    }
}

#[derive(Clone, Copy)]
struct Entry(usize, Rect);

enum Tree {
    Leaf(Rect, Vec<Entry>),
    Split(Rect, Box<Tree>, Box<Tree>),
}

impl Tree {
    fn build(items: &mut [Entry]) -> Option<Self> {
        let rect = items.iter().map(|x| x.1).reduce(Rect::union)?;
        if items.len() <= 8 {
            return Some(Self::Leaf(rect, items.to_vec()));
        }
        let x = rect.2 - rect.0 > rect.3 - rect.1;
        let mid = items.len() / 2;
        items.select_nth_unstable_by(mid, |a, b| a.1.centre(x).total_cmp(&b.1.centre(x)));
        let (left, right) = items.split_at_mut(mid);
        Some(Self::Split(rect, Box::new(Self::build(left)?), Box::new(Self::build(right)?)))
    }

    fn query(&self, rect: Rect, out: &mut Vec<usize>) {
        match self {
            Self::Leaf(bounds, items) if bounds.intersects(rect) => {
                out.extend(items.iter().filter_map(|&Entry(i, b)| rect.intersects(b).then_some(i)));
            }
            Self::Split(bounds, left, right) if bounds.intersects(rect) => {
                left.query(rect, out);
                right.query(rect, out);
            }
            _ => {}
        }
    }
}

pub struct Visibility {
    boxes: Option<Tree>,
    edges: Option<Tree>,
}

impl Visibility {
    pub fn new(layout: &Layout) -> Self {
        let mut boxes: Vec<_> = layout
            .boxes
            .iter()
            .enumerate()
            .map(|(i, b)| Entry(i, Rect(b.x, b.y, b.right(), b.bottom())))
            .collect();
        let mut edges: Vec<_> = layout
            .edges
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let mut bounds = e.points.iter().map(|&(x, y)| Rect(x, y, x, y)).reduce(Rect::union)?;
                for br in [&e.start_bracket, &e.end_bracket].into_iter().flatten() {
                    let (y0, y1) = br.y_range();
                    bounds = bounds.union(Rect(br.x_edge.min(br.x_out), y0, br.x_edge.max(br.x_out), y1));
                }
                // Beyond the path itself, foreign-key end marks extend into the surrounding space.
                Some(Entry(i, Rect(bounds.0 - 20., bounds.1 - 20., bounds.2 + 20., bounds.3 + 20.)))
            })
            .collect();
        Self { boxes: Tree::build(&mut boxes), edges: Tree::build(&mut edges) }
    }

    fn query(tree: &Option<Tree>, rect: Rect) -> Vec<usize> {
        let mut hits = Vec::new();
        if let Some(tree) = tree {
            tree.query(rect, &mut hits);
        }
        hits.sort_unstable();
        hits
    }

    pub fn boxes(&self, rect: Rect) -> Vec<usize> {
        Self::query(&self.boxes, rect)
    }

    pub fn edges(&self, rect: Rect) -> Vec<usize> {
        Self::query(&self.edges, rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BoxLayout, EdgeLayout};

    #[test]
    fn sparse_view_queries_only_the_visible_boxes_but_keeps_edges_crossing_the_screen() {
        let boxes = (0..10_000)
            .map(|node| BoxLayout {
                node,
                x: node as f32 * 200.,
                y: 0.,
                w: 120.,
                h: 100.,
                rows: vec![],
                hidden: 0,
            })
            .collect();
        let edges = vec![EdgeLayout {
            edge: 0,
            points: vec![(0., 50.), (2_000_000., 50.)],
            owner_at_start: true,
            start_bracket: None,
            end_bracket: None,
        }];
        let visibility = Visibility::new(&Layout { boxes, edges, ..Layout::default() });
        let screen = Rect(400., 0., 900., 100.);
        assert_eq!(visibility.boxes(screen), vec![2, 3, 4]);
        assert_eq!(visibility.edges(screen), vec![0]);
        assert!(visibility.edges(Rect(400., 1000., 900., 1100.)).is_empty());
    }
}
