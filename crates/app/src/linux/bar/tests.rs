use super::*;
use x11rb::protocol::xproto::KeyButMask;

fn state() -> BarState {
    BarState {
        hover: None,
        shelf: None,
        shelf_media: false,
        disconnected: false,
        display: false,
        recording: false,
        muted: None,
        status: None,
    }
}

#[test]
fn animation_matches_windows_timing_and_interruption() {
    let start = Instant::now();
    let mut animation = Animation::default();
    assert!(!animation.is_shown());
    animation.show(true, start);
    assert!(animation.is_shown());
    assert!(animation.tick(start + SHOW / 2));
    assert_eq!(animation.shown, 0.875); // cubic ease out at halfway
    let reverse = start + SHOW / 2;
    animation.show(false, reverse);
    let duration = HIDE.mul_f64(0.875);
    assert_eq!(animation.flight.unwrap().3, duration);
    assert!(animation.tick(reverse + duration / 2));
    assert!((animation.shown - 0.65625).abs() < 1e-8); // quadratic ease in
    let current = animation.shown;
    animation.show(true, reverse + duration / 2);
    assert_eq!(animation.flight.unwrap().0, current);
    assert_eq!(animation.flight.unwrap().3, SHOW.mul_f64(1.0 - current));
    assert!(!animation.tick(start + Duration::from_secs(1)));
    assert_eq!(animation.shown, 1.0);
    animation.show(false, start + Duration::from_secs(1));
    assert!(!animation.tick(start + Duration::from_secs(1) + HIDE));
    assert_eq!(animation.shown, 0.0);
    assert!(!animation.is_shown());
}

#[test]
fn repeated_show_keeps_the_original_deadline_and_short_reversals_are_bounded() {
    let start = Instant::now();
    let mut animation = Animation::default();
    animation.show(true, start);
    let original = animation.flight;
    animation.show(true, start + Duration::from_millis(100));
    assert_eq!(animation.flight, original);
    animation.tick(start + Duration::from_millis(1));
    animation.show(false, start + Duration::from_millis(1));
    assert_eq!(animation.flight.unwrap().3, HIDE.mul_f64(0.05));
}

#[test]
fn fractional_dpi_placement_preserves_physical_coordinates_and_overlap() {
    let client = RECT {
        left: -900,
        top: 200,
        right: -200,
        bottom: 1300,
    };
    assert_eq!(placement(client, 30, 1.75), ((-900, 137), (700, 72)));
    assert_eq!(
        placement(RECT { top: 40, ..client }, 30, 1.75),
        ((-900, 30), (700, 72))
    );
    assert_eq!(placement(client, 30, 1.0), ((-900, 164), (700, 41)));
}

#[test]
fn only_primary_button_down_is_forwarded_and_coordinates_are_never_rescaled() {
    let modifiers = KeyButMask::default();
    assert_eq!(
        input_of(LayeredEvent::Move {
            x: 701,
            y: -2,
            modifiers
        }),
        Some(BarInput::Move(701.0, -2.0))
    );
    assert_eq!(
        input_of(LayeredEvent::Enter {
            x: 1,
            y: 2,
            modifiers
        }),
        Some(BarInput::Move(1.0, 2.0))
    );
    assert_eq!(
        input_of(LayeredEvent::Leave {
            x: 0,
            y: 0,
            modifiers
        }),
        Some(BarInput::Leave)
    );
    for button in [1, 2, 3] {
        for pressed in [false, true] {
            assert_eq!(
                input_of(LayeredEvent::Button {
                    x: 160,
                    y: 30,
                    button,
                    pressed,
                    modifiers
                }),
                (button == 1 && pressed).then_some(BarInput::Down(160.0, 30.0)),
            );
        }
    }
    assert_eq!(input_of(LayeredEvent::Expose), None);
    assert_eq!(input_of(LayeredEvent::CloseRequested), None);
}

#[test]
fn fade_multiplies_premultiplied_channels_without_damaging_source() {
    let mut source = Pixmap::new(2, 1).unwrap();
    source
        .data_mut()
        .copy_from_slice(&[100, 50, 25, 128, 40, 40, 42, 255]);
    let mut target = source.clone();
    fade(&source, &mut target, 0.5);
    assert_eq!(target.data(), [50, 25, 13, 64, 20, 20, 21, 128]);
    fade(&source, &mut target, 1.0);
    assert_eq!(target.data(), source.data());
    fade(&source, &mut target, 0.0);
    assert_eq!(target.data(), [0; 8]);
}

#[test]
fn all_four_corners_and_the_overlap_are_click_through() {
    let mut canvas = Canvas::new(800, 72).unwrap();
    let toolbar = layout::toolbar(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 800.0,
            h: 63.0,
        },
        1.75,
        false,
        false,
        false,
    );
    paint::draw(
        &mut canvas,
        &mut text::Text::new(),
        &toolbar,
        1.75,
        &state(),
    );
    assert_eq!(canvas.pixmap.pixel(0, 0).unwrap().alpha(), 0);
    assert_eq!(canvas.pixmap.pixel(0, 62).unwrap().alpha(), 0);
    assert_eq!(canvas.pixmap.pixel(400, 71).unwrap().alpha(), 0);
    assert_eq!(canvas.pixmap.pixel(400, 0).unwrap().alpha(), 255);
    assert_eq!(canvas.pixmap.pixel(400, 62).unwrap().alpha(), 255);
    let regions = input_region(&canvas.pixmap);
    assert!(regions.len() < 25, "scanlines should be coalesced");
    let inside = |x, y| {
        regions
            .iter()
            .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    };
    assert!(!inside(0, 0));
    assert!(inside(400, 0));
    assert!(!inside(0, 62));
    assert!(!inside(400, 71));
    let mut hidden = canvas.pixmap.clone();
    fade(&canvas.pixmap, &mut hidden, 0.0);
    assert!(input_region(&hidden).is_empty());
}

#[test]
fn optional_controls_and_shelf_use_shared_hit_tests_at_fractional_dpi() {
    for scale in [1.0, 1.75, 2.0] {
        for width in [240.0, 450.0, 900.0] {
            for flags in 0..8 {
                let (shelf, display, sound) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                let toolbar = layout::toolbar(
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: width * scale,
                        h: (36.0_f64 * scale).round(),
                    },
                    scale,
                    shelf,
                    display,
                    sound,
                );
                for &(control, rect) in &toolbar.icons {
                    assert_eq!(
                        toolbar.hit(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0),
                        Some(control)
                    );
                }
                if let Some(rect) = toolbar.shelf {
                    assert_eq!(
                        toolbar.hit(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0),
                        Some(Control::Shelf)
                    );
                }
            }
        }
    }
}

#[test]
fn dynamic_icons_distinguish_reconnect_recording_and_mute() {
    use paint::Glyph;
    let mut st = state();
    assert_eq!(paint::glyph(Control::Power, &st), Glyph::Power);
    assert_eq!(paint::glyph(Control::Record, &st), Glyph::Record);
    assert_eq!(paint::glyph(Control::Sound, &st), Glyph::Volume);
    st.disconnected = true;
    st.recording = true;
    st.muted = Some(true);
    assert_eq!(paint::glyph(Control::Power, &st), Glyph::Connect);
    assert_eq!(paint::glyph(Control::Record, &st), Glyph::Stop);
    assert_eq!(paint::glyph(Control::Sound, &st), Glyph::Mute);
}

#[test]
fn drawing_all_states_keeps_premultiplied_pixels_and_renders_each_icon() {
    let mut canvas = Canvas::new(900, 41).unwrap();
    let toolbar = layout::toolbar(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 900.0,
            h: 36.0,
        },
        1.0,
        true,
        true,
        true,
    );
    let mut st = state();
    st.shelf = Some("A very long copied file name 日本語 🪞 .png".into());
    st.muted = Some(false);
    st.display = true;
    for active in [false, true] {
        st.recording = active;
        st.disconnected = active;
        st.muted = Some(active);
        st.shelf_media = active;
        st.hover = Some(if active {
            Control::Shelf
        } else {
            Control::Close
        });
        paint::draw(&mut canvas, &mut text::Text::new(), &toolbar, 1.0, &st);
        for p in canvas.pixmap.data().as_chunks::<4>().0 {
            assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
        }
        for &(_, r) in &toolbar.icons {
            let mut bright = 0;
            for y in r.y as u32..(r.y + r.h) as u32 {
                for x in r.x as u32..(r.x + r.w) as u32 {
                    if canvas.pixmap.pixel(x, y).unwrap().red() > 150 {
                        bright += 1;
                    }
                }
            }
            assert!(bright > 10, "every icon must have visible strokes: {r:?}");
        }
    }
}

#[test]
fn status_stays_in_the_free_middle_and_yields_to_the_shelf() {
    let render = |scale: f64, width: f64, st: &BarState| {
        let h = (36.0_f64 * scale).round();
        let toolbar = layout::toolbar(
            Rect {
                x: 0.0,
                y: 0.0,
                w: width,
                h,
            },
            scale,
            st.shelf.is_some(),
            st.display,
            st.muted.is_some(),
        );
        let mut canvas = Canvas::new(width as u32, h as u32 + 9).unwrap();
        paint::draw(&mut canvas, &mut text::Text::new(), &toolbar, scale, st);
        (toolbar, canvas.pixmap)
    };
    for scale in [1.0, 1.75] {
        for logical in [200.0_f64, 300.0, 440.0, 660.0, 1000.0] {
            for (name, wifi, battery) in [
                ("iPhone 15 Pro", false, Some(81)),
                ("Someone's iPhone 15 Pro Max with a long name", true, None),
                ("日本語のiPhone", true, Some(5)),
            ] {
                let width = (logical * scale).round();
                let mut st = state();
                st.muted = Some(false);
                let (toolbar, plain) = render(scale, width, &st);
                st.status = Some(BarStatus {
                    name: name.into(),
                    wifi,
                    battery,
                });
                let (_, with) = render(scale, width, &st);
                let lights_end = toolbar.lights[2].1 + toolbar.lights[2].3;
                let icons_start = toolbar.icons.last().map_or(width, |i| i.1.x);
                let mut changed = false;
                for (i, (a, b)) in plain.pixels().iter().zip(with.pixels()).enumerate() {
                    if a != b {
                        changed = true;
                        let x = (i % width as usize) as f64;
                        assert!(
                            x > lights_end && x < icons_start,
                            "status ink at x={x} outside {lights_end}..{icons_start} ({name}, {logical}@{scale})"
                        );
                    }
                }
                if logical >= 660.0 {
                    assert!(changed, "a wide bar shows the status ({name})");
                }
                st.shelf = Some("3 files".into());
                st.status = None;
                let (_, shelf) = render(scale, width, &st);
                st.status = Some(BarStatus {
                    name: name.into(),
                    wifi,
                    battery,
                });
                let (_, both) = render(scale, width, &st);
                assert_eq!(shelf.data(), both.data(), "the shelf chip hides the status");
            }
        }
    }
}

#[test]
fn device_line_comes_from_the_connected_session_and_battery_only_over_usb() {
    use device::{DeviceInfo, Transport, session::panel::Snapshot};
    let mut snapshot = Snapshot::default();
    assert_eq!(status_of(&snapshot), None);
    snapshot.info = Some(DeviceInfo {
        udid: "u".into(),
        name: "iPhone 15 Pro".into(),
        product_type: "iPhone16,1".into(),
        ios_version: "27.0".into(),
        screen_w: 1179,
        screen_h: 2556,
        transport: Transport::Usb,
        device_color: String::new(),
        enclosure_color: String::new(),
    });
    snapshot.battery_percent = Some(81);
    assert_eq!(status_of(&snapshot), None, "not connected yet");
    snapshot.connected_since_us = Some(1);
    let usb = BarStatus {
        name: "iPhone 15 Pro".into(),
        wifi: false,
        battery: Some(81),
    };
    assert_eq!(status_of(&snapshot), Some(usb));
    let info = snapshot.info.as_mut().unwrap();
    info.transport = Transport::Wifi;
    info.name = "  ".into();
    let wifi = status_of(&snapshot).unwrap();
    assert_eq!((wifi.name.as_str(), wifi.wifi, wifi.battery), ("iPhone", true, None));
}

#[test]
fn device_line_is_reread_once_a_second_while_shown_and_not_while_hidden() {
    let start = Instant::now();
    let mut cache = StatusCache::default();
    let line = |battery| {
        Some(BarStatus {
            name: "iPhone".into(),
            wifi: false,
            battery: Some(battery),
        })
    };
    let mut reads = 0;
    let mut read = |battery| {
        reads += 1;
        line(battery)
    };
    assert_eq!(cache.get(true, start, || read(80)), line(80));
    assert_eq!(cache.due(true), Some(start + STATUS_POLL));
    assert_eq!(cache.due(false), None);
    let half = start + STATUS_POLL / 2;
    assert_eq!(cache.get(true, half, || read(79)), line(80), "cached");
    assert_eq!(cache.get(true, start + STATUS_POLL, || read(79)), line(79));
    assert_eq!(cache.get(false, start + STATUS_POLL * 5, || read(1)), line(79));
    assert_eq!(cache.due(true), None, "hidden: no timer");
    let back = start + STATUS_POLL * 5 + Duration::from_millis(1);
    assert_eq!(cache.get(true, back, || read(50)), line(50), "fresh on show");
    assert_eq!(reads, 3);
}

#[test]
fn capture_controls_are_set_apart_from_phone_controls() {
    let toolbar = layout::toolbar(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 900.0,
            h: 36.0,
        },
        1.0,
        false,
        true,
        true,
    );
    let gaps: Vec<f64> = toolbar
        .icons
        .windows(2)
        .map(|w| w[0].1.x - (w[1].1.x + w[1].1.w))
        .collect();
    let group = layout::PHONE_CONTROLS - 1;
    assert_eq!(toolbar.icons[group].0, Control::Power);
    assert_eq!(toolbar.icons[group + 1].0, Control::Sound);
    for (i, gap) in gaps.iter().enumerate() {
        let expected = if i == group { 14.0 } else { 2.0 };
        assert!((gap - expected).abs() < 1e-9, "gap {i}: {gap}");
    }
}

#[test]
#[ignore = "requires an X11/XWayland server and compositor"]
fn x11_bar_maps_without_taking_keyboard_focus() {
    use x11rb::{connection::Connection, protocol::xproto::*};
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = &conn.setup().roots[screen];
    let owner = conn.generate_id().unwrap();
    conn.create_window(
        root.root_depth,
        owner,
        root.root,
        100,
        200,
        900,
        600,
        0,
        WindowClass::INPUT_OUTPUT,
        root.root_visual,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(owner).unwrap().check().unwrap();
    conn.flush().unwrap();
    let wait_for_map = |window, wanted| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let actual = conn
                .get_window_attributes(window)
                .unwrap()
                .reply()
                .unwrap()
                .map_state;
            if actual == wanted {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "window did not reach {wanted:?}: {actual:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for_map(owner, MapState::VIEWABLE);
    conn.set_input_focus(InputFocus::PARENT, owner, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    let focus = conn.get_input_focus().unwrap().reply().unwrap().focus;
    {
        let mut bar = Bar::new(owner as isize, 1.75, |_| {}).unwrap();
        bar.place(
            RECT {
                left: 100,
                top: 200,
                right: 1000,
                bottom: 800,
            },
            0,
            1.75,
        );
        bar.sync(&state());
        assert_eq!(
            (bar.canvas.pixmap.width(), bar.canvas.pixmap.height()),
            (1, 1)
        );
        assert!(bar.drawn.is_none(), "hidden bar must not rasterize text");
        bar.show(true);
        bar.animation.tick(Instant::now() + SHOW);
        bar.dirty = true;
        bar.update();
        assert!(bar.window.is_shown());
        wait_for_map(bar.window.xid() as u32, MapState::VIEWABLE);
        let geometry = conn
            .get_geometry(bar.window.xid() as u32)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!((geometry.width, geometry.height), (900, 72));
        let shape = x11rb::protocol::shape::get_rectangles(
            &conn,
            bar.window.xid() as u32,
            x11rb::protocol::shape::SK::BOUNDING,
        )
        .unwrap()
        .reply()
        .unwrap();
        assert!(
            shape
                .rectangles
                .iter()
                .all(|r| r.x >= 0 && r.x as u32 + r.width as u32 <= 900)
        );
        assert_eq!(
            conn.get_input_focus().unwrap().reply().unwrap().focus,
            focus
        );
        bar.show(false);
        bar.animation.tick(Instant::now() + HIDE);
        bar.dirty = true;
        bar.update();
        assert!(!bar.window.is_shown());
        wait_for_map(bar.window.xid() as u32, MapState::UNMAPPED);
        assert_eq!(
            (bar.canvas.pixmap.width(), bar.canvas.pixmap.height()),
            (1, 1)
        );
        assert_eq!((bar.faded.width(), bar.faded.height()), (1, 1));
        bar.show(true);
        bar.animation.tick(Instant::now() + SHOW);
        bar.dirty = true;
        bar.update();
        assert!(bar.window.is_shown());
        assert_eq!(
            (bar.canvas.pixmap.width(), bar.canvas.pixmap.height()),
            (900, 72)
        );
        wait_for_map(bar.window.xid() as u32, MapState::VIEWABLE);
    }
    conn.destroy_window(owner).unwrap().check().unwrap();
    conn.flush().unwrap();
}

#[test]
fn excess_backing_pixels_stay_transparent_and_outside_the_input_shape() {
    let mut canvas = Canvas::new(1200, 100).unwrap();
    // Reuse a larger allocation after a shrink: no background may escape the
    // requested 800x72 bar, even before the native window finishes resizing.
    canvas
        .pixmap
        .fill(tiny_skia::Color::from_rgba8(255, 0, 0, 255));
    let toolbar = layout::toolbar(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 800.0,
            h: 63.0,
        },
        1.75,
        false,
        false,
        false,
    );
    paint::draw(
        &mut canvas,
        &mut text::Text::new(),
        &toolbar,
        1.75,
        &state(),
    );
    for y in 0..100 {
        for x in 0..1200 {
            if x >= 800 || y >= 72 {
                assert_eq!(
                    canvas.pixmap.pixel(x, y).unwrap().alpha(),
                    0,
                    "spare pixel {x},{y}"
                );
            }
        }
    }
    assert!(
        input_region(&canvas.pixmap)
            .iter()
            .all(|r| r.right <= 800 && r.bottom <= 72)
    );
}
