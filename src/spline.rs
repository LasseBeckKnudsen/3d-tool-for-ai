//! Curves for organic modelling: Catmull-Rom (cubic Hermite) splines that pass through
//! their control points, with tangents clamped to each span so short spans next to long
//! ones neither loop nor overshoot much, corners that stay
//! sharp where asked, resampling by arc length that keeps those corners, and
//! rotation-minimising frames (double reflection, Wang et al. 2008) for sweeps.

use crate::mesh::V3;

/// A curve sampled densely: the points, and which of them are kept corners.
pub struct Dense {
    pub pts: Vec<V3>,
    pub corner: Vec<bool>,
    pub closed: bool,
}

/// Sample a spline through `ctl`. `sharp[i]` keeps control point i a hard corner (the
/// curve is split there). `per_span` samples per span between control points (1 =
/// straight lines). Open ends extend by reflection so the ends are not pulled.
pub fn dense(ctl: &[V3], closed: bool, sharp: &[bool], per_span: usize) -> Dense {
    let n = ctl.len();
    let per = per_span.max(1);
    if n < 2 {
        return Dense { pts: ctl.to_vec(), corner: vec![true; n], closed };
    }
    let is_sharp = |i: usize| sharp.get(i).copied().unwrap_or(false);
    let mut pts = vec![];
    let mut corner = vec![];
    let spans = if closed { n } else { n - 1 };
    // Tangent at each point: the Catmull-Rom difference of its neighbours, one-sided at a
    // sharp point or an open end.
    let tangent = |i: usize, toward_next: bool| -> V3 {
        let open_end = !closed && (i == 0 || i == n - 1);
        if is_sharp(i) || open_end {
            return if toward_next { ctl[(i + 1) % n] - ctl[i] } else { ctl[i] - ctl[(i + n - 1) % n] };
        }
        (ctl[(i + 1) % n] - ctl[(i + n - 1) % n]) * 0.5
    };
    for i in 0..spans {
        let i1 = (i + 1) % n;
        let p1 = ctl[i];
        let p2 = ctl[i1];
        let chord = (p2 - p1).length();
        // Clamp both tangents to the span's own length: no loops on short spans next to
        // long ones, and far less bulge between far-apart points.
        let clamp = |m: V3| if m.length() > chord { m * (chord / m.length()) } else { m };
        let m1 = clamp(tangent(i, true));
        let m2 = clamp(tangent(i1, false));
        for k in 0..per {
            let t = k as f64 / per as f64;
            let (t2, t3) = (t * t, t * t * t);
            let q = p1 * (2.0 * t3 - 3.0 * t2 + 1.0) + m1 * (t3 - 2.0 * t2 + t) + p2 * (-2.0 * t3 + 3.0 * t2) + m2 * (t3 - t2);
            pts.push(if k == 0 { p1 } else { q });
            corner.push(k == 0 && (is_sharp(i) || (!closed && i == 0)));
        }
    }
    if !closed {
        pts.push(ctl[n - 1]);
        corner.push(true);
    }
    Dense { pts, corner, closed }
}

fn seg_lengths(p: &[V3], closed: bool) -> Vec<f64> {
    let n = p.len();
    let m = if closed { n } else { n - 1 };
    (0..m).map(|i| (p[(i + 1) % n] - p[i]).length()).collect()
}

/// Resample to exactly `count` points spread evenly by length, keeping every corner
/// exactly (corners take their share of the count first). The first point is always
/// the first control point.
pub fn resample(d: &Dense, count: usize) -> Vec<V3> {
    let n = d.pts.len();
    if n < 2 {
        return d.pts.clone();
    }
    let start = 0;
    let pts: Vec<V3> = (0..n).map(|i| d.pts[(start + i) % n]).collect();
    let cor: Vec<bool> = (0..n).map(|i| d.corner[(start + i) % n]).collect();
    // Pieces between corners (indices into pts; for closed, wrap to n).
    let mut cuts: Vec<usize> = (0..n).filter(|i| cor[*i] || *i == 0).collect();
    let end = if d.closed { n } else { n - 1 };
    if !d.closed && *cuts.last().unwrap() != n - 1 {
        cuts.push(n - 1);
    }
    if d.closed {
        cuts.push(n);
    }
    cuts.dedup();
    let pieces: Vec<(usize, usize)> = cuts.windows(2).map(|w| (w[0], w[1])).collect();
    let at = |i: usize| pts[i % n];
    let len_of = |(a, b): (usize, usize)| (a..b).map(|i| (at(i + 1) - at(i)).length()).sum::<f64>();
    let lens: Vec<f64> = pieces.iter().map(|p| len_of(*p)).collect();
    let total: f64 = lens.iter().sum::<f64>().max(1e-12);
    // Points shared by the pieces: their starts (and the open end).
    let fixed = pieces.len() + if d.closed { 0 } else { 1 };
    let free = count.saturating_sub(fixed);
    // Largest-remainder split of the free points over the pieces by length.
    let raw: Vec<f64> = lens.iter().map(|l| free as f64 * l / total).collect();
    let mut alloc: Vec<usize> = raw.iter().map(|r| r.floor() as usize).collect();
    let mut left = free - alloc.iter().sum::<usize>();
    let mut order: Vec<usize> = (0..raw.len()).collect();
    order.sort_by(|a, b| (raw[*b] - raw[*b].floor()).partial_cmp(&(raw[*a] - raw[*a].floor())).unwrap());
    for i in order {
        if left == 0 {
            break;
        }
        alloc[i] += 1;
        left -= 1;
    }
    let mut out = vec![];
    for (pi, &(a, b)) in pieces.iter().enumerate() {
        let k = alloc[pi];
        let l = lens[pi];
        out.push(at(a));
        // k interior points at even spacing along the piece.
        let mut seg = a;
        let mut acc = 0.0;
        for j in 1..=k {
            let target = l * j as f64 / (k + 1) as f64;
            while seg < b && acc + (at(seg + 1) - at(seg)).length() < target {
                acc += (at(seg + 1) - at(seg)).length();
                seg += 1;
            }
            if seg >= b {
                out.push(at(b));
                continue;
            }
            let sl = (at(seg + 1) - at(seg)).length().max(1e-12);
            out.push(at(seg).lerp(at(seg + 1), ((target - acc) / sl).clamp(0.0, 1.0)));
        }
    }
    if !d.closed {
        out.push(at(end));
    }
    let _ = seg_lengths;
    out
}

/// Resample a closed polyline by arc length, starting at its first point.
pub fn resample_closed(poly: &[V3], count: usize) -> Vec<V3> {
    let d = Dense { pts: poly.to_vec(), corner: vec![false; poly.len()], closed: true };
    resample(&d, count)
}

/// Rotation-minimising frames along a polyline: (tangent, normal) per point, normal
/// starting from `up` made square to the first tangent.
pub fn frames(path: &[V3], closed: bool, up: V3) -> Vec<(V3, V3)> {
    let n = path.len();
    let tan = |i: usize| -> V3 {
        let prev = if i == 0 { if closed { path[n - 1] } else { path[0] } } else { path[i - 1] };
        let next = if i == n - 1 { if closed { path[0] } else { path[n - 1] } } else { path[i + 1] };
        let t = (next - prev).normalize_or_zero();
        if t.length() < 0.5 { (path[(i + 1).min(n - 1)] - path[i.saturating_sub(1)]).normalize_or_zero() } else { t }
    };
    let mut out = Vec::with_capacity(n);
    let t0 = tan(0);
    let mut r = up - t0 * up.dot(t0);
    if r.length() < 1e-6 {
        r = if t0.z.abs() < 0.9 { V3::Z - t0 * t0.z } else { V3::X - t0 * t0.x };
    }
    let mut r = r.normalize();
    out.push((t0, r));
    for i in 0..n - 1 {
        let ti = out[i].0;
        let v1 = path[i + 1] - path[i];
        let c1 = v1.dot(v1);
        if c1 < 1e-20 {
            out.push((ti, r));
            continue;
        }
        let rl = r - v1 * (2.0 / c1 * v1.dot(r));
        let tl = ti - v1 * (2.0 / c1 * v1.dot(ti));
        let t1 = tan(i + 1);
        let v2 = t1 - tl;
        let c2 = v2.dot(v2);
        r = if c2 < 1e-20 { rl } else { rl - v2 * (2.0 / c2 * v2.dot(rl)) };
        r = (r - t1 * r.dot(t1)).normalize_or_zero();
        out.push((t1, r));
    }
    out
}

/// Catmull-Rom (uniform) through scalar values at positions `at` (rising), evaluated at x;
/// clamped so it never overshoots far past its neighbours.
pub fn interp(at: &[f64], val: &[f64], x: f64) -> f64 {
    let n = at.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 || x <= at[0] {
        return val[0];
    }
    if x >= at[n - 1] {
        return val[n - 1];
    }
    let i = at.iter().rposition(|a| *a <= x).unwrap_or(0).min(n - 2);
    let t = ((x - at[i]) / (at[i + 1] - at[i]).max(1e-12)).clamp(0.0, 1.0);
    let g = |k: isize| val[k.clamp(0, n as isize - 1) as usize];
    let (a, b, c, d) = (g(i as isize - 1), g(i as isize), g(i as isize + 1), g(i as isize + 2));
    let v = 0.5 * ((2.0 * b) + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t + (-a + 3.0 * b - 3.0 * c + d) * t * t * t);
    let (lo, hi) = (b.min(c), b.max(c));
    let pad = 0.15 * (hi - lo);
    v.clamp(lo - pad, hi + pad)
}

/// Which control points are sharp, from a JSON value: true (all), false/absent (none),
/// or a list of indices.
pub fn sharp_from(v: Option<&serde_json::Value>, n: usize) -> Result<Vec<bool>, String> {
    match v {
        None | Some(serde_json::Value::Bool(false)) => Ok(vec![false; n]),
        Some(serde_json::Value::Bool(true)) => Ok(vec![true; n]),
        Some(serde_json::Value::Array(l)) => {
            let mut out = vec![false; n];
            for x in l {
                let i = x.as_u64().ok_or("'corners' lists point indices counted from 0")? as usize;
                if i >= n {
                    return Err(format!("'corners' index {i} is past the last point ({})", n - 1));
                }
                out[i] = true;
            }
            Ok(out)
        }
        _ => Err("'corners' is true (every point a corner), false, or a list of point indices counted from 0".into()),
    }
}

/// Signed area of a closed 2D loop given as V3 with z ignored.
pub fn area2(p: &[V3]) -> f64 {
    let n = p.len();
    (0..n).map(|i| p[i].x * p[(i + 1) % n].y - p[(i + 1) % n].x * p[i].y).sum::<f64>() * 0.5
}

/// Do two segments of a closed 2D loop cross (z ignored)? Used to reject self-crossing outlines.
pub fn self_crossing(p: &[V3]) -> bool {
    let n = p.len();
    let cross = |a: V3, b: V3, c: V3| (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    for i in 0..n {
        let (a, b) = (p[i], p[(i + 1) % n]);
        for j in i + 2..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let (c, d) = (p[j], p[(j + 1) % n]);
            let (d1, d2, d3, d4) = (cross(a, b, c), cross(a, b, d), cross(c, d, a), cross(c, d, b));
            if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passes_through_points_and_keeps_corners() {
        let ctl = vec![V3::new(0.0, 0.0, 0.0), V3::new(1.0, 0.0, 0.0), V3::new(1.0, 1.0, 0.0), V3::new(0.0, 1.0, 0.0)];
        let d = dense(&ctl, true, &[true, false, true, false], 8);
        assert!(d.pts.contains(&ctl[1]));
        let r = resample(&d, 20);
        assert_eq!(r.len(), 20);
        assert!(r.contains(&ctl[0]) && r.contains(&ctl[2]));
        let open = dense(&ctl, false, &[], 4);
        let r = resample(&open, 9);
        assert_eq!(r.len(), 9);
        assert_eq!(r[0], ctl[0]);
        assert_eq!(*r.last().unwrap(), ctl[3]);
    }
    #[test]
    fn frames_stay_square() {
        let p: Vec<V3> = (0..20).map(|i| V3::new((i as f64 * 0.3).cos(), (i as f64 * 0.3).sin(), i as f64 * 0.1)).collect();
        for (t, r) in frames(&p, false, V3::Z) {
            assert!(t.dot(r).abs() < 1e-6);
        }
    }
}
