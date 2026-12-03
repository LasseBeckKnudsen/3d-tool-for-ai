//! Medial-axis skeleton of a 2D silhouette: branches of points, each with the local radius
//! (distance to the outline). Discs of those radii along the branches rebuild the silhouette,
//! which is what lets a flat picture become limbs with round cross-sections.

/// One skeleton branch. Points are (x, y, radius) in grid cells.
pub struct Branch {
    pub pts: Vec<[f64; 3]>,
    /// The branch starts / ends at a free tip (not at a junction).
    pub tip_a: bool,
    pub tip_b: bool,
}

/// Chamfer distance to the nearest outside cell. Cells off the grid count as outside.
pub fn distance(inside: &[bool], w: usize, h: usize) -> Vec<f32> {
    const D: f32 = std::f32::consts::SQRT_2;
    let mut d: Vec<f32> = inside.iter().map(|b| if *b { f32::MAX } else { 0.0 }).collect();
    let at = |d: &Vec<f32>, x: isize, y: isize| -> f32 { if x < 0 || y < 0 || x >= w as isize || y >= h as isize { 0.0 } else { d[y as usize * w + x as usize] } };
    for y in 0..h as isize {
        for x in 0..w as isize {
            let i = y as usize * w + x as usize;
            if d[i] > 0.0 {
                d[i] = d[i].min(at(&d, x - 1, y) + 1.0).min(at(&d, x, y - 1) + 1.0).min(at(&d, x - 1, y - 1) + D).min(at(&d, x + 1, y - 1) + D);
            }
        }
    }
    for y in (0..h as isize).rev() {
        for x in (0..w as isize).rev() {
            let i = y as usize * w + x as usize;
            if d[i] > 0.0 {
                d[i] = d[i].min(at(&d, x + 1, y) + 1.0).min(at(&d, x, y + 1) + 1.0).min(at(&d, x + 1, y + 1) + D).min(at(&d, x - 1, y + 1) + D);
            }
        }
    }
    d
}

/// Zhang-Suen thinning to a one-cell-wide skeleton.
pub fn thin(inside: &[bool], w: usize, h: usize) -> Vec<bool> {
    let mut g = inside.to_vec();
    let nb = |g: &Vec<bool>, x: usize, y: usize| -> [bool; 8] {
        let at = |dx: isize, dy: isize| -> bool {
            let (xx, yy) = (x as isize + dx, y as isize + dy);
            xx >= 0 && yy >= 0 && xx < w as isize && yy < h as isize && g[yy as usize * w + xx as usize]
        };
        // P2..P9: N, NE, E, SE, S, SW, W, NW
        [at(0, -1), at(1, -1), at(1, 0), at(1, 1), at(0, 1), at(-1, 1), at(-1, 0), at(-1, -1)]
    };
    loop {
        let mut changed = false;
        for pass in 0..2 {
            let mut kill = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    if !g[y * w + x] {
                        continue;
                    }
                    let p = nb(&g, x, y);
                    let count = p.iter().filter(|b| **b).count();
                    if !(2..=6).contains(&count) {
                        continue;
                    }
                    let trans = (0..8).filter(|i| !p[*i] && p[(*i + 1) % 8]).count();
                    if trans != 1 {
                        continue;
                    }
                    let ok = if pass == 0 { !(p[0] && p[2] && p[4]) && !(p[2] && p[4] && p[6]) } else { !(p[0] && p[2] && p[6]) && !(p[0] && p[4] && p[6]) };
                    if ok {
                        kill.push(y * w + x);
                    }
                }
            }
            changed |= !kill.is_empty();
            for i in kill {
                g[i] = false;
            }
        }
        if !changed {
            break;
        }
    }
    g
}

fn neighbours(sk: &[bool], w: usize, h: usize, i: usize) -> Vec<usize> {
    let (x, y) = ((i % w) as isize, (i / w) as isize);
    let on = |xx: isize, yy: isize| xx >= 0 && yy >= 0 && xx < w as isize && yy < h as isize && sk[yy as usize * w + xx as usize];
    let mut out = Vec::with_capacity(4);
    for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        if on(x + dx, y + dy) {
            out.push(((y + dy) as usize) * w + (x + dx) as usize);
        }
    }
    // A diagonal step counts only when no orthogonal cell already links the two.
    for (dx, dy) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
        if on(x + dx, y + dy) && !on(x + dx, y) && !on(x, y + dy) {
            out.push(((y + dy) as usize) * w + (x + dx) as usize);
        }
    }
    out
}

/// Walk the skeleton into raw branches: (cells in order, tip at start, tip at end).
fn trace(sk: &[bool], w: usize, h: usize) -> Vec<(Vec<usize>, bool, bool)> {
    let cells: Vec<usize> = (0..w * h).filter(|i| sk[*i]).collect();
    let deg: std::collections::HashMap<usize, usize> = cells.iter().map(|i| (*i, neighbours(sk, w, h, *i).len())).collect();
    let key = |i: usize| deg[&i] != 2;
    let mut seen: std::collections::HashSet<(usize, usize)> = Default::default();
    let mut out = Vec::new();
    let walk = |start: usize, first: usize, seen: &mut std::collections::HashSet<(usize, usize)>| -> Option<Vec<usize>> {
        if !seen.insert((start.min(first), start.max(first))) {
            return None;
        }
        let mut path = vec![start, first];
        let (mut prev, mut cur) = (start, first);
        while !key(cur) {
            let next = neighbours(sk, w, h, cur).into_iter().find(|n| *n != prev);
            let Some(n) = next else { break };
            if !seen.insert((cur.min(n), cur.max(n))) {
                break;
            }
            path.push(n);
            prev = cur;
            cur = n;
            if cur == start {
                break;
            }
        }
        Some(path)
    };
    for &c in &cells {
        if key(c) {
            for n in neighbours(sk, w, h, c) {
                if let Some(p) = walk(c, n, &mut seen) {
                    let (a, b) = (deg[&p[0]] == 1, deg[p.last().unwrap()] == 1);
                    out.push((p, a, b));
                }
            }
        }
    }
    // Closed loops with no tip or junction.
    for &c in &cells {
        if deg[&c] == 2 {
            if let Some(n) = neighbours(sk, w, h, c).into_iter().find(|n| !seen.contains(&(c.min(*n), c.max(*n)))) {
                if let Some(p) = walk(c, n, &mut seen) {
                    out.push((p, false, false));
                }
            }
        }
    }
    out
}

/// Skeleton branches of a silhouette, with short spurs (outline noise) pruned away.
pub fn branches(inside: &[bool], w: usize, h: usize) -> Vec<Branch> {
    let dist = distance(inside, w, h);
    let mut sk = thin(inside, w, h);
    for _ in 0..12 {
        let raw = trace(&sk, w, h);
        if raw.len() <= 1 {
            break;
        }
        let mut cut = false;
        for (p, a, b) in &raw {
            if *a == *b {
                continue; // inner branch, or a lone stick: keep
            }
            // A spur is a tip branch no longer than the body is wide where it leaves it.
            let (root, cells) = if *a { (*p.last().unwrap(), &p[..p.len() - 1]) } else { (p[0], &p[1..]) };
            if (p.len() as f32) < dist[root] * 1.25 + 2.0 {
                for c in cells {
                    sk[*c] = false;
                }
                cut = true;
            }
        }
        if !cut {
            break;
        }
    }
    trace(&sk, w, h)
        .into_iter()
        .filter(|(p, _, _)| p.len() >= 2)
        .map(|(p, tip_a, tip_b)| {
            let pt = |c: usize| [(c % w) as f64 + 0.5, (c / w) as f64 + 0.5, (dist[c] as f64 - 0.5).max(0.5)];
            let mut pts: Vec<[f64; 3]> = vec![pt(p[0])];
            for &c in &p[1..p.len() - 1] {
                let (q, l) = (pt(c), *pts.last().unwrap());
                let gap = ((q[0] - l[0]).powi(2) + (q[1] - l[1]).powi(2)).sqrt();
                if gap >= (q[2] * 0.6).max(2.5) {
                    pts.push(q);
                }
            }
            pts.push(pt(*p.last().unwrap()));
            Branch { pts, tip_a, tip_b }
        })
        .collect()
}
