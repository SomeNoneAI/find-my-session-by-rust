use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::process::{Command, ExitCode};

use fms_core::diagnostics::{hint_for, render_doctor_text, ScanReport};
use fms_core::error::FmsError;
use fms_core::limits::{
    LATEST_LIMIT_DEFAULT, PROMPTS_CHARS_DEFAULT, PROMPTS_LIMIT_DEFAULT, PROMPTS_OFFSET_DEFAULT,
    SEARCH_LIMIT_DEFAULT, SHOW_CHARS_DEFAULT, SHOW_MESSAGES_DEFAULT, SHOW_SUMMARY_CHARS_DEFAULT,
};
use fms_core::models::{PromptOrder, SessionSummary};
use fms_core::registry::harness_rows;
use fms_core::render::{
    json_dump, render_harness_tsv, render_prompts_json, render_prompts_markdown, render_search_tsv,
    render_show_json, render_show_markdown, render_stats_text,
};
use fms_core::search::{explain_score, tokenize_query};
use fms_core::service::{
    doctor, list_prompts, load_session, resolve_session, search_sessions, stats, SearchOptions,
};
use fms_core::VERSION;

const PROGRAM: &str = "fms";

#[derive(Parser, Debug)]
#[command(
    name = PROGRAM,
    version = VERSION,
    about = "Find and summarize past agent sessions across coding harnesses. Read-only: never modifies session stores.",
    after_help = "Prefer --harness to avoid scanning every store."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// List supported and planned harnesses
    Harnesses {
        /// Emit JSON instead of TSV
        #[arg(long)]
        json: bool,
    },
    /// Find sessions by fuzzy keywords or metadata
    Search(SearchArgs),
    /// Show the most recently updated matching sessions
    Latest(LatestArgs),
    /// Show a bounded handoff digest for one session
    Show(ShowArgs),
    /// List every user prompt in one session
    Prompts(PromptsArgs),
    /// Aggregate recorded token/cost usage per harness
    Stats(StatsArgs),
    /// Print (or with --exec, run) the harness command that reopens a session
    Resume(ResumeArgs),
    /// Diagnose store readability without reading session content
    Doctor(DoctorArgs),
    /// Run the Model Context Protocol server on stdio (read-only tools)
    Mcp,
}

#[derive(Args, Debug)]
struct CommonSearchFlags {
    /// Fuzzy keywords; every keyword must match somewhere
    query: Vec<String>,
    /// Restrict to a harness (alias allowed); repeat or comma-separate
    #[arg(long, value_name = "NAME")]
    harness: Vec<String>,
    /// Only sessions from this working directory or its descendants
    #[arg(long, value_name = "PATH")]
    cwd: Option<String>,
    /// Only sessions updated since this time (7d, 24h, 2026-10-01)
    #[arg(long, value_name = "WHEN")]
    since: Option<String>,
    /// Also scan full transcripts when head/tail metadata misses
    #[arg(long)]
    deep: bool,
    /// Include archived sessions (excluded by default)
    #[arg(long)]
    include_archived: bool,
    /// Warn on stderr about sessions skipped as unreadable
    #[arg(long)]
    verbose: bool,
    /// Print per-token scoring breakdowns to stderr
    #[arg(long)]
    explain: bool,
    /// Emit JSON instead of TSV
    #[arg(long)]
    json: bool,
    /// Stop deep scanning after N seconds and show partial results (0 = no limit)
    #[arg(long, default_value_t = 0.0, value_name = "SECONDS")]
    timeout: f64,
}

#[derive(Args, Debug)]
struct SearchArgs {
    #[command(flatten)]
    common: CommonSearchFlags,
    /// Max results; 0 means no limit
    #[arg(long, default_value_t = SEARCH_LIMIT_DEFAULT, value_name = "N")]
    limit: usize,
}

#[derive(Args, Debug)]
struct LatestArgs {
    #[command(flatten)]
    common: CommonSearchFlags,
    /// Max results; 0 means no limit
    #[arg(long, default_value_t = LATEST_LIMIT_DEFAULT, value_name = "N")]
    limit: usize,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum ShowFormat {
    Markdown,
    Json,
}

#[derive(Args, Debug)]
struct ShowArgs {
    /// Session ref like qoder-cn:3f2a9c1d, a unique id prefix, or a transcript path
    #[arg(value_name = "REF")]
    r#ref: String,
    /// Restrict bare-prefix lookup to a harness
    #[arg(long, value_name = "NAME")]
    harness: Vec<String>,
    /// Recent user/assistant turns to include (0 disables)
    #[arg(long, default_value_t = SHOW_MESSAGES_DEFAULT, value_name = "N")]
    messages: usize,
    /// Max characters per message block (0 disables truncation)
    #[arg(long, default_value_t = SHOW_CHARS_DEFAULT, value_name = "N")]
    chars: usize,
    /// Max characters for the compact summary (0 disables)
    #[arg(long, default_value_t = SHOW_SUMMARY_CHARS_DEFAULT, value_name = "N")]
    summary_chars: usize,
    /// Output format
    #[arg(long, value_enum, default_value_t = ShowFormat::Markdown)]
    format: ShowFormat,
    /// Omit the todo section
    #[arg(long)]
    no_todos: bool,
    /// Omit tool summaries
    #[arg(long)]
    no_tools: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum OrderArg {
    Oldest,
    Newest,
}

#[derive(Args, Debug)]
struct PromptsArgs {
    /// Session ref like qoder-cn:3f2a9c1d, a unique id prefix, or a transcript path
    #[arg(value_name = "REF")]
    r#ref: String,
    /// Restrict bare-prefix lookup to a harness
    #[arg(long, value_name = "NAME")]
    harness: Vec<String>,
    /// Skip the first N prompts
    #[arg(long, default_value_t = PROMPTS_OFFSET_DEFAULT, value_name = "N")]
    offset: usize,
    /// Max prompts to print; 0 means all
    #[arg(long, default_value_t = PROMPTS_LIMIT_DEFAULT, value_name = "N")]
    limit: usize,
    /// Max characters per prompt; 0 means full text
    #[arg(long, default_value_t = PROMPTS_CHARS_DEFAULT, value_name = "N")]
    chars: usize,
    /// Page order
    #[arg(long, value_enum, default_value_t = OrderArg::Oldest)]
    order: OrderArg,
    /// Print only the total number of user prompts
    #[arg(long)]
    count: bool,
    /// Emit JSON instead of Markdown
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct StatsArgs {
    #[arg(long, value_name = "NAME")]
    harness: Vec<String>,
    #[arg(long, value_name = "PATH")]
    cwd: Option<String>,
    #[arg(long, value_name = "WHEN")]
    since: Option<String>,
    #[arg(long)]
    include_archived: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct ResumeArgs {
    /// Session ref like qoder-cn:3f2a9c1d, a unique id prefix, or a transcript path
    #[arg(value_name = "REF")]
    r#ref: String,
    #[arg(long, value_name = "NAME")]
    harness: Vec<String>,
    /// Run the resume command instead of only printing it
    #[arg(long)]
    exec: bool,
    /// Emit JSON instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct DoctorArgs {
    #[arg(long, value_name = "NAME")]
    harness: Vec<String>,
    #[arg(long)]
    json: bool,
    /// Add a redacted shape fingerprint per store
    #[arg(long)]
    fingerprint: bool,
}

fn write_stdout(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}

fn print_explain(query: &[String], results: &[SessionSummary]) {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return;
    }
    let mut err = io::stderr().lock();
    for summary in results {
        match explain_score(summary, &tokens) {
            None => {
                let _ = writeln!(
                    err,
                    "{PROGRAM}: {}: deep-only match (no metadata score)",
                    summary.short_ref()
                );
            }
            Some(breakdown) => {
                let total: i32 = breakdown.iter().map(|(_, _, p)| *p).sum();
                let parts: Vec<String> = breakdown
                    .iter()
                    .map(|(t, f, p)| format!("{t}={f}+{p}"))
                    .collect();
                let _ = writeln!(
                    err,
                    "{PROGRAM}: {}: score {total} ({})",
                    summary.short_ref(),
                    parts.join(", ")
                );
            }
        }
    }
}

fn warn_skipped(report: Option<&ScanReport>, verbose: bool) {
    let Some(rep) = report else {
        return;
    };
    if !rep.has_skipped() {
        return;
    }
    let mut err = io::stderr().lock();
    let _ = writeln!(
        err,
        "{PROGRAM}: warning: {} session(s) skipped while scanning",
        rep.skipped_len()
    );
    for (harness, reason, count, detail, paths) in rep.grouped() {
        let mut line = format!("{PROGRAM}:   {harness}: {count}x {reason}");
        if !detail.is_empty() {
            line.push_str(&format!(": {detail}"));
        }
        let hint = hint_for(&reason, &detail);
        if !hint.is_empty() {
            line.push_str(&format!(" — {hint}"));
        }
        let _ = writeln!(err, "{line}");
        if verbose {
            for path in paths {
                let _ = writeln!(err, "{PROGRAM}:     {}", path.display());
            }
        }
    }
}

fn opt_vec(items: Vec<String>) -> Option<Vec<String>> {
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

fn run_search(common: CommonSearchFlags, limit: usize, latest: bool) -> Result<u8, FmsError> {
    let report = if common.verbose {
        Some(ScanReport::new())
    } else {
        None
    };
    let opts = SearchOptions {
        query: common.query.clone(),
        harness: opt_vec(common.harness),
        cwd: common.cwd,
        since: common.since,
        limit,
        deep: common.deep,
        include_archived: common.include_archived,
        latest,
        timeout_secs: common.timeout,
    };
    let outcome = search_sessions(&opts, report.as_ref())?;
    if let Some((timeout_secs, scanned)) = outcome.timed_out {
        let _ = writeln!(
            io::stderr(),
            "{PROGRAM}: warning: deep search timed out after {timeout_secs:.1}s; showing {} of {scanned} scanned sessions",
            outcome.results.len()
        );
    }

    let rendered = if common.json {
        let arr: Vec<Value> = outcome.results.iter().map(|s| s.to_json_value()).collect();
        format!("{}\n", json_dump(&Value::Array(arr)))
    } else {
        render_search_tsv(&outcome.results, common.include_archived)
    };
    if let Err(err) = write_stdout(&rendered) {
        if err.kind() == io::ErrorKind::BrokenPipe {
            return Ok(0);
        }
        return Err(FmsError::Io(err.to_string()));
    }
    if common.explain {
        print_explain(&common.query, &outcome.results);
    }
    warn_skipped(report.as_ref(), common.verbose);
    Ok(0)
}

fn run(cli: Cli) -> Result<u8, FmsError> {
    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        let _ = write_stdout("\n");
        return Ok(0);
    };

    match command {
        Commands::Harnesses { json } => {
            let rows = harness_rows();
            if json {
                let text = format!("{}\n", json_dump(&Value::Array(rows)));
                write_stdout(&text).or_else(ignore_broken_pipe)?;
                return Ok(0);
            }
            let text = render_harness_tsv(&rows);
            write_stdout(&text).or_else(ignore_broken_pipe)?;
            let any_ready = rows
                .iter()
                .any(|r| r.get("status").and_then(Value::as_str) == Some("ready"));
            Ok(if any_ready { 0 } else { 1 })
        }
        Commands::Search(args) => run_search(args.common, args.limit, false),
        Commands::Latest(args) => run_search(args.common, args.limit, true),
        Commands::Show(args) => {
            let detail = load_session(&args.r#ref, opt_vec(args.harness).as_deref())?;
            let text = match args.format {
                ShowFormat::Json => format!(
                    "{}\n",
                    render_show_json(
                        &detail,
                        args.messages,
                        args.chars,
                        args.summary_chars,
                        !args.no_todos,
                        !args.no_tools,
                    )
                ),
                ShowFormat::Markdown => render_show_markdown(
                    &detail,
                    args.messages,
                    args.chars,
                    args.summary_chars,
                    !args.no_todos,
                    !args.no_tools,
                ),
            };
            write_stdout(&text).or_else(ignore_broken_pipe)?;
            Ok(0)
        }
        Commands::Prompts(args) => {
            let order = match args.order {
                OrderArg::Oldest => PromptOrder::Oldest,
                OrderArg::Newest => PromptOrder::Newest,
            };
            let listing = list_prompts(
                &args.r#ref,
                opt_vec(args.harness).as_deref(),
                args.offset,
                args.limit,
                order,
                args.count,
            )?;
            let text = if args.json {
                format!("{}\n", render_prompts_json(&listing, args.chars))
            } else {
                render_prompts_markdown(&listing, args.chars)
            };
            write_stdout(&text).or_else(ignore_broken_pipe)?;
            Ok(0)
        }
        Commands::Stats(args) => {
            let rows = stats(
                opt_vec(args.harness).as_deref(),
                args.cwd.as_deref(),
                args.since.as_deref(),
                args.include_archived,
            )?;
            let text = if args.json {
                format!("{}\n", json_dump(&Value::Array(rows)))
            } else {
                render_stats_text(&rows)
            };
            write_stdout(&text).or_else(ignore_broken_pipe)?;
            Ok(0)
        }
        Commands::Resume(args) => {
            // Intentional Rust fix: forbid combining --json and --exec to avoid false executed=true
            // or corrupting JSON stdout with an interactive child process.
            if args.json && args.exec {
                return Err(FmsError::User(
                    "--exec cannot be combined with --json".to_string(),
                ));
            }
            let (adapter, summary) =
                resolve_session(&args.r#ref, opt_vec(args.harness).as_deref())?;
            let argv = adapter.resume_argv(&summary);
            if args.json {
                let payload = json!({
                    "ref": summary.short_ref(),
                    "harness": adapter.name(),
                    "resume_argv": argv,
                    "executed": false,
                });
                write_stdout(&format!("{}\n", json_dump(&payload))).or_else(ignore_broken_pipe)?;
                return Ok(0);
            }
            let Some(argv) = argv else {
                let msg = format!(
                    "no verified resume command for harness '{}' yet; hand off with: fms show {}\n",
                    adapter.name(),
                    summary.short_ref()
                );
                write_stdout(&msg).or_else(ignore_broken_pipe)?;
                return Ok(0);
            };
            let joined =
                shlex::try_join(argv.iter().map(String::as_str)).unwrap_or_else(|_| argv.join(" "));
            write_stdout(&format!("{joined}\n")).or_else(ignore_broken_pipe)?;
            if args.exec {
                let _ = writeln!(io::stderr(), "{PROGRAM}: launching {joined}");
                match Command::new(&argv[0]).args(&argv[1..]).status() {
                    Ok(status) => Ok(status.code().unwrap_or(1) as u8),
                    Err(err) => {
                        let _ = writeln!(io::stderr(), "{PROGRAM}: {err}");
                        Ok(2)
                    }
                }
            } else {
                Ok(0)
            }
        }
        Commands::Doctor(args) => {
            let payload = doctor(opt_vec(args.harness).as_deref(), args.fingerprint)?;
            let text = if args.json {
                format!("{}\n", json_dump(&payload))
            } else {
                render_doctor_text(&payload)
            };
            write_stdout(&text).or_else(ignore_broken_pipe)?;
            Ok(0)
        }
        Commands::Mcp => {
            fms_mcp::serve_stdio().or_else(ignore_broken_pipe)?;
            Ok(0)
        }
    }
}

fn ignore_broken_pipe(err: io::Error) -> Result<(), FmsError> {
    if err.kind() == io::ErrorKind::BrokenPipe {
        Ok(())
    } else {
        Err(FmsError::Io(err.to_string()))
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            let _ = writeln!(io::stderr(), "{PROGRAM}: {err}");
            ExitCode::from(2)
        }
    }
}
