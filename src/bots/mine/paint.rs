use std::f64::consts::PI;
use std::fmt::Write as _;
use std::io::Write as _;
use std::rc::Rc;
use std::sync::OnceLock;

use base64::Engine;

use super::look::{Look, Pick, text};
use super::shape::{Dressed, Model, Point, Tree, cross, dot, edges, normal};

pub type Spot = (f64, f64);

#[derive(Clone, Copy, PartialEq)]
pub struct Card {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub turn: f64,
    pub dark: bool,
    pub fine: bool,
}

pub fn rgb(hex: &str) -> [f64; 3] {
    [1, 3, 5].map(|i| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or_default().into())
}

pub fn hex(c: [f64; 3]) -> String {
    let [r, g, b] = c.map(|v| v.round().clamp(0., 255.) as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub fn mix(a: &str, b: &str, part: f64) -> String {
    let (a, b) = (rgb(a), rgb(b));
    hex([0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * part))
}

pub fn light(color: &str) -> f64 {
    let [r, g, b] = rgb(color);
    (r * 0.3 + g * 0.59 + b * 0.11) / 255.
}

pub fn hls(color: &str) -> [f64; 3] {
    let c = rgb(color).map(|v| v / 255.);
    let (high, low) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    let (l, d) = ((high + low) / 2., high - low);
    if d == 0. {
        return [0., l, 0.];
    }
    let s = if l <= 0.5 { d / (high + low) } else { d / (2. - high - low) };
    let [r, g, b] = c.map(|v| (high - v) / d);
    let h = if c[0] == high {
        b - g
    } else if c[1] == high {
        2. + r - b
    } else {
        4. + g - r
    };
    [(h / 6.).rem_euclid(1.), l, s]
}

pub fn from_hls([h, l, s]: [f64; 3]) -> String {
    let two = if l <= 0.5 { l * (1. + s) } else { l + s - l * s };
    let one = 2. * l - two;
    hex([h + 1. / 3., h, h - 1. / 3.].map(|t| {
        let t = t.rem_euclid(1.);
        255. * if t < 1. / 6. {
            one + (two - one) * t * 6.
        } else if t < 0.5 {
            two
        } else if t < 2. / 3. {
            one + (two - one) * (2. / 3. - t) * 6.
        } else {
            one
        }
    }))
}

pub fn partner(color: &str) -> String {
    let [h, _, s] = hls(color);
    if s < 0.25 {
        return "#ff5a2a".into();
    }
    let warm = !(0.2..=0.85).contains(&h);
    let to = match h {
        _ if 0.5 < h && h < 0.7 => 0.14,
        _ if !(0.07..=0.85).contains(&h) => 0.13,
        _ if warm || h > 0.5 => 0.02,
        _ => 0.95,
    };
    from_hls([to, 0.58, 0.95])
}

pub fn accent_of(look: &Look) -> String {
    Some(text(look, "accent")).filter(|a| !a.is_empty()).map_or_else(|| partner(text(look, "color")), str::to_string)
}

pub fn within(poly: &[Spot], frame: &[Spot]) -> Vec<Spot> {
    let mut poly = poly.to_vec();
    for (a, b) in edges(frame) {
        let side = |p: &Spot| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        let mut out = Vec::new();
        for (p, q) in edges(&poly) {
            let (one, two) = (side(p), side(q));
            if one >= 0. {
                out.push(*p);
            }
            if (one >= 0.) != (two >= 0.) {
                let t = one / (one - two);
                out.push((p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t));
            }
        }
        poly = out;
        if poly.is_empty() {
            break;
        }
    }
    poly
}

pub fn fill(tint: &str, poly: &[Spot]) -> String {
    let mut out = format!(r#"["fill","{tint}",["#);
    for (i, (x, y)) in poly.iter().enumerate() {
        let _ = write!(out, "{}{x:.1},{y:.1}", if i == 0 { "" } else { "," });
    }
    out + "]]"
}

pub fn rect(x: f64, y: f64, w: f64, h: f64, tint: &str) -> String {
    format!(r#"["rect",{x:.1},{y:.1},{w:.1},{h:.1},"{tint}",0]"#)
}

const GRAIN: usize = 256;

#[derive(Clone, Copy, PartialEq)]
enum Grain {
    Wall,
    Top,
    Floor,
}

fn grain(kind: Grain) -> &'static [u8] {
    static KEPT: [OnceLock<Vec<u8>>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    KEPT[kind as usize].get_or_init(|| {
        let (mut pick, floor) = (Pick::new(7 + kind as u64), kind == Grain::Floor);
        let calm = if floor { 0.7 } else { 1. };
        let mut sum = vec![128f64; GRAIN * GRAIN];
        let clouds = [(64, 64, 9. * calm), (16, 16, 8. * calm), (4, 4, 7. * calm), (8, 128, 5.)];
        for (wide, tall, strong) in &clouds[..if kind == Grain::Wall { 4 } else { 3 }] {
            let (across, down) = (GRAIN / wide, GRAIN / tall);
            let spots: Vec<f64> = (0..across * down).map(|_| pick.between(-strong, *strong)).collect();
            let spot = |x: usize, y: usize| spots[y % down * across + x % across];
            for (i, v) in sum.iter_mut().enumerate() {
                let (x, y) = (i % GRAIN, i / GRAIN);
                let (e, f) = ((x % wide) as f64 / *wide as f64, (y % tall) as f64 / *tall as f64);
                let (e, x, y) = ((3. - 2. * e) * e * e, x / wide, y / tall);
                let (a, b) = (spot(x, y), spot(x, y + 1));
                let (a, b) = (a + (spot(x + 1, y) - a) * e, b + (spot(x + 1, y + 1) - b) * e);
                *v += a + (b - a) * f;
            }
        }
        for v in &mut sum {
            *v += pick.between(-5.3, 5.3);
        }
        for _ in 0..if floor { 330 } else { 420 } {
            let (x, y, long) = (pick.below(GRAIN), pick.below(GRAIN), 1 + pick.below(4));
            let deep = pick.between(14., 40.);
            for i in 0..long {
                let down = y + if pick.below(3) == 2 { i } else { 0 };
                sum[down % GRAIN * GRAIN + (x + i) % GRAIN] -= deep;
                if long > 2 && i > 0 {
                    sum[(y + 1) % GRAIN * GRAIN + (x + i) % GRAIN] -= deep * 0.6;
                }
            }
        }
        sum.into_iter().map(|v| v.round().clamp(1., 254.) as u8).collect()
    })
}

struct Skin {
    wide: usize,
    tall: usize,
    dots: Vec<u8>,
}

impl Skin {
    fn new(wide: usize, tall: usize, rough: bool) -> Self {
        let sand = grain(Grain::Floor);
        let mut dots = vec![128u8; wide * tall];
        for (y, row) in dots.chunks_mut(wide.max(1)).enumerate() {
            let dim = ((0.5 - y as f64 / tall as f64).max(0.) * 18.) as u8;
            for (x, dot) in row.iter_mut().enumerate() {
                let here = if rough { sand[y % GRAIN * GRAIN + x % GRAIN] } else { 128 };
                *dot = here.saturating_sub(dim);
            }
        }
        Self { wide, tall, dots }
    }

    fn png(&self) -> Option<Vec<u8>> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], data: &[u8]| {
            let mut sum = flate2::Crc::new();
            sum.update(kind);
            sum.update(data);
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(kind);
            out.extend(data);
            out.extend(sum.sum().to_be_bytes());
        };
        let mut head = [(self.wide as u32).to_be_bytes(), (self.tall as u32).to_be_bytes()].concat();
        head.extend([8, 3, 0, 0, 0]);
        chunk(b"IHDR", &head);
        let colors: Vec<u8> = (0..256).flat_map(|i| [if i < 128 { 0 } else { 255 }; 3]).collect();
        chunk(b"PLTE", &colors);
        let clear: Vec<u8> = (0..256i32).map(|i| ((i - 128).abs() * 2).min(255) as u8).collect();
        chunk(b"tRNS", &clear);
        let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        for row in self.dots.chunks(self.wide.max(1)) {
            packed.write_all(&[0]).ok()?;
            packed.write_all(row).ok()?;
        }
        chunk(b"IDAT", &packed.finish().ok()?);
        chunk(b"IEND", b"");
        Some(out)
    }
}

fn grown_by(points: &[Spot], by: f64) -> Vec<Spot> {
    let area: f64 = edges(points).map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum();
    let side = if area > 0. { by } else { -by };
    let many = points.len();
    let grow = |i: usize| {
        let (p, a, b) = (points[i], points[(i + many - 1) % many], points[(i + 1) % many]);
        let long = |v: f64| if v == 0. { 1. } else { v };
        let (one, two) = (long((p.0 - a.0).hypot(p.1 - a.1)), long((b.0 - p.0).hypot(b.1 - p.1)));
        let u = ((p.1 - a.1) / one, (a.0 - p.0) / one);
        let v = ((b.1 - p.1) / two, (p.0 - b.0) / two);
        let k = side / (1. + u.0 * v.0 + u.1 * v.1).max(0.35);
        (p.0 + (u.0 + v.0) * k, p.1 + (u.1 + v.1) * k)
    };
    (0..many).map(grow).collect()
}

pub const KEY: Point = [-0.6, -0.5, 0.624];

struct Light {
    sun: Point,
    sky: Point,
    left: f64,
}

const DAY: Light = Light { sun: [2.55, 2.42, 2.2], sky: [0.38, 0.45, 0.56], left: 1. };
const NIGHT: Light = Light { sun: [2.3, 2., 1.7], sky: [0.16, 0.21, 0.34], left: 0.16 };
const YARDS: [(&str, &str); 8] = [
    ("#d2492a", "#f4c22e"),
    ("#2f55c8", "#e6c9a8"),
    ("#3a3d42", "#ee8a62"),
    ("#2e8466", "#f4b3c4"),
    ("#9a4f98", "#8fd3c6"),
    ("#e0a11e", "#b9cbd8"),
    ("#2a93a8", "#f2ddb0"),
    ("#e0719a", "#9fc7b4"),
];
pub const TILT: f64 = 10. * PI / 180.;
pub const FAR: f64 = 420.;

pub fn linear(color: &str) -> Point {
    rgb(color).map(|c| (c / 255.).powf(2.2))
}

fn tone(light: Point) -> String {
    hex(light.map(|v| {
        let v = v * 0.62;
        (v * (1. + v * 0.12) / (1. + v * 0.35)).min(1.).powf(1. / 2.2) * 255.
    }))
}

fn yard(base: &str) -> &'static str {
    let [h, l, s] = hls(base);
    if s < 0.2 {
        return if l < 0.4 { "#ee8a62" } else { "#b9cbd8" };
    }
    let off = |c: &str| ((hls(c)[0] - h + 0.5).rem_euclid(1.) - 0.5).abs() + if c == "#3a3d42" { 1. } else { 0. };
    YARDS.iter().min_by(|a, b| off(a.0).total_cmp(&off(b.0))).map_or("#f4c22e", |c| c.1)
}

pub fn room(kind: &str, base: &str, accent: &str, card: &Card) -> (Vec<String>, String) {
    let Card { x, y, w, h, dark, .. } = *card;
    let page = if dark { "#1b1a22" } else { "#f4f1ea" };
    let (wall, ground): (String, String) = match kind {
        "plaster" if dark => ("#33302d".into(), "#413d39".into()),
        "plaster" => ("#cfc5b5".into(), "#e0d8ca".into()),
        "tint" => (mix(base, page, 0.72), mix(base, page, if dark { 0.6 } else { 0.82 })),
        "bold" => (accent.into(), mix(accent, if dark { "#000000" } else { "#ffffff" }, 0.18)),
        "slate" if dark => ("#1a242b".into(), "#232f37".into()),
        "slate" => ("#24333d".into(), "#31424d".into()),
        "dusk" => ("#e8896a".into(), "#5b4a78".into()),
        "night" => ("#15172a".into(), "#252844".into()),
        "tiles" if dark => ("#2c3537".into(), "#39464a".into()),
        "tiles" => ("#b9c9c6".into(), "#d5dfdb".into()),
        _ => {
            let (now, ground) = (if dark { NIGHT } else { DAY }, linear(yard(base)));
            let lit = |k: f64, a: f64| [0, 1, 2].map(|i| ground[i] * now.left * (now.sun[i] * k + now.sky[i] * a));
            return (vec![rect(x, y, w, h, &tone(lit(KEY[2], 1.)))], tone(lit(0., 0.8)));
        }
    };
    let (frame, line) = (card.frame(), y + h * 0.66);
    let mut out = vec![rect(x, y, w, h, &wall)];
    if kind == "dusk" {
        let r = h * 0.2;
        let at = |i: i32| (f64::from(i) / 4.).sin_cos();
        let sun: Vec<Spot> = (0..26).map(at).map(|(s, c)| (x + w * 0.74 + r * c, y + h * 0.36 + r * s)).collect();
        out.push(fill("#ffd28a", &within(&sun, &frame)));
    }
    out.push(fill(&ground, &[(x, line), (x + w, line), (x + w, y + h), (x, y + h)]));
    if kind == "tiles" {
        let (seam, mid) = (mix(&ground, &wall, 0.9), x + w / 2.);
        for i in -7..8 {
            let (a, b) = (mid + f64::from(i) * w * 0.13, mid + f64::from(i) * w * 0.3);
            let strip = within(&[(a, line), (a + 1., line), (b + 1.6, y + h), (b, y + h)], &frame);
            if !strip.is_empty() {
                out.push(fill(&seam, &strip));
            }
        }
        for part in [0.14, 0.34, 0.62] {
            out.push(rect(x, line + (y + h - line) * part, w, 1., &seam));
        }
    }
    let shade = mix(&ground, "#0b0910", if dark { 0.5 } else { 0.26 });
    (out, shade)
}

impl Card {
    pub fn frame(&self) -> [Spot; 4] {
        let (right, low) = (self.x + self.w, self.y + self.h);
        [(self.x, self.y), (right, self.y), (right, low), (self.x, low)]
    }
}

pub struct View {
    pub ca: f64,
    pub sa: f64,
    ct: f64,
    st: f64,
    cx: f64,
    low: f64,
    half: f64,
    pub size: f64,
}

impl View {
    pub fn new(card: &Card, tall: f64, size: f64) -> Self {
        let ((sa, ca), (st, ct)) = (card.turn.to_radians().sin_cos(), TILT.sin_cos());
        let (cx, low) = (card.x + card.w / 2., card.y + card.h * 0.53 + tall * size / 2. * 1.02);
        Self { ca, sa, ct, st, cx, low, half: tall / 2., size }
    }

    pub fn see(&self, p: &Point) -> (f64, f64, f64) {
        let (a, b) = (self.ca * p[0] - self.sa * p[1], self.sa * p[0] + self.ca * p[1]);
        let c = p[2] - self.half;
        let deep = b * self.ct - c * self.st;
        let k = self.size * FAR / (FAR + deep);
        (self.cx + a * k, self.low - self.half * self.size - (b * self.st + c * self.ct) * k, deep)
    }

    pub fn spot(&self, p: &Point) -> Spot {
        let (x, y, _) = self.see(p);
        (x, y)
    }

    pub fn key(&self) -> Point {
        [self.ca * KEY[0] + self.sa * KEY[1], -self.sa * KEY[0] + self.ca * KEY[1], KEY[2]]
    }

    fn eye(&self) -> Point {
        let (b, c) = (-FAR * self.ct, self.half + FAR * self.st);
        [self.sa * b, self.ca * b, c]
    }
}

struct Cast {
    bounds: [f64; 4],
    seen: Vec<Spot>,
    normal: Point,
    far: f64,
    facing: f64,
}

fn reach(seen: &[Spot]) -> [f64; 4] {
    seen.iter().fold([f64::MAX, f64::MIN, f64::MAX, f64::MIN], |b, p| {
        [b[0].min(p.0), b[1].max(p.0), b[2].min(p.1), b[3].max(p.1)]
    })
}

struct Painter<'a> {
    card: &'a Card,
    view: View,
    eye: Point,
    key: Point,
    ux: Point,
    uy: Point,
    casts: Vec<Cast>,
    now: Light,
    bounce: Point,
    base: &'a str,
    accent: &'a str,
    skin: Option<Skin>,
    out: Vec<String>,
}

pub fn standing(look: &Look, shape: &Rc<Model>, card: &Card) -> String {
    let (base, accent) = (text(look, "color"), accent_of(look));
    let (mut out, shade) = room(text(look, "room"), base, &accent, card);
    let size = (card.h * 0.74 / shape.tall).min(card.w * 0.44 / shape.wide);
    let view = View::new(card, shape.tall, size);
    let (key, frame) = (view.key(), card.frame());
    for (points, _) in shape.casts.iter().filter(|(_, n)| dot(n, &key) > 0.02) {
        let fallen = |p: &Point| view.spot(&[p[0] - key[0] / key[2] * p[2], p[1] - key[1] / key[2] * p[2], 0.]);
        let ground: Vec<Spot> = points.iter().map(fallen).collect();
        let ground = within(&grown_by(&ground, 0.6), &frame);
        if !ground.is_empty() {
            out.push(fill(&shade, &ground));
        }
    }
    let ux = normal(&[[0.; 3], key, [0., 0., 1.]]).unwrap_or([1., 0., 0.]);
    let uy = cross(&key, &ux);
    let casts = shape.casts.iter().filter(|(_, n)| dot(n, &key) > 0.02).map(|(points, n)| {
        let seen: Vec<Spot> = points.iter().map(|p| (dot(p, &ux), dot(p, &uy))).collect();
        Cast { bounds: reach(&seen), seen, normal: *n, far: dot(n, &points[0]), facing: dot(n, &key) }
    });
    let now = if card.dark { NIGHT } else { DAY };
    let yards = text(look, "room") == "yard";
    let mut painter = Painter {
        card,
        eye: view.eye(),
        view,
        key,
        ux,
        uy,
        casts: casts.collect(),
        bounce: linear(if yards { yard(base) } else { "#d8ccb8" }).map(|c| c * now.left),
        now,
        base,
        accent: &accent,
        skin: card.fine.then(|| Skin::new(card.w.round() as usize, card.h.round() as usize, yards)),
        out,
    };
    painter.walk(shape.tree.as_deref());
    if let Some((skin, picture)) = painter.skin.as_ref().and_then(|s| Some((s, s.png()?))) {
        let picture = base64::engine::general_purpose::STANDARD.encode(picture);
        painter.out.push(format!(
            r#"["image",{:.1},{:.1},{},{},"data:image/png;base64,{picture}",0]"#,
            card.x, card.y, skin.wide, skin.tall
        ));
    }
    painter.out.join(",")
}

impl Painter<'_> {
    fn lit(&self, paint: &str, n: &Point, open: f64, sunny: bool) -> String {
        let bright = paint == "accent";
        let mut color = linear(match paint {
            "body" => self.base,
            "accent" => self.accent,
            "dark" => "#26262b",
            "light" => "#f0eadd",
            other => other,
        });
        if self.card.dark && !bright {
            let lift = 1. + 0.05 / dot(&color, &[0.21, 0.72, 0.07]).max(0.02);
            color = color.map(|c| c * lift);
        }
        let mut facing = if sunny { dot(n, &self.key).max(0.) } else { 0. };
        let (mut above, below) = ((0.55 + 0.45 * n[2]) * open, 0.45 * (1. - n[2]) * open);
        if bright {
            (facing, above) = (facing * 0.8 + 0.2, above + 0.12);
        }
        let Light { sun, sky, .. } = &self.now;
        tone([0, 1, 2].map(|i| color[i] * (sun[i] * facing + sky[i] * above + self.bounce[i] * below)))
    }

    fn shadows(&self, points: &[Point], n: &Point) -> Vec<Vec<Point>> {
        let (k, d, ux, uy, key) = (dot(n, &self.key), dot(n, &points[0]), &self.ux, &self.uy, &self.key);
        if k <= 0.02 {
            return Vec::new();
        }
        let mine: Vec<Spot> = points.iter().map(|p| (dot(p, ux), dot(p, uy))).collect();
        let ([left, right, low, high], nu, nv) = (reach(&mine), dot(n, ux), dot(n, uy));
        let mut found = Vec::new();
        for cast in &self.casts {
            let [a0, a1, b0, b1] = cast.bounds;
            if a1 <= left || a0 >= right || b1 <= low || b0 >= high {
                continue;
            }
            let both = within(&cast.seen, &mine);
            if both.len() < 3 {
                continue;
            }
            let many = both.len() as f64;
            let (u, v) = both.iter().fold((0., 0.), |(u, v), p| (u + p.0 / many, v + p.1 / many));
            let (m, own) = (&cast.normal, (d - nu * u - nv * v) / k);
            if (cast.far - dot(m, ux) * u - dot(m, uy) * v) / cast.facing < own + 0.2 {
                continue;
            }
            let back = |(u, v): &Spot| [0, 1, 2].map(|i| ux[i] * u + uy[i] * v + key[i] * (d - nu * u - nv * v) / k);
            found.push(both.iter().map(back).collect());
        }
        found
    }

    fn grown(&self, points: &[Point], by: f64) -> Vec<Spot> {
        grown_by(&points.iter().map(|p| self.view.spot(p)).collect::<Vec<_>>(), by)
    }

    fn cover(&mut self, points: &[Point], poly: &[Spot], n: &Point, rough: bool) {
        let (view, card) = (&self.view, self.card);
        let Some(skin) = &mut self.skin else { return };
        let turned = [view.ca * n[0] - view.sa * n[1], view.sa * n[0] + view.ca * n[1], n[2]];
        let flat = n[0].hypot(n[1]);
        let (sand, across, down) = if flat > 0.3 {
            (grain(Grain::Wall), [-turned[1] / flat, turned[0] / flat, 0.], [0., 0., 1. / flat])
        } else {
            (grain(Grain::Top), [view.ca, view.sa, 0.], [-view.sa, view.ca, 0.])
        };
        let off = [0., FAR * view.ct, -FAR * view.st - view.half];
        let (far, du, dv) = (dot(n, &points[0]) + dot(&turned, &off), dot(&across, &off), dot(&down, &off));
        let [_, _, top, end] = reach(poly);
        let (top, end) = ((top - card.y).ceil().max(0.) as usize, (end - card.y).ceil().clamp(0., skin.tall as f64));
        for row in top..end as usize {
            let py = card.y + row as f64;
            let (mut left, mut right) = (f64::MAX, f64::MIN);
            for (a, b) in edges(poly) {
                if (a.1 <= py) != (b.1 <= py) {
                    let at = a.0 + (b.0 - a.0) * (py - a.1) / (b.1 - a.1);
                    (left, right) = (left.min(at), right.max(at));
                }
            }
            let a = (left - card.x).ceil().max(0.);
            let b = (right - card.x).ceil().min(skin.wide as f64);
            if a >= b {
                continue;
            }
            let line = &mut skin.dots[row * skin.wide + a as usize..row * skin.wide + b as usize];
            if !rough {
                line.fill(128);
                continue;
            }
            let sy = (view.low - view.half * view.size - py) / view.size;
            let (ry, rz) = (sy * view.st + FAR * view.ct, sy * view.ct - FAR * view.st);
            let at = |px: f64| {
                let ray = [(px - view.cx) / view.size, ry, rz];
                let t = far / dot(&turned, &ray);
                (t * dot(&across, &ray) - du, t * dot(&down, &ray) - dv, t * rz - off[2])
            };
            let ((u, v, z), (u2, v2, _), many) = (at(card.x + a), at(card.x + b), b - a);
            let dim = if z < 20. { (16. * (-z.max(0.) / 7.).exp()) as u8 } else { 0 };
            for (i, dot) in line.iter_mut().enumerate() {
                let t = i as f64 / many;
                let (gx, gy) = (((u + (u2 - u) * t) * 3.).floor() as i64, ((v + (v2 - v) * t) * 3.).floor() as i64);
                *dot = sand[((gy & 255) << 8 | gx & 255) as usize].saturating_sub(dim);
            }
        }
    }

    fn walk(&mut self, tree: Option<&Tree>) {
        let Some(tree) = tree else { return };
        let near = dot(&tree.normal, &self.eye) > tree.far;
        let (first, last) = if near { (&tree.back, &tree.front) } else { (&tree.front, &tree.back) };
        self.walk(first.as_deref());
        for one in &tree.on {
            self.draw(one);
        }
        self.walk(last.as_deref());
    }

    fn draw(&mut self, Dressed { face, pours, ties }: &Dressed) {
        let (points, n) = (&face.points, &face.normal);
        if dot(n, &self.eye) <= dot(n, &points[0]) {
            return;
        }
        let poly = self.grown(points, 0.5);
        self.out.push(fill(&self.lit(&face.paint, n, face.open, true), &poly));
        let shade = self.lit(&face.paint, n, face.open, false);
        for dim in self.shadows(points, n) {
            let dim = fill(&shade, &self.grown(&dim, 0.4));
            self.out.push(dim);
        }
        if !self.card.fine {
            return;
        }
        self.cover(points, &poly, n, face.paint == "body");
        for edge in pours {
            let [(ax, ay), (bx, by)] = [self.view.spot(&edge[0]), self.view.spot(&edge[1])];
            self.out.push(format!(r##"["line","#00000038",1,[{ax:.1},{ay:.1},{bx:.1},{by:.1}]]"##));
        }
        let away = [0, 1, 2].map(|i| self.eye[i] - points[0][i]);
        let facing = dot(n, &away) / dot(&away, &away).sqrt();
        for tie in ties.iter().filter(|_| facing > 0.5) {
            let (x, y) = self.view.spot(tie);
            self.out.push(format!(r##"["circle",{x:.1},{y:.1},{:.1},"#00000070"]"##, 0.8 * self.view.size * facing));
        }
    }
}
