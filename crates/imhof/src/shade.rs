//! Hillshade from a DEM grid.

use crate::grid::Grid;

/// Shade of each cell in `0..=1`: the cosine between the surface normal and the light.
/// A flat cell gets `sin(altitude)`. `cell_size` gives the ground size of the cells in a row, in
/// metres: on a Mercator map it changes with latitude.
pub fn hillshade(
    dem: &Grid,
    cell_size: impl Fn(usize) -> f32,
    z_factor: f32,
    azimuth_deg: f32,
    altitude_deg: f32,
) -> Grid {
    let az = azimuth_deg.to_radians();
    let alt = altitude_deg.to_radians();
    // Light vector in grid space: x east, y south (rows grow downwards), z up.
    let (lx, ly, lz) = (az.sin() * alt.cos(), -az.cos() * alt.cos(), alt.sin());
    let (w, h) = (dem.width, dem.height);
    let cells: Vec<f32> = (0..h).map(cell_size).collect();
    Grid::from_fn(w, h, |x, y| {
        let (x0, x1) = (x.saturating_sub(1), (x + 1).min(w - 1));
        let (y0, y1) = (y.saturating_sub(1), (y + 1).min(h - 1));
        let cell_size = cells[y];
        let dx =
            z_factor * (dem.get(x1, y) - dem.get(x0, y)) / ((x1 - x0).max(1) as f32 * cell_size);
        let dy =
            z_factor * (dem.get(x, y1) - dem.get(x, y0)) / ((y1 - y0).max(1) as f32 * cell_size);
        let len = (dx * dx + dy * dy + 1.0).sqrt();
        ((-dx * lx - dy * ly + lz) / len).max(0.0)
    })
}

/// Ground size of one pixel, in metres, of a 256-pixel Web Mercator tile at `zoom` and `lat`.
pub fn pixel_size_m(zoom: u8, lat_deg: f64) -> f32 {
    const EARTH_CIRCUMFERENCE: f64 = 40_075_016.686;
    (EARTH_CIRCUMFERENCE * lat_deg.to_radians().cos() / (256.0 * f64::from(1u32 << zoom))) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_ground_is_sin_altitude() {
        let dem = Grid::new(4, 4, 100.0);
        let hs = hillshade(&dem, |_| 30.0, 1.0, 315.0, 45.0);
        assert!((hs.get(1, 1) - 45f32.to_radians().sin()).abs() < 1e-5);
    }

    #[test]
    fn slope_facing_the_light_is_brighter() {
        // Elevation rises towards the south-east, so the slope faces north-west (the default light).
        let dem = Grid::from_fn(5, 5, |x, y| (x + y) as f32 * 10.0);
        let hs = hillshade(&dem, |_| 30.0, 1.0, 315.0, 45.0);
        assert!(hs.get(2, 2) > 45f32.to_radians().sin());
    }
}
