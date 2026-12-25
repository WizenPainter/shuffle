//! The terminal bar's engine: the user's own shell in a pseudo-terminal, with
//! Alacritty's VT parser and screen grid (`alacritty_terminal`) keeping what
//! the shell has drawn. The UI reads a [`Snapshot`] of the visible rows each
//! frame and sends keys as the bytes a terminal would.
//!
//! Output is read on a background thread ("PTY reader"); the UI only hears a
//! wakeup and redraws, so a busy or stuck command never blocks Shuffle.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, CursorStyle, NamedColor, Rgb};
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};

/// Lines kept above the screen for scrolling back.
pub const SCROLLBACK: usize = 5000;

/// Forwards the reader thread's events to the UI's async task.
#[derive(Clone)]
pub struct Listener(UnboundedSender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let _ = self.0.unbounded_send(event);
    }
}

/// Grid size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// A running shell and the screen it draws on.
pub struct Pty {
    term: Arc<FairMutex<Term<Listener>>>,
    tx: EventLoopSender,
    /// The shell's process id. It leads its own session, so it is also the
    /// foreground process group whenever no command is running.
    pid: i32,
    /// Our own copy of the PTY's controlling side, for `tcgetpgrp`.
    fd: i32,
    size: Size,
}

impl Pty {
    /// Start the user's login shell (`$SHELL -l`, else zsh) in `cwd`.
    pub fn spawn(cwd: &Path, size: Size, block_caret: bool) -> std::io::Result<(Pty, UnboundedReceiver<Event>)> {
        let (etx, erx) = unbounded();
        let listener = Listener(etx);
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
        let env = HashMap::from([
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
            ("TERM_PROGRAM".to_string(), "Shuffle".to_string()),
        ]);
        let options = tty::Options {
            shell: Some(tty::Shell::new(shell, vec!["-l".into()])),
            working_directory: Some(cwd.to_path_buf()),
            drain_on_exit: true,
            env,
        };
        let pty = tty::new(&options, window_size(size), 0)?;
        let pid = pty.child().id() as i32;
        // SAFETY: dup of a descriptor the Pty owns and keeps open.
        let fd = unsafe { libc::dup(pty.file().as_raw_fd()) };
        let term = Arc::new(FairMutex::new(Term::new(config(block_caret), &size, listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let tx = event_loop.channel();
        event_loop.spawn();
        Ok((Pty { term, tx, pid, fd, size }, erx))
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// Send bytes to the shell, as if typed.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let _ = self.tx.send(Msg::Input(bytes.into()));
    }

    /// Type text, wrapped as a paste when the program asked for that (so a
    /// pasted newline isn't taken as Enter by shells that support it).
    pub fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let text = paste_text(text);
        if bracketed {
            self.write(format!("\x1b[200~{text}\x1b[201~").into_bytes());
        } else {
            self.write(text.into_bytes());
        }
    }

    pub fn resize(&mut self, size: Size) {
        if size == self.size || size.cols == 0 || size.rows == 0 {
            return;
        }
        self.size = size;
        self.term.lock().resize(size);
        let _ = self.tx.send(Msg::Resize(window_size(size)));
    }

    pub fn set_block_caret(&self, block: bool) {
        self.term.lock().set_options(config(block));
    }

    /// Whether the program asked for application cursor keys (vim, less).
    pub fn app_cursor(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether a full-screen program (vim, less, top) is showing.
    pub fn alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    /// Scroll back (positive) or forward (negative) through the history.
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_bottom(&self) {
        self.term.lock().scroll_display(Scroll::Bottom);
    }

    /// Forget the scrollback (⌘K), and have the shell redraw its prompt.
    pub fn clear(&self) {
        self.term.lock().grid_mut().clear_history();
        self.write(&b"\x0c"[..]);
    }

    /// Start, extend or drop the mouse selection, in visible-row coordinates.
    pub fn select(&self, row: usize, col: usize, right_half: bool, start: bool) {
        let mut term = self.term.lock();
        let offset = term.grid().display_offset() as i32;
        let point = Point::new(Line(row as i32 - offset), Column(col));
        let side = if right_half { Side::Right } else { Side::Left };
        if start {
            term.selection = Some(Selection::new(SelectionType::Simple, point, side));
        } else if let Some(sel) = term.selection.as_mut() {
            sel.update(point, side);
        }
    }

    pub fn clear_selection(&self) {
        self.term.lock().selection = None;
    }

    pub fn selected_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    /// True when the shell itself is in the foreground: no command running,
    /// so it's waiting at its prompt.
    pub fn shell_idle(&self) -> bool {
        // SAFETY: fd is our own open descriptor.
        let pgrp = unsafe { libc::tcgetpgrp(self.fd) };
        pgrp == self.pid
    }

    /// The shell's current directory.
    pub fn shell_cwd(&self) -> Option<PathBuf> {
        process_cwd(self.pid)
    }

    pub fn snapshot(&self, palette: &Palette) -> Snapshot {
        snapshot(&self.term.lock(), palette)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        // SAFETY: closing our own dup.
        unsafe { libc::close(self.fd) };
    }
}

/// Pasted text as it's sent: line breaks as Enter, and no other control
/// characters (Esc, ⌃C, C1 codes) at all, so a paste can't end a bracketed
/// paste early or act as keys.
fn paste_text(text: &str) -> String {
    text.replace("\r\n", "\r")
        .replace('\n', "\r")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\r' | '\t'))
        .collect()
}

fn window_size(size: Size) -> WindowSize {
    WindowSize { num_lines: size.rows as u16, num_cols: size.cols as u16, cell_width: 8, cell_height: 16 }
}

fn config(block_caret: bool) -> Config {
    Config {
        scrolling_history: SCROLLBACK,
        // Programs may not touch the clipboard: any output (even `cat` of a
        // crafted file) could otherwise replace what you copied.
        osc52: Osc52::Disabled,
        default_cursor_style: CursorStyle {
            shape: if block_caret { CursorShape::Block } else { CursorShape::Beam },
            blinking: false,
        },
        ..Config::default()
    }
}

/// A process's current directory (macOS `proc_pidinfo`).
fn process_cwd(pid: i32) -> Option<PathBuf> {
    // SAFETY: zeroed is a valid proc_vnodepathinfo; proc_pidinfo writes at
    // most `size` bytes into it.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
    let n = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&mut info as *mut libc::proc_vnodepathinfo).cast(), size)
    };
    if n != size {
        return None;
    }
    let raw: Vec<u8> = info.pvi_cdir.vip_path.iter().flatten().map(|c| *c as u8).take_while(|b| *b != 0).collect();
    use std::os::unix::ffi::OsStrExt;
    (!raw.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&raw)))
}

/// The terminal's colors: default text, background and the 16 ANSI colors
/// (0xRRGGBB). Programs can still pick any 256-color or 24-bit color.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub fg: u32,
    pub bg: u32,
    pub ansi: [u32; 16],
}

impl Palette {
    /// ANSI colors readable on `bg` (VS Code's terminal colors, which are
    /// tuned for dark and for light backgrounds).
    pub fn for_theme(fg: u32, bg: u32) -> Palette {
        let dark = luminance(bg) < 0.5;
        let ansi = if dark {
            [
                0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, //
                0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
            ]
        } else {
            [
                0x000000, 0xcd3131, 0x00bc00, 0x949800, 0x0451a5, 0xbc05bc, 0x0598bc, 0x555555, //
                0x666666, 0xcd3131, 0x14ce14, 0xb5ba00, 0x0451a5, 0xbc05bc, 0x0598bc, 0xa5a5a5,
            ]
        };
        Palette { fg, bg, ansi }
    }

    /// The color for palette index 0–255: the 16 ANSI colors, then the
    /// 6×6×6 cube and the 24-step gray ramp, as xterm defines them.
    pub fn indexed(&self, i: u8) -> u32 {
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v as u32 };
                (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
            }
            _ => {
                let v = 8 + 10 * (i as u32 - 232);
                (v << 16) | (v << 8) | v
            }
        }
    }
}

fn luminance(c: u32) -> f32 {
    let (r, g, b) = ((c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
    (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
}

fn rgb_u32(c: Rgb) -> u32 {
    ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = ((a >> s) & 0xff, (b >> s) & 0xff);
        ((x as f32 + (y as f32 - x as f32) * t).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// How one stretch of a row is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub fg: u32,
    /// `None` = the bar's own background.
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

/// One visible row: its text and the styled byte ranges in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub text: String,
    pub runs: Vec<(Range<usize>, Style)>,
}

/// What the terminal shows right now.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    /// Visible row and column of the cursor, and whether it's a block.
    /// `None` when hidden or scrolled out of view.
    pub cursor: Option<(usize, usize, CursorKind)>,
    /// Lines scrolled back from the bottom, and lines of history in all.
    pub display_offset: usize,
    pub history: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorKind {
    Block,
    Beam,
    Underline,
}

fn resolve(color: Color, term_colors: &alacritty_terminal::term::color::Colors, palette: &Palette, bold: bool) -> u32 {
    match color {
        Color::Spec(rgb) => rgb_u32(rgb),
        Color::Indexed(i) => {
            // Bold ANSI 0–7 show as their bright versions, as most terminals do.
            let i = if bold && i < 8 { i + 8 } else { i };
            term_colors[i as usize].map(rgb_u32).unwrap_or_else(|| palette.indexed(i))
        }
        Color::Named(n) => {
            let idx = n as usize;
            if let Some(c) = term_colors[idx] {
                return rgb_u32(c);
            }
            match n {
                NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => palette.fg,
                NamedColor::DimForeground => mix(palette.fg, palette.bg, 0.4),
                NamedColor::Background => palette.bg,
                _ if idx < 16 => palette.indexed(if bold && idx < 8 { idx as u8 + 8 } else { idx as u8 }),
                // Dim variants of the 8 colors.
                _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&idx) => {
                    let base = idx - NamedColor::DimBlack as usize;
                    mix(palette.ansi[base], palette.bg, 0.4)
                }
                _ => palette.fg,
            }
        }
    }
}

fn snapshot<T: EventListener>(term: &Term<T>, palette: &Palette) -> Snapshot {
    let content = term.renderable_content();
    let offset = content.display_offset;
    let lines = term.screen_lines();
    let mut rows = vec![Row::default(); lines];
    let selection = content.selection;
    for indexed in content.display_iter {
        let cell = indexed.cell;
        let row_ix = (indexed.point.line.0 + offset as i32) as usize;
        let Some(row) = rows.get_mut(row_ix) else { continue };
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let bold = cell.flags.contains(Flags::BOLD);
        let mut fg = resolve(cell.fg, content.colors, palette, bold);
        let mut bg = resolve(cell.bg, content.colors, palette, false);
        let mut has_bg = !matches!(cell.bg, Color::Named(NamedColor::Background));
        if cell.flags.contains(Flags::DIM) {
            fg = mix(fg, palette.bg, 0.4);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
            has_bg = true;
        }
        if selection.is_some_and(|s| s.contains(indexed.point)) {
            bg = mix(palette.bg, palette.fg, 0.3);
            has_bg = true;
        }
        if cell.flags.contains(Flags::HIDDEN) {
            fg = if has_bg { bg } else { palette.bg };
        }
        let style = Style {
            fg,
            bg: has_bg.then_some(bg),
            bold,
            italic: cell.flags.contains(Flags::ITALIC),
            underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            strike: cell.flags.contains(Flags::STRIKEOUT),
        };
        let start = row.text.len();
        // A tab or NUL cell draws as a space so columns stay aligned.
        let c = if cell.c == '\0' || cell.c == '\t' { ' ' } else { cell.c };
        row.text.push(c);
        if let Some(zw) = cell.zerowidth() {
            row.text.extend(zw);
        }
        let end = row.text.len();
        match row.runs.last_mut() {
            Some((r, s)) if *s == style && r.end == start => r.end = end,
            _ => row.runs.push((start..end, style)),
        }
    }
    // Trailing blanks in the default style needn't be laid out.
    for row in &mut rows {
        let keep = row.text.trim_end_matches(' ').len();
        if let Some((r, s)) = row.runs.last() {
            if s.bg.is_none() && !s.underline && !s.strike && r.end > keep {
                let cut = keep.max(r.start);
                row.text.truncate(cut);
                if cut == r.start {
                    row.runs.pop();
                } else if let Some((r, _)) = row.runs.last_mut() {
                    r.end = cut;
                }
            }
        }
    }
    let cur = content.cursor;
    let cursor_row = cur.point.line.0 + offset as i32;
    let cursor = match cur.shape {
        CursorShape::Hidden => None,
        _ if cursor_row < 0 || cursor_row as usize >= lines => None,
        shape => Some((
            cursor_row as usize,
            cur.point.column.0,
            match shape {
                CursorShape::Beam => CursorKind::Beam,
                CursorShape::Underline => CursorKind::Underline,
                _ => CursorKind::Block,
            },
        )),
    };
    Snapshot { rows, cursor, display_offset: offset, history: term.total_lines() - lines }
}

/// Modifier keys held with a key.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
}

/// The bytes a terminal sends for a non-text key (gpui key names), or `None`
/// when the key types text (that comes through text input) or isn't ours.
pub fn key_bytes(key: &str, m: Mods, app_cursor: bool) -> Option<Vec<u8>> {
    let csi = |s: &str| format!("\x1b[{s}").into_bytes();
    let arrow = |c: char| {
        // ⌥ moves by word and ⇧ selects, as xterm encodes them (modifier 3 / 2).
        let code = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
        if code > 1 {
            format!("\x1b[1;{code}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    Some(match key {
        "enter" => b"\r".to_vec(),
        "tab" if m.shift => csi("Z"),
        "tab" => b"\t".to_vec(),
        "escape" => b"\x1b".to_vec(),
        "backspace" => b"\x7f".to_vec(),
        "delete" => csi("3~"),
        // ⌘← / ⌘→: start and end of the line, as in Terminal.
        "left" if m.cmd => b"\x01".to_vec(),
        "right" if m.cmd => b"\x05".to_vec(),
        // ⌥← / ⌥→: back and forward a word (readline / zle keys).
        "left" if m.alt && !m.shift && !m.ctrl => b"\x1bb".to_vec(),
        "right" if m.alt && !m.shift && !m.ctrl => b"\x1bf".to_vec(),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" if app_cursor => b"\x1bOH".to_vec(),
        "end" if app_cursor => b"\x1bOF".to_vec(),
        "home" => csi("H"),
        "end" => csi("F"),
        "pageup" => csi("5~"),
        "pagedown" => csi("6~"),
        "f1" => b"\x1bOP".to_vec(),
        "f2" => b"\x1bOQ".to_vec(),
        "f3" => b"\x1bOR".to_vec(),
        "f4" => b"\x1bOS".to_vec(),
        "f5" => csi("15~"),
        "f6" => csi("17~"),
        "f7" => csi("18~"),
        "f8" => csi("19~"),
        "f9" => csi("20~"),
        "f10" => csi("21~"),
        "f11" => csi("23~"),
        "f12" => csi("24~"),
        "space" if m.ctrl => vec![0],
        // ⌃ + a letter or one of @[\]^_ : the control character.
        k if m.ctrl && !m.cmd && k.chars().count() == 1 => {
            let c = k.chars().next()?.to_ascii_lowercase();
            let byte = match c {
                'a'..='z' => c as u8 - b'a' + 1,
                '@' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '7' => 0x1f,
                '8' => 0x7f,
                _ => return None,
            };
            let mut out = Vec::new();
            if m.alt {
                out.push(0x1b);
            }
            out.push(byte);
            out
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::vte::ansi::Processor;

    fn term_with(bytes: &[u8], size: Size) -> Term<VoidListener> {
        let mut term = Term::new(config(true), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, bytes);
        term
    }

    fn pal() -> Palette {
        Palette::for_theme(0xdddddd, 0x111111)
    }

    #[test]
    fn snapshot_keeps_text_and_colors_per_run() {
        let term = term_with(b"plain \x1b[1;34mdir\x1b[0m file\r\nnext", Size { cols: 20, rows: 3 });
        let s = snapshot(&term, &pal());
        assert_eq!(s.rows[0].text, "plain dir file");
        assert_eq!(s.rows[1].text, "next");
        assert_eq!(s.rows[2].text, "");
        let (r, style) = &s.rows[0].runs[1];
        assert_eq!(&s.rows[0].text[r.clone()], "dir");
        assert!(style.bold);
        // Bold blue shows as bright blue.
        assert_eq!(style.fg, pal().ansi[12]);
        assert_eq!(s.rows[0].runs[0].1.fg, 0xdddddd);
        assert_eq!(s.cursor, Some((1, 4, CursorKind::Block)));
    }

    #[test]
    fn snapshot_scrolls_and_reports_history() {
        let mut text = Vec::new();
        for i in 0..10 {
            text.extend(format!("line {i}\r\n").into_bytes());
        }
        let mut term = term_with(&text, Size { cols: 10, rows: 3 });
        let s = snapshot(&term, &pal());
        assert_eq!(s.rows[0].text, "line 8");
        assert_eq!(s.history, 8);
        term.scroll_display(Scroll::Delta(2));
        let s = snapshot(&term, &pal());
        assert_eq!((s.rows[0].text.as_str(), s.display_offset), ("line 6", 2));
        // The cursor is below the view once scrolled back.
        assert_eq!(s.cursor, None);
    }

    #[test]
    fn snapshot_draws_background_and_256_colors() {
        let term = term_with(b"\x1b[48;5;21m \x1b[0m\x1b[38;2;1;2;3mx", Size { cols: 5, rows: 1 });
        let s = snapshot(&term, &pal());
        assert_eq!(s.rows[0].runs[0].1.bg, Some(0x0000ff));
        assert_eq!(s.rows[0].runs[1].1.fg, 0x010203);
    }

    #[test]
    fn keys_encode_like_xterm() {
        let none = Mods::default();
        assert_eq!(key_bytes("enter", none, false), Some(b"\r".to_vec()));
        assert_eq!(key_bytes("up", none, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes("up", none, true), Some(b"\x1bOA".to_vec()));
        let ctrl = Mods { ctrl: true, ..none };
        assert_eq!(key_bytes("c", ctrl, false), Some(vec![3]));
        assert_eq!(key_bytes("d", ctrl, false), Some(vec![4]));
        let alt = Mods { alt: true, ..none };
        assert_eq!(key_bytes("left", alt, false), Some(b"\x1bb".to_vec()));
        let cmd = Mods { cmd: true, ..none };
        assert_eq!(key_bytes("right", cmd, false), Some(b"\x05".to_vec()));
        assert_eq!(key_bytes("tab", Mods { shift: true, ..none }, false), Some(b"\x1b[Z".to_vec()));
        // Plain letters are text, not keys.
        assert_eq!(key_bytes("a", none, false), None);
    }

    #[test]
    fn paste_drops_control_characters() {
        // A nested end marker can't survive by reassembling after one pass.
        assert_eq!(paste_text("a\x1b[20\x1b[201~1~b"), "a[20[201~1~b");
        assert_eq!(paste_text("x\x03y\r\nz\tw\u{9b}"), "xy\rz\tw");
    }

    #[test]
    fn palette_indexes_cube_and_grays() {
        let p = pal();
        assert_eq!(p.indexed(16), 0x000000);
        assert_eq!(p.indexed(21), 0x0000ff);
        assert_eq!(p.indexed(231), 0xffffff);
        assert_eq!(p.indexed(232), 0x080808);
    }

    #[test]
    fn shell_runs_in_a_pty_and_reports_its_folder() {
        let dir = std::env::temp_dir();
        let (pty, _rx) = Pty::spawn(&dir, Size { cols: 80, rows: 5 }, true).expect("spawn shell");
        // The shell starts in the folder it was given.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let want = std::fs::canonicalize(&dir).unwrap();
        loop {
            if pty.shell_cwd().as_deref().and_then(|p| std::fs::canonicalize(p).ok()) == Some(want.clone()) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "cwd never matched");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        pty.write(&b"cd /\r"[..]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pty.shell_cwd().as_deref() != Some(Path::new("/")) {
            assert!(std::time::Instant::now() < deadline, "cd / never took effect");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
