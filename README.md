# P1 Meter Monitor

![P1 Meter Monitor](docs/cover.png)

Collects readings from a P1 smart meter, stores them in a QuestDB time-series
database, and emails periodic consumption reports. Written in Rust and deployed
as a minimal Alpine Docker image.

The P1 port is the standard data interface on Dutch smart meters (DSMR). This
project targets a JSON HTTP API in front of that port, such as the one exposed
by a HomeWizard P1 dongle (`/api/v1/data`).

## How it works

- A collector polls the P1 HTTP API at a fixed interval (default 60s) and writes
  each reading to QuestDB over the PostgreSQL wire protocol.
- A built-in async scheduler sends a monthly report on the 1st of each month at
  00:00 `Europe/Amsterdam` and, optionally, exports a weekly CSV on Mondays at
  00:00 `Europe/Amsterdam`.
- A monthly report that fails, or was missed because the monitor was down, is
  retried until it is sent. The last reported month is kept in
  `.last-monthly-report` in the output directory, so keep that on a volume.
- Usage is counted from the last reading before a period, so consecutive months
  add up exactly even when readings are missing around a month boundary.
- Electricity taken from and returned to the grid are reported separately and
  never netted, because net metering (*salderen*) ends on 1 January 2027.
- Reports are rendered as HTML email with inline PNG charts and an optional CSV
  attachment, and can also be generated on demand from the command line.

## Requirements

- Docker and Docker Compose (or Rust 1.88+ for local builds)
- A P1 meter reachable over HTTP that returns JSON (e.g. HomeWizard P1)
- An SMTP account for sending reports

## Quick start

```bash
cp .env.example .env
# edit .env: set P1_API_URL, SMTP_* and P1_EMAIL_TO
docker compose up -d
```

This starts two services: `questdb` (the database) and `p1-meter-monitor` (the
collector and scheduler). Data collection begins immediately.

Verify email delivery:

```bash
docker compose exec p1-meter-monitor p1-meter-monitor report --test-email
```

## Configuration

All configuration is read from environment variables, set in `.env`. See
[.env.example](.env.example) for the full list. The important ones:

| Variable | Description | Default |
|----------|-------------|---------|
| `P1_API_URL` | P1 meter JSON endpoint | `http://192.168.1.123/api/v1/data` |
| `COLLECTION_INTERVAL` | Seconds between readings | `60` |
| `P1_EMAIL_TO` | Report recipients (comma-separated) | – |
| `SMTP_HOST` / `SMTP_PORT` | SMTP server and port | – / `587` |
| `SMTP_USER` / `SMTP_PASS` | SMTP credentials | – |
| `SMTP_FROM` / `SMTP_FROM_NAME` | From address and display name | – |
| `ENABLE_MONTHLY_REPORT` | Send report on the 1st of the month | `true` |
| `ENABLE_WEEKLY_EXPORT` | Export a weekly CSV on Mondays | `false` |

Port 465 is detected as implicit SSL/TLS; port 587 uses STARTTLS.

## Generating reports manually

Reports default to sending email. Run the reporter inside the container:

```bash
# Send a report for a preset period
docker compose exec p1-meter-monitor p1-meter-monitor report --period month
docker compose exec p1-meter-monitor p1-meter-monitor report --period this-month

# Custom date range (`--start` inclusive, `--end` exclusive, in Europe/Amsterdam time)
docker compose exec p1-meter-monitor p1-meter-monitor report \
  --start 2025-01-01 --end 2025-02-01

# Write CSV only, no email
docker compose exec p1-meter-monitor p1-meter-monitor report \
  --period month --csv-only --output /output/report.csv

# Dry-run HTML preview (no email sent)
docker compose exec p1-meter-monitor p1-meter-monitor report \
  --period month --dry-run --output /output/report.html

# All options
docker compose exec p1-meter-monitor p1-meter-monitor report --help
```

Available periods: `today`, `yesterday`, `week`, `this-week`, `last-week`,
`month`, `this-month`, `year`, `this-year`.

## Querying the data

QuestDB's web console is at http://localhost:9000. Data lands in the
`p1_meter_data` table.

```sql
-- Latest reading
SELECT * FROM p1_meter_data ORDER BY timestamp DESC LIMIT 1;

-- Daily consumption over the last week
SELECT timestamp,
       last(total_power_import_kwh) - first(total_power_import_kwh) AS kwh
FROM p1_meter_data
WHERE timestamp > dateadd('d', -7, now())
SAMPLE BY 1d;
```

## Project layout

```
.
├── src/
│   ├── main.rs                 CLI entry point (daemon, report, collect-once, checkpoint)
│   ├── lib.rs                  library exports
│   ├── config.rs               environment configuration
│   ├── p1_api.rs               HomeWizard / P1 JSON HTTP client
│   ├── db.rs                   QuestDB PostgreSQL wire client
│   ├── collector.rs            polls the P1 API, writes to QuestDB
│   ├── reporter.rs             period stats, CSV export, report orchestration
│   ├── charts.rs               pure-Rust PNG chart generation (plotters)
│   ├── templates.rs            Dutch HTML email templates (Askama)
│   ├── email.rs                async SMTP delivery (lettre + rustls)
│   ├── scheduler.rs            async Tokio interval and monthly/weekly cron scheduler
│   └── logging.rs              stdout + daily rotating file logger (tracing-appender)
├── tests/                      report queries against a real QuestDB (see tests/questdb.rs)
├── templates/                  compile-time Askama HTML email templates
├── assets/fonts/               embedded DejaVu Sans fonts for chart rendering
├── scripts/                    QuestDB backup and restore helpers
├── docs/                       backup and restore guide
├── Cargo.toml
├── Dockerfile
├── docker-compose.yml          local / development
├── docker-compose.prod.yml     uses a pre-built image from GHCR
├── docker-compose.backup.yml   optional scheduled backup service
└── .env.example
```

## Operations

```bash
docker compose logs -f p1-meter-monitor   # follow logs
docker compose restart p1-meter-monitor   # restart after a config change
docker compose up -d --build              # rebuild after code changes
docker compose down                       # stop everything
```

## Troubleshooting

Email not sending:

```bash
docker compose exec p1-meter-monitor p1-meter-monitor report --test-email
docker compose logs p1-meter-monitor | grep -i smtp
```

No data collected — check the meter is reachable and QuestDB is up:

```bash
docker compose exec p1-meter-monitor p1-meter-monitor collect-once
docker compose logs p1-meter-monitor
docker compose ps questdb
```

## Backups

QuestDB data lives in the `questdb_data` Docker volume. Backup and restore
scripts are in [scripts/](scripts/); see [docs/BACKUP.md](docs/BACKUP.md) for
details.

```bash
./scripts/backup_questdb.sh                       # create a backup
./scripts/restore_questdb.sh <backup_directory>   # restore one
```

## Production deployment

`docker-compose.prod.yml` pulls a pre-built image from the GitHub Container
Registry instead of building locally. The image is published by the workflow in
[.github/workflows/docker-build.yml](.github/workflows/docker-build.yml).

```bash
docker compose -f docker-compose.prod.yml up -d
```

## Notes

- The email templates are written in Dutch and assume a Dutch tariff structure
  (normaal-/daltarief). On Dutch meters tariff 1 is dal and tariff 2 is normaal;
  Belgian meters use the opposite order. Adjust [templates/monthly_report.html](templates/monthly_report.html)
  for other languages or layouts.
- QuestDB uses its default `admin`/`quest` credentials and is only reachable on
  the internal Docker network. Change them and restrict exposed ports before
  putting this on an untrusted network.

## License

[MIT](LICENSE). Copyright (c) 2025 Gerwin Kuijntjes.
