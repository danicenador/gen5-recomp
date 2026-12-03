//! The windows: input from the keyboard, controllers and mouse, the PC
//! settings menu, the layouts, and when to present which frame.

use super::gpu::Gpu;
use super::layout::{View, display_panel_touch, extra_columns};
use super::panel::{PadCursor, Panel};
use super::scene::{Inherited, SceneWatch, scene, scene_wants_panel};
use super::{FRAME_TIME, Layout, MAX_SCALE, Published, Screens};
use crate::Result;
use crate::nds::gpu2d::HEIGHT;
use crate::nds::gpu3d::Matched;
use crate::nds::input::{self, Input};
use crate::nds::machine::LoadedOverlays;
use crate::nds::speed::Speed;
use crate::runtime::gamepad::Gamepads;
use crate::runtime::pacing::{self, Fps, FrameTime, Pick};
use crate::runtime::settings::{self, Settings};
use crate::runtime::settings_menu::{self, Effect, Menu, Page};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{Key, KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

/// Presents and interpolation over the last half second, for the title.
struct Rate {
    since: Instant,
    presents: u32,
    matched: Matched,
    shown: String,
}

/// The name a key is saved under in the bindings, winit's name for its
/// physical position. A winit update that renamed a key would unbind it in
/// every settings file, so a test pins the names of the default keys.
fn key_name(code: KeyCode) -> String {
    format!("{code:?}")
}

pub(super) struct App {
    settings: Settings,
    store: settings::Store,
    menu: Menu,
    menu_pad: u32,
    /// Inputs used by the UI stay released in the game until physically released.
    blocked_keyboard: Vec<KeyCode>,
    blocked_pad: u32,
    title: String,
    screens: Arc<Screens>,
    input: Arc<Input>,
    scale: Arc<AtomicU32>,
    speed: Arc<Speed>,
    windows: Vec<Arc<Window>>,
    layout: Layout,
    auto_scale: bool,
    /// The bottom screen raised over the top one, in single-screen mode.
    panel: Panel,
    /// The overlays in RAM and whether the X menu is open, which tell
    /// scenes apart.
    overlays: Arc<LoadedOverlays>,
    /// Raises and lowers the bottom screen as scenes change.
    scene: SceneWatch,
    inherited: Inherited,
    /// The stylus the right stick moves on the raised bottom screen.
    pad_cursor: PadCursor,
    /// Alt held, for Alt+Enter.
    alt: bool,
    /// Whether the game draws the top screen 16:9; frames say how wide
    /// they are, so this only decides new frames and window sizes.
    widescreen: Arc<AtomicBool>,
    redraw_pending: bool,
    gpu: Option<Gpu>,
    /// Buttons held on the keyboard.
    pressed: u32,
    gamepads: Option<Gamepads>,
    /// Buttons held on controllers.
    pad_pressed: u32,
    cursor: Option<PhysicalPosition<f64>>,
    pen_down: bool,
    shown: u64,
    pub(super) error: Option<String>,
    fps: Fps,
    /// Drawing between game frames; F toggles it.
    interpolate: bool,
    /// Frames taken from the game, oldest first, that may still be shown.
    history: VecDeque<Published>,
    timeline: pacing::Timeline,
    /// What the scaled renderer last drew: frame, next list, alpha, scale.
    drawn: Option<(u64, Option<u64>, u64, u32)>,
    /// With a frame-rate cap, when to present next.
    next_present: Instant,
    rate: Rate,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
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
    ) -> Self {
        Self {
            title: title.to_owned(),
            screens,
            input,
            scale,
            speed,
            windows: Vec::new(),
            layout: settings.layout,
            auto_scale: settings.scale.is_none(),
            panel: Panel::new(Instant::now()),
            overlays,
            scene: SceneWatch::new(Instant::now()),
            inherited: Inherited::new(),
            pad_cursor: PadCursor::new(Instant::now()),
            alt: false,
            widescreen,
            redraw_pending: false,
            gpu: None,
            pressed: 0,
            gamepads: Gamepads::new(),
            pad_pressed: 0,
            cursor: None,
            pen_down: false,
            shown: u64::MAX,
            error: None,
            fps,
            interpolate: settings.interpolate && fps.interpolates(),
            settings,
            store,
            menu: Menu::default(),
            menu_pad: 0,
            blocked_keyboard: Vec::new(),
            blocked_pad: 0,
            history: VecDeque::new(),
            timeline: pacing::Timeline::default(),
            drawn: None,
            next_present: Instant::now(),
            rate: Rate {
                since: Instant::now(),
                presents: 0,
                matched: Matched::default(),
                shown: String::new(),
            },
        }
    }

    fn keyboard_event(&mut self, event_loop: &ActiveEventLoop, index: usize, event: &KeyEvent) {
        let PhysicalKey::Code(code) = event.physical_key else {
            return;
        };
        let down = event.state == ElementState::Pressed;
        if !down {
            self.blocked_keyboard.retain(|key| *key != code);
        }
        if self.menu.open {
            if down && !self.blocked_keyboard.contains(&code) {
                self.blocked_keyboard.push(code);
            }
            if !down {
                return;
            }
            if event.repeat
                && matches!(
                    code,
                    KeyCode::Escape | KeyCode::F1 | KeyCode::Enter | KeyCode::KeyX | KeyCode::KeyZ
                )
            {
                return;
            }
            let effect = if code == KeyCode::Escape || code == KeyCode::F1 {
                self.menu.back()
            } else if self.menu.capture.is_some() {
                if (self.menu.page == Page::Keyboard || code == KeyCode::Delete) && !event.repeat {
                    self.menu.bind(
                        if code == KeyCode::Delete {
                            String::new()
                        } else {
                            key_name(code)
                        },
                        &mut self.settings,
                    )
                } else {
                    Effect::None
                }
            } else {
                let pressed = match code {
                    KeyCode::ArrowUp => input::UP,
                    KeyCode::ArrowDown => input::DOWN,
                    KeyCode::ArrowLeft => input::LEFT,
                    KeyCode::ArrowRight => input::RIGHT,
                    KeyCode::Enter | KeyCode::KeyX => input::A,
                    KeyCode::KeyZ => input::B,
                    _ => 0,
                };
                self.menu.buttons(pressed, &mut self.settings)
            };
            self.menu_effect(effect, event_loop);
            return;
        }
        if down && self.blocked_keyboard.contains(&code) {
            return;
        }
        if code == KeyCode::F1 {
            if down && !event.repeat {
                self.blocked_keyboard.push(code);
                self.show_settings();
            }
            return;
        }
        if code == KeyCode::Escape {
            if down && !event.repeat && self.confirm_quit(index) {
                event_loop.exit();
            }
            return;
        }
        if code == KeyCode::Enter && self.alt {
            if down && !event.repeat {
                self.toggle_fullscreen(index);
                self.save_settings();
            }
            return;
        }
        if code == KeyCode::Backspace
            && self.settings.bindings.keyboard[2] == "ShiftRight"
            && self
                .settings
                .bindings
                .keyboard_action("Backspace")
                .is_none()
        {
            if down {
                self.pressed |= input::SELECT;
            } else {
                self.pressed &= !input::SELECT;
            }
            self.update_buttons();
            return;
        }
        if let Some(action) = self.settings.bindings.keyboard_action(&key_name(code)) {
            if action < 12 {
                let bit = 1 << action;
                if down && bit == input::Y && self.input.native_options() {
                    self.blocked_keyboard.push(code);
                    self.show_settings();
                    return;
                }
                if down {
                    self.pressed |= bit;
                } else {
                    self.pressed &= !bit;
                }
                self.update_buttons();
            } else if down && !event.repeat {
                match action {
                    settings::FAST_FORWARD => {
                        self.speed.toggle();
                        self.settings.fast_forward = self.speed.is_fast();
                        self.save_settings();
                        self.update_title();
                    }
                    settings::PANEL => self.toggle_panel(),
                    settings::MENU => {
                        self.blocked_keyboard.push(code);
                        self.show_settings();
                    }
                    settings::FULLSCREEN => {
                        self.toggle_fullscreen(index);
                        self.save_settings();
                    }
                    _ => {}
                }
            }
            if action == settings::TOUCH {
                self.pen_down = down;
                self.update_touch();
            }
            return;
        }
        if !down || event.repeat {
            return;
        }
        if let Some(scale) = scale_key(code) {
            self.settings.scale = Some(scale);
            self.settings.resolution = None;
            if let Some(gpu) = &mut self.gpu {
                gpu.render_size = None;
            }
            self.auto_scale = false;
            self.scale.store(scale, Ordering::Relaxed);
        } else if code == KeyCode::KeyH {
            self.toggle_widescreen();
            self.settings.widescreen = self.widescreen.load(Ordering::Relaxed);
        } else if code == KeyCode::KeyF && self.fps.interpolates() {
            self.interpolate = !self.interpolate;
            self.settings.interpolate = self.interpolate;
        } else if self.speed_key(event) {
            self.settings.speed = self.speed.factor();
            self.settings.fast_forward = self.speed.is_fast();
        } else {
            return;
        }
        self.update_title();
        self.save_settings();
    }

    fn save_settings(&mut self) {
        match self.store.save(&self.settings) {
            Ok(()) => {
                if self.menu.status.is_empty() {
                    self.menu.status = "Settings saved".into();
                }
            }
            Err(error) => {
                tracing::warn!("{error}");
                self.menu.status = "Save failed - check settings file permissions".into();
            }
        }
    }

    fn show_settings(&mut self) {
        self.menu.show();
        self.input.set_modal(true);
        self.pressed = 0;
        self.pad_pressed = 0;
        self.blocked_pad = u32::MAX;
        self.pen_down = false;
        self.pad_cursor.touching = false;
        self.request_redraw();
    }

    fn menu_effect(&mut self, effect: Effect, event_loop: &ActiveEventLoop) {
        match effect {
            Effect::Changed => {
                self.menu.status.clear();
                self.apply_settings(event_loop);
                self.save_settings();
            }
            Effect::Close => {
                self.close_settings();
            }
            Effect::None => {}
        }
        self.request_redraw();
    }

    fn close_settings(&mut self) {
        self.menu.open = false;
        self.pressed = 0;
        self.pad_pressed = 0;
        self.blocked_pad = u32::MAX;
        self.pen_down = false;
        self.pad_cursor.touching = false;
        // Paused frames have deadlines from before the menu opened. Keeping
        // them makes the continuous interpolation clock spend seconds catching
        // up, showing stale menus while the guest already handles fresh input.
        self.history.clear();
        self.screens.take();
        self.timeline = pacing::Timeline::default();
        self.drawn = None;
        self.input.set_modal(false);
    }

    fn apply_settings(&mut self, event_loop: &ActiveEventLoop) {
        if self.layout != self.settings.layout
            && let Err(error) = self.change_layout(event_loop, self.settings.layout)
        {
            self.settings.layout = self.layout;
            self.menu.status = format!("Layout change failed: {error}");
            tracing::warn!("{}", self.menu.status);
        }
        self.auto_scale = self.settings.scale.is_none();
        let automatic = self
            .windows
            .first()
            .and_then(|window| window.current_monitor())
            .map_or(1, |monitor| monitor.size().height.div_ceil(HEIGHT as u32));
        self.scale.store(
            self.settings.scale.unwrap_or(automatic).clamp(1, MAX_SCALE),
            Ordering::Relaxed,
        );
        if let Some(gpu) = &mut self.gpu {
            gpu.render_size = self
                .settings
                .scale
                .is_none()
                .then(|| {
                    self.settings
                        .resolution
                        .or(self.menu.monitor)
                        .map(|resolution| resolution.content(self.settings.widescreen))
                })
                .flatten();
        }
        if self.widescreen.load(Ordering::Relaxed) != self.settings.widescreen {
            self.toggle_widescreen();
        }
        self.speed.set_factor(self.settings.speed);
        if self.speed.is_fast() != self.settings.fast_forward {
            self.speed.toggle();
        }
        if self.settings.interpolate && self.fps == Fps::Ds {
            self.fps = Fps::Display;
        }
        self.interpolate = self.settings.interpolate;
        self.input.set_gpu_requested(self.interpolate);
        for window in &self.windows {
            window.set_fullscreen(
                self.settings
                    .fullscreen
                    .then_some(winit::window::Fullscreen::Borderless(None)),
            );
        }
        self.drawn = None;
        self.update_title();
    }

    /// Build replacement outputs before dropping the current windows.
    fn change_layout(&mut self, event_loop: &ActiveEventLoop, layout: Layout) -> Result<()> {
        let views: &[View] = match layout {
            Layout::Single => &[View::Single],
            Layout::Stacked => &[View::Stacked],
            Layout::Split => &[View::Top, View::Bottom],
        };
        let mut windows = Vec::new();
        let extra = extra_columns(self.settings.widescreen);
        for view in views {
            let attributes = Window::default_attributes()
                .with_visible(!cfg!(test))
                .with_title(&self.title)
                .with_inner_size(winit::dpi::LogicalSize::new(
                    (view.width(extra) * 2) as f64,
                    (view.height() * 2) as f64,
                ))
                .with_fullscreen(
                    self.settings
                        .fullscreen
                        .then_some(winit::window::Fullscreen::Borderless(None)),
                );
            windows.push(Arc::new(
                event_loop
                    .create_window(attributes)
                    .map_err(|error| error.to_string())?,
            ));
        }
        let gpu = pollster::block_on(Gpu::new(&windows, views, self.fps))?;
        self.gpu = Some(gpu);
        self.windows = windows;
        self.layout = layout;
        self.scene = SceneWatch::new(Instant::now());
        self.shown = u64::MAX;
        self.drawn = None;
        self.update_touch();
        Ok(())
    }
    fn view(&self, index: usize) -> View {
        match self.layout {
            Layout::Stacked => View::Stacked,
            Layout::Single => View::Single,
            Layout::Split if index == 0 => View::Top,
            Layout::Split => View::Bottom,
        }
    }

    /// L2 or Space: slide the bottom screen up, or back down.
    fn toggle_panel(&mut self) {
        if self.layout != Layout::Single {
            return;
        }
        self.panel.toggle(Instant::now());
        // A dropping screen lets go of the stylus at once.
        self.update_touch();
    }

    /// F11 or Alt+Enter: switch window `index` between full screen and a
    /// window.
    fn toggle_fullscreen(&mut self, index: usize) {
        if let Some(window) = self.windows.get(index) {
            let fullscreen = window
                .fullscreen()
                .is_none()
                .then_some(winit::window::Fullscreen::Borderless(None));
            self.settings.fullscreen = fullscreen.is_some();
            window.set_fullscreen(fullscreen);
        }
    }

    fn update_buttons(&self) {
        if self.menu.open {
            self.input.set_buttons(0);
            return;
        }
        self.input.set_buttons(self.pressed | self.pad_pressed);
    }

    fn poll_gamepads(&mut self, event_loop: &ActiveEventLoop) {
        let Some(gamepads) = &mut self.gamepads else {
            return;
        };
        let state = gamepads.poll(&self.settings.bindings, self.settings.stick_dead_zone);
        let pressed = state.menu_buttons & !self.menu_pad;
        self.menu_pad = state.menu_buttons;
        self.blocked_pad &= state.buttons | state.held_actions;
        if self.menu.open {
            if self.menu.capture.is_some() && self.menu.page == Page::Controller {
                if let Some(button) = state.capture {
                    let effect = self.menu.bind(
                        crate::runtime::gamepad::button_name(button),
                        &mut self.settings,
                    );
                    self.menu_effect(effect, event_loop);
                }
            } else if self.menu.capture.is_none() {
                let effect = self.menu.buttons(pressed, &mut self.settings);
                self.menu_effect(effect, event_loop);
            }
            return;
        }
        if state.toggle_menu && self.blocked_pad & (1 << settings::MENU) == 0
            || (self.input.native_options()
                && state.buttons & !self.pad_pressed & !self.blocked_pad & input::Y != 0)
        {
            self.show_settings();
            return;
        }
        if state.toggle_fullscreen && self.blocked_pad & (1 << settings::FULLSCREEN) == 0 {
            self.toggle_fullscreen(0);
            self.save_settings();
        }
        if state.toggle_fast_forward && self.blocked_pad & (1 << settings::FAST_FORWARD) == 0 {
            self.speed.toggle();
            self.settings.fast_forward = self.speed.is_fast();
            self.save_settings();
            self.update_title();
        }
        if state.toggle_panel && self.blocked_pad & (1 << settings::PANEL) == 0 {
            self.toggle_panel();
        }
        if self.layout == Layout::Single {
            self.pad_cursor.sensitivity = self.settings.stylus_sensitivity;
            let touching = self.pad_cursor.touching;
            let point = self.pad_cursor.point();
            self.pad_cursor.update(
                Instant::now(),
                state.right_stick,
                state.touch && self.blocked_pad & (1 << settings::TOUCH) == 0,
                self.panel.touchable(),
            );
            if self.pad_cursor.touching != touching
                || self.pad_cursor.touching && self.pad_cursor.point() != point
            {
                self.update_touch();
            }
        }
        if state.buttons & !self.blocked_pad != self.pad_pressed {
            self.pad_pressed = state.buttons & !self.blocked_pad;
            self.update_buttons();
        }
    }

    /// Ask whether to quit, over window `index`. Keys and buttons held when
    /// the dialog opened are let go, as their releases go to the dialog.
    fn confirm_quit(&mut self, index: usize) -> bool {
        self.pressed = 0;
        self.update_buttons();
        let mut dialog = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(&self.title)
            .set_description("Quit the game? Progress since your last save will be lost.")
            .set_buttons(rfd::MessageButtons::YesNo);
        if let Some(window) = self.windows.get(index) {
            dialog = dialog.set_parent(&**window);
        }
        dialog.show() == rfd::MessageDialogResult::Yes
    }

    fn update_touch(&self) {
        if self.menu.open {
            self.input.set_touch(None);
            return;
        }
        // Where the screens are is decided by the frame shown.
        let extra = self.gpu.as_ref().map_or(0.0, Gpu::display_extra);
        let point = self.cursor.filter(|_| self.pen_down).and_then(|cursor| {
            let index = usize::from(self.layout == Layout::Split);
            let size = self.windows.get(index)?.inner_size();
            match self.view(index) {
                View::Single => self
                    .panel
                    .touchable()
                    .then(|| display_panel_touch(size, cursor, extra))
                    .flatten(),
                view => view.display_touch(size, cursor, extra),
            }
        });
        // The mouse first, then the stick's stylus.
        let point = point.or_else(|| {
            (self.pad_cursor.touching && self.panel.touchable()).then(|| self.pad_cursor.point())
        });
        self.input.set_touch(point);
    }

    /// H: switch the top screen between 16:9 and 4:3. Windows keep their
    /// height and change width to match, unless maximized or full screen.
    fn toggle_widescreen(&mut self) {
        let wide = !self.widescreen.load(Ordering::Relaxed);
        self.widescreen.store(wide, Ordering::Relaxed);
        if let Some(gpu) = &mut self.gpu {
            gpu.render_size = self
                .settings
                .scale
                .is_none()
                .then(|| {
                    self.settings
                        .resolution
                        .or(self.menu.monitor)
                        .map(|resolution| resolution.content(wide))
                })
                .flatten();
        }
        for (index, window) in self.windows.iter().enumerate() {
            if window.is_maximized() || window.fullscreen().is_some() {
                continue;
            }
            let view = self.view(index);
            let size = window.inner_size();
            let width = size.height as usize * view.width(extra_columns(wide)) / view.height();
            let _ =
                window.request_inner_size(winit::dpi::PhysicalSize::new(width as u32, size.height));
        }
        self.update_title();
    }

    fn redraw(&mut self) -> Result<()> {
        if self.gpu.is_none() {
            return Ok(());
        }
        let now = Instant::now();
        let touchable = self.panel.touchable();
        let scene = scene(&self.overlays.get());
        let bottom = self.overlays.bottom_screen();
        let inherited = self.inherited.update(scene, bottom);
        if self.layout == Layout::Single
            && self.settings.smart_bottom
            && !self.menu.open
            && let Some(up) = self.scene.update(
                now,
                scene_wants_panel(scene, self.overlays.field_menu(), bottom, inherited),
            )
            && up != self.panel.up
        {
            self.panel.follow_scene(up, now);
        }
        if !self.settings.smart_bottom {
            self.scene = SceneWatch::new(now);
        }
        self.panel.advance(now);
        if self.panel.touchable() != touchable {
            self.update_touch();
        }
        let Some(gpu) = &mut self.gpu else {
            return Ok(());
        };
        gpu.panel = self.panel.raised();
        gpu.cursor = (self.panel.touchable() && self.pad_cursor.shown(now)).then_some((
            (self.pad_cursor.x, self.pad_cursor.y),
            self.pad_cursor.touching,
        ));
        self.history.extend(self.screens.take());
        let scale = self.scale.load(Ordering::Relaxed);
        if !self.history.is_empty() {
            let pick = if self.interpolate && !self.menu.open {
                let times: Vec<FrameTime> = self.history.iter().map(Published::time).collect();
                self.timeline.pick(&times, Instant::now())
            } else {
                self.timeline = pacing::Timeline::default();
                Pick::newest(self.history.len())
            };
            let shown = &self.history[pick.shown];
            if shown.number != self.shown {
                self.shown = shown.number;
                gpu.upload(&shown.frame);
            }
            if gpu.showing_scaled {
                let next = pick.next.and_then(|next| self.history[next].list());
                let key = (
                    self.shown,
                    next.map(|list| list.swap),
                    pick.alpha.to_bits(),
                    scale,
                );
                if self.drawn != Some(key) {
                    self.drawn = Some(key);
                    let matched = gpu.render_scaled(scale, next.map(|list| &**list), pick.alpha);
                    if pick.next.is_some() {
                        self.rate.matched.matched += matched.matched;
                        self.rate.matched.total += matched.total;
                    }
                }
            }
            self.history.drain(..pick.keep_from);
        }
        let menu_vertices = if self.menu.open {
            self.menu.paint(
                &self.settings,
                self.scale.load(Ordering::Relaxed),
                self.widescreen.load(Ordering::Relaxed),
            )
        } else {
            Vec::new()
        };
        gpu.native_options = self.input.native_options();
        for (index, window) in self.windows.iter().enumerate() {
            if window.is_minimized() == Some(true) {
                continue;
            }
            gpu.menu_vertices = menu_vertices.clone();
            gpu.draw(index, window.inner_size())?;
        }
        self.rate.presents += 1;
        let elapsed = self.rate.since.elapsed();
        if self.fps.interpolates() && elapsed >= Duration::from_millis(500) {
            let presents = f64::from(self.rate.presents) / elapsed.as_secs_f64();
            let matched = self.rate.matched;
            let shown = if !self.interpolate {
                format!("{presents:.0} fps, interpolation off (F)")
            } else if let Some(percent) = (matched.matched * 100).checked_div(matched.total) {
                format!("{presents:.0} fps, {percent}% of 3D interpolated")
            } else {
                format!("{presents:.0} fps")
            };
            self.rate = Rate {
                since: Instant::now(),
                presents: 0,
                matched: Matched::default(),
                shown,
            };
            self.update_title();
        }
        Ok(())
    }

    fn window_title(&self) -> String {
        let mut title = match self
            .settings
            .scale
            .is_none()
            .then(|| self.settings.resolution.or(self.menu.monitor))
            .flatten()
        {
            Some(size) => format!("{} - {} x {}", self.title, size.width, size.height),
            None => match self.scale.load(Ordering::Relaxed) {
                1 => self.title.clone(),
                scale => format!("{} - {scale}x resolution", self.title),
            },
        };
        if self.widescreen.load(Ordering::Relaxed) && self.settings.scale.is_some() {
            title = format!("{title} - 16:9");
        }
        if self.speed.is_fast() {
            title = format!("{title} - fast-forward {}x", self.speed.factor());
        }
        if !self.rate.shown.is_empty() {
            title = format!("{title} - {}", self.rate.shown);
        }
        title
    }

    fn update_title(&self) {
        for (index, window) in self.windows.iter().enumerate() {
            window.set_title(&self.output_title(index));
        }
    }

    fn output_title(&self, index: usize) -> String {
        let title = self.window_title();
        match self.view(index) {
            View::Stacked | View::Single => title,
            View::Top => format!("{title} - Top screen"),
            View::Bottom => format!("{title} - Bottom screen"),
        }
    }

    fn request_redraw(&mut self) {
        self.redraw_pending = true;
        for window in &self.windows {
            window.request_redraw();
        }
    }

    /// Plus and minus change fast-forward speed and turn it on.
    /// They are matched by what
    /// the key types, so they work on any keyboard layout (and = counts as
    /// +, being + unshifted on US keyboards), as do the numpad keys.
    fn speed_key(&self, event: &KeyEvent) -> bool {
        let typed = match &event.logical_key {
            Key::Character(text) => text.as_str(),
            _ => "",
        };
        let code = match event.physical_key {
            PhysicalKey::Code(code) => Some(code),
            PhysicalKey::Unidentified(_) => None,
        };
        let factor = self.speed.factor();
        let new_factor = if code == Some(KeyCode::NumpadAdd) || typed == "+" || typed == "=" {
            factor + 1
        } else if code == Some(KeyCode::NumpadSubtract) || typed == "-" {
            factor.saturating_sub(1)
        } else {
            return false;
        };
        self.speed.set_factor(new_factor);
        if !self.speed.is_fast() {
            self.speed.toggle();
        }
        true
    }
}

/// Keys 1-8 select the resolution multiple.
fn scale_key(key: KeyCode) -> Option<u32> {
    Some(match key {
        KeyCode::Digit1 => 1,
        KeyCode::Digit2 => 2,
        KeyCode::Digit3 => 3,
        KeyCode::Digit4 => 4,
        KeyCode::Digit5 => 5,
        KeyCode::Digit6 => 6,
        KeyCode::Digit7 => 7,
        KeyCode::Digit8 => 8,
        _ => return None,
    })
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.windows.is_empty() {
            return;
        }
        self.menu.monitor = event_loop.primary_monitor().map(|monitor| {
            let size = monitor.size();
            settings::Resolution {
                width: size.width,
                height: size.height,
            }
        });
        // Single-screen mode draws at least as many lines as the monitor
        // has (6x for 1080 lines), then shrinks to fit.
        if self.auto_scale
            && let Some(monitor) = event_loop.primary_monitor()
        {
            let scale = monitor.size().height.div_ceil(HEIGHT as u32);
            self.scale
                .store(scale.clamp(1, MAX_SCALE), Ordering::Relaxed);
        }
        // Big enough to show the chosen resolution, within the monitor.
        let scale = self.scale.load(Ordering::Relaxed);
        let extra = extra_columns(self.widescreen.load(Ordering::Relaxed));
        for index in 0..if self.layout == Layout::Split { 2 } else { 1 } {
            let view = self.view(index);
            let height = view.height() as u32;
            let width = view.width(extra) as u32;
            let mut attributes = Window::default_attributes()
                .with_visible(!cfg!(test))
                .with_title(self.output_title(index))
                .with_inner_size(winit::dpi::LogicalSize::new(
                    f64::from(width * 2),
                    f64::from(height * 2),
                ));
            if scale > 2 {
                let mut size = winit::dpi::PhysicalSize::new(width * scale, height * scale);
                if let Some(monitor) = event_loop.primary_monitor() {
                    let limit = monitor.size().height * 9 / 10;
                    if size.height > limit {
                        size = winit::dpi::PhysicalSize::new(limit * width / height, limit);
                    }
                }
                attributes = attributes.with_inner_size(size);
            }
            if self.settings.fullscreen {
                attributes =
                    attributes.with_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
            }
            let window = match event_loop.create_window(attributes) {
                Ok(window) => Arc::new(window),
                Err(error) => {
                    self.error = Some(format!("could not create window: {error}"));
                    event_loop.exit();
                    return;
                }
            };
            self.windows.push(window);
        }
        let views: Vec<View> = (0..self.windows.len())
            .map(|index| self.view(index))
            .collect();
        match pollster::block_on(Gpu::new(&self.windows, &views, self.fps)) {
            Ok(gpu) => self.gpu = Some(gpu),
            Err(error) => {
                self.error = Some(error);
                event_loop.exit();
            }
        }
        self.apply_settings(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(index) = self.windows.iter().position(|window| window.id() == id) else {
            return;
        };
        let touch_window = self.view(index) != View::Top;
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                // Windows replays held keys when focus returns. In particular,
                // a synthetic Alt+Enter or menu key must not toggle the UI.
                if is_synthetic && event.state == ElementState::Pressed {
                    return;
                }
                self.keyboard_event(event_loop, index, &event);
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.alt = modifiers.state().alt_key();
            }
            WindowEvent::CursorMoved { position, .. } if touch_window || self.menu.open => {
                self.cursor = Some(position);
                self.update_touch();
            }
            WindowEvent::CursorLeft { .. } if touch_window || self.menu.open => {
                self.cursor = None;
                self.update_touch();
            }
            WindowEvent::MouseWheel { delta, .. } if self.menu.open => {
                let y = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => y as f64,
                    winit::event::MouseScrollDelta::PixelDelta(point) => point.y,
                };
                if y != 0. {
                    self.menu.buttons(
                        if y > 0. { input::UP } else { input::DOWN },
                        &mut self.settings,
                    );
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } if touch_window || self.menu.open => {
                if state == ElementState::Pressed
                    && let Some(cursor) = self.cursor
                {
                    let size = self.windows[index].inner_size();
                    if self.menu.open {
                        if let Some((x, y)) =
                            settings_menu::point((size.width, size.height), (cursor.x, cursor.y))
                        {
                            let effect = self.menu.click(x, y, &mut self.settings);
                            self.menu_effect(effect, event_loop);
                        }
                        return;
                    }
                    if self.input.native_options() {
                        let extra = self.gpu.as_ref().map_or(0.0, Gpu::display_extra);
                        let point = match self.view(index) {
                            View::Single if self.panel.touchable() => {
                                display_panel_touch(size, cursor, extra)
                            }
                            View::Single => None,
                            view => view.display_touch(size, cursor, extra),
                        };
                        if point.is_some_and(|(x, y)| x < 112 && y >= 168) {
                            self.show_settings();
                            return;
                        }
                    }
                }
                if self.menu.open {
                    return;
                }
                self.pen_down = state == ElementState::Pressed;
                self.update_touch();
            }
            WindowEvent::Focused(false) => {
                self.alt = false;
                self.pressed = 0;
                self.blocked_keyboard.clear();
                self.update_buttons();
                if touch_window {
                    self.pen_down = false;
                    self.cursor = None;
                    self.update_touch();
                }
            }
            WindowEvent::Focused(true) | WindowEvent::Occluded(false) => {
                // A fullscreen swap chain can need rebuilding after Alt+Tab
                // even when its dimensions did not change.
                if let Some(gpu) = &mut self.gpu {
                    gpu.targets[index].occluded = false;
                    gpu.targets[index].reconfigure = true;
                }
                self.drawn = None;
                self.next_present = Instant::now();
                self.request_redraw();
            }
            WindowEvent::Occluded(true) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.targets[index].occluded = true;
                }
            }
            WindowEvent::Resized(_) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.targets[index].reconfigure = true;
                }
                if touch_window {
                    self.update_touch();
                }
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                // Both windows request the same presentation. Draw once so
                // they share a frame and interpolation point.
                if !self.redraw_pending {
                    return;
                }
                self.redraw_pending = false;
                if let Err(error) = self.redraw() {
                    self.error = Some(error);
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_gamepads(event_loop);
        if self.windows.is_empty() {
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + FRAME_TIME / 2));
            return;
        }
        if self.windows.iter().enumerate().all(|(index, window)| {
            window.is_minimized() == Some(true)
                || self
                    .gpu
                    .as_ref()
                    .is_some_and(|gpu| gpu.targets[index].occluded)
        }) {
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(50),
            ));
            return;
        }
        match self.fps {
            Fps::Ds => {
                self.request_redraw();
                event_loop
                    .set_control_flow(ControlFlow::WaitUntil(Instant::now() + FRAME_TIME / 2));
            }
            // Vsync, or nothing, paces the presents.
            Fps::Display | Fps::Uncapped => {
                self.request_redraw();
                event_loop.set_control_flow(ControlFlow::Poll);
            }
            Fps::Cap(rate) => {
                let now = Instant::now();
                if now >= self.next_present {
                    self.next_present = pacing::next_present(self.next_present, now, rate);
                    self.request_redraw();
                }
                event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_present));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nds::gpu2d::Frame;
    use crate::nds::speed::FRAME_TIME;
    use std::path::PathBuf;
    use winit::event_loop::EventLoop;

    #[test]
    fn saved_key_names_are_pinned() {
        let keys = [
            (KeyCode::KeyX, "KeyX"),
            (KeyCode::KeyZ, "KeyZ"),
            (KeyCode::KeyW, "KeyW"),
            (KeyCode::KeyQ, "KeyQ"),
            (KeyCode::KeyS, "KeyS"),
            (KeyCode::KeyA, "KeyA"),
            (KeyCode::ShiftRight, "ShiftRight"),
            (KeyCode::Enter, "Enter"),
            (KeyCode::ArrowRight, "ArrowRight"),
            (KeyCode::ArrowLeft, "ArrowLeft"),
            (KeyCode::ArrowUp, "ArrowUp"),
            (KeyCode::ArrowDown, "ArrowDown"),
            (KeyCode::Tab, "Tab"),
            (KeyCode::Space, "Space"),
            (KeyCode::F1, "F1"),
            (KeyCode::F11, "F11"),
            (KeyCode::Digit1, "Digit1"),
            (KeyCode::Backspace, "Backspace"),
        ];
        for (code, name) in keys {
            assert_eq!(key_name(code), name);
        }
        for name in settings::Bindings::default().keyboard {
            assert!(
                name.is_empty() || keys.iter().any(|(_, known)| *known == name),
                "{name}"
            );
        }
    }

    #[test]
    fn closing_settings_discards_the_paused_presentation_timeline() {
        let input = Arc::new(Input::default());
        let screens = Arc::new(Screens::default());
        let mut app = App::new(
            "Paused settings",
            screens.clone(),
            input.clone(),
            Arc::new(AtomicU32::new(1)),
            Fps::Display,
            Arc::new(Speed::default()),
            Arc::new(AtomicBool::new(false)),
            Arc::new(LoadedOverlays::default()),
            Settings::default(),
            settings::Store::new(PathBuf::new(), Settings::default(), Settings::default()),
        );
        let start = Instant::now();
        screens.publish(1, &Frame::blank(), start);
        app.history.extend(screens.take());
        app.show_settings();
        // The host keeps drawing throughout a long settings visit, even
        // though the guest's last frame still has its pre-pause deadline.
        let paused = start + Duration::from_secs(4);
        app.timeline.pick(&[app.history[0].time()], paused);
        screens.publish(2, &Frame::blank(), start + FRAME_TIME);
        app.pressed = input::B;
        app.pad_pressed = input::B;
        app.pen_down = true;
        app.pad_cursor.touching = true;
        app.close_settings();
        assert!(!app.menu.open);
        assert!(app.history.is_empty());
        assert!(screens.take().is_empty());
        assert_eq!((app.pressed, app.pad_pressed), (0, 0));
        assert!(!app.pen_down && !app.pad_cursor.touching);
        assert_eq!(input.buttons(), 0);
        assert!(!input.wait_for_ui());
        // Resumed frames must be displayed immediately rather than waiting
        // for the clock to crawl across the four-second gap.
        screens.publish(3, &Frame::blank(), paused + FRAME_TIME);
        screens.publish(4, &Frame::blank(), paused + FRAME_TIME * 2);
        app.history.extend(screens.take());
        let times: Vec<_> = app.history.iter().map(Published::time).collect();
        let pick = app.timeline.pick(&times, paused + FRAME_TIME * 3);
        assert_eq!(app.history[pick.shown].number, 4);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows desktop and graphics adapter"]
    fn pc_settings_switch_layouts_and_return_without_game_input() {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        struct Smoke;
        impl ApplicationHandler for Smoke {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                let path = PathBuf::from("target/pc-settings-window-smoke.json");
                let input = Arc::new(Input::default());
                let screens = Arc::new(Screens::default());
                screens.publish(1, &Frame::blank(), Instant::now());
                let mut app = App::new(
                    "PC settings smoke",
                    screens,
                    input.clone(),
                    Arc::new(AtomicU32::new(1)),
                    Fps::Ds,
                    Arc::new(Speed::default()),
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(LoadedOverlays::default()),
                    Settings::default(),
                    settings::Store::new(path.clone(), Settings::default(), Settings::default()),
                );
                app.resumed(event_loop);
                assert!(app.error.is_none(), "{:?}", app.error);
                input.set_buttons(input::A);
                input.set_touch(Some((20, 30)));
                app.show_settings();
                assert_eq!(input.buttons(), 0);
                assert_eq!(input.touch_sample(), 0);
                for layout in [Layout::Single, Layout::Split, Layout::Stacked] {
                    app.settings.layout = layout;
                    app.menu_effect(Effect::Changed, event_loop);
                    assert_eq!(app.layout, layout);
                    assert_eq!(
                        app.windows.len(),
                        if layout == Layout::Split { 2 } else { 1 }
                    );
                    assert!(app.menu.open);
                    assert_eq!(input.buttons(), 0);
                    app.redraw().unwrap();
                    let gpu = app.gpu.as_ref().unwrap();
                    assert_eq!(gpu.targets[0].view, app.view(0));
                    assert!(!gpu.menu_vertices.is_empty());
                }
                app.settings.scale = None;
                app.settings.resolution = Some(settings::Resolution {
                    width: 1417,
                    height: 907,
                });
                app.settings.widescreen = true;
                app.menu_effect(Effect::Changed, event_loop);
                assert_eq!(app.gpu.as_ref().unwrap().render_size, Some((1417, 907)));
                app.settings.scale = Some(3);
                app.settings.widescreen = true;
                app.settings.smart_bottom = false;
                app.settings.fast_forward = true;
                app.settings.speed = 5;
                app.settings.interpolate = true;
                app.menu_effect(Effect::Changed, event_loop);
                assert_eq!(app.scale.load(Ordering::Relaxed), 3);
                assert!(app.widescreen.load(Ordering::Relaxed));
                assert_eq!(app.speed.current(), 5);
                assert!(input.gpu_requested());
                assert_eq!(app.fps, Fps::Display);
                app.menu_effect(Effect::Close, event_loop);
                assert!(!app.menu.open);
                assert_eq!(input.buttons(), 0);
                assert_eq!(input.touch_sample(), 0);
                assert_eq!(Settings::load(&path).unwrap(), app.settings);
                app.settings.fullscreen = false;
                app.apply_settings(event_loop);
                let id = app.windows[0].id();
                for _ in 0..3 {
                    app.toggle_fullscreen(0);
                    assert!(matches!(
                        app.windows[0].fullscreen(),
                        Some(winit::window::Fullscreen::Borderless(_))
                    ));
                    app.alt = true;
                    app.pressed = input::A;
                    app.blocked_keyboard.push(KeyCode::KeyX);
                    app.window_event(event_loop, id, WindowEvent::Focused(false));
                    assert!(!app.alt);
                    assert_eq!(input.buttons(), 0);
                    assert!(app.blocked_keyboard.is_empty());
                    app.window_event(event_loop, id, WindowEvent::Occluded(true));
                    assert!(app.gpu.as_ref().unwrap().targets[0].occluded);
                    app.redraw().unwrap();
                    app.window_event(event_loop, id, WindowEvent::Focused(true));
                    let target = &app.gpu.as_ref().unwrap().targets[0];
                    assert!(!target.occluded && target.reconfigure);
                    assert!(app.redraw_pending);
                    app.redraw().unwrap();
                    assert!(!app.gpu.as_ref().unwrap().targets[0].reconfigure);
                    app.toggle_fullscreen(0);
                    assert!(app.windows[0].fullscreen().is_none());
                }
                std::fs::remove_file(path).unwrap();
                event_loop.exit();
            }
            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }
        let event_loop = EventLoop::builder().with_any_thread(true).build().unwrap();
        event_loop.run_app(&mut Smoke).unwrap();
    }
}
