//! What a launcher needs when it only starts programs with fixed arguments,
//! as RecompLauncher does from `recomplauncher.json`: `prepare` sets games up
//! and prints `progress <0-1> <text>` lines, and `run --game=<id>` plays a
//! game by its id, without knowing its install directory. Both sit on
//! `install`; `docs/launcher.md` describes them.

use crate::Result;
use crate::importer::title::Gen5Title;
use crate::install::{self, Event, State, Step, Support};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// The exit code of `run --game` when that game is not set up.
pub const NOT_SET_UP_EXIT_CODE: i32 = 3;

/// In the data directory: the ROM CRC-32 of the install each game id plays.
/// A game is added once it is built.
const GAMES_FILE: &str = "games.json";
/// Held locked while `prepare` runs. The system releases it however the
/// process ends, so a cancelled setup never blocks the next one.
const LOCK_FILE: &str = "setup.lock";

type Games = BTreeMap<String, String>;

fn read_games(data_dir: &Path) -> Games {
    fs::read_to_string(data_dir.join(GAMES_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_games(data_dir: &Path, games: &Games) -> Result<()> {
    let path = data_dir.join(GAMES_FILE);
    let partial = data_dir.join(format!("{GAMES_FILE}.partial"));
    let text = serde_json::to_string_pretty(games).map_err(|error| error.to_string())?;
    fs::write(&partial, text)
        .and_then(|()| fs::rename(&partial, &path))
        .map_err(|error| format!("could not write '{}': {error}", path.display()))
}

fn install_directory(data_dir: &Path, title: Gen5Title, crc: &str) -> PathBuf {
    data_dir.join(title.cache_key()).join(crc)
}

/// Built by this gen5, with the ROM copy `run` reads.
fn playable(cache: &Path) -> bool {
    let status = install::status(cache);
    status.state == State::Ready && status.has_rom
}

/// How far a game's setup is, from 0 to 1. Compiling is most of the time.
fn fraction(event: &Event) -> f64 {
    match event {
        Event::Step { step, .. } => match step {
            Step::Import => 0.0,
            Step::Analyze => 0.05,
            Step::Codegen => 0.08,
            Step::Build => 0.1,
        },
        Event::Progress { done, total, .. } => 0.1 + 0.89 * *done as f64 / (*total).max(1) as f64,
    }
}

fn describe(event: &Event) -> String {
    match event {
        Event::Step { title, .. } => (*title).to_owned(),
        Event::Progress { step, done, total } => {
            format!("{} ({done} of {total})", step.title())
        }
    }
}

/// Why `rom` cannot be set up as `title`, in words for the player, or the
/// ROM's CRC-32.
fn check_rom(title: Gen5Title, rom: &Path) -> Result<String> {
    let wanted = title.display_name();
    let info = install::inspect(rom).map_err(|error| {
        format!(
            "This isn't a Nintendo DS game gen5 can read ({error}). Choose your copy of {wanted}."
        )
    })?;
    if info.game != Some(title.cache_key()) {
        let found = info.game_name.unwrap_or("another game");
        return Err(format!("This is {found}. Choose your copy of {wanted}."));
    }
    if info.support != Support::Supported {
        return Err(format!(
            "This version of {wanted} ({}) isn't supported yet. Only the English Black 2 and \
             White 2 are.",
            info.game_code
        ));
    }
    Ok(info.rom_crc32)
}

/// `prepare [--<game id>=<rom.nds>]... [--data-dir=<dir>] [--cc=<compiler>]`:
/// sets up the games whose ROMs are given. Without any, it brings the games
/// already set up in the data directory up to date from the copies they keep.
pub fn prepare(args: &[String]) -> Result<()> {
    let mut data_dir = PathBuf::from(".gen5-cache");
    let mut compiler = "gcc".to_owned();
    let mut roms = Vec::new();
    for arg in args {
        let (name, value) = arg
            .split_once('=')
            .ok_or_else(|| format!("unexpected argument '{arg}' for 'prepare'"))?;
        match name {
            "--data-dir" => data_dir = PathBuf::from(value),
            "--cc" => compiler = value.to_owned(),
            _ => match name.strip_prefix("--").and_then(Gen5Title::from_id) {
                Some(title) => roms.push((title, PathBuf::from(value))),
                None => return Err(format!("unexpected argument '{arg}' for 'prepare'")),
            },
        }
    }

    fs::create_dir_all(&data_dir)
        .map_err(|error| format!("could not create '{}': {error}", data_dir.display()))?;
    let lock_path = data_dir.join(LOCK_FILE);
    let lock = fs::File::create(&lock_path)
        .map_err(|error| format!("could not create '{}': {error}", lock_path.display()))?;
    lock.try_lock()
        .map_err(|_| "Another setup is still running. Wait for it to finish.".to_owned())?;
    // Half an import that a stopped setup left; finished ones are moved out.
    let _ = fs::remove_dir_all(data_dir.join(".staging"));

    let mut games = read_games(&data_dir);
    // Each game, its install and the ROM to make it from, if one was given.
    let mut work = Vec::new();
    for (title, rom) in roms {
        let crc = check_rom(title, &rom).map_err(|reason| {
            let reason = reason.replace(['\r', '\n'], " ");
            println!("wrong-input {} {reason}", title.id());
            reason
        })?;
        work.push((title, crc, Some(rom)));
    }
    if work.is_empty() {
        for (id, crc) in &games {
            if let Some(title) = Gen5Title::from_id(id) {
                work.push((title, crc.clone(), None));
            }
        }
    }
    if work.is_empty() {
        return Err("No game is set up yet. Choose your copy of the game.".to_owned());
    }

    let cancel = AtomicBool::new(false);
    let count = work.len() as f64;
    let mut built = false;
    for (index, (title, crc, rom)) in work.into_iter().enumerate() {
        let cache = install_directory(&data_dir, title, &crc);
        if !playable(&cache) {
            built = true;
            let report = |event: Event| {
                println!(
                    "progress {:.3} {}: {}",
                    (index as f64 + fraction(&event)) / count,
                    title.display_name(),
                    describe(&event)
                );
            };
            let options = install::Options {
                compiler: &compiler,
                cancel: &cancel,
                report: &report,
            };
            match rom {
                Some(rom) => install::install(&rom, &data_dir, &options).map(drop)?,
                None => install::update(&cache, &options)?,
            }
            if !playable(&cache) {
                return Err(format!(
                    "The copy of {} kept from its setup is gone. Choose your copy again.",
                    title.display_name()
                ));
            }
        }
        games.insert(title.id().to_owned(), crc);
        write_games(&data_dir, &games)?;
    }
    println!(
        "progress 1 {}",
        if built {
            "Ready to play"
        } else {
            "Already built"
        }
    );
    Ok(())
}

/// A `run` whose game was named by its id.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    /// The same command line with the install directory in place of the id.
    pub args: Vec<String>,
    /// Where `--state-dir` puts the save, for `GEN5_STATE_DIR`.
    pub state_dir: Option<PathBuf>,
}

/// Finds the install for `run --game=<id> [--data-dir=<dir>]
/// [--state-dir=<dir>] [options]`. Any other command line gives None.
pub fn by_game(args: &[String]) -> Result<Option<Launch>> {
    let named = args.iter().any(|arg| arg.starts_with("--game="));
    if args.first().is_none_or(|command| command != "run") || !named {
        return Ok(None);
    }
    let mut data_dir = PathBuf::from(".gen5-cache");
    let mut state_dir = None;
    let mut id = "";
    let mut rest = Vec::new();
    for arg in &args[1..] {
        if let Some(value) = arg.strip_prefix("--game=") {
            id = value;
        } else if let Some(value) = arg.strip_prefix("--data-dir=") {
            data_dir = PathBuf::from(value);
        } else if let Some(value) = arg.strip_prefix("--state-dir=") {
            state_dir = Some(PathBuf::from(value));
        } else {
            rest.push(arg.clone());
        }
    }
    let title = Gen5Title::from_id(id).ok_or_else(|| format!("unknown game '{id}'"))?;
    let cache = read_games(&data_dir)
        .get(id)
        .map(|crc| install_directory(&data_dir, title, crc))
        .filter(|cache| playable(cache))
        .ok_or_else(|| {
            format!(
                "{} is not set up for this version of gen5 in '{}'",
                title.display_name(),
                data_dir.display()
            )
        })?;
    let mut args = vec!["run".to_owned(), cache.display().to_string()];
    args.append(&mut rest);
    Ok(Some(Launch { args, state_dir }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    fn directory(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("gen5-launcher-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// What a finished setup of White 2 by gen5 `version` leaves.
    fn set_up(data_dir: &Path, version: &str) -> PathBuf {
        let cache = install_directory(data_dir, Gen5Title::White2, "0000ABCD");
        let build = cache.join("recomp").join("build");
        fs::create_dir_all(&build).unwrap();
        fs::create_dir_all(cache.join("code")).unwrap();
        fs::write(build.join(crate::recomp::compile::LIBRARY_NAME), b"").unwrap();
        fs::write(cache.join(install::ROM_FILE), b"").unwrap();
        fs::write(
            cache.join("manifest.json"),
            r#"{"game":"pokemon-white-2","game_code":"IRDO","rom_crc32":"0000ABCD"}"#,
        )
        .unwrap();
        fs::write(
            cache.join(install::STAMP_FILE),
            format!(r#"{{"format":"gen5-build-v1","gen5_version":"{version}"}}"#),
        )
        .unwrap();
        let games = Games::from([("white2".to_owned(), "0000ABCD".to_owned())]);
        write_games(data_dir, &games).unwrap();
        cache
    }

    #[test]
    fn only_a_run_with_a_game_id_is_changed() {
        for line in [
            &["run", "cache", "--continue"][..],
            &["boot", "cache", "--game=white2"],
            &["install", "rom.nds"],
            &[],
        ] {
            assert_eq!(by_game(&args(line)), Ok(None));
        }
    }

    #[test]
    fn a_game_id_plays_the_install_set_up_for_it() {
        let root = directory("run");
        let data = format!("--data-dir={}", root.display());
        let line = args(&[
            "run",
            "--game=white2",
            &data,
            "--state-dir=saves",
            "--continue",
        ]);
        assert!(by_game(&line).is_err());
        let cache = set_up(&root, &install::version());
        assert_eq!(
            by_game(&line),
            Ok(Some(Launch {
                args: args(&["run", &cache.display().to_string(), "--continue"]),
                state_dir: Some("saves".into()),
            }))
        );
        // The other game, a game gen5 does not know and an outdated build.
        assert!(by_game(&args(&["run", "--game=black2", &data])).is_err());
        assert!(by_game(&args(&["run", "--game=red", &data])).is_err());
        set_up(&root, "0.0.1");
        assert!(by_game(&line).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn preparing_again_without_a_rom_finds_the_game_built() {
        let root = directory("prepare");
        let line = args(&[&format!("--data-dir={}", root.display())]);
        assert!(prepare(&line).is_err());
        set_up(&root, &install::version());
        // What a stopped import leaves is cleared.
        fs::create_dir_all(root.join(".staging").join("half")).unwrap();
        assert_eq!(prepare(&line), Ok(()));
        assert!(!root.join(".staging").exists());
        // One setup at a time.
        let lock = fs::File::create(root.join(LOCK_FILE)).unwrap();
        lock.lock().unwrap();
        assert!(prepare(&line).is_err());
        drop(lock);
        assert_eq!(prepare(&line), Ok(()));
        assert!(prepare(&args(&["--red=rom.nds"])).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    /// `recomplauncher.json` names games, ROMs and settings gen5 knows.
    #[test]
    fn the_recomplauncher_file_matches_gen5() {
        use crate::runtime::settings::Settings;
        use serde_json::Value;
        let file: Value = serde_json::from_str(include_str!("../recomplauncher.json")).unwrap();
        let list = |value: &Value| value.as_array().unwrap().clone();
        for game in list(&file["games"]) {
            let title = Gen5Title::from_id(game["id"].as_str().unwrap()).unwrap();
            assert_eq!(game["name"], title.display_name());
            assert_eq!(game["inputs"], serde_json::json!([title.id()]));
            let input = list(&file["inputs"])
                .into_iter()
                .find(|input| input["id"] == title.id())
                .unwrap();
            for code in list(&input["check"]["ids"]) {
                let code: [u8; 4] = code.as_str().unwrap().as_bytes().try_into().unwrap();
                assert_eq!(crate::importer::title::identify(&code), Some(title));
                assert_eq!(install::support(&code), Support::Supported);
            }
        }
        for setting in list(&file["settings"]) {
            let choices = setting["choices"].as_array().cloned().unwrap_or_default();
            for set in choices.iter().map(|choice| &choice["set"]) {
                // `a/b` is key b of object a, written as JSON text.
                let mut written = serde_json::json!({});
                for (key, value) in set.as_object().unwrap() {
                    let value: Value = serde_json::from_str(value.as_str().unwrap()).unwrap();
                    match key.split_once('/') {
                        Some((outer, inner)) => written[outer][inner] = value,
                        None => written[key] = value,
                    }
                }
                let read: Settings = serde_json::from_value(written.clone()).unwrap();
                let read = serde_json::to_value(read).unwrap();
                for (key, value) in written.as_object().unwrap() {
                    assert_eq!(&read[key], value, "{key}");
                }
            }
        }
    }

    #[test]
    fn progress_only_goes_forward() {
        let step = |step| Event::Step {
            step,
            number: 1,
            steps: 4,
            title: "",
        };
        let built = |done| Event::Progress {
            step: Step::Build,
            done,
            total: 10,
        };
        let events = [
            step(Step::Import),
            step(Step::Analyze),
            step(Step::Codegen),
            step(Step::Build),
            built(0),
            built(5),
            built(10),
        ];
        let fractions: Vec<f64> = events.iter().map(fraction).collect();
        assert!(fractions.is_sorted());
        assert!(fractions.iter().all(|value| (0.0..1.0).contains(value)));
    }
}
