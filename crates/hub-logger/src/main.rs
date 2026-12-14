// No console window when started from the Windows startup list; CLI commands re-attach to the
// terminal they were started from (see attach_parent_console).
#![windows_subsystem = "windows"]

mod favourites;
mod hotkey;
mod runner;
mod tray;

#[cfg(test)]
mod hotkey_tests;

use std::collections::BTreeMap;
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::{Local, NaiveDate, TimeZone};
use clap::{Parser, Subcommand};
use hub_core::db::Db;
use hub_core::gaps::find_gaps;
use hub_core::names::normalize_name;
use hub_core::paths::{default_data_dir, default_vrchat_root, VrchatPaths};
use hub_core::time::parse_log_ts_local;
use hub_core::vrcx::import_vrcx;
use hub_core::{Error, Result};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    vrchat_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Run,
    Once,
    ImportVrcx {
        #[arg(long)]
        vrcx_db: Option<PathBuf>,
    },
    Report {
        #[arg(long, value_parser = parse_day)]
        day: Option<NaiveDate>,
    },
}

fn parse_day(value: &str) -> std::result::Result<NaiveDate, &'static str> {
    let day = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| "expected YYYY-MM-DD")?;
    if day.format("%Y-%m-%d").to_string() != value {
        return Err("expected YYYY-MM-DD");
    }
    Ok(day)
}

struct Failure {
    code: u8,
    error: Error,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self { code: 1, error }
    }
}

fn discovery_failure(error: Error) -> Failure {
    let code = if runner::missing_source(&error) { 2 } else { 1 };
    Failure { code, error }
}

/// With the "windows" subsystem there is no console. When started from a terminal and output is not
/// redirected, attach to that terminal so `once`, `report` and `import-vrcx` still print.
fn attach_parent_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    // SAFETY: plain Win32 calls without pointers we own; failure just means "no parent console".
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() -> ExitCode {
    attach_parent_console();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return ExitCode::from(u8::from(error.use_stderr()));
        }
    };
    match execute(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure { code, error }) => {
            let _ = match error {
                Error::Io(error) if code == 2 => writeln!(io::stderr(), "{error}"),
                _ => writeln!(io::stderr(), "{error}"),
            };
            ExitCode::from(code)
        }
    }
}

fn execute(cli: Cli) -> std::result::Result<(), Failure> {
    let data = cli.data_dir.unwrap_or_else(default_data_dir);
    let root = cli.vrchat_dir.unwrap_or_else(default_vrchat_root);
    let root = std::path::absolute(root).map_err(Error::from)?;
    match cli.command.unwrap_or(Command::Run) {
        Command::Run => tray::run(data, root)?,
        Command::Once => {
            runner::console_warnings();
            let db = Db::open(&data.join("hub.db"))?;
            let paths = runner::discover(&db, &root).map_err(discovery_failure)?;
            let summary = runner::catch_up(&db, &data, &paths, false)?.summary;
            output(format_args!(
                "{} files, {} sessions, {} snapshots\n",
                summary.files, summary.sessions, summary.snapshots
            ))?;
        }
        Command::ImportVrcx { vrcx_db } => {
            let db = Db::open(&data.join("hub.db"))?;
            let paths = runner::discover(&db, &root).map_err(discovery_failure)?;
            let source = match vrcx_db {
                Some(path) => path,
                None => env::var_os("APPDATA")
                    .map(PathBuf::from)
                    .ok_or_else(|| Error::Other("APPDATA is unset. Pass --vrcx-db.".into()))?
                    .join("VRCX/VRCX.sqlite3"),
            };
            let summary = import_vrcx(
                &db,
                &source,
                &paths.user_id,
                Local::now().timestamp_millis(),
            )?;
            output(format_args!(
                "{} avatars, {} ms imported\n",
                summary.avatars, summary.total_ms
            ))?;
        }
        Command::Report { day } => {
            runner::console_warnings();
            let db = Db::open(&data.join("hub.db"))?;
            let now = Local::now();
            let paths = match runner::discover(&db, &root) {
                Ok(paths) => Some(paths),
                Err(error) if runner::missing_source(&error) => None,
                Err(error) => return Err(error.into()),
            };
            let mut stdout = io::stdout().lock();
            write_report(
                &db,
                day.unwrap_or(now.date_naive()),
                now.timestamp_millis(),
                paths.as_ref(),
                &mut stdout,
            )?;
        }
    }
    Ok(())
}

fn output(args: std::fmt::Arguments<'_>) -> Result<()> {
    Ok(io::stdout().lock().write_fmt(args)?)
}

fn write_report(
    db: &Db,
    day: NaiveDate,
    now_ms: i64,
    paths: Option<&VrchatPaths>,
    out: &mut dyn Write,
) -> Result<()> {
    let midnight =
        |date: NaiveDate| parse_log_ts_local(&date.format("%Y.%m.%d 00:00:00").to_string());
    let (start, end) = midnight(day)
        .zip(day.succ_opt().and_then(midnight))
        .ok_or_else(|| Error::Other(format!("Cannot determine the local day {day}")))?;

    let mut query = db.conn.prepare(
        "SELECT s.start_ms, s.end_ms, s.name_raw, s.id_source, s.avatar_id, a.name
         FROM session s LEFT JOIN avatar a ON a.id = s.avatar_id
         WHERE s.start_ms < ?2 AND (s.start_ms >= ?1 OR coalesce(s.end_ms, ?3) > ?1)
         ORDER BY s.start_ms, s.log_file_id",
    )?;
    let sessions = query.query_map([start, end, now_ms], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut totals = BTreeMap::new();
    for session in sessions {
        let (from, to, raw, source, avatar_id, avatar_name) = session?;
        let closed = to.is_some();
        let from = from.max(start);
        let to = to.unwrap_or(now_ms).min(end).max(from);
        let duration = to.saturating_sub(from);
        let name = normalize_name(&raw);
        writeln!(
            out,
            "{}-{}  {}  {name}  [{source}]",
            hhmm(from),
            hhmm(to),
            format_duration(duration)
        )?;
        if let Some(id) = avatar_id.filter(|_| closed) {
            let entry = totals.entry(id).or_insert_with(|| {
                (
                    avatar_name.as_deref().map(normalize_name).unwrap_or(name),
                    0i64,
                )
            });
            entry.1 = entry.1.saturating_add(duration);
        }
    }
    writeln!(out, "\nTotals for {day}")?;
    let mut totals: Vec<_> = totals.into_iter().collect();
    totals.sort_unstable_by(|a, b| (&a.1 .0, &a.0).cmp(&(&b.1 .0, &b.0)));
    for (_, (name, elapsed)) in totals {
        writeln!(out, "{}  {name}", format_duration(elapsed))?;
    }

    let evidence = paths.map_or_else(Vec::new, runner::evidence_ms);
    for gap in find_gaps(db, &evidence)? {
        if gap.from_ms >= end || gap.to_ms < start {
            continue;
        }
        let status = if gap.recovered {
            "recovered"
        } else {
            "possibly lost"
        };
        writeln!(
            out,
            "Logger was off {}-{} ({status})",
            hhmm(gap.from_ms.max(start)),
            hhmm(gap.to_ms.min(end))
        )?;
    }
    Ok(())
}

fn hhmm(timestamp: i64) -> String {
    Local
        .timestamp_millis_opt(timestamp)
        .single()
        .map_or_else(|| "--:--".into(), |dt| dt.format("%H:%M").to_string())
}

fn format_duration(ms: i64) -> String {
    let secs = ms / 1_000;
    format!("{}:{:02}:{:02}", secs / 3_600, (secs / 60) % 60, secs % 60)
}
