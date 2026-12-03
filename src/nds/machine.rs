//! Runs the recompiled ARM9 code: loads the game library, sets up memory as
//! the DS boot process leaves it, and services every `rt_*` hook.
//!
//! Generated code calls back into the host while host code calls into
//! generated code, so the machine is reached through the raw pointer stored
//! in `Cpu::runtime`. Functions that call into generated code take the CPU
//! pointer and only borrow the machine between those calls.
//!
//! # Aliasing
//!
//! The CPU state and the machine are two heap objects leaked at boot, so
//! raw pointers to them stay valid for the rest of the process. Generated
//! code reads and writes the CPU through its pointer, and reaches the
//! machine through the host callbacks. The `unsafe` blocks that turn these
//! pointers into references rely on these rules:
//!
//! - A borrow of the machine (`machine`, `get`) ends before anything that
//!   can run guest code or borrow the machine again: `call_any`,
//!   `call_target`, interrupt delivery, thread switches.
//! - A borrow of the CPU ends before anything that can reach the CPU
//!   another way: the calls above, the host callbacks, and the machine's
//!   memory accesses (a FIFO write records `lr` through `Machine::cpu`).
//!   Registers needed after such a call are copied out before it, and
//!   results are written through a fresh borrow after it.
//! - Finding the machine reads `Cpu::runtime`, so the machine is borrowed
//!   before the CPU, never while a borrow of the CPU is still to be used.
//! - References are always taken from the two pointers made at boot (or
//!   copies of them), never from another reference, so ending one borrow
//!   never invalidates a pointer that is kept.
//! - The page tables point into `memory::Ram` buffers, which never move.
//! - One host thread runs guest code at a time (see `threads`), so the
//!   borrows of different threads never overlap. The wall-clock watchdog
//!   in `boot` is the exception: it reads the machine to write a report,
//!   then ends the process.

use super::backup::{self, Backup};
use super::card::{self, Card};
use super::cpu::{Banks, Cpu, MODE_IRQ, MODE_SVC, MODE_SYSTEM};
use super::field_menu::{self, FieldMenu};
use super::firmware::{self, Firmware};
use super::gpu2d::{self, Frame};
use super::input::Input;
use super::io::{self, Effect, Io};
use super::memory::Memory;
use super::sound::{AudioQueue, Sound};
use super::speed::{self, KeyRepeat, Pace, Speed, Step};
use crate::Result;
use crate::importer::code::CodeManifest;
use crate::recomp::program::{ModuleId, Program};
use libloading::Library;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

mod arm7;
mod bios;
mod boot;
mod host;
mod report;
mod startup;

pub use boot::boot;
use boot::overlay_signatures;
pub(super) use host::{
    host_mcr, host_mrc, host_read_psr, host_swi, host_undefined, host_write_psr,
};
use report::Runs;

type GeneratedFunction = unsafe extern "C" fn(*mut Cpu);

/// Must match `Gen5FunctionEntry` in `gen5rt.h`.
#[repr(C)]
struct FunctionEntry {
    module: u16,
    thumb: u16,
    address: u32,
    function: GeneratedFunction,
}

/// Must match `Gen5Host` in `gen5host.c`.
#[repr(C)]
struct Host {
    read8: extern "C" fn(*mut Cpu, u32) -> u32,
    read16: extern "C" fn(*mut Cpu, u32) -> u32,
    read32: extern "C" fn(*mut Cpu, u32) -> u32,
    write8: extern "C" fn(*mut Cpu, u32, u32),
    write16: extern "C" fn(*mut Cpu, u32, u32),
    write32: extern "C" fn(*mut Cpu, u32, u32),
    call: extern "C" fn(*mut Cpu, u32),
    jump: extern "C" fn(*mut Cpu, u32, u32),
    swi: extern "C" fn(*mut Cpu, u32, u32),
    mcr: extern "C" fn(*mut Cpu, u32, u32, u32, u32, u32, u32),
    mrc: extern "C" fn(*mut Cpu, u32, u32, u32, u32, u32) -> u32,
    read_psr: extern "C" fn(*mut Cpu, u32) -> u32,
    write_psr: extern "C" fn(*mut Cpu, u32, u32, u32),
    exception_return: extern "C" fn(*mut Cpu, u32),
    undefined: extern "C" fn(*mut Cpu, u32, u32),
    hle: extern "C" fn(*mut Cpu, u32),
    tick: extern "C" fn(*mut Cpu),
    stack_mismatch: extern "C" fn(*mut Cpu, u32, u32),
}

#[derive(Debug, Clone, Copy)]
struct Target {
    module: u16,
    thumb: bool,
    function: GeneratedFunction,
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Call {
        target: u32,
        lr: u32,
    },
    Jump {
        target: u32,
        from: u32,
    },
    Swi(u32),
    Irq(u32),
    Read {
        address: u32,
        value: u32,
    },
    Write {
        address: u32,
        value: u32,
    },
    Cp15 {
        crn: u32,
        crm: u32,
        opc2: u32,
        value: u32,
    },
    Psr {
        value: u32,
        fields: u32,
    },
    FifoSend(u32),
    StackMismatch {
        function: u32,
        entry_sp: u32,
        sp: u32,
    },
    Interpret {
        target: u32,
        lr: u32,
    },
    /// A request the ARM7 stand-in acknowledged without doing anything.
    Unhandled {
        tag: u32,
        command: u32,
    },
    Backup {
        command: u32,
        offset: u32,
        length: u32,
        result: u32,
    },
}

/// Receives each frame number, both screens, and when the frame is due on
/// screen (when the game moves on to the next frame; now, when not paced).
pub type FrameSink = Box<dyn FnMut(u64, &Frame, Instant) + Send>;

pub struct Options {
    pub auto_continue: bool,
    /// Stop after this many frames (vertical blanks).
    pub max_frames: u64,
    /// Stop with a report after this much wall-clock time (0: no limit).
    pub seconds: u64,
    /// Called with each frame at the start of vertical blank.
    pub on_frame: Option<FrameSink>,
    /// Render every Nth frame, plus the final frame; 0 renders only the final frame.
    /// Display capture still runs every frame because the game can read its output.
    pub render_every: u64,
    /// Headless input scheduling, independent of screenshot rendering.
    pub on_vblank: Option<Box<dyn FnMut(u64) + Send>>,
    /// Buttons and touch screen, read once per frame.
    pub input: Option<Arc<Input>>,
    /// Where mixed sound goes, if anyone listens.
    pub audio: Option<Arc<AudioQueue>>,
    /// The resolution multiple frames are drawn at. Above 1, frames carry
    /// a `ScaledFrame` for a GPU renderer instead of pixels; GEN5_GPU=1 asks
    /// for that at 1 too. It can change while the game runs.
    pub scale: Arc<AtomicU32>,
    /// Always hand frames to a GPU renderer, at any scale: the window needs
    /// the 3D list to draw frames between game frames.
    pub gpu: bool,
    /// Draw the top screen 16:9, showing more of the 3D scene to the left
    /// and right (`Geometry::wide`). Frames then go to a GPU renderer at
    /// any scale. It can change while the game runs.
    pub widescreen: Arc<AtomicBool>,
    /// Fast-forward, which can change while the game runs; `None` runs
    /// at normal speed.
    pub speed: Option<Arc<Speed>>,
    /// Hold the game to the DS frame rate (times the fast-forward factor)
    /// in real time, as the window does. Headless runs leave it off and
    /// run as fast as they can.
    pub real_time: bool,
    /// Where to keep the overlays in RAM and whether the field menu is
    /// open, brought up to date every frame, for telling scenes apart
    /// (single-screen mode raises the bottom screen in battles and menus).
    pub overlays: Option<Arc<LoadedOverlays>>,
}

/// The ARM9 overlays in RAM, sorted by number, whether the field menu (the
/// X menu) is open, and what the bottom screen shows, as of the last frame.
#[derive(Default)]
pub struct LoadedOverlays {
    ids: std::sync::Mutex<Vec<u16>>,
    field_menu: AtomicBool,
    /// `BottomScreen::pack`.
    bottom: AtomicU32,
}

/// Which engine draws the bottom screen, and the layers it shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BottomScreen {
    /// POWCNT1 puts engine A (the one with 3D) on the bottom screen, as the
    /// game does for screens played there: the naming keyboard, the party,
    /// the bag.
    pub engine_a: bool,
    /// DISPCNT bits 8-12 of that engine: BG0-BG3 and sprites.
    pub layers: u8,
}

impl BottomScreen {
    /// BG `n` (0-3) is on.
    pub fn shows_bg(self, n: u8) -> bool {
        self.layers & (1 << n) != 0
    }

    fn read(io: &Io) -> Self {
        let engine_a = io.get16(0x0400_0304) & 0x8000 == 0;
        let dispcnt = io.get32(if engine_a { 0x0400_0000 } else { 0x0400_1000 });
        Self {
            engine_a,
            layers: ((dispcnt >> 8) & 0x1F) as u8,
        }
    }

    fn pack(self) -> u32 {
        u32::from(self.engine_a) << 8 | u32::from(self.layers)
    }

    fn unpack(packed: u32) -> Self {
        Self {
            engine_a: packed & 0x100 != 0,
            layers: packed as u8 & 0x1F,
        }
    }
}

impl LoadedOverlays {
    pub fn get(&self) -> Vec<u16> {
        self.ids.lock().map(|ids| ids.clone()).unwrap_or_default()
    }

    fn set(&self, ids: &[u16]) {
        if let Ok(mut current) = self.ids.lock() {
            current.clear();
            current.extend_from_slice(ids);
        }
    }

    /// Whether the field menu, or a screen opened from it, is up.
    pub fn field_menu(&self) -> bool {
        self.field_menu.load(Ordering::Relaxed)
    }

    pub fn bottom_screen(&self) -> BottomScreen {
        BottomScreen::unpack(self.bottom.load(Ordering::Relaxed))
    }
}

pub struct Machine {
    cpu: *mut Cpu,
    pub memory: Memory,
    pub io: Io,
    pub banks: Banks,
    cp15_control: u32,
    cp15_dtcm: u32,
    cp15_itcm: u32,
    functions: HashMap<u32, Vec<Target>>,
    overlays: HashMap<u16, (u32, Vec<u8>)>,
    events: VecDeque<Event>,
    /// Calls, jumps and interpreter entries only, which the full history
    /// loses among interrupt and PSR events.
    control: VecDeque<Event>,
    calls: u64,
    poll: (u32, u64),
    /// Set by the IRQ handler's thread switch; done after the interrupt.
    pub(super) pending_switch: Option<u32>,
    /// Runtime callbacks since boot; display time advances with them.
    activity: u64,
    card: Card,
    /// Words the ARM9 sent through the IPC FIFO, with the caller's lr.
    fifo_sent: Runs<(u32, u32)>,
    /// Replies the ARM7 stand-in sent, as (tag, data).
    fifo_replies: Runs<(u32, u32)>,
    /// Where the ARM7 stand-in is in its side of the IPC protocol.
    arm7: arm7::Arm7,
    /// The ARM7's sound driver and the sound hardware.
    sound: Sound,
    /// The frame the sound was last run up to.
    sound_frame: u64,
    /// Real time per frame, for pacing and fast-forward.
    pace: Option<Pace>,
    /// Keeps menu key repeat at normal speed while fast-forwarding, and
    /// tells when held keys in a menu away from the field call for normal
    /// speed.
    key_repeat: KeyRepeat,
    backup: Backup,
    firmware: Firmware,
    options: Options,
    /// The last frame handed to `Options::on_frame`.
    presented: u64,
    /// Where each frame's host time went, for the report.
    timing: FrameTiming,
    /// GEN5_PROFILE=path: render every frame, as the window does, even
    /// headless, and write each frame's host times (ms) to `path` as CSV.
    profile: Option<fs::File>,
    /// GEN5_GPU=1: frames for the GPU renderer even at scale 1.
    force_gpu: bool,
    /// GEN5_SP_LIMIT: stop when a call is made with the system-mode stack
    /// pointer above this, to catch code that pops more than it pushed.
    sp_limit: Option<u32>,
    /// The overlays in RAM at the last frame, when anyone asks for them.
    loaded: Vec<u16>,
    /// Words that tell each overlay is in RAM (`overlay_signatures`).
    signatures: Vec<(u16, Vec<(u32, u32)>)>,
    /// Where the game keeps the state of its field menu, when its code was
    /// recognised.
    field_menu: Option<FieldMenu>,
    /// Whether the field menu was open at the last frame.
    field_menu_open: bool,
    /// The field events running at the last frame, for GEN5_OVERLAY_LOG.
    event_chain: Vec<u32>,
    /// The bottom screen's engine and layers at the last frame.
    bottom: BottomScreen,
    /// Starting through the Continue menu (`GEN5_AUTO_CONTINUE`).
    startup: startup::Continue,
    /// GEN5_OVERLAY_LOG=path: each frame the overlays in RAM change, the
    /// frame number and the overlays loaded and unloaded, each frame the
    /// field menu opens or closes, and each frame the bottom screen changes
    /// engine or layers.
    overlay_log: Option<fs::File>,
    _library: Library,
}

/// Host time per frame: game code (and everything else between frames), 3D
/// rendering, 2D rendering, display capture and sound. Waiting for the frame
/// pace is not counted.
#[derive(Default)]
struct FrameTiming {
    /// When the previous frame's work ended.
    last: Option<Instant>,
    frames: u64,
    game: Duration,
    three_d: Duration,
    two_d: Duration,
    capture: Duration,
    sound: Duration,
    /// Frames whose work took longer than a DS frame.
    slow: u64,
    worst: (Duration, u64),
}

impl FrameTiming {
    fn describe(&self) -> String {
        let n = self.frames.max(1) as u32;
        let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(n);
        format!(
            "host time per frame over {} frames: game {:.2} ms, 3D {:.2} ms, 2D {:.2} ms, capture {:.2} ms, sound {:.2} ms; {} frames over 16.7 ms, worst {:.1} ms at frame {}",
            self.frames,
            ms(self.game),
            ms(self.three_d),
            ms(self.two_d),
            ms(self.capture),
            ms(self.sound),
            self.slow,
            self.worst.0.as_secs_f64() * 1000.0,
            self.worst.1
        )
    }
}

/// The exit code after [`Machine::stop`], so scripts can tell a stopped game
/// from a run that finished (0) or could not start (1).
pub const STOP_EXIT_CODE: i32 = 3;
const EVENT_HISTORY: usize = 400;
const ACTIVITY_PER_LINE: u64 = 32;
/// Backward branches between `rt_tick` calls.
const LOOP_BUDGET: u32 = 2000;

/// `OSSystemWork::vblankCount`, kept by the ARM7.
const VBLANK_COUNT: u32 = 0x027F_FC3C;
/// X and Y buttons, and the latest touch sample, from the ARM7.
const BUTTON_XY: u32 = 0x027F_FFA8;
const POLL_LIMIT: u64 = 20_000_000;
const WAIT_LIMIT_FRAMES: u64 = 600;

/// The machine a CPU belongs to.
///
/// # Safety
/// `cpu` must be the CPU of a booted machine, and the borrow must follow
/// the aliasing rules in the module docs.
unsafe fn machine<'a>(cpu: *mut Cpu) -> &'a mut Machine {
    // SAFETY: the caller's CPU belongs to a booted machine, which
    // `runtime` points at and which is never freed.
    unsafe { &mut *((*cpu).runtime as *mut Machine) }
}

/// The machine a CPU belongs to, for the interpreter and thread switches.
///
/// # Safety
/// As for `machine`.
pub(super) unsafe fn get<'a>(cpu: *mut Cpu) -> &'a mut Machine {
    // SAFETY: the caller upholds the same contract.
    unsafe { machine(cpu) }
}

impl Machine {
    /// The hook observes the original Options state without changing guest registers or memory.
    pub(super) fn observe_options(&mut self) {
        let state = self.cpu().r[1];
        if (0x0200_0000..0x0240_0000).contains(&state)
            && self.read32(state) == 0
            && let Some(input) = &self.options.input
        {
            input.mark_native_options(self.io.frame);
        }
    }
    /// The current display frame.
    pub(super) fn frame(&self) -> u64 {
        self.io.frame
    }

    fn record(&mut self, event: Event) {
        if matches!(
            event,
            Event::Call { .. } | Event::Jump { .. } | Event::Interpret { .. }
        ) {
            if self.control.len() == EVENT_HISTORY {
                self.control.pop_front();
            }
            self.control.push_back(event);
        }
        if self.events.len() == EVENT_HISTORY {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// The CPU's registers, for the machine's own records and checks.
    fn cpu(&self) -> &Cpu {
        // SAFETY: the CPU is leaked at boot, and machine methods run only
        // while no other code holds a mutable borrow of it.
        unsafe { &*self.cpu }
    }

    // --- Memory access for host code (BIOS functions, DMA) -------------

    pub fn read8(&mut self, address: u32) -> u32 {
        match self.memory.byte(address, false) {
            // SAFETY: a mapped address points into a `Ram` buffer, with the
            // rest of its page after it.
            Some(byte) => u32::from(unsafe { *byte }),
            None => self.read_slow(address, 1),
        }
    }

    pub fn read16(&mut self, address: u32) -> u32 {
        let address = address & !1;
        match self.memory.byte(address, false) {
            // SAFETY: as in `read8`; the address is aligned, so the access stays
            // in its page.
            Some(byte) => u32::from(unsafe { (byte as *const u16).read_unaligned() }),
            None => self.read_slow(address, 2),
        }
    }

    pub fn read32(&mut self, address: u32) -> u32 {
        let address = address & !3;
        match self.memory.byte(address, false) {
            // SAFETY: as in `read8`; the address is aligned, so the access stays
            // in its page.
            Some(byte) => unsafe { (byte as *const u32).read_unaligned() },
            None => self.read_slow(address, 4),
        }
    }

    pub fn write8(&mut self, address: u32, value: u32) {
        match self.memory.byte(address, true) {
            // SAFETY: as in `read8`.
            Some(byte) => unsafe { *byte = value as u8 },
            None => self.write_slow(address, 1, value),
        }
    }

    pub fn write16(&mut self, address: u32, value: u32) {
        let address = address & !1;
        match self.memory.byte(address, true) {
            // SAFETY: as in `read8`; the address is aligned, so the access stays
            // in its page.
            Some(byte) => unsafe { (byte as *mut u16).write_unaligned(value as u16) },
            None => self.write_slow(address, 2, value),
        }
    }

    pub fn write32(&mut self, address: u32, value: u32) {
        let address = address & !3;
        match self.memory.byte(address, true) {
            // SAFETY: as in `read8`; the address is aligned, so the access stays
            // in its page.
            Some(byte) => unsafe { (byte as *mut u32).write_unaligned(value) },
            None => self.write_slow(address, 4, value),
        }
    }

    fn is_io(address: u32) -> bool {
        (0x0400_0000..0x0400_2000).contains(&address)
            || (io::IPCFIFORECV..io::IPCFIFORECV + 4).contains(&address)
            || (card::DATA..card::DATA + 4).contains(&address)
    }

    fn read_slow(&mut self, address: u32, size: u32) -> u32 {
        if address & !3 == card::DATA {
            let word = self.card.next_word();
            if !self.card.has_data() {
                self.finish_card_transfer();
            }
            return word;
        }
        if Self::is_io(address) {
            self.tick();
            let value = self.io.read(address, size);
            if self.poll.0 == address {
                self.poll.1 += 1;
                if self.poll.1 > POLL_LIMIT {
                    self.stop(&format!(
                        "stuck polling I/O register 0x{address:08X} (last value 0x{value:X})"
                    ));
                }
            } else {
                self.arm7_tick();
                self.poll = (address, 1);
                self.record(Event::Read { address, value });
            }
            return value;
        }
        // GBA slot and unmapped space read as open bus.
        if (0x0800_0000..0x0B00_0000).contains(&address) {
            return if size == 1 {
                0xFF
            } else {
                0xFFFF_FFFF >> (32 - 8 * size)
            };
        }
        0
    }

    /// Advance display time with runtime activity, so code that busy-waits
    /// without polling the display still sees lines and frames go by.
    pub(super) fn tick(&mut self) {
        self.activity += 1;
        if self.activity.is_multiple_of(ACTIVITY_PER_LINE) {
            let frame = self.io.frame;
            self.io.set_line(self.io.line + 1);
            self.present();
            if self.io.frame != frame && self.io.frame >= self.options.max_frames {
                let frames = self.io.frame;
                self.finish(&format!("reached frame {frames}"));
            }
        }
    }

    /// Render and hand over the frame if a new one has started.
    fn present(&mut self) {
        if self.io.frame == self.presented {
            return;
        }
        self.presented = self.io.frame;
        if let Some(input) = &self.options.input {
            input.set_frame(self.presented);
            if input.wait_for_ui() {
                if let Some(pace) = &mut self.pace {
                    pace.reset();
                }
                self.timing.last = None;
            }
        }
        if let Some(history) = &mut self.backup.history
            && let Err(error) =
                history.capture(self.presented, &self.backup.data, &self.firmware.data)
        {
            self.stop(&format!("debug save history: {error}"));
        }
        // The ARM7 counts vertical blanks for OS_GetVBlankCount.
        let count = self.read32(VBLANK_COUNT);
        self.write32(VBLANK_COUNT, count.wrapping_add(1));
        let buttons = self
            .options
            .input
            .as_ref()
            .map_or(0, |input| input.buttons());
        let normal = self.key_repeat.wants_normal_speed(buttons);
        let step = self.pace.as_mut().map(|pace| pace.start(normal));
        if let Some(input) = &self.options.input {
            let (keys, button_xy) = (input.keyinput(), input.button_xy());
            self.io.set16(io::KEYINPUT, keys);
            self.write16(BUTTON_XY, u32::from(button_xy));
        }
        self.key_repeat.frame(&mut self.memory.main, step.as_ref());
        let start = Instant::now();
        let game = self.timing.last.map_or(Duration::ZERO, |last| start - last);
        self.io.geometry.take_render_time();
        let mut shared = gpu2d::FrameCache::default();
        gpu2d::capture_with(&mut self.io, &mut self.memory, &mut shared);
        let captured = Instant::now();
        let capture_3d = self.io.geometry.take_render_time();
        self.advance_sound(step.filter(Step::is_fast));
        let sounded = Instant::now();
        // GEN5_3D_TRACE=first[-last][:path] describes the 3D lists started
        // after those frames: every polygon, whether it was kept, and box
        // tests. A range writes one file per list, with the frame appended.
        if let Some(crate::env::Trace3d { first, last, path }) = &crate::env::get().trace_3d {
            let (first, last) = (*first, *last);
            if (first..=last).contains(&self.presented) {
                self.io.geometry.trace_next = true;
            }
            if let Some(mut text) = self.io.geometry.traced.take() {
                // The palettes the kept polygons use, as the rasterizer reads them.
                let mut palettes = std::collections::BTreeSet::new();
                for line in text.lines().filter(|line| line.starts_with("kept")) {
                    let field = |name: &str| {
                        let at = line.find(name)? + name.len();
                        u32::from_str_radix(line.get(at..at + 8)?.trim_end_matches(':').trim(), 16)
                            .ok()
                    };
                    if let (Some(texture), Some(palette)) = (field("tex "), field("pal ")) {
                        palettes.insert(((texture >> 26) & 7, palette));
                    }
                }
                for (format, palette) in palettes {
                    if format == 0 || format == 7 {
                        continue;
                    }
                    let base = palette as usize * if format == 2 { 8 } else { 16 };
                    let colors: Vec<String> = (0..16)
                        .map(|index| {
                            let color = self
                                .memory
                                .vram
                                .read16(super::vram::Region::TexturePalette, base + index * 2);
                            format!("{color:04X}")
                        })
                        .collect();
                    let _ = writeln!(
                        text,
                        "palette {palette:04X} format {format}: {}",
                        colors.join(" ")
                    );
                }
                let path = if first == last {
                    path.clone()
                } else {
                    let mut numbered = path.clone().into_os_string();
                    numbered.push(format!(".{}", self.presented));
                    numbered.into()
                };
                let _ = std::fs::write(path, text);
            }
        }
        // GEN5_STOP_FILE: stop with a report once this file exists, to see
        // what a long-running session is doing.
        if self.presented.is_multiple_of(60)
            && let Some(path) = &crate::env::get().stop_file
            && path.exists()
        {
            let _ = fs::remove_file(path);
            self.finish("stop file found");
        }
        if let Some(on_vblank) = &mut self.options.on_vblank {
            on_vblank(self.presented);
        }
        self.track_overlays();
        // GEN5_SCREEN_RANGE=first-last:every adds denser screenshots in one
        // stretch of a long run.
        let in_range = crate::env::get().screen_range.is_some_and(|range| {
            (range.first..=range.last).contains(&self.presented)
                && self.presented.is_multiple_of(range.every.max(1))
        });
        // Fast-forwarding in a window, only about one frame per DS frame
        // of real time is shown.
        let shown = match (&mut self.pace, &step) {
            (Some(pace), Some(step)) => pace.show(step),
            _ => true,
        };
        let render = self.presented == self.options.max_frames
            || in_range
            || shown
                && self.options.render_every != 0
                && self.presented.is_multiple_of(self.options.render_every);
        let rendered_start = Instant::now();
        // Lists from now on are culled for the current setting.
        self.io.geometry.wide = self.options.widescreen.load(Ordering::Relaxed);
        let scaled = self.options.scale.load(Ordering::Relaxed) > 1
            || self.force_gpu
            || self.options.gpu
            || self
                .options
                .input
                .as_ref()
                .is_some_and(|input| input.gpu_requested())
            || self.io.geometry.wide;
        let frame =
            (render && self.options.on_frame.is_some() || self.profile.is_some()).then(|| {
                if self.startup.active() {
                    gpu2d::Frame::blank()
                } else if scaled {
                    gpu2d::Frame {
                        top: Vec::new(),
                        bottom: Vec::new(),
                        scaled: Some(Box::new(gpu2d::render_scaled(&self.io, &self.memory))),
                    }
                } else {
                    gpu2d::render_with(&self.io, &self.memory, &mut shared)
                }
            });
        let rendered = Instant::now();
        let render_3d = self.io.geometry.take_render_time();
        let timing = &mut self.timing;
        if timing.last.is_some() {
            let work =
                game + (captured - start) + (sounded - captured) + (rendered - rendered_start);
            timing.frames += 1;
            timing.game += game;
            timing.three_d += capture_3d + render_3d;
            timing.capture += (captured - start).saturating_sub(capture_3d);
            timing.sound += sounded - captured;
            timing.two_d += (rendered - rendered_start).saturating_sub(render_3d);
            timing.slow += u64::from(work > speed::FRAME_TIME);
            if work > timing.worst.0 {
                timing.worst = (work, self.presented);
            }
            if let Some(file) = &mut self.profile {
                let ms = |d: Duration| d.as_secs_f64() * 1000.0;
                let _ = writeln!(
                    file,
                    "{},{:.3},{:.3},{:.3},{:.3},{:.3},{}",
                    self.presented,
                    ms(game),
                    ms(capture_3d + render_3d),
                    ms((rendered - rendered_start).saturating_sub(render_3d)),
                    ms((captured - start).saturating_sub(capture_3d)),
                    ms(sounded - captured),
                    self.io.geometry.displayed_polygons()
                );
            }
        }
        let deadline = match (&mut self.pace, &step) {
            (Some(pace), Some(step)) => pace.deadline(step),
            _ => Instant::now(),
        };
        if render && let (Some(frame), Some(on_frame)) = (&frame, &mut self.options.on_frame) {
            on_frame(self.presented, frame, deadline);
        }
        if let Some(pace) = &self.pace {
            pace.wait();
        }
        self.timing.last = Some(Instant::now());
    }

    fn write_slow(&mut self, address: u32, size: u32, value: u32) {
        if !Self::is_io(address) {
            return;
        }
        self.poll = (0, 0);
        self.record(Event::Write { address, value });
        match self.io.write(address, size, value) {
            Some(Effect::Dma(channel)) => self.run_dma(channel),
            Some(Effect::FifoSend(word)) => {
                self.record(Event::FifoSend(word));
                self.arm7_fifo(word);
            }
            Some(Effect::Sync(value)) => self.arm7_sync(value),
            None => {}
        }
        if address < io::VRAMCNT + 10 && address + size > io::VRAMCNT {
            self.update_vram_mapping();
        }
        if address & !3 == card::ROMCTRL && size == 4 && value & card::ROMCTRL_BUSY != 0 {
            self.start_card_transfer(value);
        }
        if (address..address + size).contains(&card::AUXSPIDATA) {
            self.backup_spi_transfer();
        }
    }

    /// A byte written to AUXSPIDATA goes out on the card's SPI bus at once,
    /// and the byte read back replaces it.
    fn backup_spi_transfer(&mut self) {
        let control = self.io.get16(card::AUXSPICNT);
        let spi = card::AUXSPICNT_ENABLE | card::AUXSPICNT_SPI;
        if control & spi != spi {
            return;
        }
        let value = self.io.get8(card::AUXSPIDATA);
        let hold = control & card::AUXSPICNT_HOLD != 0;
        let reply = self.card.spi.transfer(value, hold);
        self.io.set16(card::AUXSPIDATA, u16::from(reply));
    }

    /// VRAMCNT changed: remap the banks (0x04000247 is WRAMCNT, not a bank).
    fn update_vram_mapping(&mut self) {
        let mut control = [0; 9];
        for (bank, value) in control.iter_mut().enumerate() {
            let offset = if bank < 7 { bank } else { bank + 1 };
            *value = self.io.get8(io::VRAMCNT + offset as u32);
        }
        if control != self.memory.vram.control {
            self.memory.vram.control = control;
            self.memory.vram.update();
            self.memory.remap_vram();
        }
    }

    fn start_card_transfer(&mut self, control: u32) {
        let command: [u8; 8] =
            std::array::from_fn(|index| self.io.get8(card::COMMAND + index as u32));
        if let Err(unsupported) = self.card.start(command, control) {
            self.stop(&format!("unsupported {unsupported}"));
        }
        if !self.card.has_data() {
            self.finish_card_transfer();
            return;
        }
        self.io.set32(card::ROMCTRL, control | card::ROMCTRL_READY);
        // A DMA channel waiting on the card takes the whole block.
        for channel in 0..4 {
            let base = io::DMA_BASE + 12 * channel;
            let dma = self.io.get32(base + 8);
            if dma & 0x8000_0000 == 0 || (dma >> 27) & 7 != 5 {
                continue;
            }
            let mut destination = self.io.get32(base + 4);
            let step = match (dma >> 21) & 3 {
                0 | 3 => 4_u32,
                1 => 4_u32.wrapping_neg(),
                _ => 0,
            };
            while self.card.has_data() {
                let word = self.card.next_word();
                self.write32(destination, word);
                destination = destination.wrapping_add(step);
            }
            if dma & (1 << 25) == 0 {
                self.io.set32(base + 8, dma & !0x8000_0000);
            }
            if dma & (1 << 30) != 0 {
                self.io.raise(1 << (8 + channel));
            }
            self.finish_card_transfer();
            return;
        }
    }

    fn finish_card_transfer(&mut self) {
        let control = self.io.get32(card::ROMCTRL) & !(card::ROMCTRL_BUSY | card::ROMCTRL_READY);
        self.io.set32(card::ROMCTRL, control);
        // AUXSPICNT bit 14: transfer-complete interrupt.
        if self.io.get16(0x0400_01A0) & 0x4000 != 0 {
            self.io.raise(1 << 19);
        }
    }

    fn run_dma(&mut self, channel: usize) {
        let base = io::DMA_BASE + 12 * channel as u32;
        let mut source = self.io.get32(base);
        let mut destination = self.io.get32(base + 4);
        let control = self.io.get32(base + 8);
        let words = control & (1 << 26) != 0;
        let unit: i32 = if words { 4 } else { 2 };
        let mut count = control & 0x1F_FFFF;
        if count == 0 {
            count = 0x20_0000;
        }
        let step = |mode: u32| match mode {
            0 | 3 => unit,
            1 => -unit,
            _ => 0,
        };
        let destination_step = step((control >> 21) & 3);
        let source_step = step((control >> 23) & 3);
        // Display lists go to the geometry FIFO by DMA, tens of thousands
        // of words a frame: hand them straight to the geometry engine.
        if words && destination_step == 0 && (0x0400_0400..=0x0400_05C8).contains(&destination) {
            self.poll = (0, 0);
            for _ in 0..count {
                let value = self.read32(source);
                self.io.write(destination, 4, value);
                source = source.wrapping_add(source_step as u32);
            }
            count = 0;
        }
        for _ in 0..count {
            if words {
                let value = self.read32(source);
                self.write32(destination, value);
            } else {
                let value = self.read16(source);
                self.write16(destination, value);
            }
            source = source.wrapping_add(source_step as u32);
            destination = destination.wrapping_add(destination_step as u32);
        }
        self.io.set32(base + 8, control & !0x8000_0000);
        if control & (1 << 30) != 0 {
            self.io.raise(1 << (8 + channel));
        }
    }

    // --- CP15 and PSR ------------------------------------------------

    fn mcr(&mut self, crn: u32, crm: u32, opc2: u32, value: u32) -> bool {
        self.record(Event::Cp15 {
            crn,
            crm,
            opc2,
            value,
        });
        let memory = &self.memory;
        let layout = (
            memory.dtcm_enabled,
            memory.itcm_enabled,
            memory.dtcm_base,
            memory.dtcm_size,
            memory.itcm_end,
        );
        match (crn, crm, opc2) {
            (1, 0, 0) => {
                self.cp15_control = value;
                self.memory.dtcm_enabled = value & (1 << 16) != 0;
                self.memory.itcm_enabled = value & (1 << 18) != 0;
            }
            (9, 1, 0) => {
                self.cp15_dtcm = value;
                self.memory.dtcm_base = value & 0xFFFF_F000;
                self.memory.dtcm_size = 512 << ((value >> 1) & 0x1F);
            }
            (9, 1, 1) => {
                self.cp15_itcm = value;
                self.memory.itcm_end = (512_u32 << ((value >> 1) & 0x1F)).min(0x0200_0000);
            }
            // Wait for interrupt.
            (7, 0, 4) | (7, 8, 2) => return true,
            _ => {}
        }
        // The control register also holds cache and protection bits, which
        // games toggle often; only a TCM change moves memory.
        let memory = &self.memory;
        if layout
            != (
                memory.dtcm_enabled,
                memory.itcm_enabled,
                memory.dtcm_base,
                memory.dtcm_size,
                memory.itcm_end,
            )
        {
            self.memory.remap();
        }
        false
    }

    fn mrc(&self, crn: u32, crm: u32, opc2: u32) -> u32 {
        match (crn, crm, opc2) {
            (0, 0, 0) => 0x4105_9461,
            (0, 0, 1) => 0x0F0D_2112,
            (1, 0, 0) => self.cp15_control,
            (9, 1, 0) => self.cp15_dtcm,
            (9, 1, 1) => self.cp15_itcm,
            _ => 0,
        }
    }

    /// Bring `Options::overlays` and GEN5_OVERLAY_LOG up to date with the
    /// overlays in RAM and the field menu.
    fn track_overlays(&mut self) {
        if self.options.overlays.is_none() && self.overlay_log.is_none() {
            return;
        }
        let bottom = BottomScreen::read(&self.io);
        if let Some(overlays) = &self.options.overlays {
            overlays.bottom.store(bottom.pack(), Ordering::Relaxed);
        }
        if bottom != self.bottom {
            self.bottom = bottom;
            if let Some(log) = &mut self.overlay_log {
                let engine = if bottom.engine_a { 'A' } else { 'B' };
                let _ = writeln!(
                    log,
                    "{}: bottom screen engine {engine}, layers {:#04x}",
                    self.presented, bottom.layers
                );
            }
        }
        if self.overlay_log.is_some()
            && let Some(menu) = self.field_menu
        {
            let chain = menu.chain(&self.memory.main);
            if chain != self.event_chain {
                if let Some(log) = &mut self.overlay_log {
                    let names: Vec<String> = chain
                        .iter()
                        .map(|function| format!("{function:08X}"))
                        .collect();
                    let _ = writeln!(log, "{}: events {}", self.presented, names.join(" < "));
                }
                self.event_chain = chain;
            }
        }
        let field_menu_open = self.field_menu.is_some_and(|menu| {
            self.loaded.contains(&field_menu::OVERLAY) && menu.is_open(&self.memory.main)
        });
        if field_menu_open != self.field_menu_open {
            self.field_menu_open = field_menu_open;
            if let Some(log) = &mut self.overlay_log {
                let state = if field_menu_open { "opens" } else { "closes" };
                let _ = writeln!(log, "{}: field menu {state}", self.presented);
            }
            if let Some(overlays) = &self.options.overlays {
                overlays
                    .field_menu
                    .store(field_menu_open, Ordering::Relaxed);
            }
        }
        if self.signatures.is_empty() {
            self.signatures = overlay_signatures(&self.overlays);
        }
        let signatures = std::mem::take(&mut self.signatures);
        let loaded: Vec<u16> = signatures
            .iter()
            .filter(|(_, words)| {
                words
                    .iter()
                    .all(|&(address, word)| self.read32(address) == word)
            })
            .map(|&(id, _)| id)
            .collect();
        self.signatures = signatures;
        if loaded == self.loaded {
            return;
        }
        if let Some(log) = &mut self.overlay_log {
            let added: Vec<String> = loaded
                .iter()
                .filter(|id| !self.loaded.contains(id))
                .map(|id| format!("+{id}"))
                .collect();
            let removed: Vec<String> = self
                .loaded
                .iter()
                .filter(|id| !loaded.contains(id))
                .map(|id| format!("-{id}"))
                .collect();
            let now: Vec<String> = loaded.iter().map(u16::to_string).collect();
            let _ = writeln!(
                log,
                "{}: {} {} => {}",
                self.presented,
                added.join(" "),
                removed.join(" "),
                now.join(" ")
            );
        }
        if let Some(overlays) = &self.options.overlays {
            overlays.set(&loaded);
        }
        self.loaded = loaded;
    }

    // --- Dispatch ----------------------------------------------------

    /// Whether an overlay's code is what is currently in RAM at `address`.
    fn overlay_loaded(&mut self, module: u16, address: u32) -> bool {
        let Some((base, image)) = self.overlays.get(&module) else {
            return false;
        };
        let offset = (address - base) as usize;
        let expected: Vec<u8> = image[offset..(offset + 16).min(image.len())].to_vec();
        expected
            .iter()
            .enumerate()
            .all(|(index, &byte)| self.read8(address + index as u32) == u32::from(byte))
    }

    fn resolve(&mut self, target: u32) -> Option<Target> {
        let address = target & !1;
        let candidates = self.functions.get(&address)?.clone();
        if let Some(static_target) = candidates.iter().find(|target| target.module >= 0xFF00) {
            return Some(*static_target);
        }
        let mut loaded: Vec<Target> = candidates
            .into_iter()
            .filter(|candidate| self.overlay_loaded(candidate.module, address))
            .collect();
        if loaded.len() > 1 {
            let mut modules: Vec<u16> = loaded.iter().map(|target| target.module).collect();
            self.narrow_overlays(&mut modules, address);
            loaded.retain(|target| modules.contains(&target.module));
        }
        loaded.first().copied()
    }

    /// Of overlays whose code at `address` starts with the bytes in RAM,
    /// keep those that go on matching RAM the furthest.
    ///
    /// Overlays loaded at the same address often start their functions
    /// alike: the Pokémon World Tournament's ov134 and a dozen others begin
    /// their entry function with the same calls into the anti-piracy
    /// overlay, so its first 16 bytes match ov094's, and running ov094's
    /// code there jumped into the middle of an ov134 function. The bytes
    /// after the first 16 are compared until one overlay is left, skipping
    /// bytes none of them matches (data the game has changed since, or a
    /// function it has decrypted), up to 4 KiB on.
    fn narrow_overlays(&mut self, modules: &mut Vec<u16>, address: u32) {
        const LIMIT: u32 = 0x1000;
        let mut offset = 16;
        while modules.len() > 1 && offset < LIMIT {
            let ram = self.read8(address + offset) as u8;
            let mut compared = false;
            let survivors: Vec<u16> = modules
                .iter()
                .copied()
                .filter(|module| {
                    let (base, image) = &self.overlays[module];
                    let byte = image.get((address + offset - base) as usize);
                    compared |= byte.is_some();
                    byte == Some(&ram)
                })
                .collect();
            if !compared {
                break;
            }
            if !survivors.is_empty() {
                *modules = survivors;
            }
            offset += 1;
        }
    }
}

// --- Calls into generated code ---------------------------------------------

fn call_target(cpu: *mut Cpu, target: u32) {
    call_any(cpu, target);
}

/// Call `target` (bit 0 selects Thumb): the recompiled function if one is
/// loaded there, otherwise the interpreter. `lr` must already be set.
pub(super) fn call_any(cpu: *mut Cpu, target: u32) {
    if startup::startup_call(cpu, target) {
        return;
    }
    let function = {
        // SAFETY: see `machine`; the borrow ends before generated code runs.
        let machine = unsafe { machine(cpu) };
        machine.calls += 1;
        match machine.resolve(target) {
            Some(resolved) if resolved.thumb == (target & 1 != 0) || target & 1 == 0 => {
                Some(resolved.function)
            }
            Some(_) => machine.stop(&format!(
                "call to 0x{target:08X} in Thumb state, but the function there is ARM"
            )),
            None => {
                // SAFETY: the running CPU, with no reference to it live.
                let lr = unsafe { (*cpu).r[14] };
                machine.record(Event::Interpret { target, lr });
                None
            }
        }
    };
    match function {
        // SAFETY: the function comes from the game library's table.
        Some(function) => unsafe { function(cpu) },
        None => super::interpreter::run(cpu, target),
    }
}

/// Deliver pending interrupts as the ARM9 BIOS does: switch to IRQ mode and
/// call the handler stored at the end of DTCM.
fn deliver_interrupts(cpu: *mut Cpu) -> bool {
    let (handler, saved) = {
        // SAFETY: the running machine; the borrow ends before the handler runs.
        let machine = unsafe { machine(cpu) };
        let pending = machine.io.pending();
        if pending == 0 {
            return false;
        }
        machine.record(Event::Irq(pending));
        let handler = machine.read32(machine.memory.dtcm_base + 0x3FFC);
        // SAFETY: the running CPU; the machine accesses are over.
        let state = unsafe { &mut *cpu };
        let saved = [state.r[0], state.r[1], state.r[2], state.r[3], state.r[12]];
        machine.banks.enter(state, MODE_IRQ);
        state.r[14] = 0xFFFF_0000;
        (handler, saved)
    };
    call_target(cpu, handler);
    let switch = {
        // SAFETY: see `machine`; the handler has returned.
        let machine = unsafe { machine(cpu) };
        // SAFETY: the running CPU, borrowed until the registers are back.
        let state = unsafe { &mut *cpu };
        machine.banks.leave(state);
        [state.r[0], state.r[1], state.r[2], state.r[3], state.r[12]] = saved;
        machine.pending_switch.take()
    };
    if let Some(info) = switch {
        super::threads::reschedule_after_irq(cpu, info);
    }
    true
}

/// Halt until an interrupt is pending, then service it.
fn halt(cpu: *mut Cpu) {
    if !deliver_interrupts(cpu) {
        advance_frame(cpu);
        deliver_interrupts(cpu);
    }
}

fn advance_frame(cpu: *mut Cpu) {
    // SAFETY: the running machine, borrowed for this function only.
    let machine = unsafe { machine(cpu) };
    machine.io.advance_to_vblank();
    machine.present();
    if machine.io.frame >= machine.options.max_frames {
        let frames = machine.io.frame;
        machine.finish(&format!("reached frame {frames}"));
    }
}

/// BIOS IntrWait: wait until the IRQ handler sets one of `mask` in the
/// check flags at the end of DTCM.
fn interrupt_wait(cpu: *mut Cpu, discard: bool, mask: u32) {
    let flags_address = {
        // SAFETY: the running machine, borrowed for this block only.
        let machine = unsafe { machine(cpu) };
        let address = machine.memory.dtcm_base + 0x3FF8;
        if discard {
            let flags = machine.read32(address) & !mask;
            machine.write32(address, flags);
        }
        address
    };
    // SAFETY: the running machine, borrowed for the frame number.
    let start = unsafe { machine(cpu) }.io.frame;
    loop {
        if !deliver_interrupts(cpu) {
            advance_frame(cpu);
            deliver_interrupts(cpu);
        }
        // SAFETY: the running machine; interrupts were delivered before this
        // borrow.
        let machine = unsafe { machine(cpu) };
        let flags = machine.read32(flags_address);
        if flags & mask != 0 {
            machine.write32(flags_address, flags & !mask);
            return;
        }
        if machine.io.frame - start > WAIT_LIMIT_FRAMES {
            machine.stop(&format!(
                "IntrWait for 0x{mask:X} never satisfied (IE 0x{:X}, IME {})",
                machine.io.get32(io::IE),
                machine.io.get32(io::IME)
            ));
        }
    }
}
