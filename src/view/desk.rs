//! Interactive view of the same snapshot used by list and the editor feed.
use super::{clean, flag, label, numbered, scheduled};
use crate::board::{Board, Snapshot, Task};
use anyhow::Result;
use ratatui::{
    crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers},
    layout::{Constraint::*, Layout},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use std::{
    env,
    process::Command,
    time::{Duration, Instant},
};

const LANES: [(&str, &str, Color); 6] = [
    ("", "All", Color::White),
    ("needs-input", "Needs you", Color::LightYellow),
    ("running", "Running", Color::LightCyan),
    ("review", "Review", Color::LightGreen),
    ("queued", "Queued", Color::LightBlue),
    ("done", "Done", Color::Gray),
];

#[derive(Default)]
struct Desk {
    lane: usize,
    id: Option<u32>,
    query: String,
    typing: bool,
    expanded: bool,
    scroll: u16,
    list: ListState,
    mono: bool,
    composing: bool,
    draft: String,
    provider: usize,
    isolated: bool,
    lh_badge: Option<&'static str>,
}

const AGENTS: [&str; 5] = ["", "claude", "codex", "grok", "antigravity"];

impl Desk {
    fn ink(&self, color: Color) -> Style {
        if self.mono {
            Style::default()
        } else {
            Style::default().fg(color)
        }
    }

    fn rows<'a>(&self, board: &'a Snapshot) -> Vec<&'a Task> {
        let query = self.query.to_lowercase();
        let mut rows: Vec<_> = board
            .tasks
            .iter()
            .filter(|t| {
                (self.lane == 0 || t.group == LANES[self.lane].0)
                    && (query.is_empty()
                        || [
                            t.title.as_str(),
                            &t.provider,
                            &t.model,
                            &t.prompt,
                            &format!("#{}", t.id),
                        ]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&query)))
            })
            .collect();
        rows.sort_by_key(|t| (lane(t), std::cmp::Reverse(t.updated), t.id));
        rows
    }

    fn select(&mut self, rows: &[&Task], delta: isize) {
        let index = rows
            .iter()
            .position(|t| Some(t.id) == self.id)
            .unwrap_or(0)
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        let id = rows.get(index).map(|t| t.id);
        if self.id != id {
            self.scroll = 0;
        }
        self.id = id;
        self.list.select(id.map(|_| index));
    }

    fn draw(
        &mut self,
        f: &mut Frame,
        board: &Snapshot,
        project: &str,
        rows: &[&Task],
        detail: &[Line<'static>],
    ) {
        let area = f.area();
        let accent = self.ink(Color::LightCyan);
        if area.height < 8 || area.width < 32 {
            f.render_widget(Paragraph::new("Enlarge window · q exits"), area);
            return;
        }
        let [top, tabs, search, body, footer] =
            Layout::vertical([Length(2), Length(1), Length(2), Min(1), Length(1)]).areas(area);
        let slots_w = if self.lh_badge.is_some() { 29 } else { 20 };
        let [brand, slots] = Layout::horizontal([Min(10), Length(slots_w)]).areas(top);
        f.render_widget(
            Line::from(vec![
                Span::styled(" ▰ ENTOMATICA  ", accent.bold()),
                Span::raw(project),
            ]),
            brand,
        );
        let right = if let Some(badge) = self.lh_badge {
            let style = if badge == "LH:ON" {
                self.ink(Color::LightGreen).bold()
            } else {
                self.ink(Color::Gray)
            };
            Line::from(vec![
                Span::styled(badge, style),
                Span::raw(format!("  {} / {} slots busy  ", board.occupied, board.limit)),
            ])
        } else {
            Line::from(format!("{} / {} slots busy  ", board.occupied, board.limit))
        };
        f.render_widget(right.right_aligned(), slots);
        let mut labels = vec![];
        for (i, (key, name, color)) in LANES.iter().enumerate() {
            if tabs.width < 82 && i != self.lane {
                continue;
            }
            let n = if i == 0 {
                board.tasks.len()
            } else {
                board.tasks.iter().filter(|t| t.group == *key).count()
            };
            let style = self.ink(*color);
            labels.push(Span::styled(
                format!(" {name} {n} "),
                if i == self.lane {
                    style.reversed().bold()
                } else {
                    style
                },
            ));
        }
        if tabs.width < 82 {
            labels.push(Span::raw("  ← → switch lane"));
        }
        f.render_widget(Line::from(labels), tabs);
        let hint = if self.typing {
            format!(" / {}▏", self.query)
        } else if self.query.is_empty() {
            format!(" {} tasks   / Search", rows.len())
        } else {
            format!(" {} matches   / {}   Esc clear", rows.len(), self.query)
        };
        f.render_widget(
            Paragraph::new(hint).block(Block::default().borders(Borders::TOP)),
            search,
        );
        let [left, right] = Layout::horizontal(if self.expanded {
            [Length(0), Min(1)]
        } else if area.width >= 92 {
            [Percentage(48), Percentage(52)]
        } else {
            [Min(1), Length(0)]
        })
        .areas(body);
        if rows.is_empty() {
            let empty = if board.tasks.is_empty() {
                "No tasks yet. Press n to queue your first task."
            } else {
                "No tasks here. Esc resets the view."
            };
            f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: true }), body);
        } else {
            if left.width > 0 {
                let items = rows.iter().map(|t| {
                    let ink = self.ink(LANES[lane(t)].2);
                    let mark = if t.unread > 0 { "●" } else { " " };
                    ListItem::new(vec![
                        Line::from(vec![
                            Span::styled(format!("{mark}#{:<4} ", t.id), ink),
                            Span::raw(clean(&t.title)).bold(),
                        ]),
                        Line::from(vec![
                            Span::styled(format!("  {:<12} ", label(t)), ink),
                            Span::raw(format!(
                                "{}  {}",
                                clean(&t.provider),
                                crate::cli::ago(t.updated.max(0) as u64)
                            )),
                        ]),
                        Line::default(),
                    ])
                });
                f.render_stateful_widget(
                    List::new(items)
                        .highlight_symbol("▌ ")
                        .highlight_style(if self.mono {
                            Style::default().reversed()
                        } else {
                            Style::default().bg(Color::Rgb(29, 51, 67)).fg(Color::White)
                        }),
                    left,
                    &mut self.list,
                );
            }
            if right.width > 0 {
                let pane = Paragraph::new(detail.to_vec())
                    .wrap(Wrap { trim: false })
                    .block(
                        Block::default()
                            .borders(Borders::LEFT)
                            .padding(ratatui::widgets::Padding::horizontal(1)),
                    );
                let max = pane
                    .line_count(right.width)
                    .saturating_sub(right.height as usize);
                self.scroll = self.scroll.min(max.min(u16::MAX as usize) as u16);
                f.render_widget(pane.scroll((self.scroll, 0)), right);
            }
        }
        let keys = if self.typing {
            " Enter apply   Esc clear"
        } else if self.expanded {
            " ↑↓ scroll   v full   d changes   s start   a attach   Esc back"
        } else if area.width < 76 {
            " ↑↓ move  ↵ open  n add  q quit"
        } else {
            " ↑↓ move   ←→ lane   Enter inspect   PgUp/Dn scroll   / search   n new   q quit"
        };
        f.render_widget(Line::from(keys).style(accent.bold()), footer);
    }
}

fn lane(t: &Task) -> usize {
    LANES.iter().position(|l| l.0 == t.group).unwrap_or(4)
}

fn inspector(db: &Board, t: &Task, desk: &Desk) -> Result<Vec<Line<'static>>> {
    let heading = |s: &'static str| Line::styled(s, desk.ink(Color::LightCyan).bold());
    let mut lines = vec![
        Line::styled(
            format!("#{}   {}", t.id, label(t)),
            desk.ink(LANES[lane(t)].2).bold(),
        ),
        Line::from(clean(&t.title)).bold(),
        Line::from(format!(
            "{}  {}  {}{}",
            clean(&t.provider),
            clean(&t.model),
            clean(&t.effort),
            if t.ultracode == "on" { "  ultracode" } else { "" }
        )),
        Line::from(format!(
            "{} · {} · attempt {}",
            clean(&t.place),
            if t.isolated { "worktree" } else { "project" },
            t.attempt
        )),
    ];
    if let Some(pid) = t.pid {
        lines.push(format!("Process {pid}").into());
    }
    if let Some(code) = t.exit_code {
        lines.push(format!("Exit {code}").into());
    }
    if !t.account.is_empty() {
        lines.push(format!("Account  {}", clean(&t.account)).into());
    }
    if t.has_checks {
        lines.push(
            format!(
                "Checks  {}",
                if t.checks.is_empty() {
                    "pending"
                } else {
                    &t.checks
                }
            )
            .into(),
        );
    }
    if t.unread > 0 {
        lines.push(format!("{} unread", t.unread).into());
    }
    if !t.ready && !t.needs.is_empty() {
        lines.push(format!("Waiting for {}", numbered(&t.needs)).into());
    }
    if let Some(text) = scheduled(t) {
        lines.push(clean(&text).into());
    }
    if let Some(text) = flag(t) {
        lines.push(Line::styled(text, desk.ink(Color::LightYellow)));
    }
    if !t.line.is_empty() {
        lines.push(clean(&t.line).into());
    }
    if !t.prompt.is_empty() {
        lines.extend([Line::default(), heading("PROMPT")]);
        lines.extend(t.prompt.lines().map(|s| Line::from(clean(s))));
    }
    let more = db.detail(t.id, false)?;
    if let Some(turns) = more["turns"].as_array() {
        for turn in turns.iter().rev() {
            for (key, title) in [
                ("reply", "ANSWER · PREVIEW"),
                ("prompt", "REQUEST · PREVIEW"),
            ] {
                if let Some(text) = turn[key]
                    .as_str()
                    .filter(|s| !s.is_empty() && *s != t.prompt)
                {
                    lines.extend([Line::default(), heading(title)]);
                    lines.extend(text.lines().map(|s| Line::from(clean(s))));
                }
            }
        }
    }
    lines.extend([Line::default(), heading("RECENT ACTIVITY")]);
    for e in db.recent_events(t.id, 15)?.iter().rev() {
        lines.push(
            format!(
                "{}  {}  {}",
                crate::cli::ago(e.at.max(0) as u64),
                clean(&e.kind),
                clean(&e.data)
            )
            .into(),
        );
    }
    Ok(lines)
}

enum Action {
    Quit,
    New,
    Command(&'static str, u32),
}

fn browse(db: &mut Board, desk: &mut Desk, term: &mut ratatui::DefaultTerminal) -> Result<Action> {
    let project = clean(&db.project.file_name().unwrap_or_default().to_string_lossy());
    let mut board = db.snapshot()?;
    desk.lh_badge = crate::horizon::badge_text(db);
    let mut refreshed = Instant::now();
    loop {
        let rows = desk.rows(&board);
        desk.select(&rows, 0);
        if desk.composing {
            term.draw(|f| {
                let [title, options, editor, footer] =
                    Layout::vertical([Length(2), Length(2), Min(2), Length(2)]).areas(f.area());
                let accent = desk.ink(Color::LightCyan).bold();
                f.render_widget(Line::styled("  ENTOMATICA   /   New task", accent), title);
                let agent = if desk.provider == 0 {
                    "Unassigned"
                } else {
                    AGENTS[desk.provider]
                };
                let folder = if desk.isolated { "Worktree" } else { "Project" };
                f.render_widget(
                    Paragraph::new(format!("  Tab  {agent}    F2  {folder}"))
                        .wrap(Wrap { trim: true }),
                    options,
                );
                let prompt = Paragraph::new(format!("{}▏", desk.draft))
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" Prompt "));
                let offset = prompt
                    .line_count(editor.width)
                    .saturating_sub(editor.height as usize);
                f.render_widget(
                    prompt.scroll((offset.min(u16::MAX as usize) as u16, 0)),
                    editor,
                );
                f.render_widget(
                    Paragraph::new(" Enter  Queue task    Esc  Back · keep draft")
                        .style(accent)
                        .wrap(Wrap { trim: true }),
                    footer,
                );
            })?;
            let input = event::read()?;
            if let Event::Paste(text) = &input {
                desk.draft
                    .push_str(&text.lines().map(clean).collect::<Vec<_>>().join("\n"));
            }
            if let Event::Key(k) = input {
                if k.kind == KeyEventKind::Release {
                    continue;
                }
                match k.code {
                    Key::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(Action::Quit)
                    }
                    Key::Esc => desk.composing = false,
                    Key::Tab => desk.provider = (desk.provider + 1) % AGENTS.len(),
                    Key::F(2) => desk.isolated = !desk.isolated,
                    Key::Backspace => {
                        desk.draft.pop();
                    }
                    Key::Char(c) if !c.is_control() => desk.draft.push(c),
                    Key::Enter if !desk.draft.trim().is_empty() => return Ok(Action::New),
                    _ => {}
                }
            }
            continue;
        }
        let detail = match desk.list.selected() {
            Some(i) => {
                inspector(db, rows[i], desk).unwrap_or_else(|e| vec![clean(&e.to_string()).into()])
            }
            None => vec![],
        };
        let size = term
            .draw(|f| desk.draw(f, &board, &project, &rows, &detail))?
            .area;
        if event::poll(Duration::from_millis(750))? {
            let input = event::read()?;
            if let Event::Paste(text) = &input {
                if desk.typing {
                    desk.query.push_str(&clean(text));
                }
            }
            if let Event::Key(k) = input {
                if k.kind == KeyEventKind::Release {
                    continue;
                }
                if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == Key::Char('c') {
                    return Ok(Action::Quit);
                }
                if desk.typing {
                    match k.code {
                        Key::Esc => {
                            desk.query.clear();
                            desk.typing = false;
                        }
                        Key::Enter => desk.typing = false,
                        Key::Backspace => {
                            desk.query.pop();
                        }
                        Key::Char(c) if !c.is_control() => desk.query.push(c),
                        _ => {}
                    }
                } else {
                    let page = size.height.saturating_sub(7).max(1);
                    match k.code {
                        Key::Char('q') => return Ok(Action::Quit),
                        Key::Esc if desk.expanded => desk.expanded = false,
                        Key::Esc => {
                            desk.query.clear();
                            desk.lane = 0;
                        }
                        Key::Char('/') => {
                            desk.typing = true;
                            desk.expanded = false;
                        }
                        Key::Char('n') => desk.composing = true,
                        Key::Char('v' | 'd' | 'a' | 's') if desk.id.is_some() => {
                            let cmd = match k.code {
                                Key::Char('v') => "show",
                                Key::Char('d') => "changes",
                                Key::Char('a') => "attach",
                                _ => "start",
                            };
                            return Ok(Action::Command(cmd, desk.id.unwrap()));
                        }
                        Key::Enter if desk.id.is_some() => desk.expanded = !desk.expanded,
                        Key::Left | Key::Right | Key::Tab | Key::BackTab => {
                            let step = if matches!(k.code, Key::Left | Key::BackTab) {
                                LANES.len() - 1
                            } else {
                                1
                            };
                            desk.lane = (desk.lane + step) % LANES.len();
                            desk.expanded = false;
                        }
                        Key::Up | Key::Char('k') if desk.expanded => {
                            desk.scroll = desk.scroll.saturating_sub(1)
                        }
                        Key::Down | Key::Char('j') if desk.expanded => {
                            desk.scroll = desk.scroll.saturating_add(1)
                        }
                        Key::Up | Key::Char('k') => desk.select(&rows, -1),
                        Key::Down | Key::Char('j') => desk.select(&rows, 1),
                        Key::PageUp => desk.scroll = desk.scroll.saturating_sub(page),
                        Key::PageDown => desk.scroll = desk.scroll.saturating_add(page),
                        _ => {}
                    }
                }
            }
        }
        if refreshed.elapsed() >= Duration::from_secs(2) {
            board = db.snapshot()?;
            desk.lh_badge = crate::horizon::badge_text(db);
            refreshed = Instant::now();
        }
    }
}

pub(super) fn open(db: &mut Board) -> Result<()> {
    use std::io::{stdin, stdout, Write};
    let mut desk = Desk {
        mono: env::var_os("NO_COLOR").is_some(),
        ..Desk::default()
    };
    loop {
        let mut term = ratatui::try_init()?;
        use ratatui::crossterm::{
            event::{DisableBracketedPaste, EnableBracketedPaste},
            execute,
        };
        let paste = execute!(stdout(), EnableBracketedPaste).is_ok();
        let action = browse(db, &mut desk, &mut term);
        if paste {
            let _ = execute!(stdout(), DisableBracketedPaste);
        }
        ratatui::try_restore()?;
        drop(term);
        let mut cmd = Command::new(env::current_exe()?);
        cmd.arg("--project").arg(&db.project);
        let mut input = String::new();
        match action? {
            Action::Quit => return Ok(()),
            Action::New => {
                cmd.args(["add", "--prompt", desk.draft.trim()]);
                if desk.provider != 0 {
                    cmd.args(["--provider", AGENTS[desk.provider]]);
                }
                if desk.isolated {
                    cmd.arg("--worktree");
                }
                desk.query.clear();
                desk.lane = 0;
                desk.expanded = false;
            }
            Action::Command(name, id) => {
                if matches!(name, "start" | "attach") {
                    let t = db.task(id)?;
                    print!("{name} #{} {}? [y/N] ", id, clean(&t.title));
                    stdout().flush()?;
                    stdin().read_line(&mut input)?;
                    if !input.trim().eq_ignore_ascii_case("y") {
                        continue;
                    }
                }
                cmd.arg(name).arg(id.to_string());
            }
        }
        if cmd.status()?.success() && desk.composing {
            desk.draft.clear();
            desk.composing = false;
        }
        print!("Enter to return to the board ");
        stdout().flush()?;
        input.clear();
        stdin().read_line(&mut input)?;
    }
}
