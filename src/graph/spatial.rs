//! World-space spatial index and graph hit-testing.

use std::collections::BTreeMap;

use super::geometry::{Rect, Vec2};
use super::layout::LayoutSnapshot;
use super::model::{DetailLevel, EdgeId, GraphSnapshot, NodeId, NodeRole};

#[derive(Clone, Debug, Default)]
pub struct SpatialIndex {
    cell_size: f32,
    cells: BTreeMap<(i32, i32), Vec<NodeId>>,
}

impl SpatialIndex {
    pub fn build(nodes: &[(NodeId, Rect)], cell_size: f32) -> Self {
        let cell_size = cell_size.max(32.0);
        let mut cells: BTreeMap<(i32, i32), Vec<NodeId>> = BTreeMap::new();
        for (id, rect) in nodes {
            let min_x = (rect.x / cell_size).floor() as i32;
            let max_x = (rect.right() / cell_size).floor() as i32;
            let min_y = (rect.y / cell_size).floor() as i32;
            let max_y = (rect.bottom() / cell_size).floor() as i32;
            for x in min_x..=max_x {
                for y in min_y..=max_y {
                    let cell = cells.entry((x, y)).or_default();
                    if !cell.contains(id) {
                        cell.push(*id);
                    }
                }
            }
        }
        Self { cell_size, cells }
    }

    pub fn query(&self, area: Rect) -> Vec<NodeId> {
        let mut result = Vec::new();
        let min_x = (area.x / self.cell_size).floor() as i32;
        let max_x = (area.right() / self.cell_size).floor() as i32;
        let min_y = (area.y / self.cell_size).floor() as i32;
        let max_y = (area.bottom() / self.cell_size).floor() as i32;
        for x in min_x..=max_x {
            for y in min_y..=max_y {
                if let Some(cell) = self.cells.get(&(x, y)) {
                    for id in cell {
                        if !result.contains(id) {
                            result.push(*id);
                        }
                    }
                }
            }
        }
        result
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HitTarget {
    Node(NodeId),
    Edge(EdgeId),
}

pub fn hit_test(
    graph: &GraphSnapshot,
    layout: &LayoutSnapshot,
    point: Vec2,
    zoom: f32,
) -> Option<HitTarget> {
    let edge_threshold = 6.0 / zoom.max(0.01);

    // Leaves win over containers, so a click inside a namespace selects the
    // concrete workload/service under the pointer.
    let mut leaves = Vec::new();
    for (index, geometry) in layout.nodes.iter().enumerate() {
        let id = NodeId(index as u32);
        let Some(node) = graph.node(id) else {
            continue;
        };
        if node.role.is_container() {
            continue;
        }
        if geometry.rect.contains(point) {
            leaves.push(id);
        }
    }
    leaves.sort_by_key(|id| {
        let rect = layout.nodes[id.0 as usize].rect;
        (rect.width * rect.height) as i64
    });
    if let Some(id) = leaves.first() {
        return Some(HitTarget::Node(*id));
    }

    let mut containers = Vec::new();
    for (index, geometry) in layout.nodes.iter().enumerate() {
        let id = NodeId(index as u32);
        let Some(node) = graph.node(id) else {
            continue;
        };
        if !node.role.is_container() {
            continue;
        }
        if graph.query.detail_level == DetailLevel::Namespace
            && matches!(
                node.role,
                NodeRole::Container(super::model::ContainerKind::Namespace)
            )
        {
            if geometry.rect.contains(point) {
                containers.push(id);
            }
            continue;
        }
        let header = Rect::new(
            geometry.rect.x,
            geometry.rect.y,
            geometry.rect.width,
            geometry.header_height.max(1.0),
        );
        if header.contains(point) {
            containers.push(id);
        }
    }
    containers.sort_by_key(|id| {
        let rect = layout.nodes[id.0 as usize].rect;
        (rect.width * rect.height) as i64
    });
    if let Some(id) = containers.first().copied() {
        return Some(HitTarget::Node(id));
    }

    let mut best_edge: Option<(EdgeId, f32)> = None;
    for (index, geometry) in layout.edges.iter().enumerate() {
        let distance = distance_to_route(&geometry.route, point);
        if distance <= edge_threshold && best_edge.is_none_or(|(_, best)| distance < best) {
            best_edge = Some((EdgeId(index as u32), distance));
        }
    }
    best_edge.map(|(id, _)| HitTarget::Edge(id))
}

pub fn distance_to_route(route: &super::model::EdgeRoute, point: Vec2) -> f32 {
    let samples = route.sample(28);
    let mut best = f32::INFINITY;
    for pair in samples.windows(2) {
        best = best.min(distance_to_segment(point, pair[0], pair[1]));
    }
    best
}

fn distance_to_segment(point: Vec2, start: Vec2, end: Vec2) -> f32 {
    let segment = end.sub(start);
    let length_squared = segment.x * segment.x + segment.y * segment.y;
    if length_squared <= f32::EPSILON {
        return point.distance(start);
    }
    let t = ((point.x - start.x) * segment.x + (point.y - start.y) * segment.y) / length_squared;
    let t = t.clamp(0.0, 1.0);
    let closest = Vec2::new(start.x + segment.x * t, start.y + segment.y * t);
    point.distance(closest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::builder::mock_snapshot;
    use crate::graph::layout::layout_graph;
    use crate::graph::model::DetailLevel;

    #[test]
    fn hit_tests_nodes_and_edges_in_world_space() {
        let graph = mock_snapshot(DetailLevel::Workload);
        let layout = layout_graph(&graph);
        let node = graph
            .nodes
            .iter()
            .find(|node| node.label == "reviews-v1")
            .expect("review workload");
        let rect = layout.nodes[node.id.0 as usize].rect;
        assert_eq!(
            hit_test(&graph, &layout, rect.center(), 1.0),
            Some(HitTarget::Node(node.id))
        );

        let edge = graph
            .edges
            .iter()
            .find(|edge| edge.source != edge.target)
            .expect("edge");
        let geometry = &layout.edges[edge.id.0 as usize];
        let point = geometry.route.point_at(0.5);
        assert_eq!(
            hit_test(&graph, &layout, point, 1.0),
            Some(HitTarget::Edge(edge.id))
        );
        assert_eq!(
            hit_test(&graph, &layout, Vec2::new(-500.0, -500.0), 1.0),
            None
        );
    }

    #[test]
    fn spatial_index_returns_candidates_for_visible_rect() {
        let graph = mock_snapshot(DetailLevel::Workload);
        let layout = layout_graph(&graph);
        let candidates = layout.spatial.query(layout.bounds.expand(10.0));
        assert!(!candidates.is_empty());
        for id in candidates {
            assert!(graph.node(id).is_some());
        }
    }
}
