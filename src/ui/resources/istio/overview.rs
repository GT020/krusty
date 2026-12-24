//! Istio mesh overview: control plane, ambient/sidecar data plane, and
//! configuration health across every installed Istio API.

use std::sync::Arc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    group_box::{GroupBox, GroupBoxVariants as _},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ListSizingBehavior, ParentElement as _, Render, Styled as _, Subscription,
    UniformListScrollHandle, Window, div, px, uniform_list,
};

use crate::cluster::ClusterState;
use crate::models::SnapshotPhase;
use crate::models::resources::istio::{
    IstioMeshStats, MeshComponent, MeshNamespace, MeshResourceCount,
};
use crate::view_models::IstioOverviewViewModel;

const NAMESPACE_ROW_HEIGHT: f32 = 36.;
const NAMESPACE_MAX_VISIBLE_ROWS: usize = 12;

pub struct IstioOverviewView {
    vm: Entity<IstioOverviewViewModel>,
    namespace_scroll: UniformListScrollHandle,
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
            namespace_scroll: UniformListScrollHandle::new(),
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
            (vm.stats_arc(), vm.error().map(str::to_string))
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
        body = body.child(namespaces_section(
            stats.clone(),
            &self.namespace_scroll,
            cx,
        ));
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

fn namespaces_section(
    stats: Arc<IstioMeshStats>,
    scroll_handle: &UniformListScrollHandle,
    cx: &App,
) -> AnyElement {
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
        let count = stats.namespaces.len();
        let visible_rows = count.min(NAMESPACE_MAX_VISIBLE_ROWS);
        let list_height = px(NAMESPACE_ROW_HEIGHT * visible_rows as f32);
        let stats = stats.clone();
        body = body.child(
            div()
                .relative()
                .w_full()
                .h(list_height)
                .overflow_hidden()
                .child(
                    uniform_list("istio-namespaces", count, move |range, _window, cx| {
                        range
                            .map(|index| namespace_row(&stats.namespaces[index], cx))
                            .collect::<Vec<_>>()
                    })
                    .track_scroll(scroll_handle)
                    .size_full()
                    .with_sizing_behavior(ListSizingBehavior::Auto),
                )
                .child(Scrollbar::vertical(scroll_handle).viewport_from_layout()),
        );
    }
    GroupBox::new()
        .outline()
        .title("Namespace enrollment")
        .child(body)
        .into_any_element()
}

fn namespace_row(namespace: &MeshNamespace, cx: &App) -> AnyElement {
    let color = match namespace.mode {
        "Ambient" => cx.theme().cyan,
        "Sidecar" => cx.theme().magenta,
        _ => cx.theme().muted_foreground,
    };
    h_flex()
        .w_full()
        .h(px(NAMESPACE_ROW_HEIGHT))
        .gap_3()
        .items_center()
        .px_2()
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
        )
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
