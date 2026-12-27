//! PROTOTYPE, throwaway: not production code, no tests, debug builds only.
//!
//! Question: what should a terminal Dashboard look like for an operator who would rather not open
//! a browser? Three structurally different variants over the same reads the web Dashboard makes
//! (status file + read model, read-only), switchable from the bar at the bottom with `[` and `]`:
//!
//!   A  Ledger scroll: the web Ledger, top to bottom, as one scrolling column.
//!   B  Panes: a fixed console (Projects, History, Running, a live log of the selected Child).
//!   C  Tabs: one full-screen table per page (Slots, Projects, History) and a Child page.
//!
//! cargo run --bin katabatic-dashboard -- --prototype-tui [--state-root <dir>] [--variant B]
//! `--print WxH [--keys <keys>]` renders one frame as plain text instead, for a quick look.

use std::io::{Read as _, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use katabatic::events::{parse_rfc3339, rfc3339};

use crate::events;
use crate::history;
use crate::ledger;
use crate::logs;
use crate::pages::compact_duration;
use crate::query::{self, Offset, Query};
use crate::read_model::{self, ReadModel};
use crate::readable;
use crate::status::{self, Project, Reading, Status};
use crate::usage::{self, Usage};

const NAMES: [&str; 3] = ["Ledger scroll", "Panes", "Tabs"];
const REFRESH: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------------------------
// Entry

pub fn main(mut args: impl Iterator<Item = String>) -> ExitCode {
    let mut root = default_root();
    let mut variant = 0;
    let mut print: Option<(usize, usize)> = None;
    let mut keys = String::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state-root" => root = args.next().map(PathBuf::from),
            "--variant" => {
                variant = match args.next().as_deref() {
                    Some("A" | "a") => 0,
                    Some("B" | "b") => 1,
                    Some("C" | "c") => 2,
                    _ => return usage_error(),
                }
            }
            "--print" => {
                print = args.next().and_then(|size| {
                    let (w, h) = size.split_once('x')?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                });
                if print.is_none() {
                    return usage_error();
                }
            }
            "--keys" => keys = args.next().unwrap_or_default(),
            _ => return usage_error(),
        }
    }
    let Some(root) = root else {
        return usage_error();
    };
    let mut app = App::new(root, variant);
    if let Some((w, h)) = print {
        for key in replay(&keys) {
            app.handle(key);
        }
        let mut screen = Screen::new(w, h);
        app.draw(&mut screen);
        println!("{}", screen.plain());
        return ExitCode::SUCCESS;
    }
    let Some(_raw) = Raw::enter() else {
        eprintln!("katabatic-dashboard: --prototype-tui needs a terminal");
        return ExitCode::from(1);
    };
    unsafe {
        libc::signal(libc::SIGWINCH, on_winch as *const () as libc::sighandler_t);
    }
    let mut refreshed = Instant::now();
    loop {
        if refreshed.elapsed() >= REFRESH {
            app.refresh();
            refreshed = Instant::now();
        }
        let (w, h) = size();
        let mut screen = Screen::new(w, h);
        app.draw(&mut screen);
        out(&screen.ansi());
        if let Some(key) = key(REFRESH.saturating_sub(refreshed.elapsed())) {
            if key == Key::Char('r') {
                refreshed -= REFRESH;
            }
            if !app.handle(key) {
                return ExitCode::SUCCESS;
            }
        }
    }
}

fn usage_error() -> ExitCode {
    eprintln!(
        "usage: katabatic-dashboard --prototype-tui [--state-root <dir>] [--variant A|B|C] \
         [--print WxH [--keys <keys>]]"
    );
    ExitCode::from(2)
}

fn default_root() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")))?;
    Some(base.join("katabatic"))
}

fn replay(keys: &str) -> Vec<Key> {
    keys.chars()
        .map(|c| match c {
            '\r' | '\n' => Key::Enter,
            '\t' => Key::Tab,
            '^' => Key::Up,
            'v' => Key::Down,
            '<' => Key::Left,
            '>' => Key::Right,
            '~' => Key::Esc,
            c => Key::Char(c),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Terminal

struct Raw(libc::termios);

impl Raw {
    fn enter() -> Option<Raw> {
        unsafe {
            if libc::isatty(0) == 0 || libc::isatty(1) == 0 {
                return None;
            }
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let original = t;
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(0, libc::TCSANOW, &t);
            out("\x1b[?1049h\x1b[?25l");
            Some(Raw(original))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        out("\x1b[0m\x1b[?25h\x1b[?1049l");
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
    }
}

extern "C" fn on_winch(_: libc::c_int) {}

fn out(text: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

fn size() -> (usize, usize) {
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut w) == 0 && w.ws_col > 0 {
            (w.ws_col as usize, w.ws_row as usize)
        } else {
            (80, 24)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Tab,
    BackTab,
    Enter,
    Esc,
    Char(char),
}

/// None on timeout or a resize (SIGWINCH interrupts the poll), which both just redraw.
fn key(timeout: Duration) -> Option<Key> {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut fd, 1, timeout.as_millis() as i32) } <= 0 {
        return None;
    }
    let mut buf = [0u8; 32];
    let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
    if n <= 0 {
        return None;
    }
    Some(match &buf[..n as usize] {
        [0x1b, b'[' | b'O', b'A', ..] => Key::Up,
        [0x1b, b'[' | b'O', b'B', ..] => Key::Down,
        [0x1b, b'[' | b'O', b'C', ..] => Key::Right,
        [0x1b, b'[' | b'O', b'D', ..] => Key::Left,
        [0x1b, b'[' | b'O', b'H', ..] | [0x1b, b'[', b'1', b'~', ..] => Key::Home,
        [0x1b, b'[' | b'O', b'F', ..] | [0x1b, b'[', b'4', b'~', ..] => Key::End,
        [0x1b, b'[', b'5', b'~', ..] => Key::PageUp,
        [0x1b, b'[', b'6', b'~', ..] => Key::PageDown,
        [0x1b, b'[', b'Z', ..] => Key::BackTab,
        [0x1b] => Key::Esc,
        [0x1b, ..] => return None,
        [b'\r' | b'\n', ..] => Key::Enter,
        [b'\t', ..] => Key::Tab,
        [0x7f | 0x08, ..] => Key::Esc,
        [3 | 4, ..] => Key::Char('q'),
        bytes => Key::Char(std::str::from_utf8(bytes).ok()?.chars().next()?),
    })
}

// ---------------------------------------------------------------------------------------------
// A screen of styled cells, flushed whole each frame

#[derive(Clone, Copy, PartialEq, Default)]
struct St {
    fg: Option<u8>,
    bg: Option<u8>,
    bold: bool,
    dim: bool,
    rev: bool,
    ul: bool,
}

impl St {
    const fn fg(n: u8) -> St {
        St {
            fg: Some(n),
            bg: None,
            bold: false,
            dim: false,
            rev: false,
            ul: false,
        }
    }
    fn b(mut self) -> St {
        self.bold = true;
        self
    }
    fn u(mut self) -> St {
        self.ul = true;
        self
    }
    fn r(mut self) -> St {
        self.rev = true;
        self
    }
    fn on(mut self, n: u8) -> St {
        self.bg = Some(n);
        self
    }
    fn sgr(self) -> String {
        let mut p = vec!["0".to_string()];
        if self.bold {
            p.push("1".into());
        }
        if self.dim {
            p.push("2".into());
        }
        if self.ul {
            p.push("4".into());
        }
        if self.rev {
            p.push("7".into());
        }
        if let Some(n) = self.fg {
            p.push(format!("38;5;{n}"));
        }
        if let Some(n) = self.bg {
            p.push(format!("48;5;{n}"));
        }
        format!("\x1b[{}m", p.join(";"))
    }
}

const PLAIN: St = St {
    fg: None,
    bg: None,
    bold: false,
    dim: false,
    rev: false,
    ul: false,
};
const MUTED: St = St::fg(245);
const FAINT: St = St::fg(240);
const GREEN: St = St::fg(78);
const YELLOW: St = St::fg(221);
const RED: St = St::fg(203);
const ACCENT: St = St::fg(81);
const SELECTED_BG: u8 = 237;

// Indexed by `ledger::palette_slot`, like the web Look's eight project marks.
const PROJECT_COLOURS: [u8; 8] = [39, 170, 37, 208, 141, 149, 168, 110];

fn pc(name: &str) -> St {
    St::fg(PROJECT_COLOURS[ledger::palette_slot(name) as usize % 8])
}

type Line = Vec<(String, St)>;

const WIDE_PAD: char = '\0';

fn char_width(c: char) -> usize {
    let n = c as u32;
    match n {
        0x0300..=0x036f | 0x200b..=0x200f | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

fn text_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

fn line_width(line: &Line) -> usize {
    line.iter().map(|(t, _)| text_width(t)).sum()
}

/// `text` cut or padded to exactly `n` columns.
fn pad(text: &str, n: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let total = text_width(text);
    for c in text.chars() {
        let cw = char_width(c);
        if total > n && used + cw >= n {
            out.push('…');
            used += 1;
            break;
        }
        out.push(c);
        used += cw;
    }
    while used < n {
        out.push(' ');
        used += 1;
    }
    out
}

struct Screen {
    w: usize,
    h: usize,
    cells: Vec<(char, St)>,
}

impl Screen {
    fn new(w: usize, h: usize) -> Screen {
        Screen {
            w,
            h,
            cells: vec![(' ', PLAIN); w * h],
        }
    }

    /// Writes `text` from `x` on row `y`, clipped at `max_x` with an ellipsis; returns the end.
    fn put(&mut self, x: usize, y: usize, max_x: usize, text: &str, st: St) -> usize {
        let max_x = max_x.min(self.w);
        let start = x;
        let mut x = x;
        if y >= self.h {
            return x;
        }
        for c in text.chars() {
            let c = if c.is_control() { ' ' } else { c };
            let cw = char_width(c);
            if cw == 0 {
                continue;
            }
            if x + cw > max_x {
                if x > start {
                    let mut at = x - 1;
                    if self.cells[y * self.w + at].0 == WIDE_PAD && at > start {
                        self.cells[y * self.w + at].0 = ' ';
                        at -= 1;
                    }
                    self.cells[y * self.w + at].0 = '…';
                }
                break;
            }
            self.cells[y * self.w + x] = (c, st);
            if cw == 2 {
                self.cells[y * self.w + x + 1] = (WIDE_PAD, st);
            }
            x += cw;
        }
        x
    }

    fn line(&mut self, x: usize, y: usize, max_x: usize, line: &Line) -> usize {
        line.iter()
            .fold(x, |x, (text, st)| self.put(x, y, max_x, text, *st))
    }

    /// `line` with every span on the background `bg`, the row filled with it first.
    fn line_on(&mut self, x: usize, y: usize, max_x: usize, line: &Line, bg: u8) {
        self.fill(x, max_x, y, PLAIN.on(bg));
        let line: Line = line.iter().map(|(t, s)| (t.clone(), s.on(bg))).collect();
        self.line(x, y, max_x, &line);
    }

    fn fill(&mut self, x0: usize, x1: usize, y: usize, st: St) {
        if y >= self.h {
            return;
        }
        for x in x0..x1.min(self.w) {
            self.cells[y * self.w + x] = (' ', st);
        }
    }

    fn frame(&mut self, x: usize, y: usize, w: usize, h: usize, title: &Line, focused: bool) {
        if w < 2 || h < 2 {
            return;
        }
        let st = if focused { ACCENT } else { FAINT };
        let (x1, y1) = (x + w - 1, y + h - 1);
        for cx in x + 1..x1 {
            self.put(cx, y, x1, "─", st);
            self.put(cx, y1, x1, "─", st);
        }
        for cy in y + 1..y1 {
            self.put(x, cy, x + 1, "│", st);
            self.put(x1, cy, x1 + 1, "│", st);
        }
        self.put(x, y, x + 1, "╭", st);
        self.put(x1, y, x1 + 1, "╮", st);
        self.put(x, y1, x + 1, "╰", st);
        self.put(x1, y1, x1 + 1, "╯", st);
        let mut title = title.clone();
        title.insert(0, (" ".into(), PLAIN));
        title.push((" ".into(), PLAIN));
        if focused {
            for span in &mut title {
                span.1 = span.1.b();
            }
        }
        self.line(x + 2, y, x1 - 1, &title);
    }

    fn ansi(&self) -> String {
        let mut s = String::from("\x1b[H");
        for y in 0..self.h {
            let mut current = None;
            for x in 0..self.w {
                let (c, st) = self.cells[y * self.w + x];
                if c == WIDE_PAD {
                    continue;
                }
                if current != Some(st) {
                    s.push_str(&st.sgr());
                    current = Some(st);
                }
                s.push(c);
            }
            s.push_str("\x1b[0m");
            if y + 1 < self.h {
                s.push_str("\r\n");
            }
        }
        s
    }

    fn plain(&self) -> String {
        (0..self.h)
            .map(|y| {
                self.cells[y * self.w..(y + 1) * self.w]
                    .iter()
                    .filter(|(c, _)| *c != WIDE_PAD)
                    .map(|(c, _)| *c)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ---------------------------------------------------------------------------------------------
// What every variant shows: one read of the status file and the read model per refresh

struct Card {
    slot: u64,
    project: String,
    issue: Option<String>,
    kind: Option<String>,
    started: Option<SystemTime>,
    waiting: Option<String>,
    child: Option<events::Child>,
}

struct Snap {
    status: Result<Box<Status>, String>,
    written: Option<SystemTime>,
    cards: Vec<Card>,
    model_note: Option<String>,
    usage: Result<Usage, String>,
    history: Result<Vec<events::Child>, String>,
}

fn snap(root: &Path) -> Snap {
    let now = SystemTime::now();
    let now_s = unix(now);
    let status = match status::read(root) {
        Reading::Decoded(status) => Ok(status),
        Reading::Absent => Err(
            "No status file in this State root; Katabatic may not have run yet.".to_string(),
        ),
        Reading::Unreadable(why) => Err(format!("The status file cannot be read: {why}")),
        Reading::Raw { why, .. } => Err(format!("The status file cannot be shown. {why}")),
    };
    let model = read_model::open(root);
    let explain = |u: &read_model::Unavailable| strip_tags(&u.explanation());
    let written = status
        .as_ref()
        .ok()
        .and_then(|s| s.at.as_deref())
        .and_then(parse_rfc3339);
    let cards = match &status {
        Ok(status) => cards(status, model.as_ref().ok()),
        Err(_) => Vec::new(),
    };
    let pool = status.as_ref().ok().map(|s| s.pool.size);
    let usage = match &model {
        Ok(m) => m
            .spans(usage::window_start(now_s))
            .map(|spans| usage::build(now_s, &spans.children, spans.oldest, pool))
            .map_err(|u| explain(&u)),
        Err(u) => Err(explain(u)),
    };
    let history = match &model {
        Ok(m) => m
            .history(|_| true, None, None, None, 300)
            .map(|h| h.children)
            .map_err(|u| explain(&u)),
        Err(u) => Err(explain(u)),
    };
    Snap {
        model_note: model.as_ref().err().map(explain),
        status,
        written,
        cards,
        usage,
        history,
    }
}

/// The busy Slots in start order, each with the read model's Child when it has it; the same
/// matching the Ledger's Running does.
fn cards(status: &Status, model: Option<&ReadModel>) -> Vec<Card> {
    let mut cards = Vec::new();
    let mut taken = Vec::new();
    let busy = || status.pool.slots.iter().filter(|s| s.state == "busy");
    for slot in busy() {
        let Some(live) = status.children.iter().find(|c| c.slot == Some(slot.slot)) else {
            continue;
        };
        let child = match (model, live.project.as_deref(), live.child) {
            (Some(m), Some(p), Some(n)) => m.running(p, n, slot.slot).ok().flatten(),
            _ => None,
        };
        if let Some(id) = child.as_ref().and_then(|c| c.id.clone()) {
            taken.push(id);
        }
        let started = child
            .as_ref()
            .and_then(|c| c.started.as_deref())
            .or(live.started.as_deref())
            .and_then(parse_rfc3339);
        cards.push(Card {
            slot: slot.slot,
            project: slot.project.clone().unwrap_or_default(),
            issue: live.issue.clone(),
            kind: Some(live.kind.clone()).filter(|k| !k.is_empty()),
            started,
            waiting: live.waiting.as_ref().map(|w| match w.reset.as_deref() {
                Some(reset) => format!("waiting out a limit, resets {}", hm(reset)),
                None => "waiting out a limit".into(),
            }),
            child,
        });
    }
    let taken: Vec<&str> = taken.iter().map(String::as_str).collect();
    let mut leftovers = Vec::new();
    for slot in busy() {
        if cards.iter().any(|c| c.slot == slot.slot) {
            continue;
        }
        let leftover = status.leftovers.iter().find(|l| l.slot == slot.slot);
        let child = match (model, leftover) {
            (Some(m), Some(l)) => match (l.project.as_deref(), l.child) {
                (Some(p), Some(n)) => m.leftover(p, n, &taken).ok().flatten(),
                _ => None,
            },
            _ => None,
        };
        leftovers.push(Card {
            slot: slot.slot,
            project: slot.project.clone().unwrap_or_default(),
            issue: leftover.and_then(|l| l.issue.clone()),
            kind: None,
            started: child
                .as_ref()
                .and_then(|c| c.started.as_deref())
                .and_then(parse_rfc3339),
            waiting: Some("left by an earlier run".into()),
            child,
        });
    }
    cards.extend(leftovers);
    cards.sort_by_key(|c| (c.started.is_none(), c.started));
    cards
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn unix(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn offset() -> Option<Offset> {
    static OFFSET: OnceLock<Option<Offset>> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe {
            let now = libc::time(std::ptr::null_mut());
            libc::localtime_r(&now, &mut tm);
        }
        let text = format!("tz={}", tm.tm_gmtoff / 60);
        Offset::from_query(&Query::parse(&text))
    })
}

fn local(at: &str) -> Option<String> {
    parse_rfc3339(at)?;
    Some(query::local(at, offset()))
}

fn hm(at: &str) -> String {
    local(at).map_or_else(|| at.to_string(), |l| l[11..16].to_string())
}

fn hm_unix(secs: i64) -> String {
    rfc3339(UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64)).map_or_else(String::new, |at| hm(&at))
}

fn day_label(at: &str) -> String {
    let Some(day) = local(at).map(|l| l[..10].to_string()) else {
        return "Undated".into();
    };
    let now = SystemTime::now();
    let today = rfc3339(now).and_then(|t| local(&t)).unwrap_or_default();
    let yesterday = rfc3339(now - Duration::from_secs(86_400))
        .and_then(|t| local(&t))
        .unwrap_or_default();
    if today.starts_with(&day) {
        "Today".into()
    } else if yesterday.starts_with(&day) {
        "Yesterday".into()
    } else {
        day
    }
}

fn since(started: Option<SystemTime>) -> String {
    started.map_or_else(String::new, |t| {
        compact_duration(SystemTime::now().duration_since(t).unwrap_or_default().as_secs())
    })
}

fn age_line(snap: &Snap) -> Line {
    match snap.written {
        Some(at) => {
            let age = SystemTime::now().duration_since(at).unwrap_or_default().as_secs();
            let st = if age > 120 { YELLOW } else { MUTED };
            vec![(format!("status written {} ago", compact_duration(age)), st)]
        }
        None => vec![("status file not read".into(), YELLOW)],
    }
}

fn state(project: &Project) -> (String, St) {
    let (word, tone) = ledger::state_word(project);
    let st = match tone {
        ledger::Tone::Warning => YELLOW,
        ledger::Tone::Failure => RED,
        ledger::Tone::Muted => MUTED,
    };
    let until = match &project.pause {
        Some(pause) if word == "Paused" => format!(" until {}", hm(&pause.ends)),
        _ => String::new(),
    };
    (format!("{word}{until}"), st)
}

fn demand(project: &Project) -> u64 {
    project.demand.values().filter_map(|d| d.count).sum()
}

fn tone(child: &events::Child) -> (char, St) {
    match history::tone(child) {
        history::Tone::Success => ('✓', GREEN),
        history::Tone::Neutral => ('·', MUTED),
        history::Tone::Failure => ('✗', RED),
    }
}

fn outcome(child: &events::Child) -> (String, St) {
    if let Some((label, colour)) = history::settle_label(child) {
        let st = if colour == "success" { GREEN } else { YELLOW };
        return (label.to_string(), st);
    }
    (history::outcome_text(child).to_string(), tone(child).1)
}

fn pr_short(child: &events::Child) -> String {
    child.pr_url.as_deref().map_or_else(String::new, |url| {
        url.rsplit_once("/pull/")
            .map_or_else(|| "PR".into(), |(_, n)| format!("PR #{n}"))
    })
}

fn issue_text(issue: Option<&str>) -> String {
    issue.map_or_else(|| "claiming".into(), |i| format!("#{i}"))
}

fn ended_issue(child: &events::Child) -> String {
    child.issue.as_deref().map_or_else(|| "–".into(), |i| format!("#{i}"))
}

fn short_day(at: &str) -> String {
    local(at).map_or_else(String::new, |l| l[5..10].to_string())
}

// ---------------------------------------------------------------------------------------------
// Logs

fn tail(path: &str, window: u64) -> Option<String> {
    let (mut file, length) = logs::open_regular(Path::new(path))?;
    let start = length.saturating_sub(window);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(window).read_to_end(&mut bytes).ok()?;
    if start > 0
        && let Some(i) = bytes.iter().position(|&b| b == b'\n')
    {
        bytes.drain(..=i);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn sources(child: &events::Child) -> Vec<(String, String)> {
    child
        .child_log
        .iter()
        .map(|path| ("Child log".to_string(), path.clone()))
        .chain(
            child
                .pass_logs
                .iter()
                .enumerate()
                .map(|(i, path)| (format!("Pass log {}", i + 1), path.clone())),
        )
        .collect()
}

/// The log's last 256 KiB as display rows, wrapped to `width`: readable rows for stream-json.
fn log_rows(path: &str, width: usize) -> Vec<(String, St)> {
    let Some(text) = tail(path, 256 * 1024) else {
        return vec![("(this log cannot be read; it may have been removed)".into(), YELLOW)];
    };
    let rows: Vec<(String, St)> = match readable::read(&text) {
        Some(rows) => rows
            .into_iter()
            .map(|row| {
                let st = match row.kind {
                    "tool-call" => GREEN,
                    "tool-result" | "thinking" => MUTED,
                    "system" => YELLOW,
                    _ => PLAIN,
                };
                (row.text, st)
            })
            .collect(),
        None => text.lines().map(|l| (l.to_string(), PLAIN)).collect(),
    };
    let width = width.max(8);
    rows.into_iter()
        .flat_map(|(text, st)| {
            let mut out = Vec::new();
            for line in text.split('\n') {
                let chars: Vec<char> = line.chars().collect();
                if chars.is_empty() {
                    out.push((String::new(), st));
                }
                for chunk in chars.chunks(width) {
                    out.push((chunk.iter().collect(), st));
                }
            }
            out
        })
        .collect()
}

fn peek(path: &str) -> Vec<String> {
    let Some(text) = tail(path, 4096) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

/// Draws `rows` into the box `x..x+w`, `y..y+h`, `scroll` lines up from the end.
fn draw_log(scr: &mut Screen, x: usize, y: usize, w: usize, h: usize, rows: &[(String, St)], scroll: &mut usize) {
    let max_scroll = rows.len().saturating_sub(h);
    *scroll = (*scroll).min(max_scroll);
    let start = rows.len().saturating_sub(h + *scroll);
    for (i, (text, st)) in rows[start..].iter().take(h).enumerate() {
        scr.put(x, y + i, x + w, text, *st);
    }
}

// ---------------------------------------------------------------------------------------------
// The app: one snapshot, three variants, the switcher

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Running,
    History,
    Log,
}

struct App {
    root: PathBuf,
    snap: Snap,
    variant: usize,
    // A
    a_scroll: usize,
    // B
    b_focus: Focus,
    b_list: Focus,
    b_run: usize,
    b_hist: usize,
    b_src: Option<usize>,
    b_scroll: usize,
    b_for: Option<String>,
    // C
    c_tab: usize,
    c_sel: [usize; 3],
    c_failed: bool,
    c_project: Option<String>,
    c_open: Option<String>,
    c_src: Option<usize>,
    c_scroll: usize,
}

impl App {
    fn new(root: PathBuf, variant: usize) -> App {
        App {
            snap: snap(&root),
            root,
            variant,
            a_scroll: 0,
            b_focus: Focus::Running,
            b_list: Focus::Running,
            b_run: 0,
            b_hist: 0,
            b_src: None,
            b_scroll: 0,
            b_for: None,
            c_tab: 0,
            c_sel: [0; 3],
            c_failed: false,
            c_project: None,
            c_open: None,
            c_src: None,
            c_scroll: 0,
        }
    }

    fn refresh(&mut self) {
        self.snap = snap(&self.root);
    }

    fn find(&self, id: &str) -> Option<&events::Child> {
        self.snap
            .cards
            .iter()
            .filter_map(|c| c.child.as_ref())
            .chain(self.snap.history.iter().flatten())
            .find(|c| c.id.as_deref() == Some(id))
    }

    /// False to quit.
    fn handle(&mut self, key: Key) -> bool {
        match key {
            Key::Char('q') => return false,
            Key::Char(']') => self.variant = (self.variant + 1) % 3,
            Key::Char('[') => self.variant = (self.variant + 2) % 3,
            Key::Char('r') => {}
            key => match self.variant {
                0 => self.handle_a(key),
                1 => self.handle_b(key),
                _ => self.handle_c(key),
            },
        }
        true
    }

    fn draw(&mut self, scr: &mut Screen) {
        if scr.h < 4 || scr.w < 20 {
            return;
        }
        match self.variant {
            0 => self.draw_a(scr),
            1 => self.draw_b(scr),
            _ => self.draw_c(scr),
        }
        self.switcher(scr);
    }

    fn switcher(&self, scr: &mut Screen) {
        let y = scr.h - 1;
        let bar = St::fg(250).on(235);
        scr.fill(0, scr.w, y, bar);
        let hints = match self.variant {
            0 => " ↑↓ PgUp PgDn g G scroll",
            1 => " Tab focus  ↑↓ select  ←→ log  PgUp PgDn End log",
            _ if self.c_open.is_some() => " Esc back  ←→ log  ↑↓ PgUp PgDn End scroll",
            _ => " 1 2 3 Tab page  ↑↓ select  ⏎ open  f failures  x clear",
        };
        let right = "[ ] variant · r refresh · q quit ";
        let rx = scr.w.saturating_sub(text_width(right));
        scr.put(rx, y, scr.w, right, bar);
        let pill = format!(
            " ◀  {} · {}  ▶ ",
            ['A', 'B', 'C'][self.variant],
            NAMES[self.variant]
        );
        let px = scr.w.saturating_sub(text_width(&pill)) / 2;
        scr.put(0, y, px.saturating_sub(1), hints, bar);
        scr.put(px, y, scr.w, &pill, St::fg(16).on(222).b());
    }

    // ---------------- A: Ledger scroll -------------------------------------------------------

    fn handle_a(&mut self, key: Key) {
        match key {
            Key::Up | Key::Char('k') => self.a_scroll = self.a_scroll.saturating_sub(1),
            Key::Down | Key::Char('j') => self.a_scroll += 1,
            Key::PageUp => self.a_scroll = self.a_scroll.saturating_sub(20),
            Key::PageDown | Key::Char(' ') => self.a_scroll += 20,
            Key::Home | Key::Char('g') => self.a_scroll = 0,
            Key::End | Key::Char('G') => self.a_scroll = usize::MAX,
            _ => {}
        }
    }

    fn draw_a(&mut self, scr: &mut Screen) {
        let lines = self.ledger_lines(scr.w.saturating_sub(2));
        let h = scr.h - 1;
        self.a_scroll = self.a_scroll.min(lines.len().saturating_sub(h));
        for (i, line) in lines.iter().skip(self.a_scroll).take(h).enumerate() {
            scr.line(1, i, scr.w - 1, line);
        }
        if lines.len() > h {
            let pos = format!(" {}/{} ", self.a_scroll + h.min(lines.len()), lines.len());
            scr.put(scr.w - text_width(&pos) - 1, 0, scr.w, &pos, FAINT);
        }
    }

    fn ledger_lines(&self, w: usize) -> Vec<Line> {
        let snap = &self.snap;
        let mut lines: Vec<Line> = Vec::new();
        let mut head: Line = vec![(" KATABATIC ".into(), St::fg(16).on(81).b()), ("  ".into(), PLAIN)];
        head.extend(age_line(snap));
        lines.push(head);
        lines.push(vec![]);
        if let Some(note) = &snap.model_note {
            lines.push(vec![(note.clone(), YELLOW)]);
            lines.push(vec![]);
        }
        match &snap.status {
            Err(why) => {
                lines.push(vec![(why.clone(), YELLOW)]);
                lines.push(vec![]);
            }
            Ok(status) => {
                lines.push(vec![(ledger::headline(status), PLAIN.b())]);
                lines.push(vec![]);
                lines.extend(slot_grid(status, w));
                lines.push(vec![]);
                for project in &status.projects {
                    let (word, st) = state(project);
                    lines.push(vec![
                        ("● ".into(), pc(&project.name)),
                        (project.name.clone(), PLAIN.b()),
                        ("  ".into(), PLAIN),
                        (word, st),
                    ]);
                }
                lines.push(vec![]);
            }
        }
        lines.push(section("Last 24 hours"));
        match &snap.usage {
            Ok(usage) => lines.extend(chart(usage, w, 6)),
            Err(why) => lines.push(vec![(why.clone(), YELLOW)]),
        }
        lines.push(vec![]);
        if snap.status.is_ok() {
            lines.push(section("Running"));
            if snap.cards.is_empty() {
                lines.push(vec![("Nothing is running.".into(), MUTED)]);
            }
            for card in &snap.cards {
                lines.push(card_line(card));
                if let Some(path) = card.child.as_ref().and_then(|c| c.child_log.as_deref()) {
                    for l in peek(path) {
                        lines.push(vec![("    │ ".into(), FAINT), (l, MUTED)]);
                    }
                }
            }
            lines.push(vec![]);
        }
        lines.push(section("History"));
        match &snap.history {
            Err(why) => lines.push(vec![(why.clone(), YELLOW)]),
            Ok(children) if children.is_empty() => {
                lines.push(vec![("No Child has ended yet.".into(), MUTED)])
            }
            Ok(children) => {
                let mut day = None;
                for child in children.iter().take(80) {
                    let this = child.started.as_deref().map(day_label);
                    if this != day {
                        lines.push(vec![(this.clone().unwrap_or_default(), MUTED.b())]);
                        day = this;
                    }
                    lines.push(history_line(child));
                }
            }
        }
        lines
    }

    // ---------------- B: Panes ---------------------------------------------------------------

    fn handle_b(&mut self, key: Key) {
        let hist_len = self.snap.history.as_ref().map_or(0, Vec::len);
        let list_len = |focus| if focus == Focus::Running { self.snap.cards.len() } else { hist_len };
        match key {
            Key::Tab => {
                self.b_focus = match self.b_focus {
                    Focus::Running => Focus::History,
                    Focus::History => Focus::Log,
                    Focus::Log => Focus::Running,
                }
            }
            Key::BackTab => {
                self.b_focus = match self.b_focus {
                    Focus::Running => Focus::Log,
                    Focus::History => Focus::Running,
                    Focus::Log => Focus::History,
                }
            }
            Key::Up | Key::Char('k') | Key::Down | Key::Char('j') => {
                let up = matches!(key, Key::Up | Key::Char('k'));
                match self.b_focus {
                    Focus::Log => {
                        self.b_scroll = if up { self.b_scroll + 1 } else { self.b_scroll.saturating_sub(1) }
                    }
                    focus => {
                        let len = list_len(focus);
                        let sel = if focus == Focus::Running { &mut self.b_run } else { &mut self.b_hist };
                        *sel = if up { sel.saturating_sub(1) } else { (*sel + 1).min(len.saturating_sub(1)) };
                        self.b_list = focus;
                    }
                }
            }
            Key::PageUp => self.b_scroll += 15,
            Key::PageDown => self.b_scroll = self.b_scroll.saturating_sub(15),
            Key::End | Key::Char('G') => self.b_scroll = 0,
            Key::Left | Key::Char('h') => {
                self.b_src = Some(self.b_src.unwrap_or(usize::MAX).saturating_sub(1));
                self.b_scroll = 0;
            }
            Key::Right | Key::Char('l') => {
                self.b_src = Some(self.b_src.map_or(usize::MAX, |s| s.saturating_add(1)));
                self.b_scroll = 0;
            }
            _ => {}
        }
    }

    fn draw_b(&mut self, scr: &mut Screen) {
        let (w, h) = (scr.w, scr.h);
        let body = h - 2;
        // Header strip: the Headline, the Pool as cells, the day as a sparkline.
        let bar = PLAIN.on(236);
        scr.fill(0, w, 0, bar);
        let mut x = scr.put(1, 0, w, "KATABATIC", ACCENT.on(236).b());
        if let Ok(status) = &self.snap.status {
            let busy = status.pool.slots.iter().filter(|s| s.state == "busy").count();
            x = scr.put(x + 2, 0, w, &format!("{busy}/{} Slots ", status.pool.size), St::fg(252).on(236));
            for slot in &status.pool.slots {
                let (glyph, st) = match slot.project.as_deref().filter(|_| slot.state == "busy") {
                    Some(project) => ("■", pc(project).on(236)),
                    None => ("□", FAINT.on(236)),
                };
                x = scr.put(x, 0, w, glyph, st);
            }
        }
        let age: Line = age_line(&self.snap).into_iter().map(|(t, s)| (t, s.on(236))).collect();
        x = scr.line(x + 2, 0, w, &age);
        if let Ok(usage) = &self.snap.usage {
            let spark = sparkline(usage);
            let label = "24h ";
            let sx = w.saturating_sub(text_width(&spark) + text_width(label) + 1);
            if sx > x + 2 {
                scr.put(sx, 0, w, label, MUTED.on(236));
                scr.put(sx + label.len(), 0, w, &spark, ACCENT.on(236));
            }
        }

        let lw = (w / 3).clamp(30, 60).min(w / 2);
        let (rx, rw) = (lw, w - lw);
        // Projects
        let projects: &[Project] = self.snap.status.as_ref().map_or(&[], |s| &s.projects);
        let ph = (projects.len() + 2).clamp(3, body / 2);
        scr.frame(0, 1, lw, ph, &vec![("Projects".into(), PLAIN)], false);
        for (i, project) in projects.iter().take(ph - 2).enumerate() {
            let (word, st) = state(project);
            let y = 2 + i;
            let x = scr.put(2, y, lw - 1, "● ", pc(&project.name));
            let name_w = 16.min(lw.saturating_sub(6));
            let x = scr.put(x, y, lw - 1, &pad(&project.name, name_w), PLAIN.b());
            scr.put(x + 1, y, lw - 1, &word, st);
        }
        if let Err(why) = &self.snap.status {
            scr.put(2, 2, lw - 1, why, YELLOW);
        }
        // History
        let hy = 1 + ph;
        let hh = body - ph;
        let focus_h = self.b_focus == Focus::History;
        let empty = Vec::new();
        let hist = self.snap.history.as_ref().unwrap_or(&empty);
        self.b_hist = self.b_hist.min(hist.len().saturating_sub(1));
        scr.frame(0, hy, lw, hh, &vec![("History".into(), PLAIN), (format!(" {}", hist.len()), MUTED)], focus_h);
        let inner = hh.saturating_sub(2);
        let top = self.b_hist.saturating_sub(inner.saturating_sub(1));
        for (i, child) in hist.iter().enumerate().skip(top).take(inner) {
            let y = hy + 1 + i - top;
            let (glyph, gst) = tone(child);
            let (word, ost) = outcome(child);
            let line: Line = vec![
                (child.started.as_deref().map(|at| if day_label(at) == "Today" { hm(at) } else { short_day(at) }).unwrap_or_default(), MUTED),
                (format!(" {glyph} "), gst),
                (child.project.clone(), pc(&child.project)),
                (format!(" {}", ended_issue(child)), PLAIN),
                (format!(" {word}"), ost),
            ];
            if i == self.b_hist && (focus_h || self.b_list == Focus::History) {
                scr.line_on(1, y, lw - 1, &line, if focus_h { SELECTED_BG } else { 235 });
            } else {
                scr.line(1, y, lw - 1, &line);
            }
        }
        if let Err(why) = &self.snap.history {
            scr.put(2, hy + 1, lw - 1, why, YELLOW);
        }
        // Running
        let cards = &self.snap.cards;
        self.b_run = self.b_run.min(cards.len().saturating_sub(1));
        let rh = (cards.len() + 2).clamp(3, body * 2 / 5);
        let focus_r = self.b_focus == Focus::Running;
        scr.frame(rx, 1, rw, rh, &vec![("Running".into(), PLAIN), (format!(" {}", cards.len()), MUTED)], focus_r);
        if cards.is_empty() {
            scr.put(rx + 2, 2, rx + rw - 1, "Nothing is running.", MUTED);
        }
        let inner = rh - 2;
        let top = self.b_run.saturating_sub(inner.saturating_sub(1));
        for (i, card) in cards.iter().enumerate().skip(top).take(inner) {
            let y = 2 + i - top;
            let line = card_line(card);
            if i == self.b_run && (focus_r || self.b_list == Focus::Running) {
                scr.line_on(rx + 1, y, rx + rw - 1, &line, if focus_r { SELECTED_BG } else { 235 });
            } else {
                scr.line(rx + 1, y, rx + rw - 1, &line);
            }
        }
        // Log of the selected Child
        let ly = 1 + rh;
        let lh = body - rh;
        let selected = match self.b_list {
            Focus::History => hist.get(self.b_hist),
            _ => cards.get(self.b_run).and_then(|c| c.child.as_ref()),
        };
        let id = selected.and_then(|c| c.id.clone());
        if id != self.b_for {
            self.b_for = id;
            self.b_src = None;
            self.b_scroll = 0;
        }
        let focus_l = self.b_focus == Focus::Log;
        match selected {
            None => {
                scr.frame(rx, ly, rw, lh, &vec![("Log".into(), PLAIN)], focus_l);
                scr.put(rx + 2, ly + 1, rx + rw - 1, "Select a Child to follow its log.", MUTED);
            }
            Some(child) => {
                let srcs = sources(child);
                let src = self.b_src.unwrap_or(usize::MAX).min(srcs.len().saturating_sub(1));
                self.b_src = Some(src);
                let mut title: Line = vec![
                    (child.project.clone(), pc(&child.project)),
                    (format!(" #{}", child.issue.as_deref().unwrap_or("?")), PLAIN),
                ];
                for (i, (name, _)) in srcs.iter().enumerate() {
                    let st = if i == src { PLAIN.r() } else { MUTED };
                    title.push(("  ".into(), PLAIN));
                    title.push((name.replace("Pass log ", "pass "), st));
                }
                if self.b_scroll > 0 {
                    title.push((format!("  ↑{} lines, End to follow", self.b_scroll), YELLOW));
                }
                scr.frame(rx, ly, rw, lh, &title, focus_l);
                match srcs.get(src) {
                    Some((_, path)) => {
                        let rows = log_rows(path, rw - 4);
                        draw_log(scr, rx + 2, ly + 1, rw - 4, lh - 2, &rows, &mut self.b_scroll);
                    }
                    None => {
                        scr.put(rx + 2, ly + 1, rx + rw - 1, "This Child names no log.", MUTED);
                    }
                }
            }
        }
    }

    // ---------------- C: Tabs ----------------------------------------------------------------

    fn history_rows(&self) -> Vec<&events::Child> {
        self.snap
            .history
            .iter()
            .flatten()
            .filter(|c| !self.c_failed || matches!(history::tone(c), history::Tone::Failure))
            .filter(|c| self.c_project.as_deref().is_none_or(|p| c.project == p))
            .collect()
    }

    fn c_len(&self) -> usize {
        match self.c_tab {
            0 => self.snap.status.as_ref().map_or(0, |s| s.pool.slots.len()),
            1 => self.snap.status.as_ref().map_or(0, |s| s.projects.len()),
            _ => self.history_rows().len(),
        }
    }

    fn handle_c(&mut self, key: Key) {
        if self.c_open.is_some() {
            match key {
                Key::Esc | Key::Char('h') => self.c_open = None,
                Key::Left | Key::BackTab => {
                    self.c_src = Some(self.c_src.unwrap_or(usize::MAX).saturating_sub(1));
                    self.c_scroll = 0;
                }
                Key::Right | Key::Tab | Key::Char('l') => {
                    self.c_src = Some(self.c_src.map_or(usize::MAX, |s| s.saturating_add(1)));
                    self.c_scroll = 0;
                }
                Key::Up | Key::Char('k') => self.c_scroll += 1,
                Key::Down | Key::Char('j') => self.c_scroll = self.c_scroll.saturating_sub(1),
                Key::PageUp => self.c_scroll += 20,
                Key::PageDown => self.c_scroll = self.c_scroll.saturating_sub(20),
                Key::Home | Key::Char('g') => self.c_scroll = usize::MAX,
                Key::End | Key::Char('G') => self.c_scroll = 0,
                _ => {}
            }
            return;
        }
        let len = self.c_len();
        let sel = &mut self.c_sel[self.c_tab];
        match key {
            Key::Char(c @ '1'..='3') => self.c_tab = c as usize - '1' as usize,
            Key::Tab | Key::Right => self.c_tab = (self.c_tab + 1) % 3,
            Key::BackTab | Key::Left => self.c_tab = (self.c_tab + 2) % 3,
            Key::Up | Key::Char('k') => *sel = sel.saturating_sub(1),
            Key::Down | Key::Char('j') => *sel = (*sel + 1).min(len.saturating_sub(1)),
            Key::PageUp => *sel = sel.saturating_sub(20),
            Key::PageDown => *sel = (*sel + 20).min(len.saturating_sub(1)),
            Key::Home | Key::Char('g') => *sel = 0,
            Key::End | Key::Char('G') => *sel = len.saturating_sub(1),
            Key::Char('f') => {
                self.c_failed = !self.c_failed;
                self.c_sel[2] = 0;
            }
            Key::Char('x') => {
                self.c_failed = false;
                self.c_project = None;
                self.c_sel[2] = 0;
            }
            Key::Enter => {
                let sel = *sel;
                match self.c_tab {
                    0 => {
                        let slot = self.snap.status.as_ref().ok().and_then(|s| s.pool.slots.get(sel)).map(|s| s.slot);
                        self.c_open = self
                            .snap
                            .cards
                            .iter()
                            .find(|c| Some(c.slot) == slot)
                            .and_then(|c| c.child.as_ref()?.id.clone());
                    }
                    1 => {
                        self.c_project = self.snap.status.as_ref().ok().and_then(|s| s.projects.get(sel)).map(|p| p.name.clone());
                        self.c_tab = 2;
                        self.c_sel[2] = 0;
                    }
                    _ => self.c_open = self.history_rows().get(sel).and_then(|c| c.id.clone()),
                }
                self.c_src = None;
                self.c_scroll = 0;
            }
            _ => {}
        }
    }

    fn draw_c(&mut self, scr: &mut Screen) {
        let w = scr.w;
        // Tab bar, like the web nav.
        let mut x = scr.put(0, 0, w, " katabatic ", St::fg(16).on(81).b());
        for (i, name) in ["Slots", "Projects", "History"].iter().enumerate() {
            let label = format!(" {} {name} ", i + 1);
            let st = if i == self.c_tab && self.c_open.is_none() { PLAIN.r().b() } else if i == self.c_tab { PLAIN.u() } else { MUTED };
            x = scr.put(x + 1, 0, w, &label, st);
        }
        let mut right = age_line(&self.snap);
        if let Ok(status) = &self.snap.status {
            let busy = status.pool.slots.iter().filter(|s| s.state == "busy").count();
            right.insert(0, (format!("{busy} of {} Slots in use · ", status.pool.size), MUTED));
        }
        let rx = w.saturating_sub(line_width(&right) + 1);
        if rx > x + 1 {
            scr.line(rx, 0, w, &right);
        }
        for cx in 0..w {
            scr.put(cx, 1, w, "─", FAINT);
        }
        if let Some(id) = self.c_open.clone() {
            return self.draw_child(scr, &id);
        }
        let (headers, rows): (Vec<&str>, Vec<Line>) = match self.c_tab {
            0 => (vec!["SLOT", "PROJECT", "WORK", "KIND", "PHASE", "RUNNING", "NOTE"], self.slot_rows()),
            1 => (
                vec!["PROJECT", "STATE", "RUN", "WEIGHT", "CAP", "DEMAND", "HELD", "SPINDRIFT"],
                self.project_rows(),
            ),
            _ => (vec!["STARTED", "PROJECT", "ISSUE", "KIND", "OUTCOME", "TOOK", "PR"], self.history_table()),
        };
        let mut y = 2;
        if self.c_tab == 2 && (self.c_failed || self.c_project.is_some()) {
            let mut filter = String::from("showing ");
            filter += if self.c_failed { "failures" } else { "Children" };
            if let Some(p) = &self.c_project {
                filter += &format!(" of {p}");
            }
            scr.put(1, y, w, &format!("{filter}  (x clears)"), YELLOW);
            y += 1;
        }
        let notes: Vec<&String> = match self.c_tab {
            2 => self.snap.history.as_ref().err().into_iter().collect(),
            _ => self.snap.status.as_ref().err().into_iter().collect(),
        };
        for note in notes {
            scr.put(1, y, w, note, YELLOW);
            y += 1;
        }
        let sel = &mut self.c_sel[self.c_tab];
        *sel = (*sel).min(rows.len().saturating_sub(1));
        table(scr, y, scr.h - 1, &headers, &rows, *sel);
    }

    fn slot_rows(&self) -> Vec<Line> {
        let Ok(status) = &self.snap.status else {
            return Vec::new();
        };
        status
            .pool
            .slots
            .iter()
            .map(|slot| {
                let n = (slot.slot.to_string(), MUTED);
                match self.snap.cards.iter().find(|c| c.slot == slot.slot) {
                    Some(card) => vec![
                        n,
                        (format!("● {}", card.project), pc(&card.project)),
                        (issue_text(card.issue.as_deref()), PLAIN),
                        (card.kind.clone().unwrap_or_default(), MUTED),
                        (card.child.as_ref().and_then(|c| c.phase.clone()).unwrap_or_default(), ACCENT),
                        (since(card.started), PLAIN),
                        (card.waiting.clone().unwrap_or_default(), YELLOW),
                    ],
                    None if slot.state == "busy" => vec![n, (slot.project.clone().unwrap_or_default(), PLAIN), ("claiming".into(), MUTED)],
                    None => vec![n, ("free".into(), FAINT)],
                }
            })
            .collect()
    }

    fn project_rows(&self) -> Vec<Line> {
        let Ok(status) = &self.snap.status else {
            return Vec::new();
        };
        let opt = |v: Option<u64>| v.map_or_else(|| "–".to_string(), |v| v.to_string());
        status
            .projects
            .iter()
            .map(|p| {
                let (word, st) = state(p);
                vec![
                    (format!("● {}", p.name), pc(&p.name)),
                    (word, st),
                    (p.running.to_string(), PLAIN),
                    (opt(p.weight), MUTED),
                    (opt(p.cap), MUTED),
                    (demand(p).to_string(), PLAIN),
                    (if p.held.is_empty() { String::new() } else { format!("{} held", p.held.len()) }, YELLOW),
                    (p.spindrift_version.clone().unwrap_or_default(), MUTED),
                ]
            })
            .collect()
    }

    fn history_table(&self) -> Vec<Line> {
        self.history_rows()
            .into_iter()
            .map(|c| {
                let started = c.started.as_deref().map_or_else(String::new, |at| {
                    if day_label(at) == "Today" { hm(at) } else { format!("{} {}", short_day(at), hm(at)) }
                });
                let (glyph, _) = tone(c);
                let (word, ost) = outcome(c);
                vec![
                    (started, MUTED),
                    (format!("● {}", c.project), pc(&c.project)),
                    (ended_issue(c), PLAIN),
                    (c.kind.clone().unwrap_or_default(), MUTED),
                    (format!("{glyph} {word}"), ost),
                    (history::duration(c).map(compact_duration).unwrap_or_default(), PLAIN),
                    (pr_short(c), ACCENT),
                ]
            })
            .collect()
    }

    fn draw_child(&mut self, scr: &mut Screen, id: &str) {
        let w = scr.w;
        let Some(child) = self.find(id) else {
            scr.put(1, 2, w, "That Child is no longer in what the read model shows. Esc goes back.", YELLOW);
            return;
        };
        let (word, ost) = outcome(child);
        let mut y = 2;
        scr.line(1, y, w, &vec![
            (format!("● {}", child.project), pc(&child.project).b()),
            (format!("  Child {}", child.child), PLAIN.b()),
            (format!("  {}", issue_text(child.issue.as_deref())), PLAIN.b()),
            (format!("  {}", child.kind.clone().unwrap_or_default()), MUTED),
            (child.phase.as_ref().map_or_else(String::new, |p| format!("  [{p}]")), ACCENT),
        ]);
        y += 1;
        let mut when: Line = vec![("Started ".into(), MUTED), (child.started.as_deref().map(|at| format!("{} {}", day_label(at), hm(at))).unwrap_or("–".into()), PLAIN)];
        if child.ended {
            when.push(("  Ended ".into(), MUTED));
            when.push((child.ended_at.as_deref().map(hm).unwrap_or("–".into()), PLAIN));
            if let Some(d) = history::duration(child) {
                when.push((format!(" ({})", compact_duration(d)), MUTED));
            }
        } else {
            when.push(("  running".into(), GREEN));
        }
        if let Some(slot) = &child.slot {
            when.push((format!("  Slot {slot}"), MUTED));
        }
        scr.line(1, y, w, &when);
        y += 1;
        if child.ended {
            let mut out: Line = vec![("Outcome ".into(), MUTED), (word, ost.b())];
            if let Some(reason) = child.reason.as_deref().filter(|r| Some(*r) != child.outcome.as_deref()) {
                out.push((format!("  reason {reason}"), MUTED));
            }
            if let Some(url) = &child.pr_url {
                out.push(("  ".into(), PLAIN));
                out.push((url.clone(), ACCENT.u()));
            }
            scr.line(1, y, w, &out);
            y += 1;
            if let Some(why) = child.why.as_deref().or(child.note.as_deref()) {
                scr.line(1, y, w, &vec![("Why ".into(), MUTED), (why.to_string(), PLAIN)]);
                y += 1;
            }
        }
        y += 1;
        let srcs = sources(child);
        let src = self.c_src.unwrap_or(usize::MAX).min(srcs.len().saturating_sub(1));
        self.c_src = Some(src);
        let mut x = 1;
        for (i, (name, _)) in srcs.iter().enumerate() {
            let st = if i == src { PLAIN.r().b() } else { MUTED };
            x = scr.put(x, y, w, &format!(" {name} "), st) + 1;
        }
        if srcs.is_empty() {
            scr.put(1, y, w, "This Child names no log.", MUTED);
        }
        if self.c_scroll > 0 {
            scr.put(x + 1, y, w, &format!("↑{} lines · End follows", self.c_scroll.min(99_999)), YELLOW);
        }
        y += 1;
        for cx in 0..w {
            scr.put(cx, y, w, "─", FAINT);
        }
        y += 1;
        if let Some((_, path)) = srcs.get(src) {
            let rows = log_rows(path, w - 2);
            let h = scr.h.saturating_sub(1 + y);
            let mut scroll = self.c_scroll;
            draw_log(scr, 1, y, w - 2, h, &rows, &mut scroll);
            self.c_scroll = scroll;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pieces the variants share

fn section(title: &str) -> Line {
    vec![(title.to_string(), PLAIN.b().u())]
}

fn card_line(card: &Card) -> Line {
    let mut line: Line = vec![
        ("● ".into(), pc(&card.project)),
        (card.project.clone(), pc(&card.project).b()),
        (format!(" {}", issue_text(card.issue.as_deref())), PLAIN),
    ];
    if let Some(kind) = &card.kind {
        line.push((format!(" {kind}"), MUTED));
    }
    if let Some(phase) = card.child.as_ref().and_then(|c| c.phase.as_deref()) {
        line.push((format!(" [{phase}]"), ACCENT));
    }
    if let Some(waiting) = &card.waiting {
        line.push((format!(" {waiting}"), YELLOW));
    }
    line.push((format!("  {}", since(card.started)), MUTED));
    line
}

fn history_line(child: &events::Child) -> Line {
    let (glyph, gst) = tone(child);
    let (word, ost) = outcome(child);
    vec![
        ("  ".into(), PLAIN),
        (child.started.as_deref().map(hm).unwrap_or_else(|| "--:--".into()), MUTED),
        (format!("  {glyph} "), gst),
        (child.project.clone(), pc(&child.project)),
        (format!(" {}", ended_issue(child)), PLAIN),
        (child.kind.as_ref().map_or_else(String::new, |k| format!(" {k}")), MUTED),
        (format!("  {word}"), ost),
        (history::duration(child).map_or_else(String::new, |d| format!("  {}", compact_duration(d))), MUTED),
        (match pr_short(child) { s if s.is_empty() => s, s => format!("  {s}") }, ACCENT),
    ]
}

/// The Pool as a wrapping grid of two-line cells, like the web Ledger's Slots.
fn slot_grid(status: &Status, w: usize) -> Vec<Line> {
    let cells: Vec<(Line, Line)> = status
        .pool
        .slots
        .iter()
        .map(|slot| {
            if slot.state != "busy" {
                return (vec![("▏".into(), FAINT), ("free".into(), FAINT)], vec![("▏".into(), FAINT)]);
            }
            let project = slot.project.clone().unwrap_or_default();
            let st = pc(&project);
            (
                vec![("▌".into(), st), (project, st.b())],
                vec![("▌".into(), st), (ledger::work(status, slot, " · "), MUTED)],
            )
        })
        .collect();
    let cell_w = cells
        .iter()
        .map(|(a, b)| line_width(a).max(line_width(b)))
        .max()
        .unwrap_or(4)
        .clamp(6, 28)
        + 2;
    let per_row = (w / cell_w).max(1);
    let mut lines = Vec::new();
    for row in cells.chunks(per_row) {
        for half in 0..2 {
            let mut line = Line::new();
            for (a, b) in row {
                let part = if half == 0 { a } else { b };
                let used = line_width(part);
                let mut part = part.clone();
                if used > cell_w - 1 {
                    let last = part.pop().unwrap();
                    part.push((pad(&last.0, cell_w - 1 - line_width(&part)), last.1));
                }
                let filler = cell_w.saturating_sub(line_width(&part));
                line.extend(part);
                line.push((" ".repeat(filler), PLAIN));
            }
            lines.push(line);
        }
    }
    lines
}

const EIGHTHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Last 24 hours as stacked bars, a column per half hour, coloured by Project.
fn chart(usage: &Usage, w: usize, height: usize) -> Vec<Line> {
    let gutter = 4;
    let col = (w.saturating_sub(gutter) / usage::BUCKETS).clamp(1, 3);
    let mut lines = Vec::new();
    let summary = match &usage.summary {
        Some(s) => format!(
            "busiest half hour {} · {} · average {} Slots",
            hm_unix(usage.buckets[s.busiest].start),
            usage::format_value(s.total),
            usage::format_value(s.mean)
        ),
        None => "no usage recorded yet".into(),
    };
    lines.push(vec![(summary, MUTED)]);
    let top = usage.pool_size.map_or_else(
        || usage.summary.as_ref().map_or_else(String::new, |s| usage::format_value(s.total)),
        |n| n.to_string(),
    );
    let units = height * 8;
    for row in (0..height).rev() {
        let label = if row == height - 1 { top.clone() } else if row == 0 { "0".into() } else { String::new() };
        let mut line: Line = vec![(format!("{label:>3}▕"), FAINT)];
        for bucket in &usage.buckets {
            let cell = match &bucket.segments {
                None => (if row == 0 { "·" } else { " " }.repeat(col), FAINT),
                Some(segments) => {
                    let mut acc = 0.0;
                    let ends: Vec<(f64, &str)> = segments
                        .iter()
                        .map(|s| {
                            acc += usage.height(s.value) * units as f64;
                            (acc, s.project.as_str())
                        })
                        .collect();
                    let total = acc.round() as usize;
                    let lo = row * 8;
                    if total <= lo {
                        (" ".repeat(col), PLAIN)
                    } else {
                        let mid = (lo + total.min(lo + 8)) as f64 / 2.0;
                        let project = ends.iter().find(|(end, _)| *end >= mid).or(ends.last()).map_or("", |e| e.1);
                        let glyph = EIGHTHS[(total - lo).min(8) - 1];
                        (glyph.to_string().repeat(col), pc(project))
                    }
                }
            };
            line.push(cell);
        }
        lines.push(line);
    }
    let mut axis: Vec<char> = vec![' '; usage::BUCKETS * col + 6];
    for (i, bucket) in usage.buckets.iter().enumerate().step_by(12) {
        for (j, c) in hm_unix(bucket.start).chars().enumerate() {
            axis[i * col + j] = c;
        }
    }
    let now = "now";
    let at = usage::BUCKETS * col - now.len();
    for (j, c) in now.chars().enumerate() {
        axis[at + j] = c;
    }
    lines.push(vec![(" ".repeat(gutter), PLAIN), (axis.into_iter().collect(), FAINT)]);
    let mut legend: Vec<&str> = usage.buckets.iter().flat_map(|b| b.segments.iter().flatten()).map(|s| s.project.as_str()).collect();
    legend.sort();
    legend.dedup();
    let mut line: Line = vec![(" ".repeat(gutter), PLAIN)];
    for project in legend {
        line.push(("■ ".into(), pc(project)));
        line.push((format!("{project}   "), MUTED));
    }
    lines.push(line);
    lines
}

fn sparkline(usage: &Usage) -> String {
    usage
        .buckets
        .iter()
        .map(|b| match b.segments {
            None => ' ',
            Some(_) => {
                let f = usage.height(b.total());
                if f <= 0.0 { '▁' } else { EIGHTHS[((f * 8.0).ceil() as usize).clamp(1, 8) - 1] }
            }
        })
        .collect()
}

/// A full-width table from `y0` to `y1` with the row `sel` highlighted and kept in view.
fn table(scr: &mut Screen, y0: usize, y1: usize, headers: &[&str], rows: &[Line], sel: usize) {
    let w = scr.w;
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| text_width(h)).collect();
    for row in rows {
        for (i, (text, _)) in row.iter().enumerate().take(cols) {
            widths[i] = widths[i].max(text_width(text).min(40));
        }
    }
    let draw_row = |scr: &mut Screen, y: usize, cells: &Line, bg: Option<u8>| {
        if let Some(bg) = bg {
            scr.fill(0, w, y, PLAIN.on(bg));
        }
        let mut x = 1;
        for (i, (text, st)) in cells.iter().enumerate().take(cols) {
            let st = bg.map_or(*st, |bg| st.on(bg));
            let max = if i + 1 == cols { w } else { (x + widths[i]).min(w) };
            scr.put(x, y, max, text, st);
            x += widths[i] + 2;
            if x >= w {
                break;
            }
        }
    };
    let header: Line = headers.iter().map(|h| (h.to_string(), MUTED.b())).collect();
    draw_row(scr, y0, &header, None);
    let body = y1.saturating_sub(y0 + 1);
    if rows.is_empty() {
        scr.put(1, y0 + 1, w, "Nothing to show.", MUTED);
        return;
    }
    let top = sel.saturating_sub(body.saturating_sub(1));
    for (i, row) in rows.iter().enumerate().skip(top).take(body) {
        draw_row(scr, y0 + 1 + i - top, row, (i == sel).then_some(SELECTED_BG));
    }
    if rows.len() > body {
        let pos = format!(" {}/{} ", sel + 1, rows.len());
        scr.put(w.saturating_sub(text_width(&pos) + 1), y0, w, &pos, FAINT);
    }
}
