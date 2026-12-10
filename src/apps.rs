//! Built-in apps: Terminal (shell + user programs), Notes (an editor for
//! RAM-disk files), System monitor. They draw into their window's buffer and react to keys;
//! the window manager owns everything else.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use crate::desktop::{month_name, weekday, APPS};
use crate::font::UI;
use crate::gfx::{self, Canvas, Rect, WHITE};
use crate::keymap::{Key, KeyEvent};
use crate::task::{self, State};
use crate::{arch, fs, mem, programs, rtc, wm};

pub enum Action {
    None,
    Redraw,
    Open(usize),
    /// Open Notes on this RAM-disk file.
    Edit(String),
    Close,
}

pub enum App {
    Terminal(Terminal),
    Notes(Notes),
    Monitor(Monitor),
    /// A window owned by a user program (see `task::Gfx`).
    User(UserWindow),
}

impl App {
    pub fn new(index: usize, window: usize) -> Self {
        match index {
            1 => App::Notes(Notes::open("notes.txt")),
            2 => App::Monitor(Monitor::new()),
            _ => App::Terminal(Terminal::new(window)),
        }
    }

    pub fn title(&self) -> &str {
        match self {
            App::Terminal(t) => t.title(),
            App::Notes(n) => &n.title,
            App::Monitor(_) => APPS[2],
            App::User(u) => &u.title,
        }
    }

    pub fn size(&self) -> (i32, i32) {
        match self {
            App::Terminal(_) => (760, 460),
            App::Notes(_) => (560, 420),
            App::Monitor(_) => (520, 380),
            App::User(u) => (u.w as i32, u.h as i32 + crate::wm::TITLE_H),
        }
    }

    pub fn draw(&mut self, c: &mut Canvas, area: Rect, focused: bool) {
        match self {
            App::Terminal(t) => t.draw(c, area, focused),
            App::Notes(n) => n.draw(c, area, focused),
            App::Monitor(m) => m.draw(c, area),
            App::User(u) => u.draw(c, area),
        }
    }

    pub fn key(&mut self, ev: KeyEvent) -> Action {
        match self {
            App::Terminal(t) => t.key(ev),
            App::Notes(n) => n.key(ev),
            App::Monitor(_) => Action::None,
            App::User(u) => u.key(ev),
        }
    }

    /// Mouse wheel; positive scrolls down (towards newer text).
    pub fn wheel(&mut self, clicks: i32) -> Action {
        match self {
            App::Terminal(t) => {
                t.scroll = (t.scroll as i32 - clicks * 3).max(0) as usize;
                Action::Redraw
            }
            App::Notes(n) => n.wheel(clicks),
            App::Monitor(_) | App::User(_) => Action::None,
        }
    }

    /// Click in the content area (coordinates relative to its top-left).
    pub fn click(&mut self, x: i32, y: i32) -> Action {
        match self {
            App::Notes(n) => n.click(x, y),
            App::User(u) => u.pointer(POINTER_DOWN, x, y),
            _ => Action::None,
        }
    }

    /// Motion with the button held after a click in this window, and the release.
    pub fn pointer(&mut self, kind: u8, x: i32, y: i32) {
        if let App::User(u) = self {
            u.pointer(kind, x, y);
        }
    }

    /// Program output; a `notice` (why it ended) skips pipes and redirection.
    pub fn output(&mut self, bytes: &[u8], notice: bool) {
        if let App::Terminal(t) = self {
            if notice {
                t.fresh_line();
                t.write(bytes);
            } else {
                t.output(bytes);
            }
        }
    }

    pub fn exited(&mut self, pid: u64, code: i64) {
        if let App::Terminal(t) = self {
            t.exited(pid, code);
        }
    }

    /// Called once a second; true if the window should redraw.
    pub fn tick(&mut self) -> bool {
        match self {
            App::Monitor(m) => {
                m.sample();
                true
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------- text layout

const PAD: i32 = 16;
const LEADING: i32 = UI.height as i32 + 5;
/// Tab stops every TAB px (Inter is proportional, so tabs align by pixels).
const TAB: i32 = 100;

fn glyph_w(c: u8) -> i32 {
    UI.glyph(c).map_or(0, |(_, w)| w as i32)
}

/// Splits `line` into visual rows no wider than `max` px; returns byte ranges
/// (contiguous: a row ends after a space). Breaks inside a word only when the
/// word alone is wider than a row.
fn wrap(line: &[u8], max: i32) -> Vec<(usize, usize)> {
    let advance = |x: i32, c: u8| x + if c == b'\t' { TAB - x % TAB } else { glyph_w(c) };
    let mut rows = Vec::new();
    let (mut start, mut x) = (0, 0);
    // Where the row may break: just after the latest space in it.
    let mut brk = 0;
    for (i, &c) in line.iter().enumerate() {
        let next = advance(x, c);
        if next > max && i > start {
            let cut = if brk > start { brk } else { i };
            rows.push((start, cut));
            start = cut;
            x = advance(measure(&line[start..i]), c);
            if x > max && i > start {
                // The carried word plus this glyph still don't fit.
                rows.push((start, i));
                start = i;
                x = advance(0, c);
            }
        } else {
            x = next;
        }
        if c == b' ' || c == b'\t' {
            brk = i + 1;
        }
    }
    rows.push((start, line.len()));
    rows
}

/// Draws one row with tab stops; returns the x after the last glyph.
fn draw_row(c: &mut Canvas, x0: i32, y: i32, row: &[u8], alpha: u32) -> i32 {
    let mut x = 0;
    for &ch in row {
        if ch == b'\t' {
            x += TAB - x % TAB;
            continue;
        }
        gfx::text(c, &UI, x0 + x, y, &[ch], WHITE, alpha, 0);
        x += glyph_w(ch);
    }
    x0 + x
}

/// Visual rows that fit in `area`.
fn rows_fit(area: Rect) -> usize {
    ((area.h - 2 * PAD) / LEADING).max(1) as usize
}

/// Draws `lines` bottom-aligned in `area`: the newest text stays visible,
/// older text scrolls off the top. `*scroll` hides that many of the newest
/// rows (scrollback); it is clamped to what exists. Returns where the last
/// drawn row ended.
fn draw_lines(c: &mut Canvas, area: Rect, lines: &[&[u8]], scroll: &mut usize) -> (i32, i32) {
    let max_w = area.w - 2 * PAD;
    let fit = rows_fit(area);
    // Collect visual rows from the end until the area (plus scrollback) is full.
    let mut rows: Vec<&[u8]> = Vec::new();
    for line in lines.iter().rev() {
        let wrapped = wrap(line, max_w);
        for &(s, e) in wrapped.iter().rev() {
            rows.push(&line[s..e]);
        }
        if rows.len() >= fit + *scroll {
            break;
        }
    }
    *scroll = (*scroll).min(rows.len().saturating_sub(fit));
    let mut rows: Vec<&[u8]> = rows.into_iter().skip(*scroll).take(fit).collect();
    rows.reverse();
    let mut end = (area.x + PAD, area.y + PAD);
    for (i, row) in rows.iter().enumerate() {
        let y = area.y + PAD + i as i32 * LEADING;
        end = (draw_row(c, area.x + PAD, y, row, 225), y);
    }
    end
}

fn caret(c: &mut Canvas, (x, y): (i32, i32)) {
    gfx::fill(c, gfx::RRect::new(Rect::new(x + 1, y + 1, 2, UI.height as i32 - 1), 1), WHITE, WHITE, 200);
}

// ---------------------------------------------------------------- terminal

const PROMPT: &str = "bar $ ";
const SCROLLBACK: usize = 400;
const MAX_LINE: usize = 4096;
/// Shell commands, for Tab completion.
const COMMANDS: [&str; 19] = [
    "help", "clear", "echo", "ls", "cat", "rm", "notes", "edit", "date", "uptime", "mem", "ps", "programs", "kill",
    "open", "exit", "reboot", "shutdown", "run",
];
/// Shell commands that only print, so they can feed a pipe or a file.
const PRINTERS: [&str; 9] = ["echo", "cat", "ls", "ps", "mem", "date", "uptime", "help", "programs"];

pub struct Terminal {
    window: usize,
    /// Logical lines; the last one is still being written to.
    lines: Vec<String>,
    input: String,
    /// The running program (the last one of a pipeline), while one runs.
    foreground: Option<(u64, &'static str)>,
    /// Who gets typed keys: the first program of the pipeline.
    stdin_pid: u64,
    /// The line being typed for the program (echoed; sent on Enter).
    pending: String,
    /// `PROGRAM > FILE` (or `>>`, true = append): output collected for FILE.
    redirect: Option<(String, bool)>,
    captured: Vec<u8>,
    /// Programs started with `&`: they run on while the shell takes commands.
    jobs: Vec<u64>,
    title: String,
    /// Earlier commands, oldest first; `recall` indexes it while browsing.
    history: Vec<String>,
    recall: Option<usize>,
    /// Rows scrolled back with PageUp (0 = following the newest output).
    scroll: usize,
    /// Rows in one page, from the last draw.
    page: usize,
}

impl Terminal {
    fn new(window: usize) -> Self {
        let mut t = Self {
            window,
            lines: Vec::new(),
            input: String::new(),
            foreground: None,
            stdin_pid: 0,
            pending: String::new(),
            redirect: None,
            captured: Vec::new(),
            jobs: Vec::new(),
            title: String::new(),
            history: Vec::new(),
            recall: None,
            scroll: 0,
            page: 10,
        };
        t.lines.push(String::new());
        t.print("BarOS terminal. Type help for commands, or a program name to run it.\n");
        t.set_title();
        t
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn set_title(&mut self) {
        self.title.clear();
        match self.foreground {
            Some((pid, name)) => {
                let _ = write!(self.title, "Terminal: {name} (pid {pid})");
            }
            None => self.title.push_str(APPS[0]),
        }
    }

    fn print(&mut self, s: &str) {
        self.write(s.as_bytes());
    }

    /// Appends program or shell output ('\n' new line, 8 erases a character).
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            let line = self.lines.last_mut().expect("never empty");
            match b {
                b'\n' => self.lines.push(String::new()),
                8 => {
                    line.pop();
                }
                b'\t' | 0x20..=0x7e => {
                    // Hard-wrap very long lines so one never grows without bound.
                    if line.len() >= MAX_LINE {
                        self.lines.push(String::new());
                    }
                    self.lines.last_mut().expect("never empty").push(b as char);
                }
                _ => {}
            }
        }
        if self.lines.len() > SCROLLBACK {
            self.lines.drain(..self.lines.len() - SCROLLBACK);
        }
    }

    fn fresh_line(&mut self) {
        if !self.lines.last().is_some_and(String::is_empty) {
            self.lines.push(String::new());
        }
    }

    /// A program ended. Only the foreground one (the last of a pipeline) is
    /// reported: earlier stages exiting must not cut into its output.
    fn exited(&mut self, pid: u64, code: i64) {
        if let Some(i) = self.jobs.iter().position(|&p| p == pid) {
            self.jobs.remove(i);
            self.fresh_line();
            let s = match code {
                0 => alloc::format!("[pid {pid} done]\n"),
                _ => alloc::format!("[pid {pid} ended with code {code}]\n"),
            };
            self.print(&s);
            return;
        }
        if !self.foreground.is_some_and(|(p, _)| p == pid) {
            return;
        }
        self.foreground = None;
        self.pending.clear();
        self.set_title();
        if let Some((name, append)) = self.redirect.take() {
            let data = core::mem::take(&mut self.captured);
            if let Err(e) = fs::write(&name, &data, append) {
                self.fresh_line();
                self.print(&alloc::format!("{name}: {e}\n"));
            }
        }
        self.fresh_line();
        // Faults and kills already printed why; report plain exit codes only.
        if (1..128).contains(&code) {
            let mut s = String::new();
            let _ = writeln!(s, "[pid {pid} exited with code {code}]");
            self.print(&s);
        }
    }

    fn draw(&mut self, c: &mut Canvas, area: Rect, focused: bool) {
        let prompt_line;
        let mut lines: Vec<&[u8]> = self.lines.iter().map(|l| l.as_bytes()).collect();
        if self.foreground.is_none() {
            prompt_line = alloc::format!("{}{PROMPT}{}", self.lines.last().map_or("", |l| l.as_str()), self.input);
            *lines.last_mut().expect("never empty") = prompt_line.as_bytes();
        }
        self.page = rows_fit(area).saturating_sub(1).max(1);
        let end = draw_lines(c, area, &lines, &mut self.scroll);
        if focused && self.scroll == 0 {
            caret(c, end);
        }
        if self.scroll > 0 {
            let hint = b"scrolled back: PageDown returns";
            let x = area.x + area.w - PAD - gfx::text_width(&UI, hint, 0);
            gfx::text(c, &UI, x, area.y + 6, hint, WHITE, 120, 0);
        }
    }

    fn key(&mut self, ev: KeyEvent) -> Action {
        match ev.key {
            Key::PageUp => {
                self.scroll += self.page;
                return Action::Redraw;
            }
            Key::PageDown => {
                self.scroll = self.scroll.saturating_sub(self.page);
                return Action::Redraw;
            }
            _ => self.scroll = 0,
        }
        if let Some((last, _)) = self.foreground {
            let pid = self.stdin_pid;
            match ev.key {
                Key::Char(b'c') if ev.ctrl => {
                    self.pending.clear();
                    for p in task::pids_owned_by(self.window) {
                        if !self.jobs.contains(&p) {
                            task::kill(p, if p == last { "^C\n" } else { "" });
                        }
                    }
                }
                // Ctrl+D sends the line so far, or on an empty line ends the input.
                Key::Char(b'd') if ev.ctrl => match self.pending.is_empty() {
                    true => task::send_eof(pid),
                    false => task::send_input(pid, core::mem::take(&mut self.pending).as_bytes()),
                },
                Key::Char(ch) if !ev.ctrl && self.pending.len() < MAX_LINE => {
                    self.pending.push(ch as char);
                    self.write(&[ch]);
                }
                Key::Tab if self.pending.len() < MAX_LINE => {
                    self.pending.push('\t');
                    self.write(b"\t");
                }
                Key::Backspace if self.pending.pop().is_some() => self.write(&[8]),
                Key::Enter => {
                    self.pending.push('\n');
                    self.write(b"\n");
                    task::send_input(pid, core::mem::take(&mut self.pending).as_bytes());
                }
                _ => return Action::None,
            }
            return Action::Redraw; // also drops the scrollback hint
        }
        match ev.key {
            Key::Char(b'c') if ev.ctrl => {
                let line = alloc::format!("{PROMPT}{}^C\n", self.input);
                self.input.clear();
                self.print(&line);
            }
            Key::Char(b'l') if ev.ctrl => {
                self.lines.clear();
                self.lines.push(String::new());
            }
            Key::Char(ch) if !ev.ctrl && self.input.len() < 200 => self.input.push(ch as char),
            Key::Backspace => {
                self.input.pop();
            }
            Key::Tab => self.complete(),
            Key::Up | Key::Down => {
                let n = self.history.len();
                self.recall = match (ev.key, self.recall) {
                    (Key::Up, None) if n > 0 => Some(n - 1),
                    (Key::Up, Some(i)) => Some(i.saturating_sub(1)),
                    (Key::Down, Some(i)) if i + 1 < n => Some(i + 1),
                    _ => None,
                };
                self.input = self.recall.map_or_else(String::new, |i| self.history[i].clone());
            }
            Key::Enter => {
                let cmd = core::mem::take(&mut self.input);
                self.recall = None;
                if !cmd.trim().is_empty() && self.history.last() != Some(&cmd) {
                    self.history.push(cmd.clone());
                    if self.history.len() > 50 {
                        self.history.remove(0);
                    }
                }
                let echo = alloc::format!("{PROMPT}{cmd}\n");
                self.print(&echo);
                return self.run(cmd.trim());
            }
            _ => return Action::None,
        }
        Action::Redraw
    }

    /// Runs a command line: `> FILE` / `>> FILE` redirection, pipes, then
    /// the command itself.
    fn run(&mut self, line: &str) -> Action {
        if let Some(cmd) = line.strip_suffix('&') {
            return self.run_background(cmd.trim());
        }
        let Some((cmd, target)) = line.split_once('>') else {
            if line.contains('|') {
                let mut out = String::new();
                self.start_pipeline(line, &mut out);
                self.print(&out);
                return Action::Redraw;
            }
            return self.run_command(line);
        };
        let (append, name) = match target.strip_prefix('>') {
            Some(rest) => (true, rest.trim()),
            None => (false, target.trim()),
        };
        let cmd = cmd.trim();
        let cmd = cmd.strip_prefix("run ").unwrap_or(cmd).trim();
        let first = cmd.split(' ').next().unwrap_or("");
        if !fs::valid_name(name) {
            self.print("usage: COMMAND > FILE (names: letters, digits, . _ -)\n");
            return Action::Redraw;
        }
        let mut out = String::new();
        if programs::find(first).is_none() && !cmd.contains('|') {
            if !PRINTERS.contains(&first) {
                self.print(&alloc::format!("{first}: its output can't go to a file\n"));
                return Action::Redraw;
            }
            let text = self.capture(cmd);
            if let Err(e) = fs::write(name, &text, append) {
                let _ = writeln!(out, "{name}: {e}");
            }
        } else {
            if cmd.contains('|') {
                self.start_pipeline(cmd, &mut out);
            } else {
                let (n, a) = cmd.split_once(' ').map_or((cmd, ""), |(n, a)| (n, a.trim()));
                self.start(n, a, &mut out);
            }
            if self.foreground.is_some() {
                self.redirect = Some((String::from(name), append));
                self.captured.clear();
            }
        }
        self.print(&out);
        Action::Redraw
    }

    /// Tab: completes the word being typed: a command or program name at the
    /// start of a command, else a file name. Several matches are listed.
    fn complete(&mut self) {
        let start = self.input.rfind([' ', '|', '>']).map_or(0, |i| i + 1);
        let word = &self.input[start..];
        let before = self.input[..start].trim_end();
        let command = before.is_empty() || before.ends_with('|') || before == "run";
        let mut names: Vec<String> = if command {
            COMMANDS.iter().map(|c| String::from(*c)).chain(programs::PROGRAMS.iter().map(|p| String::from(p.name))).collect()
        } else {
            fs::list().into_iter().map(|(name, _)| name).collect()
        };
        names.retain(|n| n.starts_with(word));
        names.sort();
        names.dedup();
        let Some(first) = names.first() else { return };
        // Longest prefix all matches share.
        let common = names.iter().fold(first.len(), |n, s| first.bytes().zip(s.bytes()).take(n).take_while(|(a, b)| a == b).count());
        if self.input.len() + first.len() + 1 > 200 {
            return;
        }
        if names.len() == 1 {
            let done = alloc::format!("{} ", &first[word.len()..]);
            self.input.push_str(&done);
        } else if common > word.len() {
            let more = String::from(&first[word.len()..common]);
            self.input.push_str(&more);
        } else {
            let list = alloc::format!("{PROMPT}{}\n{}\n", self.input, names.join("  "));
            self.print(&list);
        }
    }

    /// `CMD &`: starts a program or pipeline and returns to the prompt.
    fn run_background(&mut self, cmd: &str) -> Action {
        if cmd.contains('>') {
            self.print("a background job can't write to a file (drop the & or the >)\n");
            return Action::Redraw;
        }
        let action = self.run(cmd);
        if self.foreground.take().is_some() {
            // Typed lines go to the shell now: a job that reads gets end of input.
            task::send_eof(self.stdin_pid);
            let new: Vec<u64> = task::pids_owned_by(self.window).into_iter().filter(|p| !self.jobs.contains(p)).collect();
            let s = alloc::format!("[pid {}]\n", new.iter().map(|p| alloc::format!("{p}")).collect::<Vec<_>>().join(" "));
            self.jobs.extend(new);
            self.set_title();
            self.print(&s);
        }
        action
    }

    /// Runs a shell command with its output returned instead of shown.
    /// `cat FILE` passes the file's bytes through unchanged (no added newline).
    fn capture(&mut self, cmd: &str) -> Vec<u8> {
        if let Some(name) = cmd.strip_prefix("cat ")
            && let Some(data) = fs::read(name.trim())
        {
            return data;
        }
        self.command(cmd).0.into_bytes()
    }

    /// Program output: shown, or collected for a `> FILE` redirection.
    fn output(&mut self, bytes: &[u8]) {
        if self.redirect.is_some() {
            let room = fs::MAX_FILE.saturating_sub(self.captured.len());
            self.captured.extend_from_slice(&bytes[..bytes.len().min(room)]);
        } else {
            self.write(bytes);
        }
    }

    fn run_command(&mut self, line: &str) -> Action {
        let (out, action) = self.command(line);
        self.print(&out);
        action
    }

    /// Runs one shell command; returns its output text (not yet shown).
    fn command(&mut self, line: &str) -> (String, Action) {
        let (cmd, arg) = line.split_once(' ').map_or((line, ""), |(c, a)| (c, a.trim()));
        let mut out = String::new();
        let mut action = Action::Redraw;
        match cmd {
            "" => {}
            "help" => out.push_str(
                "help\tthis list (Up/Down recall commands, Tab completes, PageUp or wheel scrolls)\nclear\tclear the screen (Ctrl+L)\necho TEXT\tprint TEXT\nCMD > FILE\tsave the output in FILE (>> appends), e.g. ps > ps.txt\n\
                 date\tdate and time\nuptime\ttime since boot\nmem\tmemory use\nps\tprocesses\n\
                 programs\tprograms you can run\nrun NAME\tstart a program (or just type NAME ARGS)\nA | B\tpipe A's output into program B, e.g. ps | wc (Ctrl+D ends typed input)\nNAME &\trun a program in the background, e.g. life &\n\
                 kill PID\tstop a process (Ctrl+C stops the one running here)\n\
                 open APP\topen terminal, notes or monitor (also F1-F3)\n\
                 ls\tfiles on the RAM disk\ncat FILE\tprint a file\nrm FILE\tdelete a file\n\
                 notes FILE\tedit a file in Notes\n\
                 reboot, shutdown\n",
            ),
            "clear" => {
                self.lines.clear();
                self.lines.push(String::new());
            }
            "echo" => {
                let _ = writeln!(out, "{arg}");
            }
            "ls" => {
                let files = fs::list();
                if files.is_empty() {
                    out.push_str("The RAM disk is empty.\n");
                }
                for (name, size) in files {
                    let _ = writeln!(out, "{name}\t{size} bytes");
                }
            }
            "cat" => match fs::read(arg) {
                Some(data) => {
                    out.push_str(&String::from_utf8_lossy(&data));
                    if !data.ends_with(b"\n") && !data.is_empty() {
                        out.push('\n');
                    }
                }
                None => {
                    let _ = writeln!(out, "cat: no file '{arg}'. Try ls.");
                }
            },
            "rm" => {
                if !fs::remove(arg) {
                    let _ = writeln!(out, "rm: no file '{arg}'");
                }
            }
            "notes" | "edit" => {
                let name = if arg.is_empty() { "notes.txt" } else { arg };
                if fs::valid_name(name) {
                    action = Action::Edit(String::from(name));
                } else {
                    out.push_str("notes: file names use 1-32 letters, digits, '.', '_' or '-'\n");
                }
            }
            "date" => match rtc::now() {
                Some(t) => {
                    let c = t.clock;
                    let _ = writeln!(
                        out,
                        "{}, {} {} {}, {:02}:{:02}:{:02}",
                        weekday(c.year, c.month, c.day),
                        c.day,
                        month_name(c.month),
                        c.year,
                        c.hour,
                        c.minute,
                        t.second
                    );
                }
                None => out.push_str("The real-time clock did not answer.\n"),
            },
            "uptime" => {
                let s = task::uptime_ms() / 1000;
                let _ = writeln!(out, "up {} h {} min {} s", s / 3600, s / 60 % 60, s % 60);
            }
            "mem" => {
                let (free, total) = mem::heap_usage();
                let (used, frames) = mem::frame_usage();
                let _ = writeln!(out, "kernel heap\t{} of {} MiB free", free >> 20, total >> 20);
                let _ = writeln!(out, "page frames\t{} KiB of {} MiB in use", used * 4, frames / 256);
            }
            "ps" => {
                out.push_str("PID\tSTATE\tCPU s\tMEMORY\tNAME\n");
                for t in task::list() {
                    let _ = writeln!(
                        out,
                        "{}\t{}\t{}\t{} KiB\t{}",
                        t.pid,
                        state_name(t.state),
                        t.cpu_ticks * arch::MS_PER_TICK / 1000,
                        t.memory / 1024,
                        t.name
                    );
                }
            }
            "programs" => {
                for p in &programs::PROGRAMS {
                    let _ = writeln!(out, "{}\t{}", p.name, p.about);
                }
            }
            "kill" => match arg.parse::<u64>() {
                Ok(0) => out.push_str("kill: pid 0 is the kernel.\n"),
                Ok(pid) if task::kill(pid, "Killed\n") => {}
                Ok(pid) => {
                    let _ = writeln!(out, "kill: no process {pid}");
                }
                Err(_) => out.push_str("usage: kill PID\n"),
            },
            "open" => match wm::app_index(arg) {
                Some(i) => action = Action::Open(i),
                None => out.push_str("usage: open terminal|notes|monitor\n"),
            },
            "exit" => action = Action::Close,
            "reboot" => arch::reboot(),
            "shutdown" => crate::acpi::power_off(),
            "run" => {
                let (name, args) = arg.split_once(' ').map_or((arg, ""), |(n, a)| (n, a.trim()));
                self.start(name, args, &mut out);
            }
            name => self.start(name, arg, &mut out),
        }
        (out, action)
    }

    /// `a ARGS | b ARGS | ...`. The first stage may be a shell command that
    /// only prints (`ps | wc`): its text becomes the first program's input.
    fn start_pipeline(&mut self, line: &str, out: &mut String) {
        let (first, rest) = line.split_once('|').expect("caller checked");
        let first = first.trim();
        let first_name = first.split(' ').next().unwrap_or("");
        let mut feed = None;
        let mut parts = line;
        if programs::find(first_name).is_none() && PRINTERS.contains(&first_name) {
            feed = Some(self.capture(first));
            parts = rest;
        }
        let mut stages = Vec::new();
        for part in parts.split('|') {
            let part = part.trim();
            let part = part.strip_prefix("run ").unwrap_or(part).trim();
            let (name, args) = part.split_once(' ').map_or((part, ""), |(n, a)| (n, a.trim()));
            match programs::find(name) {
                Some(p) => stages.push((p, args)),
                None if name.is_empty() => return out.push_str("usage: PROGRAM ARGS | PROGRAM ARGS\n"),
                None => {
                    let _ = writeln!(out, "{name}: not a program (only programs can be piped; type programs)");
                    return;
                }
            }
        }
        // Start readers first, so each writer can be connected before it runs.
        let mut pids: Vec<u64> = Vec::new();
        for (p, args) in stages.iter().rev() {
            match task::spawn(p.name, p.elf, self.window, args) {
                Ok(pid) => {
                    if let Some(&reader) = pids.last() {
                        task::pipe(pid, reader);
                    }
                    pids.push(pid);
                }
                Err(e) => {
                    let _ = writeln!(out, "{}: cannot start: {e}", p.name);
                    for &pid in &pids {
                        task::kill(pid, "");
                    }
                    return;
                }
            }
        }
        self.foreground = Some((pids[0], stages[stages.len() - 1].0.name));
        self.stdin_pid = pids[pids.len() - 1];
        if let Some(text) = feed {
            task::send_text(self.stdin_pid, &text);
            task::send_eof(self.stdin_pid);
        }
        self.set_title();
    }

    fn start(&mut self, name: &str, args: &str, out: &mut String) {
        let Some(p) = programs::find(name) else {
            let _ = writeln!(out, "{name}: command not found. Type help, or programs.");
            return;
        };
        match task::spawn(p.name, p.elf, self.window, args) {
            Ok(pid) => {
                self.foreground = Some((pid, p.name));
                self.stdin_pid = pid;
                self.set_title();
            }
            Err(e) => {
                let _ = writeln!(out, "{}: cannot start: {e}", p.name);
            }
        }
    }
}

fn state_name(s: State) -> &'static str {
    match s {
        State::Ready => "running",
        State::Sleeping { .. } => "sleeping",
        State::Exited(_) => "exited",
    }
}

// ---------------------------------------------------------------- notes

/// A small text editor over one RAM-disk file. ASCII only, so byte
/// offsets are character offsets.
pub struct Notes {
    text: Vec<u8>,
    caret: usize,
    /// First visual row shown (scrolls to keep the caret visible).
    top: usize,
    /// Keep the caret in view; false after the wheel scrolled away from it.
    follow: bool,
    /// Visual rows (byte ranges of `text`) from the last draw, for clicks.
    rows: Vec<(usize, usize)>,
    file: String,
    edited: bool,
    title: String,
}

impl Notes {
    pub fn open(file: &str) -> Self {
        let text = fs::read(file).unwrap_or_default();
        let mut n = Self {
            caret: text.len(),
            text,
            top: 0,
            follow: true,
            rows: Vec::new(),
            file: String::from(file),
            edited: false,
            title: String::new(),
        };
        n.set_title();
        n
    }

    fn set_title(&mut self) {
        self.title = alloc::format!("Notes: {}{}", self.file, if self.edited { " (edited, Ctrl+S saves)" } else { "" });
    }

    fn line_start(&self, at: usize) -> usize {
        self.text[..at].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, at: usize) -> usize {
        self.text[at..].iter().position(|&b| b == b'\n').map_or(self.text.len(), |i| at + i)
    }

    /// Click at (`x`, `y`) in the content area: moves the caret there.
    fn click(&mut self, x: i32, y: i32) -> Action {
        let Some(last) = self.rows.len().checked_sub(1) else { return Action::None };
        let row = (self.top + ((y - PAD).max(0) / LEADING) as usize).min(last);
        // Rows are from the last draw; keys since then may have shortened the text.
        let e = self.rows[row].1.min(self.text.len());
        let s = self.rows[row].0.min(e);
        let tx = x - PAD;
        let mut k = s;
        while k < e && tx >= (measure(&self.text[s..k]) + measure(&self.text[s..k + 1])) / 2 {
            k += 1;
        }
        self.caret = k;
        self.follow = true;
        Action::Redraw
    }

    fn wheel(&mut self, clicks: i32) -> Action {
        let last = self.rows.len().saturating_sub(1);
        self.top = (self.top as i32 + clicks * 3).clamp(0, last as i32) as usize;
        self.follow = false;
        Action::Redraw
    }

    fn key(&mut self, ev: KeyEvent) -> Action {
        self.follow = true;
        let before = (self.text.len(), self.caret);
        let mut changed = false;
        match ev.key {
            Key::Char(b's') if ev.ctrl => {
                return match fs::write(&self.file, &self.text, false) {
                    Ok(()) => {
                        self.edited = false;
                        self.set_title();
                        Action::Redraw
                    }
                    Err(_) => Action::None,
                };
            }
            Key::Char(ch) if !ev.ctrl => changed = self.insert(ch),
            Key::Enter => changed = self.insert(b'\n'),
            Key::Tab => changed = self.insert(b'\t'),
            Key::Backspace if self.caret > 0 => {
                self.caret -= 1;
                self.text.remove(self.caret);
                changed = true;
            }
            Key::Delete if self.caret < self.text.len() => {
                self.text.remove(self.caret);
                changed = true;
            }
            Key::Left => self.caret = self.caret.saturating_sub(1),
            Key::Right => self.caret = (self.caret + 1).min(self.text.len()),
            Key::Home => self.caret = self.line_start(self.caret),
            Key::End => self.caret = self.line_end(self.caret),
            Key::Up | Key::Down => {
                let start = self.line_start(self.caret);
                let column = self.caret - start;
                let target = if ev.key == Key::Up {
                    if start == 0 {
                        return Action::None;
                    }
                    self.line_start(start - 1)
                } else {
                    let end = self.line_end(self.caret);
                    if end == self.text.len() {
                        return Action::None;
                    }
                    end + 1
                };
                self.caret = (target + column).min(self.line_end(target));
            }
            _ => return Action::None,
        }
        if changed && !self.edited {
            self.edited = true;
            self.set_title();
        }
        if before == (self.text.len(), self.caret) && !changed { Action::None } else { Action::Redraw }
    }

    fn insert(&mut self, ch: u8) -> bool {
        if self.text.len() >= fs::MAX_FILE {
            return false;
        }
        self.text.insert(self.caret, ch);
        self.caret += 1;
        true
    }

    fn draw(&mut self, c: &mut Canvas, area: Rect, focused: bool) {
        let max_w = area.w - 2 * PAD;
        // Visual rows as byte ranges of `text`.
        let mut rows: Vec<(usize, usize)> = Vec::new();
        let mut start = 0;
        for line in self.text.split(|&b| b == b'\n') {
            for (s, e) in wrap(line, max_w) {
                rows.push((start + s, start + e));
            }
            start += line.len() + 1;
        }
        let caret_row = rows.iter().rposition(|&(s, _)| s <= self.caret).unwrap_or(0);
        let fit = rows_fit(area);
        if self.follow {
            // Scroll just enough to show the caret's row.
            self.top = self.top.min(caret_row).max((caret_row + 1).saturating_sub(fit));
        }
        self.top = self.top.min(rows.len().saturating_sub(1));
        for (i, &(s, e)) in rows.iter().enumerate().skip(self.top).take(fit) {
            let y = area.y + PAD + (i - self.top) as i32 * LEADING;
            draw_row(c, area.x + PAD, y, &self.text[s..e], 225);
            if focused && i == caret_row {
                let x = area.x + PAD + measure(&self.text[s..self.caret.min(e)]);
                caret(c, (x, y));
            }
        }
        self.rows = rows;
    }
}

/// Width `draw_row` would give `row`.
fn measure(row: &[u8]) -> i32 {
    row.iter().fold(0, |x, &ch| if ch == b'\t' { x + TAB - x % TAB } else { x + glyph_w(ch) })
}

// ---------------------------------------------------------------- user windows

/// Pointer events for user windows: this byte, then x and y as u16
/// little-endian, relative to the window's content (clamped into it).
pub const POINTER_DOWN: u8 = 0x90;
pub const POINTER_MOVE: u8 = 0x91;
pub const POINTER_UP: u8 = 0x92;

/// Shows a user program's frames and sends it the keys typed into it:
/// ASCII as is ('\n' Enter, 8 Backspace, 27 Escape), arrows as 0x80-0x83
/// (up, down, left, right), and pointer events (POINTER_*).
pub struct UserWindow {
    pub pid: u64,
    w: usize,
    h: usize,
    title: String,
    pub pixels: Vec<u32>,
}

impl UserWindow {
    pub fn new(pid: u64, w: usize, h: usize, title: &str) -> Self {
        Self { pid, w, h, title: String::from(title), pixels: alloc::vec![0; w * h] }
    }

    fn draw(&self, c: &mut Canvas, area: Rect) {
        let w = self.w.min(area.w.max(0) as usize).min(c.w.saturating_sub(area.x as usize));
        let h = self.h.min(area.h.max(0) as usize).min(c.h.saturating_sub(area.y as usize));
        for y in 0..h {
            let d = (area.y as usize + y) * c.w + area.x as usize;
            c.px[d..d + w].copy_from_slice(&self.pixels[y * self.w..y * self.w + w]);
        }
    }

    fn key(&self, ev: KeyEvent) -> Action {
        let b = match ev.key {
            Key::Char(ch) if !ev.ctrl => ch,
            Key::Char(ch) if ch.is_ascii_lowercase() => ch - b'a' + 1, // Ctrl+letter
            Key::Enter => b'\n',
            Key::Backspace => 8,
            Key::Tab => b'\t',
            Key::Escape => 27,
            Key::Up => 0x80,
            Key::Down => 0x81,
            Key::Left => 0x82,
            Key::Right => 0x83,
            _ => return Action::None,
        };
        task::send_event(self.pid, &[b]);
        Action::None
    }

    fn pointer(&self, kind: u8, x: i32, y: i32) -> Action {
        let x = x.clamp(0, self.w as i32 - 1) as u16;
        let y = y.clamp(0, self.h as i32 - 1) as u16;
        let [x0, x1] = x.to_le_bytes();
        let [y0, y1] = y.to_le_bytes();
        task::send_event(self.pid, &[kind, x0, x1, y0, y1]);
        Action::None
    }
}

// ---------------------------------------------------------------- monitor

pub struct Monitor {
    /// (pid, cpu ticks) at the previous sample, and the tick count then.
    last: Vec<(u64, u64)>,
    last_ticks: u64,
    last_idle: u64,
    rows: Vec<String>,
}

impl Monitor {
    fn new() -> Self {
        let mut m = Self { last: Vec::new(), last_ticks: 0, last_idle: 0, rows: Vec::new() };
        m.sample();
        m
    }

    fn sample(&mut self) {
        let ticks = task::uptime_ms() / arch::MS_PER_TICK;
        let span = (ticks - self.last_ticks).max(1);
        let tasks = task::list();
        let mut rows = Vec::new();
        let s = ticks * arch::MS_PER_TICK / 1000;
        rows.push(alloc::format!("Up {} h {} min {} s", s / 3600, s / 60 % 60, s % 60));
        let (free, total) = mem::heap_usage();
        let (used, frames) = mem::frame_usage();
        rows.push(alloc::format!("Kernel heap\t{} / {} MiB used", (total - free) >> 20, total >> 20));
        rows.push(alloc::format!("Page frames\t{} / {} MiB used", used / 256, frames / 256));
        let idle = task::idle_ticks();
        let idle_pct = ((idle - self.last_idle) * 100 / span).min(100);
        self.last_idle = idle;
        rows.push(alloc::format!("CPU\t{}% busy", 100 - idle_pct));
        rows.push(String::new());
        rows.push(String::from("PID\tCPU\tMEMORY\tNAME"));
        for t in &tasks {
            let before = self.last.iter().find(|(p, _)| *p == t.pid).map_or(0, |&(_, c)| c);
            let cpu = (t.cpu_ticks.saturating_sub(before) * 100 / span).min(100);
            rows.push(alloc::format!("{}\t{}%\t{} KiB\t{}", t.pid, cpu, t.memory / 1024, t.name));
        }
        self.last = tasks.iter().map(|t| (t.pid, t.cpu_ticks)).collect();
        self.last_ticks = ticks;
        self.rows = rows;
    }

    fn draw(&self, c: &mut Canvas, area: Rect) {
        let lines: Vec<&[u8]> = self.rows.iter().map(|r| r.as_bytes()).collect();
        // Top-aligned table: draw rows directly.
        for (i, l) in lines.iter().enumerate() {
            let y = area.y + PAD + i as i32 * LEADING;
            if y + LEADING > area.y + area.h - PAD / 2 {
                break;
            }
            let alpha = if i == 5 { 150 } else { 225 };
            draw_row(c, area.x + PAD, y, l, alpha);
        }
    }
}
