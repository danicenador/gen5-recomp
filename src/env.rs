//! The `GEN5_*` environment variables.
//!
//! Every variable gen5 reads is declared in [`ALL`] and parsed here, once,
//! into [`Env`]. `gen5` calls [`load`] before running a command, so a value
//! that does not parse is reported instead of being ignored, and a `GEN5_`
//! name gen5 does not know gets a warning. The same rules hold for every
//! variable:
//!
//! - An empty value is the same as leaving the variable unset.
//! - Switches are `1` (on) or `0` (off).
//! - Memory addresses and lengths are hexadecimal, with or without `0x`.
//!
//! docs/environment.md describes them for users; a test checks that it
//! lists every one.

use crate::Result;
use crate::runtime::pacing::Fps;
use crate::runtime::screen::MAX_SCALE;
use crate::runtime::settings::Resolution;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A variable: its name and what it does, in a line.
pub struct Var {
    pub name: &'static str,
    pub about: &'static str,
}

macro_rules! variables {
    ($($constant:ident $name:literal $about:literal,)*) => {
        $(pub const $constant: Var = Var { name: $name, about: $about };)*
        /// Every variable gen5 reads.
        pub const ALL: &[Var] = &[$($constant),*];
    };
}

variables! {
    SETTINGS_FILE "GEN5_SETTINGS_FILE" "The preferences file, instead of the install's pc-settings.json.",
    STATE_DIR "GEN5_STATE_DIR" "Where save.bin and firmware.bin are kept, instead of the install.",
    AUTO_CONTINUE "GEN5_AUTO_CONTINUE" "Switch: skip the title screen and continue the save.",
    RESOLUTION "GEN5_RESOLUTION" "WIDTHxHEIGHT to draw at, like --resolution.",
    SCALE "GEN5_SCALE" "A multiple of the DS resolution to draw at, 1 to 8.",
    WIDESCREEN "GEN5_WIDESCREEN" "Switch: draw the top screen 16:9.",
    FPS "GEN5_FPS" "How often the window draws, like --fps: ds, display, uncapped or 1 to 1000.",
    SPEED "GEN5_SPEED" "Start fast-forwarding at this many times the game speed.",
    GPU "GEN5_GPU" "Switch: `boot` draws with the GPU renderer even at scale 1.",
    SOUND "GEN5_SOUND" "off: acknowledge sound commands without playing them.",
    OVERLAY_LOG "GEN5_OVERLAY_LOG" "A file to log overlay, field menu and bottom screen changes to.",
    INPUT "GEN5_INPUT" "`boot`: buttons to hold, as first-last:button+button,...",
    INPUT_FILE "GEN5_INPUT_FILE" "`boot`: a file of button entries, one per line, instead of GEN5_INPUT.",
    TOUCH "GEN5_TOUCH" "`boot`: touches, as first-last:x:y,...",
    SCREEN_EVERY "GEN5_SCREEN_EVERY" "`boot`: frames between screenshots (default 30).",
    SCREEN_RANGE "GEN5_SCREEN_RANGE" "`boot`: more screenshots in one stretch, as first-last:every.",
    BOOT_SECONDS "GEN5_BOOT_SECONDS" "`boot`: seconds without a new frame before giving up (default 20).",
    BOOT_FPS "GEN5_BOOT_FPS" "`boot`: frames per second at most (default: as fast as possible).",
    AUDIO_WAV "GEN5_AUDIO_WAV" "`boot`: a WAV file to record the sound to.",
    INTERP_SHOTS "GEN5_INTERP_SHOTS" "Switch: `boot` also saves frames drawn half way to a new 3D list.",
    STOP_FILE "GEN5_STOP_FILE" "Stop with a report once this file exists.",
    TRACE_3D "GEN5_3D_TRACE" "Describe the 3D lists after frames first[-last], to [:path] (default 3d-trace.txt).",
    INTERP_TRACE "GEN5_INTERP_TRACE" "Log interpreted instructions from a frame on, as frame:path.",
    PROFILE "GEN5_PROFILE" "A CSV file for each frame's host times; every frame is drawn.",
    DUMP "GEN5_DUMP" "Memory to add to a stop report, as address:length,... in hexadecimal.",
    CHECK_SP "GEN5_CHECK_SP" "Switch: stop when a function returns with a different sp.",
    SP_LIMIT "GEN5_SP_LIMIT" "Stop when a call is made with the system-mode sp above this address.",
    DEBUG_HISTORY "GEN5_DEBUG_HISTORY" "Where `gen5 debug` records the save's history.",
    RUNTIME_WORKER "GEN5_RUNTIME_WORKER" "Internal: set on the game process `run` and `boot` start.",
    SOFT_RESTART "GEN5_SOFT_RESTART" "Internal: set when that process restarts after a soft reset.",
}

/// Read by build.rs while compiling, not by gen5.
pub const BUILD_COMMIT: &str = "GEN5_COMMIT";

/// The variables' values.
#[derive(Debug, Default)]
pub struct Env {
    pub settings_file: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub auto_continue: Option<bool>,
    pub resolution: Option<Resolution>,
    pub scale: Option<u32>,
    pub widescreen: Option<bool>,
    pub fps: Option<Fps>,
    pub speed: Option<u32>,
    pub gpu: bool,
    /// GEN5_SOUND=off.
    pub silent: bool,
    pub overlay_log: Option<PathBuf>,
    /// The button script; `boot` parses it.
    pub input: Option<String>,
    pub input_file: Option<PathBuf>,
    /// The touch script; `boot` parses it.
    pub touch: Option<String>,
    pub screen_every: Option<u64>,
    pub screen_range: Option<ScreenRange>,
    pub boot_seconds: Option<u64>,
    pub boot_fps: Option<u32>,
    pub audio_wav: Option<PathBuf>,
    pub interp_shots: bool,
    pub stop_file: Option<PathBuf>,
    pub trace_3d: Option<Trace3d>,
    pub interp_trace: Option<InterpTrace>,
    pub profile: Option<PathBuf>,
    /// (address, length) ranges.
    pub dump: Vec<(u32, u32)>,
    pub check_sp: bool,
    pub sp_limit: Option<u32>,
    pub debug_history: Option<PathBuf>,
    pub runtime_worker: bool,
    pub soft_restart: bool,
}

/// GEN5_SCREEN_RANGE: a screenshot every `every` frames from `first` to
/// `last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRange {
    pub first: u64,
    pub last: u64,
    pub every: u64,
}

/// GEN5_3D_TRACE: the 3D lists started after frames `first` to `last`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trace3d {
    pub first: u64,
    pub last: u64,
    pub path: PathBuf,
}

/// GEN5_INTERP_TRACE: interpreted instructions from frame `from` on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterpTrace {
    pub from: u64,
    pub path: PathBuf,
}

static ENV: OnceLock<Env> = OnceLock::new();

/// Read every variable, or say which one does not parse. Later calls, and
/// [`get`], return what the first read.
pub fn load() -> Result<&'static Env> {
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let env = Env::read(&|name| std::env::var_os(name))?;
    if !env.runtime_worker {
        for name in unknown(std::env::vars_os().map(|(name, _)| name)) {
            eprintln!("warning: ignoring {name}, which gen5 does not read");
        }
    }
    Ok(ENV.get_or_init(|| env))
}

/// The variables. `gen5` has checked them with [`load`]; elsewhere (in
/// tests) a value that does not parse panics.
pub fn get() -> &'static Env {
    ENV.get_or_init(|| {
        Env::read(&|name| std::env::var_os(name)).unwrap_or_else(|error| panic!("{error}"))
    })
}

/// The `GEN5_` names among `names` that gen5 does not read.
fn unknown(names: impl Iterator<Item = OsString>) -> Vec<String> {
    let mut unknown: Vec<String> = names
        .filter_map(|name| name.into_string().ok())
        .filter(|name| {
            name.starts_with("GEN5_")
                && name != BUILD_COMMIT
                && !ALL.iter().any(|var| var.name == name)
        })
        .collect();
    unknown.sort();
    unknown
}

type Lookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;

impl Env {
    fn read(lookup: Lookup) -> Result<Self> {
        let get = Reader(lookup);
        Ok(Self {
            settings_file: get.path(&SETTINGS_FILE),
            state_dir: get.path(&STATE_DIR),
            auto_continue: get.switch(&AUTO_CONTINUE)?,
            resolution: get
                .text(&RESOLUTION)?
                .map(|text| {
                    Resolution::parse(&text)
                        .map_err(|error| format!("invalid {}: {error}", RESOLUTION.name))
                })
                .transpose()?,
            scale: get.parsed(&SCALE, &format!("1 to {MAX_SCALE}"), |text| {
                text.parse()
                    .ok()
                    .filter(|scale| (1..=MAX_SCALE).contains(scale))
            })?,
            widescreen: get.switch(&WIDESCREEN)?,
            fps: get
                .text(&FPS)?
                .map(|text| {
                    Fps::parse(&text).map_err(|error| format!("invalid {}: {error}", FPS.name))
                })
                .transpose()?,
            speed: get.parsed(&SPEED, "a whole number", |text| text.parse().ok())?,
            gpu: get.switch(&GPU)?.unwrap_or(false),
            silent: get
                .parsed(&SOUND, "on or off", |text| match text {
                    "on" => Some(false),
                    "off" => Some(true),
                    _ => None,
                })?
                .unwrap_or(false),
            overlay_log: get.path(&OVERLAY_LOG),
            input: get.text(&INPUT)?,
            input_file: get.path(&INPUT_FILE),
            touch: get.text(&TOUCH)?,
            screen_every: get.parsed(&SCREEN_EVERY, "a whole number", |text| text.parse().ok())?,
            screen_range: get.parsed(&SCREEN_RANGE, "first-last:every", |text| {
                let (frames, every) = text.split_once(':')?;
                let (first, last) = frames.split_once('-')?;
                Some(ScreenRange {
                    first: first.parse().ok()?,
                    last: last.parse().ok()?,
                    every: every.parse().ok()?,
                })
            })?,
            boot_seconds: get.parsed(&BOOT_SECONDS, "a whole number", |text| text.parse().ok())?,
            boot_fps: get.parsed(&BOOT_FPS, "a whole number", |text| text.parse().ok())?,
            audio_wav: get.path(&AUDIO_WAV),
            interp_shots: get.switch(&INTERP_SHOTS)?.unwrap_or(false),
            stop_file: get.path(&STOP_FILE),
            trace_3d: get.parsed(&TRACE_3D, "first[-last][:path]", |text| {
                let (frames, path) = text.split_once(':').unwrap_or((text, "3d-trace.txt"));
                let (first, last) = frames.split_once('-').unwrap_or((frames, frames));
                Some(Trace3d {
                    first: first.parse().ok()?,
                    last: last.parse().ok()?,
                    path: PathBuf::from(path),
                })
            })?,
            interp_trace: get.parsed(&INTERP_TRACE, "frame:path", |text| {
                let (from, path) = text.split_once(':')?;
                Some(InterpTrace {
                    from: from.parse().ok()?,
                    path: PathBuf::from(path),
                })
            })?,
            profile: get.path(&PROFILE),
            dump: get
                .parsed(&DUMP, "address:length,... in hexadecimal", |text| {
                    text.split(',')
                        .map(|range| {
                            let (address, length) = range.split_once(':')?;
                            Some((hex(address)?, hex(length)?))
                        })
                        .collect()
                })?
                .unwrap_or_default(),
            check_sp: get.switch(&CHECK_SP)?.unwrap_or(false),
            sp_limit: get.parsed(&SP_LIMIT, "a hexadecimal address", hex)?,
            debug_history: get.path(&DEBUG_HISTORY),
            runtime_worker: get.switch(&RUNTIME_WORKER)?.unwrap_or(false),
            soft_restart: get.switch(&SOFT_RESTART)?.unwrap_or(false),
        })
    }
}

fn hex(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    u32::from_str_radix(digits, 16).ok()
}

struct Reader<'a>(Lookup<'a>);

impl Reader<'_> {
    fn raw(&self, var: &Var) -> Option<OsString> {
        (self.0)(var.name).filter(|value| !value.is_empty())
    }

    fn path(&self, var: &Var) -> Option<PathBuf> {
        self.raw(var).map(PathBuf::from)
    }

    fn text(&self, var: &Var) -> Result<Option<String>> {
        self.raw(var)
            .map(|value| {
                value
                    .into_string()
                    .map_err(|_| format!("{} is not valid Unicode", var.name))
            })
            .transpose()
    }

    fn parsed<T>(
        &self,
        var: &Var,
        expected: &str,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Result<Option<T>> {
        let Some(text) = self.text(var)? else {
            return Ok(None);
        };
        parse(&text)
            .map(Some)
            .ok_or_else(|| format!("invalid {} '{text}': expected {expected}", var.name))
    }

    fn switch(&self, var: &Var) -> Result<Option<bool>> {
        self.parsed(var, "1 or 0", |text| match text {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests;
