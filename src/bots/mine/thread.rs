use std::collections::HashMap;

use serde_json::Value;

use super::look::{Look, choices, text};
use super::paint::{Card, KEY, View, accent_of, fill, from_hls, hex, hls, linear, mix, room};
use super::shape::{Point, point};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Paint {
    Body,
    Accent,
    Brass,
}

#[derive(Clone, Debug)]
enum Part {
    Hoop { name: String, at: Point, size: [f64; 2], turn: Point, arc: [f64; 2] },
    Bar { name: String, from: Point, to: Point },
    Threads { from: String, to: String, twist: f64, count: f64, times: f64, paint: Paint },
    Ball { at: Point, size: f64, paint: Paint },
    Block { at: Point, size: Point },
}

fn flat(name: &str, z: f64, size: f64) -> Part {
    Part::Hoop { name: name.into(), at: [0., 0., z], size: [size; 2], turn: [0.; 3], arc: [0., 360.] }
}

fn facing(name: &str, y: f64, z: f64, size: f64, arc: [f64; 2]) -> Part {
    Part::Hoop { name: name.into(), at: [0., y, z], size: [size; 2], turn: [90., 0., 0.], arc }
}

fn bar(name: &str, from: Point, to: Point) -> Part {
    Part::Bar { name: name.into(), from, to }
}

fn threads(from: &str, to: &str, twist: f64, count: f64) -> Part {
    Part::Threads { from: from.into(), to: to.into(), twist, count, times: 1., paint: Paint::Body }
}

fn ball(at: Point, size: f64) -> Part {
    Part::Ball { at, size, paint: Paint::Accent }
}

impl Part {
    fn accent(mut self) -> Self {
        if let Self::Threads { paint, .. } = &mut self {
            *paint = Paint::Accent;
        }
        self
    }

    fn times(mut self, many: f64) -> Self {
        if let Self::Threads { times, .. } = &mut self {
            *times = many;
        }
        self
    }

    fn read(said: &Value) -> Option<Self> {
        let name = |key: &str| said[key].as_str().unwrap_or_default().to_string();
        let two = |v: &Value| Some([v[0].as_f64()?, v[1].as_f64()?]);
        let paint = |usual| match said["paint"].as_str() {
            Some("accent") => Paint::Accent,
            Some("body") => Paint::Body,
            _ => usual,
        };
        Some(match said["shape"].as_str()? {
            "hoop" => Self::Hoop {
                name: name("name"),
                at: point(&said["at"])?,
                size: two(&said["size"])?,
                turn: point(&said["turn"]).unwrap_or_default(),
                arc: two(&said["arc"]).unwrap_or([0., 360.]),
            },
            "bar" => Self::Bar { name: name("name"), from: point(&said["from"])?, to: point(&said["to"])? },
            "threads" => Self::Threads {
                from: name("from"),
                to: name("to"),
                twist: said["twist"].as_f64().unwrap_or_default(),
                count: said["count"].as_f64().unwrap_or(60.),
                times: said["times"].as_f64().unwrap_or(1.),
                paint: paint(Paint::Body),
            },
            "ball" => Self::Ball { at: point(&said["at"])?, size: said["size"].as_f64()?, paint: paint(Paint::Accent) },
            _ => Self::Block { at: point(&said["at"])?, size: point(&said["size"])? },
        })
    }
}

const ROUND: [f64; 2] = [0., 360.];
const HALF: [f64; 2] = [0., 180.];

fn spun(kind: &str) -> (Vec<Part>, Vec<Point>) {
    match kind {
        "disc" => (
            vec![
                facing("a", -15., 58., 37., ROUND),
                facing("b", 15., 58., 37., ROUND),
                threads("a", "b", 120., 72.),
                ball([0., 0., 58.], 9.),
            ],
            vec![[0., -15., 21.], [0., 15., 21.]],
        ),
        "ring" => (
            vec![
                facing("a", 0., 58., 38., ROUND),
                facing("b", -13., 58., 17., ROUND),
                facing("c", 13., 58., 17., ROUND),
                threads("a", "b", 70., 72.),
                threads("a", "c", -70., 72.).accent(),
            ],
            vec![[0., 0., 20.]],
        ),
        "drum" => (
            vec![flat("a", 24., 27.), flat("b", 92., 27.), threads("a", "b", 100., 72.), ball([0., 0., 58.], 7.)],
            vec![[0., 0., 24.]],
        ),
        "hopper" => (
            vec![
                flat("a", 92., 38.),
                flat("b", 46., 15.),
                flat("c", 20., 0.8),
                threads("a", "b", 110., 72.),
                threads("b", "c", 0., 36.).accent(),
            ],
            vec![[0., 0., 20.]],
        ),
        "tower" => (
            vec![
                bar("a", [-18., 0., 16.], [-18., 0., 98.]),
                bar("b", [-44., 0., 64.], [46., 0., 82.]),
                bar("c", [-18., 0., 98.], [-18., 0., 72.]),
                bar("d", [-18., 0., 16.], [-18., 0., 68.]),
                bar("e", [-18., 0., 69.], [46., 0., 82.]),
                bar("f", [-18., 0., 69.], [-44., 0., 64.]),
                threads("c", "e", 0., 30.),
                threads("c", "f", 0., 18.),
                threads("d", "e", 0., 34.).accent(),
                bar("g", [43., 0., 81.], [43., 0., 52.]),
                Part::Ball { at: [43., 0., 46.], size: 7., paint: Paint::Body },
            ],
            vec![[-18., 0., 16.]],
        ),
        "fan" => (
            vec![
                facing("a", 0., 36., 50., [-12., 192.]),
                facing("b", -9., 36., 9., ROUND),
                facing("c", 9., 36., 9., ROUND),
                threads("a", "b", 40., 84.),
                threads("a", "c", -40., 60.).accent(),
            ],
            vec![[0., 0., 27.]],
        ),
        "steps" => {
            let step = |(i, w): (usize, f64)| {
                let (y, z) = (if i % 2 == 0 { 9. } else { -9. }, 24. + i as f64 * 22.);
                bar(&i.to_string(), [-w, y, z], [w, y, z])
            };
            let mut all: Vec<Part> = [12., 24., 36., 46.].into_iter().enumerate().map(step).collect();
            all.extend([
                threads("0", "1", 0., 26.).accent(),
                threads("1", "2", 0., 38.),
                threads("2", "3", 0., 50.),
                bar("p", [0., 9., 24.], [0., -9., 90.]),
            ]);
            (all, vec![[0., 9., 24.]])
        }
        "arch" => (
            vec![
                facing("a", -11., 48., 42., HALF),
                facing("b", 11., 48., 22., HALF),
                bar("c", [42., -11., 12.], [42., -11., 48.]),
                bar("d", [22., 11., 12.], [22., 11., 48.]),
                bar("e", [-42., -11., 12.], [-42., -11., 48.]),
                bar("f", [-22., 11., 12.], [-22., 11., 48.]),
                threads("a", "b", 0., 72.),
                threads("c", "d", 0., 20.),
                threads("e", "f", 0., 20.),
                ball([0., 0., 44.], 7.),
            ],
            vec![[-32., 0., 12.], [32., 0., 12.]],
        ),
        "cliff" => (
            vec![
                bar("a", [-46., -9., 92.], [-4., 3., 24.]),
                bar("b", [46., -9., 84.], [4., 3., 24.]),
                bar("c", [0., 5., 20.], [0., 20., 90.]),
                threads("a", "c", 0., 40.),
                threads("b", "c", 0., 40.),
                threads("a", "b", 0., 34.).times(-1.).accent(),
            ],
            vec![[0., 5., 20.]],
        ),
        "stack" => (
            vec![
                flat("0", 20., 31.),
                flat("1", 44., 15.),
                flat("2", 68., 31.),
                flat("3", 92., 15.),
                threads("0", "1", 70., 50.),
                threads("1", "2", 70., 50.).accent(),
                threads("2", "3", 70., 50.),
            ],
            vec![[0., 0., 20.]],
        ),
        "ball" => (
            vec![
                facing("a", 0., 58., 38., ROUND),
                threads("a", "a", 0., 110.).times(2.),
                flat("b", 58., 38.),
                ball([0., 0., 58.], 5.),
            ],
            vec![[0., 0., 20.]],
        ),
        _ => {
            let mid = [0., 0., 58.];
            (
                vec![
                    bar("a", mid, [0., 0., 98.]),
                    bar("b", mid, [40., 0., 58.]),
                    bar("c", mid, [0., 0., 18.]),
                    bar("d", mid, [-40., 0., 58.]),
                    threads("a", "b", 0., 30.).times(-1.),
                    threads("b", "c", 0., 30.).times(-1.).accent(),
                    threads("c", "d", 0., 30.).times(-1.),
                    threads("d", "a", 0., 30.).times(-1.).accent(),
                ],
                vec![[0., 0., 18.]],
            )
        }
    }
}

fn woven(look: &Look) -> Vec<Part> {
    let own = look.get("strung").and_then(Value::as_array).filter(|s| !s.is_empty());
    let form = Some(text(look, "form")).filter(|f| choices("form").contains(f)).unwrap_or("disc");
    let (parts, feet) = match own {
        Some(own) => (own.iter().filter_map(Part::read).collect(), Vec::new()),
        None => spun(form),
    };
    let weave = Some(text(look, "weave")).filter(|w| !w.is_empty()).unwrap_or("crossed");
    let mut out = Vec::new();
    for mut part in parts {
        if let Part::Threads { count, twist, .. } = &mut part {
            match weave {
                "open" | "crossed" => {
                    *count = (*count * if weave == "open" { 0.55 } else { 0.7 }).round_ties_even().max(2.)
                }
                "twisted" => *twist = if *twist == 0. { 30. } else { *twist * 1.35 },
                _ => {}
            }
            if weave == "crossed" && *twist != 0. {
                let mut other = part.clone();
                if let Part::Threads { twist, .. } = &mut other {
                    *twist = -*twist;
                }
                out.push(other);
            }
        }
        out.push(part);
    }
    if feet.is_empty() {
        return out;
    }
    let least = |i: usize| feet.iter().map(|p| p[i]).fold(f64::MAX, f64::min);
    let most = |i: usize| feet.iter().map(|p| p[i]).fold(f64::MIN, f64::max);
    let (left, right, deep) = (least(0), most(0), most(1));
    let mid = (left + right) / 2.;
    match text(look, "stand") {
        "pins" => {
            for p in &feet {
                out.extend([-1., 1.].map(|side| bar("", [p[0] + side * 7., p[1], 0.], *p)));
            }
        }
        "tripod" if right - left > 20. => {
            for p in &feet {
                out.extend([-1., 1.].map(|side| bar("", [p[0] * 1.25, side * 20., 0.], *p)));
            }
        }
        "tripod" => {
            for i in 0..3 {
                let (s, c) = (90. + f64::from(i) * 120f64).to_radians().sin_cos();
                let off = |p: &Point| if i == 0 { -p[1] } else { p[1] + (p[0] - c * 60.).abs() };
                let near = feet.iter().copied().min_by(|a, b| off(a).total_cmp(&off(b))).unwrap_or_default();
                out.push(bar("", [mid + c * (26. + right - mid), s * 24., 0.], near));
            }
        }
        _ => {
            out.push(Part::Block { at: [mid, 0., 5.], size: [right - left + 30., 2. * deep + 20., 10.] });
            out.extend(feet.iter().map(|p| bar("", [p[0] * 0.9 + mid * 0.1, p[1] * 0.6, 10.], *p)));
        }
    }
    out
}

struct Line {
    from: Point,
    to: Point,
    paint: Paint,
    thick: f64,
}

pub struct Loom {
    lines: Vec<Line>,
    solid: Vec<Part>,
    tall: f64,
    wide: f64,
}

fn along(part: &Part, t: f64) -> Point {
    match part {
        Part::Hoop { at, size, turn, arc, .. } => {
            let (s, c) = (arc[0] + (arc[1] - arc[0]) * t).to_radians().sin_cos();
            let (x, y) = (size[0] * c, size[1] * s);
            let [(sx, cx), (sy, cy), (sz, cz)] = turn.map(|v| v.to_radians().sin_cos());
            let (y, z) = (y * cx, y * sx);
            let (x, z) = (x * cy + z * sy, z * cy - x * sy);
            let (x, y) = (x * cz - y * sz, x * sz + y * cz);
            [at[0] + x, at[1] + y, at[2] + z]
        }
        Part::Bar { from, to, .. } => between(from, to, t),
        _ => [0.; 3],
    }
}

fn between(a: &Point, b: &Point, t: f64) -> Point {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn closed(part: &Part) -> bool {
    matches!(part, Part::Hoop { arc, .. } if (arc[1] - arc[0]).abs() >= 360.)
}

pub fn loom(look: &Look, fine: bool) -> Loom {
    let (mut lines, mut solid, mut ways) = (Vec::new(), Vec::new(), HashMap::new());
    let mut string = |dots: Vec<Point>, paint, thick| {
        lines.extend(dots.windows(2).map(|d| Line { from: d[0], to: d[1], paint, thick }));
    };
    for part in woven(look) {
        match &part {
            Part::Hoop { name, arc, .. } => {
                let whole = (arc[1] - arc[0]).abs().min(360.) / 360.;
                let many = (if fine { 48. } else { 26. } * whole).round_ties_even().max(4.) as i32;
                let dots = (0..=many).map(|i| along(&part, f64::from(i) / f64::from(many)));
                string(dots.collect(), Paint::Brass, 1.5);
                ways.insert(name.clone(), part.clone());
            }
            Part::Bar { name, .. } => {
                string((0..5).map(|i| along(&part, f64::from(i) / 4.)).collect(), Paint::Brass, 1.5);
                ways.insert(name.clone(), part.clone());
            }
            Part::Threads { from, to, twist, count, times, paint } => {
                let (Some(one), Some(two)) = (ways.get(from), ways.get(to)) else { continue };
                let many = if fine { *count } else { (count / 2.).floor().max(2.) } as i32;
                for i in 0..many {
                    let t = f64::from(i) / f64::from(if closed(one) { many } else { (many - 1).max(1) });
                    let u = match closed(two) {
                        true => (t * times + twist / 360.).rem_euclid(1.),
                        false if *times > 0. => t,
                        false => 1. - t,
                    };
                    let (a, b) = (along(one, t), along(two, u));
                    if (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2]) < 0.5 {
                        continue;
                    }
                    let cut = if fine { 3 } else { 1 };
                    string((0..=cut).map(|k| between(&a, &b, f64::from(k) / f64::from(cut))).collect(), *paint, 0.42);
                }
            }
            _ => solid.push(part),
        }
    }
    let points = || lines.iter().flat_map(|l| [l.from, l.to]);
    let (mut tall, mut wide) = (20f64, 10f64);
    for p in points() {
        (tall, wide) = (tall.max(p[2]), wide.max(p[0].hypot(p[1])));
    }
    Loom { lines, solid, tall, wide }
}

fn vivid(color: &str) -> String {
    let [h, l, s] = hls(color);
    let least = if (0.2..0.45).contains(&h) || (0.75..0.9).contains(&h) { 0.55 } else { 0.78 };
    from_hls(if s > 0.2 { [h, l.max(0.63), s.max(least).min(0.95)] } else { [h, l.max(0.72), s] })
}

pub fn strung(look: &Look, loom: &Loom, card: &Card) -> String {
    let (base, accent) = (text(look, "color"), accent_of(look));
    let Card { x, y, w, h, fine, .. } = *card;
    let (mut out, shade) = room(text(look, "room"), base, &accent, card);
    let size = (h * 0.76 / loom.tall).min(w * 0.44 / loom.wide);
    let view = View::new(card, loom.tall, size);
    let [kx, ky, _] = view.key();
    let fallen = |p: &Point| view.spot(&[p[0] - kx / KEY[2] * p[2], p[1] - ky / KEY[2] * p[2], 0.]);
    let line = |tint: &str, wide: f64, a: (f64, f64), b: (f64, f64)| {
        format!(r#"["line","{tint}",{wide:.1},[{:.1},{:.1},{:.1},{:.1}]]"#, a.0, a.1, b.0, b.1)
    };
    let dim = format!("{shade}{}", if fine { "66" } else { "55" });
    for one in loom.lines.iter().filter(|l| fine || l.paint == Paint::Brass) {
        let (p, q) = (fallen(&one.from), fallen(&one.to));
        let inside = |v: (f64, f64)| x < v.0 && v.0 < x + w && y < v.1 && v.1 < y + h;
        if inside(p) && inside(q) {
            let more = if one.paint == Paint::Brass { 1.6 } else { 1. };
            out.push(line(&dim, (one.thick * size * more).max(0.6), p, q));
        }
    }
    let (body, second) = (vivid(base), vivid(&accent));
    let tints = [linear(&body), linear(&second), linear("#c08f3a")];
    let mut seen: Vec<(f64, String)> = Vec::new();
    for one in &loom.lines {
        let (p, q) = (view.see(&one.from), view.see(&one.to));
        let deep = (p.2 + q.2) / 2.;
        let glow = (1. - deep / loom.wide * 0.42).clamp(0.42, 1.35);
        let made = hex(tints[one.paint as usize].map(|c| 255. * (c * glow).min(1.).powf(1. / 2.2)));
        let wide = (one.thick * 2. * size).max(if fine { 0.9 } else { 0.7 });
        let (mut a, mut b) = ((p.0, p.1), (q.0, q.1));
        let brass = one.paint == Paint::Brass;
        if brass {
            let long = Some((b.0 - a.0).hypot(b.1 - a.1)).filter(|l| *l > 0.).unwrap_or(1.);
            let (dx, dy) = ((b.0 - a.0) / long * wide * 0.3, (b.1 - a.1) / long * wide * 0.3);
            (a, b) = ((a.0 - dx, a.1 - dy), (b.0 + dx, b.1 + dy));
        }
        seen.push((deep, line(&made, wide, a, b)));
        if brass && fine {
            let (off, shine) = (wide * 0.18, mix(&made, "#ffe9b0", if glow > 0.8 { 0.55 } else { 0.25 }));
            seen.push((deep - 0.01, line(&shine, wide * 0.3, (a.0 - off, a.1 - off), (b.0 - off, b.1 - off))));
        }
    }
    for part in &loom.solid {
        match part {
            Part::Ball { at, size: wide, paint } => {
                let ((px, py, deep), r) = (view.see(at), wide * size);
                let tint = if *paint == Paint::Body { &body } else { &second };
                let spots = [
                    (0., 0., 1., mix(tint, "#000000", 0.28)),
                    (-0.1, -0.12, 0.86, tint.clone()),
                    (-0.3, -0.36, 0.3, mix(tint, "#ffffff", 0.5)),
                ];
                let drawn = spots.map(|(a, b, k, c)| {
                    format!(r#"["circle",{:.1},{:.1},{:.1},"{c}"]"#, px + a * r, py + b * r, k * r)
                });
                seen.push((deep, drawn.join(",")));
            }
            Part::Block { at, size } => {
                let [a, b, c] = size.map(|v| v / 2.);
                let up = [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)]
                    .map(|(i, j)| [at[0] + i * a, at[1] + j * b, at[2] + c]);
                let down = up.map(|p| [p[0], p[1], at[2] - c]);
                let mut drawn = Vec::new();
                for i in 0..4 {
                    let j = (i + 1) % 4;
                    let (ox, oy) = (up[j][1] - up[i][1], up[i][0] - up[j][0]);
                    let long = ox.hypot(oy);
                    if view.sa * ox + view.ca * oy < 0. {
                        let tint = mix("#3a2015", "#a0683c", 0.15 + (kx * ox + ky * oy).max(0.) / long);
                        drawn.push(fill(&tint, &[up[i], up[j], down[j], down[i]].map(|v| view.spot(&v))));
                    }
                }
                drawn.push(fill("#8a5a34", &up.map(|v| view.spot(&v))));
                seen.push((view.see(at).2, drawn.join(",")));
            }
            _ => {}
        }
    }
    seen.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.extend(seen.into_iter().map(|s| s.1));
    out.join(",")
}
