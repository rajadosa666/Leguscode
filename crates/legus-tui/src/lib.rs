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
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Terminal;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod art;

/// Palet minimal: putih, abu, satu aksen biru.
mod theme {
    use ratatui::style::Color;
    pub const ACCENT: Color = Color::Rgb(110, 168, 254);
    pub const TEXT: Color = Color::Rgb(230, 230, 230);
    pub const DIM: Color = Color::Rgb(122, 122, 122);
    pub const WARN: Color = Color::Rgb(229, 192, 123);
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

/// Lapisan modal. Ditumpuk, `esc` menutup satu lapis.
enum Modal {
    Help,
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
    tools: usize,
    session_id: String,
    cwd: String,
    cwd_tail: String,
    status: String,
    partial: String,
    running: bool,
    tick: u64,
    scroll_back: u16,
    usage: Usage,
    pending_permission: Option<(String, tokio::sync::oneshot::Sender<bool>)>,
    popup: Option<Popup>,
    modals: Vec<Modal>,
    task: Option<JoinHandle<()>>,
    quit: bool,
}

impl App {
    fn new(provider: &str, model: &str, session_id: &str, tools: usize) -> Self {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let cwd_tail = dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| ".".to_string());
        let cwd = dir
            .to_string_lossy()
            .to_string();

        Self {
            items: Vec::new(),
            input: String::new(),
            cursor: 0,
            provider: provider.to_string(),
            model: model.to_string(),
            tools,
            session_id: session_id.to_string(),
            cwd,
            cwd_tail,
            status: "ready".to_string(),
            partial: String::new(),
            running: false,
            tick: 0,
            scroll_back: 0,
            usage: Usage::default(),
            pending_permission: None,
            popup: None,
            modals: Vec::new(),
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

const COMMANDS: [(&str, &str); 7] = [
    ("/help", "daftar perintah dan tombol"),
    ("/status", "provider, tool, sesi, token"),
    ("/clear", "hapus riwayat sesi ini"),
    ("/model", "ganti provider: /model <nama>"),
    ("/undo", "batalkan perubahan berkas terakhir"),
    ("/new", "mulai sesi baru"),
    ("/quit", "keluar"),
];

/// Lebar kolom konten, dipusatkan seperti referensi.
fn column(area: Rect) -> Rect {
    let w = area.width.saturating_sub(6).min(76);
    let x = area.x + area.width.saturating_sub(w) / 2;
    Rect {
        x,
        y: area.y,
        width: w,
        height: area.height,
    }
}

fn render(app: &App, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    terminal.draw(|f| {
        let full = f.size();
        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(6), Constraint::Length(1)])
            .split(full);

        let col = column(outer[0]);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),     // isi
                Constraint::Length(4),  // kotak prompt
                Constraint::Length(1),  // hint
            ])
            .split(col);

        let home = app.items.is_empty() && !app.running;

        // ── Isi: wordmark saat kosong, percakapan setelah ada pesan ──────
        if home {
            let mut lines = if col.width as usize >= art::LOGO_W + 2 && parts[0].height >= 8 {
                art::logo()
            } else {
                vec![art::compact_logo()]
            };
            let top = (parts[0].height as usize).saturating_sub(lines.len()) / 2;
            let mut all: Vec<Line> = vec![Line::from(""); top];
            all.append(&mut lines);
            f.render_widget(
                Paragraph::new(all).alignment(ratatui::layout::Alignment::Center),
                parts[0],
            );
        } else {
            render_chat(f, app, parts[0]);
        }

        // ── Popup @ dan / ────────────────────────────────────────────────
        if let Some(popup) = &app.popup {
            let h = (popup.items.len().min(6) as u16) + 2;
            let area = Rect {
                x: parts[1].x,
                y: parts[1].y.saturating_sub(h),
                width: parts[1].width,
                height: h,
            };
            f.render_widget(Clear, area);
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
                        .border_style(Style::default().fg(theme::DIM)),
                ),
                area,
            );
        }

        // ── Kotak prompt ─────────────────────────────────────────────────
        let box_area = parts[1];
        let permission = app.pending_permission.is_some();

        let first = if permission {
            let cmd = app
                .pending_permission
                .as_ref()
                .map(|(c, _)| c.as_str())
                .unwrap_or("");
            Line::from(vec![
                Span::styled("Jalankan? ", Style::default().fg(theme::WARN)),
                Span::styled(cmd.to_string(), Style::default().fg(theme::TEXT)),
                Span::styled("   [y] izin  [n] tolak", Style::default().fg(theme::DIM)),
            ])
        } else if app.input.is_empty() {
            Line::from(Span::styled(
                "Ask anything…  \"ringkas isi folder ini\"",
                Style::default().fg(theme::DIM),
            ))
        } else {
            Line::from(Span::styled(
                app.input.lines().next().unwrap_or("").to_string(),
                Style::default().fg(theme::TEXT),
            ))
        };

        let meta = Line::from(vec![
            Span::styled("legus", Style::default().fg(theme::ACCENT)),
            Span::styled(format!("  {}", app.model), Style::default().fg(theme::TEXT)),
            Span::styled(
                format!("  {}", app.provider),
                Style::default().fg(theme::DIM),
            ),
        ]);

        f.render_widget(
            Paragraph::new(vec![first, meta]).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme::DIM)),
            ),
            box_area,
        );

        // Aksen biru di tepi kiri kotak.
        {
            let buf = f.buffer_mut();
            for y in box_area.top()..box_area.bottom() {
                let cell = buf.get_mut(box_area.x, y);
                cell.set_style(Style::default().fg(if permission {
                    theme::WARN
                } else {
                    theme::ACCENT
                }));
            }
        }

        if !permission && app.popup.is_none() {
            let before = &app.input[..app.cursor.min(app.input.len())];
            let col_off = before.rsplit('\n').next().map(|s| s.chars().count()).unwrap_or(0) as u16;
            f.set_cursor(
                box_area.x + 1 + col_off.min(box_area.width.saturating_sub(2)),
                box_area.y + 1,
            );
        }

        // ── Hint di bawah kotak ──────────────────────────────────────────
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("@ ", Style::default().fg(theme::ACCENT)),
                Span::styled("files   ", Style::default().fg(theme::DIM)),
                Span::styled("/ ", Style::default().fg(theme::ACCENT)),
                Span::styled("commands   ", Style::default().fg(theme::DIM)),
                Span::styled("esc ", Style::default().fg(theme::ACCENT)),
                Span::styled("cancel   ", Style::default().fg(theme::DIM)),
                Span::styled("F1 ", Style::default().fg(theme::ACCENT)),
                Span::styled("help", Style::default().fg(theme::DIM)),
            ]))
            .alignment(ratatui::layout::Alignment::Right),
            parts[2],
        );

        // ── Status bar ───────────────────────────────────────────────────
        let left = format!(" ~/{}   ● {} tools   /status", app.cwd_tail, app.tools);
        let right = format!(
            "v{}   {} tok ",
            env!("CARGO_PKG_VERSION"),
            app.usage.total()
        );
        let width = outer[1].width as usize;
        let pad = width.saturating_sub(left.chars().count() + right.chars().count());
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(left, Style::default().fg(theme::DIM)),
                Span::raw(" ".repeat(pad)),
                Span::styled(right, Style::default().fg(theme::DIM)),
            ])),
            outer[1],
        );

        // ── Modal di atas segalanya ─────────────────────────────────────
        if !app.modals.is_empty() {
            render_modal(f, app);
        }
    })?;
    Ok(())
}

/// Kotak popup di tengah layar.
fn popup_rect(area: Rect, content_h: u16) -> Rect {
    let w = area.width.saturating_sub(8).min(72);
    let h = (content_h + 2).min(area.height.saturating_sub(4));
    Rect {
        x: area.x + area.width.saturating_sub(w) / 2,
        y: area.y + area.height.saturating_sub(h) / 2,
        width: w,
        height: h,
    }
}

/// Isi popup bantuan.
fn help_lines() -> Vec<Line<'static>> {
    let row = |k: &str, d: &str| {
        Line::from(vec![
            Span::styled(format!(" {k:<10}"), Style::default().fg(theme::ACCENT)),
            Span::styled(d.to_string(), Style::default().fg(theme::TEXT)),
        ])
    };
    vec![
        row("enter", "kirim prompt"),
        row("shift+ent", "baris baru"),
        row("@", "pilih berkas"),
        row("/", "menu perintah"),
        row("esc", "batalkan agen yang berjalan"),
        row("pgup/pgdn", "gulir riwayat"),
        row("f1", "bantuan ini"),
        row("ctrl+c", "keluar"),
        Line::from(""),
        Line::from(Span::styled(
            " tekan esc atau f1 untuk menutup",
            Style::default().fg(theme::DIM),
        )),
    ]
}

fn render_modal(f: &mut ratatui::Frame, app: &App) {
    let Some(modal) = app.modals.last() else { return };
    let (title, lines) = match modal {
        Modal::Help => (" bantuan ", help_lines()),
    };
    let area = popup_rect(f.size(), lines.len() as u16);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::ACCENT))
                .title(title),
        ),
        area,
    );
}

/// Bungkus teks per kata agar setiap baris muat, termasuk baris berspasi.
fn wrap_text(text: &str, avail: usize) -> Vec<String> {
    let avail = avail.max(8);
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.chars().count() <= avail {
            out.push(line.to_string());
            continue;
        }
        let mut cur = String::new();
        for word in line.split_whitespace() {
            let extra = if cur.is_empty() { 0 } else { 1 };
            if cur.chars().count() + extra + word.chars().count() <= avail {
                if extra == 1 {
                    cur.push(' ');
                }
                cur.push_str(word);
            } else {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur.push_str(word);
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Percakapan: prompt user ditandai balok biru di kiri, jawaban polos.
fn render_chat(f: &mut ratatui::Frame, app: &App, area: Rect) {
    let width = area.width as usize;
    let indent = 2usize;
    let avail = width.saturating_sub(indent);
    let mut lines: Vec<Line> = Vec::new();

    for item in &app.items {
        if item.role == "assistant" && item.text.trim().is_empty() {
            continue;
        }

        let (style, marked) = match item.role.as_str() {
            "tool" => (Style::default().fg(theme::DIM), false),
            "info" => (Style::default().fg(theme::DIM), false),
            _ => (Style::default().fg(theme::TEXT), true),
        };

        let is_user = item.role == "user";
        let shown: Vec<String> = if item.role == "tool" {
            wrap_text(&item.text, avail).into_iter().take(5).collect()
        } else {
            wrap_text(&item.text, avail)
        };

        for (i, line) in shown.iter().enumerate() {
            if is_user {
                // Balok biru hanya di baris pertama blok agar tidak berulang.
                if i == 0 {
                    lines.push(Line::from(vec![
                        Span::styled("▌ ", Style::default().fg(theme::ACCENT)),
                        Span::styled(line.clone(), style),
                    ]));
                } else {
                    lines.push(Line::from(Span::styled(format!("  {line}"), style)));
                }
            } else if marked {
                lines.push(Line::from(Span::styled(format!("  {line}"), style)));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("· ", Style::default().fg(theme::DIM)),
                    Span::styled(line.clone(), style),
                ]));
            }
        }
        lines.push(Line::from(""));
    }

    if !app.partial.is_empty() {
        for line in wrap_text(&app.partial, avail) {
            lines.push(Line::from(Span::styled(
                format!("  {line}"),
                Style::default().fg(theme::TEXT),
            )));
        }
    }

    let para = Paragraph::new(lines);
    let total = para.line_count(area.width);
    let scroll = scroll_offset(total, area.height as usize, app.scroll_back);
    f.render_widget(para.scroll((scroll, 0)), area);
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

    let mut app = App::new(&pname, &model, &sid, tools.list().len());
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

    // Popup mengambil alih seluruh tombol selama terbuka.
    if !app.modals.is_empty() {
        match key.code {
            KeyCode::Esc => {
                app.modals.pop();
            }
            KeyCode::F(1) => {
                // F1 menutup bantuan bila sedang terbuka.
                app.modals.pop();
            }
            _ => {}
        }
        return;
    }

    match key.code {
        KeyCode::F(1) => app.modals.push(Modal::Help),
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
        "/status" => {
            let info = format!(
                "provider : {}\nmodel    : {}\ntool     : {}\nsesi     : {}\ntoken    : {}\ndirektori: {}",
                app.provider, app.model, app.tools, app.session_id, app.usage.total(), app.cwd
            );
            app.push("info", &info);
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
    fn test_wrap_text_breaks_long_lines() {
        let out = wrap_text("kata satu dua tiga empat", 10);
        assert!(out.len() > 1);
        for line in &out {
            assert!(line.chars().count() <= 10, "baris terlalu panjang: {line}");
        }
    }

    #[test]
    fn test_wrap_text_keeps_short_lines() {
        let out = wrap_text("pendek", 20);
        assert_eq!(out, vec!["pendek".to_string()]);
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

}
