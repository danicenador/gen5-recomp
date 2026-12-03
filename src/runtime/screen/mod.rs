//! Windows for the recompiled game: DS screens stacked or separate, scaled to
//! fit with square pixels, keyboard or controller buttons and the mouse as
//! the stylus. Esc asks before quitting; F11 or Alt+Enter switches full
//! screen. In widescreen the top screen is 16:9 and the bottom one sits
//! centered under it. In single-screen mode the top screen fills the window
//! and L2 or Space slides the bottom one up over it, blurring the top one.
//! The game runs on its own threads and hands frames over through
//! `Screens`; this side presents them and records input. With an `Fps`
//! other than `Ds` it draws between game frames too (see `pacing`).

mod app;
mod gpu;
mod layout;
mod panel;
mod scene;

use super::pacing::{Fps, FrameTime};
use super::settings::{self, Settings};
use crate::Result;
use crate::nds::gpu2d::Frame;
use crate::nds::gpu3d::DisplayList;
use crate::nds::input::Input;
use crate::nds::machine::LoadedOverlays;
use crate::nds::speed::Speed;
use app::App;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use winit::event_loop::EventLoop;

/// Frames from the game that the window has not taken yet.
#[derive(Default)]
pub struct Screens {
    queue: Mutex<VecDeque<Published>>,
}

/// A game frame, numbered, and when it is due on screen.
pub struct Published {
    pub number: u64,
    pub frame: Frame,
    pub deadline: Instant,
}

impl Published {
    fn list(&self) -> Option<&Arc<DisplayList>> {
        let layer = self.frame.scaled.as_ref()?.three_d.as_ref()?;
        Some(&layer.scene.list)
    }

    fn time(&self) -> FrameTime {
        FrameTime {
            deadline: self.deadline,
            list: self.list().map(|list| list.swap),
        }
    }
}

/// Frames held for a window that stopped taking them (minimized, say).
const QUEUE: usize = 8;

impl Screens {
    /// Hand over frame `number`, due on screen at `deadline`.
    pub fn publish(&self, number: u64, frame: &Frame, deadline: Instant) {
        let published = Published {
            number,
            frame: frame.clone(),
            deadline,
        };
        if let Ok(mut queue) = self.queue.lock() {
            queue.push_back(published);
            while queue.len() > QUEUE {
                queue.pop_front();
            }
        }
    }

    fn take(&self) -> Vec<Published> {
        self.queue
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default()
    }
}

pub use crate::nds::speed::FRAME_TIME;

/// The largest resolution multiple keys 1-8 select.
pub const MAX_SCALE: u32 = 8;

/// Run until either window is closed; then the process exits. `scale` is
/// the resolution multiple frames are drawn at; keys 1-8 change it. `fps`
/// is how often it draws; F turns interpolation off and on to compare.
/// Tab turns fast-forward on and off, and + and - change its speed.
/// `layout` says how the screens are shown; `auto_scale` lets single-screen
/// mode pick the resolution multiple for the monitor.
/// `widescreen` makes the top screen 16:9; H turns it off and on.
#[allow(clippy::too_many_arguments)]
pub fn run(
    title: &str,
    screens: Arc<Screens>,
    input: Arc<Input>,
    scale: Arc<AtomicU32>,
    fps: Fps,
    speed: Arc<Speed>,
    widescreen: Arc<AtomicBool>,
    overlays: Arc<LoadedOverlays>,
    settings: Settings,
    store: settings::Store,
) -> Result<()> {
    let event_loop =
        EventLoop::new().map_err(|error| format!("could not create event loop: {error}"))?;
    let mut app = App::new(
        title, screens, input, scale, fps, speed, widescreen, overlays, settings, store,
    );
    event_loop
        .run_app(&mut app)
        .map_err(|error| format!("window event loop failed: {error}"))?;
    app.error.map_or(Ok(()), Err)
}

/// How the DS screens are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Layout {
    /// One window, the top screen over the bottom one.
    Stacked,
    /// Each screen in its own window.
    Split,
    /// One window, normally full screen, that the top screen fills. L2 or
    /// Space slides the bottom screen up over it and back down; while it is
    /// up the top screen is blurred behind it.
    Single,
}
