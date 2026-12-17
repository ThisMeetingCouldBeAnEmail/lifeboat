# Design

**One idea:** a backup is a moment you can go back to, so the home screen is time itself. Each job is a lane on one shared axis. The past is solid, now is a line, the future is hollow. Everything else is kept quiet so that this reads at a glance.

Tokens and components live in `crates/app/src/gui/theme.rs`. Pages never name a colour of their own.

## Colour

Graphite surfaces made to sit next to WhiteSur dark. Mint was chosen because the desktop's own accent is blue: Lifeboat stays recognisable and blue stays free for jobs.

| Token | Dark | Light | Use |
|---|---|---|---|
| `bg` | `#1A1B1E` | `#F1F2F5` | window |
| `menu` / `menu_on` | `#202124` / `#34363B` | `#E6E8EC` / `#FFFFFF` | side menu and its chosen entry |
| `surface` | `#25262A` | `#FFFFFF` | groups, dialogs |
| `raised` / `lifted` | `#34363B` / `#43454C` | `#E7E8EC` / `#D9DBE1` | controls, and under the pointer |
| `text` / `sub` / `faint` | `#F4F5F7` / `#B0B3BB` / `#8B8E97` | `#1B1C1F` / `#55585F` / `#6D7079` | three levels, no more |
| `accent` | `#45D4B4` | `#087A63` | safe, now, the main action |
| `warn` | `#FFC94D` | `#966000` | needs a look |
| `bad` | `#FF6F66` | `#C4342B` | not safe, and destructive actions |
| `hues` | six | six | one per job, the same everywhere |

Status is never colour alone: a tick, an empty ring, a triangle and a cross.

## Type, space, shape

Inter for text, Inter Display from 19 px up, monospace only for log times. On Windows the installer ships Inter next to the program; without it the app falls back to Segoe UI, which has the same proportions. Text 14, secondary 12.5 to 13, group titles 16, page titles 20 to 26. Groups have radius 14 and no border, controls radius 9 and height 32, dialogs radius 18.

## Shell

| Part | Holds | Rule |
|---|---|---|
| Side menu, 224 px | where you can go, and how things stand there | a number is always the answer to "how many?", and clicking it shows exactly those |
| Icon strip, 64 px | the same below a window width of 1120 px | a dot replaces the number |
| Action bar | what can be done with the chosen job | icon over name; unusable actions stay visible and say why |
| Menu foot | what is happening right now | one line, with a bar while something runs |

## Components

| Component | Use | Not for |
|---|---|---|
| `button` Primary | the one thing to do here | more than one per view |
| `button` Normal / Quiet / Danger | other actions / inside a row / loses something | |
| `switch_row` | a setting that is on or off | picking items in a list (`tick`) |
| `segments` | two to five exclusive choices | long or changing lists (combo box) |
| `row` | text left, control right, both centred | |
| `level_mark` | health, as shape and colour | decoration |
| `tile` | a job or place | plain files |
| `modal` | a short task or a question before a loss | anything longer: that gets a page |

All controls can be reached with Tab, show a focus ring and carry a name for screen readers. Ctrl 1 to 6 switch pages, Ctrl K opens search, Ctrl F finds a file, Ctrl N makes a backup, Esc closes.

## Words

Say what the person gets, not what the program does: "Find backups here", not "Scan repository". Name the consequence before something is lost. A button keeps its name through the whole flow.

An error says what was tried, why it failed and what state things are in now: "The backup stopped and no restore point was made: Cannot save backup data in /mnt/x: no space left, error 28". It never claims more than the program knows. `errors::tell` builds these.

## Icon

A lifebuoy, the same drawing as the logo in the side menu, on a graphite tile with rounded corners: ring in `#F2F2F7`, bands in the accent. `dist/icons/make-icon.py` draws it at every size Windows asks for, so it is never a scaled-down bitmap.

## Outside the app

The Grafana dashboard in `docs/monitoring` uses the same three status colours and the same words: *Protected*, *Not protected yet*, *Needs attention*, *At risk*. Someone who knows the app reads the dashboard without a legend.
