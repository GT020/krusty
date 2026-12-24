//! Resource table wrapper that keeps columns fitted to the available width.

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::{AnyElement, Entity, IntoElement, ParentElement as _, Styled as _, div};

use crate::view_models::resources::table::ResourceTable;

pub fn render(table: &Entity<TableState<ResourceTable>>) -> AnyElement {
    let measured = table.clone();
    div()
        .size_full()
        .on_prepaint(move |bounds, _window, cx| {
            let width = bounds.size.width;
            measured.update(cx, |state, cx| {
                if state.delegate_mut().set_available_width(width) {
                    state.refresh(cx);
                    cx.notify();
                }
            });
        })
        .child(DataTable::new(table))
        .into_any_element()
}
