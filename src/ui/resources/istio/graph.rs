//! GPUI canvas painter for the hierarchical mesh topology.

use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    App, BorderStyle, Bounds, ContentMask, Font, FontWeight, Hsla, PathBuilder, Pixels, Point,
    TextAlign, TextRun, Window, point, px,
};

use crate::graph::{
    Badge, ContainerKind, EdgeGeometry, EdgeRoute, GraphEdge, GraphNode, GraphSnapshot, HitTarget,
    LayoutSnapshot, MtlsStatus, NodeId, NodeRole, Protocol, Rect, Vec2, Viewport,
};

#[derive(Clone)]
pub struct PaintState {
    pub graph: Arc<GraphSnapshot>,
    pub layout: Arc<LayoutSnapshot>,
    pub viewport: Viewport,
    pub selected: Option<HitTarget>,
    pub hovered: Option<HitTarget>,
    pub dragging: bool,
}

pub fn paint_scene(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App, state: &PaintState) {
    window.set_window_cursor_style(if state.dragging {
        gpui_kit::CursorStyle::ClosedHand
    } else if state.hovered.is_some() {
        gpui_kit::CursorStyle::PointingHand
    } else {
        gpui_kit::CursorStyle::OpenHand
    });
    let palette = Palette::from(cx);
    let viewport_size = Vec2::new(bounds.size.width.as_f32(), bounds.size.height.as_f32());
    let visible = state.viewport.visible_world_rect(viewport_size, 120.0);
    let visible_nodes = state.layout.spatial.query(visible);
    let visible_set = visible_nodes
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let max_rate = state
        .graph
        .edges
        .iter()
        .map(GraphEdge::weight)
        .fold(0.0_f64, f64::max)
        .max(0.0001);
    let selected_node = match state.selected {
        Some(HitTarget::Node(id)) => Some(id),
        _ => None,
    };
    let selected_edge = match state.selected {
        Some(HitTarget::Edge(id)) => Some(id),
        _ => None,
    };

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // Container bodies first so edges and nodes sit on top.
        let mut containers = visible_nodes
            .iter()
            .copied()
            .filter(|id| {
                state
                    .graph
                    .node(*id)
                    .is_some_and(|node| node.role.is_container())
            })
            .collect::<Vec<_>>();
        containers.sort_by_key(|id| state.layout.nodes[id.0 as usize].depth);
        for id in &containers {
            paint_container_body(bounds, window, cx, state, *id, &palette);
        }

        let mut edge_order = (0..state.graph.edges.len())
            .filter(|index| {
                state
                    .layout
                    .edges
                    .get(*index)
                    .is_some_and(|edge| edge.bbox.intersects(&visible))
            })
            .collect::<Vec<_>>();
        edge_order.sort_by(|a, b| {
            state.graph.edges[*a]
                .weight()
                .total_cmp(&state.graph.edges[*b].weight())
        });
        for index in &edge_order {
            let edge = &state.graph.edges[*index];
            let geometry = &state.layout.edges[*index];
            let selected = selected_edge == Some(edge.id);
            let incident = selected_node.is_none_or(|node| {
                edge.source == node || edge.target == node
            }) && selected_edge.is_none_or(|id| id == edge.id);
            let hovered = matches!(state.hovered, Some(HitTarget::Edge(id)) if id == edge.id)
                || matches!(state.hovered, Some(HitTarget::Node(id)) if edge.source == id || edge.target == id);
            paint_edge(
                bounds, window, cx, edge, geometry, &palette, state.viewport, max_rate, selected,
                incident, hovered,
            );
        }

        // Container headers after edges so they stay legible.
        for id in &containers {
            paint_container_header(bounds, window, cx, state, *id, &palette);
        }

        for id in visible_set.iter().copied() {
            let Some(node) = state.graph.node(id) else {
                continue;
            };
            if node.role.is_container() {
                continue;
            }
            let selected = selected_node == Some(id);
            let hovered = matches!(state.hovered, Some(HitTarget::Node(hit)) if hit == id);
            paint_node(bounds, window, cx, node, state, &palette, selected, hovered);
        }

        let show_labels = state.viewport.zoom >= 0.58 || selected_edge.is_some();
        if show_labels {
            let mut labels = edge_order
                .iter()
                .copied()
                .filter(|index| {
                    let edge = &state.graph.edges[*index];
                    let selected = selected_edge == Some(edge.id);
                    let incident = selected_node.is_none_or(|node| {
                        edge.source == node || edge.target == node
                    });
                    selected || incident || edge_order.len() <= 36
                })
                .collect::<Vec<_>>();
            labels.sort_by(|a, b| {
                state.graph.edges[*b]
                    .weight()
                    .total_cmp(&state.graph.edges[*a].weight())
            });
            for index in labels.into_iter().take(64) {
                let edge = &state.graph.edges[index];
                let geometry = &state.layout.edges[index];
                paint_edge_label(
                    bounds,
                    window,
                    cx,
                    edge,
                    geometry,
                    &palette,
                    state.viewport,
                    selected_edge == Some(edge.id),
                );
            }
        }
    });
}

fn paint_container_body(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    _cx: &mut App,
    state: &PaintState,
    id: NodeId,
    palette: &Palette,
) {
    let Some(node) = state.graph.node(id) else {
        return;
    };
    let geometry = &state.layout.nodes[id.0 as usize];
    let rect = screen_rect(bounds, geometry.rect, state.viewport);
    if rect.size.width <= px(1.0) || rect.size.height <= px(1.0) {
        return;
    }
    let container_kind = match node.role {
        NodeRole::Container(kind) => kind,
        _ => return,
    };
    let (fill, border) = match container_kind {
        ContainerKind::Cluster => (palette.cluster_fill, palette.cluster_border),
        ContainerKind::Namespace => (palette.namespace_fill, palette.namespace_border),
        ContainerKind::AppGroup => (palette.app_fill, palette.namespace_border),
    };
    window.paint_quad(gpui_kit::quad(
        rect,
        px(8.0),
        fill,
        px(1.0),
        border,
        BorderStyle::default(),
    ));
}

fn paint_container_header(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
    state: &PaintState,
    id: NodeId,
    palette: &Palette,
) {
    let Some(node) = state.graph.node(id) else {
        return;
    };
    let geometry = &state.layout.nodes[id.0 as usize];
    let rect = screen_rect(bounds, geometry.rect, state.viewport);
    if rect.size.width <= px(20.0) || geometry.header_height <= 0.0 {
        return;
    }
    let header_height = px((geometry.header_height * state.viewport.zoom).max(22.0));
    let header = Bounds::from_corners(
        rect.origin,
        point(rect.right(), rect.origin.y + header_height),
    );
    let fill = match node.role {
        NodeRole::Container(ContainerKind::Cluster) => palette.cluster_header,
        _ => palette.namespace_header,
    };
    window.paint_quad(gpui_kit::quad(
        header,
        px(8.0),
        fill,
        px(0.0),
        palette.namespace_border,
        BorderStyle::default(),
    ));
    let zoom = state.viewport.zoom.max(0.001);
    let text_size = (12.0 * zoom).clamp(6.0, 32.0);
    let origin = screen_point(
        bounds,
        Vec2::new(
            geometry.rect.x + 12.0 / zoom,
            geometry.rect.y + geometry.header_height * 0.5 - (text_size * 0.6) / zoom,
        ),
        state.viewport,
    );
    draw_text(
        window,
        cx,
        &node.label,
        origin,
        text_size,
        palette.text,
        FontWeight::SEMIBOLD,
    );
    let mut x = origin.x + px((node.label.chars().count() as f32 * text_size * 0.58).min(240.0));
    for badge in &node.badges {
        if let Some((label, color)) = badge_text(badge, palette) {
            let badge_font = (9.0 * state.viewport.zoom).clamp(5.0, 20.0);
            let badge_rect = Bounds::from_corners(
                point(x, origin.y - px(1.0)),
                point(
                    x + px((label.len() as f32 * badge_font * 0.6 + 10.0).max(22.0)),
                    origin.y + px((badge_font * 1.55).max(12.0)),
                ),
            );
            window.paint_quad(gpui_kit::quad(
                badge_rect,
                px(4.0),
                color.opacity(0.18),
                px(1.0),
                color.opacity(0.55),
                BorderStyle::default(),
            ));
            draw_text(
                window,
                cx,
                &label,
                point(x + px(4.0), origin.y + px(1.0)),
                badge_font,
                color,
                FontWeight::MEDIUM,
            );
            x += badge_rect.size.width + px(4.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_edge(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    _cx: &mut App,
    edge: &GraphEdge,
    geometry: &EdgeGeometry,
    palette: &Palette,
    viewport: Viewport,
    max_rate: f64,
    selected: bool,
    incident: bool,
    hovered: bool,
) {
    let color = edge_color(edge, palette);
    let dimmed = !incident;
    let opacity = if dimmed {
        0.10
    } else if hovered || selected {
        1.0
    } else {
        0.82
    };
    let width = if selected {
        3.4
    } else {
        (0.9 + 3.2 * (edge.weight() / max_rate).sqrt() as f32).clamp(0.9, 4.2)
    };
    let color = color.opacity(opacity);
    let mut builder = PathBuilder::stroke(px(width));
    if edge.preferred_protocol == Protocol::Tcp
        || matches!(edge.origin, crate::graph::EdgeOrigin::InferredConfig)
    {
        builder = builder.dash_array(&[px(5.0), px(4.0)]);
    }
    let path = match &geometry.route {
        EdgeRoute::Cubic {
            start,
            control_a,
            control_b,
            end,
        } => {
            let start = screen_point(bounds, *start, viewport);
            let control_a = screen_point(bounds, *control_a, viewport);
            let control_b = screen_point(bounds, *control_b, viewport);
            let end = screen_point(bounds, *end, viewport);
            builder.move_to(start);
            builder.cubic_bezier_to(end, control_a, control_b);
            builder.build()
        }
        EdgeRoute::Polyline { points } => {
            let mut points = points.iter().copied();
            if let Some(first) = points.next() {
                builder.move_to(screen_point(bounds, first, viewport));
                for point in points {
                    builder.line_to(screen_point(bounds, point, viewport));
                }
            }
            builder.build()
        }
    };
    if let Ok(path) = path {
        window.paint_path(path, color);
    }
    let direction = match &geometry.route {
        EdgeRoute::Cubic { control_b, end, .. } => end.sub(*control_b),
        EdgeRoute::Polyline { points } => {
            if points.len() >= 2 {
                points[points.len() - 1].sub(points[points.len() - 2])
            } else {
                Vec2::ZERO
            }
        }
    };
    paint_arrow_head(
        bounds,
        window,
        geometry.route.end(),
        direction,
        viewport,
        color,
        dimmed,
    );
}

fn paint_arrow_head(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    end: Vec2,
    direction: Vec2,
    viewport: Viewport,
    color: Hsla,
    dimmed: bool,
) {
    if dimmed {
        return;
    }
    let length = direction.length();
    if length < 0.01 {
        return;
    }
    let direction = Vec2::new(direction.x / length, direction.y / length);
    let normal = Vec2::new(-direction.y, direction.x);
    let end = screen_point(bounds, end, viewport);
    let size = 8.0;
    let back = point(
        end.x - px(direction.x * size),
        end.y - px(direction.y * size),
    );
    let left = point(
        px(back.x.as_f32() + normal.x * size * 0.45),
        px(back.y.as_f32() + normal.y * size * 0.45),
    );
    let right = point(
        px(back.x.as_f32() - normal.x * size * 0.45),
        px(back.y.as_f32() - normal.y * size * 0.45),
    );
    let mut builder = PathBuilder::fill();
    builder.move_to(end);
    builder.line_to(left);
    builder.line_to(right);
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_edge_label(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
    edge: &GraphEdge,
    geometry: &EdgeGeometry,
    palette: &Palette,
    viewport: Viewport,
    selected: bool,
) {
    let label = edge_label(edge);
    let font_size = if selected { 10.0 } else { 9.0 } * viewport.zoom;
    let font_size = font_size.clamp(5.0, 26.0);
    let width = (label.len() as f32 * font_size * 0.58 + 10.0).max(28.0);
    let height = (font_size * 1.5).max(12.0);
    let origin = screen_point(bounds, geometry.label_pos, viewport);
    let rect = Bounds::from_corners(
        point(origin.x - px(width / 2.0), origin.y - px(height / 2.0)),
        point(origin.x + px(width / 2.0), origin.y + px(height / 2.0)),
    );
    let color = edge_color(edge, palette);
    window.paint_quad(gpui_kit::quad(
        rect,
        px(4.0),
        palette.background.opacity(0.92),
        px(if selected { 1.0 } else { 0.0 }),
        color.opacity(0.7),
        BorderStyle::default(),
    ));
    draw_text(
        window,
        cx,
        &label,
        point(rect.origin.x + px(5.0), rect.origin.y + px(0.5)),
        font_size,
        color,
        if selected {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_node(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
    node: &GraphNode,
    state: &PaintState,
    palette: &Palette,
    selected: bool,
    hovered: bool,
) {
    let geometry = &state.layout.nodes[node.id.0 as usize];
    let rect = screen_rect(bounds, geometry.rect, state.viewport);
    if rect.size.width <= px(2.0) || rect.size.height <= px(2.0) {
        return;
    }
    let health_color = health_color(node, palette);
    let border = if selected {
        palette.selection
    } else if hovered {
        palette.hover
    } else {
        health_color
    };
    let fill = match node.role {
        NodeRole::Entity(crate::graph::EntityKind::Service { .. }) => palette.service_fill,
        NodeRole::Entity(crate::graph::EntityKind::App) => palette.app_fill,
        NodeRole::Entity(crate::graph::EntityKind::Gateway(_))
        | NodeRole::Entity(crate::graph::EntityKind::Waypoint) => palette.gateway_fill,
        _ => palette.node_fill,
    };
    window.paint_quad(gpui_kit::quad(
        rect,
        px(6.0),
        fill,
        px(if selected || hovered { 2.0 } else { 1.0 }),
        border,
        BorderStyle::default(),
    ));

    let zoom = state.viewport.zoom;
    let show_detail = zoom >= 0.68;
    let text_size = (12.0 * zoom).clamp(6.0, 34.0);
    let origin = screen_point(
        bounds,
        Vec2::new(geometry.rect.x + 11.0 / zoom, geometry.rect.y + 9.0 / zoom),
        state.viewport,
    );
    let label = truncate(
        &node.label,
        if geometry.rect.width < 170.0 { 20 } else { 28 },
    );
    draw_text(
        window,
        cx,
        &label,
        origin,
        text_size,
        palette.text,
        FontWeight::SEMIBOLD,
    );
    if show_detail {
        let detail = node_detail(node);
        draw_text(
            window,
            cx,
            &truncate(&detail, 30),
            point(origin.x, origin.y + px(text_size + 2.0)),
            (9.5 * zoom).clamp(5.0, 26.0),
            palette.muted,
            FontWeight::NORMAL,
        );
    }
    if show_detail {
        let mut x = origin.x;
        let y = rect.origin.y + rect.size.height - px((18.0 * zoom).clamp(12.0, 44.0));
        for badge in &node.badges {
            if matches!(badge, Badge::PodCount(..)) {
                continue;
            }
            let Some((label, color)) = badge_text(badge, palette) else {
                continue;
            };
            if x + px(34.0) > rect.right() - px(4.0) {
                break;
            }
            let badge_font = (9.0 * zoom).clamp(5.0, 20.0);
            let w = (label.len() as f32 * badge_font * 0.6 + 8.0).max(18.0 * zoom);
            let h = (badge_font * 1.55).max(10.0);
            let badge_rect = Bounds::from_corners(point(x, y), point(x + px(w), y + px(h)));
            window.paint_quad(gpui_kit::quad(
                badge_rect,
                px(3.0),
                color.opacity(0.17),
                px(1.0),
                color.opacity(0.5),
                BorderStyle::default(),
            ));
            draw_text(
                window,
                cx,
                &label,
                point(x + px(4.0), y),
                badge_font,
                color,
                FontWeight::MEDIUM,
            );
            x += px(w + 4.0);
        }
    }
}

fn edge_color(edge: &GraphEdge, palette: &Palette) -> Hsla {
    if edge.error_ratio() >= 0.05 {
        return palette.danger;
    }
    if edge.error_ratio() > 0.0 {
        return palette.warning;
    }
    match edge.preferred_protocol {
        Protocol::Http => palette.http,
        Protocol::Grpc => palette.grpc,
        Protocol::Tcp => palette.tcp,
    }
}

fn health_color(node: &GraphNode, palette: &Palette) -> Hsla {
    match node.health {
        crate::graph::Health::Failure => palette.danger,
        crate::graph::Health::Degraded => palette.warning,
        crate::graph::Health::Healthy => palette.success,
        _ => palette.node_border,
    }
}

fn node_detail(node: &GraphNode) -> String {
    match &node.role {
        NodeRole::Entity(crate::graph::EntityKind::Workload {
            kind,
            ready,
            desired,
        }) => {
            if *desired > 0 {
                format!("{kind} · {ready}/{desired} ready")
            } else {
                kind.clone()
            }
        }
        NodeRole::Entity(crate::graph::EntityKind::Service { ports, .. }) => {
            if ports.is_empty() {
                "Service".to_string()
            } else {
                format!("Service · :{}", ports[0])
            }
        }
        NodeRole::Entity(crate::graph::EntityKind::Gateway(kind)) => kind.label().to_string(),
        NodeRole::Entity(crate::graph::EntityKind::Waypoint) => "Waypoint".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::App) => "Application".to_string(),
        _ => node
            .namespace
            .clone()
            .unwrap_or_else(|| node.mesh.mode.label().to_string()),
    }
}

fn edge_label(edge: &GraphEdge) -> String {
    let protocol = edge
        .protocols
        .iter()
        .max_by(|a, b| a.requests_per_sec.total_cmp(&b.requests_per_sec))
        .or_else(|| edge.protocols.first());
    let mut label = match protocol {
        Some(protocol) => {
            if protocol.protocol == Protocol::Tcp {
                format!("{} conn/s", compact_rate(protocol.requests_per_sec))
            } else {
                format!("{} req/s", compact_rate(protocol.requests_per_sec))
            }
        }
        None => "config".to_string(),
    };
    if edge.error_ratio() > 0.0 {
        label.push_str(&format!(" · {:.0}% err", edge.error_ratio() * 100.0));
    }
    if let Some(latency) = edge.latency_p95_ms() {
        label.push_str(&format!(" · p95 {}", compact_ms(latency)));
    }
    if let Some(weight) = edge
        .routes
        .iter()
        .filter_map(|route| route.weight_percent)
        .next()
    {
        label.push_str(&format!(" · {weight:.0}%"));
    }
    if matches!(edge.mtls, MtlsStatus::Plaintext) {
        label.push_str(" · plain");
    }
    label
}

fn badge_text(badge: &Badge, palette: &Palette) -> Option<(String, Hsla)> {
    Some(match badge {
        Badge::Sidecar => ("sidecar".to_string(), palette.magenta),
        Badge::Ambient => ("ambient".to_string(), palette.cyan),
        Badge::Waypoint => ("waypoint".to_string(), palette.cyan),
        Badge::Gateway => ("gateway".to_string(), palette.cyan),
        Badge::VirtualService => ("VS".to_string(), palette.magenta),
        Badge::TrafficShift => ("split".to_string(), palette.warning),
        Badge::FaultInjection => ("fault".to_string(), palette.danger),
        Badge::Mirroring => ("mirror".to_string(), palette.warning),
        Badge::Mtls => ("mTLS".to_string(), palette.success),
        Badge::Plaintext => ("plain".to_string(), palette.warning),
        Badge::External => ("external".to_string(), palette.muted),
        Badge::Misconfigured => ("bad config".to_string(), palette.danger),
        Badge::Idle => ("idle".to_string(), palette.muted),
        Badge::PodCount(ready, desired) => (format!("{ready}/{desired}"), palette.muted),
    })
}

fn compact_rate(value: f64) -> String {
    if value >= 1000.0 {
        format!("{:.1}k", value / 1000.0)
    } else if value >= 10.0 {
        format!("{value:.0}")
    } else if value >= 1.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

fn compact_ms(value: f64) -> String {
    if value >= 1000.0 {
        format!("{:.1}s", value / 1000.0)
    } else if value >= 10.0 {
        format!("{value:.0}ms")
    } else {
        format!("{value:.1}ms")
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let mut result = text
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    result.push('…');
    result
}

fn screen_point(bounds: Bounds<Pixels>, world: Vec2, viewport: Viewport) -> Point<Pixels> {
    let screen = viewport.world_to_screen(world);
    point(
        bounds.origin.x + px(screen.x),
        bounds.origin.y + px(screen.y),
    )
}

fn screen_rect(bounds: Bounds<Pixels>, world: Rect, viewport: Viewport) -> Bounds<Pixels> {
    let top_left = screen_point(bounds, Vec2::new(world.x, world.y), viewport);
    let bottom_right = screen_point(bounds, Vec2::new(world.right(), world.bottom()), viewport);
    Bounds::from_corners(top_left, bottom_right)
}

fn draw_text(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    font_size: f32,
    color: Hsla,
    weight: FontWeight,
) {
    if text.is_empty() || font_size <= 0.0 {
        return;
    }
    let style = window.text_style();
    let font = Font {
        weight,
        ..style.font()
    };
    let run = TextRun {
        len: text.len(),
        font,
        color,
        ..TextRun::default()
    };
    let size = px(font_size);
    let line = window
        .text_system()
        .shape_line(text.to_string().into(), size, &[run], None);
    let _ = line.paint(origin, size, TextAlign::Left, None, window, cx);
}

struct Palette {
    background: Hsla,
    text: Hsla,
    muted: Hsla,
    node_fill: Hsla,
    node_border: Hsla,
    service_fill: Hsla,
    app_fill: Hsla,
    gateway_fill: Hsla,
    cluster_fill: Hsla,
    cluster_border: Hsla,
    cluster_header: Hsla,
    namespace_fill: Hsla,
    namespace_border: Hsla,
    namespace_header: Hsla,
    success: Hsla,
    warning: Hsla,
    danger: Hsla,
    magenta: Hsla,
    cyan: Hsla,
    http: Hsla,
    grpc: Hsla,
    tcp: Hsla,
    selection: Hsla,
    hover: Hsla,
}

impl Palette {
    fn from(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            background: theme.background,
            text: theme.foreground,
            muted: theme.muted_foreground,
            node_fill: theme.popover,
            node_border: theme.border,
            service_fill: theme.blue.opacity(0.20),
            app_fill: theme.magenta.opacity(0.16),
            gateway_fill: theme.cyan.opacity(0.18),
            cluster_fill: theme.background,
            cluster_border: theme.border,
            cluster_header: theme.secondary.opacity(0.45),
            namespace_fill: theme.secondary.opacity(0.28),
            namespace_border: theme.border,
            namespace_header: theme.secondary.opacity(0.55),
            success: theme.success,
            warning: theme.warning,
            danger: theme.danger,
            magenta: theme.magenta,
            cyan: theme.cyan,
            http: theme.green,
            grpc: theme.magenta,
            tcp: theme.cyan,
            selection: theme.primary,
            hover: theme.ring,
        }
    }
}

pub fn detail_lines(graph: &GraphSnapshot, selected: Option<HitTarget>) -> Vec<(String, String)> {
    let Some(selected) = selected else {
        return Vec::new();
    };
    match selected {
        HitTarget::Node(id) => {
            let Some(node) = graph.node(id) else {
                return Vec::new();
            };
            let mut lines = vec![
                ("Name".to_string(), node.label.clone()),
                ("Kind".to_string(), node_kind_label(node)),
                (
                    "Namespace".to_string(),
                    node.namespace.clone().unwrap_or_default(),
                ),
                ("Mesh".to_string(), node.mesh.mode.label().to_string()),
            ];
            if let Some(cluster) = &node.cluster {
                lines.push(("Cluster".to_string(), cluster.clone()));
            }
            if let Some(revision) = &node.mesh.revision {
                lines.push(("Revision".to_string(), revision.clone()));
            }
            if let Some(parent) = node.parent.and_then(|id| graph.node(id)) {
                lines.push(("Container".to_string(), parent.label.clone()));
            }
            if node.is_control_plane {
                lines.push(("Control plane".to_string(), "yes".to_string()));
            }
            if !node.badges.is_empty() {
                lines.push((
                    "Signals".to_string(),
                    node.badges
                        .iter()
                        .filter_map(badge_label)
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            let incoming = graph
                .edges
                .iter()
                .filter(|edge| edge.target == id)
                .map(GraphEdge::weight)
                .sum::<f64>();
            let outgoing = graph
                .edges
                .iter()
                .filter(|edge| edge.source == id)
                .map(GraphEdge::weight)
                .sum::<f64>();
            lines.push((
                "Inbound".to_string(),
                format!("{}/s", compact_rate(incoming)),
            ));
            lines.push((
                "Outbound".to_string(),
                format!("{}/s", compact_rate(outgoing)),
            ));
            lines
        }
        HitTarget::Edge(id) => {
            let Some(edge) = graph.edge(id) else {
                return Vec::new();
            };
            let source = graph
                .node(edge.source)
                .map(|node| node.label.clone())
                .unwrap_or_default();
            let target = graph
                .node(edge.target)
                .map(|node| node.label.clone())
                .unwrap_or_default();
            let mut lines = vec![
                ("Flow".to_string(), format!("{source} → {target}")),
                (
                    "Protocol".to_string(),
                    edge.preferred_protocol.label().to_string(),
                ),
                (
                    "Rate".to_string(),
                    format!("{}/s", compact_rate(edge.total_rate())),
                ),
                (
                    "Errors".to_string(),
                    format!("{:.1}%", edge.error_ratio() * 100.0),
                ),
                ("mTLS".to_string(), edge.mtls.label().to_string()),
            ];
            if let Some(latency) = edge.latency_p95_ms() {
                lines.push(("p95".to_string(), compact_ms(latency)));
            }
            for route in &edge.routes {
                let vs = route
                    .virtual_service
                    .as_ref()
                    .map(|vs| format!("{}/{}", vs.namespace, vs.name))
                    .unwrap_or_else(|| "VirtualService".to_string());
                let weight = route
                    .weight_percent
                    .map(|weight| format!(" · {weight:.0}%"))
                    .unwrap_or_default();
                lines.push((
                    "Route".to_string(),
                    format!("{vs} → {}{weight}", route.host),
                ));
            }
            lines
        }
    }
}

fn node_kind_label(node: &GraphNode) -> String {
    match &node.role {
        NodeRole::Container(ContainerKind::Cluster) => "Cluster".to_string(),
        NodeRole::Container(ContainerKind::Namespace) => "Namespace".to_string(),
        NodeRole::Container(ContainerKind::AppGroup) => "App group".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::Workload { kind, .. }) => kind.clone(),
        NodeRole::Entity(crate::graph::EntityKind::Service { .. }) => "Service".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::App) => "App".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::Gateway(kind)) => kind.label().to_string(),
        NodeRole::Entity(crate::graph::EntityKind::Waypoint) => "Waypoint".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::ServiceEntry { .. }) => {
            "ServiceEntry".to_string()
        }
        NodeRole::Entity(crate::graph::EntityKind::Pod { .. }) => "Pod".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::ControlPlane { .. }) => {
            "Control plane".to_string()
        }
        NodeRole::Entity(crate::graph::EntityKind::External) => "External".to_string(),
        NodeRole::Entity(crate::graph::EntityKind::Unknown) => "Unknown".to_string(),
    }
}

fn badge_label(badge: &Badge) -> Option<String> {
    Some(match badge {
        Badge::Sidecar => "sidecar".to_string(),
        Badge::Ambient => "ambient".to_string(),
        Badge::Waypoint => "waypoint".to_string(),
        Badge::Gateway => "gateway".to_string(),
        Badge::VirtualService => "VirtualService".to_string(),
        Badge::TrafficShift => "traffic split".to_string(),
        Badge::FaultInjection => "fault injection".to_string(),
        Badge::Mirroring => "mirroring".to_string(),
        Badge::Mtls => "mTLS".to_string(),
        Badge::Plaintext => "plaintext".to_string(),
        Badge::External => "external".to_string(),
        Badge::Misconfigured => "misconfigured".to_string(),
        Badge::Idle => "idle".to_string(),
        Badge::PodCount(ready, desired) => format!("{ready}/{desired}"),
    })
}
