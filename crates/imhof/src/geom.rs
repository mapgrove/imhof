//! Ring operations: area, simplification, smoothing and clipping.
//!
//! A ring is open (its last point is not a copy of the first). Signed area follows the MVT
//! convention on a y-down plane: positive for exteriors.

pub type Point = [f32; 2];
pub type Ring = Vec<Point>;

pub fn signed_area(r: &[Point]) -> f32 {
    let n = r.len();
    let mut a = 0.0f64;
    for i in 0..n {
        let (p, q) = (r[i], r[(i + 1) % n]);
        a += f64::from(p[0]) * f64::from(q[1]) - f64::from(q[0]) * f64::from(p[1]);
    }
    (a / 2.0) as f32
}

/// Douglas–Peucker on a closed ring. Keeps at least the anchor and the point farthest from it.
pub fn simplify(r: &[Point], eps: f32) -> Ring {
    if eps <= 0.0 || r.len() < 4 {
        return r.to_vec();
    }
    let mut pts = r.to_vec();
    pts.push(r[0]);
    let n = pts.len();
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((a, b)) = stack.pop() {
        let (pa, pb) = (pts[a], pts[b]);
        let (dx, dy) = (pb[0] - pa[0], pb[1] - pa[1]);
        let len = (dx * dx + dy * dy).sqrt();
        let (mut best, mut at) = (0.0, 0);
        for (i, p) in pts.iter().enumerate().take(b).skip(a + 1) {
            let (px, py) = (p[0] - pa[0], p[1] - pa[1]);
            let d = if len < 1e-6 {
                (px * px + py * py).sqrt()
            } else {
                (px * dy - py * dx).abs() / len
            };
            if d > best {
                best = d;
                at = i;
            }
        }
        if best > eps {
            keep[at] = true;
            stack.push((a, at));
            stack.push((at, b));
        }
    }
    pts.pop();
    pts.into_iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(p))
        .collect()
}

/// Chaikin corner cutting on a closed ring.
pub fn smooth(r: &[Point], iterations: u8) -> Ring {
    let mut p = r.to_vec();
    for _ in 0..iterations {
        let n = p.len();
        let mut o = Vec::with_capacity(n * 2);
        for i in 0..n {
            let (a, b) = (p[i], p[(i + 1) % n]);
            o.push([a[0] * 0.75 + b[0] * 0.25, a[1] * 0.75 + b[1] * 0.25]);
            o.push([a[0] * 0.25 + b[0] * 0.75, a[1] * 0.25 + b[1] * 0.75]);
        }
        p = o;
    }
    p
}

/// Sutherland–Hodgman clip of a ring to an axis-aligned box. Keeps the ring's orientation.
pub fn clip(r: &[Point], min: f32, max: f32) -> Ring {
    let mut out = r.to_vec();
    // (axis, bound, keep-if-greater)
    for (axis, bound, greater) in [
        (0, min, true),
        (0, max, false),
        (1, min, true),
        (1, max, false),
    ] {
        if out.is_empty() {
            break;
        }
        let input = std::mem::take(&mut out);
        let inside = |p: &Point| {
            if greater {
                p[axis] >= bound
            } else {
                p[axis] <= bound
            }
        };
        let n = input.len();
        for i in 0..n {
            let (cur, prev) = (input[i], input[(i + n - 1) % n]);
            let (ci, pi) = (inside(&cur), inside(&prev));
            if ci != pi {
                let t = (bound - prev[axis]) / (cur[axis] - prev[axis]);
                let mut x = [
                    prev[0] + t * (cur[0] - prev[0]),
                    prev[1] + t * (cur[1] - prev[1]),
                ];
                x[axis] = bound;
                out.push(x);
            }
            if ci {
                out.push(cur);
            }
        }
    }
    out
}

/// Even–odd point-in-ring test.
pub fn contains(r: &[[i32; 2]], p: [i32; 2]) -> bool {
    let (px, py) = (f64::from(p[0]) + 0.25, f64::from(p[1]) + 0.25);
    let mut inside = false;
    let n = r.len();
    for i in 0..n {
        let (a, b) = (r[i], r[(i + n - 1) % n]);
        let (ax, ay, bx, by) = (
            f64::from(a[0]),
            f64::from(a[1]),
            f64::from(b[0]),
            f64::from(b[1]),
        );
        if (ay > py) != (by > py) && px < (bx - ax) * (py - ay) / (by - ay) + ax {
            inside = !inside;
        }
    }
    inside
}

pub fn signed_area_i(r: &[[i32; 2]]) -> i64 {
    let n = r.len();
    let mut a = 0i64;
    for i in 0..n {
        let (p, q) = (r[i], r[(i + 1) % n]);
        a += i64::from(p[0]) * i64::from(q[1]) - i64::from(q[0]) * i64::from(p[1]);
    }
    a // twice the area
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(s: f32) -> Ring {
        vec![[0.0, 0.0], [s, 0.0], [s, s], [0.0, s]]
    }

    #[test]
    fn square_is_positive_in_y_down() {
        assert_eq!(signed_area(&square(2.0)), 4.0);
    }

    #[test]
    fn simplify_drops_collinear_points() {
        let r = vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]];
        assert_eq!(simplify(&r, 0.1).len(), 4);
    }

    #[test]
    fn clip_cuts_to_box_and_keeps_orientation() {
        let c = clip(&square(10.0), -1.0, 5.0);
        assert!((signed_area(&c) - 25.0).abs() < 1e-4);
    }

    #[test]
    fn contains_works() {
        let r = vec![[0, 0], [10, 0], [10, 10], [0, 10]];
        assert!(contains(&r, [5, 5]));
        assert!(!contains(&r, [11, 5]));
    }
}
