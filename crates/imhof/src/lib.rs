//! # imhof
//!
//! Vector hillshade tiles from any DEM. Each tile holds a few shadow and highlight levels as
//! polygons in MVT or MLT (`class` = `shadow` | `highlight`, `level` = 0 for the broadest), which a map style
//! fills with low opacity. The result is the flat, stepped terrain shading of many map apps,
//! restyleable at any zoom.
//!
//! ```no_run
//! use imhof::{render_tile, Config, Synthetic, TileId};
//! let tile = render_tile(&Synthetic::new(7), TileId { z: 12, x: 3502, y: 1577 }, &Config::default());
//! ```
//!
//! Named after Eduard Imhof (1895–1986), whose *Cartographic Relief Presentation* set the
//! standard for shaded relief.

pub mod config;
pub mod contour;
pub mod dem;
pub mod geom;
pub mod grid;
pub mod mlt;
mod mosaic;
pub mod mvt;
pub mod pmtiles;
mod pmtiles_reader;
pub mod shade;
pub mod terrarium;
pub mod terrarium_pmtiles;
pub mod tile;

pub use config::{Config, Encoding, Override, Style};
pub use dem::{DemSource, Synthetic};
pub use grid::Grid;
pub use terrarium::TerrariumDir;
pub use terrarium_pmtiles::TerrariumPmtiles;
pub use tile::{
    render_levels, render_tile, render_tile_as, Levels, TileFormat, TileId, TileOutput, TILE_PX,
};
