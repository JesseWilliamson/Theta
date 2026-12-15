//! Indexed catalogue for following foreign keys without scanning or querying the database on each click.

use crate::model::{Graph, database_graph};
use std::collections::{HashMap, HashSet, VecDeque};
use theta_core::Catalog;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Schema(String),
    Focus { schema: String, table: String, depth: u8 },
}

pub const MAX_DEPTH: u8 = 5;

pub struct Navigator {
    back: Vec<Place>,
    current: Place,
    forward: Vec<Place>,
}

impl Navigator {
    pub fn new(current: Place) -> Self {
        Self { back: Vec::new(), current, forward: Vec::new() }
    }
    pub fn current(&self) -> &Place {
        &self.current
    }
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
    pub fn visit(&mut self, place: Place) -> bool {
        if self.current == place {
            return false;
        }
        self.forward.clear();
        self.back.push(std::mem::replace(&mut self.current, place));
        if self.back.len() > 64 {
            self.back.remove(0);
        }
        true
    }
    pub fn back(&mut self) -> bool {
        let Some(place) = self.back.pop() else { return false };
        self.forward.push(std::mem::replace(&mut self.current, place));
        true
    }
    pub fn forward(&mut self) -> bool {
        let Some(place) = self.forward.pop() else { return false };
        self.back.push(std::mem::replace(&mut self.current, place));
        true
    }
}

pub struct Catalogue {
    graph: Graph,
    schemas: HashMap<String, Vec<usize>>,
    names: HashMap<(String, String), usize>,
    incident: Vec<Vec<usize>>,
}

impl Catalogue {
    pub fn new(catalogue: &Catalog) -> Self {
        let graph = database_graph(catalogue);
        let mut schemas: HashMap<String, Vec<usize>> = HashMap::new();
        let mut names = HashMap::new();
        let mut incident = vec![Vec::new(); graph.nodes.len()];
        for (i, n) in graph.nodes.iter().enumerate() {
            schemas.entry(n.schema.to_ascii_lowercase()).or_default().push(i);
            names.entry((n.schema.clone(), n.name.clone())).or_insert(i);
        }
        for (i, e) in graph.edges.iter().enumerate() {
            incident[e.from].push(i);
            if e.to != e.from {
                incident[e.to].push(i);
            }
        }
        Self { graph, schemas, names, incident }
    }

    /// Follow both directions to find a neighbourhood. The included edges still have
    /// their original direction, key columns, nullability, and uniqueness.
    pub fn project(&self, place: &Place) -> Graph {
        let mut members = match place {
            Place::Schema(schema) => {
                self.schemas.get(&schema.to_ascii_lowercase()).cloned().unwrap_or_default()
            }
            Place::Focus { schema, table, depth } => {
                let Some(start) = self
                    .names
                    .get(&(schema.clone(), table.clone()))
                    .copied()
                    .or_else(|| self.graph.node_index(schema, table))
                else {
                    return Graph::default();
                };
                let mut visited = HashSet::from([start]);
                let mut queue = VecDeque::from([(start, 0)]);
                while let Some((n, distance)) = queue.pop_front() {
                    if distance == (*depth).min(MAX_DEPTH) {
                        continue;
                    }
                    for &i in &self.incident[n] {
                        let e = &self.graph.edges[i];
                        let next = if n == e.from { e.to } else { e.from };
                        if visited.insert(next) {
                            queue.push_back((next, distance + 1));
                        }
                    }
                }
                visited.into_iter().collect()
            }
        };
        members.sort_unstable();
        let local: HashMap<usize, usize> = members.iter().enumerate().map(|(i, &n)| (n, i)).collect();
        let mut edges = Vec::new();
        let mut outside = 0;
        for &n in &members {
            for &i in &self.incident[n] {
                let e = &self.graph.edges[i];
                if e.from != n {
                    continue;
                }
                if let Some(&to) = local.get(&e.to) {
                    let mut edge = e.clone();
                    edge.from = local[&n];
                    edge.to = to;
                    edges.push(edge);
                } else {
                    outside += 1;
                }
            }
        }
        let nodes: Vec<_> = members.iter().map(|&n| self.graph.nodes[n].clone()).collect();
        let multi_schema = nodes.windows(2).any(|w| w[0].schema != w[1].schema);
        let mut notes = Vec::new();
        if outside > 0 {
            notes.push(format!(
                "{outside} outgoing FK{} outside this view",
                if outside == 1 { "" } else { "s" }
            ));
        }
        Graph { nodes, edges, multi_schema, notes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use theta_core::{ForeignKey, Schema, Table};

    fn node(name: &str, references: &[(&str, &str)]) -> Table {
        Table {
            name: name.into(),
            foreign_keys: references
                .iter()
                .map(|&(schema, table)| ForeignKey {
                    name: format!("{table}_fk"),
                    referenced_schema: Some(schema.into()),
                    referenced_table: table.into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn depth_follows_incoming_outgoing_and_cross_schema_edges_without_changing_direction() {
        let cat = Catalog {
            schemas: vec![
                Schema {
                    name: "sales".into(),
                    tables: vec![
                        node("customer", &[]),
                        node("invoice", &[("sales", "customer")]),
                        node("line", &[("sales", "invoice"), ("inventory", "sku")]),
                        node("disconnected", &[]),
                    ],
                    ..Default::default()
                },
                Schema { name: "inventory".into(), tables: vec![node("sku", &[])], ..Default::default() },
            ],
            ..Default::default()
        };
        let index = Catalogue::new(&cat);
        let focus = |depth| Place::Focus { schema: "sales".into(), table: "invoice".into(), depth };
        assert_eq!(index.project(&focus(0)).nodes.len(), 1);
        assert_eq!(index.project(&focus(1)).nodes.len(), 3);
        let with_sku = index.project(&focus(2));
        assert_eq!(with_sku.nodes.len(), 4);
        assert!(with_sku.multi_schema);
        assert!(
            with_sku
                .edges
                .iter()
                .any(|e| with_sku.nodes[e.from].name == "line" && with_sku.nodes[e.to].name == "sku")
        );
        assert_eq!(index.project(&Place::Schema("sales".into())).edges.len(), 2);
    }

    #[test]
    fn history_restores_depth_and_truncates_forward_when_following_a_new_table() {
        let overview = Place::Schema("main".into());
        let focus = |table: &str, depth| Place::Focus { schema: "main".into(), table: table.into(), depth };
        let mut trail = Navigator::new(overview.clone());
        assert!(trail.visit(focus("orders", 1)));
        assert!(trail.visit(focus("orders", 2)));
        assert!(trail.back());
        assert_eq!(trail.current(), &focus("orders", 1));
        assert!(trail.back());
        assert_eq!(trail.current(), &overview);
        assert!(trail.forward());
        assert_eq!(trail.current(), &focus("orders", 1));
        assert!(trail.visit(focus("customers", 1)));
        assert!(!trail.can_forward());
    }
}
