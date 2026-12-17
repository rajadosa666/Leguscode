use anyhow::{Context, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use legus_config::{AppConfig, ProviderConfig, ProviderType};
use legus_provider::{Message, ProviderRegistry, Usage};
use legus_runtime::{
    default_tool_registry, run_agent_with, AgentMode, McpServerStatus, PermissionMode, UiEvent,
};
use legus_session::SessionStore;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Terminal;
use std::io;
use std::path::PathBuf;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod art;

/// Palet gelap dengan beberapa pilihan warna aksen.
mod theme {
    use ratatui::style::Color;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub const TEXT: Color = Color::Rgb(230, 230, 230);
    pub const DIM: Color = Color::Rgb(122, 122, 122);
    pub const WARN: Color = Color::Rgb(229, 192, 123);
    pub const TRACK: Color = Color::Rgb(70, 70, 70);

    /// Pilihan aksen: biru, ungu, hijau, oranye, merah.
    pub const ACCENTS: [(&str, Color); 5] = [
        ("biru", Color::Rgb(110, 168, 254)),
        ("ungu", Color::Rgb(180, 142, 173)),
        ("hijau", Color::Rgb(106, 168, 79)),
        ("oranye", Color::Rgb(217, 119, 66)),
        ("merah", Color::Rgb(224, 108, 117)),
    ];

    static ACCENT_IDX: AtomicUsize = AtomicUsize::new(0);

    pub fn set_accent(idx: usize) {
        ACCENT_IDX.store(idx % ACCENTS.len(), Ordering::Relaxed);
    }

    pub fn accent() -> Color {
        ACCENTS[ACCENT_IDX.load(Ordering::Relaxed) % ACCENTS.len()].1
    }

    pub fn accent_name(idx: usize) -> &'static str {
        ACCENTS[idx % ACCENTS.len()].0
    }
}

/// Satu baris percakapan yang sudah selesai.
struct Item {
    role: String,
    text: String,
    /// Baris redup di bawah pesan, misal "14:02 · 3.4s".
    meta: Option<String>,
}

enum PopupKind {
    Command,
    File,
}

/// Satu baris yang bisa dipilih di panel settings.
struct SettingItem {
    section: Option<&'static str>,
    label: &'static str,
    value: String,
    action: SettingAction,
}

#[derive(Clone, Copy, PartialEq)]
enum SettingAction {
    CycleProvider,
    CycleDefault,
    MaxIter,
    ModelPicker,
    ToggleAnim,
    Accent,
    CyclePerm,
    AddProvider,
    DeleteProvider,
}

/// Form tambah/ubah provider.
struct ProviderForm {
    original: Option<String>,
    fields: Vec<String>,
    type_idx: usize,
    field: usize,
    error: Option<String>,
}

impl ProviderForm {
    fn new(existing: Option<(&String, &legus_config::ProviderConfig)>) -> Self {
        match existing {
            Some((name, cfg)) => Self {
                original: Some(name.clone()),
                fields: vec![
                    name.clone(),
                    String::new(),
                    cfg.base_url.clone().unwrap_or_default(),
                    cfg.api_key.clone().unwrap_or_default(),
                    cfg.model.clone(),
                    cfg.timeout_secs.map(|t| t.to_string()).unwrap_or_default(),
                    cfg.price_in.map(|p| p.to_string()).unwrap_or_default(),
                    cfg.price_out.map(|p| p.to_string()).unwrap_or_default(),
                ],
                type_idx: match cfg.r#type {
                    legus_config::ProviderType::Anthropic => 1,
                    _ => 0,
                },
                field: 0,
                error: None,
            },
            None => Self {
                original: None,
                fields: vec![
                    String::new(),
                    String::new(),
                    "https://".to_string(),
                    String::new(),
                    String::new(),
                    "60".to_string(),
                    String::new(),
                    String::new(),
                ],
                type_idx: 0,
                field: 0,
                error: None,
            },
        }
    }

    fn labels() -> [&'static str; 8] {
        [
            "Nama",
            "Tipe",
            "base_url",
            "api_key",
            "Model",
            "Timeout",
            "Harga masuk",
            "Harga keluar",
        ]
    }

    fn type_name(&self) -> &'static str {
        if self.type_idx == 1 {
            "Anthropic"
        } else {
            "OpenAICompatible"
        }
    }

    fn value_of(&self, i: usize) -> String {
        match i {
            1 => self.type_name().to_string(),
            3 => mask_key(&self.fields[3]),
            _ => self.fields[i].clone(),
        }
    }
}

/// Tampilkan kunci secara tersamar: 4 karakter awal dan 4 akhir saja.
fn mask_key(key: &str) -> String {
    let n = key.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 10 {
        return "•".repeat(n);
    }
    let head: String = key.chars().take(4).collect();
    let tail: String = key.chars().skip(n - 4).collect();
    format!("{head}••••{tail}")
}

/// Palette perintah (ctrl+k).
struct PaletteState {
    items: Vec<(String, String)>, // (perintah, keterangan)
    sel: usize,
    query: String,
}

impl PaletteState {
    fn build() -> Self {
        let mut items: Vec<(String, String)> = COMMANDS
            .iter()
            .map(|(c, d)| ((*c).to_string(), (*d).to_string()))
            .collect();
        for c in legus_config::load_custom_commands() {
            items.push((c.name, c.description));
        }
        Self {
            items,
            sel: 0,
            query: String::new(),
        }
    }

    fn filtered(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter(|(c, d)| {
                self.query.is_empty()
                    || c.contains(&self.query)
                    || d.contains(&self.query)
            })
            .cloned()
            .collect()
    }
}

/// Daftar sesi tersimpan.
struct SessionList {
    items: Vec<(String, String, String)>, // id, judul, waktu
    sel: usize,
}

/// Daftar server MCP dari konfigurasi.
struct McpState {
    items: Vec<(String, String, String)>, // nama, transport, status
    sel: usize,
}

/// Pemilih model untuk satu provider.
struct ModelPicker {
    provider: String,
    models: Vec<String>,
    sel: usize,
    loading: bool,
    error: Option<String>,
    manual: String,
}

impl ModelPicker {
    fn filtered(&self) -> Vec<String> {
        self.models
            .iter()
            .filter(|m| self.manual.is_empty() || m.contains(&self.manual))
            .cloned()
            .collect()
    }
}

/// Popup konfirmasi sederhana.
struct Confirm {
    message: String,
    action: ConfirmAction,
}

#[derive(Clone)]
enum ConfirmAction {
    DeleteProvider(String),
}

struct SettingsState {
    items: Vec<SettingItem>,
    sel: usize,
    search: String,
}

impl SettingsState {
    fn build(app: &App, config: &AppConfig) -> Self {
        let provider = app.provider.clone();
        let model = app.model.clone();
        let default = config.default_provider.clone().unwrap_or_default();
        let items = vec![
            SettingItem {
                section: Some("Provider"),
                label: "Aktif",
                value: provider,
                action: SettingAction::CycleProvider,
            },
            SettingItem {
                section: None,
                label: "Model",
                value: model,
                action: SettingAction::ModelPicker,
            },
            SettingItem {
                section: None,
                label: "Default",
                value: default,
                action: SettingAction::CycleDefault,
            },
            SettingItem {
                section: None,
                label: "+ Tambah provider",
                value: String::new(),
                action: SettingAction::AddProvider,
            },
            SettingItem {
                section: None,
                label: "- Hapus provider aktif",
                value: String::new(),
                action: SettingAction::DeleteProvider,
            },
            SettingItem {
                section: Some("Izin"),
                label: "Mode",
                value: app.perms.name().to_string(),
                action: SettingAction::CyclePerm,
            },
            SettingItem {
                section: Some("Umum"),
                label: "Max iterasi",
                value: config.max_iterations().to_string(),
                action: SettingAction::MaxIter,
            },
            SettingItem {
                section: Some("Tampilan"),
                label: "Aksen",
                value: theme::accent_name(app.accent_idx).to_string(),
                action: SettingAction::Accent,
            },
            SettingItem {
                section: None,
                label: "Animasi",
                value: if app.animations { "on" } else { "off" }.to_string(),
                action: SettingAction::ToggleAnim,
            },
        ];
        Self {
            items,
            sel: 0,
            search: String::new(),
        }
    }

    /// Baris yang lolos filter pencarian.
    fn visible(&self) -> Vec<usize> {
        let q = self.search.to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, it)| q.is_empty() || it.label.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Lapisan modal. Ditumpuk, `esc` menutup satu lapis.
enum Modal {
    Help,
    Settings(SettingsState),
    ProviderForm(Box<ProviderForm>),
    ModelPicker(Box<ModelPicker>),
    Sessions(SessionList),
    Mcp(McpState),
    Palette(PaletteState),
    Confirm(Confirm),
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
    pending_permission: VecDeque<(String, tokio::sync::oneshot::Sender<bool>)>,
    popup: Option<Popup>,
    modals: Vec<Modal>,
    animations: bool,
    mode: AgentMode,
    perms: PermissionMode,
    /// Waktu mulai permintaan yang sedang berjalan.
    started: Option<std::time::Instant>,
    /// Sesi milik permintaan yang sedang berjalan.
    run_session: Option<String>,
    /// Prompt yang menunggu agen selesai.
    queued: VecDeque<String>,
    /// Status MCP terakhir dari pemeriksaan saat agent berjalan.
    mcp_status: Vec<(String, String)>,
    /// Klien MCP yang hidup selama aplikasi (dinyalakan saat TUI mulai).
    mcp: Arc<tokio::sync::Mutex<legus_runtime::mcp::McpManager>>,
    /// Klien LSP yang hidup selama aplikasi, sama seperti MCP.
    lsp: legus_runtime::LspPool,
    /// Cache baris percakapan: (lebar area, versi item, baris).
    chat_cache: Option<(u16, u64, Vec<Line<'static>>)>,
    /// Naik setiap isi `items` berubah; dipakai cache di atas.
    items_version: u64,
    /// Perlu gambar ulang pada frame berikutnya.
    dirty: bool,
    /// Sidebar sesi di kiri.
    sidebar: bool,
    accent_idx: usize,
    sessions: Vec<(String, String, String)>,
    sidebar_sel: usize,
    /// Baris pertama yang terlihat di sidebar.
    sidebar_offset: usize,
    /// Ikuti sesi aktif di sidebar; dimatikan saat pengguna menggulir manual.
    sidebar_follow: bool,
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
            pending_permission: VecDeque::new(),
            popup: None,
            modals: Vec::new(),
            animations: true,
            mode: AgentMode::Build,
            perms: PermissionMode::Gale,
            started: None,
            run_session: None,
            queued: VecDeque::new(),
            mcp_status: Vec::new(),
            mcp: Arc::new(tokio::sync::Mutex::new(legus_runtime::mcp::McpManager::default())),
            lsp: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
            chat_cache: None,
            items_version: 0,
            dirty: true,
            sidebar: true,
            accent_idx: 0,
            sessions: Vec::new(),
            sidebar_sel: 0,
            sidebar_offset: 0,
            sidebar_follow: true,
            task: None,
            quit: false,
        }
    }

    fn push(&mut self, role: &str, text: &str) {
        self.items.push(Item {
            role: role.to_string(),
            text: text.to_string(),
            meta: None,
        });
        self.items_version = self.items_version.wrapping_add(1);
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

const COMMANDS: [(&str, &str); 16] = [
    ("/help", "daftar perintah dan tombol"),
    ("/init", "buat AGENTS.md dari isi repo"),
    ("/todos", "daftar tugas dari tool todo"),
    ("/compact", "ringkas riwayat sesi ini"),
    ("/stats", "token dan biaya sesi ini"),
    ("/settings", "atur provider, model, dan tampilan"),
    ("/status", "provider, tool, sesi, token"),
    ("/mcp", "daftar server MCP dari legus.json"),
    ("/clear", "hapus riwayat sesi ini"),
    ("/model", "ganti provider: /model <nama>"),
    ("/mode", "preset izin: breeze, gale, hurricane"),
    ("/undo", "batalkan perubahan berkas terakhir"),
    ("/rewind", "kembali ke pesan sebelum permintaan terakhir"),
    ("/sessions", "daftar sesi tersimpan"),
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

fn render(app: &mut App, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    terminal.draw(|f| {
        theme::set_accent(app.accent_idx);
        let full = f.size();
        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(6), Constraint::Length(1)])
            .split(full);

        // Sidebar murni mengikuti tombol buka/tutup, dengan sisa ruang aman.
        let show_sidebar = app.sidebar && outer[0].width >= 46;
        let (side_area, main_area) = if show_sidebar {
            let panes = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(28), Constraint::Min(40)])
                .split(outer[0]);
            (Some(panes[0]), panes[1])
        } else {
            (None, outer[0])
        };
        let col = column(main_area);

        if let Some(side) = side_area {
            render_sidebar(f, app, side);
        }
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

        // ── Kotak prompt ─────────────────────────────────────────────────
        let box_area = parts[1];
        let permission = !app.pending_permission.is_empty();

        let first = if app.input.is_empty() {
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

        let (mode_label, mode_color) = match app.mode {
            AgentMode::Plan => ("plan", theme::WARN),
            AgentMode::Build => ("build", theme::accent()),
        };
        let perm_color = if app.perms == PermissionMode::Hurricane {
            Color::Rgb(224, 108, 117)
        } else {
            theme::DIM
        };
        let dot = || Span::styled(" · ", Style::default().fg(theme::DIM));
        let meta = Line::from(vec![
            Span::styled(mode_label, Style::default().fg(mode_color)),
            dot(),
            Span::styled(app.perms.name(), Style::default().fg(perm_color)),
            dot(),
            Span::styled(app.model.clone(), Style::default().fg(theme::TEXT)),
            dot(),
            Span::styled(app.provider.clone(), Style::default().fg(theme::DIM)),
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
                    theme::accent()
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
                Span::styled("@ ", Style::default().fg(theme::accent())),
                Span::styled("files   ", Style::default().fg(theme::DIM)),
                Span::styled("/ ", Style::default().fg(theme::accent())),
                Span::styled("commands   ", Style::default().fg(theme::DIM)),
                Span::styled("esc ", Style::default().fg(theme::accent())),
                Span::styled("cancel   ", Style::default().fg(theme::DIM)),
                Span::styled("ctrl+b ", Style::default().fg(theme::accent())),
                Span::styled("sidebar   ", Style::default().fg(theme::DIM)),
                Span::styled("ctrl+k ", Style::default().fg(theme::accent())),
                Span::styled("perintah   ", Style::default().fg(theme::DIM)),
                Span::styled("F1 ", Style::default().fg(theme::accent())),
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

        // ── Popup @ dan / memakai panel yang sama dengan modal ──────────
        if let Some(popup) = &app.popup {
            let (title, footer) = match popup.kind {
                PopupKind::Command => (
                    " Perintah",
                    vec![("enter", "jalankan"), ("esc", "tutup")],
                ),
                PopupKind::File => (" Berkas", vec![("enter", "pilih"), ("esc", "tutup")]),
            };
            let items: Vec<PanelItem> = popup
                .items
                .iter()
                .map(|it| {
                    let (label, value) = match popup.kind {
                        PopupKind::Command => COMMANDS
                            .iter()
                            .find(|(c, _)| c == it)
                            .map(|(c, d)| (c.to_string(), d.to_string()))
                            .unwrap_or_else(|| (it.clone(), String::new())),
                        PopupKind::File => (it.clone(), String::new()),
                    };
                    PanelItem {
                        section: None,
                        label,
                        value,
                    }
                })
                .collect();
            let panel = Panel {
                title: title.to_string(),
                search: Some(String::new()),
                items,
                sel: Some(popup.selected),
                note: None,
                footer,
            };
            draw_panel(f, &panel, col, parts[1].y);
        }

        // ── Izin shell juga memakai panel ───────────────────────────────
        if let Some((cmd, _)) = app.pending_permission.front() {
            let panel = Panel {
                title: " Izin shell".to_string(),
                search: None,
                items: vec![PanelItem {
                    section: None,
                    label: cmd.clone(),
                    value: String::new(),
                }],
                sel: None,
                note: None,
                footer: vec![("y", "izinkan"), ("n", "tolak")],
            };
            draw_panel(f, &panel, col, parts[1].y);
        }

        // ── Modal di atas segalanya ─────────────────────────────────────
        match app.modals.last() {
            Some(Modal::Help) => draw_panel(f, &panel_help(), col, parts[1].y),
            Some(Modal::Settings(st)) => draw_panel(f, &panel_settings(st), col, parts[1].y),
            Some(Modal::ProviderForm(form)) => {
                draw_panel(f, &panel_provider_form(form), col, parts[1].y)
            }
            Some(Modal::ModelPicker(mp)) => draw_panel(f, &panel_model_picker(mp), col, parts[1].y),
            Some(Modal::Sessions(list)) => draw_panel(f, &panel_sessions(list), col, parts[1].y),
            Some(Modal::Mcp(st)) => draw_panel(f, &panel_mcp(st), col, parts[1].y),
            Some(Modal::Palette(p)) => draw_panel(f, &panel_palette(p), col, parts[1].y),
            Some(Modal::Confirm(c)) => draw_panel(f, &panel_confirm(c), col, parts[1].y),
            None => {}
        }
    })?;
    Ok(())
}

/// Kotak popup di tengah layar.
/// Satu baris di dalam panel popup.
struct PanelItem {
    section: Option<&'static str>,
    label: String,
    value: String,
}

/// Panel popup bersama. Semua popup memakai bentuk ini: judul dengan `esc`,
/// baris pencarian, header bagian, baris label-nilai, dan footer tombol.
struct Panel {
    title: String,
    search: Option<String>,
    items: Vec<PanelItem>,
    sel: Option<usize>,
    note: Option<String>,
    footer: Vec<(&'static str, &'static str)>,
}

const PANEL_BG: Color = Color::Rgb(16, 16, 18);
const PANEL_SECTION: Color = Color::Rgb(180, 142, 173);
const PANEL_SEL: Color = Color::Rgb(245, 201, 160);

fn popup_rect(area: Rect, content_h: u16, max_bottom: u16) -> Rect {
    let w = area.width.saturating_sub(8).min(72);
    let h = (content_h + 2).min(area.height.saturating_sub(2));
    let centered = area.y + area.height.saturating_sub(h) / 2;
    // Jangan menimpa kotak prompt di bawah: panel berhenti sebelum batas itu.
    let y = centered.min(max_bottom.saturating_sub(h)).max(area.y + 1);
    Rect {
        x: area.x + area.width.saturating_sub(w) / 2,
        y,
        width: w,
        height: h,
    }
}

fn draw_panel(f: &mut ratatui::Frame, panel: &Panel, bounds: Rect, max_bottom: u16) {
    // Hitung tinggi: judul, kosong, pencarian, baris, kosong, footer.
    let mut headers = 0usize;
    let mut last: Option<&str> = None;
    for it in &panel.items {
        if let Some(sec) = it.section {
            if Some(sec) != last {
                headers += 1;
                last = Some(sec);
            }
        }
    }
    let mut content = 1 + 1; // judul + kosong
    if panel.search.is_some() {
        content += 2; // pencarian + kosong
    }
    content += headers + panel.items.len();
    if panel.note.is_some() {
        content += 2; // catatan + kosong
    }
    content += 1 + 1; // kosong + footer

    let area = popup_rect(bounds, content as u16, max_bottom);
    f.render_widget(Clear, area);

    // Latar penuh supaya panel tampak satu blok.
    {
        let buf = f.buffer_mut();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                let cell = buf.get_mut(x, y);
                // Kosongkan simbol juga: latar saja tidak menghapus karakter
                // border kotak prompt yang berada di bawah panel.
                cell.set_symbol(" ");
                cell.set_bg(PANEL_BG);
            }
        }
    }

    let inner_w = area.width.saturating_sub(5) as usize;
    let mut lines: Vec<Line> = Vec::new();

    // Judul + esc
    let pad = inner_w.saturating_sub(panel.title.chars().count() + 4);
    lines.push(Line::from(vec![
        Span::styled(
            panel.title.clone(),
            Style::default().fg(theme::TEXT).bg(PANEL_BG),
        ),
        Span::styled(" ".repeat(pad), Style::default().bg(PANEL_BG)),
        Span::styled("esc", Style::default().fg(theme::DIM).bg(PANEL_BG)),
    ]));
    lines.push(Line::from(Span::styled(" ", Style::default().bg(PANEL_BG))));

    // Pencarian
    if let Some(q) = &panel.search {
        let text = if q.is_empty() {
            " Search".to_string()
        } else {
            format!(" {q}")
        };
        let color = if q.is_empty() { theme::DIM } else { theme::TEXT };
        lines.push(Line::from(Span::styled(
            text,
            Style::default().fg(color).bg(PANEL_BG),
        )));
        lines.push(Line::from(Span::styled(" ", Style::default().bg(PANEL_BG))));
    }

    // Baris
    let mut last_section: Option<&str> = None;
    for (i, it) in panel.items.iter().enumerate() {
        if let Some(sec) = it.section {
            if Some(sec) != last_section {
                lines.push(Line::from(Span::styled(
                    format!(" {sec}"),
                    Style::default().fg(PANEL_SECTION).bg(PANEL_BG),
                )));
                last_section = Some(sec);
            }
        }
        let is_sel = panel.sel == Some(i);
        let (row_style, val_style) = if is_sel {
            (
                Style::default().fg(Color::Black).bg(PANEL_SEL),
                Style::default().fg(Color::Black).bg(PANEL_SEL),
            )
        } else {
            (
                Style::default().fg(theme::TEXT).bg(PANEL_BG),
                Style::default().fg(theme::DIM).bg(PANEL_BG),
            )
        };
        let label = format!(" {} {}", if is_sel { "•" } else { " " }, it.label);
        let val = format!("{} ", it.value);
        let gap = inner_w.saturating_sub(label.chars().count() + val.chars().count() + 1);
        lines.push(Line::from(vec![
            Span::styled(label, row_style),
            Span::styled(" ".repeat(gap), row_style),
            Span::styled(val, val_style),
        ]));
    }

    // Catatan/galat
    if let Some(note) = &panel.note {
        lines.push(Line::from(Span::styled(
            format!(" {note}"),
            Style::default().fg(theme::WARN).bg(PANEL_BG),
        )));
        lines.push(Line::from(Span::styled(" ", Style::default().bg(PANEL_BG))));
    }

    // Footer
    lines.push(Line::from(Span::styled(" ", Style::default().bg(PANEL_BG))));
    let mut foot: Vec<Span> = vec![Span::styled(" ", Style::default().bg(PANEL_BG))];
    for (k, d) in &panel.footer {
        foot.push(Span::styled(
            format!("{k} "),
            Style::default().fg(theme::accent()).bg(PANEL_BG),
        ));
        foot.push(Span::styled(
            format!("{d}   "),
            Style::default().fg(theme::DIM).bg(PANEL_BG),
        ));
    }
    lines.push(Line::from(foot));

    // Pad setiap baris agar latar rata.
    let filled: Vec<Line> = lines
        .into_iter()
        .map(|line| {
            let w: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            let mut spans = line.spans;
            if w < inner_w {
                spans.push(Span::styled(
                    " ".repeat(inner_w - w),
                    Style::default().fg(theme::TEXT).bg(PANEL_BG),
                ));
            }
            Line::from(spans)
        })
        .collect();

    f.render_widget(
        Paragraph::new(filled).block(Block::default().borders(Borders::NONE)),
        Rect {
            x: area.x + 2,
            y: area.y + 1,
            width: area.width.saturating_sub(4),
            height: area.height.saturating_sub(2),
        },
    );
}

fn panel_provider_form(form: &ProviderForm) -> Panel {
    let labels = ProviderForm::labels();
    let items: Vec<PanelItem> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| PanelItem {
            section: if i == 0 { Some("Detail") } else { None },
            label: (*l).to_string(),
            value: form.value_of(i),
        })
        .collect();
    Panel {
        title: if form.original.is_some() {
            " Ubah provider".to_string()
        } else {
            " Provider baru".to_string()
        },
        search: None,
        items,
        sel: Some(form.field),
        note: form.error.clone(),
        footer: vec![
            ("tab", "pindah"),
            ("←/→", "tipe"),
            ("enter", "simpan"),
            ("esc", "batal"),
        ],
    }
}

fn panel_model_picker(mp: &ModelPicker) -> Panel {
    let items: Vec<PanelItem> = mp
        .filtered()
        .into_iter()
        .map(|m| PanelItem {
            section: None,
            label: m,
            value: String::new(),
        })
        .collect();
    let note = if mp.loading {
        Some("memuat daftar model…".to_string())
    } else {
        mp.error.clone()
    };
    Panel {
        title: format!(" Model · {}", mp.provider),
        search: Some(mp.manual.clone()),
        items,
        sel: Some(mp.sel),
        note,
        footer: vec![("enter", "pilih"), ("ketik", "cari"), ("esc", "batal")],
    }
}

fn panel_palette(p: &PaletteState) -> Panel {
    let items: Vec<PanelItem> = p
        .filtered()
        .into_iter()
        .map(|(c, d)| PanelItem {
            section: None,
            label: c,
            value: d,
        })
        .collect();
    Panel {
        title: " Perintah".to_string(),
        search: Some(p.query.clone()),
        items,
        sel: Some(p.sel),
        note: None,
        footer: vec![("enter", "jalankan"), ("ketik", "cari"), ("esc", "tutup")],
    }
}

fn panel_sessions(list: &SessionList) -> Panel {
    let items: Vec<PanelItem> = list
        .items
        .iter()
        .map(|(_, title, time)| PanelItem {
            section: None,
            label: if title.is_empty() {
                "(tanpa pesan)".to_string()
            } else {
                title.clone()
            },
            value: time.clone(),
        })
        .collect();
    Panel {
        title: " Sesi".to_string(),
        search: None,
        items,
        sel: Some(list.sel),
        note: if list.items.is_empty() {
            Some("belum ada sesi tersimpan".to_string())
        } else {
            None
        },
        footer: vec![("enter", "buka"), ("esc", "tutup")],
    }
}

fn mcp_state_from(mut servers: std::collections::HashMap<String, legus_config::McpServerConfig>) -> McpState {
    let mut items: Vec<(String, String, String)> = servers
        .drain()
        .map(|(name, cfg)| {
            let transport = if let Some(url) = cfg.url.as_deref().filter(|u| !u.is_empty()) {
                format!("http  {url}")
            } else {
                let command = cfg.command.unwrap_or_default();
                let args = cfg.args.join(" ");
                if args.is_empty() {
                    format!("stdio  {command}")
                } else {
                    format!("stdio  {command} {args}")
                }
            };
            (name, transport, "memeriksa…".to_string())
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    McpState { items, sel: 0 }
}

fn panel_mcp(st: &McpState) -> Panel {
    let items: Vec<PanelItem> = st
        .items
        .iter()
        .map(|(name, transport, status)| {
            // Status lebih dulu supaya selalu terlihat; transport menyusul dan
            // dipotong agar tidak menabrak label di layar sempit.
            let mut value = format!(" {status}  ·  {transport}");
            if value.chars().count() > 25 {
                value = value.chars().take(24).collect::<String>() + "…";
            }
            PanelItem {
                section: None,
                label: name.clone(),
                value,
            }
        })
        .collect();
    Panel {
        title: " MCP".to_string(),
        search: None,
        items,
        sel: Some(st.sel.min(st.items.len().saturating_sub(1))),
        note: if st.items.is_empty() {
            Some("belum ada server MCP di legus.json (bagian mcp.servers)".to_string())
        } else {
            None
        },
        footer: vec![
            ("↑↓", "pilih"),
            ("r", "hubungkan ulang"),
            ("esc", "tutup"),
        ],
    }
}

fn panel_confirm(c: &Confirm) -> Panel {
    Panel {
        title: " Konfirmasi".to_string(),
        search: None,
        items: vec![PanelItem {
            section: None,
            label: c.message.clone(),
            value: String::new(),
        }],
        sel: None,
        note: None,
        footer: vec![("y", "ya"), ("n", "batal")],
    }
}

fn panel_help() -> Panel {
    let rows = [
        ("enter", "kirim prompt"),
        ("shift+enter", "baris baru"),
        ("@", "pilih berkas"),
        ("/", "menu perintah"),
        ("esc", "batalkan agen"),
        ("pgup/pgdn", "gulir riwayat"),
        ("f1", "bantuan"),
        ("ctrl+c", "keluar"),
    ];
    Panel {
        title: " Bantuan".to_string(),
        search: None,
        items: rows
            .iter()
            .map(|(k, v)| PanelItem {
                section: None,
                label: (*k).to_string(),
                value: (*v).to_string(),
            })
            .collect(),
        sel: None,
        note: None,
        footer: vec![("esc", "tutup"), ("f1", "tutup")],
    }
}

fn panel_settings(st: &SettingsState) -> Panel {
    let visible = st.visible();
    let items: Vec<PanelItem> = visible
        .iter()
        .map(|&i| {
            let it = &st.items[i];
            PanelItem {
                section: it.section,
                label: it.label.to_string(),
                value: it.value.clone(),
            }
        })
        .collect();
    Panel {
        title: " Settings".to_string(),
        search: Some(st.search.clone()),
        items,
        sel: Some(st.sel),
        note: None,
        footer: vec![("←/→", "ubah"), ("enter", "buka"), ("esc", "tutup")],
    }
}

/// Tombol selama modal terbuka.
///
/// Modal diambil keluar dari tumpukan sementara agar bisa meminjam `App`
/// secara mutable di dalam penanganannya.
fn handle_modal(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    tx: &mpsc::UnboundedSender<UiEvent>,
    config: &mut AppConfig,
    registry: &mut Arc<ProviderRegistry>,
    sessions: &mut SessionStore,
    tools: &Arc<legus_tools::ToolRegistry>,
) {
    let Some(mut modal) = app.modals.pop() else { return };
    let mut keep = true;
    let mut reopen: Option<Modal> = None;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    match &mut modal {
        Modal::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::F(1)) {
                keep = false;
            }
        }
        Modal::Settings(st) => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Up => st.sel = st.sel.saturating_sub(1),
            KeyCode::Down => {
                let n = st.visible().len();
                if st.sel + 1 < n {
                    st.sel += 1;
                }
            }
            KeyCode::Backspace => {
                st.search.pop();
                st.sel = 0;
            }
            KeyCode::Left | KeyCode::Right => {
                let dir = if key.code == KeyCode::Right { 1 } else { -1 };
                apply_change(app, st, dir, config, registry);
            }
            KeyCode::Char(c) if !ctrl => {
                st.search.push(c);
                st.sel = 0;
            }
            KeyCode::Enter => {
                let visible = st.visible();
                if let Some(&idx) = visible.get(st.sel) {
                    match st.items[idx].action {
                        SettingAction::AddProvider => {
                            reopen = Some(Modal::ProviderForm(Box::new(ProviderForm::new(None))));
                        }
                        SettingAction::ModelPicker => {
                            let provider = app.provider.clone();
                            if let Some(cfg) = config.provider(&provider).cloned() {
                                reopen = Some(Modal::ModelPicker(Box::new(ModelPicker {
                                    provider,
                                    models: Vec::new(),
                                    sel: 0,
                                    loading: true,
                                    error: None,
                                    manual: String::new(),
                                })));
                                let tx2 = tx.clone();
                                tokio::spawn(async move {
                                    let res = legus_provider::fetch_models(&cfg)
                                        .await
                                        .map_err(|e| e.to_string());
                                    let _ = tx2.send(UiEvent::Models(res));
                                });
                            }
                        }
                        SettingAction::DeleteProvider => {
                            reopen = Some(Modal::Confirm(Confirm {
                                message: format!("Hapus provider {}?", app.provider),
                                action: ConfirmAction::DeleteProvider(app.provider.clone()),
                            }));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        },
        Modal::ProviderForm(form) => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Tab => form.field = (form.field + 1) % 8,
            KeyCode::BackTab => form.field = (form.field + 7) % 8,
            KeyCode::Left | KeyCode::Right if form.field == 1 => {
                form.type_idx = 1 - form.type_idx;
            }
            KeyCode::Backspace => {
                if form.field != 1 {
                    form.fields[form.field].pop();
                }
            }
            KeyCode::Char(c) if !ctrl && form.field != 1 => {
                form.fields[form.field].push(c);
            }
            KeyCode::Enter => match save_provider(app, form, config, registry) {
                Ok(()) => {
                    keep = false;
                    reopen = Some(Modal::Settings(SettingsState::build(app, config)));
                }
                Err(e) => form.error = Some(e),
            },
            _ => {}
        },
        Modal::ModelPicker(mp) => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Up => mp.sel = mp.sel.saturating_sub(1),
            KeyCode::Down => {
                let n = mp.filtered().len();
                if mp.sel + 1 < n {
                    mp.sel += 1;
                }
            }
            KeyCode::Backspace => {
                mp.manual.pop();
                mp.sel = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                mp.manual.push(c);
                mp.sel = 0;
            }
            KeyCode::Enter => {
                let filtered = mp.filtered();
                let chosen = if filtered.is_empty() {
                    let manual = mp.manual.trim().to_string();
                    if manual.is_empty() {
                        None
                    } else {
                        Some(manual)
                    }
                } else {
                    Some(filtered[mp.sel.min(filtered.len() - 1)].clone())
                };
                match chosen {
                    Some(model) => {
                        apply_model(app, &mp.provider, &model, config, registry);
                        keep = false;
                        reopen = Some(Modal::Settings(SettingsState::build(app, config)));
                    }
                    None => mp.error = Some("ketik nama model atau pilih dari daftar".to_string()),
                }
            }
            _ => {}
        },
        Modal::Palette(p) => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Up => p.sel = p.sel.saturating_sub(1),
            KeyCode::Down => {
                let n = p.filtered().len();
                if p.sel + 1 < n {
                    p.sel += 1;
                }
            }
            KeyCode::Backspace => {
                p.query.pop();
                p.sel = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                p.query.push(c);
                p.sel = 0;
            }
            KeyCode::Enter => {
                let filtered = p.filtered();
                if let Some((cmd, _)) = filtered.get(p.sel.min(filtered.len().saturating_sub(1))) {
                    app.input = cmd.clone();
                    app.cursor = app.input.len();
                    keep = false;
                    run_command(app, sessions, &*registry, config, tx, tools);
                } else {
                    keep = false;
                }
            }
            _ => {}
        },
        Modal::Mcp(st) => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Up => st.sel = st.sel.saturating_sub(1),
            KeyCode::Down => {
                if st.sel + 1 < st.items.len() {
                    st.sel += 1;
                }
            }
            KeyCode::Char('r') => {
                if let Some(row) = st.items.get_mut(st.sel) {
                    row.2 = "menghubungkan…".to_string();
                    let name = row.0.clone();
                    let mcp = app.mcp.clone();
                    let tx2 = tx.clone();
                    tokio::spawn(async move {
                        let status = {
                            let mut mgr = mcp.lock().await;
                            mgr.restart(&name).await
                        };
                        let list = vec![status.unwrap_or_else(|| McpServerStatus {
                            name: name.clone(),
                            detail: "gagal: server tidak menjawab".to_string(),
                        })];
                        let _ = tx2.send(UiEvent::McpStatus(list));
                    });
                }
            }
            _ => {}
        },
        Modal::Sessions(list) => match key.code {
            KeyCode::Esc => keep = false,
            KeyCode::Up => list.sel = list.sel.saturating_sub(1),
            KeyCode::Down => {
                if list.sel + 1 < list.items.len() {
                    list.sel += 1;
                }
            }
            KeyCode::Enter => {
                if let Some((id, _, _)) = list.items.get(list.sel).cloned() {
                    open_session(app, &id, sessions);
                    app.push("info", &format!("sesi {id} dibuka"));
                }
                keep = false;
            }
            _ => {}
        },
        Modal::Confirm(c) => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let ConfirmAction::DeleteProvider(name) = c.action.clone();
                let _ = delete_provider(app, &name, config, registry);
                keep = false;
                reopen = Some(Modal::Settings(SettingsState::build(app, config)));
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => keep = false,
            _ => {}
        },
    }

    if keep {
        app.modals.push(modal);
    }
    if let Some(m) = reopen {
        app.modals.push(m);
    }
}

/// Ubah nilai baris terpilih.
fn apply_change(
    app: &mut App,
    st: &mut SettingsState,
    dir: i32,
    config: &mut AppConfig,
    registry: &mut Arc<ProviderRegistry>,
) {
    let visible = st.visible();
    let Some(&idx) = visible.get(st.sel) else { return };

    match st.items[idx].action {
        SettingAction::CycleProvider => {
            let mut names: Vec<String> = config.providers.keys().cloned().collect();
            names.sort();
            if names.is_empty() {
                return;
            }
            let cur = names.iter().position(|n| *n == app.provider).unwrap_or(0) as i32;
            let next = ((cur + dir).rem_euclid(names.len() as i32)) as usize;
            app.provider = names[next].clone();
            if let Some(p) = config.provider(&app.provider) {
                app.model = p.model.clone();
            }
            let _ = registry;
            st.items[idx].value = app.provider.clone();
            if let Some(v) = st.items.get_mut(idx + 1) {
                v.value = app.model.clone();
            }
        }
        SettingAction::CycleDefault => {
            let mut names: Vec<String> = config.providers.keys().cloned().collect();
            names.sort();
            if names.is_empty() {
                return;
            }
            let cur = config
                .default_provider
                .as_ref()
                .and_then(|d| names.iter().position(|n| n == d))
                .unwrap_or(0) as i32;
            let next = ((cur + dir).rem_euclid(names.len() as i32)) as usize;
            config.default_provider = Some(names[next].clone());
            let _ = config.save();
            st.items[idx].value = names[next].clone();
        }
        SettingAction::MaxIter => {
            let cur = config.max_iterations() as i32;
            let next = (cur + dir).clamp(1, 50);
            config.max_iterations = Some(next as usize);
            let _ = config.save();
            st.items[idx].value = next.to_string();
        }
        SettingAction::CyclePerm => {
            let order = [
                PermissionMode::Breeze,
                PermissionMode::Gale,
                PermissionMode::Hurricane,
            ];
            let cur = order
                .iter()
                .position(|m| *m == app.perms)
                .unwrap_or(0) as i32;
            let next = order[((cur + dir).rem_euclid(3)) as usize];
            app.perms = next;
            st.items[idx].value = next.name().to_string();
        }
        SettingAction::Accent => {
            let n = theme::ACCENTS.len() as i32;
            app.accent_idx = ((app.accent_idx as i32 + dir).rem_euclid(n)) as usize;
            theme::set_accent(app.accent_idx);
            st.items[idx].value = theme::accent_name(app.accent_idx).to_string();
        }
        SettingAction::ToggleAnim => {
            app.animations = !app.animations;
            st.items[idx].value = if app.animations { "on" } else { "off" }.to_string();
        }
        SettingAction::ModelPicker | SettingAction::AddProvider | SettingAction::DeleteProvider => {}
    }
}

/// Simpan provider dari form. Registry dibangun ulang agar langsung dipakai.
fn save_provider(
    app: &mut App,
    form: &ProviderForm,
    config: &mut AppConfig,
    registry: &mut Arc<ProviderRegistry>,
) -> Result<(), String> {
    let name = form.fields[0].trim().to_string();
    if name.is_empty() {
        return Err("Nama wajib diisi".to_string());
    }
    if name.chars().any(char::is_whitespace) {
        return Err("Nama tidak boleh mengandung spasi".to_string());
    }
    let base = form.fields[2].trim().to_string();
    if !base.starts_with("http") {
        return Err("base_url harus diawali http".to_string());
    }
    let model = form.fields[4].trim().to_string();
    if model.is_empty() {
        return Err("Model wajib diisi".to_string());
    }
    let timeout = if form.fields[5].trim().is_empty() {
        None
    } else {
        match form.fields[5].trim().parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => return Err("Timeout harus berupa angka".to_string()),
        }
    };

    let price = |raw: &str| -> Result<Option<f64>, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        raw.parse::<f64>()
            .map(Some)
            .map_err(|_| "Harga harus berupa angka".to_string())
    };
    let price_in = price(&form.fields[6])?;
    let price_out = price(&form.fields[7])?;

    let cfg = ProviderConfig {
        r#type: if form.type_idx == 1 {
            ProviderType::Anthropic
        } else {
            ProviderType::OpenAICompatible
        },
        base_url: Some(base),
        api_key: Some(form.fields[3].clone()),
        model: model.clone(),
        timeout_secs: timeout,
        price_in,
        price_out,
    };

    if let Some(orig) = &form.original {
        if orig != &name {
            config.providers.remove(orig);
        }
    }
    config.providers.insert(name.clone(), cfg);
    config.save().map_err(|e| e.to_string())?;
    *registry = Arc::new(ProviderRegistry::from_config(config).map_err(|e| e.to_string())?);

    app.provider = name;
    app.model = model;
    Ok(())
}

/// Pasang model baru pada provider, simpan, lalu bangun ulang registry.
fn apply_model(
    app: &mut App,
    provider: &str,
    model: &str,
    config: &mut AppConfig,
    registry: &mut Arc<ProviderRegistry>,
) {
    if let Some(p) = config.providers.get_mut(provider) {
        p.model = model.to_string();
    }
    let _ = config.save();
    if let Ok(r) = ProviderRegistry::from_config(config) {
        *registry = Arc::new(r);
    }
    if app.provider == provider {
        app.model = model.to_string();
    }
}

/// Hapus provider beserta pemilihan default yang menunjuk ke sana.
fn delete_provider(
    app: &mut App,
    name: &str,
    config: &mut AppConfig,
    registry: &mut Arc<ProviderRegistry>,
) -> Result<(), String> {
    if config.providers.len() <= 1 {
        return Err("Harus tersisa minimal satu provider".to_string());
    }
    config.providers.remove(name);
    if config.default_provider.as_deref() == Some(name) {
        config.default_provider = config.providers.keys().next().cloned();
    }
    config.save().map_err(|e| e.to_string())?;
    *registry = Arc::new(ProviderRegistry::from_config(config).map_err(|e| e.to_string())?);

    if app.provider == name {
        if let Some(next) = config.providers.keys().next().cloned() {
            if let Some(p) = config.provider(&next) {
                app.model = p.model.clone();
            }
            app.provider = next;
        }
    }
    Ok(())
}

/// Muat ulang daftar sesi untuk sidebar.
fn refresh_sessions(app: &mut App, store: &SessionStore) {
    let rows = store.list_sessions_with_preview().unwrap_or_default();
    app.sessions = rows
        .into_iter()
        .map(|(id, time, first)| {
            (id, session_title(&first), time.chars().take(16).collect())
        })
        .collect();
    if let Some(pos) = app.sessions.iter().position(|(id, _, _)| *id == app.session_id) {
        app.sidebar_sel = pos;
    }
}

/// Judul sesi: baris pertama, dipotong 48 karakter.
fn session_title(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(48)
        .collect()
}

/// Jam UTC dalam bentuk HH:MM. Cukup untuk stempel waktu pesan.
fn clock() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    format!("{h:02}:{m:02}")
}

/// Format inline sederhana: **tebal**, `kode`, dan # judul.
fn inline_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    if let Some(rest) = text.strip_prefix("# ") {
        return vec![Span::styled(
            rest.to_string(),
            base.add_modifier(ratatui::style::Modifier::BOLD),
        )];
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '*' && chars.peek() == Some(&'*') {
            chars.next();
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), base));
            }
            let mut inner = String::new();
            while let Some(ch) = chars.next() {
                if ch == '*' && chars.peek() == Some(&'*') {
                    chars.next();
                    break;
                }
                inner.push(ch);
            }
            spans.push(Span::styled(
                inner,
                base.add_modifier(ratatui::style::Modifier::BOLD),
            ));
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
            spans.push(Span::styled(inner, Style::default().fg(theme::WARN)));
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

/// Sidebar daftar sesi di kiri.
fn render_sidebar(f: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        " sesi",
        Style::default().fg(theme::DIM),
    )));
    lines.push(Line::from(""));

    // Jumlah baris yang muat: tinggi dikurangi judul dan baris kosong.
    let visible = (area.height as usize).saturating_sub(2).max(1);
    let total = app.sessions.len();

    // Jaga sesi aktif tetap terlihat, kecuali pengguna sedang menggulir.
    if app.sidebar_follow {
        if let Some(cur) = app.sessions.iter().position(|(id, _, _)| *id == app.session_id) {
            if cur < app.sidebar_offset {
                app.sidebar_offset = cur;
            } else if cur >= app.sidebar_offset + visible {
                app.sidebar_offset = cur + 1 - visible;
            }
        }
    }
    app.sidebar_offset = app.sidebar_offset.min(total.saturating_sub(visible.min(total)));

    for (id, title, _time) in app.sessions.iter().skip(app.sidebar_offset).take(visible) {
        let current = *id == app.session_id;
        let label = if title.trim().is_empty() {
            "(tanpa pesan)"
        } else {
            title
        };
        let text: String = label.chars().take(23).collect();
        if current {
            lines.push(Line::from(vec![
                Span::styled("▌ ", Style::default().fg(theme::accent())),
                Span::styled(text, Style::default().fg(theme::TEXT)),
            ]));
        } else {
            lines.push(Line::from(Span::styled(
                format!("  {text}"),
                Style::default().fg(theme::DIM),
            )));
        }
    }

    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::RIGHT)
                .border_style(Style::default().fg(theme::TRACK)),
        ),
        area,
    );
}

/// Buka sesi: ganti id dan muat riwayatnya ke layar.
fn open_session(app: &mut App, id: &str, store: &SessionStore) {
    if app.running {
        app.push("info", "tunggu agen selesai sebelum berpindah sesi");
        return;
    }
    app.session_id = id.to_string();
    app.sidebar_follow = true;
    app.items.clear();
    app.chat_cache = None;
    app.partial.clear();
    app.scroll_back = 0;
    if let Ok(msgs) = store.get_messages(id) {
        for m in msgs {
            if m.role != "tool" {
                app.push(&m.role, &m.content);
            }
        }
    }
    refresh_sessions(app, store);
}

/// Penggulung tipis di kolom paling kanan area percakapan.
fn draw_scrollbar(f: &mut ratatui::Frame, area: Rect, total: usize, scroll: u16) {
    let h = area.height as usize;
    if h == 0 || total <= h {
        return;
    }
    let thumb = (h * h / total).max(1);
    let max_scroll = total - h;
    let start = (scroll as usize * (h - thumb)) / max_scroll.max(1);

    let buf = f.buffer_mut();
    let x = area.right().saturating_sub(1);
    for row in 0..h {
        let inside = row >= start && row < start + thumb;
        let cell = buf.get_mut(x, area.y + row as u16);
        cell.set_symbol(if inside { "█" } else { "│" });
        cell.set_fg(if inside { theme::DIM } else { theme::TRACK });
    }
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
fn render_chat(f: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let width = area.width as usize;
    let avail = width.saturating_sub(2).max(8);

    // Bungkus ulang hanya bila isi atau lebar berubah.
    let fresh = match &app.chat_cache {
        Some((w, v, _)) => *w != area.width || *v != app.items_version,
        None => true,
    };
    if fresh {
        app.chat_cache = Some((area.width, app.items_version, build_chat_lines(&app.items, avail)));
    }
    let mut lines: Vec<Line> = app
        .chat_cache
        .as_ref()
        .map(|(_, _, l)| l.clone())
        .unwrap_or_default();

    if !app.partial.is_empty() {
        for line in wrap_text(&app.partial, avail) {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(line, Style::default().fg(theme::TEXT)),
            ]));
        }
    }

    let para = Paragraph::new(lines);
    let total = para.line_count(area.width);
    let scroll = scroll_offset(total, area.height as usize, app.scroll_back);
    f.render_widget(para.scroll((scroll, 0)), area);

    // Penggulung di tepi kanan bila isi melebihi tinggi layar.
    if total > area.height as usize && area.height > 0 {
        draw_scrollbar(f, area, total, scroll);
    }
}

/// Susun baris tetap untuk seluruh transkrip.
fn build_chat_lines(items: &[Item], avail: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();

    for item in items {
        if item.role == "assistant" && item.text.trim().is_empty() {
            continue;
        }
        let is_user = item.role == "user";
        let is_plain = is_user || item.role == "assistant";
        let base = if is_plain {
            Style::default().fg(theme::TEXT)
        } else {
            Style::default().fg(theme::DIM)
        };

        let shown: Vec<String> = if item.role == "tool" {
            wrap_text(&item.text, avail).into_iter().take(5).collect()
        } else {
            wrap_text(&item.text, avail)
        };

        let mut in_code = false;
        let mut first = true;
        for line in &shown {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            let mut spans: Vec<Span> = Vec::new();
            if is_user && first {
                spans.push(Span::styled("▌ ", Style::default().fg(theme::accent())));
            } else {
                spans.push(Span::raw("  "));
            }
            if in_code {
                spans.push(Span::styled(
                    line.clone(),
                    Style::default().fg(theme::WARN),
                ));
            } else if is_plain {
                spans.extend(inline_spans(line, base));
            } else {
                spans.push(Span::styled(line.clone(), base));
            }
            lines.push(Line::from(spans));
            first = false;
        }

        if let Some(meta) = &item.meta {
            lines.push(Line::from(Span::styled(
                format!("  {meta}"),
                Style::default().fg(theme::DIM),
            )));
        }
        lines.push(Line::from(""));
    }

    lines
}




/// Entry point TUI.
pub async fn run(
    provider_name: Option<&str>,
    session_id: Option<&str>,
    perms: PermissionMode,
) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_inner(&mut terminal, provider_name, session_id, perms).await;

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture);
    let _ = terminal.show_cursor();
    result
}

async fn run_inner(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    provider_name: Option<&str>,
    session_id: Option<&str>,
    perms: PermissionMode,
) -> Result<()> {
    let mut config = AppConfig::load().context("Gagal memuat konfigurasi")?;
    let mut registry = Arc::new(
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
    app.perms = perms;
    refresh_sessions(&mut app, &sessions);
    for m in sessions.get_messages(&sid)? {
        if m.role != "tool" {
            app.push(&m.role, &m.content);
        }
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<UiEvent>();

    // Server MCP dinyalakan sekali saat TUI mulai, lalu dipakai ulang untuk
    // semua prompt (seperti opencode / Claude Code).
    let mcp_servers = legus_config::load_mcp_servers().unwrap_or_default();
    if !mcp_servers.is_empty() {
        let mcp = app.mcp.clone();
        let tx2 = tx.clone();
        tokio::spawn(async move {
            let mut mgr = mcp.lock().await;
            let statuses = mgr.start_all(&mcp_servers).await;
            let _ = tx2.send(UiEvent::McpStatus(statuses));
        });
    }

    loop {
        app.tick = app.tick.wrapping_add(1);
        // Animasi perlu frame rutin; selain itu gambar hanya saat ada perubahan.
        let animating = app.animations && (app.running || !app.pending_permission.is_empty());
        if app.dirty || animating {
            render(&mut app, terminal)?;
            app.dirty = false;
        }

        if app.quit {
            break;
        }

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) => {
                    if key.kind == KeyEventKind::Press {
                        handle_key(
                            &mut app,
                            key,
                            &tx,
                            &mut registry,
                            &mut config,
                            &tools,
                            &mut sessions,
                        );
                        app.dirty = true;
                    }
                }
                Event::Mouse(me) => {
                    handle_mouse(&mut app, me, &mut sessions);
                    app.dirty = true;
                }
                _ => {}
            }
        }

        while let Ok(ev) = rx.try_recv() {
            app.dirty = true;
            match ev {
                UiEvent::AssistantText(t) => app.partial.push_str(&t),
                UiEvent::Status(s) => app.status = s,
                UiEvent::Usage(u) => app.usage = u,
                UiEvent::McpStatus(list) => {
                    for s in &list {
                        if let Some(existing) =
                            app.mcp_status.iter_mut().find(|(name, _)| *name == s.name)
                        {
                            existing.1 = s.detail.clone();
                        } else {
                            app.mcp_status.push((s.name.clone(), s.detail.clone()));
                        }
                    }
                    if let Some(Modal::Mcp(st)) = app.modals.last_mut() {
                        for s in &list {
                            if let Some(row) = st.items.iter_mut().find(|r| r.0 == s.name) {
                                row.2 = s.detail.clone();
                            }
                        }
                    }
                }
                UiEvent::Models(res) => {
                    if let Some(Modal::ModelPicker(mp)) = app.modals.last_mut() {
                        mp.loading = false;
                        match res {
                            Ok(list) => {
                                mp.models = list;
                                mp.sel = 0;
                            }
                            Err(e) => mp.error = Some(e),
                        }
                    }
                }
                UiEvent::Permission { command, reply } => {
                    app.pending_permission.push_back((command, reply));
                }
                UiEvent::Error(e) => {
                    app.status = e;
                    app.running = false;
                    app.partial.clear();
                }
                UiEvent::Compacted(msgs) => {
                    let sid = app.session_id.clone();
                    let _ = sessions.clear_messages(&sid);
                    for m in &msgs {
                        let _ = sessions.add_message(&sid, &m.role, &m.content);
                    }
                    app.items.clear();
                    app.chat_cache = None;
                    for m in &msgs {
                        if m.role != "system" && m.role != "tool" {
                            app.push(&m.role, &m.content);
                        }
                    }
                    app.partial.clear();
                    app.status = "siap".to_string();
                    app.push("info", &format!("konteks diringkas: {} pesan", msgs.len()));
                }
                UiEvent::Messages(msgs) => {
                    let elapsed = app.started.take().map(|t| t.elapsed());
                    // Simpan ke sesi asal permintaan, bukan sesi yang sedang
                    // dibuka (pengguna bisa berpindah saat agen berjalan).
                    let sid = app
                        .run_session
                        .take()
                        .unwrap_or_else(|| app.session_id.clone());
                    let same = sid == app.session_id;
                    for m in &msgs {
                        let _ = sessions.add_message(&sid, &m.role, &m.content);
                        if same {
                            app.push(&m.role, &m.content);
                        }
                    }
                    if let Some(d) = elapsed {
                        if let Some(it) =
                            app.items.iter_mut().rev().find(|i| i.role == "assistant")
                        {
                            it.meta = Some(format!(
                                "{} · {:.1}s",
                                clock(),
                                d.as_secs_f64()
                            ));
                            app.items_version = app.items_version.wrapping_add(1);
                        }
                    }
                    app.running = false;
                    app.status = "ready".to_string();
                    app.partial.clear();
                    app.scroll_back = 0;
                    if same {
                        refresh_sessions(&mut app, &sessions);
                    }
                }
            }
        }

        // Agen selesai: jalankan prompt berikutnya dari antrean.
        if !app.running {
            if let Some(next) = app.queued.pop_front() {
                app.input = next;
                app.cursor = app.input.len();
                send_prompt(&mut app, &tx, &registry, &config, &tools, &mut sessions);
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
    registry: &mut Arc<ProviderRegistry>,
    config: &mut AppConfig,
    tools: &Arc<legus_tools::ToolRegistry>,
    sessions: &mut SessionStore,
) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // Izin shell lebih dulu.
    if !app.modals.is_empty() {
        handle_modal(app, key, tx, config, registry, sessions, tools);
        return;
    }

    // Izin shell: hanya y/n (esc = tolak). Tombol lain diabaikan.
    if !app.pending_permission.is_empty() {
        let allow = match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => Some(true),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(false),
            _ => None,
        };
        if let Some(allow) = allow {
            if let Some((_, reply)) = app.pending_permission.pop_front() {
                let _ = reply.send(allow);
                app.status = "thinking…".to_string();
            }
        }
        return;
    }

    // Popup mengambil alih seluruh tombol selama terbuka.
    match key.code {
        KeyCode::F(1) => app.modals.push(Modal::Help),
        KeyCode::Char('k') if ctrl => {
            app.modals.push(Modal::Palette(PaletteState::build()))
        }
        KeyCode::Char('b') if ctrl => {
            app.sidebar = !app.sidebar;
            refresh_sessions(app, sessions);
        }
        KeyCode::Char('c') if ctrl => {
            legus_tools::cancel_running();
            app.quit = true;
        }
        KeyCode::Char('d') if ctrl => {
            legus_tools::cancel_running();
            app.quit = true;
        }
        KeyCode::Esc => {
            if app.popup.is_some() {
                app.popup = None;
            } else if app.running {
                // Batalkan agen dan perintah shell yang sedang berjalan.
                legus_tools::cancel_running();
                if let Some(h) = app.task.take() {
                    h.abort();
                }
                // Teks yang sudah di-stream tetap disimpan ke sesi asal.
                let partial = app.partial.trim().to_string();
                if !partial.is_empty() {
                    let sid = app
                        .run_session
                        .clone()
                        .unwrap_or_else(|| app.session_id.clone());
                    let _ = sessions.add_message(&sid, "assistant", &partial);
                    if sid == app.session_id {
                        app.push("assistant", &partial);
                    }
                }
                app.running = false;
                app.started = None;
                app.run_session = None;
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
                if accept_popup(app) {
                    run_command(app, sessions, &*registry, config, tx, tools);
                }
            } else if app.running {
                // Simpan untuk dijalankan setelah agen selesai.
                let text = app.input.trim().to_string();
                if !text.is_empty() {
                    app.queued.push_back(text);
                    app.reset_input();
                    app.push("info", "prompt masuk antrean");
                }
            } else if app.input.trim_start().starts_with('/') {
                run_command(app, sessions, &*registry, config, tx, tools);
            } else if !app.input.trim().is_empty() {
                send_prompt(app, tx, &*registry, config, tools, sessions);
            }
        }
        KeyCode::Tab => {
            if app.popup.is_some() {
                if accept_popup(app) {
                    run_command(app, sessions, &*registry, config, tx, tools);
                }
            } else if !app.running {
                app.mode = match app.mode {
                    AgentMode::Build => AgentMode::Plan,
                    AgentMode::Plan => AgentMode::Build,
                };
                app.push(
                    "info",
                    match app.mode {
                        AgentMode::Plan => "mode plan: hanya membaca",
                        AgentMode::Build => "mode build: boleh mengubah berkas",
                    },
                );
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

/// Tombol mouse: roda menggulir percakapan, klik sidebar membuka sesi.
fn handle_mouse(
    app: &mut App,
    me: crossterm::event::MouseEvent,
    sessions: &mut SessionStore,
) {
    use crossterm::event::{MouseButton, MouseEventKind};
    if !app.modals.is_empty() {
        return;
    }

    // Kursor di atas sidebar?
    let over_sidebar = app.sidebar && me.column < 28;

    match me.kind {
        MouseEventKind::ScrollUp => {
            if over_sidebar {
                app.sidebar_follow = false;
                app.sidebar_offset = app.sidebar_offset.saturating_sub(3);
            } else {
                app.scroll_back = app.scroll_back.saturating_add(3);
            }
        }
        MouseEventKind::ScrollDown => {
            if over_sidebar {
                app.sidebar_follow = false;
                app.sidebar_offset = app.sidebar_offset.saturating_add(3);
            } else {
                app.scroll_back = app.scroll_back.saturating_sub(3);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if over_sidebar && me.row >= 2 {
                // Baris 0 judul, baris 1 kosong, daftar mulai baris 2.
                let idx = app.sidebar_offset + (me.row - 2) as usize;
                if let Some((id, _, _)) = app.sessions.get(idx).cloned() {
                    open_session(app, &id, sessions);
                } else {
                    app.push("info", "baris sesi kosong");
                }
            }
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

fn accept_popup(app: &mut App) -> bool {
    let Some(popup) = app.popup.take() else { return false };
    let Some(choice) = popup.items.get(popup.selected).cloned() else {
        return false;
    };
    match popup.kind {
        PopupKind::Command => {
            app.reset_input();
            app.input = choice;
            app.cursor = app.input.len();
            return true;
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
    false
}

fn run_command(
    app: &mut App,
    sessions: &mut SessionStore,
    registry: &Arc<ProviderRegistry>,
    config: &AppConfig,
    tx: &mpsc::UnboundedSender<UiEvent>,
    tools: &Arc<legus_tools::ToolRegistry>,
) {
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
            app.chat_cache = None;
            let _ = sessions.clear_messages(&app.session_id);
            app.push("info", "riwayat dibersihkan");
        }
        "/sessions" => {
            let rows = sessions.list_sessions_with_preview().unwrap_or_default();
            let items: Vec<(String, String, String)> = rows
                .into_iter()
                .map(|(id, time, first)| {
                    (id, session_title(&first), time.chars().take(16).collect())
                })
                .collect();
            app.modals.push(Modal::Sessions(SessionList { items, sel: 0 }));
        }
        "/new" => {
            app.items.clear();
            app.chat_cache = None;
            app.session_id = Uuid::new_v4().to_string();
            let _ = sessions.ensure_session(&app.session_id);
            app.push("info", "sesi baru");
        }
        "/model" => {
            if arg.is_empty() {
                app.push("info", &format!("provider aktif: {}", app.provider));
            } else if registry.get(arg).is_some() {
                app.provider = arg.to_string();
                if let Some(p) = config.provider(arg) {
                    app.model = p.model.clone();
                }
                app.push("info", &format!("provider diganti ke {arg}"));
            } else {
                app.push("info", &format!("provider '{arg}' tidak dikenal"));
            }
        }
        "/settings" => {
            app.modals
                .push(Modal::Settings(SettingsState::build(app, config)));
        }
        "/status" => {
            let mcp_count = legus_config::load_mcp_servers()
                .map(|m| m.len())
                .unwrap_or(0);
            let info = format!(
                "provider : {}\nmodel    : {}\ntool     : {}\nmcp      : {} server\nsesi     : {}\ntoken    : {}\ndirektori: {}",
                app.provider, app.model, app.tools, mcp_count, app.session_id, app.usage.total(), app.cwd
            );
            app.push("info", &info);
        }
        "/mcp" => {
            let servers = legus_config::load_mcp_servers().unwrap_or_default();
            let mut st = mcp_state_from(servers);
            for row in &mut st.items {
                if let Some((_, status)) = app.mcp_status.iter().find(|(name, _)| *name == row.0) {
                    row.2 = status.clone();
                }
            }
            app.modals.push(Modal::Mcp(st));
        }
        "/mode" => {
            if arg.is_empty() {
                app.push("info", &format!("preset izin: {}", app.perms.name()));
            } else if let Some(p) = PermissionMode::parse(arg) {
                app.perms = p;
                app.push("info", &format!("preset izin: {}", p.name()));
            } else {
                app.push("info", "preset tidak dikenal. Pilih breeze, gale, atau hurricane.");
            }
        }
        "/rewind" => match sessions.rewind(&app.session_id) {
            Ok(Some(n)) => {
                let id = app.session_id.clone();
                open_session(app, &id, sessions);
                app.push("info", &format!("kembali ke titik balik: {n} pesan dihapus"));
            }
            Ok(None) => app.push("info", "belum ada titik balik di sesi ini"),
            Err(e) => app.push("info", &format!("{e}")),
        },
        "/init" => match init_agents_md() {
            Ok(msg) => app.push("info", &msg),
            Err(e) => app.push("info", &e),
        },
        "/todos" => {
            let text = std::fs::read_to_string(".legus/todos.json").unwrap_or_default();
            match serde_json::from_str::<Vec<serde_json::Value>>(&text) {
                Ok(items) if !items.is_empty() => {
                    let mut out = String::from("daftar tugas:\n");
                    for it in items {
                        let status = it.get("status").and_then(|v| v.as_str()).unwrap_or("?");
                        let task = it.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let mark = match status {
                            "done" => "✓",
                            "doing" => "▶",
                            _ => "·",
                        };
                        out.push_str(&format!("  {mark} {task}\n"));
                    }
                    app.push("info", out.trim_end());
                }
                _ => app.push("info", "belum ada tugas"),
            }
        }
        "/compact" => {
            if app.running {
                app.push("info", "tunggu agen selesai sebelum meringkas");
            } else {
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
                if history.len() < 4 {
                    app.push("info", "riwayat terlalu pendek untuk diringkas");
                } else {
                    let registry2 = registry.clone();
                    let config2 = config.clone();
                    let provider = app.provider.clone();
                    let tx2 = tx.clone();
                    app.status = "meringkas…".to_string();
                    tokio::spawn(async move {
                        match legus_runtime::compact_messages(
                            Some(&provider),
                            &registry2,
                            &config2,
                            history,
                        )
                        .await
                        {
                            Ok(msgs) => {
                                let _ = tx2.send(UiEvent::Compacted(msgs));
                            }
                            Err(e) => {
                                let _ = tx2.send(UiEvent::Status(format!("compact gagal: {e}")));
                            }
                        }
                    });
                }
            }
        }
        "/stats" => {
            let count = sessions.message_count(&app.session_id).unwrap_or(0);
            app.push(
                "info",
                &format!(
                    "sesi     : {}\npesan    : {}\ntoken    : {} (masuk {} / keluar {})\nbiaya    : ${:.4}\nprovider : {}\nmodel    : {}",
                    app.session_id,
                    count,
                    app.usage.total(),
                    app.usage.prompt_tokens,
                    app.usage.completion_tokens,
                    app.usage.cost_usd,
                    app.provider,
                    app.model
                ),
            );
        }
        "/undo" => match legus_tools::undo_last() {
            Ok(m) => app.push("info", &m),
            Err(e) => app.push("info", &format!("{e}")),
        },
        other => {
            // Perintah khusus `.legus/commands/<nama>.md`: isinya jadi prompt.
            if let Some(c) = legus_config::load_custom_commands()
                .into_iter()
                .find(|c| c.name == other)
            {
                let prompt = if arg.is_empty() {
                    c.body
                } else {
                    format!("{}\n\n{}", c.body.trim_end(), arg)
                };
                app.input = prompt;
                app.cursor = app.input.len();
                return send_prompt(app, tx, registry, config, tools, sessions);
            }
            app.push("info", &format!("perintah tidak dikenal: {other}"));
        }
    }
    app.reset_input();
}

/// Tulis AGENTS.md awal bila belum ada.
fn init_agents_md() -> Result<String, String> {
    let path = std::path::Path::new("AGENTS.md");
    if path.exists() {
        return Err("AGENTS.md sudah ada; tidak ditimpa".to_string());
    }
    let body = agents_md(std::path::Path::new("."))?;
    std::fs::write(path, body).map_err(|e| format!("Gagal menulis AGENTS.md: {e}"))?;
    Ok("AGENTS.md dibuat; sunting sesuai kebutuhan".to_string())
}

/// Susun isi AGENTS.md dari daftar isi folder kerja.
fn agents_md(root: &std::path::Path) -> Result<String, String> {
    let mut entries: Vec<String> = std::fs::read_dir(root)
        .map_err(|e| format!("Gagal membaca direktori: {e}"))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    entries.sort();

    let mut out = String::from("# Aturan proyek\n\n");
    out.push_str("Berkas ini dibaca otomatis sebagai bagian system prompt.\n\n");
    out.push_str("## Struktur\n\n");
    for name in entries.iter().take(20) {
        out.push_str(&format!("- `{name}`\n"));
    }

    out.push_str("\n## Perintah\n\n");
    let mut found = false;
    if root.join("Cargo.toml").exists() {
        out.push_str("- Build: `cargo build`\n- Test: `cargo test`\n");
        found = true;
    }
    if root.join("package.json").exists() {
        out.push_str("- Install: `npm install`\n- Test: `npm test`\n");
        found = true;
    }
    if root.join("Makefile").exists() {
        out.push_str("- Build: `make`\n");
        found = true;
    }
    if !found {
        out.push_str("- (isi perintah build dan test proyek)\n");
    }
    Ok(out)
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

    let _ = sessions.checkpoint(&app.session_id);
    app.reset_input();
    app.push("user", &prompt);
    let _ = sessions.add_message(&app.session_id, "user", &prompt);

    app.started = Some(std::time::Instant::now());
    app.run_session = Some(app.session_id.clone());
    app.running = true;
    app.status = "thinking…".to_string();
    app.partial.clear();
    app.scroll_back = 0;

    let tx2 = tx.clone();
    let registry2 = registry.clone();
    let tools2 = tools.clone();
    let config2 = config.clone();
    let provider = app.provider.clone();
    let mode = app.mode;
    let perms = app.perms;
    let mcp = app.mcp.clone();
    let lsp = app.lsp.clone();

    app.task = Some(tokio::spawn(async move {
        match run_agent_with(
            &prompt,
            Some(&provider),
            &registry2,
            &config2,
            history,
            &tools2,
            Some(tx2.clone()),
            perms,
            mode,
            Some(&mcp),
            Some(&lsp),
            0,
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
    fn test_inline_spans_handles_bold_and_code() {
        let spans = inline_spans("halo **dunia** dan `kode`", Style::default());
        let text: String = spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains("dunia"));
        assert!(text.contains("kode"));
        assert!(!text.contains("**"));
        assert!(!text.contains('`'));
    }

    #[test]
    fn test_mcp_state_from_sorts_and_formats_transport() {
        use legus_config::McpServerConfig;
        let mut map = std::collections::HashMap::new();
        map.insert(
            "zeta".to_string(),
            McpServerConfig {
                command: Some("npx".to_string()),
                args: vec!["-y".to_string(), "srv".to_string()],
                env: Default::default(),
                url: None,
                headers: Default::default(),
            },
        );
        map.insert(
            "alpha".to_string(),
            McpServerConfig {
                command: None,
                args: vec![],
                env: Default::default(),
                url: Some("https://x/mcp".to_string()),
                headers: Default::default(),
            },
        );
        let st = mcp_state_from(map);
        assert_eq!(st.items[0].0, "alpha");
        assert_eq!(st.items[0].1, "http  https://x/mcp");
        assert_eq!(st.items[0].2, "memeriksa…");
        assert_eq!(st.items[1].0, "zeta");
        assert_eq!(st.items[1].1, "stdio  npx -y srv");
    }

    #[test]
    fn test_clock_format() {
        let c = clock();
        assert_eq!(c.len(), 5);
        assert_eq!(&c[2..3], ":");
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

    #[test]
    fn test_agents_md_lists_entries_and_commands() {
        let dir = std::env::temp_dir().join(format!("legus_init_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]").unwrap();

        let out = agents_md(&dir).unwrap();
        assert!(out.contains("`Cargo.toml`"), "isi folder ikut tercatat");
        assert!(out.contains("`src`"));
        assert!(out.contains("cargo test"), "perintah terdeteksi");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
