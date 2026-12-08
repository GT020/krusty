//! Istio mesh overview: control plane, ambient/sidecar data plane, and
//! configuration health across every installed Istio API.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    group_box::{GroupBox, GroupBoxVariants as _},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, PathBuilder, Pixels, Point, Render, ScrollDelta, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, canvas, div, point, px,
};

use crate::cluster::ClusterState;
use crate::models::SnapshotPhase;
use crate::models::resources::istio::{
    IstioMeshStats, IstioTrafficGraph, MeshComponent, MeshResourceCount, TrafficEdge,
};
use crate::repository::prometheus;
use crate::view_models::IstioOverviewViewModel;

pub struct IstioOverviewView {
    vm: Entity<IstioOverviewViewModel>,
    _vm_sub: Subscription,
    _cluster_sub: Subscription,
}

impl IstioOverviewView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let vm = cx.new(|cx| IstioOverviewViewModel::new(window, cx));
        let subscription = cx.observe(&vm, |_, _, cx| cx.notify());
        let cluster_subscription = cx.observe_global::<ClusterState>(|_, cx| cx.notify());
        Self {
            vm,
            _vm_sub: subscription,
            _cluster_sub: cluster_subscription,
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.vm.update(cx, |vm, cx| vm.set_active(active, cx));
    }

    fn header(&self, stats: &IstioMeshStats, cx: &mut Context<Self>) -> AnyElement {
        let state = cx.global::<ClusterState>();
        let context = state
            .context()
            .map(str::to_string)
            .unwrap_or_else(|| "No cluster".to_string());
        let view = cx.entity().clone();
        let refresh = Button::new("istio-refresh")
            .ghost()
            .small()
            .icon(Icon::new(gpui_kit::assets::IconName::RefreshCw))
            .tooltip("Refresh Istio mesh")
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    this.vm.update(cx, |vm, cx| vm.refresh(cx));
                });
            });

        let detail = if stats.installed {
            format!(
                "{} · {} · {} namespaces",
                context,
                mode_label(stats),
                stats.total_namespaces
            )
        } else {
            format!("{context} · Istio was not detected")
        };

        h_flex()
            .justify_between()
            .items_start()
            .gap_4()
            .py_3()
            .px_4()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Istio Mesh"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    ),
            )
            .child(refresh)
            .into_any_element()
    }
}

impl Render for IstioOverviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (stats, error) = {
            let vm = self.vm.read(cx);
            (vm.stats().clone(), vm.error().map(str::to_string))
        };
        let header = self.header(&stats, cx);

        let mut body = v_flex().gap_4().p_4();
        if let Some(error) = error {
            body = body.child(error_row(&error, cx));
        }
        if !stats.installed {
            body = body.child(
                GroupBox::new()
                    .outline()
                    .title("Mesh not detected")
                    .child(
                        v_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("No istiod deployment, ztunnel DaemonSet, or enrolled namespace was found.")
                            .child("Istio resource lists below still show the CRDs installed in this cluster.")
                            .child("Install Istio with sidecar or ambient mode to see mesh health here."),
                    )
                    .into_any_element(),
            );
        }

        body = body.child(metric_cards(&stats, cx));
        body = body.child(components_section(&stats, cx));
        body = body.child(namespaces_section(&stats, cx));
        body = body.child(resources_section(&stats.resources, cx));

        v_flex()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(body))
    }
}

fn metric_cards(stats: &IstioMeshStats, cx: &App) -> AnyElement {
    let (control_ready, control_total) = stats.control_plane_ready();
    let (ztunnel_ready, ztunnel_total) = stats.ztunnel_ready();
    let mesh_mode = mode_label(stats);
    let enrolled = stats.ambient_namespaces() + stats.sidecar_namespaces();

    h_flex()
        .gap_3()
        .items_stretch()
        .child(metric_card(
            "istio-control-plane",
            "Control plane",
            format!("{control_ready}/{control_total}"),
            if stats.version.is_empty() {
                stats.control_plane_namespace.clone()
            } else {
                format!("v{} · {}", stats.version, stats.control_plane_namespace)
            },
            health_color(control_total > 0 && control_ready >= control_total, cx),
            cx,
        ))
        .child(metric_card(
            "istio-ztunnel",
            "ztunnel nodes",
            format!("{ztunnel_ready}/{ztunnel_total}"),
            if ztunnel_total == 0 {
                "Ambient data plane not installed".to_string()
            } else {
                "Ready nodes in the secure overlay".to_string()
            },
            health_color(ztunnel_total > 0 && ztunnel_ready >= ztunnel_total, cx),
            cx,
        ))
        .child(metric_card(
            "istio-workloads",
            "Mesh workloads",
            format!("{}", stats.sidecar_pods + stats.ambient_pods),
            format!(
                "{} sidecar · {} ambient",
                stats.sidecar_pods, stats.ambient_pods
            ),
            cx.theme().foreground,
            cx,
        ))
        .child(metric_card(
            "istio-namespaces",
            "Enrolled namespaces",
            format!("{enrolled}/{}", stats.total_namespaces),
            format!(
                "{} ambient · {} sidecar",
                stats.ambient_namespaces(),
                stats.sidecar_namespaces()
            ),
            if enrolled == 0 {
                cx.theme().muted_foreground
            } else {
                cx.theme().foreground
            },
            cx,
        ))
        .child(metric_card(
            "istio-waypoints",
            "Waypoints",
            format!("{}", stats.waypoint_pods),
            format!("{mesh_mode} · L7 proxies"),
            if stats.waypoint_pods == 0 {
                cx.theme().muted_foreground
            } else {
                cx.theme().cyan
            },
            cx,
        ))
        .child(metric_card(
            "istio-config-health",
            "Config issues",
            format!("{}", stats.invalid_resources),
            "Istio resources reporting errors".to_string(),
            if stats.invalid_resources == 0 {
                cx.theme().success
            } else {
                cx.theme().danger
            },
            cx,
        ))
        .into_any_element()
}

fn metric_card(
    id: &'static str,
    label: &str,
    value: String,
    detail: String,
    value_color: Hsla,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .gap_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .p_3()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(24.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(value_color)
                .child(value),
        )
        .child(
            div()
                .text_xs()
                .whitespace_normal()
                .text_color(cx.theme().muted_foreground)
                .child(detail),
        )
        .into_any_element()
}

const SMALL_GRAPH_WIDTH: f32 = 860.0;
const SMALL_GRAPH_HEIGHT: f32 = 470.0;
const SMALL_NODE_WIDTH: f32 = 170.0;
const SMALL_NODE_HEIGHT: f32 = 82.0;
const RADIAL_NODE_WIDTH: f32 = 120.0;
const RADIAL_NODE_HEIGHT: f32 = 58.0;
const RADIAL_NODE_GAP: f32 = 14.0;
const RADIAL_SOURCE_RADIUS: f32 = 300.0;
const RADIAL_CHILD_START: f32 = 580.0;
const RADIAL_RING_STEP: f32 = 210.0;
const RADIAL_MIN_SECTOR_WEIGHT: usize = 6;
const LARGE_GRAPH_THRESHOLD: usize = 12;
const MAX_GRAPH_NODES: usize = 120;

#[derive(Default)]
struct NodeAgg {
    incoming: f64,
    outgoing: f64,
    internal: f64,
}

impl NodeAgg {
    fn total(&self) -> f64 {
        self.incoming + self.outgoing + self.internal
    }
}

struct GraphNode {
    name: String,
    x: f32,
    y: f32,
    incoming: f64,
    outgoing: f64,
    internal: f64,
}

struct EdgeLayout {
    edge: TrafficEdge,
    start: (f32, f32),
    end: (f32, f32),
    control_a: (f32, f32),
    control_b: (f32, f32),
    label: (f32, f32),
}

struct GraphLayout {
    width: f32,
    height: f32,
    node_width: f32,
    node_height: f32,
    large: bool,
    positions: Vec<(f32, f32)>,
    root: Option<(f32, f32)>,
    guides: Vec<((f32, f32), (f32, f32))>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_graph<T: 'static>(
    graph: &IstioTrafficGraph,
    modes: &BTreeMap<String, &'static str>,
    control_plane: &str,
    loading: bool,
    error: Option<&str>,
    selected: Option<&str>,
    view: Entity<T>,
    on_select: fn(&mut T, Option<String>),
    zoom: f32,
    on_zoom: fn(&mut T, Point<Pixels>, f32),
    scroll: &ScrollHandle,
    centered: &mut bool,
    viewport_height: f32,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let subtitle = match selected {
        Some(name) => format!(
            "Namespace rates · last {} · focused on {name} · click again to clear",
            prometheus::query_window()
        ),
        None => format!(
            "Namespace rates · last {} · click a node to focus its flows",
            prometheus::query_window()
        ),
    };
    let mut body = v_flex().gap_2().child(
        h_flex()
            .justify_between()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(subtitle),
            )
            .child(legend(cx)),
    );

    if let Some(error) = error {
        body = body.child(
            div()
                .text_xs()
                .whitespace_normal()
                .text_color(cx.theme().danger)
                .child(error.to_string()),
        );
    }

    if graph.edges.is_empty() {
        let message = if loading {
            "Loading traffic from Prometheus…"
        } else if error.is_some() {
            "Traffic metrics are unavailable. Install or expose Prometheus to populate this graph."
        } else {
            "No namespace traffic observed in the last 2 minutes."
        };
        body = body.child(empty_row(message, cx));
    } else {
        body = body.child(graph_view(
            graph,
            modes,
            control_plane,
            selected,
            view.clone(),
            on_select,
            zoom,
            on_zoom,
            scroll,
            centered,
            viewport_height,
            window,
            cx,
        ));
    }

    GroupBox::new()
        .outline()
        .title("Traffic flow")
        .child(body)
        .into_any_element()
}

fn legend(cx: &App) -> AnyElement {
    h_flex()
        .gap_3()
        .items_center()
        .child(legend_item(cx.theme().green, "HTTP req/s"))
        .child(legend_item(cx.theme().cyan, "L4 conn/s"))
        .into_any_element()
}

fn legend_item(color: Hsla, label: &str) -> AnyElement {
    h_flex()
        .gap_1()
        .items_center()
        .child(div().w(px(14.)).h(px(2.)).bg(color))
        .child(div().text_xs().text_color(color).child(label.to_string()))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn graph_view<T: 'static>(
    graph: &IstioTrafficGraph,
    modes: &BTreeMap<String, &'static str>,
    control_plane: &str,
    selected: Option<&str>,
    view: Entity<T>,
    on_select: fn(&mut T, Option<String>),
    zoom: f32,
    on_zoom: fn(&mut T, Point<Pixels>, f32),
    scroll: &ScrollHandle,
    centered: &mut bool,
    viewport_height: f32,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let traffic_edges = graph
        .edges
        .iter()
        .filter(|edge| {
            let infrastructure =
                |namespace: &str| namespace == control_plane || namespace == "istio-system";
            !infrastructure(&edge.source) && !infrastructure(&edge.destination)
        })
        .collect::<Vec<_>>();

    let selected_node = selected.map(str::to_string);
    let neighbors = if let Some(selected) = selected {
        let mut neighbors = BTreeSet::new();
        for edge in &traffic_edges {
            if edge.source == selected {
                neighbors.insert(edge.destination.clone());
            }
            if edge.destination == selected {
                neighbors.insert(edge.source.clone());
            }
        }
        neighbors
    } else {
        BTreeSet::new()
    };

    let mut aggregates: BTreeMap<String, NodeAgg> = BTreeMap::new();
    for edge in &traffic_edges {
        let weight = edge.weight();
        if edge.source == edge.destination {
            aggregates.entry(edge.source.clone()).or_default().internal += weight;
        } else {
            aggregates.entry(edge.source.clone()).or_default().outgoing += weight;
            aggregates
                .entry(edge.destination.clone())
                .or_default()
                .incoming += weight;
        }
    }

    let mut names = aggregates.keys().cloned().collect::<Vec<_>>();
    names.sort_by(|left, right| {
        aggregates[right]
            .total()
            .total_cmp(&aggregates[left].total())
            .then_with(|| left.cmp(right))
    });
    let truncated = names.len() > MAX_GRAPH_NODES;
    names.truncate(MAX_GRAPH_NODES);

    let layout = scale_layout(graph_layout(&names, &aggregates, &traffic_edges), zoom);
    let nodes = names
        .iter()
        .zip(layout.positions.iter())
        .map(|(name, (x, y))| {
            let aggregate = &aggregates[name];
            GraphNode {
                name: name.clone(),
                x: *x,
                y: *y,
                incoming: aggregate.incoming,
                outgoing: aggregate.outgoing,
                internal: aggregate.internal,
            }
        })
        .collect::<Vec<_>>();

    let centers = nodes
        .iter()
        .map(|node| (node.name.as_str(), (node.x, node.y)))
        .collect::<BTreeMap<_, _>>();

    let edges = traffic_edges
        .iter()
        .filter(|edge| edge.source != edge.destination)
        .filter_map(|edge| {
            let source = centers.get(edge.source.as_str())?;
            let destination = centers.get(edge.destination.as_str())?;
            layout_edge(
                (*edge).clone(),
                *source,
                *destination,
                layout.node_width,
                layout.node_height,
                layout.root,
            )
        })
        .collect::<Vec<_>>();

    let visible_max = edges
        .iter()
        .map(|edge| edge.edge.weight())
        .fold(0.0_f64, f64::max)
        .max(0.0001);
    let canvas_edges = edges
        .iter()
        .map(|edge| {
            let incident = selected_node.as_deref().is_none_or(|selected| {
                edge.edge.source == selected || edge.edge.destination == selected
            });
            (
                edge.start,
                edge.end,
                edge.control_a,
                edge.control_b,
                edge.edge.weight(),
                edge.edge.requests_per_second > 0.0,
                incident,
            )
        })
        .collect::<Vec<_>>();
    let has_selection = selected_node.is_some();
    let http_color = cx.theme().green;
    let tcp_color = cx.theme().cyan;
    let guide_color = cx.theme().muted_foreground.opacity(0.22);
    let guide_lines = layout.guides.clone();
    let large = layout.large;

    let edges_canvas = canvas(
        move |_, _, _| (),
        move |bounds, _, window, _| {
            for (start, end) in &guide_lines {
                let start = point(bounds.left() + px(start.0), bounds.top() + px(start.1));
                let end = point(bounds.left() + px(end.0), bounds.top() + px(end.1));
                let mut builder = PathBuilder::stroke(px(1.0));
                builder.move_to(start);
                builder.line_to(end);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, guide_color);
                }
            }

            for (start, end, control_a, control_b, weight, is_http, incident) in &canvas_edges {
                let dimmed = has_selection && !incident;
                let base_width = if large {
                    0.8 + 2.2 * (weight / visible_max).sqrt() as f32
                } else {
                    1.0 + 4.0 * (weight / visible_max).sqrt() as f32
                };
                let width = if dimmed {
                    0.6
                } else if has_selection {
                    base_width + 0.7
                } else {
                    base_width
                };
                let color = if *is_http { http_color } else { tcp_color };
                let color = if dimmed {
                    color.opacity(0.08)
                } else if has_selection {
                    color
                } else if large {
                    color.opacity(0.55)
                } else {
                    color
                };
                let start = point(bounds.left() + px(start.0), bounds.top() + px(start.1));
                let end = point(bounds.left() + px(end.0), bounds.top() + px(end.1));
                let control_a = point(
                    bounds.left() + px(control_a.0),
                    bounds.top() + px(control_a.1),
                );
                let control_b = point(
                    bounds.left() + px(control_b.0),
                    bounds.top() + px(control_b.1),
                );

                let mut builder = PathBuilder::stroke(px(width));
                if !is_http {
                    builder = builder.dash_array(&[px(4.), px(3.)]);
                }
                builder.move_to(start);
                builder.cubic_bezier_to(end, control_a, control_b);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }

                paint_arrow_head(end, out_arm(end, control_b), color, window);
            }
        },
    )
    .absolute()
    .left(px(0.))
    .top(px(0.))
    .w(px(layout.width))
    .h(px(layout.height));

    let mut graph_element = div()
        .relative()
        .w(px(layout.width))
        .h(px(layout.height))
        .child(edges_canvas);

    if let Some((root_x, root_y)) = layout.root {
        let total = graph.edges.iter().map(TrafficEdge::weight).sum::<f64>();
        graph_element = graph_element.child(
            v_flex()
                .absolute()
                .left(px(root_x - 75.0))
                .top(px(root_y - 25.0))
                .w(px(150.))
                .h(px(50.))
                .justify_center()
                .gap_0()
                .rounded(px(25.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child("mesh"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{} total", rate_label(total))),
                ),
        );
    }

    let show_labels = !layout.large || (selected_node.is_none() && edges.len() <= 20);
    if show_labels {
        let selected_for_labels = selected_node.as_deref();
        for edge in edges
            .iter()
            .filter(|edge| {
                selected_for_labels.is_none_or(|selected| {
                    edge.edge.source == selected || edge.edge.destination == selected
                })
            })
            .take(12)
        {
            let label = if edge.edge.requests_per_second > 0.0 {
                format!("{} req/s", compact_rate(edge.edge.requests_per_second))
            } else {
                format!("{} conn/s", compact_rate(edge.edge.connections_per_second))
            };
            let color = if edge.edge.requests_per_second > 0.0 {
                cx.theme().green
            } else {
                cx.theme().cyan
            };
            graph_element = graph_element.child(
                div()
                    .absolute()
                    .left(px(edge.label.0 - 26.0))
                    .top(px(edge.label.1 - 8.0))
                    .rounded(px(3.))
                    .bg(cx.theme().background)
                    .px_1()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(color)
                    .child(label),
            );
        }
    }

    for node in &nodes {
        let mode = modes.get(&node.name).copied().unwrap_or("No mesh");
        graph_element = graph_element.child(graph_node(
            node,
            mode,
            &layout,
            selected_node.as_deref(),
            &neighbors,
            &view,
            on_select,
            cx,
        ));
    }
    if layout.large && !*centered {
        let estimated_viewport_width = (window.viewport_size().width.as_f32() - 380.0).max(400.0);
        let offset_x = ((layout.width - estimated_viewport_width) / 2.0).max(0.0);
        let offset_y = ((layout.height - viewport_height) / 2.0).max(0.0);
        scroll.set_offset(point(px(-offset_x), px(-offset_y)));
        *centered = true;
    }

    let pinch_view = view.clone();
    let wheel_view = view.clone();
    let mut body = v_flex().gap_2().child(
        div()
            .id("istio-graph-scroll")
            .w_full()
            .h(px(viewport_height))
            .overflow_scroll()
            .track_scroll(scroll)
            .on_pinch(move |event, _, cx| {
                let factor = (1.0 + event.delta).clamp(0.85, 1.2);
                if (factor - 1.0).abs() > 0.001 {
                    pinch_view.update(cx, |this, cx| {
                        on_zoom(this, event.position, factor);
                        cx.notify();
                    });
                }
                cx.stop_propagation();
            })
            .on_scroll_wheel(move |event, _, cx| {
                if !(event.modifiers.secondary()
                    || event.modifiers.control
                    || event.modifiers.platform)
                {
                    return;
                }
                let amount = match event.delta {
                    ScrollDelta::Lines(delta) => delta.y,
                    ScrollDelta::Pixels(delta) => delta.y.as_f32() / 50.0,
                };
                if amount.abs() < 0.0001 {
                    return;
                }
                let factor = (1.0 + amount * 0.12).clamp(0.85, 1.15);
                wheel_view.update(cx, |this, cx| {
                    on_zoom(this, event.position, factor);
                    cx.notify();
                });
                cx.stop_propagation();
            })
            .child(
                div()
                    .w_full()
                    .min_w(px(layout.width))
                    .h(px(layout.height))
                    .flex()
                    .justify_center()
                    .child(graph_element),
            )
            .vertical_scrollbar(scroll)
            .horizontal_scrollbar(scroll),
    );
    if truncated {
        body = body.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "Showing the top {MAX_GRAPH_NODES} namespaces by traffic."
                )),
        );
    }
    if layout.large && !show_labels {
        body = body.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "Radial tree with layered source groups: {} namespaces. Scroll horizontally and vertically; edge labels are hidden at this scale.",
                    nodes.len()
                )),
        );
    }
    body.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn graph_node<T: 'static>(
    node: &GraphNode,
    mode: &'static str,
    layout: &GraphLayout,
    selected: Option<&str>,
    neighbors: &BTreeSet<String>,
    view: &Entity<T>,
    on_select: fn(&mut T, Option<String>),
    cx: &App,
) -> AnyElement {
    let mode_color = match mode {
        "Ambient" => cx.theme().cyan,
        "Sidecar" => cx.theme().magenta,
        _ => cx.theme().muted_foreground,
    };
    let is_selected = selected == Some(node.name.as_str());
    let is_dimmed = selected.is_some() && !is_selected && !neighbors.contains(&node.name);
    let border_color = if is_selected {
        cx.theme().accent
    } else {
        mode_color
    };
    let background = if is_selected {
        cx.theme().secondary
    } else {
        cx.theme().background
    };
    let total = node.incoming + node.outgoing + node.internal;

    let mut card = v_flex()
        .id(format!("istio-graph-node-{}", node.name))
        .absolute()
        .left(px(node.x - layout.node_width / 2.0))
        .top(px(node.y - layout.node_height / 2.0))
        .w(px(layout.node_width))
        .rounded(if layout.large {
            px(5.)
        } else {
            cx.theme().radius
        })
        .border_1()
        .border_color(border_color)
        .bg(background)
        .cursor_pointer();
    if is_dimmed {
        card = card.opacity(0.22);
    }

    if layout.large {
        card = card
            .h(px(layout.node_height))
            .justify_center()
            .gap_1()
            .px_2()
            .py_1()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(node.name.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(rate_label(total)),
            );
    } else {
        let mut flow = Vec::new();
        if node.incoming > 0.0 {
            flow.push(format!("in {}", rate_label(node.incoming)));
        }
        if node.outgoing > 0.0 {
            flow.push(format!("out {}", rate_label(node.outgoing)));
        }
        if node.internal > 0.0 {
            flow.push(format!("int {}", rate_label(node.internal)));
        }
        let flow = if flow.is_empty() {
            "no traffic".to_string()
        } else {
            flow.join(" · ")
        };
        card = card
            .gap_1()
            .px_3()
            .py_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(node.name.clone()),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(mode_color).child(mode))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} total", rate_label(total))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(flow),
            );
    }

    let click_view = view.clone();
    let clicked = node.name.clone();
    card.on_click(move |_, _, cx| {
        let name = clicked.clone();
        click_view.update(cx, |this, cx| {
            on_select(this, Some(name));
            cx.notify();
        });
    })
    .into_any_element()
}

fn scale_layout(mut layout: GraphLayout, zoom: f32) -> GraphLayout {
    if (zoom - 1.0).abs() < f32::EPSILON {
        return layout;
    }
    layout.width *= zoom;
    layout.height *= zoom;
    layout.node_width *= zoom;
    layout.node_height *= zoom;
    for position in &mut layout.positions {
        position.0 *= zoom;
        position.1 *= zoom;
    }
    if let Some(root) = &mut layout.root {
        root.0 *= zoom;
        root.1 *= zoom;
    }
    for (start, end) in &mut layout.guides {
        start.0 *= zoom;
        start.1 *= zoom;
        end.0 *= zoom;
        end.1 *= zoom;
    }
    layout
}

fn graph_layout(
    names: &[String],
    aggregates: &BTreeMap<String, NodeAgg>,
    edges: &[&TrafficEdge],
) -> GraphLayout {
    if names.len() <= LARGE_GRAPH_THRESHOLD {
        return GraphLayout {
            width: SMALL_GRAPH_WIDTH,
            height: SMALL_GRAPH_HEIGHT,
            node_width: SMALL_NODE_WIDTH,
            node_height: SMALL_NODE_HEIGHT,
            large: false,
            positions: circular_positions(names.len()),
            root: None,
            guides: Vec::new(),
        };
    }

    let name_set = names.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let mut sources = names
        .iter()
        .filter(|name| aggregates[*name].outgoing > 0.0)
        .cloned()
        .collect::<Vec<_>>();

    if sources.is_empty() {
        return single_ring_layout(names);
    }

    let mut parent: BTreeMap<String, (String, f64)> = BTreeMap::new();
    for edge in edges {
        if edge.source == edge.destination
            || !name_set.contains(edge.source.as_str())
            || !name_set.contains(edge.destination.as_str())
        {
            continue;
        }
        let weight = edge.weight();
        match parent.get(&edge.destination) {
            Some((_, current)) if *current >= weight => {}
            _ => {
                parent.insert(edge.destination.clone(), (edge.source.clone(), weight));
            }
        }
    }

    let mut children: BTreeMap<String, Vec<String>> = sources
        .iter()
        .map(|source| (source.clone(), Vec::new()))
        .collect();
    for (destination, (source, _)) in &parent {
        if let Some(list) = children.get_mut(source) {
            list.push(destination.clone());
        }
    }
    let fallback_source = sources.first().cloned();
    for name in names {
        if !sources.iter().any(|source| source == name)
            && !parent.contains_key(name)
            && let Some(source) = &fallback_source
            && let Some(list) = children.get_mut(source)
        {
            list.push(name.clone());
        }
    }
    for list in children.values_mut() {
        list.sort();
    }

    sources.sort_by(|left, right| {
        children[right]
            .len()
            .cmp(&children[left].len())
            .then_with(|| left.cmp(right))
    });

    let weights = sources
        .iter()
        .map(|source| children[source].len().max(RADIAL_MIN_SECTOR_WEIGHT) as f32)
        .collect::<Vec<_>>();
    let total_weight = weights.iter().sum::<f32>().max(1.0);
    let sector_gap = 0.05;
    let mut cursor_angle = -std::f32::consts::FRAC_PI_2;
    let mut max_radius = RADIAL_SOURCE_RADIUS + RADIAL_NODE_HEIGHT;
    let mut sectors = Vec::new();

    for (index, source) in sources.iter().enumerate() {
        let share = std::f32::consts::TAU * weights[index] / total_weight;
        let sector = (share - sector_gap).max(0.12);
        let sector_start = cursor_angle;
        let source_angle = sector_start + sector / 2.0;
        cursor_angle += share;

        let source_position = (
            source_angle.cos() * RADIAL_SOURCE_RADIUS,
            source_angle.sin() * RADIAL_SOURCE_RADIUS,
        );
        let kids = &children[source];
        let mut placed = Vec::new();
        let mut child_index = 0;
        let mut ring = 0;
        while child_index < kids.len() {
            let radius = RADIAL_CHILD_START + ring as f32 * RADIAL_RING_STEP;
            let pitch = (RADIAL_NODE_WIDTH + RADIAL_NODE_GAP) / radius;
            let padding = pitch.min(sector * 0.2);
            let span = (sector - 2.0 * padding).max(0.0);
            let capacity = if span <= 0.0 {
                1
            } else {
                ((span / pitch).floor() as usize).max(1)
            };
            let count = capacity.min(kids.len() - child_index);
            for step in 0..count {
                let fraction = if count == 1 {
                    0.5
                } else {
                    (step as f32 + 0.5) / count as f32
                };
                let angle = sector_start + padding + span * fraction;
                placed.push((
                    kids[child_index + step].clone(),
                    (angle.cos() * radius, angle.sin() * radius),
                ));
                max_radius = max_radius.max(radius + RADIAL_NODE_HEIGHT);
            }
            child_index += count;
            ring += 1;
        }
        sectors.push((
            source.clone(),
            sector_start,
            sector,
            source_position,
            placed,
        ));
    }

    let width = (2.0 * (max_radius + RADIAL_NODE_WIDTH / 2.0 + 60.0)).max(900.0);
    let height = width;
    let center = (width / 2.0, height / 2.0);
    let mut positions = vec![(0.0, 0.0); names.len()];
    let mut guides = Vec::new();
    let guide_radius = max_radius + RADIAL_NODE_WIDTH;
    let mut last_end = -std::f32::consts::FRAC_PI_2;

    for (source, sector_start, sector, source_position, children_positions) in sectors {
        let source_abs = (center.0 + source_position.0, center.1 + source_position.1);
        if let Some(index) = names.iter().position(|name| name == &source) {
            positions[index] = source_abs;
        }
        guides.push((center, source_abs));
        guides.push((
            center,
            (
                center.0 + sector_start.cos() * guide_radius,
                center.1 + sector_start.sin() * guide_radius,
            ),
        ));
        last_end = sector_start + sector;

        for (name, relative) in children_positions {
            if let Some(index) = names.iter().position(|candidate| candidate == &name)
                && positions[index] == (0.0, 0.0)
            {
                positions[index] = (center.0 + relative.0, center.1 + relative.1);
            }
        }
    }
    guides.push((
        center,
        (
            center.0 + last_end.cos() * guide_radius,
            center.1 + last_end.sin() * guide_radius,
        ),
    ));

    GraphLayout {
        width,
        height,
        node_width: RADIAL_NODE_WIDTH,
        node_height: RADIAL_NODE_HEIGHT,
        large: true,
        positions,
        root: Some(center),
        guides,
    }
}

fn single_ring_layout(names: &[String]) -> GraphLayout {
    let count = names.len().max(1);
    let radius =
        (count as f32 * (RADIAL_NODE_WIDTH + RADIAL_NODE_GAP) / std::f32::consts::TAU).max(300.0);
    let width = (2.0 * (radius + RADIAL_NODE_WIDTH / 2.0 + 60.0)).max(900.0);
    let height = width;
    let center = (width / 2.0, height / 2.0);
    let positions = (0..count)
        .map(|index| {
            let angle =
                -std::f32::consts::FRAC_PI_2 + index as f32 * std::f32::consts::TAU / count as f32;
            (
                center.0 + angle.cos() * radius,
                center.1 + angle.sin() * radius,
            )
        })
        .collect::<Vec<_>>();
    let guides = positions
        .iter()
        .map(|position| (center, *position))
        .collect::<Vec<_>>();
    GraphLayout {
        width,
        height,
        node_width: RADIAL_NODE_WIDTH,
        node_height: RADIAL_NODE_HEIGHT,
        large: true,
        positions,
        root: Some(center),
        guides,
    }
}

fn circular_positions(count: usize) -> Vec<(f32, f32)> {
    let center_x = SMALL_GRAPH_WIDTH / 2.0;
    let center_y = SMALL_GRAPH_HEIGHT / 2.0;
    match count {
        0 => Vec::new(),
        1 => vec![(center_x, center_y)],
        2 => vec![(center_x - 230.0, center_y), (center_x + 230.0, center_y)],
        _ => (0..count)
            .map(|index| {
                let angle = -std::f32::consts::FRAC_PI_2
                    + index as f32 * std::f32::consts::TAU / count as f32;
                (
                    center_x + 300.0 * angle.cos(),
                    center_y + 150.0 * angle.sin(),
                )
            })
            .collect(),
    }
}

fn layout_edge(
    edge: TrafficEdge,
    source: (f32, f32),
    destination: (f32, f32),
    node_width: f32,
    node_height: f32,
    radial_center: Option<(f32, f32)>,
) -> Option<EdgeLayout> {
    if let Some(center) = radial_center {
        return radial_edge(edge, source, destination, center, node_width, node_height);
    }

    let (source_x, source_y) = source;
    let (destination_x, destination_y) = destination;
    let dx = destination_x - source_x;
    let dy = destination_y - source_y;
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1.0 {
        return None;
    }
    let ux = dx / length;
    let uy = dy / length;
    let start_trim = node_boundary(ux, uy, node_width, node_height) + 4.0;
    let end_trim = node_boundary(ux, uy, node_width, node_height) + 14.0;
    let start = (source_x + ux * start_trim, source_y + uy * start_trim);
    let end = (destination_x - ux * end_trim, destination_y - uy * end_trim);
    let sign = if edge.source < edge.destination {
        1.0
    } else {
        -1.0
    };
    let curve = (length * 0.12).min(64.0) * sign;
    let control_a = (
        start.0 + (end.0 - start.0) * 0.35 - uy * curve,
        start.1 + (end.1 - start.1) * 0.35 + ux * curve,
    );
    let control_b = (
        start.0 + (end.0 - start.0) * 0.65 - uy * curve,
        start.1 + (end.1 - start.1) * 0.65 + ux * curve,
    );
    let label = (
        (start.0 + 3.0 * control_a.0 + 3.0 * control_b.0 + end.0) / 8.0,
        (start.1 + 3.0 * control_a.1 + 3.0 * control_b.1 + end.1) / 8.0,
    );
    Some(EdgeLayout {
        edge,
        start,
        end,
        control_a,
        control_b,
        label,
    })
}

fn radial_edge(
    edge: TrafficEdge,
    source: (f32, f32),
    destination: (f32, f32),
    center: (f32, f32),
    node_width: f32,
    node_height: f32,
) -> Option<EdgeLayout> {
    let source_dx = source.0 - center.0;
    let source_dy = source.1 - center.1;
    let destination_dx = destination.0 - center.0;
    let destination_dy = destination.1 - center.1;
    let source_radius = (source_dx * source_dx + source_dy * source_dy).sqrt();
    let destination_radius =
        (destination_dx * destination_dx + destination_dy * destination_dy).sqrt();
    if source_radius < 1.0 || destination_radius < 1.0 {
        return None;
    }

    let source_angle = source_dy.atan2(source_dx);
    let destination_angle = destination_dy.atan2(destination_dx);
    let source_boundary = node_boundary(
        source_angle.cos(),
        source_angle.sin(),
        node_width,
        node_height,
    );
    let destination_boundary = node_boundary(
        destination_angle.cos(),
        destination_angle.sin(),
        node_width,
        node_height,
    );
    let start_radius = source_radius + source_boundary + 4.0;
    let end_radius = (destination_radius - destination_boundary - 14.0).max(1.0);
    let mid_radius = (start_radius + end_radius) / 2.0;

    let start = (
        center.0 + source_angle.cos() * start_radius,
        center.1 + source_angle.sin() * start_radius,
    );
    let end = (
        center.0 + destination_angle.cos() * end_radius,
        center.1 + destination_angle.sin() * end_radius,
    );
    let control_a = (
        center.0 + source_angle.cos() * mid_radius,
        center.1 + source_angle.sin() * mid_radius,
    );
    let control_b = (
        center.0 + destination_angle.cos() * mid_radius,
        center.1 + destination_angle.sin() * mid_radius,
    );
    let label = (
        (start.0 + 3.0 * control_a.0 + 3.0 * control_b.0 + end.0) / 8.0,
        (start.1 + 3.0 * control_a.1 + 3.0 * control_b.1 + end.1) / 8.0,
    );

    Some(EdgeLayout {
        edge,
        start,
        end,
        control_a,
        control_b,
        label,
    })
}

fn node_boundary(ux: f32, uy: f32, node_width: f32, node_height: f32) -> f32 {
    let half_width = node_width / 2.0;
    let half_height = node_height / 2.0;
    let horizontal = if ux.abs() > 0.001 {
        half_width / ux.abs()
    } else {
        f32::MAX
    };
    let vertical = if uy.abs() > 0.001 {
        half_height / uy.abs()
    } else {
        f32::MAX
    };
    horizontal.min(vertical)
}

fn out_arm(
    end: gpui_kit::Point<gpui_kit::Pixels>,
    control: gpui_kit::Point<gpui_kit::Pixels>,
) -> (f32, f32) {
    (
        end.x.as_f32() - control.x.as_f32(),
        end.y.as_f32() - control.y.as_f32(),
    )
}

fn paint_arrow_head(
    tip: gpui_kit::Point<gpui_kit::Pixels>,
    direction: (f32, f32),
    color: Hsla,
    window: &mut Window,
) {
    let length = (direction.0 * direction.0 + direction.1 * direction.1)
        .sqrt()
        .max(0.001);
    let ux = direction.0 / length;
    let uy = direction.1 / length;
    let base = (-ux * 8.0, -uy * 8.0);
    let perp = (-uy * 4.0, ux * 4.0);
    let mut builder = PathBuilder::fill();
    builder.move_to(tip);
    builder.line_to(point(
        tip.x + px(base.0 + perp.0),
        tip.y + px(base.1 + perp.1),
    ));
    builder.line_to(point(
        tip.x + px(base.0 - perp.0),
        tip.y + px(base.1 - perp.1),
    ));
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn compact_rate(value: f64) -> String {
    if value >= 10.0 {
        format!("{value:.0}")
    } else if value >= 1.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

fn rate_label(value: f64) -> String {
    format!("{}/s", compact_rate(value))
}

fn components_section(stats: &IstioMeshStats, cx: &App) -> AnyElement {
    let mut body = v_flex();
    if stats.components.is_empty() {
        body = body.child(empty_row(
            "No Istio control plane or data plane workloads found.",
            cx,
        ));
    } else {
        body = body.child(component_header(cx));
        for component in &stats.components {
            body = body.child(component_row(component, cx));
        }
    }
    GroupBox::new()
        .outline()
        .title("Control plane and data plane")
        .child(body)
        .into_any_element()
}

fn component_header(cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .gap_3()
        .px_2()
        .pb_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(div().w(px(120.)).child("Role"))
        .child(div().w(px(200.)).min_w_0().child("Name"))
        .child(div().w(px(140.)).child("Namespace"))
        .child(div().w(px(70.)).text_right().child("Ready"))
        .child(div().w(px(140.)).child("Version"))
        .child(div().w(px(100.)).child("Status"))
        .into_any_element()
}

fn component_row(component: &MeshComponent, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .px_2()
        .py_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .w(px(120.))
                .text_color(cx.theme().muted_foreground)
                .child(component.role),
        )
        .child(
            div()
                .w(px(200.))
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(component.name.clone()),
        )
        .child(
            div()
                .w(px(140.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(cx.theme().muted_foreground)
                .child(component.namespace.clone()),
        )
        .child(
            div()
                .w(px(70.))
                .text_right()
                .text_color(if component.healthy {
                    cx.theme().success
                } else {
                    cx.theme().danger
                })
                .child(format!("{}/{}", component.ready, component.total)),
        )
        .child(
            div()
                .w(px(140.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(cx.theme().muted_foreground)
                .child(if component.version.is_empty() {
                    "—".to_string()
                } else {
                    component.version.clone()
                }),
        )
        .child(
            div()
                .w(px(100.))
                .text_color(if component.healthy {
                    cx.theme().success
                } else {
                    cx.theme().danger
                })
                .child(component.status.clone()),
        )
        .into_any_element()
}

fn namespaces_section(stats: &IstioMeshStats, cx: &App) -> AnyElement {
    let mut body = v_flex();
    if stats.namespaces.is_empty() {
        body = body.child(empty_row(
            "No namespace is enrolled in ambient or sidecar mode.",
            cx,
        ));
    } else {
        body = body.child(
            h_flex()
                .w_full()
                .gap_3()
                .px_2()
                .pb_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().child("Namespace"))
                .child(div().w(px(110.)).child("Mode"))
                .child(div().w(px(180.)).child("Waypoint"))
                .child(div().w(px(140.)).child("Revision"))
                .into_any_element(),
        );
        for namespace in &stats.namespaces {
            let color = match namespace.mode {
                "Ambient" => cx.theme().cyan,
                "Sidecar" => cx.theme().magenta,
                _ => cx.theme().muted_foreground,
            };
            body = body.child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .px_2()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(namespace.name.clone()),
                    )
                    .child(div().w(px(110.)).text_color(color).child(namespace.mode))
                    .child(
                        div()
                            .w(px(180.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(cx.theme().muted_foreground)
                            .child(if namespace.waypoint.is_empty() {
                                "—".to_string()
                            } else {
                                namespace.waypoint.clone()
                            }),
                    )
                    .child(
                        div()
                            .w(px(140.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(cx.theme().muted_foreground)
                            .child(if namespace.revision.is_empty() {
                                "—".to_string()
                            } else {
                                namespace.revision.clone()
                            }),
                    ),
            );
        }
    }
    GroupBox::new()
        .outline()
        .title("Namespace enrollment")
        .child(body)
        .into_any_element()
}

fn resources_section(resources: &[MeshResourceCount], cx: &App) -> AnyElement {
    let mut body = v_flex().w_full().child(
        h_flex()
            .w_full()
            .gap_3()
            .px_2()
            .pb_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_1().min_w_0().child("Resource"))
            .child(div().w(px(80.)).text_right().child("Count"))
            .child(div().w(px(80.)).text_right().child("Invalid"))
            .child(div().w(px(120.)).child("Status"))
            .into_any_element(),
    );
    for resource in resources {
        let (status, color) = match &resource.phase {
            SnapshotPhase::Loading => ("Loading".to_string(), cx.theme().muted_foreground),
            SnapshotPhase::Error(_) => ("Not available".to_string(), cx.theme().warning),
            SnapshotPhase::Ready if resource.invalid > 0 => {
                ("Invalid config".to_string(), cx.theme().danger)
            }
            SnapshotPhase::Ready => ("Available".to_string(), cx.theme().success),
        };
        body = body.child(
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .px_2()
                .py_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(resource.kind.label()),
                )
                .child(
                    div()
                        .w(px(80.))
                        .text_right()
                        .text_color(cx.theme().muted_foreground)
                        .child(if matches!(resource.phase, SnapshotPhase::Ready) {
                            resource.count.to_string()
                        } else {
                            "—".to_string()
                        }),
                )
                .child(
                    div()
                        .w(px(80.))
                        .text_right()
                        .text_color(if resource.invalid > 0 {
                            cx.theme().danger
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(resource.invalid.to_string()),
                )
                .child(div().w(px(120.)).text_color(color).child(status)),
        );
    }
    GroupBox::new()
        .outline()
        .title("Istio configuration")
        .child(body)
        .into_any_element()
}

fn error_row(message: &str, cx: &App) -> AnyElement {
    div()
        .text_xs()
        .whitespace_normal()
        .text_color(cx.theme().danger)
        .child(message.to_string())
        .into_any_element()
}

fn empty_row(message: &str, cx: &App) -> AnyElement {
    div()
        .py_2()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(message.to_string())
        .into_any_element()
}

fn health_color(healthy: bool, cx: &App) -> Hsla {
    if healthy {
        cx.theme().success
    } else {
        cx.theme().warning
    }
}

fn mode_label(stats: &IstioMeshStats) -> &'static str {
    match (
        stats.ambient_namespaces() > 0 || stats.ambient_pods > 0,
        stats.sidecar_namespaces() > 0 || stats.sidecar_pods > 0,
    ) {
        (true, true) => "Ambient + sidecar",
        (true, false) => "Ambient mode",
        (false, true) => "Sidecar mode",
        (false, false) => "No mesh workloads",
    }
}
