//! Settings page: application preferences grouped by category.

pub mod custom_resources;
pub mod metrics;
pub mod resource_status;
pub mod theme;

use self::theme::{AppearanceState, ThemePreference};
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme,
    radio::{Radio, RadioGroup},
};
use gpui_kit::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement as _, Styled as _, div, px,
};

pub fn render_settings(
    cx: &Context<crate::ui::Workspace>,
    metrics: gpui_kit::Entity<metrics::MetricsSettingsView>,
    resource_status: gpui_kit::Entity<resource_status::ResourceStatusView>,
    custom: gpui_kit::Entity<custom_resources::CustomResourcesView>,
) -> impl IntoElement {
    let preference = cx.global::<AppearanceState>().preference();
    let selected = ThemePreference::ALL
        .iter()
        .position(|option| *option == preference);
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let radius = cx.theme().radius;

    let section = move |title: &'static str, description: &'static str, body: AnyElement| {
        v_flex()
            .gap_3()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .p_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                    .child(div().text_xs().text_color(muted).child(description)),
            )
            .child(body)
            .into_any_element()
    };

    let theme_controls = v_flex()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child("Follow the system appearance or choose a fixed light or dark theme."),
        )
        .child(
            RadioGroup::new("theme-preference")
                .selected_index(selected)
                .children(
                    ThemePreference::ALL
                        .into_iter()
                        .map(|option| Radio::new(option.label()).label(option.label())),
                )
                .on_change(move |index, _, cx| {
                    if let Some(option) = ThemePreference::ALL.get(*index) {
                        theme::set_preference(cx, *option);
                    }
                }),
        )
        .into_any_element();

    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(
            h_flex()
                .justify_between()
                .py_2()
                .px_4()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Settings"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("Application preferences"),
                        ),
                ),
        )
        .child(
            div().flex_1().min_h_0().overflow_y_scrollbar().child(
                v_flex()
                    .max_w(px(720.))
                    .gap_4()
                    .p_4()
                    .child(section(
                        "Appearance",
                        "Theme and window appearance.",
                        theme_controls,
                    ))
                    .child(section(
                        "Istio",
                        "Configure how the traffic graph discovers Istio mesh metrics.",
                        metrics.into_any_element(),
                    ))
                    .child(section(
                        "Resource stores",
                        "Live watch/poll mode, loading state, and errors for each sidebar resource.",
                        resource_status.into_any_element(),
                    ))
                    .child(section(
                        "Resources",
                        "Choose which Kubernetes custom resources appear in the sidebar.",
                        custom.into_any_element(),
                    )),
            ),
        )
}
