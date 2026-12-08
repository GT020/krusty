//! Dedicated namespace traffic graph page.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    Pixels, Point, Render, ScrollHandle, Styled as _, Subscription, Window, div, point, px,
};

use crate::cluster::ClusterState;
use crate::repository::prometheus;
use crate::ui::resources::istio::overview::render_graph;
use crate::view_models::IstioTrafficViewModel;

pub struct IstioTrafficView {
    vm: Entity<IstioTrafficViewModel>,
    graph_scroll: ScrollHandle,
    graph_centered: bool,
    graph_zoom: f32,
    selected_node: Option<String>,
    _vm_sub: Subscription,
    _cluster_sub: Subscription,
}

impl IstioTrafficView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let vm = cx.new(|cx| IstioTrafficViewModel::new(window, cx));
        let subscription = cx.observe(&vm, |_, _, cx| cx.notify());
        let cluster_subscription = cx.observe_global::<ClusterState>(|_, cx| cx.notify());
        Self {
            vm,
            graph_scroll: ScrollHandle::new(),
            graph_centered: false,
            graph_zoom: 1.0,
            selected_node: None,
            _vm_sub: subscription,
            _cluster_sub: cluster_subscription,
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.vm.update(cx, |vm, cx| vm.set_active(active, cx));
    }

    fn select_node(&mut self, name: Option<String>) {
        self.selected_node = if self.selected_node == name {
            None
        } else {
            name
        };
    }

    fn zoom_at(&mut self, position: Point<Pixels>, factor: f32) {
        let old_zoom = self.graph_zoom;
        let new_zoom = (old_zoom * factor).clamp(0.8, 2.5);
        if (new_zoom - old_zoom).abs() < 0.001 {
            return;
        }

        let bounds = self.graph_scroll.bounds();
        let offset = self.graph_scroll.offset();
        let left = bounds.left().as_f32();
        let top = bounds.top().as_f32();
        let local_x = position.x.as_f32() - left - offset.x.as_f32();
        let local_y = position.y.as_f32() - top - offset.y.as_f32();
        let ratio = new_zoom / old_zoom;
        let new_offset_x = position.x.as_f32() - left - local_x * ratio;
        let new_offset_y = position.y.as_f32() - top - local_y * ratio;

        self.graph_zoom = new_zoom;
        self.graph_centered = true;
        self.graph_scroll
            .set_offset(point(px(new_offset_x), px(new_offset_y)));
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.graph_zoom = 1.0;
        self.graph_centered = false;
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let context = cx
            .global::<ClusterState>()
            .context()
            .map(str::to_string)
            .unwrap_or_else(|| "No cluster".to_string());
        let view = cx.entity().clone();
        let refresh_view = view.clone();
        let refresh = Button::new("istio-traffic-refresh")
            .ghost()
            .small()
            .icon(Icon::new(gpui_kit::assets::IconName::RefreshCw))
            .tooltip("Refresh traffic")
            .on_click(move |_, _, cx| {
                refresh_view.update(cx, |this, cx| {
                    this.vm.update(cx, |vm, cx| vm.refresh(cx));
                });
            });

        let reset_view = view.clone();
        let reset = Button::new("istio-traffic-reset-view")
            .ghost()
            .small()
            .label("Reset view")
            .on_click(move |_, _, cx| {
                reset_view.update(cx, |this, cx| this.reset_view(cx));
            });

        let clear = self.selected_node.as_ref().map(|selected| {
            let clear_view = view.clone();
            let selected = selected.clone();
            Button::new("istio-traffic-clear")
                .ghost()
                .small()
                .label("Clear focus")
                .tooltip(format!("Stop focusing {selected}"))
                .on_click(move |_, _, cx| {
                    clear_view.update(cx, |this, cx| {
                        this.selected_node = None;
                        cx.notify();
                    });
                })
        });

        let subtitle = match &self.selected_node {
            Some(selected) => format!(
                "{context} · namespace flows · last {} · {:.0}% zoom · focused on {selected}",
                prometheus::query_window(),
                self.graph_zoom * 100.0
            ),
            None => format!(
                "{context} · namespace flows · last {} · {:.0}% zoom · click a node to focus",
                prometheus::query_window(),
                self.graph_zoom * 100.0
            ),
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
                            .child("Traffic Graph"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(reset)
                    .children(clear)
                    .child(refresh),
            )
            .into_any_element()
    }
}

impl Render for IstioTrafficView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (graph, modes, loading, error) = {
            let vm = self.vm.read(cx);
            (
                vm.graph().clone(),
                vm.modes().clone(),
                vm.loading(),
                vm.error().map(str::to_string),
            )
        };
        let header = self.header(cx);
        let viewport_height = (window.viewport_size().height.as_f32() - 190.0).clamp(420.0, 1100.0);
        let view = cx.entity().clone();

        let graph_view = render_graph(
            &graph,
            &modes,
            "",
            loading,
            error.as_deref(),
            self.selected_node.as_deref(),
            view,
            IstioTrafficView::select_node,
            self.graph_zoom,
            IstioTrafficView::zoom_at,
            &self.graph_scroll,
            &mut self.graph_centered,
            viewport_height,
            window,
            cx,
        );

        v_flex()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().p_4().child(graph_view))
    }
}
