//! Metrics exporter preferences for the Istio traffic graph.
//!
//! The default source auto-discovers in-cluster Prometheus. Users can also add
//! multiple Prometheus-compatible exporters and query them together.

use std::path::PathBuf;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, Global, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div,
};
use serde::{Deserialize, Serialize};

use crate::repository::prometheus::{self, MetricsSource};

const METRICS_FILE: &str = "metrics.json";

/// Saved metrics configuration.
///
/// `default_enabled` controls the built-in auto-discovery source. `exporters`
/// holds additional Prometheus-compatible URLs or in-cluster service
/// references (`namespace/service:port`), all queried together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredMetricsSettings")]
pub struct MetricsSettings {
    pub default_enabled: bool,
    pub exporters: Vec<String>,
}

impl Default for MetricsSettings {
    fn default() -> Self {
        Self {
            default_enabled: true,
            exporters: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct StoredMetricsSettings {
    #[serde(default)]
    default_enabled: Option<bool>,
    #[serde(default)]
    exporters: Vec<String>,
    /// Legacy single-exporter field from earlier versions.
    #[serde(default)]
    exporter: String,
}

impl From<StoredMetricsSettings> for MetricsSettings {
    fn from(stored: StoredMetricsSettings) -> Self {
        let legacy = stored.exporter.trim().to_string();
        let has_legacy = !legacy.is_empty();
        let default_enabled = stored.default_enabled.unwrap_or(!has_legacy);
        let mut exporters = Vec::new();
        if has_legacy {
            push_unique(&mut exporters, legacy);
        }
        for exporter in stored.exporters {
            let exporter = exporter.trim();
            if !exporter.is_empty() {
                push_unique(&mut exporters, exporter.to_string());
            }
        }
        Self {
            default_enabled,
            exporters,
        }
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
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

    /// Bumped whenever metrics configuration changes; view-models use it to
    /// requery all configured sources.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Active sources in query order: optional default auto-discovery first,
    /// then each validated additional exporter. Invalid saved entries are
    /// skipped so one bad legacy value cannot disable the rest.
    pub fn sources(&self) -> Vec<MetricsSource> {
        let mut sources = Vec::new();
        if self.settings.default_enabled {
            sources.push(MetricsSource::Auto);
        }
        for raw in &self.settings.exporters {
            match prometheus::parse_source(raw) {
                Ok(MetricsSource::Auto) => {}
                Ok(source) => {
                    if !sources.contains(&source) {
                        sources.push(source);
                    }
                }
                Err(error) => {
                    tracing::warn!(exporter = %raw, %error, "ui: ignoring invalid metrics exporter");
                }
            }
        }
        sources
    }

    pub fn source_labels(&self) -> Vec<String> {
        self.sources().iter().map(MetricsSource::label).collect()
    }

    pub fn source_label(&self) -> String {
        let labels = self.source_labels();
        if labels.is_empty() {
            "no metrics sources enabled".to_string()
        } else {
            labels.join(", ")
        }
    }
}

/// Load saved metrics configuration before the first window opens.
pub fn init(cx: &mut App) {
    let settings = MetricsSettings::load();
    tracing::debug!(
        default_enabled = settings.default_enabled,
        exporters = settings.exporters.len(),
        "ui: metrics settings loaded"
    );
    cx.set_global(MetricsState {
        settings,
        revision: 0,
    });
}

fn normalize_exporter(raw: &str) -> Result<String, String> {
    let source = prometheus::parse_source(raw)?;
    if source == MetricsSource::Auto {
        return Err("Enter a Prometheus URL or namespace/service:port.".to_string());
    }
    Ok(source.config_string())
}

fn publish(cx: &mut App, settings: MetricsSettings, description: &str) -> Result<(), String> {
    if cx.global::<MetricsState>().settings() == &settings {
        return Ok(());
    }
    settings.save();
    cx.update_global::<MetricsState, _>(|state, _| {
        state.settings = settings;
        state.revision = state.revision.wrapping_add(1);
    });
    tracing::info!(change = %description, "ui: metrics settings changed");
    Ok(())
}

/// Enable or disable the built-in auto-discovery source.
pub fn set_default_enabled(cx: &mut App, enabled: bool) -> Result<(), String> {
    let mut settings = cx.global::<MetricsState>().settings().clone();
    if !enabled && settings.exporters.is_empty() {
        return Err("Add another exporter before disabling the default source.".to_string());
    }
    settings.default_enabled = enabled;
    publish(
        cx,
        settings,
        if enabled {
            "default source enabled"
        } else {
            "default source disabled"
        },
    )
}

/// Validate and append an additional Prometheus-compatible exporter.
pub fn add_exporter(cx: &mut App, raw: &str) -> Result<(), String> {
    let exporter = normalize_exporter(raw)?;
    let mut settings = cx.global::<MetricsState>().settings().clone();
    if settings
        .exporters
        .iter()
        .any(|existing| existing == &exporter)
    {
        return Err("This exporter is already configured.".to_string());
    }
    settings.exporters.push(exporter);
    let description = format!(
        "added exporter {}",
        settings.exporters.last().cloned().unwrap_or_default()
    );
    publish(cx, settings, &description)
}

/// Remove an additional exporter by index.
pub fn remove_exporter(cx: &mut App, index: usize) -> Result<(), String> {
    let mut settings = cx.global::<MetricsState>().settings().clone();
    if index >= settings.exporters.len() {
        return Err("That exporter is no longer configured.".to_string());
    }
    let removed = settings.exporters.remove(index);
    publish(cx, settings, &format!("removed exporter {removed}"))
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
                    "ui: invalid metrics settings file, using default auto-discovery"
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
                "ui: failed to save metrics settings"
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
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://prometheus.example.com or monitoring/prometheus:9090")
        });
        Self {
            input,
            error: None,
            notice: None,
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().to_string();
        match add_exporter(cx, &value) {
            Ok(()) => {
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.error = None;
                self.notice = Some("Metrics exporter added.".to_string());
            }
            Err(error) => {
                self.error = Some(error);
                self.notice = None;
            }
        }
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        match remove_exporter(cx, index) {
            Ok(()) => {
                self.error = None;
                self.notice = Some("Metrics exporter removed.".to_string());
            }
            Err(error) => {
                self.error = Some(error);
                self.notice = None;
            }
        }
        cx.notify();
    }

    fn toggle_default(&mut self, cx: &mut Context<Self>) {
        let enabled = cx.global::<MetricsState>().settings().default_enabled;
        match set_default_enabled(cx, !enabled) {
            Ok(()) => {
                self.error = None;
                self.notice = Some(
                    if !enabled {
                        "Default source enabled."
                    } else {
                        "Default source disabled."
                    }
                    .to_string(),
                );
            }
            Err(error) => {
                self.error = Some(error);
                self.notice = None;
            }
        }
        cx.notify();
    }
}

impl Render for MetricsSettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (default_enabled, exporters, active) = {
            let state = cx.global::<MetricsState>();
            (
                state.settings().default_enabled,
                state.settings().exporters.clone(),
                state.source_label(),
            )
        };
        let view = cx.entity().clone();
        let add_view = view.clone();
        let toggle_view = view.clone();

        let toggle = Button::new("toggle-default-metrics-source")
            .outline()
            .small()
            .label(if default_enabled {
                "Disable default"
            } else {
                "Enable default"
            })
            .on_click(move |_, _, cx| {
                toggle_view.update(cx, |this, cx| this.toggle_default(cx));
            });
        let add = Button::new("add-metrics-exporter")
            .primary()
            .small()
            .label("Add source")
            .on_click(move |_, window, cx| {
                add_view.update(cx, |this, cx| this.add(window, cx));
            });

        let exporter_count = exporters.len();
        let mut additional = v_flex().gap_2();
        if exporters.is_empty() {
            additional = additional.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("No additional sources configured."),
            );
        } else {
            for (index, exporter) in exporters.into_iter().enumerate() {
                let remove_view = view.clone();
                additional = additional.child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .px_2()
                        .py_1()
                        .child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(exporter),
                        )
                        .child(
                            Button::new(format!("remove-metrics-exporter-{index}"))
                                .ghost()
                                .small()
                                .label("Remove")
                                .on_click(move |_, _, cx| {
                                    remove_view.update(cx, |this, cx| this.remove(index, cx));
                                }),
                        ),
                );
            }
        }

        let mut status = v_flex().gap_1().child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("Active sources: {active}")),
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
                        "The traffic graph queries Prometheus-compatible APIs for Istio metrics. \
                         The default source discovers in-cluster Prometheus automatically; add \
                         http(s) URLs (Thanos, Mimir, VictoriaMetrics) or namespace/service:port \
                         references to query additional exporters alongside it.",
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .p_3()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .child("Default source · auto-discover in-cluster Prometheus"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if default_enabled {
                                        cx.theme().success
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(if default_enabled {
                                        "Enabled · prefers istio-system, then monitoring"
                                    } else {
                                        "Disabled"
                                    }),
                            ),
                    )
                    .child(toggle),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .child(format!("Additional sources ({exporter_count})")),
                    )
                    .child(additional)
                    .child(Input::new(&self.input).small().w_full())
                    .child(h_flex().gap_2().items_center().child(add)),
            )
            .child(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_enable_auto_discovery() {
        let settings = MetricsSettings::default();
        assert!(settings.default_enabled);
        assert!(settings.exporters.is_empty());
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = MetricsSettings {
            default_enabled: false,
            exporters: vec![
                "monitoring/prometheus:9090".to_string(),
                "https://metrics.example.com".to_string(),
            ],
        };
        let encoded = serde_json::to_string(&settings).expect("serialize");
        let decoded: MetricsSettings = serde_json::from_str(&encoded).expect("parse");
        assert_eq!(decoded, settings);
        let empty: MetricsSettings = serde_json::from_str("{}").expect("empty settings");
        assert!(empty.default_enabled);
        assert!(empty.exporters.is_empty());
    }

    #[test]
    fn migrates_legacy_single_exporter() {
        let decoded: MetricsSettings =
            serde_json::from_str(r#"{"exporter":"monitoring/prometheus:9090"}"#)
                .expect("legacy settings");
        assert!(!decoded.default_enabled);
        assert_eq!(decoded.exporters, vec!["monitoring/prometheus:9090"]);
    }

    #[test]
    fn validates_additional_exporters() {
        assert_eq!(
            normalize_exporter("monitoring/prometheus:9090"),
            Ok("monitoring/prometheus:9090".to_string())
        );
        assert_eq!(
            normalize_exporter("https://metrics.example.com/"),
            Ok("https://metrics.example.com".to_string())
        );
        assert!(normalize_exporter("").is_err());
        assert!(normalize_exporter("not-a-source").is_err());
    }
}
