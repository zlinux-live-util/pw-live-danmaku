# pw-live-danmaku

**A terminal-first Bilibili live chat viewer with an optional transparent PipeWire video node for OBS.**

[English](README.md) · [简体中文](README.zh-CN.md)

The program is a single Rust binary. A terminal UI (`--tui`, the default) is the main interface;
`--overlay` additionally publishes the same chat as a transparent video node, or runs the overlay
alone with `--overlay` and no TUI. The only C++ left is a thin bridge to
[`pw-video-simple-interface`](https://github.com/zlinux-live-util/pw-video-simple-interface) for
PipeWire. There is no browser, no child process, no IPC daemon and no systemd unit.

## Features

- **TUI first**: scrollback, per-role colours, emote/RTF parsing, and avatar images over
  Kitty / Sixel / iTerm2 / half-block terminals with an initial-letter fallback
  (`--no-images` disables image lookups)
- **TUI stats in the top-right corner**: Bilibili popularity/heat (`人气`; the public `online`
  field, not a concurrent viewer count), room audience rank count (`房间观众`), cumulative
  watched (`看过`), and the current rank #1 (`榜一 NAME (score)`). Values combine live room
  WebSocket events with a periodic room-page poll, so they work for both sources. The PipeWire
  overlay shows chat only, without the stats block
- **Optional PipeWire overlay**: a transparent BGRA video node rendered offscreen with
  CPUI as a pure-CPU target, showing the same chat rows
- **Two Bilibili sources**: the room WebSocket (`--source web`, cookie optional) or the official
  live open platform (`--source official`, AccessKey + project id + anchor identity code)
- **Automatic reconnection** for both sources with exponential backoff (1s up to 30s); the official
  source always calls `/v2/app/end` after a session and before reconnecting
- **Message merging**: entry notices and repeated gifts from the same viewer are folded into one
  row (configurable)
- **History across restarts**: `--history N` saves the last N rows to JSON, restores them
  on the next run (paid messages are not saved)
- **Local WebSocket feed**: `--ws [PORT]` broadcasts every published row to a loopback WebSocket as
  a typed tab-separated text frame; `--ws-rtf` adds Resonite rich-text tags. Format:
  [docs/ws-protocol.md](docs/ws-protocol.md)
- **KDL config file** with precedence
  `defaults < config file < PW_LIVE_DANMAKU_* environment < CLI flags`
- **Offline tools**: `--demo` draws fixed sample messages; `--dump FILE` renders one frame to PNG
  without PipeWire; `--count N` / `--seconds N` bound a run

## Install

### From source

```bash
# Dependencies (Arch)
sudo pacman -S --needed base-devel rust cargo pkgconf libpipewire openssl fontconfig

git submodule update --init --recursive   # pw-video-simple-interface (PipeWire node)
cargo build --release                     # -> target/release/pw-live-danmaku
cargo install --path . --locked           # -> ~/.cargo/bin/pw-live-danmaku
```

The Rust crate renders the overlay through CPUI's `Offscreen` target directly into a transparent
BGRA-compatible snapshot, without creating a window or event loop; see
[docs/development.md](docs/development.md). This branch depends on the local CPUI checkout at
`../cpui/crates/cpui`. `build.rs` compiles only `cpp/pw_bridge.cpp` and the
`lib/pw-video-simple-interface` submodule.

## Usage

```bash
pw-live-danmaku                              # TUI using the default config
pw-live-danmaku --room 545068                # web source + TUI
pw-live-danmaku --overlay                    # PipeWire overlay only
pw-live-danmaku --tui --overlay              # TUI and overlay together
pw-live-danmaku --room https://live.bilibili.com/545068
```

### Config file

The default path is `$XDG_CONFIG_HOME/pw-live-danmaku/config.kdl` (or
`~/.config/pw-live-danmaku/config.kdl`). `--config PATH` overrides it; a missing default file is
fine, while an explicitly given file must exist. Keep it `chmod 600` when it holds credentials.

```kdl
room "1746707149"
source "official"              // "web" (default) or "official"

official {
    access-key-id "..."
    access-key-secret "..."
    project-id 3548765272538059
    identity-code "..."
}

node "pw-live-danmaku"
size "480x350"
fps 24
font "Zpix"
font-size 28
card-font-size 28
cookie-file "~/.config/pw-live-danmaku/cookie"

history 20
history-file "~/.config/pw-live-danmaku/history.json"

ws 7789
ws-rtf #true

// tui #true                  // default when neither is set
// overlay #true              // can be combined with tui
```

Full keys, environment variables and precedence are in [docs/config.md](docs/config.md); the
open-platform lifecycle and error codes are in [docs/official.md](docs/official.md).

### TUI keys

| Key | Action |
| --- | --- |
| `q`, `Esc`, `Ctrl-C` | quit |
| `↑` / `k`, `↓` / `j` | scroll one line |
| `PgUp`, `PgDn` | scroll one page |
| `Home` / `g`, `End` / `G` | jump to top / bottom |
| `c` | clear the view |
| `i` | toggle images |

The header shows connection status, message count and source/room; the top-right shows the current
stats. The footer shows source, status and key hints.

### OBS overlay

OBS's built-in `linux-pipewire` source cannot select arbitrary PipeWire nodes. Use
[obs-pwvideo](https://github.com/tasokait/obs-pwvideo):

1. Start `pw-live-danmaku --overlay` (or `--tui --overlay`).
2. In OBS add **PipeWire Video**, pick **Live Chat** (node description `--desc`), and connect to the
   node name (`--node`, default `pw-live-danmaku`).
3. Set the source width/height to exactly `--size`. A smaller negotiated size is clipped, not scaled.

### Verify without OBS or network

```bash
pw-live-danmaku --demo --dump /tmp/panel.png
pw-live-danmaku --room 545068 --dump /tmp/live.png --count 3 -v
pw-live-danmaku --room 545068 --seconds 20 -v
websocat ws://127.0.0.1:7789/           # with ws enabled in config/CLI
```

### Cookies (web source)

An anonymous web connection masks nicknames. To get real names, save a browser cookie into a
`chmod 600` file and point `--cookie-file` at it (preferred over `--cookie`, which is visible in
`ps(1)`). Details: [docs/cookies.md](docs/cookies.md).

## Options

| Option | Default | Description |
| --- | --- | --- |
| `--config PATH` | XDG config path | KDL configuration file |
| `--room ID\|URL` | required for `web` | Room number or live URL (short links resolve) |
| `--source web\|official` | `web` | Chat source |
| `--cookie STR` / `--cookie-file PATH` | | Web cookie (file preferred; `~` expands) |
| `--access-key-id`, `--access-key-secret`, `--project-id`, `--identity-code` | | Official platform credentials |
| `--tui`, `--overlay` | TUI if neither | Independent switches; both may be given |
| `--no-images` | off | Disable TUI image lookups |
| `--max-messages N` | `300` | TUI scrollback length |
| `--size WxH` | `480x1080` | Overlay canvas size |
| `--fps N` | `30` | Overlay frame-rate ceiling |
| `--node NAME` / `--desc TEXT` | `pw-live-danmaku` / `Live Chat` | PipeWire node identity and display description |
| `--font NAME`, `--font-size N`, `--card-font-size N`, `--font-file PATH` | | Fonts (chain, sizes in px, extra files) |
| `--entry-merge MS` / `--gift-merge MS` | `5000` / `3000` | Merge windows in ms; `0` disables |
| `--history N` | `0` | Rows kept on disk and restored into the window |
| `--history-file PATH`, `--history-label TEXT` | | History path; legacy divider label (parsed, not drawn) |
| `--ws [PORT]` / `--ws-rtf` | off / off | Loopback WebSocket feed on `127.0.0.1` (default port `8765`) and rich-text mode |
| `--demo` | | Fixed sample messages, no network |
| `--dump FILE` | | Render one frame to PNG and exit |
| `--count N`, `--seconds N` | `0` | Stop after N published rows or N seconds |
| `--verbose`, `-v` | | Protocol/status/message logging |
| `--version`, `--help` | | Version / option summary |

Every option except `--no-images` and `--max-messages` has a KDL node and a `PW_LIVE_DANMAKU_*`
environment variable; see [docs/config.md](docs/config.md).

## Documentation

| Document | Contents |
| --- | --- |
| [docs/config.md](docs/config.md) | KDL config, environment variables, precedence, errors |
| [docs/official.md](docs/official.md) | Bilibili live open platform lifecycle, event mapping, troubleshooting |
| [docs/ws-protocol.md](docs/ws-protocol.md) | Loopback WebSocket frame format (types, fields, RTF) |
| [docs/history.md](docs/history.md) | History file behaviour and format |
| [docs/cookies.md](docs/cookies.md) | Getting and passing a cookie safely |
| [docs/development.md](docs/development.md) | Architecture, Rust/C++ boundary, build, tests, repository layout |
| [docs/internals.md](docs/internals.md) | Protocol findings and measurements from the original implementation |

## Not implemented

- **Twitch**: only Bilibili is supported.
- **Automatic room detection**: the room number must be supplied.
- **Voice messages** (`dm_type == 2`) are drawn as ordinary text.

## License

MIT; see [LICENSE](LICENSE). System libraries are dynamically linked under their own licences; see
[docs/development.md](docs/development.md).
