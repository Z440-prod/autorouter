//! AutoRouter Fusion terminal frontend (Ratatui + Crossterm).
mod app;
mod backend;
mod composer;
mod md;
mod theme;
mod ui;

use ratatui::crossterm::event::{self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyEventKind};
use ratatui::crossterm::execute;
use std::io::stdout;
use std::time::Duration;

fn main() {
    if std::env::args().any(|a| a == "--version") {
        println!("autorouter-tui {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let be = match backend::Backend::spawn() {
        Ok(b) => Some(b),
        Err(e) => {
            eprintln!("{e}");
            None
        }
    };
    let mut app = app::App::new(be);
    let mut terminal = ratatui::init();
    let _ = execute!(stdout(), EnableBracketedPaste, EnableMouseCapture);
    let result = run(&mut terminal, &mut app);
    let _ = execute!(stdout(), DisableBracketedPaste, DisableMouseCapture);
    ratatui::restore();
    app.shutdown();
    if let Err(e) = result {
        eprintln!("autorouter-tui: {e}");
        std::process::exit(1);
    }
    // Tell the launcher which fallback, if any, the user asked for (exit code 10 native, 11 classic).
    match app.exec.as_deref() {
        Some("native") => std::process::exit(10),
        Some("classic") => std::process::exit(11),
        _ => {}
    }
}

fn run(terminal: &mut ratatui::DefaultTerminal, app: &mut app::App) -> std::io::Result<()> {
    loop {
        app.pump();
        app.tick();
        terminal.draw(|f| ui::draw(f, app))?;
        if app.quit {
            return Ok(());
        }
        if event::poll(Duration::from_millis(60))? {
            loop {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => app.on_key(k),
                    Event::Paste(s) => app.paste(&s),
                    Event::Mouse(m) => app.on_mouse(m.kind),
                    Event::Resize(_, _) => {}
                    _ => {}
                }
                if app.quit || !event::poll(Duration::from_millis(0))? {
                    break;
                }
            }
        }
    }
}
