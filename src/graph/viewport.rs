//! Viewport transform for the graph canvas.

use super::geometry::{Rect, Vec2};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub pan: Vec2,
    pub zoom: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            pan: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl Viewport {
    pub const MIN_ZOOM: f32 = 0.12;
    pub const MAX_ZOOM: f32 = 4.0;

    pub fn world_to_screen(&self, world: Vec2) -> Vec2 {
        Vec2::new(
            world.x * self.zoom + self.pan.x,
            world.y * self.zoom + self.pan.y,
        )
    }

    pub fn screen_to_world(&self, screen: Vec2) -> Vec2 {
        Vec2::new(
            (screen.x - self.pan.x) / self.zoom.max(0.0001),
            (screen.y - self.pan.y) / self.zoom.max(0.0001),
        )
    }

    pub fn pan_by(&mut self, delta: Vec2) {
        self.pan = self.pan.add(delta);
    }

    pub fn zoom_at(&mut self, screen: Vec2, factor: f32) {
        let old_zoom = self.zoom;
        let zoom = (old_zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        if (zoom - old_zoom).abs() < 0.0001 {
            return;
        }
        let world = self.screen_to_world(screen);
        self.zoom = zoom;
        self.pan = Vec2::new(screen.x - world.x * zoom, screen.y - world.y * zoom);
    }

    pub fn fit(bounds: Rect, viewport: Vec2, padding: f32) -> Self {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return Self::default();
        }
        let available_w = (viewport.x - padding * 2.0).max(1.0);
        let available_h = (viewport.y - padding * 2.0).max(1.0);
        let zoom = (available_w / bounds.width)
            .min(available_h / bounds.height)
            .clamp(Self::MIN_ZOOM, 1.35);
        let center = bounds.center();
        Self {
            pan: Vec2::new(
                viewport.x / 2.0 - center.x * zoom,
                viewport.y / 2.0 - center.y * zoom,
            ),
            zoom,
        }
    }

    pub fn visible_world_rect(&self, viewport: Vec2, margin: f32) -> Rect {
        let top_left = self.screen_to_world(Vec2::new(-margin, -margin));
        let bottom_right =
            self.screen_to_world(Vec2::new(viewport.x + margin, viewport.y + margin));
        Rect::new(
            top_left.x,
            top_left.y,
            (bottom_right.x - top_left.x).max(1.0),
            (bottom_right.y - top_left.y).max(1.0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_anchored_zoom_keeps_world_point_fixed() {
        let mut viewport = Viewport {
            pan: Vec2::new(40.0, 30.0),
            zoom: 1.2,
        };
        let screen = Vec2::new(300.0, 200.0);
        let world = viewport.screen_to_world(screen);
        viewport.zoom_at(screen, 1.5);
        let after = viewport.world_to_screen(world);
        assert!((after.x - screen.x).abs() < 0.01);
        assert!((after.y - screen.y).abs() < 0.01);
    }

    #[test]
    fn fit_centers_content() {
        let viewport = Viewport::fit(
            Rect::new(0.0, 0.0, 400.0, 200.0),
            Vec2::new(800.0, 600.0),
            20.0,
        );
        let center = viewport.world_to_screen(Vec2::new(200.0, 100.0));
        assert!((center.x - 400.0).abs() < 0.01);
        assert!((center.y - 300.0).abs() < 0.01);
    }
}
