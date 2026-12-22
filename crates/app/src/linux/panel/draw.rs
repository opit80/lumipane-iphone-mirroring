//! Windows-equivalent card painting, independent of X11 and device I/O.
use super::*;

pub(super) struct Drawing {
    pub paint: Painter,
    pub layout: Layout,
    pub open: bool,
    pub shown: f64,
    pub handle: f64,
    pub hover: Option<Item>,
    pub icons: HashMap<String, (Arc<favorites::Icon>, tiny_skia::Pixmap)>,
}
impl Drawing {
    pub fn new(scale: f64) -> Result<Self> {
        Ok(Self {
            paint: Painter::new(Canvas::new(1, 1)?),
            layout: Layout::new(scale, Side::Right, 1.0, HANDLE_AT),
            open: false,
            shown: 0.0,
            handle: 0.0,
            hover: None,
            icons: HashMap::new(),
        })
    }
    fn fill(&mut self, r: Rect, radius: f64, c: Color) -> Result<()> {
        crate::bar::paint::rounded(&mut self.paint.canvas, r, radius, paint::bytes(c));
        Ok(())
    }
    fn text(&mut self, s: &str, f: &paint::Format, r: Rect, c: Color) -> Result<()> {
        self.paint.text(s, *f, r, c);
        Ok(())
    }
    fn app_icon(&mut self, tile: &favorites::Tile, r: Rect, opacity: f32, f: &Fonts) -> Result<()> {
        if let Some(icon) = &tile.icon {
            if self
                .icons
                .get(&tile.id)
                .is_none_or(|(old, _)| !Arc::ptr_eq(old, icon))
                && let Some(bitmap) = paint::icon_pixmap(icon)
            {
                self.icons.insert(tile.id.clone(), (icon.clone(), bitmap));
            }
            if let Some((_, bitmap)) = self.icons.get(&tile.id) {
                self.paint.icon(bitmap, r, opacity);
                return Ok(());
            }
        }
        self.fill(r, 6.0 * self.layout.scale, white(0.10 * opacity))?;
        self.text(
            &tile
                .name
                .chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string(),
            &f.center,
            r,
            white(opacity),
        )
    }
    fn draw_picker(&mut self, info: &Info, card: Rect, f: &Fonts) -> Result<()> {
        let s = self.layout.scale;
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            x: card.x + x * s,
            y: card.y + y * s,
            w: w * s,
            h: h * s,
        };
        let inner = CARD_W - INSET * 2.0;
        self.text(
            "Favorite apps",
            &f.title,
            at(INSET, 12.0, inner - 54.0, 24.0),
            white(0.95),
        )?;
        self.text(
            "Done",
            &f.center,
            at(CARD_W - INSET - 48.0, 10.0, 48.0, 28.0),
            ACCENT_TEXT,
        )?;
        self.fill(at(INSET, 48.0, inner, 30.0), 8.0 * s, white(0.08))?;
        let query = if info.apps.query.is_empty() {
            "Type to search apps..."
        } else {
            &info.apps.query
        };
        self.text(
            query,
            &f.body,
            at(INSET + 8.0, 48.0, inner - 16.0, 30.0),
            white(0.85),
        )?;
        let items = self.layout.picker_items(card);
        for (i, tile) in info.apps.rows.iter().enumerate() {
            let item = Item::AppRow(i);
            let r = items.iter().find(|(id, _)| *id == item).unwrap().1;
            let alpha = if info.enabled(item) { 0.92 } else { 0.32 };
            if self.hover == Some(item) {
                self.fill(r, 6.0 * s, white(0.08))?;
            }
            self.app_icon(
                tile,
                Rect {
                    x: r.x + 3.0 * s,
                    y: r.y + 4.0 * s,
                    w: 28.0 * s,
                    h: 28.0 * s,
                },
                alpha,
                f,
            )?;
            self.text(
                &tile.name,
                &f.body,
                Rect {
                    x: r.x + 40.0 * s,
                    w: r.w - 70.0 * s,
                    ..r
                },
                white(alpha),
            )?;
            self.text(
                if tile.starred { "★" } else { "☆" },
                &f.center,
                Rect {
                    x: r.x + r.w - 28.0 * s,
                    w: 28.0 * s,
                    ..r
                },
                if tile.starred { ACCENT_TEXT } else { white(alpha) },
            )?;
        }
        if !info.apps.note.is_empty() {
            self.text(
                &info.apps.note,
                &f.small,
                at(INSET, 80.0, inner, 16.0),
                white(0.6),
            )?;
        }
        let range = if info.apps.total == 0 {
            "0 apps".into()
        } else {
            format!(
                "{}–{} of {}",
                info.apps.offset + 1,
                info.apps.offset + info.apps.rows.len(),
                info.apps.total
            )
        };
        self.text(
            &format!("{} / 8 favorites · {range}", info.apps.count),
            &f.small,
            at(INSET, 568.0, inner, 20.0),
            white(0.6),
        )?;
        self.text(
            "Wheel to scroll · Backspace to edit · Esc to close",
            &f.small,
            at(INSET, 592.0, inner, 20.0),
            white(0.45),
        )?;
        Ok(())
    }

    pub(super) fn draw(&mut self, info: Option<&Info>) -> Result<()> {
        let l = self.layout;
        let f = Fonts::new(l.scale);
        self.paint.canvas.clear();
        if let Some(info) = info.filter(|_| self.shown > 0.0) {
            self.draw_card(info, l.card_at(self.shown), &f)?;
        }
        // The handle, on top of the card passing under it.
        let alpha = if self.open || self.shown > 0.0 {
            1.0
        } else {
            self.handle as f32
        };
        if alpha > 0.0 {
            self.draw_handle(alpha)?;
        }
        Ok(())
    }

    /// A side button on the phone's frame: rounded, shaded like metal.
    fn draw_handle(&mut self, alpha: f32) -> Result<()> {
        let l = self.layout;
        let s = l.scale;
        let h = l.handle;
        // Too faint to see, but it gives the window's input shape the
        // handle's whole reach.
        self.fill(l.handle_hit(), 0.0, rgba(0.0, 0.0, 0.0, 1.0 / 255.0))?;
        self.fill(
            grow(h, 0.75 * s),
            h.w / 2.0 + 0.75 * s,
            rgba(0.0, 0.0, 0.0, 0.45 * alpha),
        )?;
        let lit = if self.hover == Some(Item::Handle) {
            0.16
        } else {
            0.0
        };
        let metal = |v: f32| rgba(v + lit, v + lit, v + lit + 0.015, alpha);
        let (from, to) = match l.side {
            Side::Right => (h.x, h.x + h.w),
            Side::Left => (h.x + h.w, h.x),
        };
        self.paint.shaded(
            h,
            h.w / 2.0,
            &[
                (0.0, metal(0.30)),
                (0.35, metal(0.68)),
                (0.6, metal(0.50)),
                (1.0, metal(0.26)),
            ],
            from,
            to,
        );
        Ok(())
    }

    fn label(&mut self, s: &str, r: Rect, f: &Fonts) -> Result<()> {
        self.text(s, &f.label, r, white(0.45))
    }

    fn switch(&mut self, r: Rect, on: bool, enabled: bool) -> Result<()> {
        let s = self.layout.scale;
        let sw = Rect {
            x: r.x + r.w - 12.0 * s - 38.0 * s,
            y: r.y + (r.h - 22.0 * s) / 2.0,
            w: 38.0 * s,
            h: 22.0 * s,
        };
        let track = match (enabled, on) {
            (false, _) => white(0.08),
            (true, true) => GREEN,
            (true, false) => white(0.20),
        };
        self.fill(sw, sw.h / 2.0, track)?;
        let cx = if on {
            sw.x + sw.w - sw.h / 2.0
        } else {
            sw.x + sw.h / 2.0
        };
        let cy = sw.y + sw.h / 2.0;
        self.paint
            .circle(cx, cy + 0.5 * s, 9.0 * s, rgba(0.0, 0.0, 0.0, 0.18));
        self.paint
            .circle(cx, cy, 9.0 * s, white(if enabled { 1.0 } else { 0.4 }));
        Ok(())
    }

    /// Hairlines between the rows of a group.
    fn separators(&mut self, group: Rect, rows: usize, step: f64) -> Result<()> {
        let s = self.layout.scale;
        for i in 1..rows {
            let y = (group.y + i as f64 * step).round();
            self.fill(
                Rect {
                    x: group.x + 12.0 * s,
                    y,
                    w: group.w - 12.0 * s,
                    h: 1.0,
                },
                0.0,
                white(0.07),
            )?;
        }
        Ok(())
    }

    fn draw_card(&mut self, info: &Info, card: Rect, f: &Fonts) -> Result<()> {
        let s = self.layout.scale;
        let card = Rect {
            h: card_height(info) * s,
            ..card
        };
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            x: card.x + x * s,
            y: card.y + y * s,
            w: w * s,
            h: h * s,
        };
        let inner = CARD_W - 2.0 * INSET;
        let radius = 14.0 * s;
        // A soft shadow, then a hairline edge, then the card.
        for i in 1..=4 {
            let d = i as f64 * 2.5 * s;
            self.fill(
                Rect {
                    y: card.y + 2.0 * s,
                    ..grow(card, d)
                },
                radius + d,
                rgba(0.0, 0.0, 0.0, 0.05),
            )?;
        }
        self.fill(grow(card, 1.0), radius + 1.0, white(0.10))?;
        self.fill(card, radius, BODY)?;

        if info.apps.editing {
            return self.draw_picker(info, card, f);
        }

        self.text(
            &info.title,
            &f.title,
            at(INSET, 14.0, inner - 30.0, 20.0),
            white(0.95),
        )?;
        self.text(
            &info.subtitle,
            &f.small,
            at(INSET, 34.0, inner - 30.0, 16.0),
            white(0.5),
        )?;
        let items = self.layout.items(card);
        let get = |i: Item| items.iter().find(|x| x.0 == i).unwrap().1;
        let close = get(Item::Close);
        let hover = self.hover == Some(Item::Close);
        self.fill(close, close.w / 2.0, white(if hover { 0.16 } else { 0.08 }))?;
        self.text("×", &f.icon, close, white(if hover { 0.9 } else { 0.65 }))?;

        // USB / Wi-Fi: the one in use raised, the one being switched to
        // tinted with the accent.
        let track = at(INSET, LINK_Y, inner, LINK_H);
        self.fill(track, 9.0 * s, white(0.07))?;
        for (item, t) in [(Item::Usb, Transport::Usb), (Item::Wifi, Transport::Wifi)] {
            let r = get(item);
            let seg = grow(r, -2.0 * s);
            let pending = info.switching == Some(t);
            let enabled = info.enabled(item);
            let hover = enabled && self.hover == Some(item);
            if pending {
                self.fill(seg, 7.0 * s, [ACCENT[0], ACCENT[1], ACCENT[2], 0.28])?;
            } else if info.link == Some(t) {
                self.fill(seg, 7.0 * s, white(if hover { 0.26 } else { 0.20 }))?;
            } else if hover {
                self.fill(seg, 7.0 * s, white(0.08))?;
            }
            let (name, c) = if pending {
                (format!("{}…", transport_name(t)), ACCENT_TEXT)
            } else if info.link == Some(t) {
                (transport_name(t).to_string(), white(1.0))
            } else if enabled {
                (transport_name(t).to_string(), white(0.75))
            } else {
                (transport_name(t).to_string(), white(0.3))
            };
            self.text(&name, &f.center, r, c)?;
        }

        // The key numbers, large.
        let tw = (inner - 2.0 * TILE_GAP) / 3.0;
        for (i, (label, caption)) in KEY_STATS.into_iter().enumerate() {
            let r = at(INSET + i as f64 * (tw + TILE_GAP), TILES_Y, tw, TILE_H);
            self.fill(r, 10.0 * s, white(0.06))?;
            let (number, unit) = split_value(info.value(label));
            let wn = self.paint.measure(number, f.big);
            let wu = if unit.is_empty() {
                0.0
            } else {
                3.0 * s + self.paint.measure(unit, f.unit)
            };
            let x = (r.x + (r.w - wn - wu) / 2.0).max(r.x + 4.0 * s);
            let line = Rect {
                x,
                y: r.y + 7.0 * s,
                w: wn + 2.0 * s,
                h: 26.0 * s,
            };
            self.text(number, &f.big, line, white(0.95))?;
            if !unit.is_empty() {
                let unit_r = Rect {
                    x: x + wn + 3.0 * s,
                    y: line.y + 3.0 * s,
                    w: (r.x + r.w - x - wn - 3.0 * s).max(0.0),
                    ..line
                };
                self.text(unit, &f.unit, unit_r, white(0.55))?;
            }
            self.text(
                caption,
                &f.caption,
                Rect {
                    y: r.y + 33.0 * s,
                    h: 14.0 * s,
                    ..r
                },
                white(0.5),
            )?;
        }

        // Phone controls, one group.
        self.label("PHONE", at(INSET, PHONE_Y, inner, 14.0), f)?;
        let group = at(INSET, PHONE_Y + LABEL, inner, 3.0 * ROW_H);
        self.fill(group, 10.0 * s, white(0.05))?;
        let enabled = info.enabled(Item::Brightness);
        let r = get(Item::Brightness);
        if enabled && self.hover == Some(Item::Brightness) {
            self.fill(grow(r, -2.0 * s), 8.0 * s, white(0.06))?;
        }
        self.text(
            info.brightness_label(),
            &f.body,
            Rect {
                x: r.x + 12.0 * s,
                w: r.w - 24.0 * s,
                ..r
            },
            if enabled { ACCENT_TEXT } else { white(0.32) },
        )?;
        for (item, label, on, enabled) in [
            (
                Item::Sound,
                "Sound on this PC",
                info.sound == Some(true),
                info.sound.is_some(),
            ),
            (Item::AutoRotate, "Auto-rotate", info.auto_rotate, true),
        ] {
            let r = get(item);
            if enabled && self.hover == Some(item) {
                self.fill(grow(r, -2.0 * s), 8.0 * s, white(0.06))?;
            }
            self.text(
                label,
                &f.body,
                Rect {
                    x: r.x + 12.0 * s,
                    w: r.w - 68.0 * s,
                    ..r
                },
                white(if enabled { 0.88 } else { 0.32 }),
            )?;
            self.switch(r, on, enabled)?;
        }
        self.separators(group, 3, ROW_H * s)?;

        self.label("APPS", at(INSET, APPS_Y, inner - 54.0, 14.0), f)?;
        let edit = get(Item::EditApps);
        if self.hover == Some(Item::EditApps) {
            self.fill(edit, 6.0 * s, white(0.10))?;
        }
        self.text("Edit", &f.center, edit, ACCENT_TEXT)?;
        for (i, tile) in info.apps.tiles.iter().enumerate() {
            let item = Item::Favorite(i);
            let r = get(item);
            let alpha = if info.enabled(item) { 0.92 } else { 0.32 };
            if self.hover == Some(item) && info.enabled(item) {
                self.fill(r, 8.0 * s, white(0.08))?;
            }
            self.app_icon(
                tile,
                Rect {
                    x: r.x + (r.w - 34.0 * s) / 2.0,
                    y: r.y + 2.0 * s,
                    w: 34.0 * s,
                    h: 34.0 * s,
                },
                alpha,
                f,
            )?;
            self.text(
                &tile.name,
                &f.caption,
                Rect {
                    y: r.y + 37.0 * s,
                    h: 15.0 * s,
                    ..r
                },
                white(alpha * 0.85),
            )?;
        }
        if info.apps.tiles.is_empty() {
            let note = if info.apps.note.is_empty() {
                "No favorites yet. Edit to choose some."
            } else {
                &info.apps.note
            };
            let r = at(INSET, FAV_Y, inner, FAV_STEP - 4.0);
            self.fill(r, 10.0 * s, white(0.04))?;
            self.text(note, &f.caption, r, white(0.5))?;
        }

        // Everything else, in a quiet list.
        let y = details_y(info);
        let rows: Vec<_> = info.details().cloned().collect();
        self.label("DETAILS", at(INSET, y, inner, 14.0), f)?;
        let group = at(INSET, y + LABEL, inner, rows.len() as f64 * DETAIL_H);
        self.fill(group, 10.0 * s, white(0.05))?;
        for (i, (label, value)) in rows.iter().enumerate() {
            let r = at(
                INSET + 12.0,
                y + LABEL + i as f64 * DETAIL_H,
                inner - 24.0,
                DETAIL_H,
            );
            self.text(label, &f.body, r, white(0.6))?;
            self.text(value, &f.value, r, white(0.92))?;
        }
        self.separators(group, rows.len(), DETAIL_H * s)?;
        Ok(())
    }
}
