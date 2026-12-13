use anyhow::{Context, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use legus_config::AppConfig;
use legus_provider::Message;
use legus_provider::ProviderRegistry;
use legus_runtime::{default_tool_registry, run_agent, UiEvent};
use legus_session::SessionStore;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Terminal;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Status aplikasi TUI.
struct App {
    messages: Vec<(String, String)>,
    input: String,
    cursor_pos: usize,
    provider_name: String,
    session_id: String,
    status: String,
    assistant_partial: String,
    /// Berapa baris digulir ke atas dari dasar. 0 berarti mengikuti pesan terbaru.
    scroll_back: u16,
    /// Pemakaian token kumulatif untuk ditampilkan di status bar.
    usage: legus_provider::Usage,
    /// Permintaan izin yang menunggu jawaban user: (perintah, kanal balasan).
    pending_permission: Option<(String, tokio::sync::oneshot::Sender<bool>)>,
    agent_running: bool,
}

impl App {
    fn new(provider_name: &str, session_id: &str) -> Self {
        Self {
            messages: Vec::new(),
            input: String::new(),
            cursor_pos: 0,
            provider_name: provider_name.to_string(),
            session_id: session_id.to_string(),
            status: "ready".to_string(),
            assistant_partial: String::new(),
            scroll_back: 0,
            usage: legus_provider::Usage::default(),
            pending_permission: None,
            agent_running: false,
        }
    }

    fn push_message(&mut self, role: &str, content: &str) {
        self.messages.push((role.to_string(), content.to_string()));
    }

    fn append_assistant_partial(&mut self, text: &str) {
        self.assistant_partial.push_str(text);
    }

    fn input_char(&mut self, c: char) {
        self.input.insert(self.cursor_pos, c);
        self.cursor_pos += 1;
    }

    fn delete_char(&mut self) {
        if self.cursor_pos > 0 {
            self.cursor_pos -= 1;
            self.input.remove(self.cursor_pos);
        }
    }

    fn move_left(&mut self) {
        if self.cursor_pos > 0 {
            self.cursor_pos -= 1;
        }
    }

    fn move_right(&mut self) {
        if self.cursor_pos < self.input.len() {
            self.cursor_pos += 1;
        }
    }
}

/// Ambil pesan baru untuk ditampilkan/di-simpan dari hasil agent.
///
/// Membuang system prompt, pesan yang sudah ada sebelumnya, dan prompt user
/// yang sudah ditampilkan saat Enter ditekan.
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

/// Render seluruh layar TUI.
fn render(
    app: &App,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<()> {
    terminal.draw(|f| {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // header
                Constraint::Min(1),    // messages
                Constraint::Length(3), // input bar
                Constraint::Length(1), // meta row
                Constraint::Length(1), // shortcuts
                Constraint::Length(1), // status bar
            ])
            .split(f.size());

        // Header: logo + TERMINAL
        let header = Paragraph::new(vec![Line::from(vec![
            Span::styled(
                " Legus",
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                "TERMINAL",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
        ])])
        .block(Block::default().borders(Borders::ALL));
        f.render_widget(header, chunks[0]);

        // Messages area: riwayat + pesan asisten yang sedang di-stream
        let mut text_lines: Vec<Line> = Vec::new();
        for (role, content) in &app.messages {
            let role_style = match role.as_str() {
                "user" => Style::default().fg(Color::Cyan),
                "assistant" => Style::default().fg(Color::Green),
                "tool" => Style::default().fg(Color::Yellow),
                "info" => Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
                _ => Style::default(),
            };
            text_lines.push(Line::from(Span::styled(
                format!("{} > ", role),
                role_style,
            )));
            text_lines.push(Line::from(Span::raw(content.as_str())));
            text_lines.push(Line::from(""));
        }

        // Tampilkan teks asisten yang sedang di-stream dengan kursor berkedip
        if app.agent_running && !app.assistant_partial.is_empty() {
            let cursor = if app.status == "thinking..." { "▋" } else { " " };
            text_lines.push(Line::from(Span::styled(
                "assistant > ",
                Style::default().fg(Color::Green),
            )));
            text_lines.push(Line::from(Span::raw(format!(
                "{}{}",
                app.assistant_partial, cursor
            ))));
            text_lines.push(Line::from(""));
        }

        let messages = Paragraph::new(text_lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Conversation"),
            )
            .wrap(Wrap { trim: false });

        // Gulir ke bawah agar pesan terbaru selalu terlihat.
        let inner_w = chunks[1].width.saturating_sub(2);
        let inner_h = chunks[1].height.saturating_sub(2) as usize;
        let line_count = messages.line_count(inner_w);
        let scroll = scroll_offset(line_count, inner_h, app.scroll_back);
        f.render_widget(messages.scroll((scroll, 0)), chunks[1]);

        // Input bar, atau prompt izin bila agent menunggu konfirmasi.
        if let Some((cmd, _)) = &app.pending_permission {
            let ask = Paragraph::new(Line::from(vec![
                Span::styled("y", Style::default().fg(Color::Green)),
                Span::raw(" jalankan  "),
                Span::styled("n", Style::default().fg(Color::Red)),
                Span::raw(" tolak"),
            ]))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(format!(" izin shell? {cmd} ")),
            );
            f.render_widget(ask, chunks[2]);
        } else {
            let input_paragraph = Paragraph::new(app.input.as_str()).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" describe a task... [{}] ", app.provider_name)),
            );
            f.render_widget(input_paragraph, chunks[2]);

            // Cursor position inside input bar
            let input_x = chunks[2].x + 2 + app.cursor_pos as u16;
            f.set_cursor(
                input_x.min(chunks[2].x + chunks[2].width.saturating_sub(2)),
                chunks[2].y + 1,
            );
        }

        // Meta row: tags + mode
        let meta = Paragraph::new(vec![Line::from(vec![
            Span::styled("saffron", Style::default().fg(Color::Green)),
            Span::raw("  •  "),
            Span::styled(
                "agents",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
            Span::raw("  •  "),
            Span::styled(
                "auto_review",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
            Span::raw("      "),
            Span::styled(
                "standard",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
            Span::raw("  •  "),
            Span::styled(
                "effort high",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
        ])])
        .block(Block::default().borders(Borders::NONE));
        f.render_widget(meta, chunks[3]);

        // Shortcuts
        let shortcuts = Paragraph::new(vec![Line::from(vec![
            Span::raw("/help  "),
            Span::styled(
                "PgUp/PgDn scroll",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
            Span::raw("  "),
            Span::styled(
                "/keys shortcuts",
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
        ])])
        .block(Block::default().borders(Borders::NONE));
        f.render_widget(shortcuts, chunks[4]);

        // Status bar
        let status = Paragraph::new(vec![Line::from(vec![
            Span::raw(format!(" ~/{}  ", app.session_id)),
            Span::styled(
                format!(
                    " {} tok • {} ",
                    app.usage.total(),
                    app.status
                ),
                Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
            ),
        ])])
        .block(Block::default().borders(Borders::NONE));
        f.render_widget(status, chunks[5]);
    })?;

    Ok(())
}

/// Entry point TUI. Dipanggil dari CLI.
pub async fn run(provider_name: Option<&str>, session_id: Option<&str>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = (async || -> Result<()> {
        let config = AppConfig::load().context("Gagal memuat konfigurasi")?;
        let registry =
            ProviderRegistry::from_config(&config).context("Gagal menginisialisasi provider")?;
        let mut session_store =
            SessionStore::open(&PathBuf::from("legus.db")).context("Gagal membuka database sesi")?;
        let tool_registry = Arc::new(default_tool_registry());
        let registry = Arc::new(registry);


        let pname = provider_name
            .unwrap_or_else(|| registry.default(&config).map(|p| p.name()).unwrap_or("default"));
        let sid: String = session_id
            .map(|s| s.to_string())
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let mut app = App::new(&pname, &sid);

        // Pastikan baris sesi ada sebelum menyimpan pesan (foreign key).
        session_store.ensure_session(&sid)?;

        // Muat pesan dari sesi yang ada
        let existing = session_store.get_messages(&sid)?;
        for m in &existing {
            app.push_message(&m.role, &m.content);
        }

        (async {
            let (tx, mut rx) = mpsc::unbounded_channel::<UiEvent>();

            loop {
                // Poll event keyboard
                if event::poll(Duration::from_millis(50))? {
                    if let Event::Key(key) = event::read()? {
                        if key.kind != KeyEventKind::Press {
                            continue;
                        }

                        // Saat menunggu izin, hanya y/n yang berlaku.
                        if let Some((_, reply)) = app.pending_permission.take() {
                            let allowed = matches!(
                                key.code,
                                KeyCode::Char('y') | KeyCode::Char('Y')
                            );
                            let _ = reply.send(allowed);
                            app.status = "thinking...".to_string();
                            continue;
                        }

                        match key.code {
                            KeyCode::Char('c')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                break;
                            }
                            KeyCode::Char(c) => {
                                app.input_char(c);
                            }
                            KeyCode::Backspace => {
                                app.delete_char();
                            }
                            KeyCode::Left => {
                                app.move_left();
                            }
                            KeyCode::Right => {
                                app.move_right();
                            }
                            KeyCode::PageUp => {
                                app.scroll_back = app.scroll_back.saturating_add(10);
                            }
                            KeyCode::PageDown => {
                                app.scroll_back = app.scroll_back.saturating_sub(10);
                            }
                            KeyCode::Home => {
                                app.scroll_back = u16::MAX;
                            }
                            KeyCode::End => {
                                app.scroll_back = 0;
                            }
                            KeyCode::Enter => {
                                let prompt = app.input.trim().to_string();

                                // Slash command ditangani lokal, tidak dikirim ke model.
                                if prompt.starts_with('/') {
                                    app.input.clear();
                                    app.cursor_pos = 0;
                                    match prompt.split_whitespace().next().unwrap_or("") {
                                        "/help" => app.push_message(
                                            "info",
                                            "Perintah: /help /clear /model <nama> /quit",
                                        ),
                                        "/clear" => {
                                            app.messages.clear();
                                            let _ = session_store.clear_messages(&app.session_id);
                                            app.push_message("info", "Riwayat dibersihkan.");
                                        }
                                        "/model" => {
                                            let name =
                                                prompt.split_whitespace().nth(1).unwrap_or("");
                                            if name.is_empty() {
                                                app.push_message(
                                                    "info",
                                                    &format!("Provider aktif: {}", app.provider_name),
                                                );
                                            } else if registry.get(name).is_some() {
                                                app.provider_name = name.to_string();
                                                app.push_message(
                                                    "info",
                                                    &format!("Provider diganti ke {name}"),
                                                );
                                            } else {
                                                app.push_message(
                                                    "info",
                                                    &format!("Provider '{name}' tidak dikenal"),
                                                );
                                            }
                                        }
                                        "/quit" | "/exit" => break,
                                        other => app.push_message(
                                            "info",
                                            &format!("Perintah tidak dikenal: {other}. Coba /help"),
                                        ),
                                    }
                                    continue;
                                }

                                if !prompt.is_empty() && !app.agent_running {
                                    app.push_message("user", &prompt);
                                    // Simpan pesan user sekarang; hasil agent nanti
                                    // hanya membawa pesan setelah prompt ini.
                                    let _ = session_store.add_message(
                                        &app.session_id,
                                        "user",
                                        &prompt,
                                    );
                                    // Kosongkan input setelah dikirim.
                                    app.input.clear();
                                    app.cursor_pos = 0;
                                    app.agent_running = true;
                                    app.status = "thinking...".to_string();
                                    app.assistant_partial.clear();
                                    app.scroll_back = 0;

                                    let tx_clone = tx.clone();
                                    let prompt_clone = prompt.clone();
                                    let provider_name_clone = app.provider_name.clone();
                                    let registry_clone = registry.clone();
                                    let tool_registry_clone = tool_registry.clone();
                                    let config_clone = config.clone();

                                    // Kumpulkan pesan saat ini untuk dikirim ke agent
                                    // Hanya putar ulang percakapan teks; pesan tool dan
                                    // assistant kosong tidak dapat direkonstruksi.
                                    let current_messages: Vec<Message> = app
                                        .messages
                                        .iter()
                                        .filter(|(role, content)| {
                                            role != "tool"
                                                && !(role == "assistant" && content.trim().is_empty())
                                        })
                                        .map(|(role, content)| match role.as_str() {
                                            "user" => Message::user(content),
                                            "assistant" => Message::assistant(content),
                                            _ => Message::system(content),
                                        })
                                        .collect();

                                    let existing_count = current_messages.len();
                                    let tx_done = tx_clone.clone();
                                    tokio::spawn(async move {
                                        match run_agent(
                                            &prompt_clone,
                                            Some(&provider_name_clone),
                                            &*registry_clone,
                                            &config_clone,
                                            current_messages,
                                            &*tool_registry_clone,
                                            Some(tx_clone),
                                            false,
                                        )
                                        .await
                                        {
                                            Ok((_, all_messages, _)) => {
                                                // Buang system prompt dan prompt user
                                                // yang sudah disimpan/ditampilkan,
                                                // sisakan hanya balasan baru.
                                                let new_msgs =
                                                    new_messages_since(all_messages, existing_count);
                                                let _ = tx_done.send(UiEvent::Messages(new_msgs));
                                            }
                                            Err(e) => {
                                                let _ = tx_done.send(UiEvent::Error(format!(
                                                    "Agent error: {e}"
                                                )));
                                            }
                                        }
                                    });
                                }
                            }
                            KeyCode::Esc => break,
                            _ => {}
                        }
                    }
                }

                // Poll channel dari agent
                while let Ok(event) = rx.try_recv() {
                    match event {
                        UiEvent::AssistantText(text) => {
                            app.append_assistant_partial(&text);
                        }
                        UiEvent::Status(s) => {
                            app.status = s;
                        }
                        UiEvent::Messages(msgs) => {
                            for m in &msgs {
                                let _ = session_store.add_message(
                                    &app.session_id,
                                    &m.role,
                                    &m.content,
                                );
                                app.push_message(&m.role, &m.content);
                            }
                            app.agent_running = false;
                            app.status = "ready".to_string();
                            app.assistant_partial.clear();
                            app.scroll_back = 0;
                        }
                        UiEvent::Usage(u) => {
                            app.usage = u;
                        }
                        UiEvent::Permission { command, reply } => {
                            app.status = "menunggu izin".to_string();
                            app.pending_permission = Some((command, reply));
                        }
                        UiEvent::Error(s) => {
                            app.status = s;
                            app.agent_running = false;
                            app.assistant_partial.clear();
                        }
                    }
                }

                render(&app, &mut terminal)?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await?;
        Ok(())
    })().await;

    // Restore terminal
    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture);
    let _ = terminal.show_cursor();

    result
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
        // Riwayat lama berisi 2 pesan. Agent menambah system + user + assistant.
        let all = vec![
            msg("system", "sys"),
            msg("user", "lama1"),
            msg("assistant", "lama2"),
            msg("user", "baru"),
            msg("assistant", "jawaban"),
        ];
        let out = new_messages_since(all, 2);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].role, "assistant");
        assert_eq!(out[0].content, "jawaban");
    }

    #[test]
    fn test_new_messages_without_history() {
        let all = vec![
            msg("system", "sys"),
            msg("user", "halo"),
            msg("assistant", "hai"),
        ];
        let out = new_messages_since(all, 0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].content, "hai");
    }

    #[test]
    fn test_new_messages_keeps_tool_results() {
        let all = vec![
            msg("system", "sys"),
            msg("user", "baca"),
            msg("tool", "isi file"),
            msg("assistant", "selesai"),
        ];
        let out = new_messages_since(all, 0);
        let roles: Vec<&str> = out.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["tool", "assistant"]);
    }

    #[test]
    fn test_scroll_offset_follows_bottom_by_default() {
        // back = 0 berarti menampilkan bagian paling bawah.
        assert_eq!(scroll_offset(100, 20, 0), 80);
    }

    #[test]
    fn test_scroll_offset_moves_up() {
        assert_eq!(scroll_offset(100, 20, 5), 75);
    }

    #[test]
    fn test_scroll_offset_clamps_at_top() {
        // back melebihi isi tidak boleh menghasilkan offset negatif.
        assert_eq!(scroll_offset(100, 20, u16::MAX), 0);
    }

    #[test]
    fn test_scroll_offset_short_content() {
        // Konten lebih pendek dari layar: tidak ada gulir.
        assert_eq!(scroll_offset(5, 20, 0), 0);
        assert_eq!(scroll_offset(5, 20, 10), 0);
    }
}
