//! Interactive view of the same snapshot used by list and the editor feed.
use super::{clean, flag, label, numbered, scheduled, swarm_compact_tag, swarm_line};
use crate::board::{Board, Snapshot, Task};
use crate::util::{fsx, hash};
use anyhow::Result;
use ratatui::{
    crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers},
    layout::{Constraint::*, Layout, Rect}, style::{Color, Style, Stylize}, text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Padding, Paragraph, Wrap}, Frame,
};
use std::{env, fs, io, path::PathBuf, process::Command, time::{Duration, Instant}};
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};

#[cfg(unix)]
static TERM_SIG: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
fn pending_term_signal() -> i32 { TERM_SIG.load(Ordering::SeqCst) }
#[cfg(not(unix))]
fn pending_term_signal() -> i32 { 0 }

fn poll_event(timeout: Duration) -> io::Result<bool> {
    match event::poll(timeout) {
        Ok(ready) => Ok(ready),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
        Err(e) => Err(e),
    }
}

fn read_event() -> io::Result<Option<Event>> {
    match event::read() {
        Ok(ev) => Ok(Some(ev)),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(None),
        Err(e) => Err(e),
    }
}

const AGE_TICK: Duration = Duration::from_secs(30);

const LANES: [(&str, &str, Color); 6] = [
    ("", "All", Color::White), ("needs-input", "Needs you", Color::LightYellow),
    ("running", "Running", Color::LightCyan), ("review", "Review", Color::LightGreen),
    ("queued", "Queued", Color::LightBlue), ("done", "Done", Color::Gray),
];
const AGENTS: [&str; 5] = ["", "claude", "codex", "grok", "antigravity"];

#[derive(Default)]
struct Desk {
    lane: usize, id: Option<u32>, query: String, typing: bool, expanded: bool,
    scroll: u16, list: ListState, mono: bool, composing: bool, draft: String,
    provider: usize, isolated: bool, lh_badge: Option<&'static str>,
}

impl Desk {
    fn ink(&self, color: Color) -> Style { if self.mono { Style::default() } else { Style::default().fg(color) } }

    fn rows<'a>(&self, board: &'a Snapshot) -> Vec<&'a Task> {
        let q = self.query.to_lowercase();
        let mut rows: Vec<_> = board.tasks.iter().filter(|t| {
            (self.lane == 0 || t.group == LANES[self.lane].0)
                && (q.is_empty() || [t.title.as_str(), &t.provider, &t.model, &t.prompt, &format!("#{}", t.id)].iter().any(|s| s.to_lowercase().contains(&q)))
        }).collect();
        rows.sort_by_key(|t| (lane(t), std::cmp::Reverse(t.updated), t.id));
        rows
    }

    fn select(&mut self, rows: &[&Task], delta: isize) {
        let idx = rows.iter().position(|t| Some(t.id) == self.id).unwrap_or(0).saturating_add_signed(delta).min(rows.len().saturating_sub(1));
        let id = rows.get(idx).map(|t| t.id);
        if self.id != id { self.scroll = 0; }
        self.id = id;
        self.list.select(id.map(|_| idx));
    }

    fn draw(&mut self, f: &mut Frame, board: &Snapshot, project: &str, rows: &[&Task], detail: &[Line<'static>]) {
        let (area, accent) = (f.area(), self.ink(Color::LightCyan));
        if area.height < 8 || area.width < 32 { f.render_widget(Paragraph::new("Enlarge window · q exits"), area); return; }
        let [top, tabs, search, body, footer] = Layout::vertical([Length(2), Length(1), Length(2), Min(1), Length(1)]).areas(area);
        let [brand, slots] = Layout::horizontal([Min(10), Length(if self.lh_badge.is_some() { 29 } else { 20 })]).areas(top);
        f.render_widget(Line::from(vec![Span::styled(" ▰ ENTOMATICA  ", accent.bold()), Span::raw(project)]), brand);
        let busy = format!("{} / {} slots busy  ", board.occupied, board.limit);
        let right = match self.lh_badge {
            Some(b) => Line::from(vec![Span::styled(b, if b == "LH:ON" { self.ink(Color::LightGreen).bold() } else { self.ink(Color::Gray) }), Span::raw(format!("  {busy}"))]),
            None => Line::from(busy),
        };
        f.render_widget(right.right_aligned(), slots);
        let mut labels: Vec<Span> = LANES.iter().enumerate().filter(|(i, _)| tabs.width >= 82 || *i == self.lane).map(|(i, (k, name, c))| {
            let n = if i == 0 { board.tasks.len() } else { board.tasks.iter().filter(|t| t.group == *k).count() };
            let st = self.ink(*c);
            Span::styled(format!(" {name} {n} "), if i == self.lane { st.reversed().bold() } else { st })
        }).collect();
        if tabs.width < 82 { labels.push(Span::raw("  ← → switch lane")); }
        f.render_widget(Line::from(labels), tabs);
        let hint = if self.typing { format!(" / {}▏", self.query) }
            else if self.query.is_empty() { format!(" {} tasks   / Search", rows.len()) }
            else { format!(" {} matches   / {}   Esc clear", rows.len(), self.query) };
        f.render_widget(Paragraph::new(hint).block(Block::default().borders(Borders::TOP)), search);
        let [left, right] = Layout::horizontal(if self.expanded { [Length(0), Min(1)] } else if area.width >= 92 { [Percentage(48), Percentage(52)] } else { [Min(1), Length(0)] }).areas(body);
        if rows.is_empty() {
            let msg = if board.tasks.is_empty() { "No tasks yet. Press n to queue your first task." } else { "No tasks here. Esc resets the view." };
            f.render_widget(Paragraph::new(msg).wrap(Wrap { trim: true }), body);
        } else {
            if left.width > 0 {
                let items = rows.iter().map(|t| {
                    let ink = self.ink(LANES[lane(t)].2);
                    let sw = swarm_compact_tag(t).map(|s| format!("  {s}")).unwrap_or_default();
                    ListItem::new(vec![
                        Line::from(vec![Span::styled(format!("{}#{:<4} ", if t.unread > 0 { "●" } else { " " }, t.id), ink), Span::raw(clean(&t.title)).bold()]),
                        Line::from(vec![Span::styled(format!("  {:<12} ", label(t)), ink), Span::raw(format!("{}{sw}  {}", clean(&t.provider), crate::cli::ago(t.updated.max(0) as u64)))]),
                        Line::default(),
                    ])
                });
                let hl = if self.mono {
                    Style::default().reversed()
                } else {
                    let truecolor = env::var("COLORTERM").is_ok_and(|v| {
                        let low = v.to_ascii_lowercase();
                        low.contains("truecolor") || low.contains("24bit")
                    }) || env::var("TERM").is_ok_and(|v| v.contains("-direct"));
                    let bg = if truecolor { Color::Rgb(29, 51, 67) } else { Color::Blue };
                    Style::default().bg(bg).fg(Color::White)
                };
                f.render_stateful_widget(List::new(items).highlight_symbol("▌ ").highlight_style(hl), left, &mut self.list);
            }
            if right.width > 0 {
                let pane = Paragraph::new(detail.to_vec()).wrap(Wrap { trim: false })
                    .block(Block::default().borders(Borders::LEFT).padding(Padding::horizontal(1)));
                self.scroll = self.scroll.min(pane.line_count(right.width).saturating_sub(right.height as usize).min(u16::MAX as usize) as u16);
                f.render_widget(pane.scroll((self.scroll, 0)), right);
            }
        }
        let keys = if self.typing { " Enter apply   Esc clear" }
            else if self.expanded { " ↑↓ scroll   v full   d changes   s start   a attach   Esc back" }
            else if area.width < 76 { " ↑↓ move  ↵ open  n add  q quit" }
            else { " ↑↓ move   ←→ lane   Enter inspect   PgUp/Dn scroll   / search   n new   q quit" };
        f.render_widget(Line::from(keys).style(accent.bold()), footer);
    }

    fn draw_compose(&self, f: &mut Frame) {
        let [title, options, editor, footer] = Layout::vertical([Length(2), Length(2), Min(2), Length(2)]).areas(f.area());
        let accent = self.ink(Color::LightCyan).bold();
        f.render_widget(Line::styled("  ENTOMATICA   /   New task", accent), title);
        let (agent, folder) = (if self.provider == 0 { "Unassigned" } else { AGENTS[self.provider] }, if self.isolated { "Worktree" } else { "Project" });
        f.render_widget(Paragraph::new(format!("  Tab  {agent}    F2  {folder}")).wrap(Wrap { trim: true }), options);
        let prompt = Paragraph::new(format!("{}▏", self.draft)).wrap(Wrap { trim: false }).block(Block::bordered().title(" Prompt "));
        let off = prompt.line_count(editor.width).saturating_sub(editor.height as usize).min(u16::MAX as usize) as u16;
        f.render_widget(prompt.scroll((off, 0)), editor);
        f.render_widget(Paragraph::new(" Enter  Queue task    Esc  Back · keep draft").style(accent).wrap(Wrap { trim: true }), footer);
    }
}

fn lane(t: &Task) -> usize { LANES.iter().position(|l| l.0 == t.group).unwrap_or(4) }

fn inspector(db: &Board, t: &Task, desk: &Desk) -> Result<Vec<Line<'static>>> {
    let head = |s: &'static str| Line::styled(s, desk.ink(Color::LightCyan).bold());
    let mut lines = vec![
        Line::styled(format!("#{}   {}", t.id, label(t)), desk.ink(LANES[lane(t)].2).bold()),
        Line::from(clean(&t.title)).bold(),
        Line::from(format!("{}  {}  {}{}", clean(&t.provider), clean(&t.model), clean(&t.effort), if t.ultracode == "on" { "  ultracode" } else { "" })),
        Line::from(format!("{} · {} · attempt {}", clean(&t.place), if t.isolated { "worktree" } else { "project" }, t.attempt)),
    ];
    for opt in [
        t.pid.map(|n| format!("Process {n}")),
        t.exit_signal.as_ref().map(|sig| format!("Killed by {sig}")),
        t.exit_code.map(|n| format!("Exit {n}")),
        (!t.account.is_empty()).then(|| format!("Account  {}", clean(&t.account))),
        t.has_checks.then(|| format!("Checks  {}", if t.checks.is_empty() { "pending" } else { &t.checks })),
        (t.unread > 0).then(|| format!("{} unread", t.unread)),
        (!t.ready && !t.needs.is_empty()).then(|| format!("Waiting for {}", numbered(&t.needs))),
        scheduled(t).map(|s| clean(&s)),
    ].into_iter().flatten() { lines.push(opt.into()); }
    if let Some(sw) = swarm_line(t) { lines.push(Line::styled(sw, desk.ink(Color::LightCyan))); }
    if let Some(txt) = flag(t) { lines.push(Line::styled(txt, desk.ink(Color::LightYellow))); }
    if !t.line.is_empty() { lines.push(clean(&t.line).into()); }
    if t.swarm.is_some() && !t.session.is_empty() {
        if let Some(detail) = crate::agy_swarm::load_detail_in(&crate::agy_swarm::stores(), &t.session, 5) {
            lines.extend([Line::default(), head("SWARM")]);
            if let Some(g) = detail.goal_line.as_deref().or(detail.goal_title.as_deref()).filter(|s| !s.is_empty()) {
                lines.push(clean(g).into());
            }
            for m in &detail.members {
                let extra = m.doing.as_deref().or(m.task.as_deref()).filter(|s| !s.is_empty())
                    .map(|s| format!(" — {}", crate::util::text::truncate_chars(&clean(s), 60, "…"))).unwrap_or_default();
                lines.push(format!("  {} [{}] ({}){extra}", clean(&m.name), clean(&m.phase), clean(&m.role)).into());
            }
            for p in detail.posts.iter().rev().take(3).rev() {
                let txt = crate::util::text::truncate_chars(&clean(&p.text), 72, "…");
                lines.push(format!("  #{} {}: {txt}", p.seq, clean(&p.agent)).into());
            }
        }
    }
    let mut push_sec = |title: &'static str, body: &str| {
        lines.extend([Line::default(), head(title)]);
        lines.extend(body.lines().map(|s| Line::from(clean(s))));
    };
    if !t.prompt.is_empty() { push_sec("PROMPT", &t.prompt); }
    for turn in db.turns(t.id, 20)?.iter().rev() {
        for (txt, title) in [(&turn.reply, "ANSWER · PREVIEW"), (&turn.prompt, "REQUEST · PREVIEW")] {
            if !txt.is_empty() && txt != &t.prompt {
                let preview = crate::util::text::truncate_chars(txt, 600, "…");
                push_sec(title, &preview);
            }
        }
    }
    lines.extend([Line::default(), head("RECENT ACTIVITY")]);
    for e in db.recent_events(t.id, 15)?.iter().rev() {
        lines.push(format!("{}  {}  {}", crate::cli::ago(e.at.max(0) as u64), clean(&e.kind), clean(&e.data)).into());
    }
    Ok(lines)
}

enum Action { Quit, Terminated(i32), New, Command(&'static str, u32) }

pub(super) fn needs_live_poll(board: &Snapshot) -> bool {
    board.tasks.iter().any(|t| {
        matches!(t.state.as_str(), "starting" | "running" | "interrupted")
            || t.group == "running"
            || t.held
            || t.ticket
            || t.background.is_some()
            || t.schedule.is_some()
    })
}

struct TempPromptFile(PathBuf);
impl Drop for TempPromptFile {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

fn browse(db: &mut Board, desk: &mut Desk, term: &mut ratatui::DefaultTerminal) -> Result<Action> {
    let project = clean(&db.project.file_name().unwrap_or_default().to_string_lossy());
    let (mut board, mut data_ver, mut board_rev) = (db.snapshot()?, db.data_version().unwrap_or(0), 0u64);
    type DeskCacheKey = (u32, i64, i64, u64);
    let mut cache: Option<(DeskCacheKey, Vec<Line<'static>>)> = None;
    desk.lh_badge = crate::horizon::badge_text(db);
    fn handle_text_key(buf: &mut String, code: Key, modifiers: KeyModifiers, dirty: &mut bool) -> bool {
        match code {
            Key::Backspace => { if buf.pop().is_some() { *dirty = true; } true }
            Key::Char(c) if !c.is_control() && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => { buf.push(c); *dirty = true; true }
            _ => false,
        }
    }
    let (mut refreshed, mut last_draw, mut dirty, mut size) = (Instant::now(), Instant::now(), true, Rect::default());
    loop {
        let sig = pending_term_signal();
        if sig != 0 { return Ok(Action::Terminated(sig)); }
        if desk.composing {
            if dirty { term.draw(|f| desk.draw_compose(f))?; (dirty, last_draw) = (false, Instant::now()); }
            if !poll_event(Duration::from_millis(250))? { continue; }
            let Some(ev) = read_event()? else { continue };
            match ev {
                Event::Resize(_, _) => dirty = true,
                Event::Paste(txt) => { desk.draft.push_str(&txt.lines().map(clean).collect::<Vec<_>>().join("\n")); dirty = true; }
                Event::Key(k) if k.kind != KeyEventKind::Release && !handle_text_key(&mut desk.draft, k.code, k.modifiers, &mut dirty) => match k.code {
                    Key::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(Action::Quit),
                    Key::Esc => { (desk.composing, dirty) = (false, true); }
                    Key::Tab => { (desk.provider, dirty) = ((desk.provider + 1) % AGENTS.len(), true); }
                    Key::F(2) => { (desk.isolated, dirty) = (!desk.isolated, true); }
                    Key::Enter if !desk.draft.trim().is_empty() => return Ok(Action::New),
                    _ => {}
                },
                _ => {}
            }
            continue;
        }
        if dirty || last_draw.elapsed() >= AGE_TICK {
            let rows = desk.rows(&board);
            desk.select(&rows, 0);
            let detail: &[Line<'static>] = match desk.list.selected() {
                Some(i) => {
                    let key = (rows[i].id, rows[i].updated, data_ver, board_rev);
                    if cache.as_ref().is_none_or(|(k, _)| *k != key) {
                        cache = Some((key, inspector(db, rows[i], desk).unwrap_or_else(|e| vec![clean(&e.to_string()).into()])));
                    }
                    &cache.as_ref().unwrap().1
                }
                None => &[],
            };
            size = term.draw(|f| desk.draw(f, &board, &project, &rows, detail))?.area;
            (dirty, last_draw) = (false, Instant::now());
        }
        if poll_event(Duration::from_millis(250))? {
            let Some(ev) = read_event()? else { continue };
            match ev {
                Event::Resize(_, _) => dirty = true,
                Event::Paste(txt) if desk.typing => { desk.query.push_str(&clean(&txt)); dirty = true; }
                Event::Key(k) if k.kind != KeyEventKind::Release => {
                    if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == Key::Char('c') { return Ok(Action::Quit); }
                    if desk.typing {
                        if !handle_text_key(&mut desk.query, k.code, k.modifiers, &mut dirty) {
                            match k.code {
                                Key::Esc => { desk.query.clear(); (desk.typing, dirty) = (false, true); }
                                Key::Enter => { (desk.typing, dirty) = (false, true); }
                                _ => {}
                            }
                        }
                    } else {
                        let page = size.height.saturating_sub(7).max(1);
                        let plain_mod = !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
                        match k.code {
                            Key::Char('q') if plain_mod => return Ok(Action::Quit),
                            Key::Esc if desk.expanded => { (desk.expanded, dirty) = (false, true); }
                            Key::Esc => { desk.query.clear(); (desk.lane, dirty) = (0, true); }
                            Key::Char('/') if plain_mod => { (desk.typing, desk.expanded, dirty) = (true, false, true); }
                            Key::Char('n') if plain_mod => { (desk.composing, dirty) = (true, true); }
                            Key::Char(c @ ('v' | 'd' | 'a' | 's')) if plain_mod && desk.id.is_some() => return Ok(Action::Command(match c { 'v' => "show", 'd' => "changes", 'a' => "attach", _ => "start" }, desk.id.unwrap())),
                            Key::Enter if desk.id.is_some() => { (desk.expanded, dirty) = (!desk.expanded, true); }
                            Key::Left | Key::Right | Key::Tab | Key::BackTab => {
                                desk.lane = (desk.lane + if matches!(k.code, Key::Left | Key::BackTab) { LANES.len() - 1 } else { 1 }) % LANES.len();
                                (desk.expanded, dirty) = (false, true);
                            }
                            Key::Up if desk.expanded => { (desk.scroll, dirty) = (desk.scroll.saturating_sub(1), true); }
                            Key::Down if desk.expanded => { (desk.scroll, dirty) = (desk.scroll.saturating_add(1), true); }
                            Key::Up => { let rows = desk.rows(&board); desk.select(&rows, -1); dirty = true; }
                            Key::Down => { let rows = desk.rows(&board); desk.select(&rows, 1); dirty = true; }
                            Key::Char('k') if plain_mod && desk.expanded => { (desk.scroll, dirty) = (desk.scroll.saturating_sub(1), true); }
                            Key::Char('j') if plain_mod && desk.expanded => { (desk.scroll, dirty) = (desk.scroll.saturating_add(1), true); }
                            Key::Char('k') if plain_mod => { let rows = desk.rows(&board); desk.select(&rows, -1); dirty = true; }
                            Key::Char('j') if plain_mod => { let rows = desk.rows(&board); desk.select(&rows, 1); dirty = true; }
                            Key::PageUp => { (desk.scroll, dirty) = (desk.scroll.saturating_sub(page), true); }
                            Key::PageDown => { (desk.scroll, dirty) = (desk.scroll.saturating_add(page), true); }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if refreshed.elapsed() >= Duration::from_secs(2) {
            let ver = db.data_version().unwrap_or(0);
            if ver != data_ver || needs_live_poll(&board) {
                let next = db.snapshot()?;
                if ver != data_ver || next != board { (data_ver, board, board_rev, dirty) = (ver, next, board_rev + 1, true); }
                let next_badge = crate::horizon::badge_text(db);
                if next_badge != desk.lh_badge { (desk.lh_badge, dirty) = (next_badge, true); }
            }
            refreshed = Instant::now();
        }
    }
}

pub(super) fn open(db: &mut Board) -> Result<()> {
    use ratatui::crossterm::{event::{DisableBracketedPaste, EnableBracketedPaste}, execute};
    use std::io::{stdin, stdout, Write};
    struct PasteGuard(bool);
    impl Drop for PasteGuard {
        fn drop(&mut self) {
            if self.0 { let _ = execute!(stdout(), DisableBracketedPaste); }
            let _ = ratatui::try_restore();
        }
    }
    #[cfg(unix)]
    struct SigRestore(Option<libc::sigaction>);
    #[cfg(unix)]
    impl Drop for SigRestore {
        fn drop(&mut self) {
            if let Some(prev) = self.0 {
                // SAFETY: restores previously captured SIGINT action.
                unsafe { libc::sigaction(libc::SIGINT, &prev, std::ptr::null_mut()); }
            }
        }
    }
    #[cfg(unix)]
    struct TermSigGuard {
        prev_term: Option<libc::sigaction>,
        prev_hup: Option<libc::sigaction>,
    }
    #[cfg(unix)]
    impl Drop for TermSigGuard {
        fn drop(&mut self) {
            // SAFETY: restores previously captured signal actions.
            unsafe {
                if let Some(p) = self.prev_term { libc::sigaction(libc::SIGTERM, &p, std::ptr::null_mut()); }
                if let Some(p) = self.prev_hup { libc::sigaction(libc::SIGHUP, &p, std::ptr::null_mut()); }
            }
        }
    }
    #[cfg(unix)]
    extern "C" fn on_term_signal(sig: libc::c_int) {
        TERM_SIG.store(sig, Ordering::SeqCst);
    }
    #[cfg(unix)]
    extern "C" fn ignore_sigint(_: libc::c_int) {}
    let mut desk = Desk { mono: env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()), ..Desk::default() };
    loop {
        #[cfg(unix)]
        TERM_SIG.store(0, Ordering::SeqCst);
        let mut term = ratatui::try_init()?;
        let paste = execute!(stdout(), EnableBracketedPaste).is_ok();
        let paste_guard = PasteGuard(paste);
        #[cfg(unix)]
        let _term_sig = unsafe {
            let (mut pt, mut ph): (libc::sigaction, libc::sigaction) = (std::mem::zeroed(), std::mem::zeroed());
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_term_signal as *const () as usize;
            sa.sa_flags = 0;
            libc::sigemptyset(&mut sa.sa_mask);
            let ot = (libc::sigaction(libc::SIGTERM, &sa, &mut pt) == 0).then_some(pt);
            let oh = (libc::sigaction(libc::SIGHUP, &sa, &mut ph) == 0).then_some(ph);
            TermSigGuard { prev_term: ot, prev_hup: oh }
        };
        let action = browse(db, &mut desk, &mut term);
        #[cfg(unix)]
        drop(_term_sig);
        drop(paste_guard);
        drop(term);
        let mut cmd = Command::new(env::current_exe()?);
        cmd.arg("--project").arg(&db.project);
        let mut input = String::new();
        let mut prompt_guard: Option<TempPromptFile> = None;
        match action? {
            Action::Quit => return Ok(()),
            Action::Terminated(sig) => {
                let _ = stdout().flush();
                std::process::exit(128 + sig);
            }
            Action::New => {
                let prompt_file = db.state_dir().join("tmp").join(format!(".desk-prompt-{}-{}.txt", std::process::id(), hash::random_hex(8)?));
                fsx::atomic_write_private(&prompt_file, desk.draft.trim().as_bytes())?;
                cmd.arg("add").arg("--prompt-file").arg(&prompt_file);
                prompt_guard = Some(TempPromptFile(prompt_file));
                if desk.provider != 0 { cmd.args(["--provider", AGENTS[desk.provider]]); }
                if desk.isolated { cmd.arg("--worktree"); }
                (desk.query, desk.lane, desk.expanded) = (String::new(), 0, false);
            }
            Action::Command(name, id) => {
                if matches!(name, "start" | "attach") {
                    print!("{name} #{} {}? [y/N] ", id, clean(&db.task(id)?.title));
                    stdout().flush()?;
                    stdin().read_line(&mut input)?;
                    if !input.trim().eq_ignore_ascii_case("y") { continue; }
                }
                cmd.arg(name).arg(id.to_string());
            }
        }
        // Use a caught no-op SIGINT handler (not SIG_IGN) so the child automatically receives
        // SIG_DFL across execve, and defensively reset SIGINT in pre_exec as well.
        #[cfg(unix)]
        let _sigint_guard = {
            use std::os::unix::process::CommandExt;
            // SAFETY: signal(SIGINT, SIG_DFL) is async-signal-safe and touches only the child.
            unsafe { cmd.pre_exec(|| { libc::signal(libc::SIGINT, libc::SIG_DFL); Ok(()) }); }
            unsafe {
                let mut prev: libc::sigaction = std::mem::zeroed();
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = ignore_sigint as *const () as usize;
                sa.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut sa.sa_mask);
                SigRestore((libc::sigaction(libc::SIGINT, &sa, &mut prev) == 0).then_some(prev))
            }
        };
        let status = cmd.status();
        #[cfg(unix)]
        drop(_sigint_guard);
        drop(prompt_guard);
        if status?.success() && desk.composing { (desk.draft, desk.composing) = (String::new(), false); }
        print!("Enter to return to the board ");
        stdout().flush()?;
        input.clear();
        stdin().read_line(&mut input)?;
    }
}
