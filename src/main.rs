use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand, ValueEnum};
use p1_meter_monitor::collector::P1Collector;
use p1_meter_monitor::config::{AppConfig, QuestDbConfig};
use p1_meter_monitor::db::QuestDbClient;
use p1_meter_monitor::logging;
use p1_meter_monitor::reporter::{
    amsterdam_midnight, amsterdam_now, calculate_period, inclusive_display_end, is_single_full_month, month_year_nl,
    P1Reporter, PeriodPreset, PeriodSpec, ReportKind,
};
use p1_meter_monitor::scheduler;
use std::fs;
use std::path::PathBuf;
use tracing::{error, info};

#[derive(Parser)]
#[command(
    name = "p1-meter-monitor",
    version,
    about = "P1 Meter Monitor - Automated smart meter data collection and reporting"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the monitoring daemon (collector + report/export scheduler) [default]
    Serve,
    /// Collect a single reading from the P1 API and write it to QuestDB
    CollectOnce,
    /// Generate and send consumption reports, export CSV, or test SMTP
    Report(ReportArgs),
    /// Manage QuestDB checkpoints for consistent backups
    Checkpoint {
        #[arg(value_enum)]
        action: CheckpointAction,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CheckpointAction {
    Create,
    Release,
}

#[derive(Args, Debug)]
struct ReportArgs {
    /// Period preset for the report
    #[arg(long, value_enum)]
    period: Option<PeriodPreset>,

    /// Inclusive start date in Europe/Amsterdam (YYYY-MM-DD)
    #[arg(long)]
    start: Option<String>,

    /// Exclusive end date in Europe/Amsterdam (YYYY-MM-DD)
    #[arg(long)]
    end: Option<String>,

    /// Export to CSV only, do NOT send email
    #[arg(long)]
    csv_only: bool,

    /// Send email report without CSV attachment
    #[arg(long)]
    no_csv: bool,

    /// Output file path for --csv-only or --dry-run
    #[arg(long)]
    output: Option<PathBuf>,

    /// Send a test email to verify SMTP configuration
    #[arg(long)]
    test_email: bool,

    /// Render the full HTML report (including PNG charts) without sending email, printing timings
    #[arg(long)]
    dry_run: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();

    let result = match cli.command.unwrap_or(Commands::Serve) {
        Commands::Serve => run_serve().await,
        Commands::CollectOnce => run_collect_once().await,
        Commands::Report(args) => run_report(args).await,
        Commands::Checkpoint { action } => run_checkpoint(action).await,
    };

    if let Err(err) = result {
        error!("Error: {:#}", err);
        std::process::exit(1);
    }
}

async fn run_serve() -> Result<()> {
    let config = AppConfig::from_env()?;
    logging::init(Some(&config.log_file));
    scheduler::run_daemon(config).await
}

async fn run_collect_once() -> Result<()> {
    logging::init(None);
    let config = AppConfig::from_env()?;
    let mut collector = P1Collector::new(&config)?;
    collector.init_database().await;
    collector.collect().await
}

async fn run_checkpoint(action: CheckpointAction) -> Result<()> {
    logging::init(None);
    let cfg = QuestDbConfig::from_env()?;
    let db = QuestDbClient::new(cfg);
    match action {
        CheckpointAction::Create => db.checkpoint_create().await?,
        CheckpointAction::Release => db.checkpoint_release().await?,
    }
    Ok(())
}

async fn run_report(args: ReportArgs) -> Result<()> {
    logging::init(None);
    let config = AppConfig::from_env()?;
    let reporter = P1Reporter::new(config)?;

    if args.test_email {
        return reporter.send_test_email().await;
    }

    if args.period.is_none() && (args.start.is_none() || args.end.is_none()) {
        bail!("Either --period or both --start and --end must be specified");
    }
    if args.period.is_some() && (args.start.is_some() || args.end.is_some()) {
        bail!("Cannot use --period with --start/--end");
    }
    if args.csv_only && args.output.is_none() {
        bail!("--output must be specified when using --csv-only");
    }

    let spec = if let Some(preset) = args.period {
        let spec = calculate_period(preset, amsterdam_now());
        info!("Period: {}", spec.name);
        spec
    } else {
        let start_str = args.start.as_deref().unwrap();
        let end_str = args.end.as_deref().unwrap();
        let start_d = NaiveDate::parse_from_str(start_str, "%Y-%m-%d").with_context(|| {
            format!("Invalid --start date '{}', expected YYYY-MM-DD", start_str)
        })?;
        let end_d = NaiveDate::parse_from_str(end_str, "%Y-%m-%d")
            .with_context(|| format!("Invalid --end date '{}', expected YYYY-MM-DD", end_str))?;
        if end_d <= start_d {
            bail!("--end ({}) must be strictly after --start ({})", end_d, start_d);
        }
        let start = amsterdam_midnight(start_d);
        let end = amsterdam_midnight(end_d);
        let display_end = inclusive_display_end(start, end);
        let kind = if is_single_full_month(start, end) {
            ReportKind::Monthly
        } else {
            ReportKind::Other
        };
        let name = if kind == ReportKind::Monthly {
            month_year_nl(start)
        } else {
            format!(
                "{} tot {}",
                start.format("%d-%m-%Y"),
                display_end.format("%d-%m-%Y")
            )
        };
        info!("Custom range: {}", name);
        PeriodSpec {
            start,
            end,
            name,
            kind,
        }
    };

    info!("Start: {}", spec.start);
    info!("End: {}", spec.end);

    if args.csv_only {
        let out = args.output.as_deref().unwrap();
        return reporter.write_csv_to_file(spec.start, spec.end, out).await;
    }

    if args.dry_run {
        let Some(report) = reporter.build_period_report(&spec, !args.no_csv).await? else {
            bail!("No data available for the specified period");
        };

        if let Some(out) = args.output.as_deref() {
            if let Some(parent) = out.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            fs::write(out, report.standalone_html())
                .with_context(|| format!("Failed to write HTML report to {:?}", out))?;
            info!("✓ Dry-run HTML report written to {}", out.display());
        }

        let t = &report.timings;
        println!("period={} start={} end={}", spec.name, spec.start, spec.end);
        println!(
            "stats_ms={:.2} records={}",
            t.stats_ms, report.stats.total_records
        );
        println!("prev_stats_ms={:.2}", t.prev_stats_ms);
        println!("live_fetch_ms={:.2}", t.live_fetch_ms);
        println!(
            "csv_export_ms={:.2} csv_bytes={}",
            t.csv_export_ms, t.csv_bytes
        );
        println!(
            "period_graph_ms={:.2} png_bytes={}",
            t.period_graph_ms, t.period_graph_png_bytes
        );
        println!(
            "yearly_graph_ms={:.2} png_bytes={}",
            t.yearly_graph_ms, t.yearly_graph_png_bytes
        );
        println!(
            "html_render_ms={:.2} html_bytes={}",
            t.html_render_ms, t.html_bytes
        );
        println!("total_report_ms={:.2}", t.total_ms);
        println!(
            "stats_summary=consumed:{:.2} t1:{:.2} t2:{:.2} produced:{:.2} gas:{:.2} avg_w:{:.0} peak_w:{:.0}",
            report.stats.electricity_consumed,
            report.stats.consumed_t1,
            report.stats.consumed_t2,
            report.stats.electricity_produced,
            report.stats.gas_consumed,
            report.stats.avg_power,
            report.stats.peak_power,
        );
        return Ok(());
    }

    let sent = reporter.send_period_report(&spec, !args.no_csv).await?;
    if !sent {
        bail!("No data available for the specified period");
    }

    Ok(())
}
