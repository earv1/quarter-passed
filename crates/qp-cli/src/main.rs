// SPDX-License-Identifier: GPL-3.0-only

mod args;
mod format;
mod service;
mod starter_lua;

use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use chrono::{Local, Utc};
use clap::Parser;
use qp_core::client::{ensure_daemon_running, AutoStartConfig, QpClient};
use qp_core::paths::QpPaths;
use qp_core::types::{EntryFilter, EntryPatch, NewEntry, SystemStartParams, TimeEntry};
use qp_core::QpError;
use qp_daemon::{run_daemon, DaemonOptions};
use qp_lua::LuaRuntime;
use serde_json::json;

use crate::args::{
    parse_date_or_rel, parse_meta_kv, parse_rfc3339, parse_rounding_opt, resolve_period_range, Cli,
    Commands, ConfigAction, SystemCommand,
};
use crate::format::{
    format_active_system, format_entry_action, format_log, format_lua_status, format_report,
    format_status, format_system_list, format_watch_line,
};
use crate::service::run_service_action;
use crate::starter_lua::STARTER_INIT_LUA;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), QpError> {
    let paths = resolve_paths(&cli)?;

    match cli.command {
        Commands::Daemon(daemon_args) => {
            if daemon_args.foreground {
                init_tracing();
                let rt = build_tokio_runtime()?;
                return rt.block_on(run_daemon(DaemonOptions {
                    paths,
                    foreground: true,
                }));
            }

            let exe = std::env::current_exe()?;
            let started = ensure_daemon_running(&AutoStartConfig::from_paths(&paths, exe))?;
            let client = QpClient::new(paths.socket_file.clone());
            let status = client.status()?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "started": started,
                        "pid": status.daemon.pid,
                        "socket": status.daemon.socket_path,
                    }))
                    .map_err(|e| QpError::Protocol(e.to_string()))?
                );
            } else {
                let verb = if started {
                    "Started"
                } else {
                    "Already running"
                };
                println!(
                    "{verb} daemon (pid {}, socket {})",
                    status.daemon.pid, status.daemon.socket_path
                );
            }
            Ok(())
        }
        Commands::Tui => {
            let _ = ensure_client(&paths, cli.no_autostart)?;
            let rt = build_tokio_runtime()?;
            rt.block_on(qp_tui::run_tui(paths.socket_file))
        }
        Commands::Service { action } => {
            let client = QpClient::new(paths.socket_file.clone());
            run_service_action(action, &paths, &client, cli.json)
        }
        Commands::Config { action } => run_config_action(action, &paths, cli.json),
        Commands::Start(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let entry = NewEntry {
                project: args.project,
                tags: args.tags,
                note: args.note,
                started_at: args.at.as_deref().map(parse_rfc3339).transpose()?,
                meta: parse_meta_kv(&args.meta)?,
            };
            let started = client.start(&entry, args.force)?;
            print_entry_result("Started", &started, cli.json)
        }
        Commands::Stop(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let ended_at = args.at.as_deref().map(parse_rfc3339).transpose()?;
            let stopped: TimeEntry = if ended_at.is_some() || args.reason.is_some() {
                let val = client.rpc(
                    "stop",
                    json!({
                        "note": args.note,
                        "ended_at": ended_at,
                        "reason": args.reason,
                    }),
                )?;
                serde_json::from_value(val).map_err(|e| QpError::Protocol(e.to_string()))?
            } else {
                client.stop(args.note.as_deref())?
            };
            print_entry_result("Stopped", &stopped, cli.json)
        }
        Commands::Switch(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let entry = NewEntry {
                project: args.project,
                tags: args.tags,
                note: args.note,
                started_at: args.at.as_deref().map(parse_rfc3339).transpose()?,
                meta: parse_meta_kv(&args.meta)?,
            };
            let started = client.switch(&entry)?;
            print_entry_result("Switched to", &started, cli.json)
        }
        Commands::Status(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let status = client.status()?;
            if cli.json {
                print_json(&status)?;
            } else {
                println!(
                    "{}",
                    format_status(&status, args.format.as_deref(), Utc::now())
                );
            }
            Ok(())
        }
        Commands::Log(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let now_local = Local::now();
            let filter = EntryFilter {
                from: args
                    .from
                    .as_deref()
                    .map(|s| parse_date_or_rel(s, now_local, false))
                    .transpose()?,
                to: args
                    .to
                    .as_deref()
                    .map(|s| parse_date_or_rel(s, now_local, true))
                    .transpose()?,
                project: args.project,
                project_prefix: None,
                tag: args.tag,
                running_only: None,
                limit: args.limit,
            };
            let entries = client.log(&filter)?;
            if cli.json {
                print_json(&entries)?;
            } else {
                println!("{}", format_log(&entries, Utc::now()));
            }
            Ok(())
        }
        Commands::Edit(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let tags = if args.clear_tags {
                Some(Vec::new())
            } else if !args.tags.is_empty() {
                Some(args.tags)
            } else {
                None
            };
            let note = if args.clear_note {
                Some(None)
            } else {
                args.note.map(Some)
            };
            let meta_merge = if args.meta.is_empty() {
                None
            } else {
                Some(parse_meta_kv(&args.meta)?)
            };
            let patch = EntryPatch {
                project: args.project,
                tags,
                note,
                started_at: args.started.as_deref().map(parse_rfc3339).transpose()?,
                ended_at: args
                    .ended
                    .as_deref()
                    .map(parse_rfc3339)
                    .transpose()?
                    .map(Some),
                meta_merge,
            };
            let updated = client.edit(&args.id, &patch)?;
            print_entry_result("Updated", &updated, cli.json)
        }
        Commands::Delete(args) => {
            if !args.yes {
                eprint!("Delete entry {}? [y/N] ", args.id);
                io::stderr().flush()?;
                let mut answer = String::new();
                io::stdin().lock().read_line(&mut answer)?;
                let trimmed = answer.trim().to_ascii_lowercase();
                if trimmed != "y" && trimmed != "yes" {
                    return Err(QpError::InvalidInput("delete cancelled".to_string()));
                }
            }
            let client = ensure_client(&paths, cli.no_autostart)?;
            let deleted = client.delete(&args.id)?;
            print_entry_result("Deleted", &deleted, cli.json)
        }
        Commands::Report(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let now_local = Local::now();
            let (from, to) = resolve_period_range(
                args.period,
                args.from.as_deref(),
                args.to.as_deref(),
                now_local,
            )?;
            let filter = EntryFilter {
                from,
                to,
                project: args.project,
                project_prefix: None,
                tag: args.tag,
                running_only: None,
                limit: None,
            };
            let rounding = parse_rounding_opt(args.rounding.as_deref())?;
            let report = client.report(&filter, args.by.into(), rounding)?;
            if cli.json {
                print_json(&report)?;
            } else {
                println!("{}", format_report(&report));
            }
            Ok(())
        }
        Commands::Export(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let now_local = Local::now();
            let filter = EntryFilter {
                from: args
                    .from
                    .as_deref()
                    .map(|s| parse_date_or_rel(s, now_local, false))
                    .transpose()?,
                to: args
                    .to
                    .as_deref()
                    .map(|s| parse_date_or_rel(s, now_local, true))
                    .transpose()?,
                project: args.project,
                project_prefix: None,
                tag: args.tag,
                running_only: None,
                limit: None,
            };
            let exported = client.export(&filter, args.format.into())?;
            if let Some(out_path) = args.out {
                std::fs::write(&out_path, &exported)?;
                if cli.json {
                    print_json(&json!({ "written": out_path }))?;
                } else {
                    println!("Exported to {}", out_path.display());
                }
            } else if exported.ends_with('\n') || exported.is_empty() {
                print!("{exported}");
            } else {
                println!("{exported}");
            }
            Ok(())
        }
        Commands::Emit(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let payload_raw = args.payload_json.as_deref().unwrap_or("{}");
            let payload: serde_json::Value = serde_json::from_str(payload_raw)
                .map_err(|e| QpError::InvalidInput(format!("invalid payload JSON: {e}")))?;
            let event = client.emit(&args.event_type, Some(&args.source), payload)?;
            if cli.json {
                print_json(&event)?;
            } else {
                println!("Emitted {} ({})", event.event_type, event.id);
            }
            Ok(())
        }
        Commands::Watch(args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let mut patterns: Vec<String> = args
                .events
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if patterns.is_empty() {
                patterns.push("*".to_string());
            }

            let stream = client.subscribe(patterns)?;
            let mut stdout = io::stdout().lock();
            for item in stream {
                let event = item?;
                if cli.json {
                    let line = serde_json::to_string(&event)
                        .map_err(|e| QpError::Protocol(e.to_string()))?;
                    writeln!(stdout, "{line}")?;
                } else {
                    writeln!(stdout, "{}", format_watch_line(&event))?;
                }
                stdout.flush()?;
            }
            Ok(())
        }
        Commands::Reload => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            let status = client.reload()?;
            if cli.json {
                print_json(&status)?;
            } else {
                println!("{}", format_lua_status(&status));
            }
            Ok(())
        }
        Commands::System(sys_args) => {
            let client = ensure_client(&paths, cli.no_autostart)?;
            run_system_command(sys_args.command, &client, cli.json)
        }
    }
}

fn resolve_paths(cli: &Cli) -> Result<QpPaths, QpError> {
    let mut paths = QpPaths::resolve()?;
    if let Some(ref sock) = cli.socket {
        let parent = sock
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&paths.state_dir);
        paths.pid_file = parent.join("qp.pid");
        paths.socket_file = sock.clone();
    }
    if let Some(ref cfg) = cli.config {
        if let Some(parent) = cfg.parent().filter(|p| !p.as_os_str().is_empty()) {
            paths.config_dir = parent.to_path_buf();
        }
        paths.config_file = cfg.clone();
    }
    if let Some(ref data_dir) = cli.data_dir {
        paths.data_dir = data_dir.clone();
        paths.db_file = data_dir.join("quarter-passed.db");
    }
    Ok(paths)
}

fn ensure_client(paths: &QpPaths, no_autostart: bool) -> Result<QpClient, QpError> {
    if !no_autostart {
        let exe = std::env::current_exe()?;
        let mut cfg = AutoStartConfig::from_paths(paths, exe);
        cfg.config_path = Some(paths.config_file.clone());
        cfg.data_dir = Some(paths.data_dir.clone());
        cfg.state_dir = Some(paths.state_dir.clone());
        ensure_daemon_running(&cfg)?;
    }
    Ok(QpClient::new(paths.socket_file.clone()))
}

fn run_config_action(
    action: ConfigAction,
    paths: &QpPaths,
    json_mode: bool,
) -> Result<(), QpError> {
    match action {
        ConfigAction::Path => {
            if json_mode {
                print_json(&json!({ "path": paths.config_file }))?;
            } else {
                println!("{}", paths.config_file.display());
            }
            Ok(())
        }
        ConfigAction::Init { force } => {
            if paths.config_file.exists() && !force {
                return Err(QpError::InvalidInput(format!(
                    "config file already exists at {} (use --force to overwrite)",
                    paths.config_file.display()
                )));
            }
            if let Some(parent) = paths
                .config_file
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&paths.config_file, STARTER_INIT_LUA)?;
            if json_mode {
                print_json(&json!({ "created": true, "path": paths.config_file }))?;
            } else {
                println!("Wrote starter config to {}", paths.config_file.display());
            }
            Ok(())
        }
        ConfigAction::Check => {
            let cfg = LuaRuntime::validate_file(&paths.config_file, paths).map_err(QpError::Lua)?;
            if json_mode {
                print_json(&json!({
                    "valid": true,
                    "path": paths.config_file,
                    "tick_interval_secs": cfg.tick_interval.as_secs(),
                    "idle_timeout_secs": cfg.idle_timeout.map(|d| d.as_secs()),
                    "rounding": cfg.rounding.to_string(),
                    "http_enabled": cfg.http.enabled,
                    "http_bind": cfg.http.bind,
                }))?;
            } else {
                let idle_str = cfg
                    .idle_timeout
                    .map(|d| format!("{}s", d.as_secs()))
                    .unwrap_or_else(|| "off".to_string());
                println!(
                    "Valid config: {} (tick={}s, idle={}, rounding={})",
                    paths.config_file.display(),
                    cfg.tick_interval.as_secs(),
                    idle_str,
                    cfg.rounding
                );
            }
            Ok(())
        }
    }
}
fn run_system_command(
    command: SystemCommand,
    client: &QpClient,
    json_mode: bool,
) -> Result<(), QpError> {
    let now = Utc::now();
    match command {
        SystemCommand::List => {
            let systems = client.system_list()?;
            if json_mode {
                print_json(&systems)?;
            } else {
                println!("{}", format_system_list(&systems));
            }
            Ok(())
        }
        SystemCommand::Start {
            name,
            project,
            project_flag,
            tags,
            note,
        } => {
            let params = SystemStartParams {
                system: name,
                project: project.or(project_flag),
                tags,
                note,
            };
            let active = client.system_start(&params)?;
            if json_mode {
                print_json(&active)?;
            } else {
                println!("Started {}", format_active_system(&active, now));
            }
            Ok(())
        }
        SystemCommand::Status => {
            let active = client.system_status()?;
            if json_mode {
                print_json(&active)?;
            } else if let Some(ref sys) = active {
                println!("System: {}", format_active_system(sys, now));
            } else {
                println!("No active time system");
            }
            Ok(())
        }
        SystemCommand::Skip => {
            let active = client.system_skip()?;
            if json_mode {
                print_json(&active)?;
            } else {
                println!("Advanced to {}", format_active_system(&active, now));
            }
            Ok(())
        }
        SystemCommand::Pause => {
            let active = client.system_pause()?;
            if json_mode {
                print_json(&active)?;
            } else {
                println!("Paused {}", format_active_system(&active, now));
            }
            Ok(())
        }
        SystemCommand::Resume => {
            let active = client.system_resume()?;
            if json_mode {
                print_json(&active)?;
            } else {
                println!("Resumed {}", format_active_system(&active, now));
            }
            Ok(())
        }
        SystemCommand::Stop => {
            let stopped = client.system_stop()?;
            if json_mode {
                print_json(&stopped)?;
            } else if let Some(ref sys) = stopped {
                println!("Stopped time system {} (was in {})", sys.system, sys.phase);
            } else {
                println!("No active time system");
            }
            Ok(())
        }
    }
}

fn print_entry_result(verb: &str, entry: &TimeEntry, json_mode: bool) -> Result<(), QpError> {
    if json_mode {
        print_json(entry)?;
    } else {
        println!("{}", format_entry_action(verb, entry, Utc::now()));
    }
    Ok(())
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), QpError> {
    let encoded =
        serde_json::to_string_pretty(value).map_err(|e| QpError::Protocol(e.to_string()))?;
    println!("{encoded}");
    Ok(())
}

fn build_tokio_runtime() -> Result<tokio::runtime::Runtime, QpError> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(QpError::Io)
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .try_init();
}
