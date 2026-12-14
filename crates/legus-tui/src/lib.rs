use anyhow::{Context, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use legus_config::AppConfig;
use legus_provider::{Message, ProviderRegistry, Usage};
use legus_runtime::{default_tool_registry, run_agent, UiEvent};
use legus_session::SessionStore;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::Terminal;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Palet warna. Sengaja sedikit agar tampilan tenang, bukan pelangi.
mod theme {
    use ratatui::style::Color;
    pub const ACCENT: Color = Color::Rgb(122, 162, 247); // biru lembut
    pub const USER: Color = Color::Rgb(125, 207, 255);
    pub const AGENT: Color = Color::Rgb(158, 206, 106);
    pub const TOOL: Color = Color::Rgb(224, 175, 104);
    pub const DIM: Color = Color::Rgb(120, 124, 140);
    pub const TEXT: Color = Color::Rgb(214, 218, 230);
    pub const WARN: Color = Color::Rgb(247, 118, 142);
}

/// Satu baris percakapan yang sudah selesai.
struct Item {
    role: String,
    text: String,
}

enum PopupKind {
    Command,
    File,
}

struct Popup {
    kind: PopupKind,
    items: Vec<String>,
    selected: usize,
}

struct App {
    items: Vec<Item>,
    input: String,
    cursor: usize,
    provider: String,
    model: String,
    session_id: String,
    cwd: String,
    status: String,
    partial: String,
    running: bool,
    tick: u64,
    scroll_back: u16,
    usage: Usage,
    pending_permission: Option<(String, tokio::sync::oneshot::Sender<bool>)>,
    popup: Option<Popup>,
    task: Option<JoinHandle<()>>,
    quit: bool,
}

impl App {
    fn new(provider: &str, model: &str, session_id: &str) -> Self {
        let cwd = std::env::current_dir()
            .map(|p| {
                let s = p.to_string_lossy().to_string();
                match s.rfind('/') {
                    Some(i) if s.len() > 28 => format!("…{}", &s[i..]),
                    _ => s,
                }
            })
            .unwrap_or_else(|_| ".".to_string());

        Self {
            items: Vec::new(),
            input: String::new(),
            cursor: 0,
            provider: provider.to_string(),
            model: model.to_string(),
            session_id: session_id.to_string(),
            cwd,
            status: "ready".to_string(),
            partial: String::new(),
            running: false,
            tick: 0,
            scroll_back: 0,
            usage: Usage::default(),
            pending_permission: None,
            popup: None,
            task: None,
            quit: false,
        }
    }

    fn push(&mut self, role: &str, text: &str) {
        self.items.push(Item {
            role: role.to_string(),
            text: text.to_string(),
        });
    }

    fn insert_char(&mut self, c: char) {
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let idx = self.input[..self.cursor]
            .char_indices()
            .last()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.input.drain(idx..self.cursor);
        self.cursor = idx;
    }

    fn newline(&mut self) {
        self.insert_char('\n');
        // Indentasi mengikuti baris sebelumnya agar daftar tetap rapi.
        let line_start = self.input[..self.cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let indent: String = self.input[line_start..]
            .chars()
            .take_while(|c| *c == ' ' || *c == '-')
            .collect();
        if !indent.is_empty() {
            self.input.insert_str(self.cursor, &indent);
            self.cursor += indent.len();
        }
    }

    fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.input[..self.cursor]
                .char_indices()
                .last()
                .map(|(i, _)| i)
                .unwrap_or(0);
        }
    }

    fn move_right(&mut self) {
        if self.cursor < self.input.len() {
            self.cursor += self.input[self.cursor..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
        }
    }

    fn reset_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.popup = None;
    }
}

/// Pesan baru untuk ditampilkan dan disimpan: buang system prompt, riwayat lama,
/// dan prompt user yang sudah ditampilkan saat Enter.
fn new_messages_since(all: Vec<Message>, existing_count: usize) -> Vec<Message> {
    all.into_iter()
        .filter(|m| m.role != "system")
        .skip(existing_count)
        .skip(1)
        .collect()
}

/// Baris awal yang harus dirender agar `back` baris ke atas terlihat.
fn scroll_offset(line_count: usize, view_h: usize, back: u16) -> u16 {
    let max_scroll = line_count.saturating_sub(view_h);
    let back = (back as usize).min(max_scroll);
    (max_scroll - back) as u16
}

/// Format inline sederhana: **tebal** dan `kode`.
fn styled_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut chars = text.chars().peekable();
    let bold = Style::default().fg(theme::TEXT).add_modifier(Modifier::BOLD);
    let code = Style::default().fg(theme::TOOL);

    while let Some(c) = chars.next() {
        if c == '*' && chars.peek() == Some(&'*') {
            chars.next();
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), base));
            }
            // Kumpulkan sampai ** penutup.
            let mut inner = String::new();
            while let Some(ch) = chars.next() {
                if ch == '*' && chars.peek() == Some(&'*') {
                    chars.next();
                    break;
                }
                inner.push(ch);
            }
            spans.push(Span::styled(inner, bold));
        } else if c == '`' {
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), base));
            }
            let mut inner = String::new();
            for ch in chars.by_ref() {
                if ch == '`' {
                    break;
                }
                inner.push(ch);
            }
            spans.push(Span::styled(inner, code));
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        spans.push(Span::styled(buf, base));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

/// Daftar berkas untuk penyelesaian `@`, dibatasi agar tidak lambat.
fn file_candidates() -> Vec<String> {
    const SKIP: [&str; 6] = ["target/", ".git/", "node_modules/", ".harness/", ".legus/", "dist/"];
    let mut out: Vec<String> = Vec::new();
    let pattern = glob::glob("**/*").ok();
    if let Some(paths) = pattern {
        for entry in paths.flatten() {
            let s = entry.to_string_lossy().replace('\\', "/");
            if SKIP.iter().any(|k| s.starts_with(k) || s.contains(&format!("/{k}"))) {
                continue;
            }
            if entry.is_file() {
                out.push(s);
                if out.len() >= 300 {
                    break;
                }
            }
        }
    }
    out.sort();
    out
}

const COMMANDS: [(&str, &str); 6] = [
    ("/help", "daftar perintah dan tombol"),
    ("/clear", "hapus riwayat sesi ini"),
    ("/model", "ganti provider: /model <nama>"),
    ("/undo", "batalkan perubahan berkas terakhir"),
    ("/new", "mulai sesi baru"),
    ("/quit", "keluar"),
];

fn render(app: &App, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    terminal.draw(|f| {
        let popup_h = app
            .popup
            .as_ref()
            .map(|p| (p.items.len().min(7) as u16) + 2)
            .unwrap_or(0);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),            // header
                Constraint::Min(3),               // percakapan
                Constraint::Length(popup_h),      // popup (0 bila tidak ada)
                Constraint::Length(3),            // input
                Constraint::Length(1),            // footer
            ])
            .split(f.size());

        // ── Header ──────────────────────────────────────────────────────────
        let left = format!(" legus  {}", app.cwd);
        let right = format!("{}/{} · {} ", app.provider, app.model, app.session_id);
        let width = chunks[0].width as usize;
        let pad = width.saturating_sub(left.chars().count() + right.chars().count());
        let header = Paragraph::new(Line::from(vec![
            Span::styled(left, Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)),
            Span::raw(" ".repeat(pad)),
            Span::styled(right, Style::default().fg(theme::DIM)),
        ]));
        f.render_widget(header, chunks[0]);

        // ── Percakapan ──────────────────────────────────────────────────────
        let mut lines: Vec<Line> = Vec::new();
        for item in &app.items {
            if item.role == "assistant" && item.text.trim().is_empty() {
                continue;
            }
            let (label, color) = match item.role.as_str() {
                "user" => ("you", theme::USER),
                "assistant" => ("legus", theme::AGENT),
                "tool" => ("tool", theme::TOOL),
                _ => ("info", theme::DIM),
            };
            lines.push(Line::from(Span::styled(
                label,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )));

            // Tool: ringkas, maksimal 6 baris.
            let body: Vec<&str> = item.text.lines().collect();
            let shown = if item.role == "tool" { body.len().min(6) } else { body.len() };
            for l in &body[..shown] {
                let style = if item.role == "tool" {
                    Style::default().fg(theme::DIM)
                } else {
                    Style::default().fg(theme::TEXT)
                };
                lines.push(Line::from(styled_spans(l, style)));
            }
            if body.len() > shown {
                lines.push(Line::from(Span::styled(
                    format!("… {} baris lagi", body.len() - shown),
                    Style::default().fg(theme::DIM),
                )));
            }
            lines.push(Line::from(""));
        }

        if app.running && !app.partial.is_empty() {
            lines.push(Line::from(Span::styled(
                "legus",
                Style::default().fg(theme::AGENT).add_modifier(Modifier::BOLD),
            )));
            for l in app.partial.lines() {
                lines.push(Line::from(styled_spans(l, Style::default().fg(theme::TEXT))));
            }
            lines.push(Line::from(Span::styled("▌", Style::default().fg(theme::AGENT))));
        }

        // Tinggi konten dihitung dari hasil wrap sebenarnya, bukan perkiraan.
        let para = Paragraph::new(lines).wrap(Wrap { trim: false });
        let total = para.line_count(chunks[1].width);
        let scroll = scroll_offset(total, chunks[1].height as usize, app.scroll_back);
        f.render_widget(para.scroll((scroll, 0)), chunks[1]);

        // ── Popup ───────────────────────────────────────────────────────────
        if let Some(popup) = &app.popup {
            let area = popup_area(chunks[2]);
            f.render_widget(Clear, area);
            let title = match popup.kind {
                PopupKind::Command => " perintah ",
                PopupKind::File => " berkas ",
            };
            let rows: Vec<Line> = popup
                .items
                .iter()
                .enumerate()
                .map(|(i, it)| {
                    let style = if i == popup.selected {
                        Style::default().fg(Color::Black).bg(theme::ACCENT)
                    } else {
                        Style::default().fg(theme::TEXT)
                    };
                    let label = match popup.kind {
                        PopupKind::Command => COMMANDS
                            .iter()
                            .find(|(c, _)| c == it)
                            .map(|(c, d)| format!("{c}  {d}"))
                            .unwrap_or_else(|| it.clone()),
                        PopupKind::File => it.clone(),
                    };
                    Line::from(Span::styled(format!(" {label} "), style))
                })
                .collect();
            f.render_widget(
                Paragraph::new(rows).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Plain)
                        .border_style(Style::default().fg(theme::DIM))
                        .title(title),
                ),
                area,
            );
        }

        // ── Input ───────────────────────────────────────────────────────────
        let (border_color, title) = if app.pending_permission.is_some() {
            (theme::WARN, " izin shell ")
        } else if app.running {
            (theme::DIM, " agen berjalan ")
        } else {
            (theme::ACCENT, " prompt ")
        };

        let body: String = if let Some((cmd, _)) = &app.pending_permission {
            format!("jalankan: {cmd}    [y] izinkan   [n] tolak")
        } else if app.input.is_empty() {
            "Tulis tugas…  / perintah   @ berkas   shift+enter baris baru".to_string()
        } else {
            app.input.clone()
        };
        let body_style = if app.pending_permission.is_some() {
            Style::default().fg(theme::WARN)
        } else if app.input.is_empty() {
            Style::default().fg(theme::DIM)
        } else {
            Style::default().fg(theme::TEXT)
        };

        f.render_widget(
            Paragraph::new(body)
                .style(body_style)
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Plain)
                        .border_style(Style::default().fg(border_color))
                        .title(title),
                ),
            chunks[3],
        );

        if app.pending_permission.is_none() && app.popup.is_none() {
            let (x, y) = cursor_position(app, chunks[3]);
            f.set_cursor(x, y);
        }

        // ── Footer ──────────────────────────────────────────────────────────
        let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let state = if app.running {
            format!("{} {}", spinner[(app.tick as usize / 2) % spinner.len()], app.status)
        } else {
            app.status.clone()
        };
        let left = " /help  @ berkas  PgUp/PgDn gulir  esc batal  ctrl+c keluar";
        let right = format!("{} tok · {}", app.usage.total(), state);
        let width = chunks[4].width as usize;
        let pad = width.saturating_sub(left.chars().count() + right.chars().count());
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(left, Style::default().fg(theme::DIM)),
                Span::raw(" ".repeat(pad)),
                Span::styled(
                    right,
                    Style::default().fg(if app.running { theme::ACCENT } else { theme::DIM }),
                ),
            ])),
            chunks[4],
        );
    })?;
    Ok(())
}

fn popup_area(area: Rect) -> Rect {
    let w = area.width.saturating_sub(4).min(70);
    Rect {
        x: area.x + 2,
        y: area.y.saturating_sub(area.height),
        width: w,
        height: area.height,
    }
}

fn cursor_position(app: &App, area: Rect) -> (u16, u16) {
    let before = &app.input[..app.cursor];
    let row = before.matches('\n').count() as u16;
    let col = before.rsplit('\n').next().map(|s| s.chars().count()).unwrap_or(0) as u16;
    (
        area.x + 1 + col.min(area.width.saturating_sub(2)),
        area.y + 1 + row.min(area.height.saturating_sub(2)),
    )
}

/// Entry point TUI.
pub async fn run(provider_name: Option<&str>, session_id: Option<&str>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_inner(&mut terminal, provider_name, session_id).await;

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture);
    let _ = terminal.show_cursor();
    result
}

async fn run_inner(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    provider_name: Option<&str>,
    session_id: Option<&str>,
) -> Result<()> {
    let config = AppConfig::load().context("Gagal memuat konfigurasi")?;
    let registry = Arc::new(
        ProviderRegistry::from_config(&config).context("Gagal menginisialisasi provider")?,
    );
    let mut sessions =
        SessionStore::open(&PathBuf::from("legus.db")).context("Gagal membuka database sesi")?;
    let tools = Arc::new(default_tool_registry());

    let pname = provider_name
        .unwrap_or_else(|| registry.default(&config).map(|p| p.name()).unwrap_or("default"))
        .to_string();
    let model = config
        .provider(&pname)
        .map(|p| p.model.clone())
        .unwrap_or_else(|| "-".to_string());

    let sid = session_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    sessions.ensure_session(&sid)?;

    let mut app = App::new(&pname, &model, &sid);
    for m in sessions.get_messages(&sid)? {
        if m.role != "tool" {
            app.push(&m.role, &m.content);
        }
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<UiEvent>();

    loop {
        app.tick = app.tick.wrapping_add(1);
        render(&app, terminal)?;

        if app.quit {
            break;
        }

        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                handle_key(&mut app, key, &tx, &registry, &config, &tools, &mut sessions);
            }
        }

        while let Ok(ev) = rx.try_recv() {
            match ev {
                UiEvent::AssistantText(t) => app.partial.push_str(&t),
                UiEvent::Status(s) => app.status = s,
                UiEvent::Usage(u) => app.usage = u,
                UiEvent::Permission { command, reply } => {
                    app.pending_permission = Some((command, reply));
                }
                UiEvent::Error(e) => {
                    app.status = e;
                    app.running = false;
                    app.partial.clear();
                }
                UiEvent::Messages(msgs) => {
                    for m in &msgs {
                        let _ = sessions.add_message(&app.session_id, &m.role, &m.content);
                        app.push(&m.role, &m.content);
                    }
                    app.running = false;
                    app.status = "ready".to_string();
                    app.partial.clear();
                    app.scroll_back = 0;
                }
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_key(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    tx: &mpsc::UnboundedSender<UiEvent>,
    registry: &Arc<ProviderRegistry>,
    config: &AppConfig,
    tools: &Arc<legus_tools::ToolRegistry>,
    sessions: &mut SessionStore,
) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // Izin shell lebih dulu.
    if let Some((_, reply)) = app.pending_permission.take() {
        let allow = matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y'));
        let _ = reply.send(allow);
        app.status = "thinking…".to_string();
        return;
    }

    match key.code {
        KeyCode::Char('c') if ctrl => app.quit = true,
        KeyCode::Char('d') if ctrl => app.quit = true,
        KeyCode::Esc => {
            if app.popup.is_some() {
                app.popup = None;
            } else if app.running {
                // Batalkan agen alih-alih keluar aplikasi.
                if let Some(h) = app.task.take() {
                    h.abort();
                }
                app.running = false;
                app.status = "dibatalkan".to_string();
                app.partial.clear();
            }
        }
        KeyCode::PageUp => app.scroll_back = app.scroll_back.saturating_add(5),
        KeyCode::PageDown => app.scroll_back = app.scroll_back.saturating_sub(5),
        KeyCode::Home => app.scroll_back = u16::MAX,
        KeyCode::End => app.scroll_back = 0,
        KeyCode::Enter if shift || ctrl => app.newline(),
        KeyCode::Enter => {
            if app.popup.is_some() {
                accept_popup(app);
            } else if app.running {
                // Jangan kirim saat agen berjalan.
            } else if app.input.trim_start().starts_with('/') {
                run_command(app, sessions, registry);
            } else if !app.input.trim().is_empty() {
                send_prompt(app, tx, registry, config, tools, sessions);
            }
        }
        KeyCode::Tab => {
            if app.popup.is_some() {
                accept_popup(app);
            }
        }
        KeyCode::Up => {
            if let Some(p) = app.popup.as_mut() {
                p.selected = p.selected.saturating_sub(1);
            }
        }
        KeyCode::Down => {
            if let Some(p) = app.popup.as_mut() {
                if p.selected + 1 < p.items.len() {
                    p.selected += 1;
                }
            }
        }
        KeyCode::Backspace => {
            app.backspace();
            refresh_popup(app);
        }
        KeyCode::Left => app.move_left(),
        KeyCode::Right => app.move_right(),
        KeyCode::Char('j') if ctrl => app.newline(),
        KeyCode::Char(c) => {
            app.insert_char(c);
            refresh_popup(app);
        }
        _ => {}
    }
}

fn refresh_popup(app: &mut App) {
    let text = app.input.clone();

    // `@` memicu pencarian berkas pada kata terakhir.
    if let Some(pos) = text[..app.cursor].rfind('@') {
        let after = &text[pos + 1..app.cursor];
        if !after.contains(char::is_whitespace) {
            let files = file_candidates();
            let items: Vec<String> = files
                .into_iter()
                .filter(|f| f.contains(after))
                .take(50)
                .collect();
            app.popup = Some(Popup {
                kind: PopupKind::File,
                selected: 0,
                items,
            });
            return;
        }
    }

    // `/` hanya di awal input.
    if text.starts_with('/') && !text.contains(char::is_whitespace) {
        let items: Vec<String> = COMMANDS
            .iter()
            .filter(|(c, _)| c.starts_with(&text))
            .map(|(c, _)| c.to_string())
            .collect();
        if !items.is_empty() {
            app.popup = Some(Popup {
                kind: PopupKind::Command,
                selected: 0,
                items,
            });
            return;
        }
    }

    app.popup = None;
}

fn accept_popup(app: &mut App) {
    let Some(popup) = app.popup.take() else { return };
    let Some(choice) = popup.items.get(popup.selected).cloned() else {
        return;
    };
    match popup.kind {
        PopupKind::Command => {
            app.reset_input();
            app.input = choice;
            app.cursor = app.input.len();
        }
        PopupKind::File => {
            // Ganti kata terakhir yang diawali '@' dengan path terpilih.
            if let Some(pos) = app.input[..app.cursor].rfind('@') {
                app.input.truncate(pos);
                app.cursor = pos;
                app.input.push('@');
                app.input.push_str(&choice);
                app.cursor = app.input.len();
            }
        }
    }
}

fn run_command(app: &mut App, sessions: &mut SessionStore, registry: &Arc<ProviderRegistry>) {
    let text = app.input.trim().to_string();
    let mut parts = text.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    match cmd {
        "/quit" | "/exit" => app.quit = true,
        "/help" => {
            let mut help = String::from("perintah tersedia:\n");
            for (c, d) in COMMANDS {
                help.push_str(&format!("  {c:<9} {d}\n"));
            }
            help.push_str("\ntombol: shift+enter baris baru, esc batal, pgup/pgdn gulir, ctrl+c keluar");
            app.push("info", &help);
        }
        "/clear" => {
            app.items.clear();
            let _ = sessions.clear_messages(&app.session_id);
            app.push("info", "riwayat dibersihkan");
        }
        "/new" => {
            app.items.clear();
            app.session_id = Uuid::new_v4().to_string();
            let _ = sessions.ensure_session(&app.session_id);
            app.push("info", "sesi baru");
        }
        "/model" => {
            if arg.is_empty() {
                app.push("info", &format!("provider aktif: {}", app.provider));
            } else if registry.get(arg).is_some() {
                app.provider = arg.to_string();
                app.push("info", &format!("provider diganti ke {arg}"));
            } else {
                app.push("info", &format!("provider '{arg}' tidak dikenal"));
            }
        }
        "/undo" => match legus_tools::undo_last() {
            Ok(m) => app.push("info", &m),
            Err(e) => app.push("info", &format!("{e}")),
        },
        other => app.push("info", &format!("perintah tidak dikenal: {other}")),
    }
    app.reset_input();
}

fn send_prompt(
    app: &mut App,
    tx: &mpsc::UnboundedSender<UiEvent>,
    registry: &Arc<ProviderRegistry>,
    config: &AppConfig,
    tools: &Arc<legus_tools::ToolRegistry>,
    sessions: &mut SessionStore,
) {
    let prompt = app.input.trim().to_string();

    // Riwayat diambil sebelum prompt ini masuk, agar tidak terkirim dua kali.
    let history: Vec<Message> = app
        .items
        .iter()
        .filter(|i| {
            i.role != "tool"
                && i.role != "info"
                && !(i.role == "assistant" && i.text.trim().is_empty())
        })
        .map(|i| match i.role.as_str() {
            "user" => Message::user(&i.text),
            _ => Message::assistant(&i.text),
        })
        .collect();
    let existing = history.len();

    app.reset_input();
    app.push("user", &prompt);
    let _ = sessions.add_message(&app.session_id, "user", &prompt);

    app.running = true;
    app.status = "thinking…".to_string();
    app.partial.clear();
    app.scroll_back = 0;

    let tx2 = tx.clone();
    let registry2 = registry.clone();
    let tools2 = tools.clone();
    let config2 = config.clone();
    let provider = app.provider.clone();

    app.task = Some(tokio::spawn(async move {
        match run_agent(
            &prompt,
            Some(&provider),
            &registry2,
            &config2,
            history,
            &tools2,
            Some(tx2.clone()),
            false,
        )
        .await
        {
            Ok((_, all, _)) => {
                let _ = tx2.send(UiEvent::Messages(new_messages_since(all, existing)));
            }
            Err(e) => {
                let _ = tx2.send(UiEvent::Error(format!("error: {e}")));
            }
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, content: &str) -> Message {
        match role {
            "user" => Message::user(content),
            "assistant" => Message::assistant(content),
            "system" => Message::system(content),
            _ => Message::tool(content, ""),
        }
    }

    #[test]
    fn test_new_messages_skips_system_history_and_echoed_user() {
        let all = vec![
            msg("system", "sys"),
            msg("user", "lama"),
            msg("assistant", "jawaban lama"),
            msg("user", "baru"),
            msg("assistant", "jawaban"),
        ];
        let out = new_messages_since(all, 2);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].content, "jawaban");
    }

    #[test]
    fn test_scroll_offset_follows_bottom_by_default() {
        assert_eq!(scroll_offset(100, 20, 0), 80);
    }

    #[test]
    fn test_new_messages_keeps_tool_results() {
        let all = vec![
            msg("system", "sys"),
            msg("user", "baca"),
            msg("tool", "isi berkas"),
            msg("assistant", "selesai"),
        ];
        let out = new_messages_since(all, 0);
        let roles: Vec<&str> = out.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["tool", "assistant"]);
    }

    #[test]
    fn test_scroll_offset_short_content() {
        assert_eq!(scroll_offset(5, 20, 0), 0);
        assert_eq!(scroll_offset(5, 20, 10), 0);
    }

    #[test]
    fn test_scroll_offset_clamps_at_top() {
        assert_eq!(scroll_offset(100, 20, u16::MAX), 0);
    }

    #[test]
    fn test_styled_spans_handles_bold_and_code() {
        let spans = styled_spans("halo **dunia** dan `kode`", Style::default());
        let text: String = spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains("dunia"));
        assert!(text.contains("kode"));
        assert!(!text.contains("**"));
    }
}
