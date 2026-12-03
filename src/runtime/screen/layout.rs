//! Where the screens go in a window, and which DS pixel the mouse is on.

use crate::nds::gpu2d::{HEIGHT, WIDTH};
use winit::dpi::PhysicalPosition;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    Stacked,
    Top,
    Bottom,
    /// The top screen, with the bottom one raised over it on demand.
    Single,
}

impl View {
    pub(super) fn height(self) -> usize {
        if self == Self::Stacked {
            2 * HEIGHT
        } else {
            HEIGHT
        }
    }

    /// The width shown, in DS pixels, when the top screen has `extra`
    /// widescreen columns on each side.
    pub(super) fn width(self, extra: usize) -> usize {
        if self == Self::Bottom {
            WIDTH
        } else {
            WIDTH + 2 * extra
        }
    }

    /// The part of the stacked screens shown, in texture coordinates:
    /// x, y, width, height. Frames are `WIDTH + 2 * extra` wide, the bottom
    /// screen in the middle of its half.
    #[cfg(test)]
    pub(super) fn rect(self, extra: usize) -> [f32; 4] {
        self.display_rect(extra as f32)
    }

    pub(super) fn display_width(self, extra: f32) -> f32 {
        WIDTH as f32
            + if self == Self::Bottom {
                0.0
            } else {
                2.0 * extra
            }
    }

    pub(super) fn display_rect(self, extra: f32) -> [f32; 4] {
        let total = WIDTH as f32 + 2.0 * extra;
        match self {
            Self::Stacked => [0.0, 0.0, 1.0, 1.0],
            Self::Top | Self::Single => [0.0, 0.0, 1.0, 0.5],
            Self::Bottom => [extra / total, 0.5, WIDTH as f32 / total, 0.5],
        }
    }

    /// The DS touch-screen point under `cursor`. Single-screen windows
    /// touch through the raised bottom screen instead (`Panel`).
    #[cfg(test)]
    fn touch(
        self,
        size: winit::dpi::PhysicalSize<u32>,
        cursor: PhysicalPosition<f64>,
        extra: usize,
    ) -> Option<(u8, u8)> {
        self.display_touch(size, cursor, extra as f32)
    }

    pub(super) fn display_touch(
        self,
        size: winit::dpi::PhysicalSize<u32>,
        cursor: PhysicalPosition<f64>,
        extra: f32,
    ) -> Option<(u8, u8)> {
        if matches!(self, Self::Top | Self::Single) || size.width == 0 || size.height == 0 {
            return None;
        }
        let (x, y, scale) = display_placement(size.width, size.height, self, extra);
        let px = ((cursor.x as f32 - x) / scale - if self == Self::Stacked { extra } else { 0.0 })
            .floor();
        let py = ((cursor.y as f32 - y) / scale).floor()
            - if self == Self::Stacked {
                HEIGHT as f32
            } else {
                0.0
            };
        ((0.0..WIDTH as f32).contains(&px) && (0.0..HEIGHT as f32).contains(&py))
            .then_some((px as u8, py as u8))
    }
}

/// Where the screens are drawn in a window of this size, with `extra`
/// widescreen columns on each side of the top screen: x, y, scale.
#[cfg(test)]
fn placement(width: u32, height: u32, view: View, extra: usize) -> (f32, f32, f32) {
    display_placement(width, height, view, extra as f32)
}

pub(super) fn display_placement(
    width: u32,
    height: u32,
    view: View,
    extra: f32,
) -> (f32, f32, f32) {
    let shown = view.display_width(extra);
    let scale = (width as f32 / shown).min(height as f32 / view.height() as f32);
    let x = (width as f32 - shown * scale) / 2.0;
    let y = (height as f32 - view.height() as f32 * scale) / 2.0;
    (x, y, scale)
}

/// The raised bottom screen's height, as a share of the top screen's: 720
/// lines over a 1080-line top screen.
const PANEL_HEIGHT: f32 = 2.0 / 3.0;

/// Where the bottom screen is drawn in a single-screen window of this size,
/// `raised` (0 to 1) of the way up: x, y, width, height. Its lower edge
/// starts at the top screen's and it rises its own height; whatever lies
/// below the top screen is not shown.
#[cfg(test)]
fn panel_rect(width: u32, height: u32, extra: usize, raised: f32) -> [f32; 4] {
    display_panel_rect(width, height, extra as f32, raised)
}

pub(super) fn display_panel_rect(width: u32, height: u32, extra: f32, raised: f32) -> [f32; 4] {
    let (x, y, scale) = display_placement(width, height, View::Single, extra);
    let top_width = View::Single.display_width(extra) * scale;
    let top_height = HEIGHT as f32 * scale;
    let panel_height = (top_height * PANEL_HEIGHT).round();
    let panel_width = (panel_height * WIDTH as f32 / HEIGHT as f32).round();
    [
        (x + (top_width - panel_width) / 2.0).round(),
        (y + top_height - raised * panel_height).round(),
        panel_width,
        panel_height,
    ]
}

/// The DS touch-screen point under `cursor` on a raised bottom screen.
#[cfg(test)]
fn panel_touch(
    size: winit::dpi::PhysicalSize<u32>,
    cursor: PhysicalPosition<f64>,
    extra: usize,
) -> Option<(u8, u8)> {
    display_panel_touch(size, cursor, extra as f32)
}

pub(super) fn display_panel_touch(
    size: winit::dpi::PhysicalSize<u32>,
    cursor: PhysicalPosition<f64>,
    extra: f32,
) -> Option<(u8, u8)> {
    if size.width == 0 || size.height == 0 {
        return None;
    }
    let [x, y, width, height] = display_panel_rect(size.width, size.height, extra, 1.0);
    let px = ((cursor.x as f32 - x) / width * WIDTH as f32).floor();
    let py = ((cursor.y as f32 - y) / height * HEIGHT as f32).floor();
    ((0.0..WIDTH as f32).contains(&px) && (0.0..HEIGHT as f32).contains(&py))
        .then_some((px as u8, py as u8))
}

/// The widescreen columns on each side of the top screen.
pub(super) fn extra_columns(widescreen: bool) -> usize {
    if widescreen {
        crate::nds::gpu2d::WIDE_EXTRA
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_fit_with_square_pixels() {
        assert_eq!(placement(512, 768, View::Stacked, 0), (0.0, 0.0, 2.0));
        // A wide window letterboxes horizontally.
        let (x, y, scale) = placement(1000, 384, View::Stacked, 0);
        assert_eq!((y, scale), (0.0, 1.0));
        assert_eq!(x, (1000.0 - 256.0) / 2.0);
        // Widescreen stacks a 342-wide top screen over the bottom one.
        assert_eq!(placement(684, 768, View::Stacked, 43), (0.0, 0.0, 2.0));
        assert_eq!(placement(1000, 384, View::Stacked, 43).0, 329.0);
    }

    #[test]
    fn fractional_aspects_keep_stylus_coordinates_and_ultrawide_bars_aligned() {
        let size = winit::dpi::PhysicalSize::new(1920, 1200);
        let extra = (192.0 * 1.6 - 256.0) / 2.0;
        let [x, y, w, h] = display_panel_rect(size.width, size.height, extra, 1.0);
        assert_eq!(
            display_panel_touch(
                size,
                PhysicalPosition::new((x + w / 2.0) as f64, (y + h / 2.0) as f64),
                extra
            ),
            Some((128, 96))
        );
        let extra = (192.0 * (16.0 / 9.0) - 256.0) / 2.0;
        let (x, y, scale) = display_placement(3440, 1440, View::Single, extra);
        assert!((x - 440.0).abs() < 0.01 && y == 0.0 && (scale - 7.5).abs() < 0.01);
    }

    #[test]
    fn separate_screens_fit_with_square_pixels() {
        for view in [View::Top, View::Bottom] {
            assert_eq!(placement(512, 384, view, 0), (0.0, 0.0, 2.0));
            assert_eq!(placement(1000, 384, view, 0), (244.0, 0.0, 2.0));
            assert_eq!(placement(256, 400, view, 0), (0.0, 104.0, 1.0));
        }
        // Only the top screen widens.
        assert_eq!(placement(684, 384, View::Top, 43), (0.0, 0.0, 2.0));
        assert_eq!(placement(1000, 384, View::Bottom, 43), (244.0, 0.0, 2.0));
    }

    #[test]
    fn widescreen_shows_the_bottom_screen_from_the_middle() {
        assert_eq!(View::Stacked.rect(43), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(View::Top.rect(43), [0.0, 0.0, 1.0, 0.5]);
        assert_eq!(View::Bottom.rect(0), [0.0, 0.5, 1.0, 0.5]);
        let [x, y, width, height] = View::Bottom.rect(43);
        assert_eq!(
            (x * 342.0, y, width * 342.0, height),
            (43.0, 0.5, 256.0, 0.5)
        );
    }

    #[test]
    fn stylus_only_maps_the_bottom_screen() {
        let size = winit::dpi::PhysicalSize::new(512, 768);
        let point = PhysicalPosition::new(256.0, 576.0);
        assert_eq!(View::Stacked.touch(size, point, 0), Some((128, 96)));
        assert_eq!(
            View::Stacked.touch(size, PhysicalPosition::new(256.0, 192.0), 0),
            None
        );
        assert_eq!(View::Top.touch(size, point, 0), None);
        let size = winit::dpi::PhysicalSize::new(1000, 384);
        assert_eq!(
            View::Bottom.touch(size, PhysicalPosition::new(500.0, 192.0), 0),
            Some((128, 96))
        );
        for (x, y) in [(243.0, 0.0), (756.0, 0.0), (244.0, -1.0), (244.0, 384.0)] {
            assert_eq!(
                View::Bottom.touch(size, PhysicalPosition::new(x, y), 0),
                None
            );
        }
        assert_eq!(
            View::Bottom.touch(size, PhysicalPosition::new(244.0, 0.0), 0),
            Some((0, 0))
        );
        assert_eq!(
            View::Bottom.touch(size, PhysicalPosition::new(755.0, 383.0), 0),
            Some((255, 191))
        );
        assert_eq!(
            View::Bottom.touch(winit::dpi::PhysicalSize::new(0, 0), point, 0),
            None
        );
        // Widescreen: the bottom screen is centered under the wider top.
        let size = winit::dpi::PhysicalSize::new(684, 768);
        assert_eq!(
            View::Stacked.touch(size, PhysicalPosition::new(342.0, 576.0), 43),
            Some((128, 96))
        );
        for x in [85.0, 598.0] {
            assert_eq!(
                View::Stacked.touch(size, PhysicalPosition::new(x, 576.0), 43),
                None
            );
        }
        assert_eq!(
            View::Stacked.touch(size, PhysicalPosition::new(86.0, 384.0), 43),
            Some((0, 0))
        );
        // Single-screen windows touch only through the raised bottom screen.
        assert_eq!(View::Single.touch(size, point, 43), None);
    }

    #[test]
    fn bottom_screen_rises_from_under_the_top_one() {
        // 1080p: the top screen fills the width; the bottom one is 720
        // lines high (give or take rounding of the 16:9 top screen),
        // centered, its lower edge on the top screen's.
        assert_eq!(
            panel_rect(1920, 1080, 43, 1.0),
            [481.0, 360.0, 959.0, 719.0]
        );
        // At rest it waits under the top screen, whose 342x192 leaves a
        // line of black above and below at 1920x1080.
        assert_eq!(panel_rect(1920, 1080, 43, 0.0)[1], 1079.0);
        // Twice the DS size: the top screen fills a 684x384 window.
        assert_eq!(panel_rect(684, 384, 43, 1.0), [172.0, 128.0, 341.0, 256.0]);
        assert_eq!(panel_rect(684, 384, 43, 0.5), [172.0, 256.0, 341.0, 256.0]);
        // A 4:3 top screen in a 16:9 window: centered under it.
        assert_eq!(panel_rect(684, 384, 0, 1.0), [172.0, 128.0, 341.0, 256.0]);
    }

    #[test]
    fn stylus_maps_the_raised_bottom_screen() {
        let size = winit::dpi::PhysicalSize::new(684, 384);
        let touch = |x, y| panel_touch(size, PhysicalPosition::new(x, y), 43);
        assert_eq!(touch(172.0, 128.0), Some((0, 0)));
        assert_eq!(touch(342.5, 256.0), Some((128, 96)));
        assert_eq!(touch(512.9, 383.9), Some((255, 191)));
        for (x, y) in [
            (171.9, 200.0),
            (513.0, 200.0),
            (300.0, 127.9),
            (300.0, 384.0),
        ] {
            assert_eq!(touch(x, y), None, "{x}, {y}");
        }
        assert_eq!(
            panel_touch(
                winit::dpi::PhysicalSize::new(0, 0),
                PhysicalPosition::new(0.0, 0.0),
                43
            ),
            None
        );
    }
}
