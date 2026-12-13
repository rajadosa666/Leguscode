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
use legus_tools::ToolRegistry;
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

    fn clear_input(&mut self) {
        self.input.clear();
        self.cursor_pos = 0;
    }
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
        f.render_widget(messages, chunks[1]);

        // Input bar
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
            Span::raw("/commands  "),
            Span::styled(
                "↑ history",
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
                    " connected to Legus • v2.4.104  •  {} ",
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

    let result = (|| -> Result<()> {
        let config = AppConfig::load().context("Gagal memuat konfigurasi")?;
        let registry =
            ProviderRegistry::from_config(&config).context("Gagal menginisialisasi provider")?;
        let mut session_store =
            SessionStore::open(&PathBuf::from("legus.db")).context("Gagal membuka database sesi")?;
        let tool_registry = Arc::new(default_tool_registry());
        let registry = Arc::new(registry);

        let rt = tokio::runtime::Runtime::new().context("Gagal membuat runtime tokio")?;

        let pname = provider_name
            .unwrap_or_else(|| registry.default(&config).map(|p| p.name()).unwrap_or("default"));
        let sid: String = session_id
            .map(|s| s.to_string())
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let mut app = App::new(&pname, &sid);

        // Muat pesan dari sesi yang ada
        let existing = session_store.get_messages(&sid)?;
        for m in &existing {
            app.push_message(&m.role, &m.content);
        }

        rt.block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<UiEvent>();

            loop {
                // Poll event keyboard
                if event::poll(Duration::from_millis(50))? {
                    if let Event::Key(key) = event::read()? {
                        if key.kind != KeyEventKind::Press {
                            continue;
                        }

                        match key.code {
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
                            KeyCode::Enter => {
                                let prompt = app.input.trim().to_string();
                                if !prompt.is_empty() && !app.agent_running {
                                    app.push_message("user", &prompt);
                                    app.agent_running = true;
                                    app.status = "thinking...".to_string();
                                    app.assistant_partial.clear();

                                    let tx_clone = tx.clone();
                                    let prompt_clone = prompt.clone();
                                    let provider_name_clone = app.provider_name.clone();
                                    let registry_clone = registry.clone();
                                    let tool_registry_clone = tool_registry.clone();
                                    let config_clone = config.clone();

                                    // Kumpulkan pesan saat ini untuk dikirim ke agent
                                    let current_messages: Vec<Message> = app
                                        .messages
                                        .iter()
                                        .map(|(role, content)| Message {
                                            role: role.clone(),
                                            content: content.clone(),
                                        })
                                        .collect();

                                    let tx_done = tx_clone.clone();
                                    tokio::spawn(async move {
                                        let Ok((final_text, all_messages)) = run_agent(
                                            &prompt_clone,
                                            Some(&provider_name_clone),
                                            &*registry_clone,
                                            &config_clone,
                                            current_messages,
                                            &*tool_registry_clone,
                                            Some(tx_clone),
                                        )
                                        .await else {
                                            let _ = tx_done.send(UiEvent::Done);
                                            return;
                                        };

                                        // Kirim semua pesan baru sebagai event akhir
                                        let new_messages: Vec<Message> = all_messages
                                            .into_iter()
                                            .skip_while(|m| m.role != "user")
                                            .skip(1) // lewati user prompt yang sudah ada
                                            .collect();

                                        let _ = tx_done.send(UiEvent::Done);
                                        let _ = tx_done.send(UiEvent::AssistantText(format!(
                                            "__LEGUS_INTERNAL_MESSAGES__:{:?}",
                                            serde_json::to_string(&new_messages).unwrap()
                                        )));
                                        let _ = final_text;
                                    });
                                }
                            }
                            KeyCode::Esc | KeyCode::Char('c')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                break;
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
                            if text.starts_with("__LEGUS_INTERNAL_MESSAGES__:") {
                                // Event akhir: simpan pesan baru ke sesi dan tampilan
                                let json = text.trim_start_matches("__LEGUS_INTERNAL_MESSAGES__:");
                                if let Ok(new_messages) = serde_json::from_str::<Vec<Message>>(json)
                                {
                                    for m in &new_messages {
                                        let _ = session_store.add_message(
                                            &app.session_id,
                                            &m.role,
                                            &m.content,
                                        );
                                        app.push_message(&m.role, &m.content);
                                    }
                                }
                                app.agent_running = false;
                                app.status = "ready".to_string();
                                app.assistant_partial.clear();
                            } else {
                                app.append_assistant_partial(&text);
                            }
                        }
                        UiEvent::Status(s) => {
                            app.status = s;
                        }
                        UiEvent::Done => {
                            // Finalisasi: teks partial sudah dikumpulkan, jadi sebagai pesan asisten
                            let partial = app.assistant_partial.clone();
                            if !partial.is_empty() {
                                app.push_message("assistant", &partial);
                                let _ = session_store.add_message(
                                    &app.session_id,
                                    "assistant",
                                    &partial,
                                );
                                app.assistant_partial.clear();
                            }
                            app.agent_running = false;
                            app.status = "ready".to_string();
                        }
                    }
                }

                render(&app, &mut terminal)?;
            }
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    })();

    // Restore terminal
    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture);
    let _ = terminal.show_cursor();

    result
}
