use super::*;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

fn read(pairs: &[(&str, &str)]) -> Result<Env> {
    let values: HashMap<&str, &str> = pairs.iter().copied().collect();
    Env::read(&|name| values.get(name).map(OsString::from))
}

#[test]
fn unset_variables_leave_everything_off() {
    let env = read(&[]).unwrap();
    assert_eq!(env.scale, None);
    assert_eq!(env.auto_continue, None);
    assert!(!env.silent && !env.check_sp && !env.runtime_worker);
    assert!(env.dump.is_empty());
}

#[test]
fn values_parse_into_their_types() {
    let env = read(&[
        ("GEN5_SCALE", "4"),
        ("GEN5_AUTO_CONTINUE", "0"),
        ("GEN5_WIDESCREEN", "1"),
        ("GEN5_RESOLUTION", "1920x1080"),
        ("GEN5_FPS", "display"),
        ("GEN5_SOUND", "off"),
        ("GEN5_SCREEN_RANGE", "100-200:5"),
        ("GEN5_3D_TRACE", "100-102:C:\\traces\\list.txt"),
        ("GEN5_INTERP_TRACE", "50:trace.txt"),
        ("GEN5_DUMP", "0x02000000:40,2100000:10"),
        ("GEN5_SP_LIMIT", "023FE000"),
        ("GEN5_STATE_DIR", "state"),
    ])
    .unwrap();
    assert_eq!(env.scale, Some(4));
    assert_eq!(env.auto_continue, Some(false));
    assert_eq!(env.widescreen, Some(true));
    assert_eq!(
        env.resolution.map(|r| (r.width, r.height)),
        Some((1920, 1080))
    );
    assert_eq!(env.fps, Some(Fps::Display));
    assert!(env.silent);
    let range = ScreenRange {
        first: 100,
        last: 200,
        every: 5,
    };
    assert_eq!(env.screen_range, Some(range));
    let trace = env.trace_3d.unwrap();
    assert_eq!((trace.first, trace.last), (100, 102));
    assert_eq!(trace.path, Path::new("C:\\traces\\list.txt"));
    assert_eq!(env.interp_trace.unwrap().from, 50);
    assert_eq!(env.dump, [(0x0200_0000, 0x40), (0x0210_0000, 0x10)]);
    assert_eq!(env.sp_limit, Some(0x023F_E000));
    assert_eq!(env.state_dir.as_deref(), Some(Path::new("state")));

    // One frame, and the default file.
    let trace = read(&[("GEN5_3D_TRACE", "7")]).unwrap().trace_3d.unwrap();
    assert_eq!((trace.first, trace.last), (7, 7));
    assert_eq!(trace.path, Path::new("3d-trace.txt"));
}

#[test]
fn an_empty_value_is_unset() {
    let env = read(&[
        ("GEN5_SCALE", ""),
        ("GEN5_STATE_DIR", ""),
        ("GEN5_CHECK_SP", ""),
    ])
    .unwrap();
    assert_eq!(
        (env.scale, env.state_dir, env.check_sp),
        (None, None, false)
    );
}

#[test]
fn a_bad_value_is_an_error_naming_the_variable() {
    for (name, value) in [
        ("GEN5_SCALE", "9"),
        ("GEN5_SCALE", "two"),
        ("GEN5_WIDESCREEN", "yes"),
        ("GEN5_CHECK_SP", "true"),
        ("GEN5_SOUND", "quiet"),
        ("GEN5_SPEED", "-1"),
        ("GEN5_FPS", "fast"),
        ("GEN5_RESOLUTION", "big"),
        ("GEN5_SCREEN_RANGE", "100:5"),
        ("GEN5_3D_TRACE", "x:path"),
        ("GEN5_INTERP_TRACE", "50"),
        ("GEN5_DUMP", "0x02000000"),
        ("GEN5_SP_LIMIT", "stack"),
    ] {
        let error = read(&[(name, value)]).err().unwrap();
        assert!(error.contains(name), "{name}={value}: {error}");
    }
}

#[test]
fn every_variable_is_read_and_listed() {
    let asked = RefCell::new(Vec::new());
    Env::read(&|name| {
        asked.borrow_mut().push(name.to_owned());
        None
    })
    .unwrap();
    let asked: Vec<String> = asked.into_inner();
    let read: BTreeSet<&str> = asked.iter().map(String::as_str).collect();
    let listed: BTreeSet<&str> = ALL.iter().map(|var| var.name).collect();
    assert_eq!(read, listed);
    assert_eq!(asked.len(), ALL.len(), "a variable is read twice");
    assert!(ALL.iter().all(|var| var.name.starts_with("GEN5_")));
}

#[test]
fn unknown_names_are_reported() {
    let names = [
        "GEN5_SPEEED",
        "GEN5_SPEED",
        "GEN5_COMMIT",
        "PATH",
        "GEN5_SCALE",
    ];
    let unknown = unknown(names.into_iter().map(OsString::from));
    assert_eq!(unknown, ["GEN5_SPEEED"]);
}

/// Every `GEN5_` name in `text`.
fn names_in(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut rest = text;
    while let Some(at) = rest.find("GEN5_") {
        let name: String = rest[at..]
            .chars()
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
            .collect();
        rest = &rest[at + name.len()..];
        // `GEN5_*` means them all.
        if name != "GEN5_" {
            names.insert(name);
        }
    }
    names
}

#[test]
fn the_documentation_lists_every_variable() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let reference = std::fs::read_to_string(root.join("docs/environment.md")).unwrap();
    for var in ALL {
        assert!(
            reference.contains(&format!("`{}`", var.name)),
            "docs/environment.md does not describe {}",
            var.name
        );
    }
    assert!(reference.contains(&format!("`{BUILD_COMMIT}`")));

    // The other documents and scripts name only variables gen5 reads.
    let mut files = vec![root.join("README.md")];
    for dir in ["docs", "scripts/white2"] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            files.push(entry.unwrap().path());
        }
    }
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for name in names_in(&text) {
            assert!(
                name == BUILD_COMMIT || ALL.iter().any(|var| var.name == name),
                "{} names {name}, which gen5 does not read",
                file.display()
            );
        }
    }
}

#[test]
fn only_this_module_reads_the_environment() {
    fn walk(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    for file in files {
        if file.starts_with(src.join("env")) || file == src.join("env.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for call in ["env::var(", "env::var_os(", "env::vars("] {
            assert!(
                !text.contains(call),
                "{} reads the environment itself; add the variable to src/env.rs",
                file.display()
            );
        }
    }
}
