#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Mini Clawd: widget flutuante que mostra o estado das sessões do Claude Code.
//! Lê só o final dos arquivos .jsonl em ~/.claude/projects que mudaram, e devolve
//! apenas título, projeto, estado e horário — nunca o conteúdo das conversas.

use serde::Serialize;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, State,
};

const TAIL_BYTES: u64 = 256 * 1024;
// sessões sem atividade há mais de 2h somem da lista
const RECENT: Duration = Duration::from_secs(2 * 3600);
const WORKING_STALE_MS: u64 = 10 * 60 * 1000;
const WAITING_STALE_MS: u64 = 60 * 60 * 1000;

#[derive(Clone, Copy, PartialEq)]
enum Last {
    Unknown,
    Busy,  // assistente chamou ferramenta / usuário mandou algo / resposta em andamento
    Done,  // assistente terminou o turno ou foi interrompido
}

struct Cached {
    mtime: SystemTime,
    len: u64,
    last: Last,
    last_ms: u64,
    title: String,
    project: String,
}

#[derive(Default)]
struct Cache(Mutex<HashMap<PathBuf, Cached>>);

#[derive(Serialize)]
struct Session {
    id: String,
    title: String,
    project: String,
    state: &'static str,
    age_ms: u64,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// "2026-11-26T12:44:32.485Z" -> epoch ms
fn parse_ts(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (hh, mm, ss) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let ms = if b.get(19) == Some(&b'.') { n(20, 23).unwrap_or(0) } else { 0 };
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hh * 3600 + mm * 60 + ss;
    u64::try_from(secs * 1000 + ms).ok()
}

fn scan(path: &PathBuf, prev: Option<&Cached>, mtime: SystemTime, len: u64) -> Cached {
    let mut out = Cached {
        mtime,
        len,
        last: Last::Unknown,
        last_ms: 0,
        title: prev.map(|p| p.title.clone()).unwrap_or_default(),
        project: prev.map(|p| p.project.clone()).unwrap_or_default(),
    };
    let Ok(mut f) = File::open(path) else { return out };
    let start = len.saturating_sub(TAIL_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return out;
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if f.read_to_end(&mut buf).is_err() {
        return out;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if start > 0 {
        lines.next(); // linha cortada
    }
    let mut agent_name = String::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match ty {
            "custom-title" => {
                if let Some(t) = v.get("customTitle").and_then(|t| t.as_str()) {
                    out.title = t.to_string();
                }
                continue;
            }
            "agent-name" => {
                if let Some(t) = v.get("agentName").and_then(|t| t.as_str()) {
                    agent_name = t.to_string();
                }
                continue;
            }
            _ => {}
        }
        if let Some(c) = v.get("cwd").and_then(|c| c.as_str()) {
            if let Some(name) = c.rsplit(['\\', '/']).find(|s| !s.is_empty()) {
                out.project = name.to_string();
            }
        }
        if v.get("isSidechain").and_then(|s| s.as_bool()) == Some(true) {
            continue;
        }
        let ts = v.get("timestamp").and_then(|t| t.as_str()).and_then(parse_ts);
        match ty {
            "assistant" => {
                let stop = v.pointer("/message/stop_reason").and_then(|s| s.as_str());
                out.last = if stop == Some("end_turn") || stop == Some("stop_sequence") { Last::Done } else { Last::Busy };
                if let Some(t) = ts { out.last_ms = out.last_ms.max(t) }
            }
            "user" => {
                let content = v.pointer("/message/content");
                let interrupted = match content {
                    Some(serde_json::Value::String(s)) => s.contains("[Request interrupted"),
                    Some(serde_json::Value::Array(a)) => a.iter().any(|x| {
                        x.get("text").and_then(|t| t.as_str()).is_some_and(|t| t.contains("[Request interrupted"))
                    }),
                    _ => false,
                };
                out.last = if interrupted { Last::Done } else { Last::Busy };
                if let Some(t) = ts { out.last_ms = out.last_ms.max(t) }
            }
            _ => {}
        }
    }
    if out.title.is_empty() {
        out.title = agent_name;
    }
    out
}

fn state_of(c: &Cached, now: u64) -> &'static str {
    let age = now.saturating_sub(c.last_ms);
    match c.last {
        Last::Busy if age < WORKING_STALE_MS => "working",
        Last::Done if age < WAITING_STALE_MS => "waiting",
        _ => "idle",
    }
}

#[tauri::command]
fn get_sessions(cache: State<Cache>) -> Vec<Session> {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return vec![];
    };
    let root = PathBuf::from(home).join(".claude").join("projects");
    let now_sys = SystemTime::now();
    let now = now_ms();
    let mut map = cache.0.lock().unwrap();
    let mut seen = Vec::new();
    let mut out = Vec::new();

    let Ok(dirs) = fs::read_dir(&root) else { return out };
    for dir in dirs.flatten() {
        let dname = dir.file_name().to_string_lossy().to_string();
        if dname.contains("AppData-Local-Temp") {
            continue; // perfis temporários internos
        }
        let Ok(files) = fs::read_dir(dir.path()) else { continue };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(md) = f.metadata() else { continue };
            let Ok(mtime) = md.modified() else { continue };
            if now_sys.duration_since(mtime).unwrap_or_default() > RECENT {
                continue;
            }
            let len = md.len();
            let fresh = match map.get(&p) {
                Some(c) if c.mtime == mtime && c.len == len => None,
                prev => Some(scan(&p, prev, mtime, len)),
            };
            if let Some(c) = fresh {
                map.insert(p.clone(), c);
            }
            let c = &map[&p];
            if c.last_ms == 0 {
                seen.push(p);
                continue;
            }
            let id = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            out.push(Session {
                title: if c.title.is_empty() { c.project.clone() } else { c.title.clone() },
                project: c.project.clone(),
                state: state_of(c, now),
                age_ms: now.saturating_sub(c.last_ms),
                id,
            });
            seen.push(p);
        }
    }
    map.retain(|k, _| seen.contains(k));
    let rank = |s: &str| match s { "waiting" => 0, "working" => 1, _ => 2 };
    out.sort_by(|a, b| rank(a.state).cmp(&rank(b.state)).then(a.age_ms.cmp(&b.age_ms)));
    out
}

/// Uso do plano (% das janelas de 5h e semanal).
#[derive(Serialize, Clone)]
struct Usage {
    five_hour: Option<f64>,
    seven_day: Option<f64>,
    resets_5h_ms: Option<u64>,
    updated_ms: u64,
    source: &'static str,
}

/// Fonte 1: histórico local que o app desktop grava
/// (%LOCALAPPDATA%\Claude-Data\claude_*\plan-usage-history.json). Só o %, sem reset.
fn usage_from_app() -> Option<Usage> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Claude-Data");
    let mut best: Option<Usage> = None;
    for d in fs::read_dir(base).ok()?.flatten() {
        if !d.file_name().to_string_lossy().starts_with("claude") {
            continue;
        }
        let Ok(text) = fs::read_to_string(d.path().join("plan-usage-history.json")) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let Some(last) = v.get("samples").and_then(|s| s.as_array()).and_then(|a| a.last()) else { continue };
        let t = last.get("t").and_then(|t| t.as_u64()).unwrap_or(0);
        let u = last.get("u");
        let get = |k: &str| u.and_then(|u| u.get(k)).and_then(|x| x.as_f64());
        if best.as_ref().map_or(true, |b| t > b.updated_ms) {
            best = Some(Usage { five_hour: get("fh"), seven_day: get("sd"), resets_5h_ms: None, updated_ms: t, source: "app" });
        }
    }
    best
}

/// Fonte 2: arquivo gravado pela status line do Claude Code no terminal (traz o reset).
fn usage_from_cli() -> Option<Usage> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let text = fs::read_to_string(PathBuf::from(home).join(".claude").join("mini-clawd-usage.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let rl = v.get("rate_limits")?;
    let pct = |k: &str| rl.pointer(&format!("/{k}/used_percentage")).and_then(|x| x.as_f64());
    Some(Usage {
        five_hour: pct("five_hour"),
        seven_day: pct("seven_day"),
        resets_5h_ms: rl.pointer("/five_hour/resets_at").and_then(|x| x.as_u64()).map(|s| s * 1000),
        updated_ms: v.get("updated").and_then(|x| x.as_u64())? * 1000,
        source: "cli",
    })
}

/// Fonte 3 (principal): consulta mínima e periódica ao Claude Code.
/// `claude -p` com Haiku, sem ferramentas, MCP nem configurações, devolve um
/// `rate_limit_event` com o uso oficial das janelas. Custa ~US$ 0,001 por consulta.
static PROBED: Mutex<Option<Usage>> = Mutex::new(None);

#[cfg(windows)]
fn probe_usage() -> Option<Usage> {
    use std::os::windows::process::CommandExt;
    let dir = std::env::temp_dir().join("mini-clawd-probe");
    let _ = fs::create_dir_all(&dir);
    let out = std::process::Command::new("claude")
        .args([
            "-p", "ok", "--model", "haiku",
            "--output-format", "stream-json", "--verbose",
            "--no-session-persistence", "--strict-mcp-config",
            "--setting-sources", "", "--disallowedTools", "*",
        ])
        .current_dir(&dir)
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v.get("type").and_then(|t| t.as_str()) != Some("rate_limit_event") {
            continue;
        }
        let w = v.pointer("/rate_limit_info/unifiedWindows")?;
        let pct = |k: &str| w.pointer(&format!("/{k}/utilization")).and_then(|x| x.as_f64()).map(|u| u * 100.0);
        return Some(Usage {
            five_hour: pct("five_hour"),
            seven_day: pct("seven_day"),
            resets_5h_ms: w.pointer("/five_hour/resetsAt").and_then(|x| x.as_u64()).map(|s| s * 1000),
            updated_ms: now_ms(),
            source: "probe",
        });
    }
    None
}

/// Há sessão com atividade recente? (algum .jsonl mexido nos últimos 15 min)
fn recently_active() -> bool {
    let Some(home) = std::env::var_os("USERPROFILE") else { return false };
    let root = PathBuf::from(home).join(".claude").join("projects");
    let limit = Duration::from_secs(15 * 60);
    let now = SystemTime::now();
    fs::read_dir(root).into_iter().flatten().flatten().any(|d| {
        fs::read_dir(d.path()).into_iter().flatten().flatten().any(|f| {
            f.metadata().ok().and_then(|m| m.modified().ok())
                .is_some_and(|t| now.duration_since(t).unwrap_or(limit) < limit)
        })
    })
}

/// Consulta a cada 10 min com sessões ativas e a cada 60 min sem atividade.
/// Pula a consulta se outra fonte (app ou status line) já trouxe dado mais novo.
#[cfg(windows)]
fn usage_scheduler() {
    std::thread::spawn(|| {
        let mut last_probe = 0u64;
        loop {
            let now = now_ms();
            let every = if recently_active() { 10 } else { 60 } * 60_000;
            let freshest = [usage_from_app(), usage_from_cli(), PROBED.lock().unwrap().clone()]
                .into_iter().flatten().map(|u| u.updated_ms).max().unwrap_or(0);
            if now.saturating_sub(last_probe) >= every && now.saturating_sub(freshest) >= every {
                last_probe = now;
                if let Some(u) = probe_usage() {
                    *PROBED.lock().unwrap() = Some(u);
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

/// Devolve a leitura mais recente entre as fontes.
#[tauri::command]
fn get_usage() -> Option<Usage> {
    let now = now_ms();
    let mut all: Vec<Usage> = [usage_from_app(), usage_from_cli(), PROBED.lock().unwrap().clone()]
        .into_iter().flatten().collect();
    // horário de reset válido mais recente entre as fontes que o têm
    let reset = all.iter().filter_map(|u| u.resets_5h_ms).filter(|r| *r > now).max();
    all.sort_by_key(|u| u.updated_ms);
    let mut best = all.pop()?;
    if best.resets_5h_ms.is_none() {
        best.resets_5h_ms = reset;
    }
    Some(best)
}

/// Abre a sessão no app do Claude via claude://claude.ai/epitaxy/local_<id>.
#[tauri::command]
fn open_session(id: String) -> Result<(), String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("id inválido".into());
    }
    let url = format!("claude://claude.ai/epitaxy/local_{id}");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url])
            .creation_flags(0x0800_0000) // sem janela de console
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// true se existe algum processo claude.exe (app desktop ou CLI).
#[cfg(windows)]
fn claude_running() -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq claude.exe", "/NH", "/FO", "CSV"])
        .creation_flags(0x0800_0000)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("\"claude.exe\""))
        .unwrap_or(true) // na dúvida, não fecha
}

/// Fecha o widget quando o Claude fecha (depois de tê-lo visto aberto ao menos uma vez).
fn watch_claude(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let (mut seen, mut misses) = (false, 0);
        loop {
            std::thread::sleep(Duration::from_secs(5));
            if claude_running() {
                seen = true;
                misses = 0;
            } else if seen {
                misses += 1;
                if misses >= 2 {
                    app.exit(0);
                    return;
                }
            }
        }
    });
}

fn toggle(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

fn main() {
    tauri::Builder::default()
        .manage(Cache::default())
        .invoke_handler(tauri::generate_handler![get_sessions, open_session, get_usage])
        .setup(|app| {
            let show = MenuItem::with_id(app, "toggle", "Mostrar / esconder", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("Mini Clawd")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "toggle" => toggle(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        toggle(tray.app_handle());
                    }
                })
                .build(app)?;
            #[cfg(windows)]
            watch_claude(app.handle().clone());
            #[cfg(windows)]
            usage_scheduler();
            // começa no canto superior direito do monitor atual
            if let Some(w) = app.get_webview_window("main") {
                if let Ok(Some(m)) = w.current_monitor() {
                    let sf = m.scale_factor();
                    let x = m.position().x as f64 / sf + m.size().width as f64 / sf - 340.0;
                    let y = m.position().y as f64 / sf + 40.0;
                    let _ = w.set_position(tauri::LogicalPosition::new(x, y));
                }
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o Mini Clawd");
}
