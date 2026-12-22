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
    assert!(!dir.0.join("a.pmtiles.part").exists());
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

/// Writes a Terrarium DEM tile with ridges running across it.
fn put_dem_tile(root: &Path, z: u8, x: u32, y: u32) {
    let dir = root.join(format!("{z}/{x}"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut rgb = Vec::new();
    for j in 0..256u32 {
        for i in 0..256u32 {
            let (a, b) = (f64::from(x * 256 + i), f64::from(y * 256 + j));
            let metres = 1500.0 + 900.0 * (a / 23.0).sin() * (b / 31.0).cos();
            let v = ((metres + 32768.0) * 256.0) as u32;
            rgb.extend_from_slice(&v.to_be_bytes()[1..]);
        }
    }
    let file = std::fs::File::create(dir.join(format!("{y}.png"))).unwrap();
    let mut png = png::Encoder::new(file, 256, 256);
    png.set_color(png::ColorType::Rgb);
    let mut writer = png.write_header().unwrap();
    writer.write_image_data(&rgb).unwrap();
}

#[test]
fn overviews_do_not_change_the_tiles() {
    let dir = Folder::new("overviews");
    let root = dir.0.join("dem");
    for (x, y) in [(870, 395), (871, 395), (870, 396), (877, 393)] {
        put_dem_tile(&root, 10, x, y);
    }
    let dem = format!("--dem=terrarium:{}@10", root.display());
    let build = |out: &str| {
        succeeds(&[
            "build",
            &dem,
            "--bbox=125,37,130,39",
            "--minzoom=5",
            "--maxzoom=10",
            "-o",
            out,
        ])
    };
    let (computed, stored) = (dir.path("computed"), dir.path("stored"));
    assert!(!build(&computed).contains("reading overviews"));
    succeeds(&["overviews", &dem]);
    assert!(build(&stored).contains("reading overviews"));

    let tiles = files(&computed, "mvt");
    assert!(tiles.iter().any(|t| t.starts_with("7")), "{tiles:?}");
    assert_eq!(tiles, files(&stored, "mvt"));
    for t in &tiles {
        let read = |out: &str| std::fs::read(Path::new(out).join(t).with_extension("mvt")).unwrap();
        assert_eq!(read(&computed), read(&stored), "{}", t.display());
    }

    // More DEM tiles make the overviews out of date; zooms that do not use them still build.
    put_dem_tile(&root, 10, 872, 395);
    let out = dir.path("grown");
    let err = fails(&[
        "build",
        &dem,
        "--bbox=125,37,130,39",
        "--minzoom=5",
        "-o",
        &out,
    ]);
    assert!(err.contains("do not match the DEM"), "{err}");
    succeeds(&[
        "build",
        &dem,
        "--bbox=125,37,130,39",
        "--minzoom=10",
        "--maxzoom=10",
        "-o",
        &out,
    ]);
}

#[test]
fn an_empty_dem_folder_is_an_error() {
    let dir = Folder::new("empty");
    let dem = format!("--dem=terrarium:{}@12", dir.0.display());
    let err = fails(&["build", &dem, AREA, "-o", &dir.path("tiles")]);
    assert!(err.contains("no {x}/{y}.png tiles"), "{err}");
}

#[test]
fn a_failed_archive_leaves_no_files() {
    let dir = Folder::new("failed");
    let root = dir.0.join("dem");
    put_dem_tile(&root, 10, 870, 395);
    let dem = format!("--dem=terrarium:{}@10", root.display());
    let out = dir.path("a.pmtiles");
    // An area without DEM tiles.
    let err = fails(&[
        "build",
        &dem,
        "--bbox=10,10,11,11",
        "--minzoom=10",
        "--maxzoom=10",
        "-o",
        &out,
    ]);
    assert!(err.contains("no tiles to write"), "{err}");
    assert!(files(dir.0.to_str().unwrap(), "part").is_empty());
    assert!(files(dir.0.to_str().unwrap(), "pmtiles").is_empty());
}

/// Starts a build and kills it once its journal holds `bytes` after the first line.
fn interrupt(args: &[&str], journal: &Path, bytes: usize) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_imhof"))
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let recorded = || {
        let text = std::fs::read(journal).unwrap_or_default();
        let line = text.iter().position(|&b| b == b'\n');
        line.map_or(0, |end| text.len() - end - 1)
    };
    while recorded() < bytes {
        assert!(child.try_wait().unwrap().is_none(), "finished too early");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(journal.exists());
}

const LONG: [&str; 5] = ["build", AREA, "--minzoom=8", "--maxzoom=12", "--batch=2"];

#[test]
fn an_interrupted_archive_continues() {
    let dir = Folder::new("resume");
    let (whole, out) = (dir.path("whole.pmtiles"), dir.path("a.pmtiles"));
    let journal = dir.0.join("a.pmtiles.part.log");
    let args = |out| [&LONG[..], &["-o", out]].concat();
    succeeds(&args(&whole));

    // Twice, further along the second time.
    interrupt(&args(&out), &journal, 150);
    interrupt(&args(&out), &journal, 400);

    // Other settings must not continue it, nor throw it away.
    let err = fails(&[&args(&out)[..], &["--format=mlt"]].concat());
    assert!(err.contains("--restart"), "{err}");

    // A tile that was still being written.
    let mut part = std::fs::File::options()
        .append(true)
        .open(dir.0.join("a.pmtiles.part"))
        .unwrap();
    std::io::Write::write_all(&mut part, b"half a tile").unwrap();

    let text = succeeds(&args(&out));
    assert!(text.contains("continuing an interrupted build"), "{text}");
    assert!(std::fs::read(&whole).unwrap() == std::fs::read(&out).unwrap());
    let stats = |name: &str| std::fs::read_to_string(dir.0.join(name)).unwrap();
    assert_eq!(stats("whole.stats.json"), stats("a.stats.json"));
    assert!(files(dir.0.to_str().unwrap(), "log").is_empty());
    assert!(files(dir.0.to_str().unwrap(), "part").is_empty());
}

#[test]
fn an_interrupted_folder_continues_or_restarts() {
    let dir = Folder::new("resume-folder");
    let (whole, out) = (dir.path("whole"), dir.path("tiles"));
    let journal = dir.0.join("tiles/.imhof-build");
    let args = |out| [&LONG[..], &["-o", out]].concat();
    let same = |a: &str, b: &str| {
        let names = files(a, "mvt");
        assert_eq!(names, files(b, "mvt"));
        for n in names {
            let read = |dir: &str| std::fs::read(Path::new(dir).join(&n).with_extension("mvt"));
            assert!(read(a).unwrap() == read(b).unwrap(), "{}", n.display());
        }
    };
    succeeds(&args(&whole));
    interrupt(&args(&out), &journal, 150);
    assert!(succeeds(&args(&out)).contains("continuing"));
    same(&whole, &out);
    assert!(!journal.exists());

    // Started over with fewer zooms: nothing of the unfinished build stays behind.
    let again = dir.path("again");
    interrupt(&args(&again), &dir.0.join("again/.imhof-build"), 150);
    let short = ["build", AREA, "--minzoom=9", "--maxzoom=9"];
    let expected = dir.path("short");
    succeeds(&[&short[..], &["-o", &expected]].concat());
    let text = succeeds(&[&short[..], &["--restart", "-o", &again]].concat());
    assert!(!text.contains("continuing"));
    same(&expected, &again);
}

/// The metadata an archive carries.
fn metadata(archive: &str) -> String {
    let reader = imhof::pmtiles::PmtilesReader::open(archive).unwrap();
    reader.metadata().to_owned()
}

#[test]
fn a_pmtiles_dem_gives_the_same_tiles_as_a_folder() {
    use imhof::pmtiles::{gzip, Archive, PmtilesWriter};
    let dir = Folder::new("pmtiles-dem");
    let root = dir.0.join("dem");
    let mut writer = PmtilesWriter::new(imhof::TileFormat::Mvt);
    for (x, y) in [(870, 395), (871, 395), (870, 396)] {
        put_dem_tile(&root, 10, x, y);
        let png = std::fs::read(root.join(format!("10/{x}/{y}.png"))).unwrap();
        writer
            .add_gzipped(imhof::TileId { z: 10, x, y }, &gzip(&png))
            .unwrap();
    }
    let credit = r#"{"attribution":"Survey of <b>Somewhere</b>"}"#;
    let mut bytes = Vec::new();
    let archive = Archive {
        metadata: credit.to_owned(),
        ..Archive::default()
    };
    writer.finish(&mut bytes, &archive).unwrap();
    bytes[99] = 2; // the tiles are PNG
    let file = dir.path("dem@home.pmtiles");
    std::fs::write(&file, &bytes).unwrap();

    let from_folder = format!("--dem=terrarium:{}@10", root.display());
    let from_archive = format!("--dem=pmtiles:{file}");
    let build = |dem: &str, out: &str, more: &[&str]| {
        let args = [
            "build",
            dem,
            "--bbox=125,37,130,39",
            "--minzoom=10",
            "--maxzoom=11",
            "-o",
            out,
        ];
        succeeds(&[&args, more].concat())
    };
    let (a, b) = (dir.path("folder"), dir.path("archive"));
    build(&from_folder, &a, &[]);
    build(&from_archive, &b, &[]);
    let tiles = files(&a, "mvt");
    assert!(tiles.len() > 3);
    assert_eq!(tiles, files(&b, "mvt"));
    for t in &tiles {
        let read = |out: &str| std::fs::read(Path::new(out).join(t).with_extension("mvt")).unwrap();
        assert_eq!(read(&a), read(&b), "{}", t.display());
    }

    // The credit comes from the DEM, or from the command line.
    let json = |out: &str| std::fs::read_to_string(Path::new(out).join("metadata.json")).unwrap();
    assert!(json(&b).contains("Survey of <b>Somewhere</b>"));
    assert!(!json(&a).contains("attribution"));
    let out = dir.path("out.pmtiles");
    build(&from_archive, &out, &[]);
    assert!(metadata(&out).contains("Survey of <b>Somewhere</b>"));
    build(&from_folder, &out, &["--attribution=Us"]);
    assert!(metadata(&out).contains(r#""attribution":"Us""#));

    let err = fails(&["build", &from_archive, AREA, "--minzoom=8", "-o", &a]);
    assert!(err.contains("starts at zoom 10"), "{err}");
    let err = fails(&["overviews", &from_archive]);
    assert!(err.contains("needs no overviews"), "{err}");
}

#[test]
fn a_damaged_dem_tile_stops_the_build() {
    let dir = Folder::new("damaged-dem");
    let root = dir.0.join("dem");
    put_dem_tile(&root, 10, 870, 395);
    std::fs::write(root.join("10/870/396.png"), b"half a download").unwrap();
    let dem = format!("--dem=terrarium:{}@10", root.display());
    let out = dir.path("tiles");
    let err = fails(&[
        "build",
        &dem,
        "--bbox=125,37,130,39",
        "--minzoom=10",
        "--maxzoom=10",
        "-o",
        &out,
    ]);
    assert!(err.contains("396.png is not a readable"), "{err}");
}

/// A running `imhof serve` that stops when the test ends.
struct Server {
    process: std::process::Child,
    address: String,
}

impl Server {
    fn start(args: &[&str]) -> Self {
        use std::io::BufRead;
        let mut process = Command::new(env!("CARGO_BIN_EXE_imhof"))
            .args(["serve", "--port=0"])
            .args(args)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let lines = std::io::BufReader::new(process.stdout.take().unwrap()).lines();
        let address = lines
            .map(Result::unwrap)
            .find_map(|l| Some(l.strip_prefix("http://")?.split('/').next()?.to_owned()))
            .expect("the address of the page");
        Self { process, address }
    }

    /// Status and body.
    fn request(&self, method: &str, path: &str, body: &str) -> (u16, Vec<u8>) {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(&self.address).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&answer[..end]).into_owned();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, answer[end + 4..].to_vec())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn serve_shows_the_tiles_build_would_make() {
    let dir = Folder::new("serve");
    let server = Server::start(&[]);
    let config = r#"{"azimuth":200,"zooms":{"11":{"z_factor":2,"shadow":[0.6,0.4]}}}"#;
    let file = dir.path("style.json");
    std::fs::write(&file, config).unwrap();
    let out = dir.path("tiles");
    succeeds(&[
        "build",
        AREA,
        "--minzoom=11",
        "--maxzoom=12",
        "--config",
        &file,
        "-o",
        &out,
    ]);
    let tiles = files(&out, "mvt");
    assert!(tiles.len() > 2);
    for t in &tiles {
        let built = std::fs::read(Path::new(&out).join(t).with_extension("mvt")).unwrap();
        let path = format!("/tiles/{}", t.with_extension("").display());
        assert!(
            server.request("POST", &path, config) == (200, built),
            "{path}"
        );
    }

    let text = |method, path, body| {
        let (status, body) = server.request(method, path, body);
        (status, String::from_utf8(body).unwrap())
    };
    let (status, page) = text("GET", "/", "");
    assert!(status == 200 && page.contains("imhof preview"));
    assert!(text("GET", "/info", "").1.contains(r#""dem":"synthetic""#));
    assert_eq!(text("GET", "/failure", ""), (200, String::new()));
    assert_eq!(text("POST", "/check", config).0, 204);
    let (status, reason) = text("POST", "/check", r#"{"smooth":99}"#);
    assert!(status == 400 && reason.contains("smooth is 99"), "{reason}");
    assert_eq!(
        text("POST", "/tiles/15/0/0", "{}").0,
        404,
        "above --maxzoom"
    );
    assert_eq!(text("GET", "/etc/passwd", "").0, 404);
}
