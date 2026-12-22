// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Stdout};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use qp_core::client::AsyncQpClient;
use qp_core::types::SummaryGroupBy;
use qp_core::QpError;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::state::{reduce, AppState, TuiAction, TuiEffect};
use crate::ui::render;

const SUBSCRIPTION_PATTERNS: &[&str] = &[
    "entry.*",
    "timer.tick",
    "idle.*",
    "config.reloaded",
    "lua.error",
    "daemon.*",
    "system.*",
];

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self, QpError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(QpError::Io(err));
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                let _ = execute!(io::stdout(), LeaveAlternateScreen);
                let _ = disable_raw_mode();
                Err(QpError::Io(err))
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

pub async fn run_tui(socket_path: PathBuf) -> Result<(), QpError> {
    let mut guard = TerminalGuard::enter()?;
    let client = AsyncQpClient::new(socket_path);
    let (tx, mut rx) = mpsc::channel::<TuiAction>(256);
    let quit_flag = Arc::new(AtomicBool::new(false));

    let sub_task = spawn_subscriber(client.clone(), tx.clone());
    let tick_task = spawn_ticker(tx.clone());
    let key_thread = spawn_key_reader(tx.clone(), Arc::clone(&quit_flag));

    let mut state = AppState::new();
    spawn_effect(TuiEffect::RefreshSnapshot, client.clone(), tx.clone());

    guard.terminal.draw(|f| render(f, &state, Utc::now()))?;

    while !state.should_quit {
        let Some(action) = rx.recv().await else {
            break;
        };

        let mut effects = reduce(&mut state, action);
        while let Ok(next_action) = rx.try_recv() {
            if state.should_quit {
                break;
            }
            effects.extend(reduce(&mut state, next_action));
        }

        for effect in effects {
            spawn_effect(effect, client.clone(), tx.clone());
        }

        if state.should_quit {
            break;
        }

        guard.terminal.draw(|f| render(f, &state, Utc::now()))?;
    }

    quit_flag.store(true, Ordering::Relaxed);
    sub_task.abort();
    tick_task.abort();
    let _ = key_thread.join();
    drop(guard);

    Ok(())
}

fn spawn_subscriber(
    client: AsyncQpClient,
    tx: mpsc::Sender<TuiAction>,
) -> tokio::task::JoinHandle<()> {
    let patterns: Vec<String> = SUBSCRIPTION_PATTERNS
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    tokio::spawn(async move {
        let mut backoff = Duration::from_millis(500);
        let max_backoff = Duration::from_secs(5);

        loop {
            match client.subscribe(patterns.clone()).await {
                Ok(mut stream) => {
                    backoff = Duration::from_millis(500);
                    if tx.send(TuiAction::ConnectionChanged(true)).await.is_err() {
                        return;
                    }
                    while let Ok(Some(ev)) = stream.next_event().await {
                        if tx.send(TuiAction::DaemonEvent(ev)).await.is_err() {
                            return;
                        }
                    }
                    if tx.send(TuiAction::ConnectionChanged(false)).await.is_err() {
                        return;
                    }
                }
                Err(_) => {
                    if tx.send(TuiAction::ConnectionChanged(false)).await.is_err() {
                        return;
                    }
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(max_backoff);
        }
    })
}

fn spawn_ticker(tx: mpsc::Sender<TuiAction>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            if tx.send(TuiAction::Tick1s).await.is_err() {
                return;
            }
        }
    })
}

fn spawn_key_reader(
    tx: mpsc::Sender<TuiAction>,
    quit_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !quit_flag.load(Ordering::Relaxed) {
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => {
                    if let Ok(Event::Key(key)) = event::read() {
                        if tx.blocking_send(TuiAction::Key(key)).is_err() {
                            return;
                        }
                    }
                }
                Ok(false) => {}
                Err(_) => return,
            }
        }
    })
}

async fn refresh_after<T>(res: Result<T, QpError>, client: &AsyncQpClient) -> TuiAction {
    match res {
        Ok(_) => match client.snapshot().await {
            Ok(snap) => TuiAction::SnapshotLoaded(Box::new(snap)),
            Err(e) => TuiAction::RpcError(e.to_string()),
        },
        Err(e) => TuiAction::RpcError(e.to_string()),
    }
}

fn spawn_effect(effect: TuiEffect, client: AsyncQpClient, tx: mpsc::Sender<TuiAction>) {
    tokio::spawn(async move {
        let action = match effect {
            TuiEffect::RefreshSnapshot => refresh_after(Ok(()), &client).await,
            TuiEffect::RefreshSummary(period) => {
                let filter = period.to_filter(Utc::now());
                match client.report(&filter, SummaryGroupBy::Project, None).await {
                    Ok(report) => TuiAction::SummaryLoaded(report),
                    Err(e) => TuiAction::RpcError(e.to_string()),
                }
            }
            TuiEffect::StartEntry(entry) => {
                refresh_after(client.start(&entry, false).await, &client).await
            }
            TuiEffect::SwitchEntry(entry) => {
                refresh_after(client.switch(&entry).await, &client).await
            }
            TuiEffect::StopActive => refresh_after(client.stop(None).await, &client).await,
            TuiEffect::EditEntry(id, patch) => {
                refresh_after(client.edit(&id, &patch).await, &client).await
            }
            TuiEffect::DeleteEntry(id) => refresh_after(client.delete(&id).await, &client).await,
            TuiEffect::ReloadConfig => refresh_after(client.reload().await, &client).await,
            TuiEffect::StartSystem(params) => {
                refresh_after(client.system_start(&params).await, &client).await
            }
            TuiEffect::SkipSystemPhase => refresh_after(client.system_skip().await, &client).await,
            TuiEffect::PauseSystem => refresh_after(client.system_pause().await, &client).await,
            TuiEffect::ResumeSystem => refresh_after(client.system_resume().await, &client).await,
            TuiEffect::StopSystem => refresh_after(client.system_stop().await, &client).await,
        };
        let _ = tx.send(action).await;
    });
}
