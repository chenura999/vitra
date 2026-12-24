//! `vitrac` — Fast CLI control client for the running Vitra Wayland compositor.
//!
//! Connects automatically via `$VITRA_IPC_SOCK` or `$XDG_RUNTIME_DIR/vitra-*.sock`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }

    let json_mode = args.iter().any(|a| a == "--json" || a == "-j");
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| *a != "--json" && *a != "-j")
        .map(String::as_str)
        .collect();

    let payload = match build_request(&positional) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("vitrac error: {msg}");
            std::process::exit(2);
        }
    };

    let sock_path = match find_socket() {
        Some(p) => p,
        None => {
            eprintln!("vitrac: no running Vitra IPC socket found (set VITRA_IPC_SOCK or run inside Vitra)");
            std::process::exit(1);
        }
    };

    let mut stream = match UnixStream::connect(&sock_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("vitrac: failed to connect to {}: {err}", sock_path.display());
            std::process::exit(1);
        }
    };

    let mut line = serde_json::to_string(&payload).expect("serialize request");
    line.push('\n');
    if let Err(err) = stream.write_all(line.as_bytes()) {
        eprintln!("vitrac: write failed: {err}");
        std::process::exit(1);
    }

    let mut resp_line = String::new();
    let mut reader = BufReader::new(stream);
    if let Err(err) = reader.read_line(&mut resp_line) {
        eprintln!("vitrac: read failed: {err}");
        std::process::exit(1);
    }

    let resp: Value = match serde_json::from_str(resp_line.trim()) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("vitrac: invalid response JSON: {err}");
            std::process::exit(1);
        }
    };

    let ok = resp.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&resp).unwrap_or(resp_line));
    } else if positional.first().copied() == Some("bench") && ok {
        if let Some(d) = resp.get("data") {
            print_bench_table(d);
        }
    } else if let Some(msg) = resp.get("message").and_then(Value::as_str) {
        if ok {
            println!("{msg}");
        } else {
            eprintln!("error: {msg}");
        }
    } else if let Some(data) = resp.get("data") {
        println!("{}", serde_json::to_string_pretty(data).unwrap_or_default());
    }

    if !ok {
        std::process::exit(1);
    }
}

fn build_request(args: &[&str]) -> Result<Value, String> {
    match args {
        ["status"] => Ok(json!({ "cmd": "status" })),
        ["bench"] => Ok(json!({ "cmd": "bench" })),
        ["windows"] => Ok(json!({ "cmd": "windows" })),
        ["lock"] => Ok(json!({ "cmd": "dispatch", "action": "lock" })),
        ["perf"] => Ok(json!({ "cmd": "dispatch", "action": "perf" })),
        ["settings"] => Ok(json!({ "cmd": "dispatch", "action": "settings" })),
        ["reload"] => Ok(json!({ "cmd": "dispatch", "action": "reload" })),
        ["dispatch", action] => Ok(json!({ "cmd": "dispatch", "action": action })),
        ["dispatch", action, rest @ ..] => {
            Ok(json!({ "cmd": "dispatch", "action": action, "arg": rest.join(" ") }))
        }
        ["glass", "quality", q] => Ok(json!({ "cmd": "set_glass", "quality": q })),
        ["glass", "theme", t] => Ok(json!({ "cmd": "set_glass", "theme": t })),
        ["glass", "frost", f] => {
            let val: f32 = f.parse().map_err(|_| format!("invalid frost float: {f}"))?;
            Ok(json!({ "cmd": "set_glass", "frost": val }))
        }
        ["wallpaper"] => Ok(json!({ "cmd": "set_wallpaper", "path": null })),
        ["wallpaper", path] => Ok(json!({ "cmd": "set_wallpaper", "path": path })),
        ["notify", summary] => Ok(json!({ "cmd": "notify", "summary": summary, "body": "" })),
        ["notify", summary, body @ ..] => {
            Ok(json!({ "cmd": "notify", "summary": summary, "body": body.join(" ") }))
        }
        ["screenshot"] => Ok(json!({ "cmd": "screenshot", "path": null })),
        ["screenshot", path] => Ok(json!({ "cmd": "screenshot", "path": path })),
        ["nightlight", "on"] => Ok(json!({ "cmd": "set_night_light", "enabled": true })),
        ["nightlight", "off"] => Ok(json!({ "cmd": "set_night_light", "enabled": false })),
        ["nightlight", temp] => {
            let k: u32 = temp.parse().map_err(|_| format!("invalid Kelvin temp: {temp}"))?;
            Ok(json!({ "cmd": "set_night_light", "enabled": true, "temp": k }))
        }
        _ => Err(format!("unknown command: {:?}", args)),
    }
}

fn find_socket() -> Option<PathBuf> {
    if let Ok(sock) = std::env::var("VITRA_IPC_SOCK") {
        let p = PathBuf::from(sock);
        if p.exists() {
            return Some(p);
        }
    }
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    if let Ok(wd) = std::env::var("WAYLAND_DISPLAY") {
        let p = PathBuf::from(&runtime_dir).join(format!("vitra-{wd}.sock"));
        if p.exists() {
            return Some(p);
        }
    }
    let entries = std::fs::read_dir(&runtime_dir).ok()?;
    let mut socks: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("vitra-") && n.ends_with(".sock"))
        })
        .collect();
    socks.sort();
    socks.pop()
}

fn print_bench_table(d: &Value) {
    let fps = d.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
    let avg = d.get("frame_ms_avg").and_then(Value::as_f64).unwrap_or(0.0);
    let p99 = d.get("frame_ms_p99").and_then(Value::as_f64).unwrap_or(0.0);
    let gpu = d
        .get("glass_gpu_ms")
        .and_then(Value::as_f64)
        .map(|v| format!("{v:.2} ms"))
        .unwrap_or_else(|| "0.00 ms".into());
    let rss = d.get("rss_mb").and_then(Value::as_f64).unwrap_or(0.0);
    let outputs = d.get("outputs").and_then(Value::as_u64).unwrap_or(1);
    let ds = d.get("direct_scanout_frames").and_then(Value::as_u64).unwrap_or(0);
    let vrr = d.get("vrr_active").and_then(Value::as_bool).unwrap_or(false);
    let xwl = d
        .get("xwayland_display")
        .and_then(Value::as_str)
        .unwrap_or("off");
    let qual = d
        .get("glass_quality")
        .and_then(Value::as_str)
        .unwrap_or("Auto");

    println!("┌──────────────────────────────────────────────────┐");
    println!("│          Vitra Live Performance Report           │");
    println!("├────────────────────────┬─────────────────────────┤");
    println!("│ Architecture           │ Single-Process Pure Rust│");
    println!("│ Resident RAM (RSS)     │ {rss:>6.1} MiB              │");
    println!("│ Live FPS               │ {fps:>6.1} FPS              │");
    println!("│ Frame Time (avg / p99) │ {avg:>5.2} ms / {p99:>5.2} ms     │");
    println!("│ Liquid Glass GPU       │ {gpu:>10} ({qual:<7})   │");
    println!("│ Direct Scanout Frames  │ {ds:<23} │");
    println!("│ Gaming VRR             │ {:<23} │", if vrr { "Active" } else { "Standby / Off" });
    println!("│ Outputs / XWayland     │ {outputs} display(s) · {xwl:<8} │");
    println!("└────────────────────────┴─────────────────────────┘");
}

fn print_help() {
    println!(
        "vitrac — Vitra Compositor IPC CLI\n\n\
         USAGE:\n  \
           vitrac [--json] <COMMAND>\n\n\
         COMMANDS:\n  \
           status                              Show workspaces, glass telemetry & DRM stats\n  \
           bench                               Print live FPS, frametime, GPU & RAM benchmark table\n  \
           windows                             List all mapped windows and rules\n  \
           lock                                Lock session with built-in Liquid Glass Lock Screen\n  \
           perf                                Toggle Liquid Glass Live Performance HUD\n  \
           reload                              Hot-reload ~/.config/vitra/vitra.toml\n  \
           dispatch workspace <1..9>           Switch active workspace\n  \
           dispatch move_to_workspace <1..9>   Move focused window to workspace\n  \
           dispatch fullscreen|floating|close  Toggle fullscreen/floating or close focused\n  \
           dispatch scratchpad|send_scratchpad Toggle scratchpad or send focused window\n  \
           dispatch launcher|control_center|perf|lock|power|quit\n  \
           dispatch spawn <command>            Launch command inside Vitra session\n  \
           glass quality <auto|full|reduced|low>\n  \
           glass theme <dark|light|auto>       Synchronize all Liquid Glass + desktop app themes\n  \
           glass frost <0.0..1.0>\n  \
           wallpaper [path/to/image]           Hot-swap wallpaper (omit for procedural)\n  \
           notify <summary> [body]             Display native Liquid Glass notification toast\n  \
           screenshot [output.png]             Capture framebuffer to PNG"
    );
}
