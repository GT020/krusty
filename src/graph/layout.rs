//! Hierarchical layered layout for the mesh graph.
//!
//! The layout runs bottom-up: every namespace is laid out as its own layered
//! subgraph, then namespace boxes are arranged with aggregated cross-namespace
//! traffic. Containers therefore always have final child dimensions before the
//! outer placement pass, which makes overlap checks straightforward.

use std::collections::{BTreeMap, BTreeSet};

use dagre::graph::{Graph, GraphOptions};
use dagre::{EdgeLabel, LayoutOptions, NodeLabel, RankDir, Ranker, layout};

use super::geometry::{Rect, Vec2};
use super::model::{ContainerKind, EdgeId, EdgeRoute, GraphSnapshot, NodeId, NodeRole};
use super::spatial::SpatialIndex;

const LEAF_WIDTH: f32 = 190.0;
const LEAF_HEIGHT: f32 = 68.0;
const NODE_SEP: f64 = 34.0;
const RANK_SEP: f64 = 104.0;
const NAMESPACE_PADDING_X: f32 = 26.0;
const NAMESPACE_PADDING_Y: f32 = 24.0;
const NAMESPACE_HEADER: f32 = 44.0;
const NAMESPACE_MIN_WIDTH: f32 = 250.0;
const NAMESPACE_MIN_HEIGHT: f32 = 130.0;
const OUTER_NODE_SEP: f64 = 74.0;
const OUTER_RANK_SEP: f64 = 132.0;
const CLUSTER_PADDING: f32 = 38.0;
const CLUSTER_HEADER: f32 = 46.0;
const FIT_MARGIN: f32 = 28.0;

#[derive(Clone, Debug, Default)]
pub struct NodeGeometry {
    pub rect: Rect,
    pub depth: u16,
    pub header_height: f32,
}

#[derive(Clone, Debug, Default)]
pub struct EdgeGeometry {
    pub route: EdgeRoute,
    pub label_pos: Vec2,
    pub bbox: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct LayoutSnapshot {
    pub bounds: Rect,
    pub nodes: Vec<NodeGeometry>,
    pub edges: Vec<EdgeGeometry>,
    pub spatial: SpatialIndex,
}

#[derive(Clone, Debug)]
struct NamespaceLayout {
    width: f32,
    height: f32,
    nodes: Vec<(NodeId, Rect)>,
}

#[derive(Clone, Copy, Debug)]
struct EdgePlan {
    edge: EdgeId,
    source: NodeId,
    target: NodeId,
    source_side: Side,
    target_side: Side,
    self_loop: bool,
    forward: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Side {
    Left,
    Right,
}

pub fn layout_graph(graph: &GraphSnapshot) -> LayoutSnapshot {
    let mut nodes = vec![NodeGeometry::default(); graph.nodes.len()];
    let root = graph.roots.first().copied();

    let mut namespace_ids = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(node.role, NodeRole::Container(ContainerKind::Namespace))
                && (root.is_none() || node.parent == root)
        })
        .map(|node| node.id)
        .collect::<Vec<_>>();
    namespace_ids.sort();

    let mut namespace_layouts = BTreeMap::new();
    for id in &namespace_ids {
        namespace_layouts.insert(*id, layout_namespace(graph, *id));
    }

    let namespace_edges = aggregate_namespace_edges(graph, &namespace_ids);
    let namespace_positions = if namespace_ids.len() > 1 && namespace_edges.is_empty() {
        grid_positions(
            &namespace_ids,
            &namespace_layouts,
            (OUTER_NODE_SEP as f32).max(74.0),
        )
    } else {
        let keys = namespace_ids
            .iter()
            .map(|id| id.0.to_string())
            .collect::<Vec<_>>();
        let sizes = namespace_ids
            .iter()
            .map(|id| {
                let layout = &namespace_layouts[id];
                (layout.width, layout.height)
            })
            .collect::<Vec<_>>();
        let edges = namespace_edges
            .iter()
            .map(|(source, target, weight)| (source.0.to_string(), target.0.to_string(), *weight))
            .collect::<Vec<_>>();
        layered_positions(
            &keys,
            &sizes,
            &edges,
            LayoutOptions {
                rankdir: RankDir::LR,
                nodesep: OUTER_NODE_SEP,
                ranksep: OUTER_RANK_SEP,
                edgesep: 24.0,
                ranker: Ranker::NetworkSimplex,
                ..LayoutOptions::default()
            },
        )
    };

    let mut boxes: BTreeMap<NodeId, Rect> = BTreeMap::new();
    for id in &namespace_ids {
        let layout = &namespace_layouts[id];
        let center = namespace_positions
            .get(&id.0.to_string())
            .copied()
            .unwrap_or_default();
        boxes.insert(*id, Rect::from_center(center, layout.width, layout.height));
    }

    if let Some(root_id) = root {
        let min_x = namespace_ids
            .iter()
            .filter_map(|id| boxes.get(id))
            .map(|rect| rect.x)
            .fold(f32::INFINITY, f32::min);
        let min_y = namespace_ids
            .iter()
            .filter_map(|id| boxes.get(id))
            .map(|rect| rect.y)
            .fold(f32::INFINITY, f32::min);
        let offset = Vec2::new(
            CLUSTER_PADDING - if min_x.is_finite() { min_x } else { 0.0 },
            CLUSTER_HEADER + CLUSTER_PADDING - if min_y.is_finite() { min_y } else { 0.0 },
        );
        if !namespace_ids.is_empty() {
            for rect in boxes.values_mut() {
                rect.x += offset.x;
                rect.y += offset.y;
            }
        }

        let mut cluster_rect = Rect::new(0.0, 0.0, NAMESPACE_MIN_WIDTH, NAMESPACE_MIN_HEIGHT);
        for rect in boxes.values() {
            cluster_rect = cluster_rect.union(rect);
        }
        cluster_rect = Rect::new(
            0.0,
            0.0,
            (cluster_rect.right() + CLUSTER_PADDING).max(NAMESPACE_MIN_WIDTH),
            (cluster_rect.bottom() + CLUSTER_PADDING).max(NAMESPACE_MIN_HEIGHT),
        );
        nodes[root_id.0 as usize] = NodeGeometry {
            rect: cluster_rect,
            depth: 0,
            header_height: CLUSTER_HEADER,
        };
    }

    for id in &namespace_ids {
        let layout = &namespace_layouts[id];
        let rect = boxes.get(id).copied().unwrap_or_default();
        nodes[id.0 as usize] = NodeGeometry {
            rect,
            depth: 1,
            header_height: NAMESPACE_HEADER,
        };
        for (child, relative) in &layout.nodes {
            nodes[child.0 as usize] = NodeGeometry {
                rect: Rect::new(
                    rect.x + relative.x,
                    rect.y + relative.y,
                    relative.width,
                    relative.height,
                ),
                depth: 2,
                header_height: 0.0,
            };
        }
    }

    // Nodes outside a namespace (for example future control-plane cards) stay
    // hidden until a builder explicitly assigns a container.
    for (index, node) in graph.nodes.iter().enumerate() {
        if node.parent.is_some() && nodes[index].rect.width == 0.0 {
            let parent_rect = node
                .parent
                .and_then(|parent| nodes.get(parent.0 as usize))
                .map(|geometry| geometry.rect)
                .unwrap_or_default();
            if parent_rect.width > 0.0 {
                nodes[index] = NodeGeometry {
                    rect: Rect::new(
                        parent_rect.x + NAMESPACE_PADDING_X,
                        parent_rect.y + NAMESPACE_HEADER + NAMESPACE_PADDING_Y,
                        LEAF_WIDTH,
                        LEAF_HEIGHT,
                    ),
                    depth: 2,
                    header_height: 0.0,
                };
            }
        }
    }

    let bounds = graph
        .roots
        .first()
        .and_then(|id| nodes.get(id.0 as usize))
        .map(|geometry| geometry.rect)
        .filter(|rect| rect.width > 0.0)
        .unwrap_or_else(|| {
            let mut rect = Rect::new(0.0, 0.0, 1.0, 1.0);
            for geometry in &nodes {
                if geometry.rect.width > 0.0 {
                    rect = rect.union(&geometry.rect);
                }
            }
            rect.expand(FIT_MARGIN)
        });

    let edges = route_edges(graph, &nodes);
    let spatial = SpatialIndex::build(
        &nodes
            .iter()
            .enumerate()
            .filter(|(_, geometry)| geometry.rect.width > 0.0)
            .map(|(index, geometry)| (NodeId(index as u32), geometry.rect))
            .collect::<Vec<_>>(),
        256.0,
    );

    LayoutSnapshot {
        bounds,
        nodes,
        edges,
        spatial,
    }
}

fn layout_namespace(graph: &GraphSnapshot, namespace: NodeId) -> NamespaceLayout {
    let node = graph.node(namespace);
    let children = node
        .map(|node| node.children.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|id| {
            graph
                .node(*id)
                .is_some_and(|child| !child.role.is_container())
        })
        .collect::<Vec<_>>();

    if children.is_empty() {
        return NamespaceLayout {
            width: NAMESPACE_MIN_WIDTH,
            height: NAMESPACE_MIN_HEIGHT,
            nodes: Vec::new(),
        };
    }

    let child_set = children.iter().copied().collect::<BTreeSet<_>>();
    let mut keys = children
        .iter()
        .map(|id| id.0.to_string())
        .collect::<Vec<_>>();
    let mut sizes = children
        .iter()
        .map(|_| (LEAF_WIDTH, LEAF_HEIGHT))
        .collect::<Vec<_>>();
    let mut edges = Vec::new();

    let mut has_inbound = false;
    let mut has_outbound = false;
    for (index, edge) in graph.edges.iter().enumerate() {
        let source_inside = child_set.contains(&edge.source);
        let target_inside = child_set.contains(&edge.target);
        let weight = edge.weight().max(1.0);
        match (source_inside, target_inside) {
            (true, true) => {
                edges.push((edge.source.0.to_string(), edge.target.0.to_string(), weight))
            }
            (false, true) => {
                has_inbound = true;
                let _ = index;
            }
            (true, false) => {
                has_outbound = true;
            }
            (false, false) => {}
        }
    }
    if has_inbound {
        keys.push("__external_in".to_string());
        sizes.push((1.0, 1.0));
        for child in &children {
            if graph
                .edges
                .iter()
                .any(|edge| edge.target == *child && !child_set.contains(&edge.source))
            {
                edges.push(("__external_in".to_string(), child.0.to_string(), 1.0));
            }
        }
    }
    if has_outbound {
        keys.push("__external_out".to_string());
        sizes.push((1.0, 1.0));
        for child in &children {
            if graph
                .edges
                .iter()
                .any(|edge| edge.source == *child && !child_set.contains(&edge.target))
            {
                edges.push((child.0.to_string(), "__external_out".to_string(), 1.0));
            }
        }
    }

    let positions = layered_positions(
        &keys,
        &sizes,
        &edges,
        LayoutOptions {
            rankdir: RankDir::LR,
            nodesep: NODE_SEP,
            ranksep: RANK_SEP,
            edgesep: 20.0,
            ranker: Ranker::NetworkSimplex,
            ..LayoutOptions::default()
        },
    );

    let mut rects = Vec::new();
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for child in &children {
        let center = positions
            .get(&child.0.to_string())
            .copied()
            .unwrap_or_default();
        let rect = Rect::from_center(center, LEAF_WIDTH, LEAF_HEIGHT);
        min_x = min_x.min(rect.x);
        min_y = min_y.min(rect.y);
        max_x = max_x.max(rect.right());
        max_y = max_y.max(rect.bottom());
        rects.push((*child, rect));
    }
    if !min_x.is_finite() {
        min_x = 0.0;
        min_y = 0.0;
        max_x = LEAF_WIDTH;
        max_y = LEAF_HEIGHT;
    }
    let content_width = (max_x - min_x).max(LEAF_WIDTH);
    let content_height = (max_y - min_y).max(LEAF_HEIGHT);
    let width = (content_width + NAMESPACE_PADDING_X * 2.0).max(NAMESPACE_MIN_WIDTH);
    let height =
        (content_height + NAMESPACE_HEADER + NAMESPACE_PADDING_Y * 2.0).max(NAMESPACE_MIN_HEIGHT);
    let extra_x = (width - content_width - NAMESPACE_PADDING_X * 2.0).max(0.0);
    let offset_x = NAMESPACE_PADDING_X + extra_x / 2.0 - min_x;
    let offset_y = NAMESPACE_HEADER + NAMESPACE_PADDING_Y - min_y;

    NamespaceLayout {
        width,
        height,
        nodes: rects
            .into_iter()
            .map(|(id, rect)| {
                (
                    id,
                    Rect::new(
                        rect.x + offset_x,
                        rect.y + offset_y,
                        rect.width,
                        rect.height,
                    ),
                )
            })
            .collect(),
    }
}

fn aggregate_namespace_edges(
    graph: &GraphSnapshot,
    namespace_ids: &[NodeId],
) -> Vec<(NodeId, NodeId, f64)> {
    let valid = namespace_ids.iter().copied().collect::<BTreeSet<_>>();
    let mut weights: BTreeMap<(NodeId, NodeId), f64> = BTreeMap::new();
    for edge in &graph.edges {
        let Some(source_ns) = namespace_ancestor(graph, edge.source) else {
            continue;
        };
        let Some(target_ns) = namespace_ancestor(graph, edge.target) else {
            continue;
        };
        if source_ns == target_ns || !valid.contains(&source_ns) || !valid.contains(&target_ns) {
            continue;
        }
        *weights.entry((source_ns, target_ns)).or_default() += edge.weight().max(1.0);
    }
    weights
        .into_iter()
        .map(|((source, target), weight)| (source, target, weight))
        .collect()
}

fn route_edges(graph: &GraphSnapshot, nodes: &[NodeGeometry]) -> Vec<EdgeGeometry> {
    let plans = graph
        .edges
        .iter()
        .enumerate()
        .filter_map(|(index, edge)| {
            let source = nodes.get(edge.source.0 as usize)?.rect;
            let target = nodes.get(edge.target.0 as usize)?.rect;
            if source.width <= 0.0 || target.width <= 0.0 {
                return None;
            }
            let self_loop = edge.source == edge.target;
            let forward = target.center().x >= source.center().x;
            let (source_side, target_side) = if self_loop {
                (Side::Right, Side::Right)
            } else if forward {
                (Side::Right, Side::Left)
            } else {
                (Side::Left, Side::Right)
            };
            Some(EdgePlan {
                edge: EdgeId(index as u32),
                source: edge.source,
                target: edge.target,
                source_side,
                target_side,
                self_loop,
                forward,
            })
        })
        .collect::<Vec<_>>();

    let mut groups: BTreeMap<(NodeId, Side), Vec<(EdgeId, f32)>> = BTreeMap::new();
    for plan in &plans {
        if plan.self_loop {
            continue;
        }
        let source_rect = nodes[plan.source.0 as usize].rect;
        let target_rect = nodes[plan.target.0 as usize].rect;
        groups
            .entry((plan.source, plan.source_side))
            .or_default()
            .push((plan.edge, target_rect.center().y));
        groups
            .entry((plan.target, plan.target_side))
            .or_default()
            .push((plan.edge, source_rect.center().y));
    }
    let mut offsets: BTreeMap<(EdgeId, Side), f32> = BTreeMap::new();
    for ((node_id, side), mut entries) in groups {
        entries.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        let rect = nodes[node_id.0 as usize].rect;
        let usable = (rect.height - 20.0).max(8.0);
        let count = entries.len();
        for (index, (edge_id, _)) in entries.iter().enumerate() {
            let t = (index as f32 + 1.0) / (count as f32 + 1.0);
            offsets.insert((*edge_id, side), -usable / 2.0 + usable * t);
        }
    }

    let mut geometries = vec![EdgeGeometry::default(); graph.edges.len()];
    for plan in &plans {
        let source_rect = nodes[plan.source.0 as usize].rect;
        let target_rect = nodes[plan.target.0 as usize].rect;
        let edge = graph.edge(plan.edge).expect("edge exists");
        let route = if plan.self_loop {
            let center = source_rect.center();
            let start = Vec2::new(source_rect.right(), center.y - 12.0);
            let end = Vec2::new(source_rect.right(), center.y + 12.0);
            EdgeRoute::Cubic {
                start,
                control_a: Vec2::new(source_rect.right() + 76.0, center.y - 64.0),
                control_b: Vec2::new(source_rect.right() + 76.0, center.y + 64.0),
                end,
            }
        } else if plan.forward {
            let start = anchor(
                source_rect,
                plan.source_side,
                offsets
                    .get(&(plan.edge, plan.source_side))
                    .copied()
                    .unwrap_or(0.0),
            );
            let end = anchor(
                target_rect,
                plan.target_side,
                offsets
                    .get(&(plan.edge, plan.target_side))
                    .copied()
                    .unwrap_or(0.0),
            );
            let dx = (end.x - start.x).max(1.0);
            let control = (dx * 0.45).clamp(28.0, 170.0);
            EdgeRoute::Cubic {
                start,
                control_a: Vec2::new(start.x + control, start.y),
                control_b: Vec2::new(end.x - control, end.y),
                end,
            }
        } else {
            let start = anchor(
                source_rect,
                plan.source_side,
                offsets
                    .get(&(plan.edge, plan.source_side))
                    .copied()
                    .unwrap_or(0.0),
            );
            let end = anchor(
                target_rect,
                plan.target_side,
                offsets
                    .get(&(plan.edge, plan.target_side))
                    .copied()
                    .unwrap_or(0.0),
            );
            let corridor_y =
                source_rect.y.min(target_rect.y) - 48.0 - (plan.edge.0 % 5) as f32 * 9.0;
            EdgeRoute::Polyline {
                points: vec![
                    start,
                    Vec2::new(start.x - 30.0, start.y),
                    Vec2::new(start.x - 30.0, corridor_y),
                    Vec2::new(end.x + 30.0, corridor_y),
                    Vec2::new(end.x + 30.0, end.y),
                    end,
                ],
            }
        };
        let label_pos = if plan.self_loop {
            Vec2::new(source_rect.right() + 52.0, source_rect.center().y)
        } else {
            route.point_at(0.5)
        };
        let bbox = route.bbox().expand(3.0);
        let _ = edge;
        geometries[plan.edge.0 as usize] = EdgeGeometry {
            route,
            label_pos,
            bbox,
        };
    }
    geometries
}

fn anchor(rect: Rect, side: Side, offset: f32) -> Vec2 {
    match side {
        Side::Left => Vec2::new(rect.x, rect.center().y + offset),
        Side::Right => Vec2::new(rect.right(), rect.center().y + offset),
    }
}

fn namespace_ancestor(graph: &GraphSnapshot, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    for _ in 0..8 {
        let node = graph.node(current)?;
        if matches!(node.role, NodeRole::Container(ContainerKind::Namespace)) {
            return Some(current);
        }
        current = node.parent?;
    }
    None
}

fn layered_positions(
    keys: &[String],
    sizes: &[(f32, f32)],
    edges: &[(String, String, f64)],
    options: LayoutOptions,
) -> BTreeMap<String, Vec2> {
    let mut graph = Graph::<NodeLabel, EdgeLabel>::with_options(GraphOptions {
        directed: true,
        multigraph: false,
        compound: false,
    });
    for (index, key) in keys.iter().enumerate() {
        let (width, height) = sizes.get(index).copied().unwrap_or((1.0, 1.0));
        let label = NodeLabel {
            width: width.max(1.0) as f64,
            height: height.max(1.0) as f64,
            ..NodeLabel::default()
        };
        graph.set_node(key.clone(), Some(label));
    }
    for (source, target, weight) in edges {
        let label = EdgeLabel {
            weight: (weight.max(1.0).sqrt() * 10.0).round().clamp(1.0, 100.0) as i32,
            ..EdgeLabel::default()
        };
        graph.set_edge(source.clone(), target.clone(), Some(label), None);
    }
    layout(&mut graph, Some(options));
    keys.iter()
        .filter_map(|key| {
            let node = graph.node(key)?;
            Some((key.clone(), Vec2::new(node.x? as f32, node.y? as f32)))
        })
        .collect()
}

fn grid_positions(
    ids: &[NodeId],
    layouts: &BTreeMap<NodeId, NamespaceLayout>,
    gap: f32,
) -> BTreeMap<String, Vec2> {
    let columns = (ids.len() as f32).sqrt().ceil().max(1.0) as usize;
    let mut positions = BTreeMap::new();
    let mut column_widths = vec![0.0_f32; columns];
    let mut row_heights: Vec<f32> = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let column = index % columns;
        let row = index / columns;
        let layout = &layouts[id];
        column_widths[column] = column_widths[column].max(layout.width);
        if row_heights.len() <= row {
            row_heights.push(0.0);
        }
        row_heights[row] = row_heights[row].max(layout.height);
    }
    let mut x_offsets = vec![0.0_f32; columns];
    for index in 1..columns {
        x_offsets[index] = x_offsets[index - 1] + column_widths[index - 1] + gap;
    }
    let mut y_offsets = vec![0.0_f32; row_heights.len()];
    for index in 1..row_heights.len() {
        y_offsets[index] = y_offsets[index - 1] + row_heights[index - 1] + gap;
    }
    for (index, id) in ids.iter().enumerate() {
        let column = index % columns;
        let row = index / columns;
        let layout = &layouts[id];
        positions.insert(
            id.0.to_string(),
            Vec2::new(
                x_offsets[column] + layout.width / 2.0,
                y_offsets[row] + layout.height / 2.0,
            ),
        );
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::builder::mock_snapshot;
    use crate::graph::model::DetailLevel;

    fn assert_inside(child: Rect, parent: Rect) {
        assert!(
            child.x >= parent.x - 0.01
                && child.y >= parent.y - 0.01
                && child.right() <= parent.right() + 0.01
                && child.bottom() <= parent.bottom() + 0.01,
            "child {child:?} is outside parent {parent:?}"
        );
    }

    #[test]
    fn lays_out_mock_graph_without_overlaps() {
        let graph = mock_snapshot(DetailLevel::Workload);
        let layout = layout_graph(&graph);
        assert_eq!(layout.nodes.len(), graph.nodes.len());
        assert_eq!(layout.edges.len(), graph.edges.len());
        assert!(layout.bounds.width > 0.0 && layout.bounds.height > 0.0);

        for node in &graph.nodes {
            let geometry = &layout.nodes[node.id.0 as usize];
            if let Some(parent) = node.parent {
                let parent_geometry = &layout.nodes[parent.0 as usize];
                assert_inside(geometry.rect, parent_geometry.rect);
            }
        }

        let namespace_ids = graph
            .nodes
            .iter()
            .filter(|node| matches!(node.role, NodeRole::Container(ContainerKind::Namespace)))
            .map(|node| node.id)
            .collect::<Vec<_>>();
        for (index, left) in namespace_ids.iter().enumerate() {
            for right in namespace_ids.iter().skip(index + 1) {
                assert!(
                    !layout.nodes[left.0 as usize]
                        .rect
                        .intersects(&layout.nodes[right.0 as usize].rect),
                    "namespace boxes overlap"
                );
            }
        }

        for node in &graph.nodes {
            if !matches!(node.role, NodeRole::Container(ContainerKind::Namespace)) {
                continue;
            }
            for (index, left) in node.children.iter().enumerate() {
                for right in node.children.iter().skip(index + 1) {
                    assert!(
                        !layout.nodes[left.0 as usize]
                            .rect
                            .intersects(&layout.nodes[right.0 as usize].rect),
                        "leaf nodes overlap inside namespace {}",
                        node.label
                    );
                }
            }
        }

        for geometry in &layout.edges {
            assert!(geometry.bbox.width > 0.0);
            assert!(geometry.bbox.height > 0.0);
        }
    }

    #[test]
    fn layouts_are_deterministic_for_telemetry_only_changes() {
        let graph = mock_snapshot(DetailLevel::Workload);
        let first = layout_graph(&graph);
        let second = layout_graph(&graph);
        for (left, right) in first.nodes.iter().zip(second.nodes.iter()) {
            assert_eq!(left.rect, right.rect);
        }
    }

    #[test]
    fn namespace_and_service_levels_lay_out() {
        for level in [
            DetailLevel::Namespace,
            DetailLevel::App,
            DetailLevel::Service,
        ] {
            let graph = mock_snapshot(level);
            let layout = layout_graph(&graph);
            assert_eq!(layout.nodes.len(), graph.nodes.len(), "level {level:?}");
            assert!(layout.bounds.width > 0.0, "level {level:?}");
        }
    }
}
