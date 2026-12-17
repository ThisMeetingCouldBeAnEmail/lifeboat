# Lifeboat 5

Free and open source backup manager

![The timeline: every job on one time axis](docs/img/timeline.png)

Lifeboat is a desktop backup app for Linux and Windows. It backs up chosen folders,
single disks or (on Linux) the whole computer to a local disk, rotating USB drives or a
network share, on a schedule. You get files back from a timeline of restore points:
pick a moment, look around as the disk was then, and restore what you need.

There is no server or background service. One program is the window, the command line
and what the scheduler starts. Backups are deduplicated, compressed, optionally
encrypted, and checked after every run.

[Install](#install) · [Build from source](#build-from-source) · [Use](#use) ·
[How it works](#how-it-works) · [Monitoring](#monitoring-with-prometheus-and-grafana) ·
[Architecture](docs/ARCHITECTURE.md) · [Design](docs/DESIGN.md)

## Install

### Linux

Build it, then install it for your user. No root is needed:

```bash
cargo build --release
```

```bash
./dist/install-user.sh
```

This puts `lifeboat` in `~/.local/bin` and adds it to the application menu. That is all
user jobs need: your home and any other folder you can read.

To back up the whole computer, or anything only root can read, install it system-wide
as well:

```bash
sudo ./dist/install.sh
```

This adds `/usr/local/bin/lifeboat`, a polkit rule so the app can ask for your password,
and a system timer for administrator jobs.

Network shares need gvfs for user jobs and cifs-utils for administrator jobs (Debian
and Ubuntu package names):

```bash
sudo apt install gvfs-backends gvfs-fuse cifs-utils
```

### Windows

Run `Lifeboat-Setup-5.0.0.exe` ([how to build it](#the-windows-installer)). It installs
for your user only, without administrator rights, and adds Lifeboat to the Start menu.
Scheduled backups run through Task Scheduler; the app sets that up with your first
scheduled job. Uninstalling keeps your settings (`%APPDATA%\Lifeboat`) and your backups.

On Windows:

- Jobs back up folders and drives as your user. Administrator jobs and "the whole
  computer" are Linux only.
- File owners and permissions are not stored. Read-only files stay read-only.
- Commands before and after a job run through `cmd`.

## Build from source

You need Rust 1.89 or newer ([rustup.rs](https://rustup.rs)).

```bash
cargo build --release
```

```bash
cargo test --workspace
```

The program is `target/release/lifeboat`. The tests cover full and incremental backups
(plain, compressed, encrypted), restores with each conflict rule, checks that find and
heal damage, retention, reading older repositories, stopping a run, and the
single-instance hand-off.

The same tests run for Windows under [Wine](https://www.winehq.org), once MinGW is
installed (see below):

```bash
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine cargo test --target x86_64-pc-windows-gnu --workspace
```

### The Windows installer

**From Linux**, cross-compiled. Install MinGW and NSIS once:

```bash
sudo apt install mingw-w64 nsis
```

```bash
./dist/windows/build.sh
```

**On Windows**, with Rust and [NSIS](https://nsis.sourceforge.io) installed, in
PowerShell:

```powershell
.\dist\windows\build.ps1
```

Both write `target/Lifeboat-Setup-<version>.exe`, about 4 MB. It needs nothing that
Windows 10 or 11 does not already have. They add the Rust target if it is
missing, put the Inter fonts next to the program (it falls back to Segoe UI without
them) and build the installer from [dist/windows/lifeboat.nsi](dist/windows/lifeboat.nsi).
The icon is drawn by [dist/icons/make-icon.py](dist/icons/make-icon.py).

## Use

| Page | What it is for |
|---|---|
| **Home** | every job on one time axis: restore points, failures, missed and planned runs |
| **Jobs** | all jobs in a sortable table, with the latest runs of the chosen one |
| **Files** | pick a moment, browse or search it, see a file's versions, restore |
| **Activity** | every run with its log |
| **Places** | where backups go, how full they are, and *Find backups here* after a reinstall |
| **Settings** | scheduler, pause, notifications, appearance, the recovery sheet |

The action bar backs up, restores, rehearses, checks, copies and edits the chosen job.
<kbd>Ctrl</kbd> <kbd>K</kbd> searches actions and files. Starting Lifeboat a second time
brings the open window to the front.

What a job can do:

- **Keep longer, store less**: the newest N restore points, then one a day, week, month and year.
- **Second copy**: copy each backup to another place, and read from it when the first is out of reach.
- **Restore rehearsal**: bring random files back on a schedule and compare them with the originals.
- **Unusual changes**: warn and pin the last good backup when half or more of the files change or vanish at once.
- **Pins**: keep a moment forever, with a note.
- **Conditions**: wait for the charger or an unmetered network, limit speed, run commands before and after.
- **Recovery sheet**: one printable page on how to get everything back on a new computer.

### Command line

Everything the window does is also a command. `lifeboat --help` lists them all:

```text
lifeboat run JOB [--full]              back up now
lifeboat run-due                       run what is due (the scheduler calls this)
lifeboat stop SESSION                  stop a run
lifeboat verify JOB [--point ID] [--quick]
lifeboat restore JOB POINT [--path P]... [--to DIR] [--overwrite | --keep-both]
lifeboat points JOB [--rescan]         list restore points
lifeboat find JOB NAME                 search every restore point
lifeboat history JOB PATH              every version of one file
lifeboat diff JOB OLD NEW              what changed between two points
lifeboat pin JOB POINT [--note TEXT]   keep a point forever (unpin to undo)
lifeboat rehearse JOB | copy JOB | estimate JOB
lifeboat find-backups PLACE            take over backups found on a place
lifeboat pause [HOURS] | resume
lifeboat scheduler [--remove]
lifeboat recovery-sheet
lifeboat check [--json | --prometheus] exit code: 0 fine, 1 warning, 2 at risk
lifeboat metrics [--listen ADDRESS]    serve metrics to Prometheus
```

JOB is a job's name or id. On Linux, add `--system` to work on administrator jobs;
that needs root (`pkexec` or `sudo`).

## How it works

```text
          ┌──────────────── lifeboat, one program ────────────────┐
          │   window (gui/)                 command line (cli.rs)  │
          └──────┬──────────────────────────────────┬─────────────┘
                 │ draws snapshots                   │ runs tasks
                 ▼                                   ▼
   lifeboat-core     snapshot · edits · requests · launching · scheduler
                 │
                 ▼
   lifeboat-engine   backup · restore · check · retention · health · metrics
                 │                                   │
        settings and state                 a repository on each place
   ~/.config, ~/.local/share          <place>/Lifeboat/<job>/
   (Windows: %APPDATA%, %LOCALAPPDATA%)   repo.json · objects/ · points/
```

- **Three crates, one direction.** `lifeboat-engine` knows how to back up and nothing
  about windows or systemd. `lifeboat-core` turns the files on disk into a snapshot the
  window draws, and turns clicks into edits and tasks. `lifeboat` is the window and the
  command line.
- **Every task is its own process.** A backup started from the window keeps running if
  the window closes or crashes. The window only reads what the run writes down.
- **Content-addressed storage.** Each file's content is stored once, named by its hash.
  Every restore point is complete on its own, yet a run only reads files whose size or
  date changed. Deleting old points removes only data no point uses any more.
- **Failing safely.** A restore point exists only once its file list is written, and
  that is the last step. A full disk, a pulled cable or a stopped run leave the backups
  as they were. An unmounted disk is noticed, not mistaken for an empty one.
- **Encryption** (optional): XChaCha20-Poly1305 in 1 MiB frames, under keys wrapped
  with an Argon2id key from your password. Names in the repository are keyed hashes, so
  they give nothing away. Without the password the backups cannot be read.
- **Platform code in one place.** What differs between Linux and Windows (disk space,
  permissions, processes, mounting disks and shares) lives in
  [sys.rs](crates/engine/src/sys.rs) and [dest.rs](crates/engine/src/dest.rs). The rest
  is the same code on both.
- **egui** draws the window: pure Rust, one binary, nothing to install at runtime, native
  on Wayland, X11 and Windows, and quick with big tables and file trees.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) goes through the data flow, the files and
the rules the engine keeps.

## Monitoring with Prometheus and Grafana

Lifeboat can report how every job is doing to Prometheus. Grafana shows it, and alerts
tell you when a backup is overdue, has failed, or its place fills up. This pays off with
several computers, or when nobody opens the app for weeks.

![The Lifeboat dashboard in Grafana](docs/img/grafana.png)

### 1. Serve the metrics

```bash
lifeboat metrics
```

This answers on `http://127.0.0.1:9437/metrics`. It reads the current state for every
request, so the numbers are always fresh and it does nothing in between. Try it with
`curl -s 127.0.0.1:9437/metrics`.

To keep it running on Linux, use the included systemd user unit:

```bash
cp dist/lifeboat-metrics.service ~/.config/systemd/user/
```

```bash
systemctl --user enable --now lifeboat-metrics.service
```

On Windows, start it at logon with Task Scheduler, in PowerShell:

```powershell
schtasks /Create /TN "Lifeboat\Metrics" /SC ONLOGON /TR "`"$env:LOCALAPPDATA\Programs\Lifeboat\Lifeboat.exe`" metrics"
```

It listens on 127.0.0.1 only. For a Prometheus on another machine, give an address, for
example `lifeboat metrics --listen 192.168.1.20:9437`. The page names your jobs and
places, so open the port to your Prometheus only.

### 2. Start Prometheus and Grafana

[docs/monitoring](docs/monitoring) is a complete example: Prometheus with the alert
rules, and Grafana with the dashboard already loaded.

```bash
cd docs/monitoring
```

```bash
docker compose up -d
```

The containers reach your computer as `host.docker.internal`, which on Linux is the
Docker bridge, so let Lifeboat listen there (`ip -4 addr show docker0` shows the
address):

```bash
lifeboat metrics --listen 172.17.0.1:9437
```

Then open Grafana at <http://localhost:3000> (admin / admin, then choose a password).
**Backups → Lifeboat backups** shows how many jobs are protected, the oldest last backup,
a line per job, and how space, duration and new data develop. In Prometheus at
<http://localhost:9090>, *Status → Targets* should list `lifeboat` as up.

Already running Prometheus? Add the scrape job from
[prometheus.yml](docs/monitoring/prometheus.yml), load
[lifeboat-alerts.yml](docs/monitoring/lifeboat-alerts.yml), and import
[lifeboat-dashboard.json](docs/monitoring/grafana/lifeboat-dashboard.json) into Grafana.
Give every computer its own `computer` label; the dashboard filters by it. The dashboard
is generated by [make-dashboard.py](docs/monitoring/grafana/make-dashboard.py): change
that and run it again rather than editing the JSON.

### Alerts

| Alert | Fires when |
|---|---|
| `LifeboatNotReporting` | Prometheus could not reach Lifeboat for 15 minutes |
| `LifeboatBackupTooOld` | a switched-on job has had no good backup for 36 hours |
| `LifeboatBackupFailed` | the last run of a job failed |
| `LifeboatJobAtRisk` | Lifeboat itself has rated a job "at risk" for an hour |
| `LifeboatDamageFound` | the last check found damaged backup data |
| `LifeboatPlaceAlmostFull` | a place has had less than 10 % free for an hour |

### Metrics

Job metrics carry the labels `backup` (the job's name), `id` and `scope` (`user` or
`admin`). Times are Unix seconds.

| Metric | Meaning |
|---|---|
| `lifeboat_job_health` | 0 protected, 1 not protected yet, 2 needs attention, 3 at risk |
| `lifeboat_job_issues` | how many problems Lifeboat sees with the job |
| `lifeboat_job_enabled`, `lifeboat_job_running` | 1 or 0 |
| `lifeboat_job_last_success_timestamp_seconds` | the last good backup |
| `lifeboat_job_last_run_timestamp_seconds` | the last run of any result |
| `lifeboat_job_last_run_result` | 0 success, 1 warnings, 2 failed, 3 stopped |
| `lifeboat_job_next_run_timestamp_seconds` | the next scheduled run |
| `lifeboat_job_last_run_duration_seconds` | how long the last backup took |
| `lifeboat_job_last_run_files`, `…_bytes`, `…_written_bytes`, `…_skipped_files` | what the last backup saw, stored and skipped |
| `lifeboat_job_restore_points`, `lifeboat_job_repository_bytes` | restore points kept, and the space they take |
| `lifeboat_job_last_check_timestamp_seconds`, `lifeboat_job_last_check_ok` | the last integrity check |
| `lifeboat_job_last_rehearsal_timestamp_seconds`, `lifeboat_job_rehearsal_ok` | the last restore rehearsal |
| `lifeboat_job_second_copy_timestamp_seconds` | the last copy to the second place |
| `lifeboat_place_size_bytes`, `lifeboat_place_free_bytes` | the disk a job backs up to, as its last backup saw it |
| `lifeboat_job_info` | always 1; its `place` label names where the job backs up to |
| `lifeboat_scheduler_paused` | 1 while scheduled runs are paused |
| `lifeboat_build_info` | always 1, with `version` and `os` |

Without a server, `lifeboat check --prometheus` prints a smaller set (health, last
success, restore points, size, second copy, rehearsal) for node_exporter's textfile
collector:

```bash
lifeboat check --prometheus > /var/lib/node_exporter/textfile/lifeboat.prom
```

## When something goes wrong

- **The place is full, unplugged or offline**: the backup stops and says so. No half-finished restore point is made and nothing old is cleaned up.
- **A check cannot read the place**: it stops. Only data with a wrong checksum counts as damaged.
- **A disk is not mounted**: Lifeboat knows how many restore points should be there and does not start over in the empty folder.
- **A chosen folder is missing**: older restore points stay, so the folder is not cleaned out of the backups.
- **A restore does not fit**: it is refused before anything is written.
- **The first place is damaged**: the second copy keeps its own good version.

Errors say what was tried, why it failed and where things stand now, for example:
*The backup stopped and no restore point was made: Cannot save backup data in /mnt/x:
no space left, error 28.*

## License

Lifeboat is free software: you can redistribute it and/or modify it under the terms of
the GNU General Public License as published by the Free Software Foundation, either
version 3 of the License, or (at your option) any later version.

Lifeboat is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY;
without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR
PURPOSE. See [LICENSE](LICENSE) for the full text of the GNU General Public License
version 3.

The Windows installer includes the Inter fonts under the SIL Open Font License.
