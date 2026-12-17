# Architecture

Lifeboat has no server. The window, the command line and the timers are the same binary, and they meet in files on disk.

```
config.json  state.json  sessions/*.json
        │ read by one background thread
        ▼
  snapshot::Watcher ──► Arc<Snapshot> ──► window (draws, never reads disk)
                                              │
            ┌─────────────────────────────────┤ the only three ways out
            ▼                ▼                ▼
       edit::Edit     request::Request    launch::Task
     change settings   ask a repository   start a backup, check, restore…
            │                │                │
            └── own files, or pkexec lifeboat --system … ──► engine ──► repository
```

| Crate | Job | Knows nothing about |
|---|---|---|
| `lifeboat-engine` | repositories, backup, restore, retention, schedule, health, metrics | windows, systemd, pkexec |
| `lifeboat-core` | snapshot, edits, requests, launching, scheduler, notifications | drawing, argument parsing |
| `lifeboat` | the window (`gui/`) and the command line (`cli.rs`) | file formats |

### A tour of the engine

| Module | Holds |
|---|---|
| `model` | what is in config.json: jobs, places, settings |
| `store` | where files live, state.json, sessions, locks, atomic writes |
| `repo` | one repository: objects, restore points, compression, encryption |
| `manifest` | the file list of a restore point |
| `ops` | backup, check, copy, rehearsal, restore, as plain functions over a repository |
| `runner` | a whole run of a job: lock, hooks, `ops`, clean-up, notifications, session log |
| `dest` | reaching a place: finding disks, mounting shares, unmounting after |
| `retention`, `schedule`, `conditions` | what to keep, when to run, when to wait |
| `health`, `metrics` | how a job stands, for the window, `check` and Prometheus |
| `errors` | turning an error chain into one sentence for people |
| `sys` | everything that differs between Linux and Windows |

## Why it is built this way

- **One direction.** Pages read a finished `Snapshot`. Changes go to disk, the watcher notices, a new snapshot arrives. No page has its own copy of the truth, so the window and `lifeboat check` cannot disagree.
- **Nothing happens when nothing changed.** The watcher compares file times first. Only a real change is read and redrawn.
- **The window never waits.** Anything slow runs through `App::background(label, work, then)`. Lifeboat 4 read files and called `systemctl` while drawing.
- **Tasks are processes.** Closing the window, or the window crashing, never interrupts a backup.
- **Administrator jobs use the same calls.** `request::call(scope, …)` and `edit::apply(…)` run directly for your own jobs and through `pkexec` for administrator jobs.
- **One place for platform code.** `sys.rs` has a Linux half and a Windows half with the same functions: disk space, permissions, owners, links, process checks, stop signals, error codes. `dest.rs` does the same for disks and shares. Everything else is shared, and so are the tests: all but seven (links, permission bits, `sh` hooks, Lifeboat 3) run on Windows too.
- **Moving a job is safe.** A job that changes between you and the administrator is written to its new home first and removed from the old one after. Cancelling the password prompt loses nothing.

## Files

| Path | Holds |
|---|---|
| `~/.config/lifeboat/config.json`, `secrets.json` (0600) | jobs, places, settings, passwords |
| `~/.local/share/lifeboat/state.json` | last runs, restore points, sizes |
| `~/.local/share/lifeboat/sessions/` | one JSON file per run, with its log |
| `/etc/lifeboat`, `/var/lib/lifeboat` | the same for administrator jobs |
| `%APPDATA%\Lifeboat`, `%LOCALAPPDATA%\Lifeboat` | settings and data on Windows |
| `<place>/Lifeboat/<job id>/` | `repo.json`, `objects/`, `points/`, `pins` |

`LIFEBOAT_CONFIG_DIR`, `LIFEBOAT_DATA_DIR`, `LIFEBOAT_SYSTEM_CONFIG_DIR` and `LIFEBOAT_SYSTEM_DATA_DIR` move them. With `LIFEBOAT_CONFIG_DIR` set, Lifeboat treats the setup as a sandbox: it sends no notifications and refuses to touch systemd.

## Rules the engine keeps

- Retention keeps the newest N points, then one per day, week, month and year as configured. Pinned points and points without a readable date are never removed.
- A second copy is refused when the source is empty, belongs to another repository, or shares no restore point with the copy. A broken first place cannot empty the second.
- Reading fails over to the second copy. Writing never does.
- A failed *file* is skipped and reported. A failed *place* (`errors::PlaceFailed`) ends the run: no restore point, no clean-up.
- A list that breaks off is an error, never a shorter list. Clean-up decides what to delete from these lists.
- `repo.json` holds the keys and is never written over. "Cannot look" is not "there is none".
- Folders above a repository are never created while it is in use, so an unmounted disk is not refilled.
- Clean-up and restore exclude each other with a lock. Files are read on several threads (`util::parallel`), results are handled on one.
- A backup in which at least half of 40 or more files changed or vanished gets a warning, and the point before it is pinned.

## Looking at the window without a screen

`LIFEBOAT_SHOT_DIR=dir lifeboat` walks through every page, saves pictures and closes. With `LIFEBOAT_SHOT_SCRIPT=file` it follows a script of clicks and keys through the normal input path (see `gui/shots.rs`). `LIFEBOAT_SHOT_SIZE=960x640` sets the window size. At the end it prints how long frames took. `cargo run --release --example readspeed -- REPO` times listing and checking a repository.

## Windows

The same program, built for `x86_64-pc-windows-gnu` (or MSVC). The differences are kept small on purpose:

| | Linux | Windows |
|---|---|---|
| Scheduler | systemd user timer `lifeboat-scheduler.timer` | Task Scheduler task `Lifeboat\Scheduler`, every 5 minutes |
| One window | Unix socket in `$XDG_RUNTIME_DIR` | TCP on 127.0.0.1, port written to a private file |
| Stopping a run | cancel file, then SIGTERM | cancel file |
| Removable disks | found by filesystem UUID, mounted if needed | found by volume serial; Windows mounts them |
| Network shares | gio (user) or mount.cifs (administrator) | `WNetAddConnection2`, no drive letter |
| Notifications | `notify-send` | a PowerShell toast |
| Administrator jobs | through pkexec | not available |

## Metrics

`lifeboat metrics` is a small HTTP server in `cli.rs` that answers `GET /metrics` with `metrics::render`, built fresh for each request from the same files the window reads. It answers one request at a time on one thread and keeps no state, so it costs nothing between scrapes; a client that says nothing is dropped after 5 seconds. Labels are `backup`, `id` and `scope`; `job` is avoided because Prometheus sets that label itself. The example setup is in [monitoring/](monitoring/), and the README explains it.
