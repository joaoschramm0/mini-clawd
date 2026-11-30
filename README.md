<p align="center">
  <img src="assets/mascote.png" width="120" alt="Mini Clawd">
</p>

<h1 align="center">Mini Clawd</h1>

<p align="center">
  A tiny floating widget for Windows that shows what your <b>Claude Code</b> sessions are doing — with a cute pixel buddy on top.<br>
  <sub>Um widget flutuante para Windows que mostra o andamento das suas sessões do Claude Code.</sub>
</p>

> **Unofficial.** Mini Clawd is a community project and is not affiliated with, endorsed by, or sponsored by Anthropic. "Claude" and "Claude Code" are trademarks of Anthropic.

---

## What it does

- 🟢 **Working** · 🟡 **Waiting for you** · ⚪ **Idle** — counts at a glance in a small, rounded, always-on-top bar.
- 🟢 **Plan usage ring** next to ▾: fills up with your 5-hour limit usage (green → yellow at 70% → red at 90%; gray when the data is stale). Open the list to see the 5-hour and weekly bars and when the window resets.
- Click **▾** to see each session: title, project and how long ago it was active.
- **Click a session to jump straight to it** in the Claude desktop app.
- The buddy stays still and only animates when something happens:
  - a session **finished** → happy face `> <` and a little hop;
  - a session is **waiting for you** → jumps, waves and shows a speech bubble.
- Lives in the system tray (left-click to show/hide, right-click → *Quit*).
- **Closes itself** ~10 s after Claude is closed.

## Privacy

Mini Clawd runs 100% locally. It reads only the **tail** of the session files Claude Code writes to
`%USERPROFILE%\.claude\projects\*.jsonl` and keeps only **title, project folder name, state and timestamp**.
It never reads out, stores or sends the content of your conversations. The only network activity is the optional plan-usage check described below, made through your own `claude` CLI.

## Compatibility

| | Works |
|---|---|
| Claude desktop app (Code tab) — Microsoft Store or installer | ✅ everything |
| Claude Code CLI only (no desktop app) | ✅ list & states · ⚠️ "open session" needs the desktop app |
| Claude on the web / Chat tab | ❌ those chats are not stored locally |
| macOS / Linux | ❌ not yet (PRs welcome) |

Requires Windows 10/11 with **WebView2** (already included in Windows 11).

## Install

1. Download `mini-clawd.exe` from the [Releases](../../releases) page.
2. Run it. That's it — no installer.

### Start together with Claude (optional)

Add a `SessionStart` hook to `%USERPROFILE%\.claude\settings.json` so the widget opens whenever a Claude Code session starts
(it never opens twice). Merge this into your existing `hooks` — don't replace them:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "shell": "powershell",
            "async": true,
            "timeout": 10,
            "command": "if (-not (Get-Process mini-clawd -ErrorAction SilentlyContinue)) { Start-Process \"C:/path/to/mini-clawd.exe\" }"
          }
        ]
      }
    ]
  }
}
```

## Plan usage (5-hour / weekly limits)

Mini Clawd shows your plan usage without touching your credentials. It takes the most recent value from:

1. **A tiny periodic check** — runs `claude -p "ok"` with Haiku, no tools, no MCP and no settings, and reads the official `rate_limit_event` it returns. Every **10 min** while a session was active in the last 15 min, every **60 min** otherwise, and skipped when another source already has fresher data. Each check costs about **US$ 0.001** (~5k tokens) and counts toward your plan usage.
2. The Claude desktop app's local usage history (`%LOCALAPPDATA%\Claude-Data\claude_*\plan-usage-history.json`), when present.
3. Optionally, your Claude Code status line: add a line to your status line script that saves its `rate_limits` field to `~/.claude/mini-clawd-usage.json`.

The ring turns gray if no fresh value arrived in the last 75 minutes.

## How states are detected

| Session | Shown as |
|---|---|
| Claude is replying / using tools (activity in the last 10 min) | 🟢 Working |
| Claude finished its turn less than 1 h ago | 🟡 Waiting for you |
| Finished more than 1 h ago | ⚪ Idle |
| No activity for 2 h | removed from the list |

These thresholds are constants at the top of `src-tauri/src/main.rs`.

## Build from source

Requirements: [Rust](https://rustup.rs) (stable) and Windows with WebView2.

```powershell
cd src-tauri
cargo build --release
# -> src-tauri/target/release/mini-clawd.exe
```

To regenerate the icons from `assets/mascote.png`:

```powershell
npx @tauri-apps/cli@2 icon assets/mascote.png -o src-tauri/icons
```

## Project layout

```
dist/index.html          UI (bar, list, pixel buddy, animations)
src-tauri/src/main.rs    session reader, open-session link, tray, auto-close
src-tauri/tauri.conf.json window: transparent, frameless, always on top
assets/mascote.png       buddy artwork (source of the icons)
```

## Footprint

~3 MB executable · ~95 MB RAM total (mostly WebView2) · ~0% CPU when idle.

## License

[MIT](LICENSE)
