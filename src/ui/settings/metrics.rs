//! Metrics exporter preference for the Istio traffic graph.

use std::path::PathBuf;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, Global, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div,
};
use serde::{Deserialize, Serialize};

use crate::repository::prometheus::{self, MetricsSource};

const METRICS_FILE: &str = "metrics.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsSettings {
    /// Empty means auto-discover in-cluster Prometheus.
    #[serde(default)]
    pub exporter: String,
}

#[derive(Clone)]
pub struct MetricsState {
    settings: MetricsSettings,
    revision: u64,
}

impl Global for MetricsState {}

impl MetricsState {
    pub fn settings(&self) -> &MetricsSettings {
        &self.settings
    }

    /// Bumped whenever the exporter changes; view-models use it to requery.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn source(&self) -> Result<MetricsSource, String> {
        prometheus::parse_source(&self.settings.exporter)
    }

    pub fn source_label(&self) -> String {
        self.source()
            .map(|source| source.label())
            .unwrap_or_else(|_| self.settings.exporter.clone())
    }
}

/// Load the saved exporter before the first window opens.
pub fn init(cx: &mut App) {
    let settings = MetricsSettings::load();
    tracing::debug!(
        exporter = %settings.exporter,
        "ui: metrics exporter loaded"
    );
    cx.set_global(MetricsState {
        settings,
        revision: 0,
    });
}

/// Validate, persist, and publish a new exporter setting.
pub fn set_exporter(cx: &mut App, raw: &str) -> Result<(), String> {
    let source = prometheus::parse_source(raw)?;
    let exporter = match source {
        MetricsSource::Auto => String::new(),
        MetricsSource::Url(url) => url,
        MetricsSource::Service {
            namespace,
            name,
            port,
        } => format!("{namespace}/{name}:{port}"),
    };
    let settings = MetricsSettings { exporter };

    if cx.global::<MetricsState>().settings() == &settings {
        return Ok(());
    }

    settings.save();
    let label = prometheus::parse_source(&settings.exporter)
        .map(|source| source.label())
        .unwrap_or_default();
    cx.update_global::<MetricsState, _>(|state, _| {
        state.settings = settings;
        state.revision = state.revision.wrapping_add(1);
    });
    tracing::info!(exporter = %label, "ui: metrics exporter changed");
    Ok(())
}

impl MetricsSettings {
    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join("krusty").join(METRICS_FILE))
    }

    fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "ui: invalid metrics exporter file, using auto-discovery"
                );
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, serde_json::to_vec_pretty(self)?)?;
            Ok(())
        })();
        if let Err(error) = result {
            tracing::warn!(
                path = %path.display(),
                %error,
                "ui: failed to save metrics exporter"
            );
        }
    }
}

pub struct MetricsSettingsView {
    input: Entity<InputState>,
    error: Option<String>,
    notice: Option<String>,
}

impl MetricsSettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let exporter = cx.global::<MetricsState>().settings().exporter.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://prometheus.example.com or monitoring/prometheus:9090")
                .default_value(exporter)
        });
        Self {
            input,
            error: None,
            notice: None,
        }
    }

    fn apply(&mut self, value: &str, cx: &mut Context<Self>) {
        match set_exporter(cx, value) {
            Ok(()) => {
                self.error = None;
                self.notice = Some("Metrics exporter saved.".to_string());
            }
            Err(error) => {
                self.error = Some(error);
                self.notice = None;
            }
        }
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().to_string();
        self.apply(&value, cx);
    }

    fn use_auto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.apply("", cx);
    }
}

impl Render for MetricsSettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (active, auto) = {
            let state = cx.global::<MetricsState>();
            (
                state.source_label(),
                state.settings().exporter.trim().is_empty(),
            )
        };
        let view = cx.entity().clone();
        let save_view = view.clone();
        let auto_view = view.clone();

        let save = Button::new("save-metrics-exporter")
            .primary()
            .small()
            .label("Save")
            .on_click(move |_, _, cx| {
                save_view.update(cx, |this, cx| this.save(cx));
            });
        let auto = Button::new("auto-metrics-exporter")
            .outline()
            .small()
            .label("Use auto-discovery")
            .disabled(auto)
            .on_click(move |_, window, cx| {
                auto_view.update(cx, |this, cx| this.use_auto(window, cx));
            });

        let mut status = v_flex().gap_1().child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("Active source: {active}")),
        );
        if let Some(error) = &self.error {
            status = status.child(
                div()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        } else if let Some(notice) = &self.notice {
            status = status.child(
                div()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(cx.theme().success)
                    .child(notice.clone()),
            );
        }

        v_flex()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "The traffic graph queries a Prometheus-compatible API for Istio \
                         metrics. Leave the field empty to discover Prometheus in the \
                         cluster, enter an http(s) URL for an external exporter \
                         (Thanos, Mimir, VictoriaMetrics), or use namespace/service:port \
                         for an in-cluster service reached through the Kubernetes API \
                         proxy.",
                    ),
            )
            .child(Input::new(&self.input).small().w_full())
            .child(h_flex().gap_2().items_center().child(save).child(auto))
            .child(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_auto_discovery_to_an_empty_setting() {
        let source = prometheus::parse_source("   ").expect("source");
        assert_eq!(source, MetricsSource::Auto);
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = MetricsSettings {
            exporter: "monitoring/prometheus:9090".to_string(),
        };
        let encoded = serde_json::to_string(&settings).expect("serialize");
        let decoded: MetricsSettings = serde_json::from_str(&encoded).expect("parse");
        assert_eq!(decoded, settings);
        let empty: MetricsSettings = serde_json::from_str("{}").expect("empty settings");
        assert_eq!(empty, MetricsSettings::default());
    }
}
