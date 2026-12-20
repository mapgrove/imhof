//! Marching squares: the region `value >= threshold` as closed rings.
//!
//! Samples sit at integer coordinates (sample `(x, y)` is the point `(x, y)`). The grid is padded with
//! "outside" so every ring closes; where a ring crosses into the padding it lies half a cell beyond
//! the last sample, which tile clipping removes. Crossings inside the grid are linearly interpolated.
//!
//! Rings follow the MVT convention for a y-down plane: exteriors have positive signed area
//! (clockwise on screen), holes negative.

use crate::geom::Ring;
use crate::grid::Grid;

const NONE: u32 = u32::MAX;

pub fn contour(grid: &Grid, threshold: f32) -> Vec<Ring> {
    let (w, h) = (grid.width as isize, grid.height as isize);
    let w2 = (w + 2) as usize;
    let total = w2 * (h + 2) as usize * 2;

    let value = |i: isize, j: isize| -> Option<f32> {
        (i >= 0 && j >= 0 && i < w && j < h).then(|| grid.get(i as usize, j as usize))
    };
    let inside = |i: isize, j: isize| value(i, j).is_some_and(|v| v >= threshold);
    // Horizontal edge (i, j)-(i+1, j) and vertical edge (i, j)-(i, j+1).
    let h_edge = |i: isize, j: isize| (((j + 1) as usize * w2 + (i + 1) as usize) * 2) as u32;
    let v_edge = |i: isize, j: isize| h_edge(i, j) + 1;

    let mut next = vec![NONE; total];
    let mut starts = Vec::new();

    for j in -1..h {
        for i in -1..w {
            let c = [
                inside(i, j),
                inside(i + 1, j),
                inside(i + 1, j + 1),
                inside(i, j + 1),
            ];
            let n = c.iter().filter(|&&b| b).count();
            if n == 0 || n == 4 {
                continue;
            }
            // Edges in clockwise order (on screen): top, right, bottom, left. Edge e runs from
            // corner e to corner e+1, so it is an entry when that walk goes from outside to inside.
            let edges = [
                h_edge(i, j),
                v_edge(i + 1, j),
                h_edge(i, j + 1),
                v_edge(i, j),
            ];
            let is_entry = |e: usize| !c[e] && c[(e + 1) % 4];
            let saddle = c == [true, false, true, false] || c == [false, true, false, true];
            let mut link = |from: usize, to: usize| {
                next[edges[from] as usize] = edges[to];
                starts.push(edges[from]);
            };
            if saddle {
                let centre: f32 = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)]
                    .iter()
                    .map(|&(a, b)| value(a, b).unwrap_or(f32::NEG_INFINITY))
                    .sum::<f32>()
                    / 4.0;
                let joined = centre >= threshold;
                for e in (0..4).filter(|&e| is_entry(e)) {
                    link(e, if joined { (e + 3) % 4 } else { (e + 1) % 4 });
                }
            } else {
                let from = (0..4).find(|&e| is_entry(e)).unwrap();
                let to = (0..4).find(|&e| c[e] && !c[(e + 1) % 4]).unwrap();
                link(from, to);
            }
        }
    }

    let point = |key: u32| -> [f32; 2] {
        let cell = (key / 2) as usize;
        let (i, j) = ((cell % w2) as isize - 1, (cell / w2) as isize - 1);
        let (i2, j2) = if key.is_multiple_of(2) {
            (i + 1, j)
        } else {
            (i, j + 1)
        };
        let f = match (value(i, j), value(i2, j2)) {
            (Some(a), Some(b)) if a != b => ((threshold - a) / (b - a)).clamp(0.0, 1.0),
            (Some(_), Some(_)) => 0.5,
            _ => 0.5,
        };
        [
            i as f32 + f * (i2 - i) as f32,
            j as f32 + f * (j2 - j) as f32,
        ]
    };

    let mut rings = Vec::new();
    for s in starts {
        if next[s as usize] == NONE {
            continue;
        }
        let mut ring = Vec::new();
        let mut k = s;
        while next[k as usize] != NONE {
            ring.push(point(k));
            let n = next[k as usize];
            next[k as usize] = NONE;
            k = n;
        }
        // The walk keeps the inside on its left, which is anticlockwise on screen: flip to MVT order.
        ring.reverse();
        rings.push(ring);
    }
    rings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::signed_area;

    #[test]
    fn single_sample_is_one_exterior() {
        let g = Grid::from_fn(3, 3, |x, y| if (x, y) == (1, 1) { 1.0 } else { 0.0 });
        let rings = contour(&g, 0.5);
        assert_eq!(rings.len(), 1);
        assert!(signed_area(&rings[0]) > 0.0);
    }

    #[test]
    fn hole_has_negative_area() {
        let g = Grid::from_fn(5, 5, |x, y| if (x, y) == (2, 2) { 0.0 } else { 1.0 });
        let mut areas: Vec<f32> = contour(&g, 0.5).iter().map(|r| signed_area(r)).collect();
        areas.sort_by(f32::total_cmp);
        assert_eq!(areas.len(), 2);
        assert!(areas[0] < 0.0 && areas[1] > 0.0);
    }

    #[test]
    fn crossing_is_interpolated() {
        let g = Grid::from_fn(4, 1, |x, _| x as f32);
        let rings = contour(&g, 1.25);
        assert_eq!(rings.len(), 1);
        let min_x = rings[0].iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
        assert!((min_x - 1.25).abs() < 1e-5);
    }

    #[test]
    fn saddle_splits_or_joins_by_centre() {
        let split = Grid::from_fn(2, 2, |x, y| if x == y { 1.0 } else { 0.0 });
        assert_eq!(contour(&split, 0.6).len(), 2);
        assert_eq!(contour(&split, 0.4).len(), 1);
    }
}
