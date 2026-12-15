//! Interactive Istio mesh topology page.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Pixels, Point, Render, ScrollDelta, Styled as _,
    Subscription, Window, canvas, div, px,
};

use crate::cluster::ClusterState;
use crate::graph::{DetailLevel, HitTarget, Viewport, hit_test};
use crate::repository::prometheus;
use crate::ui::resources::istio::graph::{PaintState, detail_lines, paint_scene};
use crate::ui::settings::metrics::MetricsState;
use crate::view_models::IstioTrafficViewModel;

struct DragState {
    start: crate::graph::Vec2,
    last: crate::graph::Vec2,
    moved: bool,
}

pub struct IstioTrafficView {
    vm: Entity<IstioTrafficViewModel>,
    viewport: Viewport,
    fit_pending: bool,
    selected: Option<HitTarget>,
    hovered: Option<HitTarget>,
    drag: Option<DragState>,
    last_generation: u64,
    user_interacted: bool,
    canvas_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    canvas_size: crate::graph::Vec2,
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
            viewport: Viewport::default(),
            fit_pending: true,
            selected: None,
            hovered: None,
            drag: None,
            last_generation: 0,
            user_interacted: false,
            canvas_bounds: Rc::new(RefCell::new(None)),
            canvas_size: crate::graph::Vec2::new(900.0, 560.0),
            _vm_sub: subscription,
            _cluster_sub: cluster_subscription,
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.vm.update(cx, |vm, cx| vm.set_active(active, cx));
    }

    fn local_position(&self, position: Point<Pixels>) -> Option<crate::graph::Vec2> {
        let bounds = (*self.canvas_bounds.borrow())?;
        Some(crate::graph::Vec2::new(
            position.x.as_f32() - bounds.origin.x.as_f32(),
            position.y.as_f32() - bounds.origin.y.as_f32(),
        ))
    }

    fn hit_at(&self, local: crate::graph::Vec2, cx: &Context<Self>) -> Option<HitTarget> {
        let vm = self.vm.read(cx);
        let world = self.viewport.screen_to_world(local);
        let layout = vm.layout();
        hit_test(vm.graph(), &layout, world, self.viewport.zoom)
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        let bounds = self.vm.read(cx).layout().bounds;
        let size = if self.canvas_size.x > 1.0 && self.canvas_size.y > 1.0 {
            self.canvas_size
        } else {
            crate::graph::Vec2::new(900.0, 560.0)
        };
        self.viewport = Viewport::fit(bounds, size, 36.0);
        self.fit_pending = false;
        self.user_interacted = false;
        cx.notify();
    }

    fn set_detail_level(&mut self, level: DetailLevel, cx: &mut Context<Self>) {
        self.vm.update(cx, |vm, cx| vm.set_detail_level(level, cx));
        self.selected = None;
        self.hovered = None;
        self.fit_pending = true;
        self.user_interacted = false;
        cx.notify();
    }

    fn toggle_demo(&mut self, cx: &mut Context<Self>) {
        let demo = self.vm.read(cx).is_demo();
        self.vm.update(cx, |vm, cx| vm.set_demo(!demo, cx));
        self.selected = None;
        self.hovered = None;
        self.fit_pending = true;
        self.user_interacted = false;
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        button: MouseButton,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(local) = self.local_position(position) else {
            return;
        };
        if button == MouseButton::Left {
            let hit = self.hit_at(local, cx);
            if let Some(hit) = hit {
                self.selected = if self.selected == Some(hit) {
                    None
                } else {
                    Some(hit)
                };
                self.drag = None;
                self.hovered = Some(hit);
                cx.notify();
                return;
            }
            self.selected = None;
            self.drag = Some(DragState {
                start: local,
                last: local,
                moved: false,
            });
            cx.notify();
        } else if button == MouseButton::Middle {
            self.drag = Some(DragState {
                start: local,
                last: local,
                moved: false,
            });
            cx.notify();
        }
    }

    fn on_mouse_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(local) = self.local_position(position) else {
            return;
        };
        if let Some(drag) = &mut self.drag {
            let delta = local.sub(drag.last);
            drag.last = local;
            if local.distance(drag.start) > 2.0 {
                drag.moved = true;
            }
            self.viewport.pan_by(delta);
            self.user_interacted = true;
            cx.notify();
            return;
        }
        let hovered = self.hit_at(local, cx);
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    fn on_scroll_wheel(&mut self, event: &gpui_kit::ScrollWheelEvent, cx: &mut Context<Self>) {
        let Some(local) = self.local_position(event.position) else {
            return;
        };
        if event.modifiers.secondary() || event.modifiers.control || event.modifiers.platform {
            let amount = match event.delta {
                ScrollDelta::Lines(delta) => delta.y,
                ScrollDelta::Pixels(delta) => delta.y.as_f32() / 50.0,
            };
            if amount.abs() < 0.0001 {
                return;
            }
            let factor = (1.0 + amount * 0.12).clamp(0.85, 1.15);
            self.viewport.zoom_at(local, factor);
            self.user_interacted = true;
            cx.notify();
        } else {
            let delta = match event.delta {
                ScrollDelta::Lines(delta) => {
                    crate::graph::Vec2::new(delta.x * 20.0, delta.y * 20.0)
                }
                ScrollDelta::Pixels(delta) => {
                    crate::graph::Vec2::new(delta.x.as_f32(), delta.y.as_f32())
                }
            };
            self.viewport.pan_by(delta);
            self.user_interacted = true;
            cx.notify();
        }
    }

    fn on_pinch(&mut self, event: &gpui_kit::PinchEvent, cx: &mut Context<Self>) {
        let Some(local) = self.local_position(event.position) else {
            return;
        };
        let factor = (1.0 + event.delta).clamp(0.85, 1.2);
        if (factor - 1.0).abs() > 0.001 {
            self.viewport.zoom_at(local, factor);
            self.user_interacted = true;
            cx.notify();
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let context = cx
            .global::<ClusterState>()
            .context()
            .map(str::to_string)
            .unwrap_or_else(|| "No cluster".to_string());
        let exporter = cx.global::<MetricsState>().source_label();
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

        let fit_view = view.clone();
        let fit = Button::new("istio-traffic-fit")
            .ghost()
            .small()
            .label("Fit")
            .on_click(move |_, _, cx| {
                fit_view.update(cx, |this, cx| this.fit(cx));
            });

        let demo_view = view.clone();
        let is_demo = self.vm.read(cx).is_demo();
        let demo = Button::new("istio-traffic-demo")
            .ghost()
            .small()
            .label(if is_demo { "Live data" } else { "Demo" })
            .on_click(move |_, _, cx| {
                demo_view.update(cx, |this, cx| this.toggle_demo(cx));
            });

        let clear = self.selected.map(|_| {
            let clear_view = view.clone();
            Button::new("istio-traffic-clear")
                .ghost()
                .small()
                .label("Clear selection")
                .on_click(move |_, _, cx| {
                    clear_view.update(cx, |this, cx| {
                        this.selected = None;
                        this.hovered = None;
                        cx.notify();
                    });
                })
        });

        let active_level = self.vm.read(cx).detail_level();
        let mut level_buttons = h_flex().gap_1().items_center();
        for level in [
            DetailLevel::Workload,
            DetailLevel::Service,
            DetailLevel::App,
            DetailLevel::Namespace,
        ] {
            let id = match level {
                DetailLevel::Namespace => "istio-detail-namespace",
                DetailLevel::App => "istio-detail-app",
                DetailLevel::Service => "istio-detail-service",
                DetailLevel::Workload => "istio-detail-workload",
            };
            let level_view = view.clone();
            let button = Button::new(id).small().label(level.label());
            let button = if active_level == level {
                button.primary()
            } else {
                button.ghost()
            };
            level_buttons = level_buttons.child(button.on_click(move |_, _, cx| {
                level_view.update(cx, |this, cx| this.set_detail_level(level, cx));
            }));
        }

        let detail = if is_demo {
            format!(
                "{} · demo topology · {} · {:.0}% zoom",
                context,
                active_level.label(),
                self.viewport.zoom * 100.0
            )
        } else {
            format!(
                "{} · last {} · {} · {:.0}% zoom · metrics: {exporter}",
                context,
                prometheus::query_window(),
                active_level.label(),
                self.viewport.zoom * 100.0
            )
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
                            .child(detail),
                    ),
            )
            .child(
                v_flex().gap_2().items_end().child(level_buttons).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(fit)
                        .children(clear)
                        .child(demo)
                        .child(refresh),
                ),
            )
            .into_any_element()
    }

    fn legend(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let item = |color: gpui_kit::Hsla, label: &'static str| {
            h_flex()
                .gap_1()
                .items_center()
                .child(div().w(px(14.)).h(px(3.)).rounded(px(2.)).bg(color))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
        };
        h_flex()
            .gap_3()
            .items_center()
            .px_3()
            .py_2()
            .rounded(theme.radius)
            .bg(theme.background.opacity(0.88))
            .border_1()
            .border_color(theme.border)
            .child(item(theme.green, "HTTP"))
            .child(item(theme.magenta, "gRPC"))
            .child(item(theme.cyan, "TCP"))
            .child(item(theme.danger, "errors"))
            .child(item(theme.muted_foreground, "config (dashed)"))
            .into_any_element()
    }

    fn detail_panel(&self, graph: &crate::graph::GraphSnapshot, cx: &App) -> Option<AnyElement> {
        let lines = detail_lines(graph, self.selected);
        if lines.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let mut panel = v_flex()
            .absolute()
            .top(px(12.))
            .right(px(12.))
            .w(px(290.))
            .max_h(px(360.))
            .overflow_hidden()
            .gap_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover.opacity(0.96))
            .p_3();
        for (label, value) in lines {
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .w(px(74.))
                            .flex_none()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(label),
                    )
                    .child(div().min_w_0().text_xs().whitespace_normal().child(value)),
            );
        }
        Some(panel.into_any_element())
    }
}

impl Render for IstioTrafficView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (graph, layout, loading, error) = {
            let vm = self.vm.read(cx);
            (
                vm.graph().clone(),
                vm.layout(),
                vm.loading(),
                vm.error().map(str::to_string),
            )
        };

        if graph.generation != self.last_generation {
            self.last_generation = graph.generation;
            if !self.user_interacted {
                self.fit_pending = true;
            }
        }
        if let Some(bounds) = *self.canvas_bounds.borrow() {
            self.canvas_size =
                crate::graph::Vec2::new(bounds.size.width.as_f32(), bounds.size.height.as_f32());
            if self.fit_pending && layout.bounds.width > 0.0 {
                self.viewport = Viewport::fit(layout.bounds, self.canvas_size, 36.0);
                self.fit_pending = false;
            }
        } else {
            self.canvas_size = crate::graph::Vec2::new(
                (window.viewport_size().width.as_f32() - 80.0).max(320.0),
                (window.viewport_size().height.as_f32() - 190.0).max(320.0),
            );
        }

        let header = self.header(cx);
        let has_content = graph.nodes.len() > 1;
        let mut body = v_flex().gap_2().size_full().min_h_0();
        if let Some(error) = error {
            body = body.child(
                div()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .child(error),
            );
        }
        if !has_content {
            let demo_view = cx.entity().clone();
            body = body.child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_sm()
                            .child(if loading {
                                "Loading traffic from Prometheus…"
                            } else {
                                "No mesh resources or traffic observed yet."
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(460.))
                            .text_xs()
                            .text_center()
                            .whitespace_normal()
                            .text_color(cx.theme().muted_foreground)
                            .child("Connect a cluster with Istio resources or metrics, or explore the built-in demo topology."),
                    )
                    .child(
                        Button::new("istio-empty-demo")
                            .outline()
                            .small()
                            .label("Open demo topology")
                            .on_click(move |_, _, cx| {
                                demo_view.update(cx, |this, cx| this.toggle_demo(cx));
                            }),
                    ),
            );
        } else {
            let paint_state = PaintState {
                graph: Arc::new(graph.clone()),
                layout: layout.clone(),
                viewport: self.viewport,
                selected: self.selected,
                hovered: self.hovered,
                dragging: self.drag.is_some(),
            };
            let prepaint_bounds = self.canvas_bounds.clone();
            let paint_graph = graph.clone();
            let canvas_element = canvas(
                move |bounds, _, _| {
                    *prepaint_bounds.borrow_mut() = Some(bounds);
                },
                move |bounds, _, window, cx| {
                    let _ = &paint_graph;
                    paint_scene(bounds, window, cx, &paint_state);
                },
            )
            .size_full();

            let down_view = cx.entity().clone();
            let middle_view = cx.entity().clone();
            let move_view = cx.entity().clone();
            let up_view = cx.entity().clone();
            let up_view_middle = up_view.clone();
            let up_out_left = cx.entity().clone();
            let up_out_middle = cx.entity().clone();
            let wheel_view = cx.entity().clone();
            let pinch_view = cx.entity().clone();

            let mut panel = div()
                .id("istio-graph-viewport")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .on_mouse_down(MouseButton::Left, move |event, _window, cx| {
                    down_view.update(cx, |this, cx| {
                        this.on_mouse_down(MouseButton::Left, event.position, cx);
                    });
                })
                .on_mouse_down(MouseButton::Middle, move |event, _window, cx| {
                    middle_view.update(cx, |this, cx| {
                        this.on_mouse_down(MouseButton::Middle, event.position, cx);
                    });
                })
                .on_mouse_move(move |event, _window, cx| {
                    move_view.update(cx, |this, cx| {
                        this.on_mouse_move(event.position, cx);
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_, _window, cx| {
                    up_view.update(cx, |this, cx| this.on_mouse_up(cx));
                })
                .on_mouse_up(MouseButton::Middle, move |_, _window, cx| {
                    up_view_middle.update(cx, |this, cx| this.on_mouse_up(cx));
                })
                .on_mouse_up_out(MouseButton::Left, move |_, _window, cx| {
                    up_out_left.update(cx, |this, cx| this.on_mouse_up(cx));
                })
                .on_mouse_up_out(MouseButton::Middle, move |_, _window, cx| {
                    up_out_middle.update(cx, |this, cx| this.on_mouse_up(cx));
                })
                .on_scroll_wheel(move |event, _, cx| {
                    wheel_view.update(cx, |this, cx| this.on_scroll_wheel(event, cx));
                    cx.stop_propagation();
                })
                .on_pinch(move |event, _, cx| {
                    pinch_view.update(cx, |this, cx| this.on_pinch(event, cx));
                    cx.stop_propagation();
                })
                .child(canvas_element);

            if let Some(panel_overlay) = self.detail_panel(&graph, cx) {
                panel = panel.child(panel_overlay);
            }
            panel = panel.child(
                div()
                    .absolute()
                    .left(px(12.))
                    .bottom(px(12.))
                    .child(self.legend(cx)),
            );
            body = body.child(panel);
        }

        v_flex()
            .size_full()
            .min_w_0()
            .child(header)
            .child(div().flex_1().min_h_0().p_4().child(body))
    }
}
