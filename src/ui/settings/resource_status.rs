//! Live watch/poll status for every configured sidebar resource store.

use std::time::Duration;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Context, FontWeight, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Window, div, px,
};

use crate::cluster::ClusterState;
use crate::models::{ResourceKind, SnapshotPhase, WatchMode};
use crate::repository;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatusRow {
    group: &'static str,
    kind: ResourceKind,
    label: String,
    mode: Option<WatchMode>,
    phase: Option<SnapshotPhase>,
}

pub struct ResourceStatusView {
    rows: Vec<StatusRow>,
    _cluster_sub: Subscription,
}

impl ResourceStatusView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let cluster_sub = cx.observe_global::<ClusterState>(|this, cx| {
            this.refresh(cx);
            cx.notify();
        });
        let mut this = Self {
            rows: Vec::new(),
            _cluster_sub: cluster_sub,
        };
        this.refresh(cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let applied = this.update(cx, |this, cx| {
                    if this.refresh(cx) {
                        cx.notify();
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) -> bool {
        let epoch = cx.global::<ClusterState>().context_epoch();
        let repository = cx.global::<repository::Repository>();
        let statuses = repository
            .stores
            .iter()
            .filter(|(_, entry)| entry.epoch == epoch)
            .map(|(kind, entry)| {
                let snapshot = entry.store.current_snapshot();
                (*kind, (snapshot.phase().clone(), snapshot.mode()))
            })
            .collect::<std::collections::HashMap<_, _>>();

        let mut rows = Vec::new();
        for (group, kinds) in ResourceKind::nav_groups() {
            for kind in kinds {
                let (phase, mode) = statuses
                    .get(&kind)
                    .map(|(phase, mode)| (Some(phase.clone()), Some(*mode)))
                    .unwrap_or((None, None));
                rows.push(StatusRow {
                    group,
                    kind,
                    label: kind.label().to_string(),
                    mode,
                    phase,
                });
            }
        }

        let changed = rows != self.rows;
        self.rows = rows;
        changed
    }
}

impl Render for ResourceStatusView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let watch_count = self
            .rows
            .iter()
            .filter(|row| row.mode == Some(WatchMode::Watch))
            .count();
        let poll_count = self
            .rows
            .iter()
            .filter(|row| row.mode == Some(WatchMode::Poll))
            .count();
        let error_count = self
            .rows
            .iter()
            .filter(|row| matches!(row.phase, Some(SnapshotPhase::Error(_))))
            .count();

        let mut list = v_flex().gap_1();
        let mut current_group: Option<&'static str> = None;
        for row in &self.rows {
            if current_group != Some(row.group) {
                current_group = Some(row.group);
                list = list.child(
                    div()
                        .pt_2()
                        .pb_1()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(row.group.to_string()),
                );
            }
            let (state_label, state_color) = match &row.phase {
                Some(SnapshotPhase::Loading) => {
                    ("Loading".to_string(), cx.theme().muted_foreground)
                }
                Some(SnapshotPhase::Ready) => ("Ready".to_string(), cx.theme().success),
                Some(SnapshotPhase::Error(message)) => {
                    (format!("Error: {message}"), cx.theme().danger)
                }
                None => (
                    "Idle · open resource to start".to_string(),
                    cx.theme().muted_foreground,
                ),
            };
            let (mode_label, mode_color) = match row.mode {
                Some(WatchMode::Watch) => ("Watch", cx.theme().success),
                Some(WatchMode::Poll) => ("Poll", cx.theme().warning),
                None => ("—", cx.theme().muted_foreground),
            };
            list = list.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .py_1()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        div()
                            .w(px(190.))
                            .min_w_0()
                            .text_xs()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(row.label.clone()),
                    )
                    .child(
                        div()
                            .w(px(64.))
                            .text_xs()
                            .text_color(mode_color)
                            .child(mode_label),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_xs()
                            .whitespace_normal()
                            .text_color(state_color)
                            .child(state_label),
                    ),
            );
        }

        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        div()
                            .text_color(cx.theme().success)
                            .child(format!("Watch: {watch_count}")),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().warning)
                            .child(format!("Poll: {poll_count}")),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().danger)
                            .child(format!("Errors: {error_count}")),
                    )
                    .child(div().child(format!("Configured resources: {}", self.rows.len()))),
            )
            .child(
                div()
                    .w_full()
                    .max_h(px(420.))
                    .overflow_y_scrollbar()
                    .child(list),
            )
    }
}
