use wifi_core::rooms::*;
use wifi_core::*;

fn stats(p: &Plan) -> Vec<RoomStat> {
    room_stats(p, &coverage(p))
}

fn preset(name: &str) -> Plan {
    presets().into_iter().find(|p| p.name == name).unwrap()
}

#[test]
#[ignore]
fn print_presets() {
    for p in presets() {
        let t0 = std::time::Instant::now();
        let cov = coverage(&p);
        let st = room_stats(&p, &cov);
        println!("== {} ({:?})", p.name, t0.elapsed());
        for s in &st {
            println!("  {:8} {:7.1} dBm  SINR {:5.1}  {:5.0} Mbps  {}", s.name, s.median_dbm, s.median_sinr, s.mbps, s.verdict.ko());
        }
        let r = reason(&p, &st);
        println!("  reason: {}", r.text(&p, true));
        let t0 = std::time::Instant::now();
        let f = suggest_fix(&p, &cov);
        println!("  fix: {:?} -> {:?} ({:?})", f.as_ref().map(|f| f.text(&p, true)), f, t0.elapsed());
        if let Some(f) = f {
            let mut q = p.clone();
            f.apply(&mut q);
            println!("  after: {:?}", whole_home(&stats(&q)).map(|v| v.ko()));
        }
    }
}

#[test]
fn each_preset_matches_the_verdict_in_its_name() {
    let names: Vec<String> = presets().into_iter().map(|p| p.name).collect();
    assert_eq!(names, [PRESET_STUDIO, PRESET_CORNER, PRESET_CENTRE, PRESET_MESH]);
    for p in presets() {
        let want = expected_verdict(&p.name).unwrap();
        let st = stats(&p);
        assert!(st.len() >= 2, "{}", p.name);
        assert_eq!(whole_home(&st), Some(want), "{}: {:?}", p.name, st);
        // every preset survives a JSON round trip
        assert_eq!(Plan::from_json(&p.to_json()).unwrap(), p);
    }
}

#[test]
fn studio_preset_streams_4k() {
    assert_eq!(whole_home(&stats(&preset(PRESET_STUDIO))), Some(Verdict::Stream4k));
}

#[test]
fn corner_router_preset_drops() {
    assert_eq!(whole_home(&stats(&preset(PRESET_CORNER))), Some(Verdict::Drops));
}

#[test]
fn centre_router_preset_is_video_call_grade() {
    assert_eq!(whole_home(&stats(&preset(PRESET_CENTRE))), Some(Verdict::VideoCall));
}

#[test]
fn router_plus_mesh_preset_streams_4k() {
    let p = preset(PRESET_MESH);
    assert_eq!(p.aps.len(), 2);
    assert_ne!(p.aps[0].channel, p.aps[1].channel, "mesh node must not share the router's channel");
    assert_eq!(whole_home(&stats(&p)), Some(Verdict::Stream4k));
}

#[test]
fn verdict_thresholds() {
    assert_eq!(verdict(-67.0, 20.0), Verdict::Stream4k);
    assert_eq!(verdict(-67.1, 30.0), Verdict::VideoCall);
    assert_eq!(verdict(-60.0, 19.9), Verdict::VideoCall);
    assert_eq!(verdict(-75.0, 10.0), Verdict::VideoCall);
    assert_eq!(verdict(-75.1, 30.0), Verdict::Drops);
    assert_eq!(verdict(-50.0, 9.9), Verdict::Drops);
    assert_eq!(verdict(f64::NAN, f64::NAN), Verdict::Drops);
    assert_eq!(Verdict::Stream4k.ko(), "4K 스트리밍 됨");
    assert_eq!(Verdict::VideoCall.ko(), "화상회의 정도");
    assert_eq!(Verdict::Drops.ko(), "끊김");
    assert!(Verdict::Drops < Verdict::VideoCall && Verdict::VideoCall < Verdict::Stream4k);
    // the 4K threshold maps to a PHY rate of at least ~50 Mbps on every band
    for b in Band::ALL {
        assert!(approx_phy_mbps(STREAM_4K_DBM, STREAM_4K_SINR, b) >= 50.0, "{b:?}");
        assert!(approx_mbps(STREAM_4K_DBM, STREAM_4K_SINR, b) > approx_mbps(VIDEO_CALL_DBM, VIDEO_CALL_SINR, b));
    }
    assert_eq!(approx_mbps(-90.0, 40.0, Band::G5), 0.0);
}

#[test]
fn worst_room_reason_picks_the_right_room() {
    let p = preset(PRESET_CORNER);
    let st = stats(&p);
    let wi = worst_room(&st).unwrap();
    // router sits in the 현관 corner (bottom right): the far top-left 안방 is worst
    assert_eq!(st[wi].name, "안방", "{st:?}");
    let r = reason(&p, &st);
    assert_eq!(r.room, Some(wi));
    assert!(matches!(r.kind, ReasonKind::Walls { .. }), "{:?}", r.kind);
    assert!(!r.culprits.is_empty());
    let text = r.text(&p, true);
    assert!(text.starts_with("안방까지 "), "{text}");
    assert!(text.ends_with("신호가 약해요"), "{text}");
    // plain words: no symbols
    assert!(!text.chars().any(|c| "()[]{}<>/\\|*#@%=+~^-:;!?".contains(c)), "{text}");
    // all good: no culprits
    let good = preset(PRESET_STUDIO);
    let r = reason(&good, &stats(&good));
    assert_eq!(r.kind, ReasonKind::AllGood);
    assert!(r.culprits.is_empty());
}

#[test]
fn fix_suggestion_improves_the_worst_room() {
    for name in [PRESET_CORNER, PRESET_CENTRE] {
        let p = preset(name);
        let cov = coverage(&p);
        let before = stats(&p);
        let fix = suggest_fix(&p, &cov).unwrap_or_else(|| panic!("no fix for {name}"));
        let text = fix.text(&p, true);
        assert!(text.ends_with("옮기세요") || text.ends_with("추가하세요") || text.ends_with("연결"), "{text}");
        let mut q = p.clone();
        fix.apply(&mut q);
        let after = stats(&q);
        let (kb, ka) = (key_of(&before), key_of(&after));
        assert!(
            ka.worst > kb.worst || (ka.worst == kb.worst && (ka.sum > kb.sum || ka.worst_dbm > kb.worst_dbm)),
            "{name}: {kb:?} -> {ka:?} via {fix:?}"
        );
    }
    // nothing to fix when everything already streams 4K
    let p = preset(PRESET_STUDIO);
    assert_eq!(suggest_fix(&p, &coverage(&p)), None);
}

#[test]
fn mesh_node_search_finds_a_useful_spot() {
    let p = preset(PRESET_CENTRE);
    let cov = coverage(&p);
    let (node, key) = mesh_search(&p, &cov).unwrap();
    assert_ne!(node.channel, p.aps[0].channel);
    assert!(node.x > 0.0 && node.x < p.width as f64 && node.y > 0.0 && node.y < p.height as f64);
    // on a free floor spot: not on top of a wall
    assert!(p.walls.iter().all(|w| edit::dist_to_wall(w, (node.x, node.y)) * p.cell_m >= 0.29));
    let before = key_of(&stats(&p));
    assert!(key.worst > before.worst, "{before:?} -> {key:?}");
    let mut q = p.clone();
    Fix::AddMesh { ap: node }.apply(&mut q);
    assert_eq!(q.aps.len(), 2);
    assert_eq!(key_of(&stats(&q)), key);
}

#[test]
fn compare_reports_per_room_deltas() {
    let a = stats(&preset(PRESET_CORNER));
    let b = stats(&preset(PRESET_MESH));
    let rows = compare(&a, &b);
    assert_eq!(rows.len(), a.len());
    let anbang = rows.iter().find(|r| r.name == "안방").unwrap();
    assert!(anbang.verdict_changed());
    assert!(anbang.dbm_delta().unwrap() > 10.0, "{anbang:?}");
    // a room only in B shows up at the end, without an A side
    let mut b2 = b.clone();
    b2.push(RoomStat { name: "다락".into(), ..b[0].clone() });
    let rows = compare(&a, &b2);
    assert_eq!(rows.last().unwrap().name, "다락");
    assert!(rows.last().unwrap().a.is_none() && rows.last().unwrap().dbm_delta().is_none());
    let csv = compare_csv(&rows, true);
    assert!(csv.starts_with("room,verdict_a"));
    assert_eq!(csv.lines().count(), rows.len() + 1);
    assert!(csv.contains("\"안방\",\"끊김\""), "{csv}");
}

#[test]
fn csv_quotes_hostile_room_names() {
    let s = RoomStat { name: "=HYPERLINK(\"x\")".into(), median_dbm: -60.0, median_sinr: 30.0, mbps: 100.0, verdict: Verdict::Stream4k, ap: Some(0) };
    let csv = compare_csv(&compare(std::slice::from_ref(&s), std::slice::from_ref(&s)), false);
    assert!(csv.contains("\"'=HYPERLINK(\"\"x\"\")\""), "{csv}");
}

#[test]
fn old_json_without_rooms_still_loads() {
    let old = r#"{"name":"old","width":40,"height":30,"cell_m":0.1,
        "walls":[{"x1":1,"y1":1,"x2":39,"y2":1,"material":"concrete"}],
        "aps":[{"x":20.5,"y":15.5,"band":"5","tx_dbm":20.0,"gain_dbi":3.0}]}"#;
    let p = Plan::from_json(old).unwrap();
    assert!(p.rooms.is_empty());
    assert_eq!(p.aps[0].channel, 1);
    // no rooms: no verdict, no fix, never a panic
    let cov = coverage(&p);
    assert!(room_stats(&p, &cov).is_empty());
    assert_eq!(whole_home(&[]), None);
    assert_eq!(suggest_fix(&p, &cov), None);
    assert_eq!(reason(&p, &[]).kind, ReasonKind::NoRooms);
    // and the existing examples still parse (now with rooms)
    for src in [include_str!("../../../examples/apartment.json"), include_str!("../../../examples/office.json")] {
        let p = Plan::from_json(src).unwrap();
        assert!(!p.rooms.is_empty());
        assert_eq!(room_stats(&p, &coverage(&p)).len(), p.rooms.len());
    }
}

#[test]
fn rooms_are_validated_and_extreme_values_never_panic() {
    let mut p = preset(PRESET_STUDIO);
    p.rooms[0].x = f64::NAN;
    assert!(Plan::from_json(&serde_json::to_string(&p).unwrap().replace("null", "1e999")).is_err());
    let mut p = preset(PRESET_STUDIO);
    p.rooms[0].name = "가".repeat(MAX_ROOM_NAME + 1);
    assert!(Plan::from_json(&p.to_json()).is_err());
    let mut p = preset(PRESET_STUDIO);
    p.rooms = (0..=MAX_ROOMS).map(|i| Room::at(&format!("r{i}"), 1.0, 1.0)).collect();
    assert!(Plan::from_json(&p.to_json()).is_err());
    // rooms far outside the grid, zero / huge sizes, a 1 x 1 grid
    let mut p = preset(PRESET_STUDIO);
    p.rooms = vec![Room::at("a", -1e9, 1e9), Room { w: 1e9, h: 1e9, ..Room::at("b", 0.0, 0.0) }, Room::at("c", 0.0, 0.0)];
    let cov = coverage(&p);
    assert_eq!(room_stats(&p, &cov).len(), 3);
    let _ = suggest_fix(&p, &cov);
    let mut tiny = Plan::new(1, 1, 0.1);
    tiny.aps = vec![Ap { x: 0.5, y: 0.5, band: Band::G2_4, tx_dbm: 20.0, gain_dbi: 0.0, channel: 1 }];
    tiny.rooms = vec![Room::at("x", 0.0, 0.0)];
    let cov = coverage(&tiny);
    assert_eq!(room_stats(&tiny, &cov).len(), 1);
    let _ = suggest_fix(&tiny, &cov);
    assert_eq!(clampf(5.0, 3.0, 1.0), 3.0);
    assert_eq!(clampf(f64::NAN, 0.0, 1.0), 0.0);
    assert_eq!(clampf(2.0, 0.0, 1.0), 1.0);
}
