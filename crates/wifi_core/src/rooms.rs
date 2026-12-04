//! Per-room verdict: "will 4K streaming / video calls work in each room, or will it drop?"
//!
//! A [`Room`] is a named label point in the plan (optionally with a rectangle around it). Each room
//! gets one [`Verdict`] from the coverage over its area: the median of the strongest RSSI and the
//! median SINR over the room's cells (the rectangle, or a disc of [`ROOM_DISC_M`] around the label).
//!
//! Simple rate model (approx.): the SINR picks a 2-stream 802.11ac/ax MCS (80 MHz on 5 / 6 GHz,
//! 20 MHz on 2.4 GHz) and the usable rate is about 60 % of that PHY rate. No signal below
//! [`MIN_LINK_DBM`]. Thresholds:
//!
//! | verdict          | median RSSI | median SINR | approx. PHY rate at the threshold          |
//! |------------------|-------------|-------------|--------------------------------------------|
//! | `4K 스트리밍 됨` | >= -67 dBm  | >= 20 dB    | >= 351 Mbps (5 GHz) / >= 78 Mbps (2.4 GHz) |
//! | `화상회의 정도`  | >= -75 dBm  | >= 10 dB    | >= 117 Mbps (5 GHz) / >= 26 Mbps (2.4 GHz) |
//! | `끊김`           | otherwise   |             |                                            |
//!
//! It is a rough estimate from the same simple path-loss model as the heatmap.

use crate::{coverage, direct_rssi, segments_cross, Ap, Band, Coverage, Material, Plan, Wall};
use serde::{Deserialize, Serialize};

pub const STREAM_4K: &str = "4K 스트리밍 됨";
pub const VIDEO_CALL: &str = "화상회의 정도";
pub const DROPS: &str = "끊김";

pub const STREAM_4K_DBM: f64 = -67.0;
pub const STREAM_4K_SINR: f64 = 20.0;
pub const VIDEO_CALL_DBM: f64 = -75.0;
pub const VIDEO_CALL_SINR: f64 = 10.0;
/// Below this the link is treated as gone (0 Mbps).
pub const MIN_LINK_DBM: f64 = -82.0;
/// Area of a room without a rectangle: disc of this radius (m) around the label.
pub const ROOM_DISC_M: f64 = 1.0;
pub const MAX_ROOMS: usize = 64;
pub const MAX_ROOM_NAME: usize = 40;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub name: String,
    /// Label point (cells).
    pub x: f64,
    pub y: f64,
    /// Optional rectangle centred on the label (cells); 0 = disc around the label.
    #[serde(default)]
    pub w: f64,
    #[serde(default)]
    pub h: f64,
}

impl Room {
    pub fn at(name: &str, x: f64, y: f64) -> Room {
        Room { name: name.into(), x, y, w: 0.0, h: 0.0 }
    }

    pub fn rect(name: &str, x0: f64, y0: f64, x1: f64, y1: f64) -> Room {
        Room { name: name.into(), x: (x0 + x1) / 2.0, y: (y0 + y1) / 2.0, w: (x1 - x0).abs(), h: (y1 - y0).abs() }
    }

    pub fn contains(&self, p: (f64, f64), cell_m: f64) -> bool {
        if self.w > 0.0 && self.h > 0.0 {
            (p.0 - self.x).abs() <= self.w / 2.0 && (p.1 - self.y).abs() <= self.h / 2.0
        } else {
            (p.0 - self.x).hypot(p.1 - self.y) * cell_m <= ROOM_DISC_M
        }
    }
}

/// Clamp that never panics: `lo > hi` or NaN bounds fall back to `lo`, NaN values to `lo`.
pub fn clampf(v: f64, lo: f64, hi: f64) -> f64 {
    if lo.is_nan() || hi.is_nan() || lo > hi || v.is_nan() {
        return if lo.is_finite() { lo } else { 0.0 };
    }
    v.clamp(lo, hi)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    Drops = 0,
    VideoCall = 1,
    Stream4k = 2,
}

impl Verdict {
    pub fn ko(self) -> &'static str {
        match self {
            Verdict::Stream4k => STREAM_4K,
            Verdict::VideoCall => VIDEO_CALL,
            Verdict::Drops => DROPS,
        }
    }

    pub fn en(self) -> &'static str {
        match self {
            Verdict::Stream4k => "4K streaming OK",
            Verdict::VideoCall => "Video calls OK",
            Verdict::Drops => "Drops",
        }
    }

    pub fn label(self, ko: bool) -> &'static str {
        if ko {
            self.ko()
        } else {
            self.en()
        }
    }

    pub fn rank(self) -> u32 {
        self as u32
    }
}

pub fn verdict(rssi: f64, sinr: f64) -> Verdict {
    if rssi >= STREAM_4K_DBM && sinr >= STREAM_4K_SINR {
        Verdict::Stream4k
    } else if rssi >= VIDEO_CALL_DBM && sinr >= VIDEO_CALL_SINR {
        Verdict::VideoCall
    } else {
        Verdict::Drops
    }
}

/// (minimum SINR dB, PHY Mbps) for 2 spatial streams, 80 MHz, MCS 0..9.
const MCS_80MHZ_2SS: [(f64, f64); 10] = [
    (5.0, 58.5),
    (8.0, 117.0),
    (11.0, 175.5),
    (14.0, 234.0),
    (17.0, 351.0),
    (21.0, 468.0),
    (23.0, 526.5),
    (26.0, 585.0),
    (29.0, 702.0),
    (32.0, 780.0),
];

/// Approximate PHY rate (Mbps): 2-stream MCS chosen by SINR; 20 MHz (about 0.222 x) on 2.4 GHz.
pub fn approx_phy_mbps(rssi: f64, sinr: f64, band: Band) -> f64 {
    if rssi.is_nan() || rssi < MIN_LINK_DBM {
        return 0.0;
    }
    let phy = MCS_80MHZ_2SS.iter().rev().find(|(s, _)| sinr >= *s).map(|m| m.1).unwrap_or(0.0);
    if band == Band::G2_4 {
        phy * 52.0 / 234.0
    } else {
        phy
    }
}

/// Approximate usable throughput (Mbps): about 60 % of the PHY rate.
pub fn approx_mbps(rssi: f64, sinr: f64, band: Band) -> f64 {
    approx_phy_mbps(rssi, sinr, band) * 0.6
}

/// Grid cells (row-major indices) that make up the room's area. Never empty for a valid plan.
pub fn room_cells(plan: &Plan, room: &Room) -> Vec<usize> {
    let (w, h) = (plan.width, plan.height);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let cell_m = if plan.cell_m > 0.0 { plan.cell_m } else { 0.1 };
    let (hw, hh) = if room.w > 0.0 && room.h > 0.0 {
        (room.w / 2.0, room.h / 2.0)
    } else {
        let r = ROOM_DISC_M / cell_m;
        (r, r)
    };
    let cx = clampf(room.x, 0.0, w as f64 - 0.5);
    let cy = clampf(room.y, 0.0, h as f64 - 0.5);
    let i0 = clampf((cx - hw).floor(), 0.0, w as f64 - 1.0) as usize;
    let i1 = clampf((cx + hw).ceil(), 0.0, w as f64 - 1.0) as usize;
    let j0 = clampf((cy - hh).floor(), 0.0, h as f64 - 1.0) as usize;
    let j1 = clampf((cy + hh).ceil(), 0.0, h as f64 - 1.0) as usize;
    let probe = Room { x: cx, y: cy, ..room.clone() };
    let mut out = Vec::new();
    for j in j0..=j1 {
        for i in i0..=i1 {
            if probe.contains((i as f64 + 0.5, j as f64 + 0.5), cell_m) {
                out.push(j * w + i);
            }
        }
    }
    if out.is_empty() {
        out.push((cy as usize).min(h - 1) * w + (cx as usize).min(w - 1));
    }
    out
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoomStat {
    pub name: String,
    pub median_dbm: f64,
    pub median_sinr: f64,
    /// Approximate usable Mbps (see [`approx_mbps`]).
    pub mbps: f64,
    pub verdict: Verdict,
    /// AP serving the label point (None without APs).
    pub ap: Option<usize>,
}

/// One stat per room, in `plan.rooms` order. `cov` must be the coverage of `plan`.
pub fn room_stats(plan: &Plan, cov: &Coverage) -> Vec<RoomStat> {
    plan.rooms
        .iter()
        .map(|room| {
            let cells: Vec<usize> = room_cells(plan, room).into_iter().filter(|&k| k < cov.best.len()).collect();
            if plan.aps.is_empty() || cells.is_empty() {
                return RoomStat {
                    name: room.name.clone(),
                    median_dbm: crate::NO_SIGNAL_DBM as f64,
                    median_sinr: 0.0,
                    mbps: 0.0,
                    verdict: Verdict::Drops,
                    ap: None,
                };
            }
            let mut r: Vec<f64> = cells.iter().map(|&k| cov.best[k] as f64).collect();
            let mut s: Vec<f64> = match &cov.sinr {
                Some(s) => cells.iter().map(|&k| s[k] as f64).collect(),
                None => vec![0.0],
            };
            let (md, ms) = (median(&mut r), median(&mut s));
            let label = label_cell(plan, room);
            let ap = cov.best_ap.get(label).map(|&a| a as usize).filter(|&a| a < plan.aps.len());
            let band = ap.map(|a| plan.aps[a].band).unwrap_or(Band::G5);
            RoomStat { name: room.name.clone(), median_dbm: md, median_sinr: ms, mbps: approx_mbps(md, ms, band), verdict: verdict(md, ms), ap }
        })
        .collect()
}

fn label_cell(plan: &Plan, room: &Room) -> usize {
    let i = clampf(room.x, 0.0, plan.width as f64 - 1.0) as usize;
    let j = clampf(room.y, 0.0, plan.height as f64 - 1.0) as usize;
    j * plan.width + i
}

/// Index of the worst room: lowest verdict, then lowest median dBm. None without rooms.
pub fn worst_room(stats: &[RoomStat]) -> Option<usize> {
    stats
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.verdict.cmp(&b.1.verdict).then(a.1.median_dbm.total_cmp(&b.1.median_dbm)))
        .map(|(i, _)| i)
}

/// Whole-home verdict = the worst room's verdict. None without rooms.
pub fn whole_home(stats: &[RoomStat]) -> Option<Verdict> {
    worst_room(stats).map(|i| stats[i].verdict)
}

/// Walls crossed by the straight path p0 → p1, in order from p0.
pub fn walls_on_path(plan: &Plan, p0: (f64, f64), p1: (f64, f64)) -> Vec<usize> {
    let mut hits: Vec<(f64, usize)> = plan
        .walls
        .iter()
        .enumerate()
        .filter(|(_, w)| segments_cross(p0, p1, (w.x1, w.y1), (w.x2, w.y2)))
        .map(|(i, w)| {
            // parameter along p0-p1 of the crossing (for ordering)
            let (rx, ry) = (p1.0 - p0.0, p1.1 - p0.1);
            let (sx, sy) = (w.x2 - w.x1, w.y2 - w.y1);
            let d = rx * sy - ry * sx;
            let t = if d.abs() > 1e-12 { ((w.x1 - p0.0) * sy - (w.y1 - p0.1) * sx) / d } else { 0.0 };
            (t, i)
        })
        .collect();
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    hits.into_iter().map(|h| h.1).collect()
}

/// Why the worst room is the worst, in plain words.
#[derive(Clone, Debug, PartialEq)]
pub enum ReasonKind {
    NoAp,
    NoRooms,
    AllGood,
    /// `count` walls of `material` (the lossiest material on the straight path).
    Walls { material: Material, count: usize },
    Distance { m: f64 },
    Interference,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reason {
    /// Worst room index (None without rooms).
    pub room: Option<usize>,
    pub kind: ReasonKind,
    /// Walls on the straight path from the serving AP to the worst room (glow red in the UI).
    pub culprits: Vec<usize>,
}

pub fn reason(plan: &Plan, stats: &[RoomStat]) -> Reason {
    let Some(wi) = worst_room(stats) else { return Reason { room: None, kind: ReasonKind::NoRooms, culprits: Vec::new() } };
    if plan.aps.is_empty() {
        return Reason { room: Some(wi), kind: ReasonKind::NoAp, culprits: Vec::new() };
    }
    let st = &stats[wi];
    let room = &plan.rooms[wi];
    let ai = st.ap.unwrap_or(0).min(plan.aps.len() - 1);
    let ap = &plan.aps[ai];
    let culprits = walls_on_path(plan, (ap.x, ap.y), (room.x, room.y));
    if st.verdict == Verdict::Stream4k {
        return Reason { room: Some(wi), kind: ReasonKind::AllGood, culprits: Vec::new() };
    }
    let co_channel = plan.aps.iter().enumerate().any(|(i, a)| i != ai && a.band == ap.band && a.channel == ap.channel);
    let signal_ok = st.median_dbm >= if st.verdict == Verdict::VideoCall { STREAM_4K_DBM } else { VIDEO_CALL_DBM };
    let kind = if co_channel && signal_ok {
        ReasonKind::Interference
    } else if let Some(m) = culprits
        .iter()
        .map(|&i| plan.walls[i].material)
        .max_by(|a, b| plan.materials.loss(*a, ap.band).total_cmp(&plan.materials.loss(*b, ap.band)))
    {
        let count = culprits.iter().filter(|&&i| plan.walls[i].material == m).count();
        ReasonKind::Walls { material: m, count }
    } else {
        ReasonKind::Distance { m: (room.x - ap.x).hypot(room.y - ap.y) * plan.cell_m }
    };
    Reason { room: Some(wi), kind, culprits }
}

fn mat_ko(m: Material) -> &'static str {
    match m {
        Material::Drywall => "석고보드 벽",
        Material::WoodDoor => "나무 문",
        Material::Glass => "유리창",
        Material::Brick => "벽돌 벽",
        Material::Concrete => "콘크리트 벽",
        Material::Metal => "금속 벽",
        Material::Mirror => "거울",
    }
}

fn mat_en(m: Material, n: usize) -> String {
    let s = match m {
        Material::Drywall => "drywall wall",
        Material::WoodDoor => "wooden door",
        Material::Glass => "glass pane",
        Material::Brick => "brick wall",
        Material::Concrete => "concrete wall",
        Material::Metal => "metal wall",
        Material::Mirror => "mirror",
    };
    if n == 1 {
        format!("1 {s}")
    } else {
        format!("{n} {s}s")
    }
}

fn metres(d: f64) -> String {
    if d >= 1.5 {
        format!("{d:.0}")
    } else {
        format!("{d:.1}")
    }
}

impl Reason {
    /// One plain sentence without symbols.
    pub fn text(&self, plan: &Plan, ko: bool) -> String {
        let name = self.room.and_then(|i| plan.rooms.get(i)).map(|r| r.name.as_str()).unwrap_or("");
        match (&self.kind, ko) {
            (ReasonKind::NoRooms, true) => "방 라벨을 추가하면 방마다 결과를 알려 드려요".into(),
            (ReasonKind::NoRooms, false) => "Add room labels to get a verdict per room".into(),
            (ReasonKind::NoAp, true) => "공유기가 아직 없어요".into(),
            (ReasonKind::NoAp, false) => "There is no router yet".into(),
            (ReasonKind::AllGood, true) => "모든 방에서 신호가 충분해요".into(),
            (ReasonKind::AllGood, false) => "Every room gets a strong enough signal".into(),
            (ReasonKind::Interference, true) => format!("{name}에서 같은 채널 공유기끼리 간섭이 심해요"),
            (ReasonKind::Interference, false) => format!("In {name} routers on the same channel interfere"),
            (ReasonKind::Walls { material, count }, true) => {
                let unit = if *material == Material::WoodDoor { "개" } else { "장" };
                format!("{name}까지 {} {count}{unit}을 지나 신호가 약해요", mat_ko(*material))
            }
            (ReasonKind::Walls { material, count }, false) => {
                format!("The signal to {name} crosses {} and gets weak", mat_en(*material, *count))
            }
            (ReasonKind::Distance { m }, true) => format!("{name}까지 {} m나 떨어져 신호가 약해요", metres(*m)),
            (ReasonKind::Distance { m }, false) => format!("{name} is {} m away so the signal gets weak", metres(*m)),
        }
    }
}

// ---------- fix search ----------

/// A concrete change that improves the worst room.
#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// Move AP `idx` to (x, y) (cells); `dist_m` is how far.
    MoveAp { idx: usize, x: f64, y: f64, dist_m: f64 },
    /// Add this mesh node (a copy of the router on another channel).
    AddMesh { ap: Ap },
    /// Switch AP `idx` to another band (e.g. 2.4 GHz reaches further through walls).
    Band { idx: usize, band: Band, channel: u16, room: usize },
}

impl Fix {
    pub fn apply(&self, plan: &mut Plan) {
        match self {
            Fix::MoveAp { idx, x, y, .. } => {
                if let Some(a) = plan.aps.get_mut(*idx) {
                    a.x = *x;
                    a.y = *y;
                }
            }
            Fix::AddMesh { ap } => {
                if plan.aps.len() < 64 {
                    plan.aps.push(ap.clone())
                }
            }
            Fix::Band { idx, band, channel, .. } => {
                if let Some(a) = plan.aps.get_mut(*idx) {
                    a.band = *band;
                    a.channel = *channel;
                }
            }
        }
    }

    /// Plain sentence, e.g. "공유기를 거실 가운데로 2 m 옮기세요".
    pub fn text(&self, plan: &Plan, ko: bool) -> String {
        let place = |p: (f64, f64)| -> (Option<String>, bool) {
            match place_of(plan, p) {
                Some((i, centre)) => (Some(plan.rooms[i].name.clone()), centre),
                None => (None, false),
            }
        };
        match self {
            Fix::MoveAp { idx, x, y, dist_m } => {
                let (name, centre) = place((*x, *y));
                let d = metres(*dist_m);
                if ko {
                    let who = if *idx == 0 { "공유기를".to_string() } else { format!("{}번 공유기를", idx + 1) };
                    match name {
                        Some(n) if centre => format!("{who} {n} 가운데로 {d} m 옮기세요"),
                        Some(n) => format!("{who} {n} 쪽으로 {d} m 옮기세요"),
                        None => format!("{who} 복도 쪽으로 {d} m 옮기세요"),
                    }
                } else {
                    let who = if *idx == 0 { "the router".to_string() } else { format!("router {}", idx + 1) };
                    match name {
                        Some(n) if centre => format!("Move {who} {d} m to the middle of {n}"),
                        Some(n) => format!("Move {who} {d} m toward {n}"),
                        None => format!("Move {who} {d} m toward the hallway"),
                    }
                }
            }
            Fix::AddMesh { ap } => {
                let (name, _) = place((ap.x, ap.y));
                match (name, ko) {
                    (Some(n), true) => format!("메시 노드를 {n}에 하나 추가하세요"),
                    (None, true) => "메시 노드를 복도에 하나 추가하세요".into(),
                    (Some(n), false) => format!("Add one mesh node in {n}"),
                    (None, false) => "Add one mesh node in the hallway".into(),
                }
            }
            Fix::Band { idx, band, room, .. } => {
                let from = plan.aps.get(*idx).map(|a| band_name(a.band)).unwrap_or("5 GHz");
                let n = plan.rooms.get(*room).map(|r| r.name.as_str()).unwrap_or("");
                if ko {
                    format!("{from} 대신 {}로 {n} 연결", band_name(*band))
                } else {
                    format!("Connect {n} on {} instead of {from}", band_name(*band))
                }
            }
        }
    }
}

fn band_name(b: Band) -> &'static str {
    match b {
        Band::G2_4 => "2.4 GHz",
        Band::G5 => "5 GHz",
        Band::G6 => "6 GHz",
    }
}

/// Room containing `p` (or whose label is within 2.5 m): (index, near its label = "centre").
pub fn place_of(plan: &Plan, p: (f64, f64)) -> Option<(usize, bool)> {
    let d = |r: &Room| (r.x - p.0).hypot(r.y - p.1) * plan.cell_m;
    let inside = plan.rooms.iter().enumerate().filter(|(_, r)| r.w > 0.0 && r.contains(p, plan.cell_m)).min_by(|a, b| d(a.1).total_cmp(&d(b.1)));
    let near = plan.rooms.iter().enumerate().filter(|(_, r)| d(r) <= 2.5).min_by(|a, b| d(a.1).total_cmp(&d(b.1)));
    inside.or(near).map(|(i, r)| (i, d(r) <= 1.2))
}

/// Ordering key of a setup: worst verdict, then all verdicts, then signal (higher is better).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Key {
    pub worst: u32,
    pub sum: u32,
    pub worst_dbm: f64,
}

pub fn key_of(stats: &[RoomStat]) -> Key {
    let worst = worst_room(stats);
    Key {
        worst: worst.map(|i| stats[i].verdict.rank()).unwrap_or(0),
        sum: stats.iter().map(|s| s.verdict.rank()).sum(),
        worst_dbm: worst.map(|i| stats[i].median_dbm).unwrap_or(-200.0),
    }
}

fn better(a: Key, b: Key) -> bool {
    (a.worst, a.sum) > (b.worst, b.sum) || ((a.worst, a.sum) == (b.worst, b.sum) && a.worst_dbm > b.worst_dbm + 3.0)
}

fn stats_of(plan: &Plan) -> Vec<RoomStat> {
    room_stats(plan, &coverage(plan))
}

/// Free floor spots (cell centres) on a ~0.6 m grid inside the walls' bounding box, at least
/// 0.3 m from any wall.
fn floor_spots(plan: &Plan) -> Vec<(f64, f64)> {
    let cm = plan.cell_m.max(1e-3);
    let step = ((0.6 / cm).round() as usize).max(1);
    let (mut x0, mut y0, mut x1, mut y1) = (0.0, 0.0, plan.width as f64, plan.height as f64);
    if !plan.walls.is_empty() {
        x0 = plan.walls.iter().map(|w| w.x1.min(w.x2)).fold(f64::INFINITY, f64::min);
        y0 = plan.walls.iter().map(|w| w.y1.min(w.y2)).fold(f64::INFINITY, f64::min);
        x1 = plan.walls.iter().map(|w| w.x1.max(w.x2)).fold(f64::NEG_INFINITY, f64::max);
        y1 = plan.walls.iter().map(|w| w.y1.max(w.y2)).fold(f64::NEG_INFINITY, f64::max);
    }
    let clear = 0.3 / cm;
    let mut out = Vec::new();
    for j in (step / 2..plan.height).step_by(step) {
        for i in (step / 2..plan.width).step_by(step) {
            let p = (i as f64 + 0.5, j as f64 + 0.5);
            if p.0 < x0 || p.0 > x1 || p.1 < y0 || p.1 > y1 {
                continue;
            }
            if plan.walls.iter().any(|w| crate::edit::dist_to_wall(w, p) < clear) {
                continue;
            }
            out.push(p);
        }
    }
    out
}

/// A sensible free floor spot for a new label or part: the free spot farthest from every room
/// label and AP (plan centre when nothing is free).
pub fn free_spot(plan: &Plan) -> (f64, f64) {
    let taken: Vec<(f64, f64)> = plan.rooms.iter().map(|r| (r.x, r.y)).chain(plan.aps.iter().map(|a| (a.x, a.y))).collect();
    let score = |p: &(f64, f64)| taken.iter().map(|t| (t.0 - p.0).hypot(t.1 - p.1)).fold(f64::INFINITY, f64::min);
    floor_spots(plan)
        .into_iter()
        .max_by(|a, b| score(a).total_cmp(&score(b)))
        .unwrap_or((plan.width as f64 / 2.0, plan.height as f64 / 2.0))
}

/// Sampled cells per room (at most ~40 each) for fast screening.
fn samples(plan: &Plan) -> Vec<Vec<(f64, f64, usize)>> {
    plan.rooms
        .iter()
        .map(|r| {
            let cells = room_cells(plan, r);
            let stride = (cells.len() / 40).max(1);
            cells
                .into_iter()
                .step_by(stride)
                .map(|k| ((k % plan.width) as f64 + 0.5, (k / plan.width) as f64 + 0.5, k))
                .collect()
        })
        .collect()
}

/// Screening key with the direct (multi-wall) model only: `base[k]` is the best RSSI without
/// the candidate, the candidate adds `direct_rssi`. SINR is assumed fine (checked afterwards).
fn screen_key(plan: &Plan, base: &[f32], smp: &[Vec<(f64, f64, usize)>], cand: &Ap) -> Key {
    let stats: Vec<RoomStat> = smp
        .iter()
        .map(|cells| {
            let mut v: Vec<f64> = cells.iter().map(|&(x, y, k)| (base[k] as f64).max(direct_rssi(plan, cand, x, y))).collect();
            let md = median(&mut v);
            RoomStat { name: String::new(), median_dbm: md, median_sinr: 99.0, mbps: 0.0, verdict: verdict(md, 99.0), ap: None }
        })
        .collect();
    key_of(&stats)
}

/// Channel for a new node on `band` that no AP uses yet (falls back to the band's first).
pub fn free_channel(plan: &Plan, band: Band) -> u16 {
    let list: &[u16] = match band {
        Band::G2_4 => &[1, 6, 11],
        Band::G5 => &[36, 149, 52, 100],
        Band::G6 => &[37, 101, 165, 213],
    };
    list.iter().copied().find(|c| !plan.aps.iter().any(|a| a.band == band && a.channel == *c)).unwrap_or(list[0])
}

/// Best place for one extra mesh node: screened on free floor spots that still get a usable
/// backhaul from the existing APs (>= -70 dBm), then verified with the full model.
pub fn mesh_search(plan: &Plan, cov: &Coverage) -> Option<(Ap, Key)> {
    let first = plan.aps.first()?;
    if plan.rooms.is_empty() || plan.aps.len() >= 64 {
        return None;
    }
    let smp = samples(plan);
    let mut node = first.clone();
    node.channel = free_channel(plan, first.band);
    let mut cands: Vec<(Key, Ap)> = floor_spots(plan)
        .into_iter()
        .filter(|p| {
            let k = (p.1 as usize).min(plan.height - 1) * plan.width + (p.0 as usize).min(plan.width - 1);
            cov.best.get(k).is_some_and(|&v| v >= -70.0)
        })
        .map(|p| {
            let a = Ap { x: p.0, y: p.1, ..node.clone() };
            (screen_key(plan, &cov.best, &smp, &a), a)
        })
        .collect();
    cands.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    cands
        .into_iter()
        .take(3)
        .map(|(_, a)| {
            let mut p = plan.clone();
            p.aps.push(a.clone());
            (a, key_of(&stats_of(&p)))
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
}

/// Best new position for AP `idx` for the rooms (others fixed), preferring short moves.
fn move_search(plan: &Plan, idx: usize) -> Option<(Fix, Key)> {
    let ap = plan.aps.get(idx)?;
    let mut rest = plan.clone();
    rest.aps.remove(idx);
    let base = if rest.aps.is_empty() { vec![crate::NO_SIGNAL_DBM; plan.width * plan.height] } else { coverage(&rest).best };
    let smp = samples(plan);
    let cm = plan.cell_m;
    let mut cands: Vec<(Key, f64, (f64, f64))> = floor_spots(plan)
        .into_iter()
        .map(|p| {
            let a = Ap { x: p.0, y: p.1, ..ap.clone() };
            (screen_key(plan, &base, &smp, &a), (p.0 - ap.x).hypot(p.1 - ap.y) * cm, p)
        })
        .collect();
    let level = |k: &Key| (k.worst, k.sum);
    // best verdict levels first; among those the shortest move, then the strongest signal
    let mut picks = Vec::new();
    cands.sort_by(|a, b| level(&b.0).cmp(&level(&a.0)).then(a.1.total_cmp(&b.1)));
    picks.extend(cands.iter().take(2).cloned());
    cands.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    picks.extend(cands.iter().take(2).cloned());
    picks
        .into_iter()
        .filter(|c| c.1 >= 0.5)
        .map(|(_, d, p)| {
            let f = Fix::MoveAp { idx, x: p.0, y: p.1, dist_m: d };
            let mut q = plan.clone();
            f.apply(&mut q);
            (f, key_of(&stats_of(&q)))
        })
        .max_by(|a, b| {
            let dist = |f: &Fix| if let Fix::MoveAp { dist_m, .. } = f { *dist_m } else { 0.0 };
            (level(&a.1)).cmp(&level(&b.1)).then(dist(&b.0).total_cmp(&dist(&a.0)))
        })
}

/// One concrete fix that improves the worst room: move the serving AP, add one mesh node, or
/// switch the serving AP to 2.4 GHz. None when every room already streams 4K or nothing helps.
/// Preference on equal verdicts: move, band switch, mesh (cheapest first).
pub fn suggest_fix(plan: &Plan, cov: &Coverage) -> Option<Fix> {
    let stats = room_stats(plan, cov);
    let wi = worst_room(&stats)?;
    if plan.aps.is_empty() || stats[wi].verdict == Verdict::Stream4k {
        return None;
    }
    let cur = key_of(&stats);
    let ai = stats[wi].ap.unwrap_or(0).min(plan.aps.len() - 1);
    let mut opts: Vec<(Fix, Key)> = Vec::new();
    if let Some(m) = move_search(plan, ai) {
        opts.push(m);
    }
    if plan.aps[ai].band != Band::G2_4 {
        let f = Fix::Band { idx: ai, band: Band::G2_4, channel: free_channel(plan, Band::G2_4), room: wi };
        let mut q = plan.clone();
        f.apply(&mut q);
        opts.push((f, key_of(&stats_of(&q))));
    }
    if let Some((ap, k)) = mesh_search(plan, cov) {
        opts.push((Fix::AddMesh { ap }, k));
    }
    let mut best: Option<(Fix, Key)> = None;
    for (f, k) in opts {
        if !better(k, cur) {
            continue;
        }
        let take = match &best {
            None => true,
            Some((_, bk)) => (k.worst, k.sum) > (bk.worst, bk.sum),
        };
        if take {
            best = Some((f, k));
        }
    }
    best.map(|b| b.0)
}

// ---------- compare ----------

#[derive(Clone, Debug, PartialEq)]
pub struct RoomDelta {
    pub name: String,
    pub a: Option<RoomStat>,
    pub b: Option<RoomStat>,
}

impl RoomDelta {
    pub fn verdict_changed(&self) -> bool {
        self.a.as_ref().map(|s| s.verdict) != self.b.as_ref().map(|s| s.verdict)
    }

    /// b - a median dBm (None when the room is missing on one side).
    pub fn dbm_delta(&self) -> Option<f64> {
        Some(self.b.as_ref()?.median_dbm - self.a.as_ref()?.median_dbm)
    }
}

/// Rooms of A and B matched by name (A's order, then rooms only in B).
pub fn compare(a: &[RoomStat], b: &[RoomStat]) -> Vec<RoomDelta> {
    let mut out: Vec<RoomDelta> =
        a.iter().map(|s| RoomDelta { name: s.name.clone(), a: Some(s.clone()), b: b.iter().find(|t| t.name == s.name).cloned() }).collect();
    for t in b {
        if !a.iter().any(|s| s.name == t.name) {
            out.push(RoomDelta { name: t.name.clone(), a: None, b: Some(t.clone()) });
        }
    }
    out
}

fn csv_field(s: &str) -> String {
    // quote always; neutralise spreadsheet formulas
    let s = if s.starts_with(['=', '+', '-', '@']) && s.parse::<f64>().is_err() { format!("'{s}") } else { s.to_string() };
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Comparison as CSV (UTF-8, header row first).
pub fn compare_csv(rows: &[RoomDelta], ko: bool) -> String {
    let mut out = String::from("room,verdict_a,dbm_a,sinr_a,mbps_a,verdict_b,dbm_b,sinr_b,mbps_b\n");
    let side = |s: &Option<RoomStat>| match s {
        Some(s) => format!(
            "{},{:.1},{:.1},{:.0}",
            csv_field(s.verdict.label(ko)),
            s.median_dbm,
            s.median_sinr,
            s.mbps
        ),
        None => ",,,".into(),
    };
    for r in rows {
        out += &format!("{},{},{}\n", csv_field(&r.name), side(&r.a), side(&r.b));
    }
    out
}

// ---------- presets ----------

fn w(x1: f64, y1: f64, x2: f64, y2: f64, m: Material) -> Wall {
    Wall { x1, y1, x2, y2, material: m }
}

/// Typical budget Wi-Fi 5 router (approx.): 5 GHz, 17 dBm, 2 dBi.
fn router(x: f64, y: f64) -> Ap {
    Ap { x, y, band: Band::G5, tx_dbm: 17.0, gain_dbi: 2.0, channel: 36 }
}

/// Path-loss exponent used by the presets (furnished homes are lossier than free space).
const EXPONENT: f64 = 3.5;
const SEOJAE_DOOR: f64 = 96.0;

pub const PRESET_STUDIO: &str = "원룸 · 공유기 1대 (4K 스트리밍 됨)";
pub const PRESET_CORNER: &str = "30평 아파트 · 현관 구석 공유기 (끊김)";
pub const PRESET_CENTRE: &str = "30평 아파트 · 거실 가운데 공유기 (화상회의 정도)";
pub const PRESET_MESH: &str = "30평 아파트 · 공유기 + 메시 1대 (4K 스트리밍 됨)";

fn studio() -> Plan {
    let mut p = Plan::new(70, 60, 0.1);
    p.name = PRESET_STUDIO.into();
    p.exponent = EXPONENT;
    let (c, d) = (Material::Concrete, Material::Drywall);
    p.walls = vec![
        w(5.0, 5.0, 65.0, 5.0, c),
        w(65.0, 5.0, 65.0, 55.0, c),
        w(65.0, 55.0, 5.0, 55.0, c),
        w(5.0, 55.0, 5.0, 5.0, c),
        // bathroom in the top-right corner, door on its left side
        w(45.0, 5.0, 45.0, 14.0, d),
        w(45.0, 14.0, 45.0, 22.0, Material::WoodDoor),
        w(45.0, 22.0, 45.0, 25.0, d),
        w(45.0, 25.0, 65.0, 25.0, d),
        // window on the bottom wall
        w(20.0, 55.0, 40.0, 55.0, Material::Glass),
    ];
    p.aps = vec![router(25.5, 30.5)];
    p.rooms = vec![Room::rect("원룸", 7.0, 7.0, 43.0, 53.0), Room::rect("주방", 46.0, 27.0, 63.0, 53.0), Room::rect("욕실", 46.0, 6.0, 64.0, 24.0)];
    p
}

/// 30평 (about 12 x 9 m) generic apartment. Outer and load-bearing walls are concrete.
fn apartment() -> Plan {
    let mut p = Plan::new(130, 100, 0.1);
    p.exponent = EXPONENT;
    let (c, d, door, glass) = (Material::Concrete, Material::Drywall, Material::WoodDoor, Material::Glass);
    p.walls = vec![
        // outer shell 5..125 x 5..95, balcony window of the living room
        w(5.0, 5.0, 125.0, 5.0, c),
        w(125.0, 5.0, 125.0, 95.0, c),
        w(125.0, 95.0, 65.0, 95.0, c),
        w(65.0, 95.0, 20.0, 95.0, glass),
        w(20.0, 95.0, 5.0, 95.0, c),
        w(5.0, 95.0, 5.0, 5.0, c),
        // top row (y 5..45): 안방 5..45, 작은방 45..80, 서재 80..125
        w(45.0, 5.0, 45.0, 45.0, c),
        w(80.0, 5.0, 80.0, 45.0, c),
        // load-bearing wall y = 45 with three doors
        w(5.0, 45.0, 30.0, 45.0, c),
        w(30.0, 45.0, 39.0, 45.0, door),
        w(39.0, 45.0, 55.0, 45.0, c),
        w(55.0, 45.0, 64.0, 45.0, door),
        w(64.0, 45.0, SEOJAE_DOOR, 45.0, c),
        w(SEOJAE_DOOR, 45.0, SEOJAE_DOOR + 9.0, 45.0, door),
        w(SEOJAE_DOOR + 9.0, 45.0, 125.0, 45.0, c),
        // 욕실 (100..125 x 45..70) with a door on its left side
        w(100.0, 45.0, 100.0, 52.0, c),
        w(100.0, 52.0, 100.0, 60.0, door),
        w(100.0, 60.0, 100.0, 70.0, c),
        w(100.0, 70.0, 125.0, 70.0, c),
        // 현관 (100..125 x 70..95) with a glass inner door
        w(100.0, 70.0, 100.0, 76.0, c),
        w(100.0, 76.0, 100.0, 88.0, glass),
        w(100.0, 88.0, 100.0, 95.0, c),
        // kitchen counter partition between 거실 and 주방
        w(70.0, 62.0, 70.0, 95.0, d),
    ];
    p.rooms = vec![
        Room::rect("거실", 7.0, 47.0, 68.0, 93.0),
        Room::rect("주방", 72.0, 47.0, 98.0, 93.0),
        Room::rect("안방", 7.0, 7.0, 43.0, 43.0),
        Room::rect("작은방", 47.0, 7.0, 78.0, 43.0),
        Room::rect("서재", 82.0, 7.0, 123.0, 43.0),
        Room::rect("욕실", 102.0, 47.0, 123.0, 68.0),
    ];
    p
}

/// The four synthetic presets (no real homes), each named with its expected whole-home verdict.
pub fn presets() -> Vec<Plan> {
    let mut corner = apartment();
    corner.name = PRESET_CORNER.into();
    corner.aps = vec![router(122.5, 92.5)];
    let mut centre = apartment();
    centre.name = PRESET_CENTRE.into();
    centre.aps = vec![router(25.5, 70.5)];
    let mut mesh = apartment();
    mesh.name = PRESET_MESH.into();
    mesh.aps = vec![router(25.5, 70.5), Ap { channel: 149, ..router(95.5, 50.5) }];
    vec![studio(), corner, centre, mesh]
}

/// Verdict word at the end of a preset name, e.g. "(끊김)".
pub fn expected_verdict(name: &str) -> Option<Verdict> {
    [Verdict::Stream4k, Verdict::VideoCall, Verdict::Drops].into_iter().find(|v| name.ends_with(&format!("({})", v.ko())))
}
