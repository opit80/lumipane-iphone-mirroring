use device::{DeviceInfo, session::panel::Availability};

fn layout(side: Side) -> Layout {
    Layout::new(1.0, side, 800.0, 0.42)
}

#[test]
fn card_slides_out_from_behind_the_phone() {
    for side in [Side::Right, Side::Left] {
        let l = layout(side);
        let hidden = l.card_at(0.0);
        // Hidden: entirely past the window edge that touches the phone.
        match side {
            Side::Right => assert!(hidden.x + hidden.w <= 0.0),
            Side::Left => assert!(hidden.x >= l.size.0),
        }
        assert_eq!(l.card_at(1.0), l.card);
        assert!(l.card.x >= 0.0 && l.card.x + l.card.w <= l.size.0);
        // The handle stays beside the phone, clear of the open card.
        let h = l.handle;
        assert!(h.x + h.w <= l.card.x || h.x >= l.card.x + l.card.w);
    }
}

#[test]
fn handle_sits_where_asked_and_card_fits_short_windows() {
    let l = layout(Side::Right);
    assert_eq!(l.y_offset, 0.0);
    assert!((l.handle.y + l.handle.h / 2.0 - 0.42 * 800.0).abs() < 1e-9);
    // A window shorter than the card: the panel window is taller and
    // centred on it; the handle keeps its place on the mirror window.
    let short = Layout::new(1.0, Side::Right, 300.0, 0.5);
    assert!(short.size.1 >= CARD_H);
    assert!(short.y_offset < 0.0);
    assert!((short.handle.y + short.handle.h / 2.0 + short.y_offset - 150.0).abs() < 1e-9);
    assert!(short.card.y >= 0.0 && short.card.y + short.card.h <= short.size.1);
}

#[test]
fn hits_follow_the_card_and_scale() {
    for scale in [1.0, 1.5] {
        let l = Layout::new(scale, Side::Right, 900.0, 0.42);
        let h = l.handle;
        assert_eq!(
            l.hit(h.x + h.w / 2.0, h.y + h.h / 2.0, 0.0),
            Some(Item::Handle)
        );
        for (item, r) in l.items(l.card) {
            let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            assert!(inside(l.card, x, y), "{item:?} inside the card");
            assert_eq!(l.hit(x, y, 1.0), Some(item));
            assert_eq!(l.hit(x, y, 0.5), None, "not while it moves");
        }
        let items = l.items(l.card);
        for (i, a) in items.iter().enumerate() {
            for b in &items[i + 1..] {
                let overlap = a.1.x < b.1.x + b.1.w
                    && b.1.x < a.1.x + a.1.w
                    && a.1.y < b.1.y + b.1.h
                    && b.1.y < a.1.y + a.1.h;
                assert!(!overlap, "{:?} / {:?}", a.0, b.0);
            }
        }
        // The sections follow each other without overlapping.
        const {
            assert!(LINK_Y + LINK_H < TILES_Y);
            assert!(TILES_Y + TILE_H + SECTION <= PHONE_Y);
            assert!(PHONE_Y + LABEL + 3.0 * ROW_H + SECTION <= APPS_Y);
            assert!(APPS_Y + LABEL <= FAV_Y);
        };
    }
}

#[test]
fn picker_rows_and_favorites_fit_without_overlap() {
    for side in [Side::Left, Side::Right] {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let l = Layout::new(scale, side, 900.0, HANDLE_AT);
            for items in [l.items(l.card), l.picker_items(l.card)] {
                for (i, (item, a)) in items.iter().enumerate() {
                    assert!(a.x >= l.card.x && a.y >= l.card.y);
                    assert!(
                        a.x + a.w <= l.card.x + l.card.w && a.y + a.h <= l.card.y + l.card.h,
                        "{item:?}"
                    );
                    for (_, b) in &items[i + 1..] {
                        assert!(
                            !(a.x < b.x + b.w
                                && b.x < a.x + a.w
                                && a.y < b.y + b.h
                                && b.y < a.y + a.h)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn tall_cards_fit_short_work_areas_at_high_dpi() {
    for height in [600.0, 720.0, 1040.0] {
        for dpi in [1.0, 1.25, 1.5, 2.0] {
            let s = fitted_scale(dpi, 1920.0, height);
            assert!(s <= dpi);
            assert!(s * (CARD_H + 2.0 * PAD) <= height + 1e-6);
        }
    }
}

fn check_placement(client: RECT, work: RECT, dpi: f64) -> (Layout, (i32, i32)) {
    let (layout, size, at) = placement(client, work, dpi, HandleAt::fallback());
    assert!(layout.scale > 0.0 && layout.scale <= dpi);
    assert!(
        at.0 >= work.left && at.0 + size.0 <= work.right,
        "panel width: {at:?}, {size:?}"
    );
    let card = layout.card;
    for r in std::iter::once(card).chain(
        layout
            .items(card)
            .into_iter()
            .chain(layout.picker_items(card))
            .map(|(_, r)| r),
    ) {
        assert!(at.0 as f64 + r.x >= work.left as f64);
        assert!(at.0 as f64 + r.x + r.w <= work.right as f64 + 1e-9);
        assert!(at.1 as f64 + r.y >= work.top as f64);
        assert!(at.1 as f64 + r.y + r.h <= work.bottom as f64 + 1e-9);
    }
    for (item, r) in layout.items(card) {
        assert_eq!(
            layout.hit(r.x + r.w / 2.0, r.y + r.h / 2.0, 1.0),
            Some(item)
        );
    }
    (layout, at)
}

#[test]
fn keeping_the_card_on_screen_leaves_the_handle_on_the_frame() {
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    // A short mirror at the top: the taller panel window is pushed down.
    let client = RECT {
        left: 100,
        top: 0,
        right: 300,
        bottom: 400,
    };
    let (layout, at) = check_placement(client, work, 1.0);
    let want = client.top as f64 + HANDLE_AT * 400.0 - HANDLE_H / 2.0;
    assert!((at.1 as f64 + layout.handle.y - want).abs() < 1.0, "{at:?} {:?}", layout.handle);
}

#[test]
fn placement_keeps_wide_mirror_card_and_edit_button_on_screen() {
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let client = RECT {
        left: 160,
        top: 100,
        right: 1760,
        bottom: 900,
    };
    let (layout, at) = check_placement(client, work, 1.0);
    assert_eq!(layout.side, Side::Right);
    assert_eq!(
        layout.scale, 1.0,
        "keep text readable instead of fitting a 160 px gap"
    );
    assert_eq!(at.0, 1632);
    let edit = layout
        .items(layout.card)
        .into_iter()
        .find(|(item, _)| *item == Item::EditApps)
        .unwrap()
        .1;
    assert!(at.0 as f64 + edit.x + edit.w <= 1920.0);
}

#[test]
fn placement_prefers_right_then_left_without_overlap_when_either_fits() {
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    for (left, right, side, x) in [
        (400, 1200, Side::Right, 1200),
        (400, 1632, Side::Right, 1632),
        (288, 1800, Side::Left, 0),
    ] {
        let client = RECT {
            left,
            top: 100,
            right,
            bottom: 900,
        };
        let (layout, at) = check_placement(client, work, 1.0);
        assert_eq!(layout.side, side);
        assert_eq!(at.0, x);
        assert_eq!(layout.scale, 1.0);
    }
}

#[test]
fn placement_uses_the_larger_gap_when_both_sides_are_too_narrow() {
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    for (left, right, side, x) in [(240, 1800, Side::Left, 0), (120, 1680, Side::Right, 1632)] {
        let (layout, at) = check_placement(
            RECT {
                left,
                top: 100,
                right,
                bottom: 900,
            },
            work,
            1.0,
        );
        assert_eq!(layout.side, side);
        assert_eq!(at.0, x);
        assert_eq!(layout.scale, 1.0);
    }
}

#[test]
fn placement_scales_to_very_narrow_and_short_work_areas() {
    for width in [100, 200, 287] {
        let work = RECT {
            left: 30,
            top: 40,
            right: 30 + width,
            bottom: 1040,
        };
        let client = RECT {
            left: 35,
            top: 80,
            right: work.right - 5,
            bottom: 900,
        };
        let (layout, _) = check_placement(client, work, 1.5);
        assert!(
            (layout.scale - width as f64 / 288.0).abs() < 1e-9,
            "horizontal fit"
        );
    }
    let work = RECT {
        left: 0,
        top: 40,
        right: 1920,
        bottom: 440,
    };
    let (layout, _) = check_placement(
        RECT {
            left: 160,
            top: -100,
            right: 1760,
            bottom: 900,
        },
        work,
        1.5,
    );
    assert!(
        (layout.scale - 400.0 / (CARD_H + 2.0 * PAD)).abs() < 1e-9,
        "vertical fit"
    );
}

#[test]
fn placement_uses_physical_pixels_at_150_percent_dpi_on_offset_monitors() {
    for (x, y) in [(-1920, -1080), (1920, 240)] {
        let work = RECT {
            left: x + 40,
            top: y + 30,
            right: x + 1920,
            bottom: y + 1080,
        };
        for (left, right, side, expected_x) in [
            (x + 200, x + 1700, Side::Right, work.right - 432),
            (x + 500, x + 1750, Side::Left, x + 500 - 432),
        ] {
            let client = RECT {
                left,
                top: y + 100,
                right,
                bottom: y + 1000,
            };
            let (layout, at) = check_placement(client, work, 1.5);
            assert_eq!(layout.side, side);
            assert_eq!(layout.scale, 1.5);
            assert_eq!(at.0, expected_x);
        }
    }
}

#[test]
fn placement_keeps_controls_visible_for_fractional_dpi_and_offscreen_mirrors() {
    for width in [100, 201, 431, 800, 1920] {
        for height in [300, 601, 1040] {
            let work = RECT {
                left: -1920,
                top: 35,
                right: -1920 + width,
                bottom: 35 + height,
            };
            for dpi in [1.0, 1.25, 1.5, 1.75, 2.0] {
                for (left, right) in [
                    (-100, width - 50),
                    (0, width),
                    (40, width - 40),
                    (100, width + 100),
                ] {
                    for top in [-400, 36, height] {
                        check_placement(
                            RECT {
                                left: work.left + left,
                                top,
                                right: work.left + right,
                                bottom: top + 801,
                            },
                            work,
                            dpi,
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn app_controls_require_connection_valid_index_and_no_launch_in_flight() {
    let mut i = info(&snapshot(Transport::Usb), None, true, (0, 0, 0), None, true);
    let tile = favorites::Tile {
        id: "com.apple.camera".into(),
        name: "Camera".into(),
        starred: true,
        icon: None,
    };
    i.apps.tiles.push(tile.clone());
    i.apps.rows.push(tile);
    assert!(i.enabled(Item::Favorite(0)));
    assert!(!i.enabled(Item::Favorite(1)));
    assert!(!i.enabled(Item::AppRow(0)));
    i.apps.launching = true;
    assert!(!i.enabled(Item::Favorite(0)));
    i.apps.launching = false;
    i.apps.editing = true;
    assert!(!i.enabled(Item::Favorite(0)));
    assert!(i.enabled(Item::AppRow(0)));
    assert!(!i.enabled(Item::AppRow(1)));
    i.idle = false;
    i.link = None;
    assert!(!i.enabled(Item::AppRow(0)));
    i.apps.editing = false;
    assert!(!i.enabled(Item::Favorite(0)));
    assert!(i.enabled(Item::EditApps) && i.enabled(Item::DoneApps));
}

#[test]
fn spring_settles_without_overshoot_and_reverses_smoothly() {
    let (mut x, mut v) = (0.0, 0.0);
    let mut t = 0.0;
    while t < 0.4 {
        (x, v) = spring(x, v, 1.0, 1.0 / 120.0);
        assert!(x <= 1.0 + 1e-9, "no overshoot");
        t += 1.0 / 120.0;
    }
    assert!((1.0 - x).abs() < 0.01, "settled in 0.4 s: {x}");
    // Reversed half-way: it keeps its momentum for a moment, no jump.
    let (mut x, mut v) = (0.0, 0.0);
    for _ in 0..10 {
        (x, v) = spring(x, v, 1.0, 1.0 / 120.0);
    }
    let before = x;
    let (x2, _) = spring(x, v, 0.0, 1.0 / 120.0);
    assert!((x2 - before).abs() < 0.05);
    // The step size doesn't change the path.
    let one = spring(0.0, 0.0, 1.0, 0.1);
    let mut two = (0.0, 0.0);
    for _ in 0..10 {
        two = spring(two.0, two.1, 1.0, 0.01);
    }
    assert!((one.0 - two.0).abs() < 1e-9);
}

/// The handle's span on the window's edge, mm from the body's top as seen
/// in the window, for a window that fits the phone exactly.
fn handle_span(spec: &Spec, rotation: Rotation, right: bool, height: f64, scale: f64) -> (f64, f64) {
    let m = spec.margin_mm();
    let (sw, sh) = spec.screen_mm(spec.panel);
    let k = height / (sh + 2.0 * m);
    let at = handle_at(Some(spec), rotation, ((sw + 2.0 * m) * k, height), scale);
    let pad = m - spec.border().1;
    let mid = (if right { at.right } else { at.left }) * height / k - pad;
    let half = HANDLE_H * scale / 2.0 / k;
    (mid - half, mid + half)
}

#[test]
fn handle_sits_under_the_lowest_side_button_on_its_edge() {
    let at = handle_at(None, Rotation::R0, (400.0, 800.0), 1.0);
    assert_eq!(at, HandleAt::fallback());
    for spec in crate::models::SPECS {
        for (height, scale) in [(600.0, 1.75), (800.0, 1.0), (1000.0, 1.5)] {
            for rotation in [Rotation::R0, Rotation::R180] {
                for right in [true, false] {
                    let (a, e) = handle_span(spec, rotation, right, height, scale);
                    let body = spec.body.1;
                    assert!(a >= 0.0 && e <= body, "{} {rotation:?}: on the body", spec.name);
                    let phone_right = right == (rotation == Rotation::R0);
                    let buttons: Vec<_> = spec
                        .buttons
                        .iter()
                        .filter(|b| b.right() == phone_right)
                        .map(|b| {
                            if rotation == Rotation::R180 {
                                (body - b.top - b.len, body - b.top)
                            } else {
                                (b.top, b.top + b.len)
                            }
                        })
                        .collect();
                    assert!(!buttons.is_empty());
                    for (ba, be) in buttons {
                        // Toward the phone's bottom from every button, clear of it.
                        if rotation == Rotation::R180 {
                            assert!(e + HANDLE_CLEAR_MM <= ba + 1e-6, "{} {rotation:?}", spec.name);
                        } else {
                            assert!(a >= be + HANDLE_CLEAR_MM - 1e-6, "{} {rotation:?}", spec.name);
                        }
                    }
                }
            }
        }
        let at = handle_at(Some(spec), Rotation::R90, (1600.0, 800.0), 1.0);
        assert_eq!((at.right, at.left), (HANDLE_AT, HANDLE_AT));
        assert!(at.inset > 0.0);
    }
}

#[test]
fn handle_is_flush_with_the_frame() {
    for spec in crate::models::SPECS {
        let m = spec.margin_mm();
        let (sw, sh) = spec.screen_mm(spec.panel);
        let (bx, by) = spec.border();
        for rotation in [Rotation::R0, Rotation::R90] {
            let ((cw, ch), border) = if rotation == Rotation::R0 {
                ((sw, sh), bx)
            } else {
                ((sh, sw), by)
            };
            let k = 5.0;
            let client = ((cw + 2.0 * m) * k, (ch + 2.0 * m) * k);
            let at = handle_at(Some(spec), rotation, client, 1.0);
            assert!(at.inset > 0.0, "{}", spec.name);
            assert!((at.inset * client.0 - (m - border) * k).abs() < 1e-6);
            // A wider window centres the phone: the frame moves in with it.
            let wide = handle_at(Some(spec), rotation, (client.0 + 100.0, client.1), 1.0);
            assert!((wide.inset * (client.0 + 100.0) - at.inset * client.0 - 50.0).abs() < 1e-6);
        }
    }
    // The panel window reaches into the mirror window by that much (and a
    // pixel for the frame's soft edge), the handle on its inner edge.
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let client = RECT {
        left: 400,
        top: 100,
        right: 800,
        bottom: 900,
    };
    let handle = HandleAt {
        right: 0.5,
        left: 0.4,
        inset: 0.025,
    };
    let (layout, size, at) = placement(client, work, 1.0, handle);
    assert_eq!((layout.side, at.0), (Side::Right, 800 - 11));
    assert_eq!(layout.handle.x, 0.0);
    assert!((layout.handle.y + layout.handle.h / 2.0 + layout.y_offset - 400.0).abs() < 1e-9);
    let client = RECT {
        left: 1500,
        right: 1900,
        ..client
    };
    let (layout, size2, at) = placement(client, work, 1.0, handle);
    assert_eq!((layout.side, at.0 + size2.0), (Side::Left, 1500 + 11));
    assert_eq!(layout.handle.x + layout.handle.w, layout.size.0);
    assert!((layout.handle.y + layout.handle.h / 2.0 + layout.y_offset - 320.0).abs() < 1e-9);
    assert_eq!(size, size2);
}

#[test]
fn handle_answers_across_its_column_but_not_beyond() {
    for side in [Side::Right, Side::Left] {
        let l = layout(side);
        let h = l.handle;
        let r = l.handle_hit();
        assert!(r.w >= (HANDLE_ZONE + GAP) * l.scale && r.h >= h.h + 2.0 * HANDLE_REACH);
        let outer = match side {
            Side::Right => r.x + r.w - 1.0,
            Side::Left => r.x + 1.0,
        };
        for (x, y) in [
            (h.x + h.w / 2.0, h.y + h.h / 2.0),
            (outer, h.y - HANDLE_REACH + 1.0),
            (outer, h.y + h.h + HANDLE_REACH - 1.0),
        ] {
            assert_eq!(l.hit(x, y, 0.0), Some(Item::Handle), "{side:?}");
        }
        assert_eq!(l.hit(outer, h.y - HANDLE_REACH - 2.0, 0.0), None);
        // The card's controls stay clear of it.
        for (item, c) in l.items(l.card) {
            assert!(c.x >= r.x + r.w || c.x + c.w <= r.x, "{item:?}");
        }
    }
}

#[test]
fn baseline_counts_this_connection_only() {
    let mut b = Baseline::default();
    assert_eq!(b.counts(Some(10), (5, 1, 2)), (0, 0, 0));
    assert_eq!(b.counts(Some(10), (8, 1, 3)), (3, 0, 1));
    assert_eq!(b.counts(Some(20), (9, 4, 3)), (0, 0, 0), "new connection");
    assert_eq!(b.counts(None, (9, 4, 3)), (0, 0, 0));
}

#[test]
fn formats() {
    assert_eq!(fmt_rate(0.0), "—");
    assert_eq!(fmt_rate(640_000.0), "640 kbit/s");
    assert_eq!(fmt_rate(8_420_000.0), "8.4 Mbit/s");
    assert_eq!(fmt_ms(33_600), "34 ms");
    assert_eq!(fmt_offset(12_400), "+12 ms");
    assert_eq!(fmt_offset(-4_600), "-5 ms");
    assert_eq!(fmt_elapsed(65_000_000), "1:05");
    assert_eq!(fmt_elapsed(3_725_000_000), "1:02:05");
}

fn snapshot(transport: Transport) -> StatusSnapshot {
    StatusSnapshot {
        device: Snapshot {
            info: Some(DeviceInfo {
                udid: "a".into(),
                name: "Test iPhone".into(),
                product_type: "iPhone12,1".into(),
                ios_version: "27.0".into(),
                screen_w: 828,
                screen_h: 1792,
                transport,
                device_color: String::new(),
                enclosure_color: String::new(),
            }),
            connected_since_us: Some(1),
            availability: Availability {
                udid: "a".into(),
                sampled_us: 5,
                usb_attached: Some(true),
                wifi_paired: true,
                wifi_reachable: Some(true),
            },
            battery_percent: Some(81),
            wifi_enabled: true,
            ..Default::default()
        },
        fps: 59.6,
        bitrate_bps: 8_000_000.0,
        latency: Default::default(),
        video_lost_packets: 0,
        audio_counters: Default::default(),
        connected_for_us: Some(61_000_000),
    }
}

#[test]
fn content_while_connected() {
    let i = info(
        &snapshot(Transport::Usb),
        Some("iPhone 11"),
        true,
        (2, 0, 1),
        Some(true),
        true,
    );
    assert_eq!(i.title, "Test iPhone");
    assert_eq!(i.subtitle, "iPhone 11 · iOS 27.0");
    assert_eq!((i.link, i.usb, i.wifi), (Some(Transport::Usb), None, None));
    let row = |name: &str| i.rows.iter().find(|r| r.0 == name).unwrap().1.clone();
    assert_eq!(row("Frame rate"), "60 fps");
    assert_eq!(row("Bitrate"), "8.0 Mbit/s");
    assert_eq!(row("Sound vs. picture"), "—");
    assert_eq!(row("Lost packets"), "2 video · 0 sound");
    assert_eq!(row("Connected for"), "1:01");
    assert_eq!(row("Battery"), "81%");
    assert!(i.enabled(Item::Brightness));
    assert_eq!(i.brightness_label(), "Dim screen");
}

#[test]
fn switch_and_brightness_states() {
    let mut s = snapshot(Transport::Usb);
    s.device.availability.wifi_reachable = Some(false);
    let i = info(&s, None, true, (0, 0, 0), None, false);
    assert_eq!(i.wifi, Some("iPhone not found on this network"));
    assert!(!i.enabled(Item::Wifi));
    assert_eq!(i.subtitle, "iPhone12,1 · iOS 27.0");
    s.device.switch_pending = true;
    s.device.switch_target = Some(Transport::Wifi);
    let i = info(&s, None, true, (0, 0, 0), None, false);
    assert_eq!(i.switching, Some(Transport::Wifi));
    assert!(
        !i.enabled(Item::Brightness),
        "one phone operation at a time"
    );
    s.device.switch_pending = false;
    s.device.switch_target = None;
    s.device.switch_error = Some("tunnel failed".into());
    assert_eq!(info(&s, None, true, (0, 0, 0), None, false).switching, None);
    s.device.brightness = Brightness::DimmedApproximate;
    let i = info(&s, None, true, (0, 0, 0), None, false);
    assert!(i.enabled(Item::Brightness));
    assert_eq!(i.brightness_label(), "Restore brightness");
    s.device.brightness = Brightness::Interrupted;
    let i = info(&s, None, true, (0, 0, 0), None, false);
    assert!(i.enabled(Item::Brightness));
    assert_eq!(i.brightness_label(), "Restore brightness");
}

#[test]
fn brightness_toggle_label_and_command_follow_the_phone_state() {
    for (brightness, command, label) in [
        (
            Brightness::Unchanged,
            Some(BrightnessCommand::Dim),
            "Dim screen",
        ),
        (
            Brightness::RestoredApproximate,
            Some(BrightnessCommand::Dim),
            "Dim screen",
        ),
        (
            Brightness::DimmedApproximate,
            Some(BrightnessCommand::Restore),
            "Restore brightness",
        ),
        (
            Brightness::Interrupted,
            Some(BrightnessCommand::Restore),
            "Restore brightness",
        ),
        (Brightness::Busy, None, "Adjusting…"),
    ] {
        let mut s = snapshot(Transport::Usb);
        s.device.brightness = brightness;
        let i = info(&s, None, true, (0, 0, 0), None, false);
        assert_eq!(i.brightness.toggle_command(), command);
        assert_eq!(i.brightness_label(), label);
        assert_eq!(clickable(Some(&i), Item::Brightness), command.is_some());
        s.device.switch_pending = true;
        assert!(!info(&s, None, true, (0, 0, 0), None, false).enabled(Item::Brightness));
        s.device.switch_pending = false;
        assert!(!info(&s, None, false, (0, 0, 0), None, false).enabled(Item::Brightness));
    }
}

#[test]
fn brightness_button_spans_the_phone_section() {
    for side in [Side::Left, Side::Right] {
        for scale in [1.0, 1.5, 2.0] {
            let layout = Layout::new(scale, side, 900.0, HANDLE_AT);
            let items = layout.items(layout.card);
            let buttons: Vec<_> = items
                .iter()
                .filter(|(item, _)| *item == Item::Brightness)
                .collect();
            assert_eq!(buttons.len(), 1);
            let r = buttons[0].1;
            assert_eq!(r.x, layout.card.x + INSET * scale);
            assert_eq!(r.y, layout.card.y + (PHONE_Y + LABEL) * scale);
            assert_eq!(r.w, (CARD_W - 2.0 * INSET) * scale);
            for x in [r.x + 1.0, r.x + r.w / 2.0, r.x + r.w - 1.0] {
                assert_eq!(layout.hit(x, r.y + r.h / 2.0, 1.0), Some(Item::Brightness));
            }
        }
    }
}

#[test]
fn usb_can_be_tried_regardless_of_the_probe() {
    for (attached, hint) in [
        (None, Some("USB status unknown. Click to try")),
        (Some(false), Some("USB not detected. Click to try")),
        (Some(true), None),
    ] {
        let mut s = snapshot(Transport::Wifi);
        s.device.availability.usb_attached = attached;
        let i = info(&s, None, true, (0, 0, 0), None, false);
        assert!(i.enabled(Item::Usb) && clickable(Some(&i), Item::Usb));
        assert!(!i.enabled(Item::Wifi), "already on Wi-Fi");
        assert_eq!(i.usb, hint);

        s.device.switch_pending = true;
        s.device.switch_target = Some(Transport::Usb);
        let i = info(&s, None, true, (0, 0, 0), None, false);
        assert!(!i.enabled(Item::Usb), "already heading there");
        assert!(i.enabled(Item::Wifi), "Wi-Fi takes the switch back");
        s.device.switch_pending = false;
        s.device.switch_target = None;
        s.device.brightness = Brightness::Busy;
        assert!(!info(&s, None, true, (0, 0, 0), None, false).enabled(Item::Usb));
        s.device.brightness = Brightness::Unchanged;

        s.device.switch_error = Some("tunnel failed".into());
        let i = info(&s, None, true, (0, 0, 0), None, false);
        assert!(i.enabled(Item::Usb), "a failed switch can be retried");

        s.device.info.as_mut().unwrap().transport = Transport::Usb;
        assert!(
            !info(&s, None, true, (0, 0, 0), None, false).enabled(Item::Usb),
            "already on USB"
        );
    }
}

#[test]
fn usb_hint_does_not_invite_clicks_while_busy() {
    for attached in [None, Some(false)] {
        let mut s = snapshot(Transport::Wifi);
        s.device.availability.usb_attached = attached;
        s.device.brightness = Brightness::Busy;
        let i = info(&s, None, true, (0, 0, 0), None, false);
        assert!(!i.idle && !clickable(Some(&i), Item::Usb));

        s.device.switch_pending = true;
        s.device.switch_target = Some(Transport::Usb);
        for brightness in [Brightness::Busy, Brightness::Unchanged] {
            s.device.brightness = brightness;
            let i = info(&s, None, true, (0, 0, 0), None, false);
            assert!(!i.idle && !clickable(Some(&i), Item::Usb));
        }
    }
}

#[test]
fn handle_opens_before_any_content_is_loaded() {
    assert!(clickable(None, Item::Handle) && clickable(None, Item::Close));
    assert!(!clickable(None, Item::Wifi) && !clickable(None, Item::Sound));
}

#[test]
fn only_what_the_backend_accepts_is_clickable() {
    let mut s = snapshot(Transport::Usb);
    let i = info(&s, None, true, (0, 0, 0), Some(true), true);
    assert!(!i.enabled(Item::Usb), "already on USB");
    assert!(i.enabled(Item::Wifi) && i.enabled(Item::Brightness));
    // switch_transport refuses while the brightness keys run, and the
    // brightness commands refuse while a switch runs.
    s.device.brightness = Brightness::Busy;
    let i = info(&s, None, true, (0, 0, 0), Some(true), true);
    assert!(!i.enabled(Item::Wifi) && !i.enabled(Item::Brightness));
    s.device.brightness = Brightness::Unchanged;
    s.device.switch_pending = true;
    let i = info(&s, None, true, (0, 0, 0), Some(true), true);
    assert!(!i.enabled(Item::Wifi) && !i.enabled(Item::Brightness));
    // No sound output: its switch does nothing; the rest still works.
    let i = info(
        &snapshot(Transport::Usb),
        None,
        true,
        (0, 0, 0),
        None,
        false,
    );
    assert!(!i.enabled(Item::Sound) && i.enabled(Item::AutoRotate) && i.enabled(Item::Handle));
    let i = info(
        &snapshot(Transport::Usb),
        None,
        false,
        (0, 0, 0),
        Some(true),
        true,
    );
    assert!(!i.enabled(Item::Usb) && !i.enabled(Item::Wifi) && !i.enabled(Item::Brightness));
}

#[test]
fn content_while_disconnected() {
    let i = info(
        &snapshot(Transport::Usb),
        None,
        false,
        (0, 0, 0),
        Some(false),
        true,
    );
    assert_eq!(i.subtitle, "Disconnected");
    assert_eq!(i.link, None);
    assert!(i.usb.is_some() && i.wifi.is_some() && !i.enabled(Item::Brightness));
    assert!(i.rows.iter().all(|r| r.1 == "—"));
    let mut s = snapshot(Transport::Usb);
    s.device.info = None;
    let i = info(&s, None, true, (0, 0, 0), None, true);
    assert_eq!(i.subtitle, "Connecting…");
    assert!(!i.enabled(Item::Usb) && !i.enabled(Item::Wifi));
}

#[test]
fn a_switch_can_be_taken_back_while_the_old_connection_is_gone() {
    // Wi-Fi to USB: the Wi-Fi session is torn down first.
    let mut s = snapshot(Transport::Wifi);
    s.device.info = None;
    s.device.switch_pending = true;
    s.device.switch_target = Some(Transport::Usb);
    let i = info(&s, None, true, (0, 0, 0), None, true);
    assert_eq!((i.link, i.switching), (None, Some(Transport::Usb)));
    assert_eq!(i.subtitle, "Switching to USB…");
    assert!(!i.enabled(Item::Usb) && i.enabled(Item::Wifi));
    assert!(clickable(Some(&i), Item::Wifi));
    assert!(!i.enabled(Item::Brightness) && !i.enabled(Item::Favorite(0)));
    // The other way, unless Wi-Fi is turned off.
    s.device.switch_target = Some(Transport::Wifi);
    let i = info(&s, None, true, (0, 0, 0), None, true);
    assert!(i.enabled(Item::Usb) && !i.enabled(Item::Wifi));
    s.device.switch_target = Some(Transport::Usb);
    s.device.wifi_enabled = false;
    assert!(!info(&s, None, true, (0, 0, 0), None, true).enabled(Item::Wifi));
    // Not while the user has disconnected.
    s.device.wifi_enabled = true;
    let i = info(&s, None, false, (0, 0, 0), None, true);
    assert_eq!(i.switching, None);
    assert!(!i.enabled(Item::Usb) && !i.enabled(Item::Wifi));
    // Before the old session closes: it stays raised, and takes it back.
    let mut s = snapshot(Transport::Usb);
    s.device.switch_pending = true;
    s.device.switch_target = Some(Transport::Wifi);
    let i = info(&s, None, true, (0, 0, 0), None, true);
    assert_eq!((i.link, i.switching), (Some(Transport::Usb), Some(Transport::Wifi)));
    assert!(i.enabled(Item::Usb) && !i.enabled(Item::Wifi));
}

#[test]
fn switch_failures_name_the_transport() {
    assert_eq!(
        switch_failed("USB: displayservice TCP timed out"),
        "Couldn't switch to USB"
    );
    assert_eq!(switch_failed("Wi-Fi: no route"), "Couldn't switch to Wi-Fi");
    assert_eq!(switch_failed("tunnel failed"), "Couldn't switch the connection");
}

#[test]
fn battery_is_shown_over_usb_only_and_the_card_fits_its_rows() {
    let usb = info(&snapshot(Transport::Usb), None, true, (0, 0, 0), None, true);
    let wifi = info(&snapshot(Transport::Wifi), None, true, (0, 0, 0), None, true);
    assert!(usb.rows.iter().any(|r| r.0 == "Battery"));
    assert!(wifi.rows.iter().all(|r| r.0 != "Battery"));
    assert_eq!(usb.details().count(), wifi.details().count() + 1);
    assert_eq!(usb.value("Frame rate"), "60 fps");
    assert_eq!(split_value("8.0 Mbit/s"), ("8.0", "Mbit/s"));
    assert_eq!(split_value("—"), ("—", ""));
    assert!(card_height(&wifi) < card_height(&usb));
    let mut full = usb.clone();
    full.apps.tiles = vec![
        favorites::Tile {
            id: "a".into(),
            name: "A".into(),
            starred: true,
            icon: None,
        };
        favorites::LIMIT
    ];
    assert_eq!(card_height(&full), CARD_H, "the tallest card is CARD_H");
    assert!(card_height(&usb) < CARD_H);
    // Every control lies on the drawn card.
    let l = Layout::new(1.0, Side::Right, 900.0, HANDLE_AT);
    for (item, r) in l.items(l.card) {
        assert!(r.y + r.h <= l.card.y + card_height(&full), "{item:?}");
    }
    for (item, r) in l.items(l.card) {
        if !matches!(item, Item::Favorite(4..)) {
            assert!(r.y + r.h <= l.card.y + card_height(&wifi), "{item:?}");
        }
    }
}
