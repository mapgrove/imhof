//! Runs the `imhof` command the way a user does.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A temporary folder that is removed when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("imhof-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn imhof(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_imhof"))
        .args(args)
        .output()
        .unwrap()
}

fn succeeds(args: &[&str]) -> String {
    let out = imhof(args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "imhof {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

fn fails(args: &[&str]) -> String {
    let out = imhof(args);
    assert!(!out.status.success(), "imhof {args:?} should fail");
    String::from_utf8(out.stderr).unwrap()
}

/// Every file below `dir` with the given extension, as relative paths without the extension.
fn files(dir: &str, extension: &str) -> Vec<PathBuf> {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(Path::new(dir), &mut found);
    found.retain(|p| p.extension().is_some_and(|e| e == extension));
    let mut names: Vec<PathBuf> = found
        .iter()
        .map(|p| p.strip_prefix(dir).unwrap().with_extension(""))
        .collect();
    names.sort();
    names
}

const AREA: &str = "--bbox=128.3,37.9,128.5,38.1";

#[test]
fn builds_a_folder_in_both_formats() {
    let dir = Folder::new("folder");
    let out = dir.path("tiles");
    succeeds(&[
        "build",
        AREA,
        "--minzoom=9",
        "--maxzoom=11",
        "--format=mvt,mlt",
        "-o",
        &out,
    ]);
    let mvt = files(&out, "mvt");
    assert!(!mvt.is_empty());
    assert_eq!(mvt, files(&out, "mlt"));
    let metadata = std::fs::read_to_string(dir.0.join("tiles/metadata.json")).unwrap();
    let metadata: serde_json::Value = serde_json::from_str(&metadata).unwrap();
    assert_eq!(metadata["formats"], serde_json::json!(["mvt", "mlt"]));
    assert_eq!(metadata["maxzoom"], 11);
}

#[test]
fn builds_a_pmtiles_archive() {
    let dir = Folder::new("pmtiles");
    let out = dir.path("a.pmtiles");
    succeeds(&["build", AREA, "--maxzoom=10", "--format=mlt", "-o", &out]);
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[..8], b"PMTiles\x03");
    assert_eq!(bytes[99], 6, "tile type is MLT");
    assert!(dir.0.join("a.stats.json").exists());
}

#[test]
fn rejects_two_formats_in_one_archive() {
    let dir = Folder::new("formats");
    let out = dir.path("a.pmtiles");
    let err = fails(&["build", AREA, "--format=mvt,mlt", "-o", &out]);
    assert!(err.contains("one tile format"), "{err}");
}

#[test]
fn printed_config_is_accepted() {
    let dir = Folder::new("config");
    let (config, out) = (dir.path("style.json"), dir.path("tiles"));
    std::fs::write(&config, succeeds(&["config"])).unwrap();
    succeeds(&[
        "build",
        AREA,
        "--maxzoom=8",
        "--config",
        &config,
        "-o",
        &out,
    ]);
}
