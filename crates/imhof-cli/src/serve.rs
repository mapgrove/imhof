//! `imhof serve`: a map in the browser whose tiles are made on request, with the settings the page
//! sends along. Nothing is written to disk.

use crate::{read_config, source, Source};
use anyhow::{bail, Result};
use imhof::{pmtiles, render_tile, Config, DemSource, TileId};
use serde_json::json;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use tiny_http::{Header, Method, Request, Response, Server};

const PAGE: &str = include_str!("serve.html");
/// The colour editor of the demo pages.
const EDITOR: &str = include_str!("../../../demo/editor.js");
const MAX_CONFIG_BYTES: u64 = 64 << 10;

#[derive(clap::Args)]
pub struct Serve {
    /// Elevation source, as for `imhof build`.
    #[arg(long, default_value = "synthetic")]
    dem: String,
    /// Style config (JSON) to start from.
    #[arg(long)]
    config: Option<PathBuf>,
    /// The highest zoom to make tiles for; the map stretches them beyond.
    #[arg(long, default_value_t = 14)]
    maxzoom: u8,
    /// Port on this computer. The page is not reachable from others.
    #[arg(long, default_value_t = 7788)]
    port: u16,
    /// Memory for decoded DEM tiles, in megabytes.
    #[arg(long, default_value_t = 512)]
    cache_mb: usize,
}

pub fn serve(s: Serve) -> Result<()> {
    let config = read_config(s.config.as_deref())?;
    let Source {
        dem,
        attribution,
        lowest,
        bounds,
        ..
    } = source(&s.dem, s.cache_mb, None)?;
    if s.maxzoom < lowest || s.maxzoom > 18 {
        bail!("--maxzoom must be {lowest} to 18");
    }
    let info = json!({
        "imhof": env!("CARGO_PKG_VERSION"),
        "dem": s.dem,
        "config": config,
        "defaults": Config::default(),
        "minzoom": lowest,
        "maxzoom": s.maxzoom,
        "bounds": bounds,
        "attribution": attribution,
    });

    let server = match Server::http(("127.0.0.1", s.port)) {
        Ok(server) => server,
        Err(e) => bail!("port {}: {e}. Try another --port", s.port),
    };
    let port = server.server_addr().to_ip().map_or(s.port, |a| a.port());
    if lowest > 0 && s.dem.starts_with("terrarium:") {
        println!(
            "tiles start at zoom {lowest}; for lower ones, run `imhof overviews --dem {}`",
            s.dem
        );
    }
    println!("http://127.0.0.1:{port}/  (Ctrl+C stops)");

    let threads = std::thread::available_parallelism().map_or(4, usize::from);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Ok(request) = server.recv() {
                    // The browser may be gone by now, which is no reason to stop.
                    let _ = answer(request, dem.as_ref(), &info, s.maxzoom);
                }
            });
        }
    });
    Ok(())
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).expect("plain header")
}

fn answer(
    mut request: Request,
    dem: &dyn DemSource,
    info: &serde_json::Value,
    maxzoom: u8,
) -> std::io::Result<()> {
    let send = |request: Request, status: u16, kind: &str, body: Vec<u8>| {
        request.respond(
            Response::from_data(body)
                .with_status_code(status)
                .with_header(header("Content-Type", kind))
                .with_header(header("Cache-Control", "no-store")),
        )
    };
    let path = request.url().split('?').next().unwrap_or("").to_owned();
    match (request.method(), path.as_str()) {
        (Method::Get, "/") => {
            return send(request, 200, "text/html; charset=utf-8", PAGE.into());
        }
        (Method::Get, "/editor.js") => {
            return send(
                request,
                200,
                "text/javascript; charset=utf-8",
                EDITOR.into(),
            );
        }
        (Method::Get, "/info") => {
            return send(request, 200, "application/json", info.to_string().into());
        }
        // What went wrong with the DEM so far; empty when nothing did.
        (Method::Get, "/failure") => {
            let text = dem.failure().unwrap_or_default().to_owned();
            return send(request, 200, "text/plain; charset=utf-8", text.into());
        }
        (Method::Post, _) => {}
        _ => return send(request, 404, "text/plain", "not found".into()),
    }

    let mut body = String::new();
    let read = request
        .as_reader()
        .take(MAX_CONFIG_BYTES)
        .read_to_string(&mut body);
    let config = read
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::from_str::<Config>(&body).map_err(|e| e.to_string()))
        .and_then(|c| c.validate().map(|()| c));
    let config = match config {
        Ok(c) => c,
        Err(e) => return send(request, 400, "text/plain; charset=utf-8", e.into()),
    };
    // The page asks this once before it asks for tiles.
    if path == "/check" {
        return request.respond(Response::empty(204));
    }
    let Some(id) = tile_id(&path).filter(|t| t.z <= maxzoom) else {
        return send(request, 404, "text/plain", "no such tile".into());
    };
    // A bug in one tile must not take the server down.
    match catch_unwind(AssertUnwindSafe(|| render_tile(dem, id, &config))) {
        Ok(Some(tile)) => {
            let gzipped = pmtiles::gzip(&tile.bytes).len();
            request.respond(
                Response::from_data(tile.bytes)
                    .with_header(header("Content-Type", "application/vnd.mapbox-vector-tile"))
                    .with_header(header("Cache-Control", "no-store"))
                    .with_header(header("X-Gzip-Bytes", &gzipped.to_string()))
                    .with_header(header("X-Vertices", &tile.vertices.to_string())),
            )
        }
        Ok(None) => request.respond(Response::empty(204)),
        Err(_) => send(
            request,
            500,
            "text/plain",
            "this tile crashed imhof; see the terminal".into(),
        ),
    }
}

/// The tile in `/tiles/{z}/{x}/{y}`, if there can be one.
fn tile_id(path: &str) -> Option<TileId> {
    let mut parts = path.strip_prefix("/tiles/")?.split('/');
    let z: u8 = parts.next()?.parse().ok().filter(|&z| z <= 24)?;
    let mut number = || parts.next()?.parse::<u32>().ok().filter(|&n| n < 1 << z);
    let id = TileId {
        z,
        x: number()?,
        y: number()?,
    };
    parts.next().is_none().then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_paths() {
        let id = tile_id("/tiles/3/7/0").unwrap();
        assert_eq!((id.z, id.x, id.y), (3, 7, 0));
        for bad in [
            "/tiles/3/8/0",
            "/tiles/3/0",
            "/tiles/3/0/0/0",
            "/tiles/99/0/0",
            "/x",
        ] {
            assert!(tile_id(bad).is_none(), "{bad}");
        }
    }
}
