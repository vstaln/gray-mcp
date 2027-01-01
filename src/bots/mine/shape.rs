use std::collections::HashMap;

use serde_json::Value;

use super::look::{Look, Pick, text};

pub type Point = [f64; 3];
pub const NEAR: f64 = 0.01;
const POUR: f64 = 19.;
const TIE: f64 = 22.;

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    shape: String,
    at: Point,
    size: Point,
    turn: Point,
    narrow: f64,
    cut: bool,
    paint: String,
}

fn part(shape: &str, at: Point, size: Point) -> Part {
    Part { shape: shape.into(), at, size, turn: [0.; 3], narrow: 1., cut: false, paint: "body".into() }
}

impl Part {
    fn turn(self, x: f64, y: f64, z: f64) -> Self {
        Self { turn: [x, y, z], ..self }
    }

    fn narrow(self, narrow: f64) -> Self {
        Self { narrow, ..self }
    }

    fn cut(self) -> Self {
        Self { cut: true, ..self }
    }

    fn accent(self) -> Self {
        Self { paint: "accent".into(), ..self }
    }

    fn read(said: &Value) -> Option<Self> {
        let mut made = part(said["shape"].as_str()?, point(&said["at"])?, point(&said["size"])?);
        made.turn = point(&said["turn"]).unwrap_or_default();
        made.narrow = said["narrow"].as_f64().unwrap_or(1.);
        made.cut = said["cut"] == true;
        made.paint = said["paint"].as_str().unwrap_or("body").into();
        Some(made)
    }
}

pub fn point(said: &Value) -> Option<Point> {
    Some([said[0].as_f64()?, said[1].as_f64()?, said[2].as_f64()?])
}

fn foot(kind: &str) -> (Vec<Part>, f64) {
    match kind {
        "block" => (vec![part("block", [0., 0., 12.], [36., 28., 26.]).narrow(0.8)], 22.),
        "legs" => {
            let leg = |x| part("block", [x, 0., 13.], [12., 30., 28.]).narrow(1.5);
            (vec![leg(-17.), leg(17.)], 24.)
        }
        "blade" => (vec![part("block", [0., 0., 13.], [9., 34., 28.]).narrow(1.4)], 24.),
        "stairs" => (
            vec![
                part("block", [0., 0., 4.], [66., 44., 8.]),
                part("block", [0., 0., 12.], [46., 34., 8.]),
                part("block", [0., 0., 19.], [28., 26., 10.]),
            ],
            22.,
        ),
        "cone" => (vec![part("drum", [0., 0., 12.], [20., 20., 26.]).narrow(2.)], 23.),
        _ => (Vec::new(), 0.),
    }
}

fn form(kind: &str, z: f64) -> (Vec<Part>, [f64; 4], [f64; 2]) {
    let block = |at, size| part("block", at, size);
    let disc = |at, size| part("disc", at, size);
    match kind {
        "disc" => (
            vec![
                disc([0., 0., z + 37.], [78., 26., 78.]),
                block([46., 0., z + 2.], [48., 60., 48.]).turn(0., 28., 0.).cut(),
            ],
            [-4., -13., z + 40., 1.],
            [-4., z + 73.],
        ),
        "hopper" => {
            (vec![block([0., 0., z + 31.], [52., 36., 62.]).narrow(1.55)], [0., -23., z + 36., 1.05], [0., z + 61.])
        }
        "tower" => {
            (vec![block([0., 0., z + 38.], [38., 32., 78.]).narrow(0.74)], [0., -14., z + 30., 0.56], [0., z + 75.])
        }
        "fan" => {
            let mut all = vec![disc([0., 0., z + 16.], [30., 28., 30.])];
            for i in 0..5 {
                let i = f64::from(i);
                let (lean, far) = (-76. + i * 36., 26. + i * 4.);
                let (s, c) = lean.to_radians().sin_cos();
                let at = [s * far * 0.9, i * 1.5, z + 16. + c * far * 0.9];
                all.push(block(at, [10., 24. - i * 2., far * 1.7]).turn(0., lean, 0.).narrow(2.1));
            }
            (all, [0., -14., z + 16., 0.55], [0., z + 54.])
        }
        "steps" => {
            let (mut all, mut up) = (Vec::new(), z);
            for (x, w, h) in [(-3., 22., 16.), (2., 38., 15.), (-2., 56., 16.), (1., 76., 18.)] {
                all.push(block([x, 0., up + h / 2.], [w, w * 0.42 + 14., h]));
                up += h - 0.2;
            }
            (all, [0., -22., z + 50., 0.7], [1., up - 1.])
        }
        "arch" => (
            vec![
                block([0., 0., z + 34.], [76., 32., 68.]),
                disc([0., 0., z + 24.], [40., 50., 40.]).cut(),
                block([0., 0., z + 8.], [40., 50., 36.]).cut(),
            ],
            [0., -16., z + 55., 0.42],
            [0., z + 67.],
        ),
        "cliff" => (
            vec![part("wedge", [0., 0., z + 35.], [74., 36., 70.]), block([-31., 0., z + 41.], [16., 30., 82.])],
            [-20., -18., z + 32., 0.62],
            [-31., z + 81.],
        ),
        "drum" => (vec![part("drum", [0., 0., z + 31.], [62.; 3])], [0., -31., z + 33., 0.85], [0., z + 61.]),
        "ring" => (
            vec![disc([0., 0., z + 38.], [82., 26., 82.]), disc([0., 0., z + 40.], [42., 60., 42.]).cut()],
            [0., -13., z + 9., 0.3],
            [0., z + 77.],
        ),
        "stack" => (
            vec![
                block([0., 0., z + 12.], [64., 40., 24.]).turn(0., 0., -6.),
                block([-5., 0., z + 35.], [54., 36., 24.]).turn(0., 0., 9.),
                block([4., 0., z + 57.], [66., 38., 22.]).turn(0., 0., -3.),
            ],
            [-3., -19., z + 35., 0.5],
            [4., z + 67.],
        ),
        "ball" => (vec![part("ball", [0., 0., z + 34.], [76., 66., 74.])], [0., -30., z + 36., 0.8], [0., z + 68.]),
        _ => (
            vec![block([0., 0., z + 36.], [28., 28., 76.]), block([0., 0., z + 42.], [80., 24., 26.])],
            [0., -14., z + 42., 0.5],
            [0., z + 73.],
        ),
    }
}

fn mark(kind: &str, [x, y, z, k]: [f64; 4]) -> Vec<Part> {
    let block = |at, size| part("block", at, size);
    let disc = |at, size| part("disc", at, size);
    match kind {
        "eye" => vec![
            disc([x, y, z], [46. * k, 10. * k, 46. * k]).cut(),
            disc([x, y, z], [32. * k, 22. * k, 32. * k]).cut(),
            disc([x, y + 11. * k, z], [20. * k, 12. * k, 20. * k]).accent(),
        ],
        "slot" => vec![
            block([x, y, z + 6. * k], [60. * k, 34., 13. * k]).cut(),
            block([x + 5. * k, y - 3., z + 4. * k], [46. * k, 30., 4. * k]).turn(0., -4., 4.).accent(),
        ],
        "door" => vec![
            block([x, y, z - 4. * k], [24. * k, 26., 50. * k]).cut(),
            block([x, y + 12., z - 4. * k], [24. * k, 4., 50. * k]).accent(),
        ],
        "gem" => vec![block([x, y, z], [24. * k; 3]).turn(0., 45., 0.).accent()],
        "windows" => {
            let mut all = Vec::new();
            for dx in [-14., 0., 14.] {
                for dz in [-9., 9.] {
                    all.push(block([x + dx * k, y, z + dz * k], [9. * k, 14., 12. * k]).cut());
                    all.push(block([x + dx * k, y + 6., z + dz * k], [9. * k, 3., 12. * k]).accent());
                }
            }
            all
        }
        "bar" => vec![block([x, y, z], [11. * k, 8., 52. * k]).accent()],
        "dot" => vec![disc([x, y, z], [30. * k, 14., 30. * k]).accent()],
        _ => Vec::new(),
    }
}

fn top(kind: &str, [x, z]: [f64; 2]) -> Vec<Part> {
    let block = |at, size| part("block", at, size);
    let drum = |at, size| part("drum", at, size);
    match kind {
        "crane" => vec![
            block([x + 4., 0., z + 2.], [92., 17., 11.]).turn(0., -5., 0.),
            block([x - 33., 0., z - 9.], [20., 24., 20.]),
            block([x + 42., 0., z - 10.], [2., 2., 26.]).accent(),
            block([x + 42., 0., z - 26.], [13.; 3]).turn(0., 0., 30.).accent(),
        ],
        "fins" => [(-15., 15.), (0., 24.), (15., 33.)]
            .map(|(dx, h)| block([x + dx, 0., z + h / 2. - 2.], [7., 24., h]).narrow(0.8))
            .into(),
        "horn" => vec![drum([x - 2., 0., z + 12.], [25., 25., 32.]).turn(0., 24., 0.).narrow(0.25)],
        "cube" => vec![block([x, 0., z + 9.], [20.; 3]).turn(0., 0., 32.).accent()],
        "mast" => {
            vec![drum([x, 0., z + 12.], [4., 4., 30.]), part("ball", [x, 0., z + 30.], [14.; 3]).accent()]
        }
        "slab" => vec![block([x, 0., z + 4.], [90., 44., 11.])],
        "dish" => vec![
            drum([x, 0., z + 5.], [12., 12., 14.]),
            drum([x, 0., z + 17.], [16., 16., 15.]).narrow(3.1),
            drum([x, 0., z + 23.], [15., 15., 12.]).narrow(2.).accent(),
        ],
        _ => Vec::new(),
    }
}

pub fn parts_of(look: &Look) -> Vec<Part> {
    if text(look, "form") == "own" {
        return look.get("parts").and_then(Value::as_array).into_iter().flatten().filter_map(Part::read).collect();
    }
    let (below, lift) = foot(text(look, "foot"));
    let (mut all, spot, tip) = form(text(look, "form"), lift);
    all.extend(below);
    all.extend(top(text(look, "top"), tip));
    all.extend(mark(text(look, "mark"), spot));
    all
}

pub fn dot(a: &Point, b: &Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: &Point, b: &Point) -> Point {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn normal(face: &[Point]) -> Option<Point> {
    let mut n = [0.; 3];
    for (a, b) in edges(face) {
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    let size = dot(&n, &n).sqrt();
    (size > 1e-6).then(|| n.map(|v| v / size))
}

pub fn edges<T>(all: &[T]) -> impl Iterator<Item = (&T, &T)> {
    all.iter().zip(all.iter().cycle().skip(1))
}

struct Side {
    points: Vec<Point>,
    normal: Point,
    far: f64,
}

struct Body {
    faces: Vec<Side>,
    bounds: [(f64, f64); 3],
    points: Vec<Point>,
    paint: String,
    cut: bool,
}

fn bounds(points: &[Point]) -> [(f64, f64); 3] {
    [0, 1, 2].map(|i| points.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p[i]), b.max(p[i]))))
}

fn solid(said: &Part) -> Body {
    use std::f64::consts::TAU;
    let ([w, d, h], k) = (said.size.map(|v| v / 2.), said.narrow);
    let (mut at, faces): (Vec<Point>, Vec<Vec<usize>>) = match said.shape.as_str() {
        "block" => {
            let deep = d * k.min(1.25);
            let low = [[-w, -d, -h], [w, -d, -h], [w, d, -h], [-w, d, -h]];
            let high = [[-w * k, -deep, h], [w * k, -deep, h], [w * k, deep, h], [-w * k, deep, h]];
            let faces = [[3, 2, 1, 0], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]];
            ([low, high].concat(), faces.map(Vec::from).into())
        }
        "wedge" => (
            vec![[-w, -d, -h], [w, -d, -h], [-w, -d, h], [-w, d, -h], [w, d, -h], [-w, d, h]],
            vec![vec![0, 1, 2], vec![4, 3, 5], vec![1, 0, 3, 4], vec![1, 4, 5, 2], vec![0, 2, 5, 3]],
        ),
        "ball" => {
            let mut at = Vec::new();
            for row in 0..7 {
                let (r, z) = match row {
                    0 => (0., -1.),
                    6 => (0., 1.),
                    _ => {
                        let (s, c) = (TAU / 12. * f64::from(row)).sin_cos();
                        (s, -c)
                    }
                };
                for j in 0..10 {
                    let (s, c) = (TAU * f64::from(j) / 10.).sin_cos();
                    at.push([w * r * c, d * r * s, h * z]);
                }
            }
            let mut faces = Vec::new();
            for i in 0..6 {
                for j in 0..10 {
                    let all = [i * 10 + j, i * 10 + (j + 1) % 10, i * 10 + 10 + (j + 1) % 10, i * 10 + 10 + j];
                    faces.push(match i {
                        5 => vec![all[0], all[1], all[3]],
                        0 => all[1..].to_vec(),
                        _ => all.to_vec(),
                    });
                }
            }
            (at, faces)
        }
        shape => {
            let ring: Vec<(f64, f64)> =
                (0..24).map(|i| (TAU * (f64::from(i) + 0.5) / 24.).sin_cos()).map(|(s, c)| (c, s)).collect();
            let at = if shape == "disc" {
                let front = ring.iter().map(|(x, z)| [w * x, -d, h * z]);
                front.chain(ring.iter().map(|(x, z)| [w * x * k, d, h * z * k])).collect()
            } else {
                let low = ring.iter().map(|(x, y)| [w * x, -d * y, -h]);
                low.chain(ring.iter().map(|(x, y)| [w * x * k, -d * y * k, h])).collect()
            };
            let mut faces: Vec<Vec<usize>> = vec![(0..24).collect(), (24..48).rev().collect()];
            faces.extend((0..24).map(|i| vec![i, 24 + i, 24 + (i + 1) % 24, (i + 1) % 24]));
            (at, faces)
        }
    };
    for (axis, turn) in said.turn.iter().enumerate().filter(|t| *t.1 != 0.) {
        let ((s, c), i, j) = (turn.to_radians().sin_cos(), (axis + 1) % 3, (axis + 2) % 3);
        for p in &mut at {
            (p[i], p[j]) = (p[i] * c - p[j] * s, p[i] * s + p[j] * c);
        }
    }
    for p in &mut at {
        for (v, add) in p.iter_mut().zip(said.at) {
            *v += add;
        }
    }
    let mid = [0, 1, 2].map(|i| at.iter().map(|p| p[i]).sum::<f64>() / at.len() as f64);
    let faces = faces.iter().filter_map(|f| {
        let mut points: Vec<Point> = f.iter().map(|i| at[*i]).collect();
        let mut n = normal(&points)?;
        if dot(&n, &points[0]) < dot(&n, &mid) {
            points.reverse();
            n = n.map(|v| -v);
        }
        let far = dot(&n, &points[0]);
        Some(Side { points, normal: n, far })
    });
    Body { faces: faces.collect(), bounds: bounds(&at), points: at, paint: said.paint.clone(), cut: said.cut }
}

fn split(face: &[Point], n: &Point, d: f64) -> (Option<Vec<Point>>, Option<Vec<Point>>) {
    let far: Vec<f64> = face.iter().map(|p| dot(n, p) - d).collect();
    if far.iter().all(|f| *f >= -NEAR) {
        return (Some(face.to_vec()), None);
    }
    if far.iter().all(|f| *f <= NEAR) {
        return (None, Some(face.to_vec()));
    }
    let (mut front, mut back) = (Vec::new(), Vec::new());
    for (i, p) in face.iter().enumerate() {
        let next = (i + 1) % face.len();
        let (q, a, b) = (&face[next], far[i], far[next]);
        if a >= -NEAR {
            front.push(*p);
        }
        if a <= NEAR {
            back.push(*p);
        }
        if a > NEAR && b < -NEAR || a < -NEAR && b > NEAR {
            let t = a / (a - b);
            let r = [0, 1, 2].map(|i| p[i] + (q[i] - p[i]) * t);
            front.push(r);
            back.push(r);
        }
    }
    (Some(front).filter(|f| f.len() > 2), Some(back).filter(|b| b.len() > 2))
}

fn clear_of(points: &[Point], n: &Point, at: &Point, far: f64) -> bool {
    edges(points).all(|(a, b)| {
        let along = [0, 1, 2].map(|i| b[i] - a[i]);
        let over = [0, 1, 2].map(|i| at[i] - a[i]);
        dot(&cross(&along, &over), n) >= far * dot(&along, &along).sqrt()
    })
}

fn carve(face: &[Point], body: &Body) -> (Vec<Vec<Point>>, Option<Vec<Point>>) {
    for (i, (low, high)) in body.bounds.iter().enumerate() {
        if face.iter().all(|p| p[i] <= low + NEAR) || face.iter().all(|p| p[i] >= high - NEAR) {
            return (vec![face.to_vec()], None);
        }
    }
    let (mut out, mut rest) = (Vec::new(), face.to_vec());
    for side in &body.faces {
        let (front, back) = split(&rest, &side.normal, side.far);
        out.extend(front);
        match back {
            Some(back) => rest = back,
            None => return (vec![face.to_vec()], None),
        }
    }
    (out, Some(rest))
}

fn outside(faces: Vec<Vec<Point>>, body: &Body) -> Vec<Vec<Point>> {
    faces.iter().flat_map(|f| carve(f, body).0).collect()
}

#[derive(Clone, Debug)]
pub struct Face {
    pub points: Vec<Point>,
    pub normal: Point,
    pub paint: String,
    pub open: f64,
}

fn surface(all: &[Body]) -> Vec<(Face, bool)> {
    let seen = |face: Vec<Point>, skip: usize| {
        let mut left = vec![face];
        for (i, other) in all.iter().enumerate().filter(|(i, o)| *i != skip && !o.cut) {
            let mut kept = Vec::new();
            for piece in left {
                let (out, mut inside) = carve(&piece, other);
                kept.extend(out);
                for hole in all[i + 1..].iter().filter(|h| h.cut) {
                    let Some(buried) = inside.take() else { break };
                    let (mut around, free) = carve(&buried, hole);
                    match free {
                        Some(free) => {
                            kept.push(free);
                            inside = if around.len() == 1 { around.pop() } else { None };
                        }
                        None => inside = Some(buried),
                    }
                }
            }
            left = kept;
        }
        left
    };
    let mut found = Vec::new();
    for (i, body) in all.iter().enumerate() {
        for side in &body.faces {
            let mut pieces = Vec::new();
            let mut left = vec![side.points.clone()];
            let mut n = side.normal;
            if !body.cut {
                for hole in all[i + 1..].iter().filter(|h| h.cut) {
                    left = outside(left, hole);
                }
                pieces.extend(left.into_iter().flat_map(|f| seen(f, i)));
            } else {
                n = n.map(|v| -v);
                for other in all[..i].iter().filter(|o| !o.cut) {
                    let mut rest = Vec::new();
                    for f in left {
                        let (out, inside) = carve(&f, other);
                        let Some(inside) = inside else {
                            rest.push(f);
                            continue;
                        };
                        rest.extend(out);
                        let mut inner = vec![inside];
                        for (_, hole) in all.iter().enumerate().filter(|(j, h)| *j != i && h.cut) {
                            inner = outside(inner, hole);
                        }
                        pieces.extend(inner.into_iter().map(|mut p| {
                            p.reverse();
                            p
                        }));
                    }
                    left = rest;
                }
            }
            let paint = if body.cut { "body" } else { &body.paint };
            found.extend(
                pieces.into_iter().map(|points| (Face { points, normal: n, paint: paint.into(), open: 1. }, body.cut)),
            );
        }
    }
    found
}

pub struct Dressed {
    pub face: Face,
    pub pours: Vec<[Point; 2]>,
    pub ties: Vec<Point>,
}

pub struct Tree {
    pub normal: Point,
    pub far: f64,
    pub on: Vec<Dressed>,
    pub front: Option<Box<Tree>>,
    pub back: Option<Box<Tree>>,
}

fn sorted(faces: Vec<Face>, pick: &mut Pick) -> Option<Box<Tree>> {
    if faces.is_empty() {
        return None;
    }
    let tried: Vec<usize> =
        if faces.len() < 14 { (0..faces.len()).collect() } else { (0..14).map(|_| pick.below(faces.len())).collect() };
    let worth = |at: &usize| {
        let (n, mut cut, mut tilt) = (&faces[*at].normal, 0i64, 0i64);
        let d = dot(n, &faces[*at].points[0]);
        for other in &faces {
            let (mut low, mut high) = (false, false);
            for p in &other.points {
                let far = dot(n, p) - d;
                low |= far < -NEAR;
                high |= far > NEAR;
            }
            cut += i64::from(low && high);
            tilt += i64::from(high) - i64::from(low);
        }
        cut * 6 + tilt.abs()
    };
    let best = tried.into_iter().min_by_key(worth)?;
    let normal = faces[best].normal;
    let far = dot(&normal, &faces[best].points[0]);
    let (mut on, mut front, mut back) = (Vec::new(), Vec::new(), Vec::new());
    for face in faces {
        if face.points.iter().all(|p| (dot(&normal, p) - far).abs() <= NEAR) {
            on.push(dressed(face));
            continue;
        }
        let (a, b) = split(&face.points, &normal, far);
        front.extend(a.map(|points| Face { points, paint: face.paint.clone(), ..face }));
        back.extend(b.map(|points| Face { points, paint: face.paint.clone(), ..face }));
    }
    Some(Box::new(Tree { normal, far, on, front: sorted(front, pick), back: sorted(back, pick) }))
}

fn dressed(face: Face) -> Dressed {
    let (points, n) = (&face.points, &face.normal);
    let (mut pours, mut ties) = (Vec::new(), Vec::new());
    if face.paint == "body" && n[2].abs() < 0.9 {
        let (low, high) = bounds(points)[2];
        for k in ((low / POUR).ceil() as i64).max(1)..=(high / POUR).floor() as i64 {
            let level = k as f64 * POUR;
            let above = split(points, &[0., 0., 1.], level).0.unwrap_or_default();
            let edge: Vec<Point> = above.into_iter().filter(|p| (p[2] - level).abs() < 0.02).collect();
            if edge.len() > 1 {
                pours.push([edge[0], edge[1]]);
            }
        }
        let flat = n[0].hypot(n[1]);
        let side = [-n[1] / flat, n[0] / flat, 0.];
        let along = points.iter().map(|p| dot(&side, p));
        let (left, right) = along.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
        let d = dot(n, &points[0]);
        for a in (left / TIE).ceil() as i64..=(right / TIE).floor() as i64 {
            for k in (low / POUR).floor() as i64..=(high / POUR).floor() as i64 {
                let (a, z) = (a as f64 * TIE, (k as f64 + 0.5) * POUR);
                let back = (d - n[2] * z) / flat;
                let at = [side[0] * a + n[0] / flat * back, side[1] * a + n[1] / flat * back, z];
                if clear_of(points, n, &at, 2.5) {
                    ties.push(at);
                }
            }
        }
    }
    Dressed { face, pours, ties }
}

pub struct Model {
    pub tree: Option<Box<Tree>>,
    pub casts: Vec<(Vec<Point>, Point)>,
    pub tall: f64,
    pub wide: f64,
}

pub fn model(parts: &[Part]) -> Model {
    let all: Vec<Body> = parts.iter().map(solid).collect();
    let found = surface(&all);
    let inside = |p: &Point, body: &Body| body.faces.iter().all(|f| dot(&f.normal, p) < f.far);
    let filled = |p: &Point| {
        all.iter().enumerate().any(|(i, body)| {
            !body.cut
                && p.iter().zip(&body.bounds).all(|(v, (low, high))| low < v && v < high)
                && inside(p, body)
                && !all[i + 1..].iter().any(|h| h.cut && inside(p, h))
        })
    };
    let plane = |face: &Face, cut: bool| {
        let n = face.normal.map(|v| (v * 100.).round() as i64);
        (n, (dot(&face.normal, &face.points[0]) * 10.).round() as i64, cut)
    };
    let mut groups: HashMap<_, Vec<&Face>> = HashMap::new();
    for (face, cut) in &found {
        groups.entry(plane(face, *cut)).or_default().push(face);
    }
    let reach = |face: &Face| {
        let (a, b) = (&face.points[0], &face.points[face.points.len() / 2]);
        a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0., f64::max)
    };
    let mut open = HashMap::new();
    for (key, those) in groups {
        let n = key.0.map(|v| v as f64 / 100.);
        let u = normal(&[[0.; 3], n, [0.31, 0.95, 0.07]]).unwrap_or([1., 0., 0.]);
        let v = cross(&n, &u);
        let Some(big) = those.into_iter().reduce(|a, b| if reach(b) > reach(a) { b } else { a }) else { continue };
        let mid = [0, 1, 2].map(|i| big.points.iter().map(|p| p[i]).sum::<f64>() / big.points.len() as f64);
        let mut shut = 0.;
        for i in 0..9 {
            let (r, a) = (((f64::from(i) + 0.5) / 9.).sqrt(), f64::from(i) * 2.4);
            let way = [0, 1, 2].map(|j| u[j] * r * a.cos() + v[j] * r * a.sin() + n[j] * (1. - r * r).sqrt());
            for far in [5., 14., 30.] {
                let p = [0, 1, 2].map(|j| mid[j] + way[j] * far);
                if p[2] < 0. || filled(&p) {
                    shut += 1. - far / 50.;
                    break;
                }
            }
        }
        open.insert(key, 1. - shut / 9. * 0.8);
    }
    let faces: Vec<Face> = found
        .into_iter()
        .map(|(face, cut)| {
            let open = open.get(&plane(&face, cut)).copied().unwrap_or(1.);
            Face { open, ..face }
        })
        .collect();
    let solid = all.iter().filter(|b| !b.cut).flat_map(|b| &b.points);
    let (tall, wide) = solid.fold((1f64, 1f64), |(tall, wide), p| (tall.max(p[2]), wide.max(p[0].hypot(p[1]))));
    let casts = faces.iter().map(|f| (f.points.clone(), f.normal)).collect();
    Model { tree: sorted(faces, &mut Pick::new(4)), casts, tall, wide }
}
