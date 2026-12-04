//! Per-room verdict UI: verdict card, room label chips (2D and 3D), signal pulses, parts palette,
//! graph and compare tabs, and the `window.__wifi_sim_probe` gesture hook.
use crate::scene::{Pulse, CHIP_H};
use crate::{body_class, doc, el, fmt, has_body_class, math, now, view, win, App, Tool, P};
use wasm_bindgen::{prelude::*, JsCast};
use web_sys::{Blob, BlobPropertyBag, Element, HtmlAnchorElement, HtmlElement, Url};
use wifi_core::rooms::{
    self, compare, compare_csv, free_channel, free_spot, mesh_search, reason, room_stats, suggest_fix, whole_home,
    worst_room, Fix, Room, RoomStat, Verdict,
};
use wifi_core::{score, Ap, Band, Material, Plan};

/// Router classes in the parts palette (typical values, approx.): label, band, TX dBm, gain dBi, channel.
pub const ROUTERS: [(&str, Band, f64, f64, u16); 4] = [
    ("Wi-Fi 5", Band::G5, 20.0, 3.0, 36),
    ("Wi-Fi 6", Band::G5, 21.0, 4.0, 36),
    ("Wi-Fi 6E", Band::G6, 21.0, 4.0, 37),
    ("Wi-Fi 7", Band::G6, 22.0, 5.0, 37),
];

/// Room label chips in the palette (Korean names are the data; English is only a tooltip).
pub const ROOM_NAMES: [(&str, &str); 8] = [
    ("거실", "Living room"),
    ("안방", "Main bedroom"),
    ("작은방", "Small room"),
    ("주방", "Kitchen"),
    ("서재", "Study"),
    ("욕실", "Bathroom"),
    ("현관", "Entrance"),
    ("복도", "Hallway"),
];

/// Snap grid for palette drops (m).
const DROP_GRID_M: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Router(usize),
    Mesh,
    Wall(Material),
    Room(String),
}

impl Part {
    pub fn parse(s: &str) -> Option<Part> {
        let (k, v) = s.split_once(':').unwrap_or((s, ""));
        match k {
            "ap" => v.parse::<usize>().ok().filter(|i| *i < ROUTERS.len()).map(Part::Router),
            "mesh" => Some(Part::Mesh),
            "wall" => v.parse::<usize>().ok().filter(|i| *i < 7).map(|i| Part::Wall(Material::ALL[i])),
            "room" if !v.is_empty() => Some(Part::Room(v.chars().take(rooms::MAX_ROOM_NAME).collect())),
            _ => None,
        }
    }
}

pub struct PalDrag {
    pub part: Part,
    pub start: (f64, f64),
    pub moved: bool,
    pub cell: Option<P>,
}

pub struct RoomDrag {
    pub idx: usize,
    /// Pointer minus the label's screen anchor at press time (CSS px).
    pub grab: (f64, f64),
    pub start: (f64, f64),
    pub moved: bool,
}

pub struct Pinned {
    pub plan: Plan,
    pub stats: Vec<RoomStat>,
}

/// HTML-escapes untrusted text (room names come from shared links and files).
pub fn esc(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".into(),
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '"' => "&quot;".into(),
            '\'' => "&#39;".into(),
            c => c.to_string(),
        })
        .collect()
}

/// Inline icon per verdict: TV (4K), camera (video call), broken signal (drops).
pub fn verdict_icon(v: Verdict) -> &'static str {
    match v {
        Verdict::Stream4k => "<svg viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><rect x=\"3\" y=\"5\" width=\"18\" height=\"12\" rx=\"2\"/><path d=\"M8 21h8M12 17v4\"/></svg>",
        Verdict::VideoCall => "<svg viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><rect x=\"3\" y=\"7\" width=\"12\" height=\"10\" rx=\"2\"/><path d=\"M15 11l6-3v8l-6-3z\"/></svg>",
        Verdict::Drops => "<svg viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M5 12.5a10 10 0 0 1 5-3M2 9a15 15 0 0 1 6-3.5M12 19h0M3 3l18 18M16 11a6 6 0 0 1 2 1.5\"/></svg>",
    }
}

fn hex_of(v: Verdict) -> &'static str {
    ["#f87171", "#fbbf24", "#4ade80"][v.rank() as usize]
}

impl App {
    /// Room stats, reason, culprits and pulses from the current coverage (cheap: no new coverage).
    pub fn update_rooms(&mut self) {
        self.stats = room_stats(&self.plan, &self.cov);
        self.reason = reason(&self.plan, &self.stats);
        self.pulses = self
            .stats
            .iter()
            .zip(&self.plan.rooms)
            .filter_map(|(s, r)| {
                let a = self.plan.aps.get(s.ap?)?;
                let stop = if s.verdict == Verdict::Drops {
                    let first_heavy = view::ray_crossings(&self.plan, a.band, (a.x, a.y), (r.x, r.y))
                        .into_iter()
                        .find(|c| c.loss_db >= 10.0)
                        .map(|c| c.t as f32);
                    first_heavy.unwrap_or(0.7).max(0.08)
                } else {
                    1.0
                };
                Some(Pulse { from: (a.x, a.y), to: (r.x, r.y), stop, level: s.verdict.rank() as u8 })
            })
            .collect();
        self.fix_dirty = true;
        self.fix_at = now();
        self.render_verdict();
        self.render_room_chips();
        self.render_room_list();
        self.render_graph();
        self.render_compare();
    }

    /// The fix search is slow-ish (several full coverage maps): run it once things settle.
    pub fn maybe_compute_fix(&mut self, t: f64) {
        if self.fix_dirty && !self.dragging() && self.room_drag.is_none() && t - self.fix_at > 250.0 {
            self.fix = suggest_fix(&self.plan, &self.cov);
            self.fix_dirty = false;
            self.render_verdict();
        }
    }

    pub fn apply_fix(&mut self) {
        if self.fix_dirty {
            self.fix = suggest_fix(&self.plan, &self.cov);
            self.fix_dirty = false;
        }
        let Some(f) = self.fix.clone() else { return };
        let text = f.text(&self.plan, self.ko);
        self.snapshot();
        f.apply(&mut self.plan);
        self.selected = match f {
            Fix::AddMesh { .. } => Some(self.plan.aps.len() - 1),
            Fix::MoveAp { idx, .. } | Fix::Band { idx, .. } => Some(idx),
        };
        self.sync_inputs();
        self.recompute();
        self.msg(&fmt(self.tr("fix_applied"), &[("f", text)]));
    }

    pub fn render_verdict(&self) {
        let whole = whole_home(&self.stats);
        let word: Element = el("v-word");
        let _ = word.set_attribute("class", &format!("v-word{}", whole.map(|v| format!(" v{}", v.rank())).unwrap_or_default()));
        match whole {
            Some(v) => word.set_inner_html(&format!("{}<span>{}</span>", verdict_icon(v), v.label(self.ko))),
            None => word.set_text_content(Some(self.tr("v_norooms"))),
        }
        let meta = fmt(
            self.tr("v_meta"),
            &[("a", self.plan.aps.len().to_string()), ("r", self.plan.rooms.len().to_string())],
        );
        el::<Element>("v-meta").set_text_content(Some(&meta));
        el::<Element>("v-reason").set_text_content(Some(&self.reason.text(&self.plan, self.ko)));
        let fix_text = if self.fix_dirty && whole.is_some_and(|v| v != Verdict::Stream4k) {
            self.tr("v_fix_wait").to_string()
        } else {
            match (&self.fix, whole) {
                (Some(f), _) => f.text(&self.plan, self.ko),
                (None, Some(Verdict::Stream4k)) => self.tr("v_fix_good").to_string(),
                (None, None) if self.plan.aps.is_empty() => self.tr("v_fix_router").to_string(),
                (None, None) => self.tr("v_fix_rooms").to_string(),
                (None, Some(_)) => self.tr("v_fix_none").to_string(),
            }
        };
        el::<Element>("v-fix-text").set_text_content(Some(&fix_text));
        let ok = self.fix.is_some() && !self.fix_dirty;
        let _ = el::<HtmlElement>("v-apply").toggle_attribute_with_force("disabled", !ok);
    }

    /// One chip per room; the elements are reused so a drag keeps its pointer capture.
    pub fn render_room_chips(&self) {
        let box_: Element = el("chips");
        let n = self.plan.rooms.len();
        if box_.child_element_count() as usize != n {
            box_.set_inner_html(&(0..n).map(|i| format!("<div class=\"rchip\" data-room=\"{i}\"></div>")).collect::<String>());
        }
        let kids = box_.children();
        for (i, r) in self.plan.rooms.iter().enumerate() {
            let Some(c) = kids.item(i as u32) else { continue };
            let v = self.stats.get(i).map(|s| s.verdict).unwrap_or(Verdict::Drops);
            let drag = self.room_drag.as_ref().is_some_and(|d| d.idx == i);
            let _ = c.set_attribute("class", &format!("rchip v{}{}", v.rank(), if drag { " drag" } else { "" }));
            let title = self.stats.get(i).map(|s| format!("{} · {:.0} dBm · SINR {:.0} dB · ~{:.0} Mbps", r.name, s.median_dbm, s.median_sinr, s.mbps));
            let _ = c.set_attribute("title", &title.unwrap_or_default());
            // only touch the children when the content changes (keeps click / dblclick targets alive)
            let sig = format!("{}|{}|{}", r.name, v.rank(), self.ko);
            if c.get_attribute("data-sig").as_deref() != Some(sig.as_str()) {
                c.set_inner_html(&format!("{}<span>{}</span><small>{}</small>", verdict_icon(v), esc(&r.name), v.label(self.ko)));
                let _ = c.set_attribute("data-sig", &sig);
            }
        }
        self.place_chips();
    }

    /// Screen (client CSS px) position of a plan point at height `h` (m) in the current view.
    pub fn cell_to_client(&self, p: P, h: f32) -> Option<(f64, f64)> {
        if self.mode3d {
            let sc = self.scene.as_ref().filter(|s| s.drawn)?;
            let (nx, ny) = math::project(&sc.vp, view::cell_to_world(&self.plan, p.0, p.1, h))?;
            let r = self.canvas3d.get_bounding_client_rect();
            Some((r.left() + (nx as f64 + 1.0) / 2.0 * r.width(), r.top() + (1.0 - ny as f64) / 2.0 * r.height()))
        } else {
            let r = self.canvas.get_bounding_client_rect();
            if r.width() <= 0.0 {
                return None;
            }
            Some((r.left() + p.0 / self.plan.width as f64 * r.width(), r.top() + p.1 / self.plan.height as f64 * r.height()))
        }
    }

    /// Plan point under a client position, on the horizontal plane at height `h` (3D). None off the plan.
    pub fn client_to_cell(&self, x: f64, y: f64, h: f32) -> Option<P> {
        let (w, hh) = (self.plan.width as f64, self.plan.height as f64);
        let c = if self.mode3d {
            let sc = self.scene.as_ref().filter(|s| s.drawn)?;
            let r = self.canvas3d.get_bounding_client_rect();
            let (nx, ny) = view::to_ndc(x - r.left(), y - r.top(), r.width(), r.height());
            view::world_to_cell(&self.plan, view::floor_pick(&sc.inv_vp, nx, ny, h)?)
        } else {
            let r = self.canvas.get_bounding_client_rect();
            ((x - r.left()) / r.width().max(1.0) * w, (y - r.top()) / r.height().max(1.0) * hh)
        };
        ((0.0..=w).contains(&c.0) && (0.0..=hh).contains(&c.1)).then_some(c)
    }

    /// Moves the chips to their labels (every 3D frame, every 2D render).
    pub fn place_chips(&self) {
        let kids = el::<Element>("chips").children();
        for (i, r) in self.plan.rooms.iter().enumerate() {
            let Some(c) = kids.item(i as u32).and_then(|c| c.dyn_into::<HtmlElement>().ok()) else { continue };
            match self.cell_to_client((r.x, r.y), CHIP_H) {
                Some((x, y)) => {
                    let _ = c.style().set_property("transform", &format!("translate({x:.1}px,{y:.1}px) translate(-50%,-100%) translateY(-6px)"));
                    let _ = c.class_list().remove_1("off");
                }
                None => {
                    let _ = c.class_list().add_1("off");
                }
            }
        }
    }

    // ---------- room label drag / rename / delete ----------

    pub fn chip_down(&mut self, idx: usize, x: f64, y: f64) {
        if idx >= self.plan.rooms.len() {
            return;
        }
        if self.tool == Tool::Erase {
            self.snapshot();
            self.plan.rooms.remove(idx);
            return self.update_rooms();
        }
        let r = &self.plan.rooms[idx];
        let anchor = self.cell_to_client((r.x, r.y), CHIP_H).unwrap_or((x, y));
        self.room_drag = Some(RoomDrag { idx, grab: (x - anchor.0, y - anchor.1), start: (x, y), moved: false });
        self.render_room_chips();
    }

    pub fn chip_move(&mut self, x: f64, y: f64) {
        let Some(d) = &self.room_drag else { return };
        let (idx, grab, start, moved) = (d.idx, d.grab, d.start, d.moved);
        if !moved && (x - start.0).hypot(y - start.1) < 3.0 {
            return;
        }
        let Some(p) = self.client_to_cell(x - grab.0, y - grab.1, CHIP_H) else { return };
        if !moved {
            self.snapshot();
        }
        if let Some(d) = &mut self.room_drag {
            d.moved = true;
        }
        if let Some(r) = self.plan.rooms.get_mut(idx) {
            r.x = rooms::clampf(p.0, 0.0, self.plan.width as f64);
            r.y = rooms::clampf(p.1, 0.0, self.plan.height as f64);
        }
        self.update_rooms();
        self.render();
    }

    pub fn chip_up(&mut self) {
        if self.room_drag.take().is_some_and(|d| d.moved) {
            self.save();
        }
        self.render_room_chips();
    }

    pub fn rename_room(&mut self, idx: usize, name: &str) {
        let name: String = name.trim().chars().take(rooms::MAX_ROOM_NAME).collect();
        if name.is_empty() || self.plan.rooms.get(idx).is_none_or(|r| r.name == name) {
            return self.render_room_list_force();
        }
        self.snapshot();
        self.plan.rooms[idx].name = name;
        self.update_rooms();
        self.save();
    }

    pub fn rename_prompt(&mut self, idx: usize) {
        let Some(cur) = self.plan.rooms.get(idx).map(|r| r.name.clone()) else { return };
        let ans = win().prompt_with_message_and_default(self.tr("room_rename"), &cur).ok().flatten();
        if let Some(n) = ans {
            self.rename_room(idx, &n);
        }
    }

    pub fn delete_room(&mut self, idx: usize) {
        if idx < self.plan.rooms.len() {
            self.snapshot();
            self.plan.rooms.remove(idx);
            self.update_rooms();
            self.save();
        }
    }

    fn render_room_list_force(&self) {
        let rows: String = self
            .plan
            .rooms
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let v = self.stats.get(i).map(|s| s.verdict).unwrap_or(Verdict::Drops);
                format!(
                    "<div class=\"rrow\"><i class=\"dot\" style=\"background:{}\"></i><input data-room=\"{i}\" value=\"{}\" maxlength=\"{}\" aria-label=\"{}\"><button class=\"btn danger\" data-del=\"{i}\" aria-label=\"{}\">×</button></div>",
                    hex_of(v),
                    esc(&r.name),
                    rooms::MAX_ROOM_NAME,
                    self.tr("room_name"),
                    self.tr("wp_del"),
                )
            })
            .collect();
        let html = if rows.is_empty() { format!("<p class=\"note\">{}</p>", self.tr("room_none")) } else { rows };
        el::<Element>("room-list").set_inner_html(&html);
    }

    /// Room list in the parts tab (left alone while one of its names is being edited).
    pub fn render_room_list(&self) {
        let editing = doc().active_element().is_some_and(|e| e.closest("#room-list").ok().flatten().is_some());
        if !editing {
            self.render_room_list_force();
        }
    }

    // ---------- parts palette ----------

    pub fn render_palette(&self) {
        let walls: String = Material::ALL
            .iter()
            .map(|&m| {
                format!(
                    "<button class=\"part\" data-part=\"wall:{}\"><i style=\"background:{}\"></i>{}</button>",
                    m.idx(),
                    view::hex(view::material_style(m).0),
                    self.tr(crate::mat_key(m))
                )
            })
            .collect();
        el::<Element>("pal-walls").set_inner_html(&walls);
        let rooms: String = ROOM_NAMES
            .iter()
            .map(|(ko, en)| {
                let label = if self.ko { *ko } else { *en };
                format!("<button class=\"part\" data-part=\"room:{ko}\" title=\"{ko}\"><span class=\"pi\">#</span>{label}</button>")
            })
            .collect();
        el::<Element>("pal-rooms").set_inner_html(&rooms);
        let presets: String = rooms::presets()
            .iter()
            .enumerate()
            .map(|(i, p)| format!("<button class=\"btn\" data-preset=\"{i}\">{}</button>", esc(&p.name)))
            .collect();
        el::<Element>("preset-list").set_inner_html(&presets);
        el::<Element>("start-presets").set_inner_html(&presets);
    }

    fn part_label(&self, p: &Part) -> String {
        match p {
            Part::Router(i) => ROUTERS[(*i).min(ROUTERS.len() - 1)].0.to_string(),
            Part::Mesh => self.tr("pal_mesh_chip").to_string(),
            Part::Wall(m) => self.tr(crate::mat_key(*m)).to_string(),
            Part::Room(n) => n.clone(),
        }
    }

    pub fn pal_down(&mut self, part: Part, x: f64, y: f64) {
        self.pal = Some(PalDrag { part, start: (x, y), moved: false, cell: None });
    }

    pub fn pal_move(&mut self, x: f64, y: f64) {
        let Some(d) = &self.pal else { return };
        let moved = d.moved || (x - d.start.0).hypot(y - d.start.1) > 6.0;
        let g = DROP_GRID_M / self.plan.cell_m.max(1e-3);
        let cell = self.client_to_cell(x, y, 0.0).map(|c| {
            let s = |v: f64, hi: f64| rooms::clampf((v / g).round() * g, 0.5, hi - 0.5);
            (s(c.0, self.plan.width as f64), s(c.1, self.plan.height as f64))
        });
        let label = self.part_label(&d.part);
        if let Some(d) = &mut self.pal {
            d.moved = moved;
            d.cell = cell;
        }
        let ghost: HtmlElement = el("ghost");
        let at = cell.and_then(|c| self.cell_to_client(c, 0.0));
        let _ = ghost.class_list().toggle_with_force("show", moved && at.is_some());
        if let (true, Some((gx, gy))) = (moved, at) {
            ghost.set_text_content(Some(&label));
            let _ = ghost.style().set_property("transform", &format!("translate({gx:.1}px,{gy:.1}px) translate(-50%,-50%)"));
        }
    }

    pub fn pal_up(&mut self) {
        let _ = el::<Element>("ghost").class_list().remove_1("show");
        let Some(d) = self.pal.take() else { return };
        match (d.moved, d.cell) {
            (false, _) => self.place_part(d.part, None),
            (true, Some(c)) => self.place_part(d.part, Some(c)),
            (true, None) => {} // dropped outside the plan
        }
    }

    /// Adds a part at `at` (cells), or in a sensible free spot. One undo step.
    pub fn place_part(&mut self, part: Part, at: Option<P>) {
        let (w, h) = (self.plan.width as f64, self.plan.height as f64);
        let clamp = |p: P| (rooms::clampf(p.0, 0.0, w - 0.01), rooms::clampf(p.1, 0.0, h - 0.01));
        match part {
            Part::Router(i) => {
                let (_, band, tx, gain, ch) = ROUTERS[i.min(ROUTERS.len() - 1)];
                self.snapshot();
                if self.plan.aps.is_empty() {
                    let p = clamp(at.unwrap_or_else(|| self.router_spot()));
                    self.plan.aps.push(Ap { x: p.0, y: p.1, band, tx_dbm: tx, gain_dbi: gain, channel: ch });
                } else {
                    let a = &mut self.plan.aps[0];
                    (a.band, a.tx_dbm, a.gain_dbi, a.channel) = (band, tx, gain, ch);
                    if let Some(p) = at {
                        (a.x, a.y) = clamp(p);
                    }
                }
                self.selected = Some(0);
            }
            Part::Mesh => {
                let Some(first) = self.plan.aps.first().cloned() else { return self.place_part(Part::Router(0), at) };
                if self.plan.aps.len() >= 64 {
                    return;
                }
                let p = at.or_else(|| mesh_search(&self.plan, &self.cov).map(|(a, _)| (a.x, a.y))).unwrap_or_else(|| free_spot(&self.plan));
                let p = clamp(p);
                self.snapshot();
                let channel = free_channel(&self.plan, first.band);
                self.plan.aps.push(Ap { x: p.0, y: p.1, channel, ..first });
                self.selected = Some(self.plan.aps.len() - 1);
            }
            Part::Wall(m) => {
                self.set_material(m);
                if at.is_none() && self.tool == Tool::Select && !self.sel_walls.is_empty() {
                    return self.set_sel_material(m);
                }
                let c = clamp(at.unwrap_or_else(|| free_spot(&self.plan)));
                let half = (1.0 / self.plan.cell_m.max(1e-3)).min(w / 2.0);
                let (x1, x2) = (rooms::clampf(c.0 - half, 0.0, w), rooms::clampf(c.0 + half, 0.0, w));
                self.snapshot();
                self.plan.walls.push(wifi_core::Wall { x1, y1: c.1, x2, y2: c.1, material: m });
                let i = self.plan.walls.len() - 1;
                self.set_tool(Tool::Select);
                self.sel_walls = vec![i];
            }
            Part::Room(name) => {
                if self.plan.rooms.len() >= rooms::MAX_ROOMS {
                    return;
                }
                let mut n = name.clone();
                let mut k = 2;
                while self.plan.rooms.iter().any(|r| r.name == n) {
                    n = format!("{name} {k}");
                    k += 1;
                }
                let p = clamp(at.unwrap_or_else(|| free_spot(&self.plan)));
                self.snapshot();
                self.plan.rooms.push(Room::at(&n, p.0, p.1));
            }
        }
        self.sync_inputs();
        self.recompute();
    }

    /// Where a beginner's first router goes: the middle of the rooms (or of the walls / plan).
    fn router_spot(&self) -> P {
        let pts: Vec<P> = if self.plan.rooms.is_empty() {
            self.plan.walls.iter().flat_map(|w| [(w.x1, w.y1), (w.x2, w.y2)]).collect()
        } else {
            self.plan.rooms.iter().map(|r| (r.x, r.y)).collect()
        };
        if pts.is_empty() {
            return (self.plan.width as f64 / 2.0, self.plan.height as f64 / 2.0);
        }
        let n = pts.len() as f64;
        (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n)
    }

    // ---------- graph + compare ----------

    pub fn render_graph(&self) {
        let (lo, hi) = (-95.0f64, -30.0f64);
        let (w, left, row) = (320.0, 64.0, 24.0);
        let n = self.stats.len();
        let hgt = 26.0 + row * n.max(1) as f64 + 8.0;
        let x = |d: f64| left + (rooms::clampf(d, lo, hi) - lo) / (hi - lo) * (w - left - 8.0);
        let mut s = format!("<svg viewBox=\"0 0 {w} {hgt}\" role=\"img\" aria-label=\"{}\">", self.tr("graph_title"));
        for (i, st) in self.stats.iter().enumerate() {
            let y = 20.0 + i as f64 * row;
            let name = esc(&st.name);
            s += &format!(
                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"#94a3b8\" font-size=\"11\" text-anchor=\"end\">{name}</text>",
                left - 6.0,
                y + 13.0
            );
            s += &format!(
                "<rect x=\"{left}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"16\" rx=\"4\" fill=\"{}\"><title>{name} {:.0} dBm</title></rect>",
                (x(st.median_dbm) - left).max(1.0),
                hex_of(st.verdict),
                st.median_dbm
            );
            s += &format!(
                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"#04121c\" font-size=\"10.5\" font-weight=\"700\">{:.0}</text>",
                left + 4.0,
                y + 12.0,
                st.median_dbm
            );
        }
        let bottom = 20.0 + row * n.max(1) as f64;
        for (t, col, label) in [(rooms::STREAM_4K_DBM, "#4ade80", "-67 4K"), (rooms::VIDEO_CALL_DBM, "#fbbf24", "-75")] {
            let xx = x(t);
            s += &format!(
                "<line x1=\"{xx:.1}\" x2=\"{xx:.1}\" y1=\"14\" y2=\"{bottom:.1}\" stroke=\"{col}\" stroke-dasharray=\"4 3\" stroke-width=\"1.5\"/><text x=\"{xx:.1}\" y=\"10\" fill=\"{col}\" font-size=\"10\" text-anchor=\"middle\">{label}</text>"
            );
        }
        if n == 0 {
            s += &format!("<text x=\"{}\" y=\"34\" fill=\"#64748b\" font-size=\"11\" text-anchor=\"middle\">{}</text>", w / 2.0, self.tr("room_none"));
        }
        s += "</svg>";
        el::<Element>("graph").set_inner_html(&s);
        let stats = if self.plan.aps.is_empty() {
            format!("<p class=\"note\">{}</p>", self.tr("need_ap"))
        } else {
            let sc = score(&self.cov);
            fmt(
                self.tr("graph_cov"),
                &[
                    ("m", format!("{:.0}", sc.median_dbm)),
                    ("p", format!("{:.0}", sc.frac_below_70 * 100.0)),
                    ("a", self.plan.aps.len().to_string()),
                    ("ms", format!("{:.0}", self.ms)),
                ],
            )
        };
        el::<Element>("stats").set_inner_html(&stats);
    }

    pub fn pin(&mut self) {
        self.pinned = Some(Pinned { plan: self.plan.clone(), stats: self.stats.clone() });
        self.render_compare();
        self.msg(self.tr("pinned"));
    }

    pub fn render_compare(&self) {
        let _ = el::<HtmlElement>("unpin").toggle_attribute_with_force("disabled", self.pinned.is_none());
        let _ = el::<HtmlElement>("csv").toggle_attribute_with_force("disabled", self.pinned.is_none());
        let Some(pin) = &self.pinned else {
            el::<Element>("compare").set_inner_html(&format!("<p class=\"note\">{}</p>", self.tr("cmp_empty")));
            return;
        };
        let label = |v: Option<Verdict>| match v {
            Some(v) => format!("<b class=\"vt{}\">{}</b>", v.rank(), v.label(self.ko)),
            None => "—".into(),
        };
        let (va, vb) = (whole_home(&pin.stats), whole_home(&self.stats));
        let mut html = format!(
            "<p class=\"sum\">{} A {} → {} {}</p><p class=\"sum\">AP A {} → {} {}</p>",
            self.tr("v_title"),
            label(va),
            self.tr("cmp_now"),
            label(vb),
            pin.plan.aps.len(),
            self.tr("cmp_now"),
            self.plan.aps.len()
        );
        html += &format!("<table><tr><th>{}</th><th>A</th><th>{}</th></tr>", self.tr("cmp_room"), self.tr("cmp_now"));
        for r in compare(&pin.stats, &self.stats) {
            let cells = |s: &Option<RoomStat>, o: &Option<RoomStat>| -> String {
                let Some(s) = s else { return "<td>—</td>".into() };
                let chg = |d: bool| if d { " class=\"chg\"" } else { "" };
                let (dv, dd, ds, dm) = match o {
                    Some(o) => (
                        o.verdict != s.verdict,
                        (o.median_dbm - s.median_dbm).abs() >= 1.0,
                        (o.median_sinr - s.median_sinr).abs() >= 1.0,
                        (o.mbps - s.mbps).abs() >= 1.0,
                    ),
                    None => (true, true, true, true),
                };
                format!(
                    "<td><span{}><b class=\"vt{}\">{}</b></span><span{}>{:.0} dBm</span><span{}>SINR {:.0} dB</span><span{}>~{:.0} Mbps</span></td>",
                    chg(dv),
                    s.verdict.rank(),
                    s.verdict.label(self.ko),
                    chg(dd),
                    s.median_dbm,
                    chg(ds),
                    s.median_sinr,
                    chg(dm),
                    s.mbps
                )
            };
            html += &format!("<tr><td>{}</td>{}{}</tr>", esc(&r.name), cells(&r.a, &r.b), cells(&r.b, &r.a));
        }
        html += "</table>";
        el::<Element>("compare").set_inner_html(&html);
    }

    pub fn export_csv(&self) {
        let Some(pin) = &self.pinned else { return self.msg(self.tr("cmp_empty")) };
        let rows = compare(&pin.stats, &self.stats);
        let mut csv = String::from("\u{feff}");
        csv += &compare_csv(&rows, self.ko);
        let wv = |s: &[RoomStat]| whole_home(s).map(|v| v.label(self.ko)).unwrap_or("");
        csv += &format!("\"whole_home\",\"{}\",,,,\"{}\",,,\n", wv(&pin.stats), wv(&self.stats));
        csv += &format!("\"ap_count\",{},,,,{},,,\n", pin.plan.aps.len(), self.plan.aps.len());
        let parts = js_sys::Array::of1(&JsValue::from_str(&csv));
        let bag = BlobPropertyBag::new();
        bag.set_type("text/csv;charset=utf-8");
        let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &bag) else { return };
        let Ok(url) = Url::create_object_url_with_blob(&blob) else { return };
        if let Ok(a) = doc().create_element("a").map(|a| a.unchecked_into::<HtmlAnchorElement>()) {
            a.set_href(&url);
            a.set_download("wifi-compare.csv");
            let _ = doc().body().map(|b| b.append_child(&a));
            a.click();
            a.remove();
        }
        let _ = Url::revoke_object_url(&url);
    }

    pub fn ghosts(&self) -> Vec<P> {
        self.pinned.as_ref().map(|p| p.plan.aps.iter().map(|a| (a.x, a.y)).collect()).unwrap_or_default()
    }

    // ---------- tabs + bottom sheet ----------

    pub fn set_tab(&self, tab: &str) {
        for sel in ["#tabs [data-tab]", "#panel-scroll [data-pane]"] {
            let nodes = doc().query_selector_all(sel).unwrap();
            for i in 0..nodes.length() {
                let Some(e) = nodes.get(i).and_then(|n| n.dyn_into::<Element>().ok()) else { continue };
                let on = e.get_attribute("data-tab").or_else(|| e.get_attribute("data-pane")).as_deref() == Some(tab);
                let _ = e.class_list().toggle_with_force("active", on);
                if e.has_attribute("data-tab") {
                    let _ = e.set_attribute("aria-selected", if on { "true" } else { "false" });
                }
            }
        }
    }

    // ---------- verification hook ----------

    /// Screen coordinates (client CSS px) for a named gesture in the current view.
    pub fn probe(&self, name: &str) -> Option<((f64, f64), (f64, f64))> {
        match name {
            "ap-move" => {
                let ap = self.plan.aps.first()?;
                let (w, h) = (self.plan.width as f64, self.plan.height as f64);
                let goal = worst_room(&self.stats).and_then(|i| self.plan.rooms.get(i)).map(|r| (r.x, r.y)).unwrap_or((w / 2.0, h / 2.0));
                let (mut dx, mut dy) = (goal.0 - ap.x, goal.1 - ap.y);
                if dx.hypot(dy) < 1e-6 {
                    (dx, dy) = (w / 2.0 - ap.x + 1e-3, h / 2.0 - ap.y);
                }
                let len = dx.hypot(dy).max(1e-9);
                let step = 2.0 / self.plan.cell_m.max(1e-3);
                let target = (rooms::clampf(ap.x + dx / len * step, 0.5, w - 0.5), rooms::clampf(ap.y + dy / len * step, 0.5, h - 0.5));
                let canvas: Element = if self.mode3d { self.canvas3d.clone().into() } else { self.canvas.clone().into() };
                let hits = |p: (f64, f64)| doc().element_from_point(p.0 as f32, p.1 as f32).is_some_and(|e| e == canvas);
                // the device body, its floor footprint, then small offsets: first one not covered by a chip or card
                let mut cands = Vec::new();
                if self.mode3d {
                    cands.extend(self.cell_to_client((ap.x, ap.y), 0.0));
                    cands.extend(self.cell_to_client((ap.x, ap.y), crate::scene::AP_H));
                } else {
                    cands.extend(self.cell_to_client((ap.x, ap.y), 0.0));
                }
                let base = *cands.first()?;
                for (ox, oy) in [(0.0, 6.0), (6.0, 0.0), (-6.0, 0.0), (0.0, -6.0)] {
                    cands.push((base.0 + ox, base.1 + oy));
                }
                let from = cands.iter().copied().find(|p| hits(*p)).unwrap_or(base);
                // where the pointer must end: the 3D AP drag follows the floor under the cursor
                let to = self.cell_to_client(target, 0.0)?;
                Some((from, to))
            }
            "room-move" => {
                let r = self.plan.rooms.first()?;
                let chip = el::<Element>("chips").children().item(0)?;
                let rect = chip.get_bounding_client_rect();
                let from = (rect.left() + rect.width() / 2.0, rect.top() + rect.height() / 2.0);
                let one = 1.0 / self.plan.cell_m.max(1e-3);
                let w = self.plan.width as f64;
                let nx = if r.x + one <= w - 0.5 { r.x + one } else { r.x - one };
                let a0 = self.cell_to_client((r.x, r.y), CHIP_H)?;
                let a1 = self.cell_to_client((nx, r.y), CHIP_H)?;
                Some((from, (from.0 + a1.0 - a0.0, from.1 + a1.1 - a0.1)))
            }
            _ => None,
        }
    }
}

/// Probe result: a plain object `{from, to}` whose `toString()` is its JSON (so both
/// `r.from` and `JSON.parse(r)` work).
pub fn probe_value(r: Option<((f64, f64), (f64, f64))>) -> JsValue {
    let Some(((fx, fy), (tx, ty))) = r.filter(|(a, b)| [a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite())) else {
        return JsValue::NULL;
    };
    let o = js_sys::Object::new();
    let arr = |x: f64, y: f64| js_sys::Array::of2(&x.round().into(), &y.round().into());
    let _ = js_sys::Reflect::set(&o, &"from".into(), &arr(fx, fy));
    let _ = js_sys::Reflect::set(&o, &"to".into(), &arr(tx, ty));
    let json = format!("{{\"from\":[{:.0},{:.0}],\"to\":[{:.0},{:.0}]}}", fx.round(), fy.round(), tx.round(), ty.round());
    let f = Closure::<dyn Fn() -> String>::new(move || json.clone()).into_js_value();
    let desc = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&desc, &"value".into(), &f);
    let _ = js_sys::Reflect::set(&desc, &"enumerable".into(), &JsValue::FALSE);
    let _ = js_sys::Object::define_property(&o, &"toString".into(), &desc);
    o.into()
}

/// Sheet drag on phones: follows the finger, snaps open / closed on release; a tap toggles.
pub struct SheetDrag {
    pub y0: f64,
    pub base: f64,
    pub moved: bool,
}

pub fn sheet_closed_offset() -> f64 {
    let panel: HtmlElement = el("panel");
    (panel.offset_height() as f64 - 66.0).max(0.0)
}

pub fn sheet_down(y: f64) -> SheetDrag {
    let base = if has_body_class("panel-open") { 0.0 } else { sheet_closed_offset() };
    let _ = el::<Element>("panel").class_list().add_1("dragging");
    SheetDrag { y0: y, base, moved: false }
}

pub fn sheet_move(d: &mut SheetDrag, y: f64) {
    let dy = y - d.y0;
    if dy.abs() > 4.0 {
        d.moved = true;
    }
    if d.moved {
        let off = rooms::clampf(d.base + dy, 0.0, sheet_closed_offset());
        let _ = el::<HtmlElement>("panel").style().set_property("transform", &format!("translateY({off:.0}px)"));
    }
}

/// Returns the new open state.
pub fn sheet_up(d: SheetDrag, y: f64) -> bool {
    let panel: HtmlElement = el("panel");
    let _ = panel.class_list().remove_1("dragging");
    let _ = panel.style().remove_property("transform");
    let open = if d.moved {
        let off = d.base + (y - d.y0);
        off < sheet_closed_offset() / 2.0
    } else {
        !has_body_class("panel-open")
    };
    body_class("panel-open", open);
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_room_names() {
        assert_eq!(esc("<img src=x onerror=\"a\">&'"), "&lt;img src=x onerror=&quot;a&quot;&gt;&amp;&#39;");
        assert_eq!(esc("안방"), "안방");
    }

    #[test]
    fn parses_palette_parts() {
        assert_eq!(Part::parse("ap:2"), Some(Part::Router(2)));
        assert_eq!(Part::parse("ap:9"), None);
        assert_eq!(Part::parse("mesh"), Some(Part::Mesh));
        assert_eq!(Part::parse("wall:4"), Some(Part::Wall(Material::Concrete)));
        assert_eq!(Part::parse("wall:7"), None);
        assert_eq!(Part::parse("room:거실"), Some(Part::Room("거실".into())));
        assert_eq!(Part::parse("room:"), None);
        assert_eq!(Part::parse("x"), None);
        for (ko, _) in ROOM_NAMES {
            assert!(matches!(Part::parse(&format!("room:{ko}")), Some(Part::Room(_))));
        }
    }
}
