//! The Settings view (its own window, or a tab).

use crate::*;

/// Which theme color a hex field edits.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ColorTarget {
    Bg,
    Text,
    Hover,
    MenuBg,
    MenuText,
}

/// The Settings window: a tabbed customization surface.
pub(crate) struct Settings {
    pub(crate) tab: usize,
    /// The section within the active tab the rail last jumped to (highlighted
    /// in the nested sidebar list).
    pub(crate) section: usize,
    /// Scrolls the content pane so a rail sub-item can jump to its section.
    content_scroll: ScrollHandle,
    pub(crate) focus: FocusHandle,
    /// The action whose keystroke is currently being recorded, if any.
    recording: Option<KeyAction>,
    /// In-progress hex color entry: (which color, typed hex digits).
    color_edit: Option<(ColorTarget, String)>,
    /// In-progress typed entry for the search-window opacity (the digits shown
    /// while the value field is focused). `None` when not editing.
    opacity_edit: Option<String>,
    /// Why making Shuffle the default folder app failed (shown under its toggle).
    folder_app_error: Option<String>,
    /// The floating settings search, while open: (query, highlighted result).
    pub(crate) search: Option<(String, usize)>,
    /// The setting a search result jumped to, highlighted briefly.
    pub(crate) flash: Option<SettingsFlash>,
    /// Bumped per jump, so an older jump's timer doesn't clear a newer flash.
    pub(crate) flash_seq: u64,
}

/// A search jump in flight: which row to highlight, and whether it still has
/// to be scrolled into view (done once, from the row's own measured position).
pub(crate) struct SettingsFlash {
    pub(crate) anchor: String,
    pub(crate) scroll_pending: Rc<Cell<bool>>,
}

/// Section names shown as nested rail items for a settings tab (and the order
/// they appear in the content pane, after the page header at child index 0).
pub(crate) fn tab_sections(tab: usize) -> &'static [&'static str] {
    match tab {
        0 => &[
            tn!("Language"),
            tn!("Explorer"),
            tn!("Window"),
            tn!("Inspector"),
            tn!("Command Palette"),
            tn!("Sidebar"),
            tn!("Connections"),
            tn!("Script Actions"),
            tn!("Software Update"),
            tn!("Developer"),
        ],
        2 => &[tn!("Theme"), tn!("Interface Size"), tn!("Colors"), tn!("Menu"), tn!("App Icon"), tn!("Icon Pack")],
        _ => &[],
    }
}

impl Settings {
    /// Settings › Window: remember the last size, or a fixed launch size set
    /// with steppers or taken from the window as it is now.
    fn window_size_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = prefs();
        let mut rows = vec![
            toggle_row(
                "tg-hide-titlebar",
                tr("Hide title bar"),
                tr("Hide the title bar so the window starts directly with the tabs. The traffic lights sit at the top of the sidebar."),
                p.hide_titlebar,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.hide_titlebar = !np.hide_titlebar;
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
            toggle_row(
                "tg-window-remember",
                tr("Remember window size"),
                tr("Open at the size the window had when you last quit Shuffle. Turn off to always open at the size below."),
                p.window_remember,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.window_remember = !np.window_remember;
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        ];
        if p.window_remember {
            return rows;
        }
        let step = |v: u16, up: bool, lo: u16, hi: u16| {
            if up { v.saturating_add(WINDOW_STEP).min(hi) } else { v.saturating_sub(WINDOW_STEP).max(lo) }
        };
        rows.push(
            stepper_row(
                "st-window-w",
                tr("Width"),
                tr("Window width when Shuffle opens, in points."),
                p.window_w.to_string(),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.window_w = step(np.window_w, false, WINDOW_W_MIN, WINDOW_W_MAX);
                    apply_prefs(np, cx);
                    cx.notify();
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.window_w = step(np.window_w, true, WINDOW_W_MIN, WINDOW_W_MAX);
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        rows.push(
            stepper_row(
                "st-window-h",
                tr("Height"),
                tr("Window height when Shuffle opens, in points."),
                p.window_h.to_string(),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.window_h = step(np.window_h, false, WINDOW_H_MIN, WINDOW_H_MAX);
                    apply_prefs(np, cx);
                    cx.notify();
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.window_h = step(np.window_h, true, WINDOW_H_MIN, WINDOW_H_MAX);
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        let (w, h) = MAIN_WINDOW_SIZE.get();
        rows.push(
            button_row(
                "bt-window-current",
                tr("Use current size"),
                &trf!("Resize the window the way you like it, then click to open at that size ({width} \u{d7} {height} now).", width = w.round(), height = h.round()),
                tr("Use current size"),
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let (w, h) = MAIN_WINDOW_SIZE.get();
                    let mut np = prefs();
                    np.window_w = (w.round() as u16).clamp(WINDOW_W_MIN, WINDOW_W_MAX);
                    np.window_h = (h.round() as u16).clamp(WINDOW_H_MIN, WINDOW_H_MAX);
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        rows
    }

    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        // Repaint when the shared update-check state changes (the check runs
        // async; the main window may also drive it).
        cx.observe_global::<UpdateCheckGlobal>(|_, cx| cx.notify()).detach();
        Settings {
            tab: 0,
            section: 0,
            content_scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            recording: None,
            color_edit: None,
            opacity_edit: None,
            folder_app_error: None,
            search: None,
            flash: None,
            flash_seq: 0,
        }
    }

    /// Go to a search result: switch tab, scroll to the row, highlight it.
    pub(crate) fn jump_to_setting(&mut self, item: &SettingsSearchItem, cx: &mut Context<Self>) {
        self.search = None;
        self.recording = None;
        self.color_edit = None;
        self.opacity_edit = None;
        if self.tab != item.tab {
            self.tab = item.tab;
            self.content_scroll.set_offset(point(px(0.0), px(0.0)));
        }
        if let Some(i) = tab_sections(item.tab).iter().position(|s| *s == item.section) {
            self.section = i;
        }
        self.flash_seq += 1;
        let seq = self.flash_seq;
        self.flash = Some(SettingsFlash {
            anchor: item.anchor.clone(),
            scroll_pending: Rc::new(Cell::new(true)),
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(SETTINGS_FLASH_MS + 100)).await;
            let _ = this.update(cx, |this, cx| {
                if this.flash_seq == seq {
                    this.flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Keys while the settings search is open: type to search, ↑/↓ pick,
    /// Enter jumps, Esc closes.
    pub(crate) fn handle_search_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let m = &ks.modifiers;
        let Some((query, sel)) = self.search.as_mut() else {
            return;
        };
        match ks.key.as_str() {
            "escape" => self.search = None,
            "backspace" if m.platform => query.clear(),
            "backspace" if m.alt => {
                let cut = prev_word_boundary(query, query.chars().count());
                query.truncate(char_byte(query, cut));
            }
            "backspace" => {
                query.pop();
            }
            "up" => *sel = sel.saturating_sub(1),
            "down" => *sel += 1,
            "enter" => {
                let results = search_settings(query);
                if let Some(item) = results.get((*sel).min(results.len().saturating_sub(1))).cloned() {
                    self.jump_to_setting(&item, cx);
                }
            }
            "f" if m.platform => {}
            _ => {
                if !(m.platform || m.control) {
                    if let Some(ch) = ks.key_char.as_ref() {
                        query.push_str(ch);
                        *sel = 0;
                    }
                }
            }
        }
        if let Some((query, sel)) = self.search.as_mut() {
            let n = search_settings(query).len();
            *sel = (*sel).min(n.saturating_sub(1));
        }
        cx.notify();
    }

    /// The floating search: a pill when closed; the query box and results
    /// when open. Sits over the top-right of the settings content.
    pub(crate) fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let Some((query, sel)) = self.search.as_ref() else {
            return div()
                .id("settings-search-pill")
                .absolute()
                .top(px(12.0))
                .right(px(20.0))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(28.0))
                .rounded_full()
                .cursor_pointer()
                .bg(Theme::alpha(t.surface, 0xf2))
                .border_1()
                .border_color(rgb(t.border))
                .shadow_md()
                .text_xs()
                .text_color(rgb(t.text_muted))
                .hover(|s| s.bg(rgb(t.hover)))
                .child("\u{1f50d}")
                .child(tr("Search settings"))
                .child(div().text_color(rgb(t.text_dim)).child("\u{2318}F"))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.search = Some((String::new(), 0));
                    window.focus(&this.focus);
                    cx.notify();
                }))
                .into_any_element();
        };
        let results = search_settings(query);
        let sel = (*sel).min(results.len().saturating_sub(1));
        let tabs = SETTINGS_TAB_NAMES;
        let rows: Vec<AnyElement> = results
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let on = i == sel;
                let target = item.clone();
                div()
                    .id(("settings-hit", i))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py(px(6.0))
                    .rounded_md()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(t.selected)))
                    .when(!on, |d| d.hover(|s| s.bg(rgb(t.hover))))
                    .child(div().min_w_0().truncate().text_color(rgb(t.text)).child(tr(&item.title).to_string()))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(t.text_dim))
                            .child(format!("{} \u{203a} {}", tr(tabs[item.tab]), tr(&item.section))),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.jump_to_setting(&target, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let field = if query.is_empty() {
            div()
                .flex()
                .items_center()
                .child(div().flex_none().w(px(1.5)).h(px(14.0)).bg(rgb(t.text)))
                .child(div().pl_1().text_color(rgb(t.text_dim)).child(tr("Search settings\u{2026}")))
        } else {
            div()
                .flex()
                .items_center()
                .text_color(rgb(t.text))
                .child(query.clone())
                .child(div().flex_none().w(px(1.5)).h(px(14.0)).bg(rgb(t.text)))
        };
        div()
            .id("settings-search")
            .absolute()
            .top(px(12.0))
            .right(px(20.0))
            .w(px(380.0))
            .flex()
            .flex_col()
            .rounded_lg()
            .bg(Theme::alpha(t.surface, 0xf7))
            .border_1()
            .border_color(rgb(t.accent))
            .shadow_lg()
            .occlude()
            // Presses inside the search don't reach the page's close handler.
            .on_any_mouse_down(|_, _, cx: &mut App| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(34.0))
                    .child(div().flex_none().text_color(rgb(t.text_dim)).child("\u{1f50d}"))
                    .child(div().flex_1().min_w_0().child(field)),
            )
            .when(!query.trim().is_empty(), |d| {
                d.child(div().h(px(1.0)).bg(rgb(t.border))).child(if rows.is_empty() {
                    div()
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(rgb(t.text_dim))
                        .child(tr("No matching settings"))
                        .into_any_element()
                } else {
                    div().flex().flex_col().p_1().children(rows).into_any_element()
                })
            })
            .into_any_element()
    }

    /// Kick off a GitHub check from the Settings "Updates" row.
    fn start_update_check(&self, cx: &mut Context<Self>) {
        cx.set_global(UpdateCheckGlobal(UpdateCheck::Checking));
        cx.spawn(async move |_, cx| {
            let tag = cx.background_spawn(async move { fetch_latest_tag() }).await;
            let next = match tag {
                None => UpdateCheck::Failed,
                Some(tag) => {
                    if parse_version(&tag) > parse_version(env!("CARGO_PKG_VERSION")) {
                        UpdateCheck::Available(tag)
                    } else {
                        UpdateCheck::UpToDate
                    }
                }
            };
            let _ = cx.update(|cx| cx.set_global(UpdateCheckGlobal(next)));
        })
        .detach();
    }

    /// Route key events: opacity/hex entry first, then keybind recording;
    /// otherwise a bare Esc closes the Settings window (not the Settings tab,
    /// where Esc keeps its browser meaning).
    fn handle_settings_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.opacity_edit.is_some() {
            self.handle_opacity_key(ev, cx);
        } else if self.color_edit.is_some() {
            self.handle_hex_key(ev, cx);
        } else if self.recording.is_some() {
            self.handle_keybind_key(ev, cx);
        } else if self.search.is_some() {
            self.handle_search_key(ev, cx);
        } else {
            let ks = &ev.keystroke;
            let m = &ks.modifiers;
            let bare = !(m.platform || m.control || m.alt || m.shift || m.function);
            let cmd_only = m.platform && !(m.control || m.alt || m.shift || m.function);
            // ⌘F or / opens the floating settings search.
            if (ks.key == "f" && cmd_only) || (ks.key == "/" && bare) {
                self.search = Some((String::new(), 0));
                cx.notify();
                cx.stop_propagation();
                return;
            }
            let own_window = window.root::<Settings>().flatten().is_some();
            if ks.key == "escape" && bare && own_window {
                window.remove_window();
            }
            return;
        }
        // Embedded as a tab, the browser's key handler sits above us —
        // keys typed into a Settings field mustn't also act there.
        cx.stop_propagation();
    }

    /// Capture typed digits for the search-window opacity field; each edit
    /// applies live (clamped 40–100), Enter/Esc finish. Typing "30" sets 30%.
    fn handle_opacity_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let apply = |s: &str, cx: &mut Context<Self>| {
            if let Ok(n) = s.parse::<u8>() {
                let mut np = prefs();
                np.palette_opacity = n.clamp(20, 100);
                apply_prefs(np, cx);
            }
        };
        match ev.keystroke.key.as_str() {
            "escape" | "enter" | "tab" => {
                // Commit whatever's typed (clamped), then leave edit mode.
                if let Some(s) = self.opacity_edit.take() {
                    if !s.is_empty() {
                        apply(&s, cx);
                    }
                }
                cx.notify();
            }
            "backspace" => {
                if let Some(s) = self.opacity_edit.as_mut() {
                    s.pop();
                }
                if let Some(s) = self.opacity_edit.clone() {
                    if !s.is_empty() {
                        apply(&s, cx);
                    }
                }
                cx.notify();
            }
            _ => {
                if let Some(ch) = ev.keystroke.key_char.as_ref() {
                    if let Some(s) = self.opacity_edit.as_mut() {
                        for c in ch.chars() {
                            // Up to 3 digits ("100"); ignore anything else.
                            if c.is_ascii_digit() && s.len() < 3 {
                                s.push(c);
                            }
                        }
                    }
                    // Apply live as they type so the preview updates.
                    if let Some(s) = self.opacity_edit.clone() {
                        if !s.is_empty() {
                            apply(&s, cx);
                        }
                    }
                    cx.notify();
                }
            }
        }
    }

    /// Capture typed hex digits for a color field; Enter applies, Esc cancels.
    fn handle_hex_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some((target, _)) = self.color_edit.clone() else {
            return;
        };
        match ev.keystroke.key.as_str() {
            "escape" => {
                self.color_edit = None;
                cx.notify();
            }
            "backspace" => {
                if let Some((_, s)) = self.color_edit.as_mut() {
                    s.pop();
                }
                cx.notify();
            }
            "enter" => {
                if let Some((_, s)) = &self.color_edit {
                    if let Ok(c) = u32::from_str_radix(s, 16) {
                        match target {
                            ColorTarget::Bg => {
                                let mut nt = theme();
                                nt.bg = c;
                                apply_theme(nt, cx);
                            }
                            ColorTarget::Text => {
                                let mut nt = theme();
                                nt.text = c;
                                apply_theme(nt, cx);
                            }
                            ColorTarget::Hover => {
                                let mut nt = theme();
                                nt.hover = c;
                                apply_theme(nt, cx);
                            }
                            ColorTarget::MenuBg => {
                                let mut nm = menu_style();
                                nm.bg = c;
                                nm.custom = true;
                                apply_menu_style(nm, cx);
                            }
                            ColorTarget::MenuText => {
                                let mut nm = menu_style();
                                nm.text = c;
                                nm.custom = true;
                                apply_menu_style(nm, cx);
                            }
                        }
                    }
                }
                self.color_edit = None;
                cx.notify();
            }
            _ => {
                if let Some(ch) = ev.keystroke.key_char.as_ref() {
                    // Accept up to 6 hex digits.
                    if let Some((_, s)) = self.color_edit.as_mut() {
                        for c in ch.chars() {
                            if c.is_ascii_hexdigit() && s.len() < 6 {
                                s.push(c.to_ascii_lowercase());
                            }
                        }
                    }
                    cx.notify();
                }
            }
        }
    }

    /// Capture the next keystroke for the action being rebound.
    fn handle_keybind_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(action) = self.recording else {
            return;
        };
        let ks = &ev.keystroke;
        let key = ks.key.as_str();
        let m = &ks.modifiers;
        let bare = !(m.platform || m.control || m.alt || m.shift || m.function);
        match key {
            "escape" if bare => {}
            // A bare ⌫ clears; with modifiers (⇧⌫, ⌥⌘⌫…) it is recorded.
            "backspace" if bare => {
                let mut km = keymap();
                km.set(action, None);
                apply_keymap(km, cx);
            }
            // Ignore lone modifier presses; wait for a real key.
            "cmd" | "ctrl" | "alt" | "shift" | "function" => return,
            _ => {
                let mut km = keymap();
                km.set(action, Some(canon_keystroke(ks)));
                apply_keymap(km, cx);
            }
        }
        self.recording = None;
        cx.notify();
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        apply_ui_scale(window);
        let t = theme();
        let tabs = [(tn!("General"), "\u{2699}"), (tn!("Keybinds"), "\u{2318}"), (tn!("Customization"), "\u{25d0}")];

        // Left tab rail.
        let mut tab_items: Vec<AnyElement> = Vec::new();
        for (i, (name, glyph)) in tabs.iter().enumerate() {
            let active = i == self.tab;
            tab_items.push(
                div()
                    .id(("tab", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .mx_2()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(if active { rgb(t.text) } else { rgb(t.text_muted) })
                    .when(active, |s| s.bg(rgb(t.surface)))
                    .when(!active, |s| s.hover(|s| s.bg(rgb(t.hover))))
                    .child(
                        div()
                            .w(px(16.0))
                            .flex()
                            .justify_center()
                            .text_color(if active { rgb(t.accent) } else { rgb(t.text_dim) })
                            .child(glyph.to_string()),
                    )
                    .child(tr(name).to_string())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.tab = i;
                        this.section = 0;
                        this.content_scroll.set_offset(point(px(0.0), px(0.0)));
                        cx.notify();
                    }))
                    .into_any_element(),
            );

            // Nested section links under the active tab — click to jump.
            if i == self.tab {
                for (si, sname) in tab_sections(i).iter().enumerate() {
                    let active_sec = si == self.section;
                    tab_items.push(
                        div()
                            .id(("sec", i * 100 + si))
                            .flex()
                            .items_center()
                            .py_1()
                            .mx_2()
                            .pl(px(34.0))
                            .pr_2()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(if active_sec { rgb(t.text) } else { rgb(t.text_muted) })
                            .when(active_sec, |s| s.bg(rgb(t.hover)))
                            .when(!active_sec, |s| s.hover(|s| s.bg(rgb(t.hover))))
                            .child(div().min_w_0().truncate().child(tr(sname)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.section = si;
                                this.content_scroll.scroll_to_top_of_item(si + 1);
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
            }
        }

        let rail = div()
            .flex_none()
            .w(px(196.0))
            .h_full()
            .pt_3()
            .flex()
            .flex_col()
            .gap_1()
            .bg(rgb(t.sidebar))
            .border_r_1()
            .border_color(rgb(t.border))
            .child(
                div()
                    .px_4()
                    .pb_2()
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(t.text))
                    .child(tr("Settings")),
            )
            .children(tab_items);

        // Rows built below check this to draw the search highlight.
        SETTINGS_FLASH.with(|f| {
            *f.borrow_mut() = self.flash.as_ref().map(|fl| FlashTarget {
                anchor: fl.anchor.clone(),
                scroll_pending: fl.scroll_pending.clone(),
                scroll: self.content_scroll.clone(),
                seq: self.flash_seq,
            });
        });
        let children = match self.tab {
            0 => self.render_general(cx),
            1 => self.render_keybinds(cx),
            _ => self.render_customization(cx),
        };
        SETTINGS_FLASH.with(|f| *f.borrow_mut() = None);
        let search = self.render_search(cx);

        div()
            .flex()
            .size_full()
            .bg(rgb(t.bg))
            .text_sm()
            .text_color(rgb(t.text))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_settings_key(ev, window, cx);
            }))
            // A press anywhere outside the open search closes it.
            .on_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                if this.search.take().is_some() {
                    cx.notify();
                }
            }))
            .child(rail)
            .child(
                // Relative wrapper so the scrollbar thumb can overlay the
                // scrolling content at the right edge.
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        // The section blocks are direct children so a rail link
                        // can scroll_to_top_of_item(section_index + 1) to jump.
                        div()
                            .id("settings-content")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.content_scroll)
                            .flex()
                            .flex_col()
                            .gap_4()
                            .p_5()
                            .children(children),
                    )
                    .children(static_scrollbar_thumb(&self.content_scroll))
                    .child(search),
            )
    }
}

impl Settings {
    /// Settings › Language: a button per language, those nobody has checked
    /// marked Beta, and how to correct the one in use.
    fn language_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme();
        let chosen = prefs().language;
        let badge = || {
            div().px_1().rounded_sm().text_xs().text_color(rgb(t.accent)).border_1().border_color(rgb(t.accent)).child(tr("Beta"))
        };
        let info = |id: (&'static str, usize), note: String| {
            div().id(id).text_color(rgb(t.text_muted)).hover(|s| s.text_color(rgb(t.text))).child("\u{24d8}").tooltip(tip(note))
        };
        let system = (None, tr("Same as macOS"), false);
        let all = std::iter::once(system).chain(lang::LANGUAGES.iter().map(|l| (Some(l.code), l.name, l.beta)));
        let buttons = all.enumerate().map(|(i, (code, name, beta))| {
            let selected = code == chosen;
            div()
                .id(("language", i))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(28.0))
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(rgb(if selected { t.accent } else { t.border }))
                .bg(rgb(t.surface))
                .hover(|s| s.border_color(rgb(t.accent)))
                .child(name)
                .when(beta, |d| d.child(badge()).child(info(("language-info", i), translation_note(code))))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.language = code;
                    apply_prefs(np, cx);
                    cx.notify();
                }))
        });
        let mut rows = vec![div().w_full().flex().flex_wrap().gap_2().children(buttons).into_any_element()];
        let now = lang::current();
        if now.beta {
            let note = translation_note(Some(now.code));
            let open = |_: &ClickEvent, _: &mut Window, cx: &mut App| cx.open_url(lang::HELP_URL);
            rows.push(button_row("bt-translation", &format!("{} \u{b7} {}", now.name, tr("Beta")), &note, tr("Suggest a Correction"), open).into_any_element());
        }
        rows
    }

    /// One switch per Favorite; right-click → Remove from Favorites in
    /// the sidebar turns one off.
    fn favorite_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let hidden = hidden_favorites();
        sidebar_favorites()
            .into_iter()
            .enumerate()
            .map(|(i, fav)| {
                let shown = !hidden.contains(&fav.id);
                // The row's own id keeps the switch ids ("tg-fav") apart.
                div()
                    .id(("fav-row", i))
                    .child(toggle_row(
                        "tg-fav",
                        &trf!("Show {label} in Favorites", label = fav.label),
                        &display_path(&fav.path),
                        shown,
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            set_favorite_hidden(&fav.id, shown);
                            cx.refresh_windows();
                        }),
                    ))
                    .into_any_element()
            })
            .collect()
    }

    /// The search-window-opacity row: title/description on the left, and on the
    /// right a −/+ stepper around a **typable** value. Click the number to edit
    /// it and just type (e.g. "30" → 30%); Enter/Esc/click-away commit.
    fn render_opacity_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let pct = prefs().palette_opacity;
        let editing = self.opacity_edit.clone();

        let step_btn = |bid: &'static str, glyph: &'static str, delta: i16| {
            div()
                .id(bid)
                .flex_none()
                .w(px(24.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(t.surface))
                .text_color(rgb(t.text))
                .hover(|s| s.bg(rgb(t.hover)))
                .child(glyph)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    // Stepping also leaves the typing field, committing nothing extra.
                    this.opacity_edit = None;
                    let mut np = prefs();
                    let next = (np.palette_opacity as i16 + delta).clamp(20, 100);
                    np.palette_opacity = next as u8;
                    apply_prefs(np, cx);
                    cx.notify();
                }))
        };

        // The value: an editable field when focused, else a clickable label.
        let value: AnyElement = match &editing {
            Some(s) => div()
                .id("opacity-value")
                .flex_none()
                .min_w(px(52.0))
                .px_2()
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .bg(rgb(t.bg))
                .border_1()
                .border_color(rgb(t.accent))
                .text_color(rgb(t.text))
                .child(s.clone())
                // A caret so it reads as an active text field.
                .child(div().w(px(1.5)).h(px(13.0)).ml(px(1.0)).bg(rgb(t.text)))
                .child("%")
                .into_any_element(),
            None => div()
                .id("opacity-value")
                .flex_none()
                .min_w(px(52.0))
                .px_2()
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .cursor_text()
                .text_color(rgb(t.text))
                .hover(|s| s.bg(rgb(t.hover)))
                .child(format!("{pct}%"))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    // Start empty so the user can just type the number they want.
                    this.opacity_edit = Some(String::new());
                    window.focus(&this.focus);
                    cx.notify();
                }))
                .into_any_element(),
        };

        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_color(rgb(t.text)).child(tr("Search window opacity")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(t.text_muted))
                            .child(tr("How opaque the Cmd+P search window is. Click the number to type a value (20–100). Lower lets the explorer show through.")),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(step_btn("opacity-dec", "\u{2212}", -1))
                    .child(value)
                    .child(step_btn("opacity-inc", "+", 1)),
            )
            .into_any_element()
    }

    /// The interface-size row: a −/+ stepper (5% steps) and a Reset button
    /// when the size isn't 100%. Applies live to every window.
    fn render_ui_scale_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let pct = prefs().ui_scale;

        let step_btn = |bid: &'static str, glyph: &'static str, delta: i16, enabled: bool| {
            div()
                .id(bid)
                .flex_none()
                .w(px(24.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .bg(rgb(t.surface))
                .text_color(rgb(if enabled { t.text } else { t.text_muted }))
                .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(rgb(t.hover))))
                .child(glyph)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    step_ui_scale(delta, cx);
                    cx.notify();
                }))
        };

        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_color(rgb(t.text)).child(tr("Interface size")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(t.text_muted))
                            .child(trf!("{min}\u{2013}{max}%. Also \u{2303}\u{2318}= / \u{2303}\u{2318}\u{2212} / \u{2303}\u{2318}0 (rebindable under Shortcuts).", min = UI_SCALE_MIN, max = UI_SCALE_MAX)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(pct != 100, |d| {
                        d.child(
                            div()
                                .id("ui-scale-reset")
                                .px_2()
                                .h(px(24.0))
                                .flex()
                                .items_center()
                                .rounded_md()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(t.text_muted))
                                .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                                .child(tr("Reset"))
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                    step_ui_scale(0, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(step_btn("ui-scale-dec", "\u{2212}", -1, pct > UI_SCALE_MIN))
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(52.0))
                            .h(px(24.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(t.text))
                            .child(format!("{pct}%")),
                    )
                    .child(step_btn("ui-scale-inc", "+", 1, pct < UI_SCALE_MAX)),
            )
            .into_any_element()
    }

    /// The General tab as an ordered list of blocks: page header, then one card
    /// per section (matching `tab_sections(0)`), then the reset button. Returned
    /// as separate children so the rail can scroll to any section.
    fn render_general(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = prefs();
        let t = theme();
        let script_count = discover_script_actions().len();

        let scripts_folder_row = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_color(rgb(t.text)).child(tr("Scripts folder")))
                    .child(div().text_xs().text_color(rgb(t.text_muted)).child(trf!("Scripts loaded: {count}. The README there explains the format.", count = script_count))),
            )
            .child(
                div()
                    .id("open-scripts")
                    .flex_none()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(t.surface))
                    .text_color(rgb(t.text))
                    .hover(|s| s.bg(rgb(t.hover)))
                    .active(|s| s.bg(rgb(t.selected)))
                    .child(tr("Open Scripts Folder"))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, _| {
                        if let Some(dir) = ensure_scripts_dir() {
                            let _ = Command::new("open").arg(&dir).spawn();
                        }
                    })),
            )
            .into_any_element();

        // Connections (SFTP) section rows: the auth-mode choice, then the saved
        // servers with a Remove button each, then how to add more.
        let mut connection_rows: Vec<AnyElement> = Vec::new();
        connection_rows.push(
            toggle_row(
                "tg-ssh-system",
                tr("Use my ~/.ssh configuration"),
                tr("On: connect using your existing SSH keys, ~/.ssh/config aliases, and \
                 known_hosts — nothing is stored in the app. Off: use the private-key \
                 path you set per server."),
                p.ssh_use_system,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.ssh_use_system = !np.ssh_use_system;
                    np.ssh_configured = true;
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        connection_rows.push(
            toggle_row(
                "tg-ssh-config-hosts",
                tr("Show ~/.ssh/config hosts in the sidebar"),
                tr("Every Host alias in your SSH config (and the files it includes) appears \
                 under Servers, ready to click. Wildcard patterns are left out."),
                p.ssh_config_hosts,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.ssh_config_hosts = !np.ssh_config_hosts;
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        connection_rows.push(
            toggle_row(
                "tg-ssh-native",
                tr("Built-in SSH engine"),
                tr("One fast connection per server with transfer progress, pause and resume, \
                 automatic reconnect, and a prompt before trusting a new server. It still \
                 follows your ~/.ssh/config. Off: use the ssh and sftp commands instead."),
                p.ssh_native,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let mut np = prefs();
                    np.ssh_native = !np.ssh_native;
                    ssh::reset();
                    apply_prefs(np, cx);
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
        let servers = sftp_servers();
        if servers.is_empty() {
            connection_rows.push(
                div()
                    .text_xs()
                    .text_color(rgb(t.text_dim))
                    .child(
                        tr("No saved servers yet. Add one from the sidebar: Connect to \
                         Server\u{2026} then enter sftp://user@host (or an ~/.ssh alias)."),
                    )
                    .into_any_element(),
            );
        } else {
            for (i, s) in servers.iter().enumerate() {
                let srv = s.clone();
                connection_rows.push(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_color(rgb(t.text)).child(s.name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(t.text_muted))
                                        .child(format!("sftp://{}", s.display())),
                                ),
                        )
                        .child(
                            div()
                                .id(("sftp-remove", i))
                                .flex_none()
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(t.hover))
                                .text_color(rgb(t.text))
                                .hover(|s| s.border_color(rgb(0xd9544f)).text_color(rgb(0xd9544f)))
                                .border_1()
                                .border_color(rgb(t.border))
                                .child(tr("Remove"))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    if srv.use_password {
                                        keychain_delete_password(&srv);
                                    }
                                    let list: Vec<SftpServer> = sftp_servers()
                                        .into_iter()
                                        .filter(|x| x.display() != srv.display())
                                        .collect();
                                    apply_sftp_servers(list, cx);
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
        }

        vec![
            settings_header(
                tr("General"),
                tr("How the explorer behaves and what the side panels show."),
            )
            .into_any_element(),
            settings_section(
                tn!("Language"),
                Some(tr("Shuffle follows your Mac unless you pick one here.")),
                self.language_rows(cx),
            ),
            settings_section(
                tn!("Explorer"),
                Some(tr("Navigation and the file list.")),
                vec![
                    toggle_row(
                        "tg-settings-tab",
                        tr("Open Settings in a tab"),
                        tr("Show Settings as a tab in the main window (\u{2318}, switches to it if it's already open) instead of a separate window."),
                        p.settings_in_tab,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.settings_in_tab = !np.settings_in_tab;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-show-parent",
                        tr("Show \u{201c}..\u{201d} (up one level)"),
                        tr("Show the leading \u{201c}..\u{201d} entry in list view that navigates to the parent folder."),
                        p.show_parent,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.show_parent = !np.show_parent;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-double-click-folders",
                        tr("Double-click to open folders"),
                        tr("A single click only selects a folder; double-click opens it, like Finder. Off by default (a single click opens)."),
                        p.double_click_folders,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.double_click_folders = !np.double_click_folders;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-enter-opens",
                        tr("Return opens items"),
                        tr("Return enters the selected folder or opens the selected file. Off by default: Return renames, like Finder (F2 always renames)."),
                        p.enter_opens,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.enter_opens = !np.enter_opens;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-default-folder-app",
                        tr("Open folders in Shuffle"),
                        &match &self.folder_app_error {
                            None => tr("Make Shuffle the default app for folders, so \u{201c}open .\u{201d} in Terminal and folders opened from other apps show up here instead of Finder. Finder itself keeps working. Turn off to hand folders back to Finder.").to_string(),
                            Some(e) => trf!("\u{26a0} Couldn\u{2019}t change the default folder app: {error}", error = e),
                        },
                        default_folder_app_cached(),
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            let want = !default_folder_app_cached();
                            match set_default_folder_app(want) {
                                Ok(()) => {
                                    this.folder_app_error = None;
                                    DEFAULT_FOLDER_APP.store(is_default_folder_app(), Ordering::Relaxed);
                                }
                                Err(e) => this.folder_app_error = Some(e),
                            }
                            cx.notify();
                        }),
                    )
                    .into_any_element(),

                    toggle_row(
                        "tg-filter-button",
                        tr("Filter button"),
                        tr("Show the always-on \u{201c}Filter\u{201d} button in the bottom-right corner. Pressing / still opens the filter either way."),
                        p.show_filter_button,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.show_filter_button = !np.show_filter_button;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-terminal",
                        tr("Terminal mode"),
                        tr("Show a command input at the bottom to move through the explorer like a terminal (with path/command autocomplete)."),
                        p.terminal,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.terminal = !np.terminal;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-term-history",
                        tr("Terminal history"),
                        tr("Show a scrollback of what you've typed and command output above the input (otherwise it's just the input line)."),
                        p.term_history,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.term_history = !np.term_history;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-tag-row-tint",
                        tr("Color rows by tags"),
                        tr("Fill list rows with their Finder tag colors instead of showing a small dot. Multiple tags are shown as staggered bands."),
                        p.tag_row_tint,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.tag_row_tint = !np.tag_row_tint;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ],
            ),
            settings_section(
                tn!("Window"),
                Some(tr("The size Shuffle opens at.")),
                self.window_size_rows(cx),
            ),
            settings_section(
                tn!("Inspector"),
                Some(tr("The side panel shown when you click a file.")),
                vec![
                    toggle_row(
                        "tg-preview",
                        tr("Preview"),
                        tr("Click a file once to preview it (images, PDFs, documents, \u{2026}) in the inspector panel."),
                        p.preview,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.preview = !np.preview;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-preview-pages",
                        tr("Preview page controls"),
                        tr("Show \u{2039} \u{203a} arrows under multi-page PDF previews to flip through the pages without opening the file."),
                        p.preview_pages,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.preview_pages = !np.preview_pages;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-info",
                        tr("Information"),
                        tr("Click a file once to see its details (kind, size, dates, dimensions, color space, and more) in the inspector panel."),
                        p.info,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.info = !np.info;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ],
            ),
            settings_section(
                tn!("Command Palette"),
                Some(tr("The Cmd+P search and actions.")),
                vec![
                    toggle_row(
                        "tg-palette-history",
                        tr("Command palette history"),
                        tr("Give Cmd+P its own query history: press Up/Down in the palette to cycle through your previous searches."),
                        p.palette_history,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.palette_history = !np.palette_history;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    self.render_opacity_row(cx),
                    // Live sample so the opacity change is visible immediately.
                    palette_opacity_preview(),
                ],
            ),
            settings_section(
                tn!("Sidebar"),
                None,
                vec![
                    toggle_row(
                        "tg-groups",
                        tr("Sidebar groups"),
                        tr("Create custom groups of files/folders in the sidebar. Right-click the sidebar to make a group, then right-click any item to add it."),
                        p.groups_enabled,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.groups_enabled = !np.groups_enabled;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-explorer-tree",
                        tr("Explorer folder tree"),
                        tr("Turn the sidebar into a navigation tree like Windows Explorer: every folder gets a \u{25b8} to expand its subfolders in place, and a This Mac section adds your home folder and disk, with the open folder revealed automatically."),
                        p.explorer_tree,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.explorer_tree = !np.explorer_tree;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    toggle_row(
                        "tg-waterfall",
                        tr("Waterfall folder tree"),
                        tr("Show an expandable tree of the current folder's subfolders at the bottom of the sidebar. Click a triangle to drill in, click a name to open it in the pane."),
                        p.waterfall,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.waterfall = !np.waterfall;
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    stepper_row(
                        "st-recents",
                        tr("Recent folders"),
                        tr("How many recently-visited folders to show in the sidebar (0 hides the Recents section)."),
                        if p.recent_limit == 0 {
                            tr("Off").to_string()
                        } else {
                            p.recent_limit.to_string()
                        },
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.recent_limit = np.recent_limit.saturating_sub(1);
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.recent_limit = (np.recent_limit + 1).min(RECENTS_CAP);
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ]
                .into_iter()
                .chain(self.favorite_rows(cx))
                .collect(),
            ),
            settings_section(
                tn!("Connections"),
                Some(tr("SFTP servers — browse remote hosts over SSH from the sidebar.")),
                connection_rows,
            ),
            settings_section(
                tn!("Script Actions"),
                Some(tr("Run your own shell scripts from the right-click menu.")),
                vec![
                    toggle_row(
                        "tg-script-actions",
                        tr("Run script actions"),
                        tr("Show your own shell scripts (from the Scripts folder) in the right-click menu for matching files, and run them with the selected paths. Only scripts you put there run \u{2014} treat it like your ~/bin."),
                        p.script_actions,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut np = prefs();
                            np.script_actions = !np.script_actions;
                            if np.script_actions {
                                ensure_scripts_dir();
                            }
                            apply_prefs(np, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    scripts_folder_row,
                ],
            ),
            settings_section(
                tn!("Software Update"),
                None,
                vec![self.render_update_row(cx)],
            ),
            settings_section(
                tn!("Developer"),
                Some(tr("Diagnostics for checking performance.")),
                vec![toggle_row(
                    "tg-show-fps",
                    tr("Frame rate meter"),
                    tr("Show a live FPS readout in the top-right of the explorer window. Forces continuous redraws to measure them, so it uses some CPU while on \u{2014} meant for checking smoothness, not everyday use."),
                    p.show_fps,
                    cx.listener(|_, _: &ClickEvent, _, cx| {
                        let mut np = prefs();
                        np.show_fps = !np.show_fps;
                        apply_prefs(np, cx);
                        cx.notify();
                    }),
                )
                .into_any_element()],
            ),
            div()
                .pt_1()
                .child(reset_button(
                    "reset-general",
                    tr("Reset General to Default"),
                    cx.listener(|_, _: &ClickEvent, _, cx| {
                        apply_prefs(Prefs::default(), cx);
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        ]
    }

    /// The Software-Update row: current version plus a Check / Install &
    /// Relaunch button, driven by the shared UpdateCheck state.
    fn render_update_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let state = cx.global::<UpdateCheckGlobal>().0.clone();
        let status: Option<String> = match &state {
            UpdateCheck::Idle => None,
            UpdateCheck::Checking => Some(tr("Checking\u{2026}").into()),
            UpdateCheck::UpToDate => Some(tr("You\u{2019}re up to date.").into()),
            UpdateCheck::Available(v) => Some(trf!("{v} is available.", v = v)),
            UpdateCheck::Failed => Some(tr("Couldn\u{2019}t reach GitHub \u{2014} try again.").into()),
            UpdateCheck::Install(v) => Some(trf!("Installing {v}\u{2026} the app will relaunch.", v = v)),
        };
        let button: Option<&'static str> = match &state {
            UpdateCheck::Idle => Some(tr("Check for Updates")),
            UpdateCheck::UpToDate => Some(tr("Check Again")),
            UpdateCheck::Failed => Some(tr("Try Again")),
            UpdateCheck::Available(_) => Some(tr("Install & Relaunch")),
            UpdateCheck::Checking | UpdateCheck::Install(_) => None,
        };
        let avail = matches!(state, UpdateCheck::Available(_));
        let avail_tag = match &state {
            UpdateCheck::Available(v) => Some(v.clone()),
            _ => None,
        };
        let mut right = div().flex_none().flex().items_center().gap_2();
        if let Some(s) = status {
            right = right.child(
                div()
                    .text_xs()
                    .text_color(rgb(if avail { t.accent } else { t.text_muted }))
                    .child(s),
            );
        }
        if let Some(label) = button {
            right = right.child(
                div()
                    .id("update-check-btn")
                    .flex_none()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if avail { rgb(t.accent) } else { rgb(t.surface) })
                    .text_color(if avail { rgb(0xffffff) } else { rgb(t.text) })
                    .hover(|s| s.bg(rgb(t.hover)))
                    .active(|s| s.bg(rgb(t.selected)))
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(v) = avail_tag.clone() {
                            cx.set_global(UpdateCheckGlobal(UpdateCheck::Install(v)));
                        } else {
                            this.start_update_check(cx);
                        }
                        cx.notify();
                    })),
            );
        }
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_color(rgb(t.text))
                            .child(trf!("Version {version} ({build})", version = env!("CARGO_PKG_VERSION"), build = build_id())),
                    )
                    .child(div().text_xs().text_color(rgb(t.text_muted)).child(
                        tr("Check GitHub for a newer release and install it in place \u{2014} the app swaps itself and relaunches."),
                    )),
            )
            .child(right)
            .into_any_element()
    }

    fn render_keybinds(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme();
        let km = keymap();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut clashing = 0usize;
        for action in KeyAction::ALL.iter().copied() {
            let recording = self.recording == Some(action);
            let binding = km.get(action);
            let (others, fixed) = km.conflicts(action);
            let conflict = !recording && (!others.is_empty() || fixed.is_some());
            clashing += usize::from(conflict);
            let note = conflict.then(|| {
                let mut names: Vec<String> = others.iter().map(|o| o.label().to_string()).collect();
                names.extend(fixed.map(|f| trf!("built-in {key}", key = f)));
                trf!("Also used by {actions} — only one will run", actions = names.join(", "))
            });
            // The binding chip: shows the keystroke, "Unbound", or a recording hint.
            let (chip_text, chip_dim) = if recording {
                (tr("Press keys… (⌫ clear, esc cancel)").to_string(), false)
            } else {
                match binding {
                    Some(b) => (pretty_keystroke(b), false),
                    None => (tr("Unbound").to_string(), true),
                }
            };
            rows.push(
                settings_anchor(&format!("kb:{}", action.key()), div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().text_color(rgb(t.text)).child(action.label()))
                            .children(action.builtin_hint().map(|h| div().text_xs().text_color(rgb(t.text_dim)).child(h)))
                            .children(note.map(|n| div().text_xs().text_color(rgb(RENAME_ERR_COLOR)).child(n))),
                    )
                    .child(
                        div()
                            .id(("kb", action.id()))
                            .flex_none()
                            .min_w(px(150.0))
                            .px_2()
                            .py(px(2.0))
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
                            .bg(rgb(t.surface))
                            .border_1()
                            .border_color(if recording {
                                rgb(t.accent)
                            } else if conflict {
                                rgb(RENAME_ERR_COLOR)
                            } else {
                                rgb(t.border)
                            })
                            .text_color(if chip_dim { rgb(t.text_dim) } else { rgb(t.text) })
                            .hover(|s| s.border_color(rgb(t.accent)))
                            .child(chip_text)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.recording = Some(action);
                                window.focus(&this.focus);
                                cx.notify();
                            })),
                    ))
                    .into_any_element(),
            );
        }
        vec![
            settings_header(
                tr("Keybinds"),
                tr("Click a shortcut, then press the keys. \u{232b} clears it; Esc cancels."),
            )
            .into_any_element(),
            if clashing > 0 {
                div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(RENAME_ERR_COLOR))
                    .text_xs()
                    .text_color(rgb(RENAME_ERR_COLOR))
                    .child(trf!("⚠ {clashing} shortcuts conflict — marked in red below. Rebind or clear one of each pair.", clashing = clashing))
                    .into_any_element()
            } else {
                div().into_any_element()
            },
            settings_section(tn!("Shortcuts"), None, rows),
            div()
                .pt_1()
                .child(reset_button(
                    "reset-keybinds",
                    tr("Reset Shortcuts to Default"),
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.recording = None;
                        apply_keymap(Keymap::defaults(), cx);
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        ]
    }

    fn render_customization(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme();
        let follow = theme_follow();
        let follow_row = toggle_row(
            "tg-follow-appearance",
            tr("Match macOS appearance"),
            &trf!("Switch between a light and a dark preset when macOS does. Click a preset to use it for its mode. Light: {light}, Dark: {dark}.", light = follow.light, dark = follow.dark),
            follow.enabled,
            cx.listener(|_, _: &ClickEvent, window, cx| {
                let mut f = theme_follow();
                f.enabled = !f.enabled;
                // The preset in use now keeps its mode.
                if let Some((name, _)) = PRESETS.iter().find(|(_, p)| *p == theme()) {
                    f.assign(name);
                }
                save_theme_follow(f);
                follow_appearance(appearance_is_dark(window.appearance()), cx);
                cx.notify();
            }),
        )
        .into_any_element();

        // Preset palette cards.
        let mut presets: Vec<AnyElement> = Vec::new();
        for (i, (name, preset)) in PRESETS.iter().enumerate() {
            let preset = *preset;
            let selected = preset == t;
            let mode = match () {
                _ if !follow.enabled => None,
                _ if *name == follow.light => Some(tr("Light mode")),
                _ if *name == follow.dark => Some(tr("Dark mode")),
                _ => None,
            };
            presets.push(
                div()
                    .id(("preset", i))
                    .w(px(150.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if selected { rgb(t.accent) } else { rgb(t.border) })
                    .bg(rgb(preset.bg))
                    .hover(|s| s.border_color(rgb(t.accent)))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(swatch_dot(preset.sidebar))
                            .child(swatch_dot(preset.surface))
                            .child(swatch_dot(preset.accent))
                            .child(swatch_dot(preset.text)),
                    )
                    .child(div().text_color(rgb(preset.text)).child(name.to_string()))
                    .children(mode.map(|m| div().text_xs().text_color(rgb(preset.text_muted)).child(m)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                        let mut f = theme_follow();
                        if f.enabled {
                            f.assign(name);
                            save_theme_follow(f);
                            follow_appearance(appearance_is_dark(window.appearance()), cx);
                        } else {
                            apply_theme(preset, cx);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let presets_grid = div()
            .flex()
            .flex_wrap()
            .gap_3()
            .children(presets)
            .into_any_element();

        // A color control: name + description on the left, hex field on the
        // right, and the swatch spectrum below.
        let color_block = |title: &str,
                           desc: &str,
                           target: ColorTarget,
                           current: u32,
                           spectrum: AnyElement,
                           hex: AnyElement| {
            let t = theme();
            let _ = (target, current);
            settings_anchor(&format!("color:{title}"), div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_color(rgb(t.text)).child(title.to_string()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(t.text_muted))
                                        .child(desc.to_string()),
                                ),
                        )
                        .child(hex),
                )
                .child(spectrum))
                .into_any_element()
        };

        // Menu preview + caption.
        let menu_preview_row = div()
            .flex()
            .items_center()
            .gap_4()
            .child(self.menu_preview())
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(t.text_muted))
                    .child(tr("Live preview of the right-click menu.")),
            )
            .into_any_element();

        // App-icon preview + upload/reset controls.
        let app_icon_row = div()
            .flex()
            .items_center()
            .gap_4()
            .child(self.app_icon_preview())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(t.text_muted))
                            .child(tr("Pick a color below or upload an image (PNG or JPG; square looks best).")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("icon-bg-upload")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(rgb(t.surface))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .hover(|s| s.border_color(rgb(t.accent)))
                                    .child(tr("Upload Background\u{2026}"))
                                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                        let rx = cx.prompt_for_paths(PathPromptOptions {
                                            files: true,
                                            directories: false,
                                            multiple: false,
                                            prompt: Some(tr("Choose Background Image").into()),
                                        });
                                        cx.spawn(async move |_, cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await {
                                                if let Some(p) = paths.into_iter().next() {
                                                    if let Some(dest) = store_icon_bg_image(&p) {
                                                        let _ = cx.update(|cx| {
                                                            apply_icon_bg(IconBg::Image(dest), cx)
                                                        });
                                                    }
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                div()
                                    .id("icon-bg-reset")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(rgb(t.hover))
                                    .hover(|s| s.bg(rgb(t.selected)))
                                    .child(tr("Reset"))
                                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                        apply_icon_bg(IconBg::Default, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element();

        // Icon-pack status + choose/reset + note.
        let icon_pack_row = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_color(rgb(t.text))
                    .child(match icon_pack() {
                        Some(p) => trf!("Current pack: {name}", name = path_label(&p)),
                        None => tr("Using macOS icons").to_string(),
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("pack-choose")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgb(t.surface))
                            .border_1()
                            .border_color(rgb(t.border))
                            .hover(|s| s.border_color(rgb(t.accent)))
                            .child(tr("Choose Folder\u{2026}"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some(tr("Choose Icon Pack").into()),
                                });
                                cx.spawn(async move |this, cx| {
                                    if let Ok(Ok(Some(paths))) = rx.await {
                                        if let Some(p) = paths.into_iter().next() {
                                            let _ = this
                                                .update(cx, |_, cx| apply_icon_pack(Some(p), cx));
                                        }
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        div()
                            .id("pack-reset")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgb(t.hover))
                            .hover(|s| s.bg(rgb(t.selected)))
                            .child(tr("Use macOS icons"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                apply_icon_pack(None, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(t.text_dim))
                    .child(
                        tr("A folder of images named folder.png, file.png, and per-extension \
                         (e.g. pdf.png, png.png). PNG with transparency works best."),
                    ),
            )
            .into_any_element();

        vec![
            settings_header(
                tr("Customization"),
                tr("Make Shuffle yours \u{2014} palette, menus, and app icon."),
            )
            .into_any_element(),
            settings_section(
                tn!("Theme"),
                Some(tr("Pick a starting palette, then fine-tune the colors below.")),
                vec![follow_row, presets_grid],
            ),
            settings_section(
                tn!("Interface Size"),
                Some(tr("Make everything smaller or larger: text, rows, icons, and spacing.")),
                vec![self.render_ui_scale_row(cx)],
            ),
            settings_section(
                tn!("Colors"),
                Some(tr("Core interface colors. Type a hex value or pick from the swatches.")),
                vec![
                    color_block(
                        tn!("Background"),
                        tr("The main window and file list."),
                        ColorTarget::Bg,
                        t.bg,
                        self.color_row("bg", t.bg, |t, c| t.bg = c, cx).into_any_element(),
                        self.hex_field(ColorTarget::Bg, t.bg, cx).into_any_element(),
                    ),
                    color_block(
                        tn!("Text"),
                        tr("Primary text throughout the app."),
                        ColorTarget::Text,
                        t.text,
                        self.color_row("text", t.text, |t, c| t.text = c, cx).into_any_element(),
                        self.hex_field(ColorTarget::Text, t.text, cx).into_any_element(),
                    ),
                    color_block(
                        tn!("Mouseover"),
                        tr("The highlight behind hovered rows and buttons."),
                        ColorTarget::Hover,
                        t.hover,
                        self.color_row("hover", t.hover, |t, c| t.hover = c, cx).into_any_element(),
                        self.hex_field(ColorTarget::Hover, t.hover, cx).into_any_element(),
                    ),
                ],
            ),
            settings_section(
                tn!("Menu"),
                Some(tr("The right-click / dropdown menu appearance.")),
                vec![
                    menu_preview_row,
                    color_block(
                        tn!("Menu color"),
                        tr("The menu background."),
                        ColorTarget::MenuBg,
                        menu_style().bg,
                        self.menu_color_row("menubg", menu_style().bg, |m, c| m.bg = c, cx)
                            .into_any_element(),
                        self.hex_field(ColorTarget::MenuBg, menu_style().bg, cx).into_any_element(),
                    ),
                    color_block(
                        tn!("Letter color"),
                        tr("The menu text."),
                        ColorTarget::MenuText,
                        menu_style().text,
                        self.menu_color_row("menutext", menu_style().text, |m, c| m.text = c, cx)
                            .into_any_element(),
                        self.hex_field(ColorTarget::MenuText, menu_style().text, cx)
                            .into_any_element(),
                    ),
                    stepper_row(
                        "st-menu-opacity",
                        tr("Opacity"),
                        tr("Menu background opacity (lower is more see-through)."),
                        format!("{}%", menu_style().opacity),
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut m = menu_style();
                            m.opacity = m.opacity.saturating_sub(10);
                            apply_menu_style(m, cx);
                            cx.notify();
                        }),
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut m = menu_style();
                            m.opacity = (m.opacity + 10).min(100);
                            apply_menu_style(m, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                    stepper_row(
                        "st-menu-size",
                        tr("Text size"),
                        tr("Menu font size in pixels."),
                        format!("{}px", menu_style().font_px as i32),
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut m = menu_style();
                            m.font_px = (m.font_px - 1.0).max(9.0);
                            apply_menu_style(m, cx);
                            cx.notify();
                        }),
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            let mut m = menu_style();
                            m.font_px = (m.font_px + 1.0).min(24.0);
                            apply_menu_style(m, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ],
            ),
            settings_section(
                tn!("App Icon"),
                Some(tr("The Dock and Finder icon.")),
                vec![app_icon_row, self.icon_color_row(cx).into_any_element()],
            ),
            settings_section(
                tn!("Icon Pack"),
                Some(tr("Replace macOS file icons with your own image set.")),
                vec![icon_pack_row],
            ),
            div()
                .pt_1()
                .child(reset_button(
                    "reset-customization",
                    tr("Reset Customization to Default"),
                    cx.listener(|_, _: &ClickEvent, _, cx| {
                        apply_theme(Theme::default(), cx);
                        apply_menu_style(MenuStyle::default(), cx);
                        apply_icon_bg(IconBg::Default, cx);
                        apply_icon_pack(None, cx);
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        ]
    }

    /// A grid of color swatches; clicking one sets a single theme field via
    /// `set`. `tag` keeps element ids unique across rows that share colors.
    fn color_row(
        &self,
        tag: &'static str,
        current: u32,
        set: fn(&mut Theme, u32),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme();
        let mut swatches: Vec<AnyElement> = Vec::new();
        for c in palette_colors() {
            let selected = c == current;
            swatches.push(
                div()
                    .id((tag, c as usize))
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(c))
                    .border_2()
                    .border_color(if selected { rgb(t.accent) } else { rgb(t.border) })
                    .hover(|s| s.border_color(rgb(t.accent)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let mut nt = theme();
                        set(&mut nt, c);
                        apply_theme(nt, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        div().flex().flex_wrap().gap_1().children(swatches)
    }

    /// Like [`color_row`] but sets a field on the menu style.
    fn menu_color_row(
        &self,
        tag: &'static str,
        current: u32,
        set: fn(&mut MenuStyle, u32),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme();
        let mut swatches: Vec<AnyElement> = Vec::new();
        for c in palette_colors() {
            let selected = c == current;
            swatches.push(
                div()
                    .id((tag, c as usize))
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(c))
                    .border_2()
                    .border_color(if selected { rgb(t.accent) } else { rgb(t.border) })
                    .hover(|s| s.border_color(rgb(t.accent)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let mut nm = menu_style();
                        set(&mut nm, c);
                        nm.custom = true;
                        apply_menu_style(nm, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        div().flex().flex_wrap().gap_1().children(swatches)
    }

    /// A live sample pop-up menu showing the current menu style.
    fn menu_preview(&self) -> impl IntoElement {
        let m = menu_style();
        let t = theme();
        let row = |label: &str| {
            div()
                .mx_1()
                .px_3()
                .py_1()
                .rounded_md()
                .child(label.to_string())
        };
        div()
            .min_w(px(200.0))
            .py_1()
            .bg(m.bg_rgba())
            .text_color(rgb(m.text))
            .text_size(px(m.font_px))
            .rounded_md()
            .border_1()
            .border_color(rgb(t.border_strong))
            .shadow_lg()
            .child(row(tr("Open")))
            .child(row(tr("Rename")))
            .child(row(tr("Add to Bookmarks")))
            .child(div().my_1().mx_2().h(px(1.0)).bg(rgb(t.border_strong)))
            .child(row(tr("Move to Trash")))
    }

    /// A live preview of the app icon (the recolored base — matches the Dock).
    fn app_icon_preview(&self) -> impl IntoElement {
        let mut base = div()
            .flex_none()
            .w(px(80.0))
            .h(px(80.0))
            .flex()
            .items_center()
            .justify_center();
        if let Some(r) = preview_icon_render() {
            base = base.child(img(ImageSource::Render(r)).w(px(80.0)).h(px(80.0)));
        }
        base
    }

    /// Color swatches that set the app-icon background color.
    fn icon_color_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let cur = match icon_bg() {
            IconBg::Color(c) => Some(c),
            _ => None,
        };
        let mut swatches: Vec<AnyElement> = Vec::new();
        for c in palette_colors() {
            let selected = cur == Some(c);
            swatches.push(
                div()
                    .id(("iconbg", c as usize))
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(c))
                    .border_2()
                    .border_color(if selected { rgb(t.accent) } else { rgb(t.border) })
                    .hover(|s| s.border_color(rgb(t.accent)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        apply_icon_bg(IconBg::Color(c), cx);
                    }))
                    .into_any_element(),
            );
        }
        div().flex().flex_wrap().gap_1().children(swatches)
    }

    /// A small "current value + editable hex" control for a theme color.
    fn hex_field(
        &self,
        target: ColorTarget,
        current: u32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme();
        let editing = self.color_edit.as_ref().filter(|(tt, _)| *tt == target);
        let text = match editing {
            Some((_, s)) => format!("#{s}\u{2502}"),
            None => format!("#{current:06x}"),
        };
        div()
            .id(("hex", target as usize))
            .flex_none()
            .px_2()
            .py(px(2.0))
            .rounded_md()
            .cursor_text()
            .bg(rgb(t.surface))
            .border_1()
            .border_color(if editing.is_some() { rgb(t.accent) } else { rgb(t.border) })
            .text_xs()
            .text_color(rgb(t.text))
            .child(text)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.color_edit = Some((target, String::new()));
                window.focus(&this.focus);
                cx.notify();
            }))
    }
}

/// A small color dot used in preset previews.
fn swatch_dot(color: u32) -> impl IntoElement {
    div().w(px(14.0)).h(px(14.0)).rounded_full().bg(rgb(color))
}

/// A label/value line in the Information inspector.
pub(crate) fn info_row(label: &str, value: &str) -> impl IntoElement {
    let t = theme();
    div()
        .flex()
        .justify_between()
        .gap_3()
        .text_xs()
        .child(
            div()
                .flex_none()
                .text_color(rgb(t.text_dim))
                .child(label.to_string()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rgb(t.text))
                .child(value.to_string()),
        )
}

/// Pretty-print a stored keystroke string ("cmd-shift-p") with Mac symbols.
pub(crate) fn pretty_keystroke(s: &str) -> String {
    // Peel modifier prefixes off the front; what's left is the key (which can
    // itself be "-", as in "cmd--").
    let mut out = String::new();
    let mut rest = s;
    loop {
        let sym = [("cmd-", "⌘"), ("ctrl-", "⌃"), ("alt-", "⌥"), ("shift-", "⇧")]
            .iter()
            .find(|(m, _)| rest.starts_with(m) && rest.len() > m.len());
        match sym {
            Some((m, sym)) => {
                out.push_str(sym);
                rest = &rest[m.len()..];
            }
            None => break,
        }
    }
    out.push_str(&key_symbol(rest));
    out
}

fn key_symbol(k: &str) -> String {
    match k {
        "enter" => "↩".into(),
        "escape" => "⎋".into(),
        "backspace" => "⌫".into(),
        "delete" => "⌦".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "space" => "␣".into(),
        "tab" => "⇥".into(),
        o => o.to_uppercase(),
    }
}

/// A section heading inside Settings.
pub(crate) fn settings_title(text: &str) -> impl IntoElement {
    div()
        .text_color(rgb(theme().text_muted))
        .text_xs()
        .child(text.to_uppercase())
}

/// The large title + one-line description shown at the top of a settings tab.
fn settings_header(title: &str, subtitle: &str) -> impl IntoElement {
    let t = theme();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .pb_1()
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(t.text))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(t.text_muted))
                .child(subtitle.to_string()),
        )
}

/// A hairline divider used inside settings cards.
fn settings_divider() -> impl IntoElement {
    div().h(px(1.0)).bg(rgb(theme().border))
}

/// Where a Beta translation comes from, and that corrections are welcome.
fn translation_note(code: Option<&str>) -> String {
    let mut note = tr("This translation was made with AI and hasn't been checked by a native speaker yet.").to_string();
    if code == Some("zh-Hans") {
        note.push('\n');
        note.push_str(tr("The developer is still learning Chinese."));
    }
    note.push('\n');
    note.push_str(tr("Corrections are welcome and encouraged!"));
    note
}

/// A settings "card": a titled, bordered container grouping related rows, each
/// row padded and separated by a hairline. This is the core of the settings
/// look — related controls read as one unit instead of a flat list.
// ----- settings search -------------------------------------------------------

/// Settings tab names, by tab index.
pub(crate) const SETTINGS_TAB_NAMES: [&str; 3] = [tn!("General"), tn!("Keybinds"), tn!("Customization")];
/// How long a jumped-to setting stays highlighted (it fades over the second half).
pub(crate) const SETTINGS_FLASH_MS: u64 = 1800;

/// One searchable setting: where it lives, what it's called, the row it
/// scrolls to (`anchor`: a row id, `color:<title>`, `kb:<action>` or
/// `sec:<section>`), and extra words people might search for it by.
pub(crate) struct SettingEntry {
    pub(crate) tab: usize,
    pub(crate) section: &'static str,
    pub(crate) title: &'static str,
    pub(crate) anchor: &'static str,
    pub(crate) aliases: &'static str,
}

pub(crate) const fn se(tab: usize, section: &'static str, title: &'static str, anchor: &'static str, aliases: &'static str) -> SettingEntry {
    SettingEntry { tab, section, title, anchor, aliases }
}

/// Every fixed setting. Shortcuts (one per keybind action) and the sidebar
/// Favorites toggles are added in `settings_search_items`.
pub(crate) const SETTINGS_INDEX: &[SettingEntry] = &[
    // General › Explorer
    se(0, tn!("Language"), tn!("Language"), "sec:Language", "language translation idioma langue sprache lingua 语言 言語 中文 日本語"),

    se(0, tn!("Explorer"), tn!("Open Settings in a tab"), "tg-settings-tab", "preferences window inline embedded"),
    se(0, tn!("Explorer"), tn!("Show \u{201c}..\u{201d} (up one level)"), "tg-show-parent", "parent folder dot dot .. up directory back row"),
    se(0, tn!("Explorer"), tn!("Color rows by tags"), "tg-tag-row-tint", "finder tags label color tint highlight row list dots"),
    se(0, tn!("Explorer"), tn!("Double-click to open folders"), "tg-double-click-folders", "single click open navigate mouse"),
    se(0, tn!("Explorer"), tn!("Return opens items"), "tg-enter-opens", "enter key open launch rename"),
    se(0, tn!("Explorer"), tn!("Open folders in Shuffle"), "tg-default-folder-app", "default app finder replace handler open . system"),
    se(0, tn!("Explorer"), tn!("Filter button"), "tg-filter-button", "search find filter pill slash"),
    se(0, tn!("Explorer"), tn!("Terminal mode"), "tg-terminal", "command line shell cli prompt console bottom bar input"),
    se(0, tn!("Explorer"), tn!("Terminal history"), "tg-term-history", "scrollback output log previous commands"),
    // General › Window
    se(0, tn!("Window"), tn!("Hide title bar"), "tg-hide-titlebar", "titlebar title bar header chrome traffic lights tabs window top hide"),
    se(0, tn!("Window"), tn!("Remember window size"), "tg-window-remember", "launch size restore dimensions startup"),
    se(0, tn!("Window"), tn!("Width"), "st-window-w", "window launch size dimensions wide"),
    se(0, tn!("Window"), tn!("Height"), "st-window-h", "window launch size dimensions tall"),
    se(0, tn!("Window"), tn!("Use current size"), "bt-window-current", "window launch size dimensions set now"),
    // General › Inspector
    se(0, tn!("Inspector"), tn!("Preview"), "tg-preview", "quick look thumbnail image pdf document side panel"),
    se(0, tn!("Inspector"), tn!("Preview page controls"), "tg-preview-pages", "pdf pages arrows next previous"),
    se(0, tn!("Inspector"), tn!("Information"), "tg-info", "details metadata get info size dates dimensions side panel"),
    // General › Command Palette
    se(0, tn!("Command Palette"), tn!("Command palette history"), "tg-palette-history", "cmd+p search recent queries up down"),
    se(0, tn!("Command Palette"), tn!("Search window opacity"), "sec:Command Palette", "cmd+p palette transparency translucent see through"),
    // General › Sidebar
    se(0, tn!("Sidebar"), tn!("Sidebar groups"), "tg-groups", "custom groups collections"),
    se(0, tn!("Sidebar"), tn!("Explorer folder tree"), "tg-explorer-tree", "tree outline folders hierarchy"),
    se(0, tn!("Sidebar"), tn!("Waterfall folder tree"), "tg-waterfall", "tree cascade folders hierarchy"),
    se(0, tn!("Sidebar"), tn!("Recent folders"), "st-recents", "recents history visited count"),
    // General › Connections
    se(0, tn!("Connections"), tn!("Use my ~/.ssh configuration"), "tg-ssh-system", "sftp ssh keys agent auth server remote"),
    se(0, tn!("Connections"), tn!("Show ~/.ssh/config hosts in the sidebar"), "tg-ssh-config-hosts", "sftp ssh hosts servers remote"),
    se(0, tn!("Connections"), tn!("Built-in SSH engine"), "tg-ssh-native", "sftp ssh native client remote"),
    se(0, tn!("Connections"), tn!("Saved servers"), "sec:Connections", "sftp ssh remote server remove forget"),
    // General › Script Actions
    se(0, tn!("Script Actions"), tn!("Run script actions"), "tg-script-actions", "shell scripts right-click context menu automation"),
    se(0, tn!("Script Actions"), tn!("Scripts folder"), "sec:Script Actions", "shell scripts open folder location"),
    // General › Software Update
    se(0, tn!("Software Update"), tn!("Check for updates"), "sec:Software Update", "update version upgrade release install relaunch"),
    // General › Developer
    se(0, tn!("Developer"), tn!("Frame rate meter"), "tg-show-fps", "fps performance debug diagnostics"),
    // Customization › Theme
    se(2, tn!("Theme"), tn!("Match macOS appearance"), "tg-follow-appearance", "dark light mode system auto appearance"),
    se(2, tn!("Theme"), tn!("Theme presets"), "sec:Theme", "palette color scheme preset dark light"),
    // Customization › Interface Size
    se(2, tn!("Interface Size"), tn!("Interface size"), "sec:Interface Size", "zoom scale text size bigger smaller font"),
    // Customization › Colors
    se(2, tn!("Colors"), tn!("Background"), "color:Background", "color colour window list hex"),
    se(2, tn!("Colors"), tn!("Text"), "color:Text", "color colour font foreground hex"),
    se(2, tn!("Colors"), tn!("Mouseover"), "color:Mouseover", "color colour hover highlight hex"),
    // Customization › Menu
    se(2, tn!("Menu"), tn!("Menu color"), "color:Menu color", "right-click context dropdown background colour hex"),
    se(2, tn!("Menu"), tn!("Letter color"), "color:Letter color", "right-click context dropdown text colour hex"),
    se(2, tn!("Menu"), tn!("Opacity"), "st-menu-opacity", "menu right-click transparency translucent"),
    se(2, tn!("Menu"), tn!("Text size"), "st-menu-size", "menu right-click font size"),
    // Customization › App Icon / Icon Pack
    se(2, tn!("App Icon"), tn!("App icon"), "sec:App Icon", "dock finder icon background image upload color"),
    se(2, tn!("Icon Pack"), tn!("Icon pack"), "sec:Icon Pack", "file icons custom image set macos icons"),
];

/// A search result: an owned copy of an entry plus its lowercase search text.
#[derive(Clone, Debug)]
pub(crate) struct SettingsSearchItem {
    pub(crate) tab: usize,
    pub(crate) section: String,
    pub(crate) title: String,
    pub(crate) anchor: String,
    pub(crate) haystack: String,
}

pub(crate) fn settings_search_items() -> Vec<SettingsSearchItem> {
    let item = |tab: usize, section: &str, title: &str, anchor: String, aliases: &str| SettingsSearchItem {
        tab,
        section: section.to_string(),
        title: title.to_string(),
        anchor,
        haystack: format!(
            "{} {} {} {title} {section} {} {aliases}",
            tr(title),
            tr(section),
            tr(SETTINGS_TAB_NAMES[tab]),
            SETTINGS_TAB_NAMES[tab]
        )
        .to_lowercase(),
    };
    let mut v: Vec<SettingsSearchItem> =
        SETTINGS_INDEX.iter().map(|e| item(e.tab, e.section, e.title, e.anchor.to_string(), e.aliases)).collect();
    for fav in sidebar_favorites() {
        v.push(item(
            0,
            tr("Sidebar"),
            &trf!("Show {label} in Favorites", label = fav.label),
            "sec:Sidebar".to_string(),
            "favorites sidebar hide show",
        ));
    }
    for a in KeyAction::ALL {
        let words = a.key().replace('_', " ");
        v.push(item(
            1,
            tr("Shortcuts"),
            a.label(),
            format!("kb:{}", a.key()),
            &format!("shortcut keybind keybinding hotkey keyboard key {words}"),
        ));
    }
    v
}

/// Settings matching `query`, best first: every word of the query must
/// appear in the title, section, tab or aliases. Titles that start with the
/// query rank first, then titles containing it, then title words starting
/// with its first word, then alias-only matches.
pub(crate) fn search_settings(query: &str) -> Vec<SettingsSearchItem> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<(u8, usize, SettingsSearchItem)> = settings_search_items()
        .into_iter()
        .enumerate()
        .filter(|(_, it)| words.iter().all(|w| it.haystack.contains(w)))
        .map(|(i, it)| {
            let title = tr(&it.title).to_lowercase();
            let rank = if title.starts_with(&q) {
                0
            } else if title.contains(&q) {
                1
            } else if title.split_whitespace().any(|tw| tw.starts_with(words[0])) {
                2
            } else {
                3
            };
            (rank, i, it)
        })
        .collect();
    hits.sort_by_key(|(rank, i, _)| (*rank, *i));
    hits.into_iter().take(8).map(|(_, _, it)| it).collect()
}

/// The jump target while Settings builds its rows (set around the build in
/// `Settings::render`), so free row helpers can highlight themselves.
pub(crate) struct FlashTarget {
    pub(crate) anchor: String,
    pub(crate) scroll_pending: Rc<Cell<bool>>,
    pub(crate) scroll: ScrollHandle,
    pub(crate) seq: u64,
}

thread_local! {
    static SETTINGS_FLASH: RefCell<Option<FlashTarget>> = const { RefCell::new(None) };
}

/// Mark a settings row as a search target (`key` is its anchor). Inside a
/// section card the row sits in 16×12 px padding, so the highlight spreads
/// over that to fill the cell.
pub(crate) fn settings_anchor(key: &str, el: gpui::Div) -> gpui::Div {
    settings_anchor_with(key, el, 16.0, 12.0)
}

pub(crate) fn settings_anchor_with(key: &str, el: gpui::Div, pad_x: f32, pad_y: f32) -> gpui::Div {
    let hit = SETTINGS_FLASH.with(|f| {
        f.borrow()
            .as_ref()
            .filter(|f| f.anchor == key)
            .map(|f| (f.scroll_pending.clone(), f.scroll.clone(), f.seq))
    });
    let Some((pending, scroll, seq)) = hit else {
        return el;
    };
    let t = theme();
    // The overlay has no listeners, so clicks still reach the row's controls.
    let glow = div()
        .absolute()
        .top(px(-pad_y))
        .bottom(px(-pad_y))
        .left(px(-pad_x))
        .right(px(-pad_x))
        .rounded_lg()
        .bg(Theme::alpha(t.accent, 0x26))
        .border_1()
        .border_color(Theme::alpha(t.accent, 0x99))
        .with_animation(
            SharedString::from(format!("settings-flash-{seq}")),
            Animation::new(Duration::from_millis(SETTINGS_FLASH_MS)),
            // Solid for the first half, then fade out.
            |el, d| el.opacity(if d < 0.5 { 1.0 } else { 1.0 - (d - 0.5) * 2.0 }),
        );
    // Scroll once, from where the row actually landed: bring it to just
    // below the top of the view unless it's already fully visible.
    let measure = gpui::canvas(
        move |bounds, window, _| {
            if !pending.replace(false) {
                return;
            }
            let view = scroll.bounds();
            if bounds.top() >= view.top() && bounds.bottom() <= view.bottom() {
                return;
            }
            let off = scroll.offset();
            let y = (off.y - (bounds.top() - view.top() - px(56.0))).min(px(0.0));
            scroll.set_offset(point(off.x, y));
            window.refresh();
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();
    el.relative().child(glow).child(measure)
}

fn settings_section(title: &str, subtitle: Option<&str>, rows: Vec<AnyElement>) -> AnyElement {
    let t = theme();
    let mut header = div()
        .flex()
        .flex_col()
        .gap_1()
        .px_4()
        .pt_3()
        .pb_3()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(t.text))
                .child(tr(title).to_string()),
        );
    if let Some(s) = subtitle {
        header = header.child(
            div()
                .text_xs()
                .text_color(rgb(t.text_dim))
                .child(s.to_string()),
        );
    }

    let mut card = div()
        .w_full()
        .flex()
        .flex_col()
        .rounded_lg()
        .border_1()
        .border_color(rgb(t.border))
        .bg(Theme::alpha(t.surface, 0x33))
        .child(header)
        .child(settings_divider());

    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(settings_divider());
        }
        card = card.child(div().px_4().py_3().child(row));
    }
    settings_anchor_with(&format!("sec:{title}"), card, 0.0, 0.0).into_any_element()
}

/// A "Reset to Default" button (used once per settings tab).
fn reset_button(
    id: &'static str,
    label: &str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let t = theme();
    div()
        .flex()
        .pt_2()
        .child(
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(t.hover))
                .text_color(rgb(t.text))
                .border_1()
                .border_color(rgb(t.border))
                .hover(|s| s.border_color(rgb(0xd9544f)).text_color(rgb(0xd9544f)))
                .child(label.to_string())
                .on_click(on_click),
        )
}

/// A live sample of the command palette for the opacity setting: a mock
/// explorer backdrop with a scaled-down palette floating over it, using the
/// same background alpha as the real palette. As the opacity stepper changes,
/// this repaints so the user sees exactly how see-through the search window
/// will be over their files.
fn palette_opacity_preview() -> AnyElement {
    let t = theme();
    // Backdrop: a few faux "file rows" (icon chip + name/detail bars) so the
    // transparency is visible — a solid backdrop would hide the effect.
    let faux_row = |icon: u32, w1: f32, w2: f32| {
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(22.0))
            .child(div().flex_none().w(px(12.0)).h(px(12.0)).rounded_sm().bg(rgb(icon)))
            .child(div().flex_none().w(px(w1)).h(px(7.0)).rounded_full().bg(Theme::alpha(t.text, 0x44)))
            .child(div().flex_none().w(px(w2)).h(px(7.0)).rounded_full().bg(Theme::alpha(t.text, 0x22)))
    };
    // In-flow, fills the fixed-height box (`size_full`). An outer box with only
    // absolutely-positioned children collapses to zero — so the backdrop must be
    // in-flow to reliably paint.
    let backdrop = div()
        .size_full()
        .bg(rgb(t.bg))
        .flex()
        .flex_col()
        .py_2()
        .child(faux_row(t.accent, 90.0, 40.0))
        .child(faux_row(t.accent, 120.0, 30.0))
        .child(faux_row(0xd9844f, 70.0, 55.0))
        .child(faux_row(t.accent, 140.0, 25.0))
        .child(faux_row(0x4faf7a, 60.0, 45.0))
        .child(faux_row(t.accent, 100.0, 35.0))
        .child(faux_row(0xd9544f, 110.0, 30.0));

    // A miniature palette, styled exactly like the real one (same alpha).
    let hint = |k: &'static str| {
        div()
            .px_1()
            .rounded_sm()
            .bg(Theme::alpha(t.text_dim, 0x22))
            .text_color(rgb(t.text_muted))
            .child(k)
    };
    let sample = div()
        .absolute()
        .top(px(14.0))
        .left(px(28.0))
        .right(px(28.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(Theme::alpha(t.surface, palette_alpha()))
        .rounded_lg()
        .border_1()
        .border_color(rgb(t.border_strong))
        .shadow_lg()
        // Input line.
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(t.border_strong))
                .child(div().flex_none().text_color(rgb(t.accent)).child("›"))
                .child(div().text_color(rgb(t.text)).child(tr("Documents"))),
        )
        // A selected result + a plain one.
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(24.0))
                .bg(rgb(t.selected))
                .child(div().flex_none().w(px(12.0)).h(px(12.0)).rounded_sm().bg(rgb(t.accent)))
                .child(div().text_color(rgb(t.text)).child(tr("Documents")))
                .child(div().text_xs().text_color(rgb(t.text_muted)).child("~/Documents")),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(24.0))
                .child(div().flex_none().w(px(12.0)).h(px(12.0)).rounded_sm().bg(rgb(t.accent)))
                .child(div().text_color(rgb(t.text)).child(tr("Downloads")))
                .child(div().text_xs().text_color(rgb(t.text_muted)).child("~/Downloads")),
        )
        // Footer hints.
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(rgb(t.border_strong))
                .text_xs()
                .text_color(rgb(t.text_dim))
                .child(hint("↩"))
                .child(tr("Open"))
                .child(hint("esc"))
                .child(tr("Close")),
        );

    div()
        .relative()
        .w_full()
        .h(px(178.0))
        .rounded_md()
        .overflow_hidden()
        .border_1()
        .border_color(rgb(t.border))
        // Fixed height + in-flow backdrop; the sample palette floats over it.
        .child(backdrop)
        .child(sample)
        .into_any_element()
}

/// A labelled on/off toggle row used in the General settings tab. `id` must be
/// unique per row, or only the first switch receives clicks.
fn toggle_row(
    id: &'static str,
    title: &str,
    desc: &str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let t = theme();
    // The pill switch.
    let knob = div()
        .absolute()
        .top(px(2.0))
        .left(if on { px(20.0) } else { px(2.0) })
        .w(px(16.0))
        .h(px(16.0))
        .rounded_full()
        .bg(rgb(0xffffff));
    let switch = div()
        .id(id)
        .flex_none()
        .relative()
        .w(px(38.0))
        .h(px(20.0))
        .rounded_full()
        .cursor_pointer()
        .bg(if on { rgb(t.accent) } else { rgb(t.surface) })
        .child(knob)
        .on_click(on_click);

    settings_anchor(id, div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(rgb(t.text)).child(title.to_string()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(t.text_muted))
                        .child(desc.to_string()),
                ),
        )
        .child(switch))
}

/// A settings row with a single push button on the right.
fn button_row(
    id: &'static str,
    title: &str,
    desc: &str,
    label: &str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let t = theme();
    settings_anchor(id, div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(rgb(t.text)).child(title.to_string()))
                .child(div().text_xs().text_color(rgb(t.text_muted)).child(desc.to_string())),
        )
        .child(
            div()
                .id(id)
                .flex_none()
                .px_3()
                .h(px(24.0))
                .flex()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(t.surface))
                .text_color(rgb(t.text))
                .hover(|s| s.bg(rgb(t.hover)))
                .child(label.to_string())
                .on_click(on_click),
        ))
}

/// A settings row with a −/+ stepper and a value label (used for numeric prefs).
fn stepper_row(
    id: &'static str,
    title: &str,
    desc: &str,
    value_label: String,
    on_dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let t = theme();
    let button = |bid: SharedString, glyph: &str| {
        div()
            .id(bid)
            .flex_none()
            .w(px(24.0))
            .h(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .bg(rgb(t.surface))
            .text_color(rgb(t.text))
            .hover(|s| s.bg(rgb(t.hover)))
            .child(glyph.to_string())
    };

    settings_anchor(id, div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(rgb(t.text)).child(title.to_string()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(t.text_muted))
                        .child(desc.to_string()),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .child(button(SharedString::from(format!("{id}-dec")), "−").on_click(on_dec))
                .child(
                    div()
                        .w(px(40.0))
                        .flex()
                        .justify_center()
                        .text_color(rgb(t.text))
                        .child(value_label),
                )
                .child(button(SharedString::from(format!("{id}-inc")), "+").on_click(on_inc)),
        ))
}
