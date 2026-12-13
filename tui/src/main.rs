//! AutoRouter Fusion terminal frontend (Ratatui + Crossterm).
mod app;
mod backend;
mod composer;
mod md;
mod theme;
mod ui;

use futures_util::StreamExt;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyEventKind,
};
use ratatui::crossterm::execute;
use std::io::stdout;
use std::time::Instant;

#[tokio::main(flavor = "current_thread")]
async fn main() {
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
    let result = run(&mut terminal, &mut app).await;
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

async fn wait_deadline(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline.into()).await;
    } else {
        std::future::pending().await
    }
}

async fn run(terminal: &mut ratatui::DefaultTerminal, app: &mut app::App) -> std::io::Result<()> {
    let mut events = EventStream::new();
    while !app.quit {
        terminal.draw(|frame| ui::draw(frame, app))?;
        let deadline = app.next_deadline();
        tokio::select! {
            event = events.next() => match event.transpose()? {
                Some(Event::Key(key)) if key.kind != KeyEventKind::Release => app.on_key(key),
                Some(Event::Paste(text)) => app.paste(&text),
                Some(Event::Mouse(mouse)) => app.on_mouse(mouse.kind),
                None => break,
                _ => {}
            },
            message = app.next_backend() => app.backend_message(message),
            _ = wait_deadline(deadline) => app.tick(),
        }
    }
    Ok(())
}
