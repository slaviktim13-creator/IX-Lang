// ixsh.rs — IX Shell / Automation & Package Script (`.ixsh`) engine for IX-Lang v1.3.0.
// Pure Rust stdlib inside `ixc` (zero external crates).
//
// Two execution modes:
//   1. Standalone CLI (`ixc run script.ixsh`, `ixc shell`, compiled standalone binary):
//      Fast minimal ANSI console with command history, live progress bar, and instant startup.
//   2. Embedded / Headless mode (`import "setup.ixsh";` in `.ix`/`.ixg`/`.ixh`, `.ixproj [scripts]`,
//      or C-ABI `ixsh_exec()` / `ixsh_exec_file()` / `ixsh_exec_cb()`):
//      Strictly silent (`silent = true`), zero console windows (`CREATE_NO_WINDOW` on Windows),
//      stdout/stderr and search results captured in memory and returned directly to caller.

use std::collections::HashMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// ─────────────────────────── Helpers (shared) ───────────────────────────

fn c_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if c.is_ascii() && (c as u32) < 0x20 => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn rs_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c => out.push(c),
        }
    }
    out
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn json_extract_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut idx = 0;
    while let Some(pos) = json[idx..].find(&needle) {
        let abs = idx + pos + needle.len();
        let rest = json[abs..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(s) = val.strip_prefix('"') {
                let mut out = String::new();
                let mut esc = false;
                for ch in s.chars() {
                    if esc {
                        match ch {
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            '/' => out.push('/'),
                            other => out.push(other),
                        }
                        esc = false;
                    } else if ch == '\\' {
                        esc = true;
                    } else if ch == '"' {
                        return Some(out);
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
        idx = abs;
    }
    None
}

fn parse_latest_node_lts(index_json: &str) -> Option<(String, String)> {
    // Each object in nodejs.org/dist/index.json starts with {"version":"vXX.YY.ZZ",...,"lts":"Name"|false,...}
    let mut pos = 0;
    while let Some(rel) = index_json[pos..].find('{') {
        let start = pos + rel;
        let end = match index_json[start..].find('}') {
            Some(e) => start + e,
            None => break,
        };
        let obj = &index_json[start..=end];
        if let Some(lts) = json_extract_str(obj, "lts") {
            if !lts.is_empty() && lts != "false" {
                if let Some(ver) = json_extract_str(obj, "version") {
                    return Some((ver, lts));
                }
            }
        }
        pos = end + 1;
    }
    None
}

fn parse_ddg_results(html: &str, max_results: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let marker = "class=\"result__a\"";
    let mut idx = 0;
    while out.len() < max_results {
        let Some(pos) = html[idx..].find(marker) else {
            break;
        };
        let abs = idx + pos + marker.len();
        let rest = &html[abs..];
        let Some(href_pos) = rest.find("href=\"") else {
            idx = abs;
            continue;
        };
        let href_start = href_pos + 6;
        let Some(href_end) = rest[href_start..].find('"') else {
            break;
        };
        let raw_href = html_unescape(&rest[href_start..href_start + href_end]);
        let url = if let Some(u_pos) = raw_href.find("uddg=") {
            let u_part = &raw_href[u_pos + 5..];
            let u_end = u_part.find('&').unwrap_or(u_part.len());
            url_decode(&u_part[..u_end])
        } else if raw_href.starts_with("//") {
            format!("https:{raw_href}")
        } else {
            raw_href
        };
        let after_href = &rest[href_start + href_end..];
        let Some(gt) = after_href.find('>') else {
            idx = abs;
            continue;
        };
        let title_start = gt + 1;
        let Some(lt) = after_href[title_start..].find("</a>") else {
            idx = abs;
            continue;
        };
        let raw_title = &after_href[title_start..title_start + lt];
        // Strip inline HTML tags like <b>...</b>
        let mut clean = String::new();
        let mut in_tag = false;
        for ch in raw_title.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => clean.push(ch),
                _ => {}
            }
        }
        let title = html_unescape(clean.trim());
        if !title.is_empty() && url.starts_with("http") {
            out.push((title, url));
        }
        idx = abs + href_start + href_end + gt + lt;
    }
    out
}

fn parse_npm_search_results(json: &str, max_results: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while out.len() < max_results {
        let Some(rel) = json[pos..].find("\"package\":{") else {
            break;
        };
        let start = pos + rel;
        let chunk = &json[start..(start + 1200).min(json.len())];
        if let Some(name) = json_extract_str(chunk, "name") {
            let link = json_extract_str(chunk, "homepage")
                .or_else(|| json_extract_str(chunk, "npm"))
                .unwrap_or_else(|| format!("https://www.npmjs.com/package/{name}"));
            out.push((name, link));
        }
        pos = start + 11;
    }
    out
}

// ───────────────────── In-process `.ixsh` interpreter ─────────────────────

pub struct IxshState {
    pub vars: HashMap<String, String>,
    pub silent: bool,
    pub cwd: PathBuf,
    pub output_log: String,
    pub last_output: String,
    pub last_error: String,
    pub on_output_tag: Option<String>,
    pub history: Vec<String>,
    pub exit_requested: bool,
    pub last_code: i32,
}

impl IxshState {
    pub fn new(silent: bool, cwd: PathBuf) -> Self {
        Self {
            vars: HashMap::new(),
            silent,
            cwd,
            output_log: String::new(),
            last_output: String::new(),
            last_error: String::new(),
            on_output_tag: None,
            history: Vec::new(),
            exit_requested: false,
            last_code: 0,
        }
    }

    fn emit(&mut self, msg: &str, color: &str) {
        self.output_log.push_str(msg);
        if !msg.ends_with('\n') {
            self.output_log.push('\n');
        }
        if !self.silent {
            let tag = self
                .on_output_tag
                .as_deref()
                .map(|t| format!("[{t}] "))
                .unwrap_or_default();
            if color.is_empty() {
                println!("{tag}{msg}");
            } else {
                println!("{color}{tag}{msg}\x1b[0m");
            }
        }
    }

    fn expand_vars(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 16);
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(end_rel) = input[i + 2..].find('}') {
                    let key = &input[i + 2..i + 2 + end_rel];
                    if let Some(val) = self.vars.get(key) {
                        out.push_str(val);
                    } else if let Ok(ev) = env::var(key) {
                        out.push_str(&ev);
                    }
                    i += 2 + end_rel + 1;
                    continue;
                }
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn resolve_path(&self, raw: &str) -> PathBuf {
        let expanded = self.expand_vars(raw);
        let p = PathBuf::from(&expanded);
        if p.is_absolute() {
            p
        } else {
            self.cwd.join(p)
        }
    }
}

fn unquote_token(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        let inner = &t[1..t.len() - 1];
        inner
            .replace("\\\"", "\"")
            .replace("\\n", "\n")
            .replace("\\t", "\t")
            .replace("\\\\", "\\")
    } else {
        t.to_string()
    }
}

fn split_args_respecting_quotes(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            cur.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' && quote.is_some() {
            esc = true;
            cur.push(ch);
            continue;
        }
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            cur.push(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn strip_ixsh_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_q: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = in_q {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == q {
                in_q = None;
            }
        } else if c == b'"' || c == b'\'' {
            in_q = Some(c);
        } else if c == b'#' {
            return &line[..i];
        } else if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn curl_bin() -> &'static str {
    if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

fn http_get_text(url: &str, user_agent: &str) -> Result<String, String> {
    let out = Command::new(curl_bin())
        .args([
            "-sS",
            "-L",
            "--fail",
            "--max-time",
            "20",
            "-A",
            user_agent,
            url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to launch `{}`: {e}", curl_bin()))?;
    if !out.status.success() {
        return Err(format!(
            "HTTP GET failed ({}): {}",
            url,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn http_download_file(url: &str, dest: &Path, silent: bool) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir `{}` failed: {e}", parent.display()))?;
        }
    }
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-L",
        "--fail",
        "--max-time",
        "120",
        "-A",
        "ixsh/1.3.0",
        "-o",
        &dest.to_string_lossy(),
    ]);
    if silent {
        cmd.arg("-sS");
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::piped());
    } else {
        cmd.arg("--progress-bar");
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());
    }
    cmd.arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to launch `{}`: {e}", curl_bin()))?;
    if !out.status.success() {
        return Err(format!(
            "download failed ({url}): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let sz = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(sz)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    if src.is_dir() {
        fs::create_dir_all(dst).map_err(|e| format!("mkdir failed: {e}"))?;
        for entry in fs::read_dir(src).map_err(|e| format!("read_dir failed: {e}"))? {
            let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
            copy_dir_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        fs::copy(src, dst).map_err(|e| format!("copy failed: {e}"))?;
    }
    Ok(())
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| format!("mkdir `{}` failed: {e}", dest.display()))?;
    let name = archive
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let status = if name.ends_with(".zip") {
        if cfg!(windows) {
            Command::new("tar")
                .args([
                    "-xf",
                    &archive.to_string_lossy(),
                    "-C",
                    &dest.to_string_lossy(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
        } else {
            Command::new("unzip")
                .args([
                    "-oq",
                    &archive.to_string_lossy(),
                    "-d",
                    &dest.to_string_lossy(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
        }
    } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        Command::new("tar")
            .args([
                "-xJf",
                &archive.to_string_lossy(),
                "-C",
                &dest.to_string_lossy(),
                "--strip-components=1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
    } else {
        Command::new("tar")
            .args([
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &dest.to_string_lossy(),
                "--strip-components=1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
    }
    .map_err(|e| format!("archive extractor failed: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "extract failed for `{}`: {}",
            archive.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    Ok(())
}

fn eval_cmd(state: &mut IxshState, raw_cmd: &str) -> (i32, String) {
    let line = raw_cmd.trim().trim_end_matches(';').trim();
    if line.is_empty() {
        return (0, String::new());
    }
    let parts = split_args_respecting_quotes(line);
    if parts.is_empty() {
        return (0, String::new());
    }
    let kw = parts[0].as_str();
    match kw {
        "silent" => {
            let val = parts.get(1).map(|s| s.as_str()).unwrap_or("true");
            state.silent = !matches!(val, "false" | "0" | "off");
            (0, if state.silent { "true" } else { "false" }.into())
        }
        "on_output" => {
            if let Some(tag) = parts.get(1) {
                let t = state.expand_vars(&unquote_token(tag));
                state.on_output_tag = if t.is_empty() { None } else { Some(t) };
            }
            (0, String::new())
        }
        "print" | "println" | "echo" => {
            let rest = line[kw.len()..].trim();
            let text = state.expand_vars(&unquote_token(rest));
            state.emit(&text, "");
            (0, text)
        }
        "env" => {
            let sub = parts.get(1).map(|s| s.as_str()).unwrap_or("list");
            match sub {
                "get" => {
                    let Some(k) = parts.get(2) else {
                        state.last_error = "env get requires variable name".into();
                        return (1, String::new());
                    };
                    let key = state.expand_vars(&unquote_token(k));
                    let v = state
                        .vars
                        .get(&key)
                        .cloned()
                        .or_else(|| env::var(&key).ok())
                        .unwrap_or_default();
                    state.emit(&v, "\x1b[36m");
                    (0, v)
                }
                "set" => {
                    if parts.len() < 4 {
                        state.last_error = "env set requires KEY VALUE".into();
                        return (1, String::new());
                    }
                    let key = state.expand_vars(&unquote_token(&parts[2]));
                    let val = state.expand_vars(&unquote_token(&parts[3]));
                    env::set_var(&key, &val);
                    state.vars.insert(key.clone(), val.clone());
                    state.emit(&format!("[env] {key}={val}"), "\x1b[36m");
                    (0, val)
                }
                "list" => {
                    let mut out = String::new();
                    for (k, v) in env::vars().take(32) {
                        let _ = writeln!(out, "{k}={v}");
                    }
                    if !state.silent {
                        print!("{out}");
                    }
                    (0, out)
                }
                other => {
                    state.last_error = format!("unknown env subcommand `{other}`");
                    (1, String::new())
                }
            }
        }
        "fs" => {
            let sub = parts.get(1).map(|s| s.as_str()).unwrap_or("ls");
            match sub {
                "mkdir" => {
                    let Some(p) = parts.get(2) else {
                        return (1, String::new());
                    };
                    let dir = state.resolve_path(&unquote_token(p));
                    match fs::create_dir_all(&dir) {
                        Ok(()) => {
                            state.emit(&format!("[fs] mkdir {}", dir.display()), "\x1b[32m");
                            (0, dir.to_string_lossy().into_owned())
                        }
                        Err(e) => {
                            state.last_error = format!("fs mkdir failed: {e}");
                            state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                            (1, String::new())
                        }
                    }
                }
                "rm" => {
                    let Some(p) = parts.get(2) else {
                        return (1, String::new());
                    };
                    let target = state.resolve_path(&unquote_token(p));
                    let res = if target.is_dir() {
                        fs::remove_dir_all(&target)
                    } else if target.exists() {
                        fs::remove_file(&target)
                    } else {
                        Ok(())
                    };
                    match res {
                        Ok(()) => (0, "ok".into()),
                        Err(e) => {
                            state.last_error = format!("fs rm failed: {e}");
                            (1, String::new())
                        }
                    }
                }
                "cp" => {
                    if parts.len() < 4 {
                        return (1, String::new());
                    }
                    let src = state.resolve_path(&unquote_token(&parts[2]));
                    let dst = state.resolve_path(&unquote_token(&parts[3]));
                    match copy_dir_recursive(&src, &dst) {
                        Ok(()) => (0, dst.to_string_lossy().into_owned()),
                        Err(e) => {
                            state.last_error = e;
                            (1, String::new())
                        }
                    }
                }
                "mv" => {
                    if parts.len() < 4 {
                        return (1, String::new());
                    }
                    let src = state.resolve_path(&unquote_token(&parts[2]));
                    let dst = state.resolve_path(&unquote_token(&parts[3]));
                    match fs::rename(&src, &dst) {
                        Ok(()) => (0, dst.to_string_lossy().into_owned()),
                        Err(e) => {
                            state.last_error = format!("fs mv failed: {e}");
                            (1, String::new())
                        }
                    }
                }
                "exists" => {
                    let Some(p) = parts.get(2) else {
                        return (1, "false".into());
                    };
                    let target = state.resolve_path(&unquote_token(p));
                    if target.exists() {
                        state.emit("true", "\x1b[32m");
                        (0, "true".into())
                    } else {
                        state.emit("false", "\x1b[33m");
                        (1, "false".into())
                    }
                }
                "ls" => {
                    let raw = parts.get(2).map(|s| unquote_token(s)).unwrap_or_else(|| ".".into());
                    let dir = state.resolve_path(&raw);
                    match fs::read_dir(&dir) {
                        Ok(rd) => {
                            let mut names = Vec::new();
                            for e in rd.flatten() {
                                names.push(e.file_name().to_string_lossy().into_owned());
                            }
                            names.sort();
                            let out = names.join("\n");
                            state.emit(&out, "");
                            (0, out)
                        }
                        Err(e) => {
                            state.last_error = format!("fs ls failed: {e}");
                            (1, String::new())
                        }
                    }
                }
                "read" => {
                    let Some(p) = parts.get(2) else {
                        return (1, String::new());
                    };
                    let f = state.resolve_path(&unquote_token(p));
                    match fs::read_to_string(&f) {
                        Ok(s) => (0, s),
                        Err(e) => {
                            state.last_error = format!("fs read failed: {e}");
                            (1, String::new())
                        }
                    }
                }
                "write" => {
                    if parts.len() < 4 {
                        return (1, String::new());
                    }
                    let f = state.resolve_path(&unquote_token(&parts[2]));
                    let data = state.expand_vars(&unquote_token(&parts[3]));
                    if let Some(par) = f.parent() {
                        let _ = fs::create_dir_all(par);
                    }
                    match fs::write(&f, &data) {
                        Ok(()) => (0, data),
                        Err(e) => {
                            state.last_error = format!("fs write failed: {e}");
                            (1, String::new())
                        }
                    }
                }
                "extract" => {
                    if parts.len() < 3 {
                        return (1, String::new());
                    }
                    let arc = state.resolve_path(&unquote_token(&parts[2]));
                    let dst = if let Some(arr) = parts.iter().position(|x| x == "->") {
                        parts
                            .get(arr + 1)
                            .map(|p| state.resolve_path(&unquote_token(p)))
                            .unwrap_or_else(|| state.cwd.clone())
                    } else {
                        state.cwd.clone()
                    };
                    match extract_archive(&arc, &dst) {
                        Ok(()) => {
                            state.emit(
                                &format!("[fs] extracted {} -> {}", arc.display(), dst.display()),
                                "\x1b[32m",
                            );
                            (0, dst.to_string_lossy().into_owned())
                        }
                        Err(e) => {
                            state.last_error = e;
                            state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                            (1, String::new())
                        }
                    }
                }
                other => {
                    state.last_error = format!("unknown fs subcommand `{other}`");
                    (1, String::new())
                }
            }
        }
        "fetch" => {
            if parts.len() < 2 {
                state.last_error = "fetch requires a URL".into();
                return (1, String::new());
            }
            let url = state.expand_vars(&unquote_token(&parts[1]));
            let dest = parts
                .iter()
                .position(|x| x == "->")
                .and_then(|pos| parts.get(pos + 1))
                .map(|p| state.resolve_path(&unquote_token(p)));
            if let Some(dest_path) = dest {
                state.emit(&format!("[fetch] {url} -> {}", dest_path.display()), "\x1b[36m");
                match http_download_file(&url, &dest_path, state.silent) {
                    Ok(sz) => {
                        state.emit(
                            &format!("[ok] downloaded {sz} bytes -> {}", dest_path.display()),
                            "\x1b[32m",
                        );
                        (0, dest_path.to_string_lossy().into_owned())
                    }
                    Err(e) => {
                        state.last_error = e;
                        state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                        (1, String::new())
                    }
                }
            } else {
                match http_get_text(&url, "ixsh/1.3.0") {
                    Ok(body) => {
                        if !state.silent {
                            println!("{body}");
                        }
                        (0, body)
                    }
                    Err(e) => {
                        state.last_error = e;
                        state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                        (1, String::new())
                    }
                }
            }
        }
        "websearch" => {
            let query_raw = line[kw.len()..].trim();
            let query = state.expand_vars(&unquote_token(query_raw));
            if query.is_empty() {
                state.last_error = "websearch requires a query".into();
                return (1, String::new());
            }
            let enc = url_encode(&query);
            let ddg_url = format!("https://html.duckduckgo.com/html/?q={enc}");
            let mut results = match http_get_text(
                &ddg_url,
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            ) {
                Ok(html) => parse_ddg_results(&html, 8),
                Err(_) => Vec::new(),
            };
            if results.is_empty() {
                let npm_url = format!("https://registry.npmjs.org/-/v1/search?text={enc}&size=6");
                if let Ok(json) = http_get_text(&npm_url, "ixsh/1.3.0") {
                    results = parse_npm_search_results(&json, 6);
                }
            }
            if results.is_empty() {
                state.last_error = format!("no websearch results for `{query}`");
                state.emit(&format!("[warn] {}", state.last_error), "\x1b[33m");
                return (1, String::new());
            }
            let mut structured = String::new();
            for (idx, (title, url)) in results.iter().enumerate() {
                let _ = writeln!(structured, "{title}\t{url}");
                if !state.silent {
                    println!(
                        "\x1b[33m{}.\x1b[0m \x1b[1m{title}\x1b[0m\n   \x1b[34m{url}\x1b[0m",
                        idx + 1
                    );
                }
            }
            state.output_log.push_str(&structured);
            (0, structured)
        }
        "install" => {
            if parts.len() < 2 {
                state.last_error = "install requires a package name (e.g. node.js, three.js)".into();
                return (1, String::new());
            }
            let dry_run = parts.iter().any(|x| x == "--dry-run" || x == "--check");
            let pkg_raw = state.expand_vars(&unquote_token(&parts[1]));
            let pkg_lc = pkg_raw.to_ascii_lowercase();
            let dest = parts
                .iter()
                .position(|x| x == "->")
                .and_then(|pos| parts.get(pos + 1))
                .map(|p| state.resolve_path(&unquote_token(p)));

            if matches!(pkg_lc.as_str(), "node.js" | "nodejs" | "node") {
                state.emit("[install] resolving latest Node.js LTS from nodejs.org/dist/index.json", "\x1b[36m");
                let idx_json = match http_get_text("https://nodejs.org/dist/index.json", "ixsh/1.3.0") {
                    Ok(s) => s,
                    Err(e) => {
                        state.last_error = e;
                        state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                        return (1, String::new());
                    }
                };
                let Some((ver, codename)) = parse_latest_node_lts(&idx_json) else {
                    state.last_error = "could not parse LTS version from nodejs.org/dist/index.json".into();
                    return (1, String::new());
                };
                let dl_url = if cfg!(windows) {
                    format!("https://nodejs.org/dist/{ver}/node-{ver}-x64.msi")
                } else {
                    format!("https://nodejs.org/dist/{ver}/node-{ver}-linux-x64.tar.xz")
                };
                let msg = format!("node.js LTS {ver} ({codename}) -> {dl_url}");
                if dry_run {
                    state.emit(&format!("[ok] (dry-run) {msg}"), "\x1b[32m");
                    return (0, msg);
                }
                let home = env::var("HOME").unwrap_or_else(|_| ".".into());
                let out_dir = dest.unwrap_or_else(|| PathBuf::from(home).join(".ixsh/node"));
                let tmp_arc = out_dir.join(if cfg!(windows) {
                    "node_setup.msi"
                } else {
                    "node_lts.tar.xz"
                });
                state.emit(&format!("[install] downloading {msg}"), "\x1b[36m");
                if let Err(e) = http_download_file(&dl_url, &tmp_arc, state.silent) {
                    state.last_error = e;
                    return (1, String::new());
                }
                if !cfg!(windows) {
                    if let Err(e) = extract_archive(&tmp_arc, &out_dir) {
                        state.last_error = e;
                        return (1, String::new());
                    }
                    let _ = fs::remove_file(&tmp_arc);
                }
                state.emit(
                    &format!("[ok] installed {ver} -> {}", out_dir.display()),
                    "\x1b[32m",
                );
                return (0, out_dir.to_string_lossy().into_owned());
            }

            // GitHub repository archive: `install github:owner/repo -> "dir"`
            if let Some(repo) = pkg_raw.strip_prefix("github:") {
                let url = format!("https://codeload.github.com/{repo}/tar.gz/HEAD");
                let out_dir = dest.unwrap_or_else(|| state.cwd.join("vendor").join(repo.replace('/', "_")));
                if dry_run {
                    state.emit(&format!("[ok] (dry-run) {repo} -> {url}"), "\x1b[32m");
                    return (0, url);
                }
                let tmp = out_dir.join("_gh.tar.gz");
                if let Err(e) = http_download_file(&url, &tmp, state.silent) {
                    state.last_error = e;
                    return (1, String::new());
                }
                if let Err(e) = extract_archive(&tmp, &out_dir) {
                    state.last_error = e;
                    return (1, String::new());
                }
                let _ = fs::remove_file(&tmp);
                state.emit(&format!("[ok] installed github:{repo} -> {}", out_dir.display()), "\x1b[32m");
                return (0, out_dir.to_string_lossy().into_owned());
            }

            // npm package (maps `three.js` -> `three`)
            let npm_name = if pkg_lc == "three.js" || pkg_lc == "threejs" {
                "three".to_string()
            } else {
                pkg_raw.clone()
            };
            let meta_url = format!("https://registry.npmjs.org/{npm_name}/latest");
            state.emit(&format!("[install] resolving `{npm_name}` from npm registry"), "\x1b[36m");
            let meta_json = match http_get_text(&meta_url, "ixsh/1.3.0") {
                Ok(s) => s,
                Err(e) => {
                    state.last_error = e;
                    state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                    return (1, String::new());
                }
            };
            let ver = json_extract_str(&meta_json, "version").unwrap_or_else(|| "latest".into());
            let Some(tarball) = json_extract_str(&meta_json, "tarball") else {
                state.last_error = format!("npm metadata missing `dist.tarball` for `{npm_name}`");
                return (1, String::new());
            };
            let out_dir = dest.unwrap_or_else(|| state.cwd.join("vendor").join(npm_name.replace('/', "_")));
            if dry_run {
                let msg = format!("{npm_name}@{ver} -> {tarball}");
                state.emit(&format!("[ok] (dry-run) {msg}"), "\x1b[32m");
                return (0, msg);
            }
            let tmp_tgz = out_dir.join("_pkg.tgz");
            if let Err(e) = http_download_file(&tarball, &tmp_tgz, state.silent) {
                state.last_error = e;
                state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                return (1, String::new());
            }
            if let Err(e) = extract_archive(&tmp_tgz, &out_dir) {
                state.last_error = e;
                state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                return (1, String::new());
            }
            let _ = fs::remove_file(&tmp_tgz);
            let mut summary = format!("{npm_name}@{ver} -> {}", out_dir.display());
            if npm_name == "three" {
                let mut found = Vec::new();
                for cand in ["build/three.module.js", "build/three.core.js", "build/three.min.js", "build/three.cjs"] {
                    let cp = out_dir.join(cand);
                    if cp.exists() {
                        let sz = fs::metadata(&cp).map(|m| m.len()).unwrap_or(0);
                        found.push(format!("{cand} ({sz} B)"));
                    }
                }
                if !found.is_empty() {
                    summary.push_str(&format!(" [{}]", found.join(", ")));
                }
            }
            state.emit(&format!("[ok] installed {summary}"), "\x1b[32m");
            (0, summary)
        }
        "exec" => {
            let cmd_raw = line[kw.len()..].trim();
            let cmd_str = state.expand_vars(&unquote_token(cmd_raw));
            if cmd_str.is_empty() {
                return (1, String::new());
            }
            let output = if cfg!(windows) {
                Command::new("cmd")
                    .args(["/C", &cmd_str])
                    .current_dir(&state.cwd)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
            } else {
                Command::new("/bin/sh")
                    .args(["-c", &cmd_str])
                    .current_dir(&state.cwd)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
            };
            match output {
                Ok(out) => {
                    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
                    let err_s = String::from_utf8_lossy(&out.stderr);
                    if !err_s.is_empty() {
                        combined.push_str(&err_s);
                    }
                    let code = out.status.code().unwrap_or(-1);
                    if !state.silent && !combined.is_empty() {
                        print!("{combined}");
                        if !combined.ends_with('\n') {
                            println!();
                        }
                    }
                    state.output_log.push_str(&combined);
                    if code != 0 {
                        state.last_error = combined.trim().to_string();
                    }
                    (code, combined.trim().to_string())
                }
                Err(e) => {
                    state.last_error = format!("exec failed: {e}");
                    state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
                    (1, String::new())
                }
            }
        }
        "help" => {
            let txt = "IX Shell (ixsh) v1.3.0 commands:\n  install <pkg> [-> <dir>] [--dry-run]   (node.js, three.js, npm, github:owner/repo)\n  fetch \"<url>\" [-> \"<path>\"]            download file or GET response\n  websearch \"<query>\"                    live web search -> title + URL\n  exec \"<command>\"                       run system process (silent when embedded)\n  env get|set|list                       manage environment variables\n  fs mkdir|rm|cp|mv|ls|exists|read|write|extract\n  silent [true|false]                    toggle quiet headless output\n  on_output \"<tag>\"                      set log prefix tag\n  let <var> = <command|\"str\">            store result in variable (${var})\n  history | clear | exit";
            if !state.silent {
                println!("\x1b[36m{txt}\x1b[0m");
            }
            (0, txt.into())
        }
        "history" => {
            let out = state
                .history
                .iter()
                .enumerate()
                .map(|(i, h)| format!("{:3}: {h}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            if !state.silent {
                println!("{out}");
            }
            (0, out)
        }
        "clear" => {
            if !state.silent {
                print!("\x1b[2J\x1b[H");
                let _ = io::stdout().flush();
            }
            (0, String::new())
        }
        "exit" | "quit" => {
            state.exit_requested = true;
            let code = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            (code, String::new())
        }
        _ => {
            state.last_error = format!("unknown ixsh command `{kw}` (type `help`)");
            state.emit(&format!("[err] {}", state.last_error), "\x1b[31m");
            (1, String::new())
        }
    }
}

pub fn eval_ixsh_script(script: &str, state: &mut IxshState) -> i32 {
    let lines: Vec<&str> = script.lines().collect();
    let mut i = 0;
    while i < lines.len() && !state.exit_requested {
        let stripped = strip_ixsh_comment(lines[i]).trim();
        i += 1;
        if stripped.is_empty() || stripped == "}" {
            continue;
        }
        // `if <var> == "<val>" { ... }` simple conditional block
        if stripped.starts_with("if ") && stripped.ends_with('{') {
            let cond_str = stripped[3..stripped.len() - 1].trim();
            let take = eval_simple_cond(state, cond_str);
            let mut body = Vec::new();
            let mut depth = 1usize;
            while i < lines.len() && depth > 0 {
                let raw = lines[i];
                let s = strip_ixsh_comment(raw).trim();
                i += 1;
                if s.ends_with('{') {
                    depth += 1;
                }
                if s == "}" {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                body.push(raw);
            }
            if take {
                let rc = eval_ixsh_script(&body.join("\n"), state);
                state.last_code = rc;
            }
            continue;
        }
        if let Some(rest) = stripped.strip_prefix("return") {
            let v = rest.trim().trim_end_matches(';').trim();
            if let Ok(code) = v.parse::<i32>() {
                state.last_code = code;
            } else if !v.is_empty() {
                state.last_output = state.expand_vars(&unquote_token(v));
            }
            break;
        }
        if let Some(rest) = stripped.strip_prefix("let ") {
            let rest = rest.trim_end_matches(';').trim();
            if let Some(eq) = rest.find('=') {
                let name = rest[..eq].trim().trim_start_matches("mut ").to_string();
                let rhs = rest[eq + 1..].trim();
                let (code, val) = if (rhs.starts_with('"') && rhs.ends_with('"'))
                    || (rhs.starts_with('\'') && rhs.ends_with('\''))
                {
                    (0, state.expand_vars(&unquote_token(rhs)))
                } else {
                    eval_cmd(state, rhs)
                };
                state.vars.insert(name, val.clone());
                state.last_output = val;
                state.last_code = code;
                continue;
            }
        }
        state.history.push(stripped.to_string());
        let (code, val) = eval_cmd(state, stripped);
        state.last_output = val;
        state.last_code = code;
    }
    state.last_code
}

fn eval_simple_cond(state: &IxshState, cond: &str) -> bool {
    if let Some(pos) = cond.find("==") {
        let lhs = state.expand_vars(&unquote_token(cond[..pos].trim()));
        let rhs = state.expand_vars(&unquote_token(cond[pos + 2..].trim()));
        let lv = state.vars.get(&lhs).map(|s| s.as_str()).unwrap_or(&lhs);
        lv == rhs
    } else if let Some(pos) = cond.find("!=") {
        let lhs = state.expand_vars(&unquote_token(cond[..pos].trim()));
        let rhs = state.expand_vars(&unquote_token(cond[pos + 2..].trim()));
        let lv = state.vars.get(&lhs).map(|s| s.as_str()).unwrap_or(&lhs);
        lv != rhs
    } else {
        let k = cond.trim();
        let v = state.vars.get(k).map(|s| s.as_str()).unwrap_or(k);
        !v.is_empty() && v != "false" && v != "0"
    }
}

pub fn run_ixsh_file_in_proc(
    path: &Path,
    silent: bool,
    cwd: &Path,
    verbose: bool,
) -> Result<(i32, String), String> {
    let src = fs::read_to_string(path)
        .map_err(|e| format!("cannot read `.ixsh` script `{}`: {e}", path.display()))?;
    let mut state = IxshState::new(silent, cwd.to_path_buf());
    if verbose && !silent {
        eprintln!("[ixsh] running `{}` (silent={silent})", path.display());
    }
    let code = eval_ixsh_script(&src, &mut state);
    if code != 0 && !state.last_error.is_empty() {
        return Err(format!(
            "`.ixsh` script `{}` exited with code {code}: {}",
            path.display(),
            state.last_error
        ));
    }
    Ok((code, state.output_log))
}

pub fn run_ixsh_repl(initial_script: Option<&Path>) -> Result<i32, String> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut state = IxshState::new(false, cwd);
    let hist_path = env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .ok()
        .map(|h| PathBuf::from(h).join(".ixsh_history"));
    if let Some(ref hp) = hist_path {
        if let Ok(text) = fs::read_to_string(hp) {
            for l in text.lines().take(500) {
                if !l.trim().is_empty() {
                    state.history.push(l.to_string());
                }
            }
        }
    }
    println!("\x1b[1;36mIX Shell (ixsh) v1.3.0\x1b[0m — minimal native shell (type `help` or `exit`)");
    if let Some(p) = initial_script {
        let src = fs::read_to_string(p)
            .map_err(|e| format!("cannot read `{}`: {e}", p.display()))?;
        let _ = eval_ixsh_script(&src, &mut state);
    }
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    loop {
        print!("\x1b[1;32mixsh>\x1b[0m ");
        let _ = stdout.flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => return Err(format!("stdin read error: {e}")),
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        state.history.push(trimmed.to_string());
        if let Some(ref hp) = hist_path {
            if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(hp) {
                let _ = writeln!(f, "{trimmed}");
            }
        }
        let _ = eval_ixsh_script(trimmed, &mut state);
        if state.exit_requested {
            break;
        }
    }
    Ok(state.last_code)
}

// ─────────────── Native C11 + libcurl Runtime Generator ───────────────

pub fn emit_ixsh_c_runtime(embedded: &[(String, String)]) -> String {
    let mut out = String::with_capacity(28_000);
    out.push_str(
        r#"/* ════════════ IX-Shell (`.ixsh`) Native Runtime v1.3.0 (libcurl + POSIX) ════════════ */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <curl/curl.h>
#include <ctype.h>
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <dirent.h>
#include <termios.h>
#include <unistd.h>

typedef void (*ixsh_log_cb)(const char* line, void* user_data);

typedef struct {
    const char* name;
    const char* code;
} IxshEmbeddedEntry;

"#,
    );

    let _ = writeln!(out, "static const IxshEmbeddedEntry IXSH_EMBEDDED[] = {{");
    for (name, code) in embedded {
        let _ = writeln!(out, "    {{\"{}\", \"{}\"}},", c_escape(name), c_escape(code));
    }
    let _ = writeln!(out, "    {{NULL, NULL}}\n}};\n");

    out.push_str(
        r#"static char g_ixsh_last_out[65536];
static char g_ixsh_last_err[4096];

typedef struct {
    char* data;
    size_t len;
    size_t cap;
} IxshBuf;

static void ixsh_buf_init(IxshBuf* b) {
    b->cap = 1024;
    b->len = 0;
    b->data = (char*)malloc(b->cap);
    if (b->data) b->data[0] = '\0';
}

static void ixsh_buf_append(IxshBuf* b, const char* s, size_t n) {
    if (!s || n == 0) return;
    if (b->len + n + 1 > b->cap) {
        size_t ncap = b->cap * 2;
        while (ncap < b->len + n + 1) ncap *= 2;
        char* p = (char*)realloc(b->data, ncap);
        if (!p) return;
        b->data = p;
        b->cap = ncap;
    }
    memcpy(b->data + b->len, s, n);
    b->len += n;
    b->data[b->len] = '\0';
}

static void ixsh_buf_appends(IxshBuf* b, const char* s) {
    if (s) ixsh_buf_append(b, s, strlen(s));
}

static void ixsh_buf_free(IxshBuf* b) {
    free(b->data);
    b->data = NULL;
    b->len = b->cap = 0;
}

typedef struct {
    char keys[64][64];
    char vals[64][1024];
    int count;
    int silent;
    char tag[64];
    IxshBuf out;
    ixsh_log_cb cb;
    void* cb_user;
    int last_code;
    int exit_req;
} IxshCtx;

static void ixsh_ctx_init(IxshCtx* c, int silent, ixsh_log_cb cb, void* user) {
    memset(c, 0, sizeof(*c));
    c->silent = silent;
    c->cb = cb;
    c->cb_user = user;
    ixsh_buf_init(&c->out);
}

static void ixsh_var_set(IxshCtx* c, const char* k, const char* v) {
    for (int i = 0; i < c->count; i++) {
        if (strcmp(c->keys[i], k) == 0) {
            snprintf(c->vals[i], sizeof(c->vals[i]), "%s", v ? v : "");
            return;
        }
    }
    if (c->count < 64) {
        snprintf(c->keys[c->count], sizeof(c->keys[0]), "%s", k);
        snprintf(c->vals[c->count], sizeof(c->vals[0]), "%s", v ? v : "");
        c->count++;
    }
}

static const char* ixsh_var_get(const IxshCtx* c, const char* k) {
    for (int i = 0; i < c->count; i++) {
        if (strcmp(c->keys[i], k) == 0) return c->vals[i];
    }
    return getenv(k);
}

static void ixsh_emit(IxshCtx* c, const char* msg, const char* ansi_color) {
    if (!msg) return;
    ixsh_buf_appends(&c->out, msg);
    if (msg[0] && msg[strlen(msg) - 1] != '\n') ixsh_buf_appends(&c->out, "\n");
    if (c->cb) c->cb(msg, c->cb_user);
    if (!c->silent) {
        if (ansi_color && ansi_color[0]) fprintf(stdout, "%s", ansi_color);
        if (c->tag[0]) fprintf(stdout, "[%s] ", c->tag);
        fprintf(stdout, "%s", msg);
        if (msg[0] && msg[strlen(msg) - 1] != '\n') fprintf(stdout, "\n");
        if (ansi_color && ansi_color[0]) fprintf(stdout, "\x1b[0m");
        fflush(stdout);
    }
}

static void ixsh_expand(const IxshCtx* c, const char* src, char* dst, size_t cap) {
    size_t j = 0;
    for (size_t i = 0; src[i] && j + 1 < cap;) {
        if (src[i] == '$' && src[i + 1] == '{') {
            const char* end = strchr(src + i + 2, '}');
            if (end) {
                char key[64];
                size_t kl = (size_t)(end - (src + i + 2));
                if (kl >= sizeof(key)) kl = sizeof(key) - 1;
                memcpy(key, src + i + 2, kl);
                key[kl] = '\0';
                const char* val = ixsh_var_get(c, key);
                if (val) {
                    size_t vl = strlen(val);
                    if (j + vl >= cap) vl = cap - j - 1;
                    memcpy(dst + j, val, vl);
                    j += vl;
                }
                i = (size_t)(end - src) + 1;
                continue;
            }
        }
        dst[j++] = src[i++];
    }
    dst[j] = '\0';
}

static void ixsh_trim(char* s) {
    size_t n = strlen(s);
    while (n > 0 && isspace((unsigned char)s[n - 1])) s[--n] = '\0';
    size_t st = 0;
    while (s[st] && isspace((unsigned char)s[st])) st++;
    if (st > 0) memmove(s, s + st, n - st + 1);
}

static void ixsh_unquote(const char* in, char* out, size_t cap) {
    size_t n = strlen(in);
    size_t st = 0, en = n;
    if (n >= 2 && ((in[0] == '"' && in[n - 1] == '"') || (in[0] == '\'' && in[n - 1] == '\''))) {
        st = 1;
        en = n - 1;
    }
    size_t j = 0;
    for (size_t i = st; i < en && j + 1 < cap; i++) {
        if (in[i] == '\\' && i + 1 < en) {
            i++;
            if (in[i] == 'n') out[j++] = '\n';
            else if (in[i] == 't') out[j++] = '\t';
            else if (in[i] == 'r') out[j++] = '\r';
            else out[j++] = in[i];
        } else {
            out[j++] = in[i];
        }
    }
    out[j] = '\0';
}

static int ixsh_mkdir_p(const char* path) {
    char tmp[1024];
    snprintf(tmp, sizeof(tmp), "%s", path);
    size_t len = strlen(tmp);
    if (len == 0) return 0;
    if (tmp[len - 1] == '/') tmp[len - 1] = '\0';
    for (char* p = tmp + 1; *p; p++) {
        if (*p == '/') {
            *p = '\0';
            mkdir(tmp, 0755);
            *p = '/';
        }
    }
    return (mkdir(tmp, 0755) == 0 || errno == EEXIST) ? 0 : -1;
}

static size_t ixsh_curl_write_mem(void* ptr, size_t size, size_t nmemb, void* userdata) {
    size_t total = size * nmemb;
    ixsh_buf_append((IxshBuf*)userdata, (const char*)ptr, total);
    return total;
}

static size_t ixsh_curl_write_file(void* ptr, size_t size, size_t nmemb, void* userdata) {
    return fwrite(ptr, size, nmemb, (FILE*)userdata);
}

static int ixsh_curl_progress(void* clientp, curl_off_t dltotal, curl_off_t dlnow, curl_off_t ultotal, curl_off_t ulnow) {
    (void)ultotal; (void)ulnow;
    int* silent = (int*)clientp;
    if (*silent || dltotal <= 0) return 0;
    int pct = (int)((dlnow * 100) / dltotal);
    int bars = pct / 4;
    fprintf(stderr, "\r\x1b[36m[");
    for (int i = 0; i < 25; i++) fputc(i < bars ? '#' : '-', stderr);
    fprintf(stderr, "] %3d%% (%.2f/%.2f MB)\x1b[0m", pct, (double)dlnow / 1048576.0, (double)dltotal / 1048576.0);
    fflush(stderr);
    return 0;
}

static int ixsh_http_get(const char* url, const char* ua, IxshBuf* out) {
    CURL* curl = curl_easy_init();
    if (!curl) return -1;
    curl_easy_setopt(curl, CURLOPT_URL, url);
    curl_easy_setopt(curl, CURLOPT_FOLLOWLOCATION, 1L);
    curl_easy_setopt(curl, CURLOPT_USERAGENT, ua ? ua : "ixsh/1.3.0");
    curl_easy_setopt(curl, CURLOPT_TIMEOUT, 25L);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, ixsh_curl_write_mem);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, out);
    CURLcode rc = curl_easy_perform(curl);
    long code = 0;
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &code);
    curl_easy_cleanup(curl);
    if (rc != CURLE_OK || (code >= 400 && code != 0)) {
        snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "HTTP GET %s failed (curl=%d http=%ld)", url, (int)rc, code);
        return -1;
    }
    return 0;
}

static int ixsh_http_download(const char* url, const char* dest, int silent, long* out_bytes) {
    char dir[1024];
    snprintf(dir, sizeof(dir), "%s", dest);
    char* slash = strrchr(dir, '/');
    if (slash) {
        *slash = '\0';
        if (dir[0]) ixsh_mkdir_p(dir);
    }
    FILE* fp = fopen(dest, "wb");
    if (!fp) {
        snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "cannot open %s for write", dest);
        return -1;
    }
    CURL* curl = curl_easy_init();
    if (!curl) { fclose(fp); return -1; }
    curl_easy_setopt(curl, CURLOPT_URL, url);
    curl_easy_setopt(curl, CURLOPT_FOLLOWLOCATION, 1L);
    curl_easy_setopt(curl, CURLOPT_USERAGENT, "ixsh/1.3.0");
    curl_easy_setopt(curl, CURLOPT_TIMEOUT, 120L);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, ixsh_curl_write_file);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, fp);
    curl_easy_setopt(curl, CURLOPT_NOPROGRESS, silent ? 1L : 0L);
    curl_easy_setopt(curl, CURLOPT_XFERINFOFUNCTION, ixsh_curl_progress);
    curl_easy_setopt(curl, CURLOPT_XFERINFODATA, &silent);
    CURLcode rc = curl_easy_perform(curl);
    long code = 0;
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &code);
    curl_easy_cleanup(curl);
    long sz = ftell(fp);
    fclose(fp);
    if (!silent) fprintf(stderr, "\n");
    if (rc != CURLE_OK || (code >= 400 && code != 0)) {
        remove(dest);
        snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "download %s failed (curl=%d http=%ld)", url, (int)rc, code);
        return -1;
    }
    if (out_bytes) *out_bytes = sz;
    return 0;
}

static int ixsh_json_get_str(const char* json, const char* key, char* out, size_t cap) {
    char needle[128];
    snprintf(needle, sizeof(needle), "\"%s\"", key);
    const char* p = json;
    while ((p = strstr(p, needle)) != NULL) {
        p += strlen(needle);
        while (*p && isspace((unsigned char)*p)) p++;
        if (*p != ':') continue;
        p++;
        while (*p && isspace((unsigned char)*p)) p++;
        if (*p != '"') continue;
        p++;
        size_t j = 0;
        while (*p && *p != '"' && j + 1 < cap) {
            if (*p == '\\' && p[1]) {
                p++;
                if (*p == 'n') out[j++] = '\n';
                else if (*p == 't') out[j++] = '\t';
                else out[j++] = *p;
            } else {
                out[j++] = *p;
            }
            p++;
        }
        out[j] = '\0';
        return 1;
    }
    return 0;
}

static void ixsh_url_encode(const char* s, char* out, size_t cap) {
    static const char* hex = "0123456789ABCDEF";
    size_t j = 0;
    for (size_t i = 0; s[i] && j + 4 < cap; i++) {
        unsigned char c = (unsigned char)s[i];
        if (isalnum(c) || c == '-' || c == '_' || c == '.' || c == '~') {
            out[j++] = (char)c;
        } else if (c == ' ') {
            out[j++] = '+';
        } else {
            out[j++] = '%';
            out[j++] = hex[c >> 4];
            out[j++] = hex[c & 0x0F];
        }
    }
    out[j] = '\0';
}

static int ixsh_hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static void ixsh_url_decode(const char* s, char* out, size_t cap) {
    size_t j = 0;
    for (size_t i = 0; s[i] && j + 1 < cap; i++) {
        if (s[i] == '%' && ixsh_hex_val(s[i + 1]) >= 0 && ixsh_hex_val(s[i + 2]) >= 0) {
            out[j++] = (char)((ixsh_hex_val(s[i + 1]) << 4) | ixsh_hex_val(s[i + 2]));
            i += 2;
        } else if (s[i] == '+') {
            out[j++] = ' ';
        } else {
            out[j++] = s[i];
        }
    }
    out[j] = '\0';
}

static int ixsh_exec_proc(const char* cmd, IxshBuf* out) {
    int pfd[2];
    if (pipe(pfd) != 0) return -1;
    pid_t pid = fork();
    if (pid < 0) { close(pfd[0]); close(pfd[1]); return -1; }
    if (pid == 0) {
        close(pfd[0]);
        dup2(pfd[1], STDOUT_FILENO);
        dup2(pfd[1], STDERR_FILENO);
        close(pfd[1]);
        execl("/bin/sh", "sh", "-c", cmd, (char*)NULL);
        _exit(127);
    }
    close(pfd[1]);
    char tmp[1024];
    ssize_t n;
    while ((n = read(pfd[0], tmp, sizeof(tmp))) > 0) {
        ixsh_buf_append(out, tmp, (size_t)n);
    }
    close(pfd[0]);
    int status = 0;
    waitpid(pid, &status, 0);
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static int ixsh_websearch(IxshCtx* c, const char* query, IxshBuf* res_out) {
    char enc[512];
    ixsh_url_encode(query, enc, sizeof(enc));
    char url[768];
    snprintf(url, sizeof(url), "https://html.duckduckgo.com/html/?q=%s", enc);
    IxshBuf html;
    ixsh_buf_init(&html);
    int found = 0;
        if (ixsh_http_get(url, "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36", &html) == 0) {
        const char* p = html.data;
        const char* marker = "class=\"result__a\"";
        while (found < 8 && (p = strstr(p, marker)) != NULL) {
            p += strlen(marker);
            const char* hp = strstr(p, "href=\"");
            if (!hp) break;
            hp += 6;
            const char* he = strchr(hp, '"');
            if (!he) break;
            char raw_href[1024];
            size_t hl = (size_t)(he - hp);
            if (hl >= sizeof(raw_href)) hl = sizeof(raw_href) - 1;
            memcpy(raw_href, hp, hl);
            raw_href[hl] = '\0';
            char clean_url[1024];
            const char* uddg = strstr(raw_href, "uddg=");
            if (uddg) {
                uddg += 5;
                char tmp_u[1024];
                size_t ul = 0;
                while (uddg[ul] && uddg[ul] != '&' && ul + 1 < sizeof(tmp_u)) {
                    tmp_u[ul] = uddg[ul];
                    ul++;
                }
                tmp_u[ul] = '\0';
                ixsh_url_decode(tmp_u, clean_url, sizeof(clean_url));
            } else {
                snprintf(clean_url, sizeof(clean_url), "%s", raw_href);
            }
            const char* gt = strchr(he, '>');
            if (!gt) break;
            gt++;
            const char* lt = strstr(gt, "</a>");
            if (!lt) break;
            char title[512];
            size_t tj = 0;
            int intag = 0;
            for (const char* t = gt; t < lt && tj + 1 < sizeof(title); t++) {
                if (*t == '<') intag = 1;
                else if (*t == '>') intag = 0;
                else if (!intag) title[tj++] = *t;
            }
            title[tj] = '\0';
            ixsh_trim(title);
            if (title[0] && strncmp(clean_url, "http", 4) == 0) {
                char line[1600];
                snprintf(line, sizeof(line), "%s\t%s\n", title, clean_url);
                ixsh_buf_appends(res_out, line);
                if (!c->silent) {
                    fprintf(stdout, "\x1b[33m%d.\x1b[0m \x1b[1m%s\x1b[0m\n   \x1b[34m%s\x1b[0m\n", found + 1, title, clean_url);
                }
                found++;
            }
            p = lt + 4;
        }
    }
    ixsh_buf_free(&html);
    if (found == 0) {
        char npm_url[768];
        snprintf(npm_url, sizeof(npm_url), "https://registry.npmjs.org/-/v1/search?text=%s&size=6", enc);
        IxshBuf nj;
        ixsh_buf_init(&nj);
        if (ixsh_http_get(npm_url, "ixsh/1.3.0", &nj) == 0 && nj.data) {
            const char* q = nj.data;
            while (found < 6 && (q = strstr(q, "\"package\":{")) != NULL) {
                q += 11;
                char name[256] = {0};
                char link[512] = {0};
                if (ixsh_json_get_str(q, "name", name, sizeof(name))) {
                    if (!ixsh_json_get_str(q, "homepage", link, sizeof(link))) {
                        if (!ixsh_json_get_str(q, "npm", link, sizeof(link))) {
                            snprintf(link, sizeof(link), "https://www.npmjs.com/package/%s", name);
                        }
                    }
                    char line[900];
                    snprintf(line, sizeof(line), "%s\t%s\n", name, link);
                    ixsh_buf_appends(res_out, line);
                    if (!c->silent) {
                        fprintf(stdout, "\x1b[33m%d.\x1b[0m \x1b[1m%s\x1b[0m\n   \x1b[34m%s\x1b[0m\n", found + 1, name, link);
                    }
                    found++;
                }
            }
        }
        ixsh_buf_free(&nj);
    }
    if (found == 0) {
        snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "no websearch results for %s", query);
        return -1;
    }
    return 0;
}

static int ixsh_install_pkg(IxshCtx* c, const char* pkg, const char* dest_in, int dry_run, char* res, size_t rcap) {
    char lpkg[128];
    size_t i = 0;
    for (; pkg[i] && i + 1 < sizeof(lpkg); i++) lpkg[i] = (char)tolower((unsigned char)pkg[i]);
    lpkg[i] = '\0';

    if (strcmp(lpkg, "node.js") == 0 || strcmp(lpkg, "nodejs") == 0 || strcmp(lpkg, "node") == 0) {
        IxshBuf j;
        ixsh_buf_init(&j);
        if (ixsh_http_get("https://nodejs.org/dist/index.json", "ixsh/1.3.0", &j) != 0) {
            ixsh_buf_free(&j);
            return -1;
        }
        const char* p = j.data;
        char ver[64] = {0}, lts[64] = {0};
        while ((p = strchr(p, '{')) != NULL) {
            const char* e = strchr(p, '}');
            if (!e) break;
            char obj[1024];
            size_t ol = (size_t)(e - p + 1);
            if (ol >= sizeof(obj)) ol = sizeof(obj) - 1;
            memcpy(obj, p, ol);
            obj[ol] = '\0';
            if (ixsh_json_get_str(obj, "lts", lts, sizeof(lts)) && lts[0] && strcmp(lts, "false") != 0) {
                if (ixsh_json_get_str(obj, "version", ver, sizeof(ver))) break;
            }
            p = e + 1;
        }
        ixsh_buf_free(&j);
        if (!ver[0]) return -1;
        char url[512];
        snprintf(url, sizeof(url), "https://nodejs.org/dist/%s/node-%s-linux-x64.tar.xz", ver, ver);
        if (dry_run) {
            snprintf(res, rcap, "node.js LTS %s (%s) -> %s", ver, lts, url);
            ixsh_emit(c, res, "\x1b[32m");
            return 0;
        }
        char out_dir[1024];
        if (dest_in && dest_in[0]) snprintf(out_dir, sizeof(out_dir), "%s", dest_in);
        else snprintf(out_dir, sizeof(out_dir), "%s/.ixsh/node", getenv("HOME") ? getenv("HOME") : ".");
        char tmp_arc[1200];
        snprintf(tmp_arc, sizeof(tmp_arc), "%s/node_lts.tar.xz", out_dir);
        if (ixsh_http_download(url, tmp_arc, c->silent, NULL) != 0) return -1;
        char tcmd[2400];
        snprintf(tcmd, sizeof(tcmd), "tar -xJf '%s' -C '%s' --strip-components=1", tmp_arc, out_dir);
        IxshBuf tb; ixsh_buf_init(&tb);
        int trc = ixsh_exec_proc(tcmd, &tb);
        ixsh_buf_free(&tb);
        remove(tmp_arc);
        if (trc != 0) return -1;
        snprintf(res, rcap, "installed node.js %s -> %s", ver, out_dir);
        ixsh_emit(c, res, "\x1b[32m");
        return 0;
    }

    char npm_name[128];
    if (strcmp(lpkg, "three.js") == 0 || strcmp(lpkg, "threejs") == 0) snprintf(npm_name, sizeof(npm_name), "three");
    else snprintf(npm_name, sizeof(npm_name), "%s", pkg);

    char meta_url[384];
    char tarball[512] = {0};
    char ver[64] = "latest";
    if (strncmp(pkg, "github:", 7) == 0) {
        snprintf(tarball, sizeof(tarball), "https://codeload.github.com/%s/tar.gz/HEAD", pkg + 7);
    } else {
        snprintf(meta_url, sizeof(meta_url), "https://registry.npmjs.org/%s/latest", npm_name);
        IxshBuf mj; ixsh_buf_init(&mj);
        if (ixsh_http_get(meta_url, "ixsh/1.3.0", &mj) != 0) { ixsh_buf_free(&mj); return -1; }
        ixsh_json_get_str(mj.data, "version", ver, sizeof(ver));
        int ok = ixsh_json_get_str(mj.data, "tarball", tarball, sizeof(tarball));
        ixsh_buf_free(&mj);
        if (!ok) return -1;
    }
    char out_dir[1024];
    if (dest_in && dest_in[0]) snprintf(out_dir, sizeof(out_dir), "%s", dest_in);
    else snprintf(out_dir, sizeof(out_dir), "vendor/%s", npm_name);

    if (dry_run) {
        snprintf(res, rcap, "%s@%s -> %s", npm_name, ver, tarball);
        ixsh_emit(c, res, "\x1b[32m");
        return 0;
    }
    char tmp_tgz[1200];
    snprintf(tmp_tgz, sizeof(tmp_tgz), "%s/_pkg.tgz", out_dir);
    if (ixsh_http_download(tarball, tmp_tgz, c->silent, NULL) != 0) return -1;
    char tcmd[2400];
    snprintf(tcmd, sizeof(tcmd), "tar -xzf '%s' -C '%s' --strip-components=1", tmp_tgz, out_dir);
    IxshBuf tb; ixsh_buf_init(&tb);
    int trc = ixsh_exec_proc(tcmd, &tb);
    ixsh_buf_free(&tb);
    remove(tmp_tgz);
    if (trc != 0) return -1;
    snprintf(res, rcap, "installed %s@%s -> %s", npm_name, ver, out_dir);
    ixsh_emit(c, res, "\x1b[32m");
    return 0;
}

static int ixsh_split_tokens(const char* line, char toks[16][512]) {
    int count = 0;
    const char* p = line;
    while (*p && count < 16) {
        while (*p && isspace((unsigned char)*p)) p++;
        if (!*p) break;
        int j = 0;
        if (*p == '"' || *p == '\'') {
            char q = *p++;
            while (*p && *p != q && j + 1 < 511) {
                if (*p == '\\' && p[1]) p++;
                toks[count][j++] = *p++;
            }
            if (*p == q) p++;
        } else {
            while (*p && !isspace((unsigned char)*p) && j + 1 < 511) {
                toks[count][j++] = *p++;
            }
        }
        toks[count][j] = '\0';
        count++;
    }
    return count;
}

static int ixsh_eval_line(IxshCtx* c, const char* raw) {
    char line[2048];
    snprintf(line, sizeof(line), "%s", raw);
    // Strip // and # comments outside quotes
    int in_q = 0;
    for (size_t i = 0; line[i]; i++) {
        if (in_q) {
            if (line[i] == '\\' && line[i + 1]) i++;
            else if (line[i] == in_q) in_q = 0;
        } else if (line[i] == '"' || line[i] == '\'') in_q = line[i];
        else if (line[i] == '#' || (line[i] == '/' && line[i + 1] == '/')) { line[i] = '\0'; break; }
    }
    ixsh_trim(line);
    size_t n = strlen(line);
    if (n > 0 && line[n - 1] == ';') { line[--n] = '\0'; ixsh_trim(line); }
    if (!line[0] || strcmp(line, "}") == 0) return 0;

    char assign_var[64] = {0};
    const char* cmd_line = line;
    if (strncmp(line, "let ", 4) == 0) {
        const char* eq = strchr(line + 4, '=');
        if (eq) {
            size_t vl = (size_t)(eq - (line + 4));
            if (vl >= sizeof(assign_var)) vl = sizeof(assign_var) - 1;
            memcpy(assign_var, line + 4, vl);
            assign_var[vl] = '\0';
            ixsh_trim(assign_var);
            cmd_line = eq + 1;
            while (*cmd_line && isspace((unsigned char)*cmd_line)) cmd_line++;
            if (cmd_line[0] == '"' || cmd_line[0] == '\'') {
                char uq[1024], ex[1024];
                ixsh_unquote(cmd_line, uq, sizeof(uq));
                ixsh_expand(c, uq, ex, sizeof(ex));
                ixsh_var_set(c, assign_var, ex);
                return 0;
            }
        }
    }

    char toks[16][512];
    int nt = ixsh_split_tokens(cmd_line, toks);
    if (nt <= 0) return 0;
    const char* kw = toks[0];
    int rc = 0;
    char res[2048] = {0};

    if (strcmp(kw, "silent") == 0) {
        if (nt >= 2 && (strcmp(toks[1], "false") == 0 || strcmp(toks[1], "0") == 0)) c->silent = 0;
        else c->silent = 1;
    } else if (strcmp(kw, "on_output") == 0) {
        if (nt >= 2) ixsh_expand(c, toks[1], c->tag, sizeof(c->tag));
    } else if (strcmp(kw, "print") == 0 || strcmp(kw, "println") == 0 || strcmp(kw, "echo") == 0) {
        if (nt >= 2) {
            ixsh_expand(c, toks[1], res, sizeof(res));
            ixsh_emit(c, res, "");
        }
    } else if (strcmp(kw, "env") == 0 && nt >= 2) {
        if (strcmp(toks[1], "set") == 0 && nt >= 4) {
            char ex[1024]; ixsh_expand(c, toks[3], ex, sizeof(ex));
            setenv(toks[2], ex, 1);
            ixsh_var_set(c, toks[2], ex);
            snprintf(res, sizeof(res), "%s", ex);
        } else if (strcmp(toks[1], "get") == 0 && nt >= 3) {
            const char* v = ixsh_var_get(c, toks[2]);
            snprintf(res, sizeof(res), "%s", v ? v : "");
            ixsh_emit(c, res, "\x1b[36m");
        }
    } else if (strcmp(kw, "fs") == 0 && nt >= 3) {
        char p1[1024]; ixsh_expand(c, toks[2], p1, sizeof(p1));
        if (strcmp(toks[1], "mkdir") == 0) { rc = ixsh_mkdir_p(p1); }
        else if (strcmp(toks[1], "exists") == 0) {
            struct stat st;
            rc = (stat(p1, &st) == 0) ? 0 : 1;
            snprintf(res, sizeof(res), "%s", rc == 0 ? "true" : "false");
            ixsh_emit(c, res, rc == 0 ? "\x1b[32m" : "\x1b[33m");
        } else if (strcmp(toks[1], "rm") == 0) {
            char rmcmd[1200]; snprintf(rmcmd, sizeof(rmcmd), "rm -rf '%s'", p1);
            IxshBuf b; ixsh_buf_init(&b); rc = ixsh_exec_proc(rmcmd, &b); ixsh_buf_free(&b);
        } else if (strcmp(toks[1], "write") == 0 && nt >= 4) {
            char d[1024]; ixsh_expand(c, toks[3], d, sizeof(d));
            FILE* f = fopen(p1, "wb");
            if (f) { fwrite(d, 1, strlen(d), f); fclose(f); } else rc = 1;
        } else if (strcmp(toks[1], "read") == 0) {
            FILE* f = fopen(p1, "rb");
            if (f) { size_t r = fread(res, 1, sizeof(res) - 1, f); res[r] = '\0'; fclose(f); } else rc = 1;
        } else if (strcmp(toks[1], "ls") == 0) {
            DIR* dp = opendir(p1);
            if (dp) {
                struct dirent* de;
                while ((de = readdir(dp)) != NULL) {
                    if (de->d_name[0] == '.') continue;
                    size_t rl = strlen(res);
                    snprintf(res + rl, sizeof(res) - rl, "%s\n", de->d_name);
                }
                closedir(dp);
                ixsh_emit(c, res, "");
            } else rc = 1;
        }
    } else if (strcmp(kw, "fetch") == 0 && nt >= 2) {
        char url[1024]; ixsh_expand(c, toks[1], url, sizeof(url));
        const char* dst = NULL;
        char dst_exp[1024];
        for (int i = 2; i + 1 < nt; i++) {
            if (strcmp(toks[i], "->") == 0) { ixsh_expand(c, toks[i + 1], dst_exp, sizeof(dst_exp)); dst = dst_exp; break; }
        }
        if (dst) {
            long sz = 0;
            rc = ixsh_http_download(url, dst, c->silent, &sz);
            if (rc == 0) {
                snprintf(res, sizeof(res), "downloaded %ld bytes -> %s", sz, dst);
                ixsh_emit(c, res, "\x1b[32m");
            }
        } else {
            IxshBuf b; ixsh_buf_init(&b);
            rc = ixsh_http_get(url, "ixsh/1.3.0", &b);
            if (rc == 0) {
                snprintf(res, sizeof(res), "%s", b.data ? b.data : "");
                if (!c->silent && b.data) fprintf(stdout, "%s\n", b.data);
            }
            ixsh_buf_free(&b);
        }
    } else if (strcmp(kw, "websearch") == 0 && nt >= 2) {
        char q[512]; ixsh_expand(c, toks[1], q, sizeof(q));
        IxshBuf b; ixsh_buf_init(&b);
        rc = ixsh_websearch(c, q, &b);
        if (rc == 0 && b.data) {
            ixsh_buf_appends(&c->out, b.data);
            snprintf(res, sizeof(res), "%s", b.data);
        }
        ixsh_buf_free(&b);
    } else if (strcmp(kw, "install") == 0 && nt >= 2) {
        char pkg[256]; ixsh_expand(c, toks[1], pkg, sizeof(pkg));
        char dst[1024] = {0};
        int dry = 0;
        for (int i = 2; i < nt; i++) {
            if (strcmp(toks[i], "--dry-run") == 0 || strcmp(toks[i], "--check") == 0) dry = 1;
            else if (strcmp(toks[i], "->") == 0 && i + 1 < nt) { ixsh_expand(c, toks[i + 1], dst, sizeof(dst)); i++; }
        }
        rc = ixsh_install_pkg(c, pkg, dst, dry, res, sizeof(res));
    } else if (strcmp(kw, "exec") == 0 && nt >= 2) {
        char cmd[1024]; ixsh_expand(c, toks[1], cmd, sizeof(cmd));
        IxshBuf b; ixsh_buf_init(&b);
        rc = ixsh_exec_proc(cmd, &b);
        if (b.data) {
            ixsh_buf_appends(&c->out, b.data);
            snprintf(res, sizeof(res), "%s", b.data);
            ixsh_trim(res);
            if (!c->silent) fprintf(stdout, "%s", b.data);
        }
        ixsh_buf_free(&b);
    } else if (strcmp(kw, "help") == 0) {
        ixsh_emit(c, "IX Shell v1.3.0: install | fetch | websearch | exec | env | fs | silent | history | clear | exit", "\x1b[36m");
    } else if (strcmp(kw, "clear") == 0) {
        if (!c->silent) { fprintf(stdout, "\x1b[2J\x1b[H"); fflush(stdout); }
    } else if (strcmp(kw, "exit") == 0 || strcmp(kw, "quit") == 0) {
        c->exit_req = 1;
        rc = (nt >= 2) ? atoi(toks[1]) : 0;
    } else if (strncmp(kw, "return", 6) == 0) {
        c->exit_req = 1;
        rc = (nt >= 2) ? atoi(toks[1]) : 0;
    } else {
        snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "unknown ixsh command: %s", kw);
        ixsh_emit(c, g_ixsh_last_err, "\x1b[31m");
        rc = 1;
    }

    if (assign_var[0]) ixsh_var_set(c, assign_var, res);
    if (res[0]) snprintf(g_ixsh_last_out, sizeof(g_ixsh_last_out), "%s", res);
    c->last_code = rc;
    return rc;
}

static int ixsh_run_script_ctx(IxshCtx* c, const char* script) {
    if (!script) return -1;
    const char* p = script;
    char line[2048];
    while (*p && !c->exit_req) {
        const char* nl = strchr(p, '\n');
        size_t len = nl ? (size_t)(nl - p) : strlen(p);
        if (len >= sizeof(line)) len = sizeof(line) - 1;
        memcpy(line, p, len);
        line[len] = '\0';
        ixsh_eval_line(c, line);
        p = nl ? (nl + 1) : (p + len);
    }
    if (c->out.data && c->out.len > 0) {
        snprintf(g_ixsh_last_out, sizeof(g_ixsh_last_out), "%s", c->out.data);
    }
    return c->last_code;
}

/* Public C-ABI for engines (Grom Engine, C/C++, Rust, C#) — zero console window created. */
const char* ixsh_version(void) { return "ixsh 1.3.0"; }

int ixsh_exec_cb(const char* script, int silent, ixsh_log_cb cb, void* user_data) {
    IxshCtx ctx;
    ixsh_ctx_init(&ctx, silent, cb, user_data);
    int rc = ixsh_run_script_ctx(&ctx, script);
    ixsh_buf_free(&ctx.out);
    return rc;
}

int ixsh_exec(const char* script, int silent, char* out_buf, size_t out_cap) {
    IxshCtx ctx;
    ixsh_ctx_init(&ctx, silent, NULL, NULL);
    int rc = ixsh_run_script_ctx(&ctx, script);
    if (out_buf && out_cap > 0) {
        snprintf(out_buf, out_cap, "%s", ctx.out.data ? ctx.out.data : "");
    }
    ixsh_buf_free(&ctx.out);
    return rc;
}

int ixsh_exec_file(const char* path, int silent, char* out_buf, size_t out_cap) {
    FILE* f = fopen(path, "rb");
    if (!f) {
        snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "cannot open %s", path ? path : "");
        return -1;
    }
    fseek(f, 0, SEEK_END);
    long sz = ftell(f);
    fseek(f, 0, SEEK_SET);
    char* buf = (char*)malloc((size_t)sz + 1);
    if (!buf) { fclose(f); return -1; }
    size_t r = fread(buf, 1, (size_t)sz, f);
    buf[r] = '\0';
    fclose(f);
    int rc = ixsh_exec(buf, silent, out_buf, out_cap);
    free(buf);
    return rc;
}

/* Interactive raw-termios minimal shell with Up/Down history & ANSI prompt. */
static void ixsh_repl_interactive(void) {
    char hist[128][512];
    int hcount = 0;
    char hpath[512];
    snprintf(hpath, sizeof(hpath), "%s/.ixsh_history", getenv("HOME") ? getenv("HOME") : ".");
    FILE* hf = fopen(hpath, "r");
    if (hf) {
        while (hcount < 128 && fgets(hist[hcount], sizeof(hist[0]), hf)) {
            ixsh_trim(hist[hcount]);
            if (hist[hcount][0]) hcount++;
        }
        fclose(hf);
    }
    IxshCtx ctx;
    ixsh_ctx_init(&ctx, 0, NULL, NULL);
    fprintf(stdout, "\x1b[1;36mIX Shell (ixsh) v1.3.0\x1b[0m — native libcurl CLI (type `help` or `exit`)\n");
    int is_tty = isatty(STDIN_FILENO);
    while (!ctx.exit_req) {
        char line[512] = {0};
        if (is_tty) {
            fprintf(stdout, "\x1b[1;32mixsh>\x1b[0m ");
            fflush(stdout);
            struct termios orig, raw;
            tcgetattr(STDIN_FILENO, &orig);
            raw = orig;
            raw.c_lflag &= (tcflag_t)~(ECHO | ICANON);
            tcsetattr(STDIN_FILENO, TCSAFLUSH, &raw);
            int pos = 0, hidx = hcount;
            for (;;) {
                unsigned char ch = 0;
                if (read(STDIN_FILENO, &ch, 1) <= 0) { line[0] = '\0'; ctx.exit_req = 1; break; }
                if (ch == '\r' || ch == '\n') { line[pos] = '\0'; fprintf(stdout, "\n"); break; }
                if (ch == 4 && pos == 0) { ctx.exit_req = 1; fprintf(stdout, "\n"); break; }
                if ((ch == 127 || ch == 8) && pos > 0) {
                    pos--; line[pos] = '\0'; fprintf(stdout, "\b \b"); fflush(stdout);
                } else if (ch == 27) {
                    unsigned char seq[2] = {0, 0};
                    if (read(STDIN_FILENO, &seq[0], 1) == 1 && read(STDIN_FILENO, &seq[1], 1) == 1 && seq[0] == '[') {
                        if (seq[1] == 'A' && hidx > 0) hidx--;
                        else if (seq[1] == 'B' && hidx < hcount) hidx++;
                        while (pos > 0) { fprintf(stdout, "\b \b"); pos--; }
                        if (hidx < hcount) {
                            snprintf(line, sizeof(line), "%s", hist[hidx]);
                            pos = (int)strlen(line);
                            fprintf(stdout, "%s", line);
                        } else {
                            line[0] = '\0';
                        }
                        fflush(stdout);
                    }
                } else if (ch >= 32 && pos + 1 < (int)sizeof(line)) {
                    line[pos++] = (char)ch; line[pos] = '\0';
                    fputc(ch, stdout); fflush(stdout);
                }
            }
            tcsetattr(STDIN_FILENO, TCSAFLUSH, &orig);
        } else {
            if (!fgets(line, sizeof(line), stdin)) break;
        }
        ixsh_trim(line);
        if (!line[0]) continue;
        if (strcmp(line, "history") == 0) {
            for (int i = 0; i < hcount; i++) fprintf(stdout, "%3d: %s\n", i + 1, hist[i]);
            continue;
        }
        if (hcount < 128) snprintf(hist[hcount++], sizeof(hist[0]), "%s", line);
        FILE* ha = fopen(hpath, "a");
        if (ha) { fprintf(ha, "%s\n", line); fclose(ha); }
        ixsh_eval_line(&ctx, line);
    }
    ixsh_buf_free(&ctx.out);
}
"#,
    );
    out
}

/// Emit C11 `IxStr` bridge functions when `.ix`/`.ixg` calls `ixsh_*` builtins (always silent!).
pub fn emit_ixsh_c_ix_wrappers() -> &'static str {
    r#"
static inline IxStr ix_ixsh_make_str(const char* s) {
    size_t n = s ? strlen(s) : 0;
    char* copy = (char*)malloc(n + 1);
    if (!copy) return ix_str_lit("", 0);
    if (n > 0) memcpy(copy, s, n);
    copy[n] = '\0';
    return (IxStr){ copy, (int64_t)n };
}
static inline IxStr ix_ixsh_exec_str(IxStr script) {
    char* buf = (char*)malloc(65536);
    if (!buf) return ix_str_lit("", 0);
    buf[0] = '\0';
    ixsh_exec(script.ptr ? script.ptr : "", 1, buf, 65536);
    IxStr out = ix_ixsh_make_str(buf);
    free(buf);
    return out;
}
static inline int32_t ix_ixsh_exec_code(IxStr script) {
    return (int32_t)ixsh_exec(script.ptr ? script.ptr : "", 1, NULL, 0);
}
static inline IxStr ix_ixsh_exec_file_str(IxStr path) {
    char* buf = (char*)malloc(65536);
    if (!buf) return ix_str_lit("", 0);
    buf[0] = '\0';
    ixsh_exec_file(path.ptr ? path.ptr : "", 1, buf, 65536);
    IxStr out = ix_ixsh_make_str(buf);
    free(buf);
    return out;
}
static inline IxStr ix_ixsh_run_embedded(IxStr name) {
    const char* key = name.ptr ? name.ptr : "";
    for (int i = 0; IXSH_EMBEDDED[i].name != NULL; i++) {
        if (strcmp(IXSH_EMBEDDED[i].name, key) == 0) {
            char* buf = (char*)malloc(65536);
            if (!buf) return ix_str_lit("", 0);
            buf[0] = '\0';
            ixsh_exec(IXSH_EMBEDDED[i].code, 1, buf, 65536);
            IxStr out = ix_ixsh_make_str(buf);
            free(buf);
            return out;
        }
    }
    snprintf(g_ixsh_last_err, sizeof(g_ixsh_last_err), "embedded .ixsh not found: %s", key);
    return ix_str_lit("", 0);
}
static inline int32_t ix_ixsh_install(IxStr pkg, IxStr dest) {
    IxshCtx ctx;
    ixsh_ctx_init(&ctx, 1, NULL, NULL);
    char res[2048] = {0};
    int rc = ixsh_install_pkg(&ctx, pkg.ptr ? pkg.ptr : "", dest.ptr ? dest.ptr : "", 0, res, sizeof(res));
    if (res[0]) snprintf(g_ixsh_last_out, sizeof(g_ixsh_last_out), "%s", res);
    ixsh_buf_free(&ctx.out);
    return (int32_t)rc;
}
static inline int32_t ix_ixsh_fetch(IxStr url, IxStr dest) {
    long sz = 0;
    int rc = ixsh_http_download(url.ptr ? url.ptr : "", dest.ptr ? dest.ptr : "", 1, &sz);
    if (rc == 0) snprintf(g_ixsh_last_out, sizeof(g_ixsh_last_out), "downloaded %ld bytes", sz);
    return (int32_t)rc;
}
static inline IxStr ix_ixsh_websearch(IxStr query) {
    IxshCtx ctx;
    ixsh_ctx_init(&ctx, 1, NULL, NULL);
    IxshBuf b; ixsh_buf_init(&b);
    int rc = ixsh_websearch(&ctx, query.ptr ? query.ptr : "", &b);
    IxStr out = (rc == 0 && b.data) ? ix_ixsh_make_str(b.data) : ix_str_lit("", 0);
    if (rc == 0 && b.data) snprintf(g_ixsh_last_out, sizeof(g_ixsh_last_out), "%s", b.data);
    ixsh_buf_free(&b);
    ixsh_buf_free(&ctx.out);
    return out;
}
static inline IxStr ix_ixsh_last_output(void) { return ix_ixsh_make_str(g_ixsh_last_out); }
static inline IxStr ix_ixsh_last_error(void) { return ix_ixsh_make_str(g_ixsh_last_err); }
"#
}

pub fn emit_ixsh_standalone_c(script_name: &str, script_code: &str, is_lib: bool) -> String {
    let mut out = emit_ixsh_c_runtime(&[(script_name.to_string(), script_code.to_string())]);
    if !is_lib {
        let _ = writeln!(
            out,
            r#"
int main(int argc, char** argv) {{
    curl_global_init(CURL_GLOBAL_DEFAULT);
    if (argc >= 2 && (strcmp(argv[1], "--shell") == 0 || strcmp(argv[1], "-i") == 0)) {{
        ixsh_repl_interactive();
        curl_global_cleanup();
        return 0;
    }}
    if (argc >= 3 && strcmp(argv[1], "-c") == 0) {{
        int silent = (argc >= 4 && strcmp(argv[3], "--silent") == 0) ? 1 : 0;
        int rc = ixsh_exec(argv[2], silent, NULL, 0);
        curl_global_cleanup();
        return rc;
    }}
    int silent = (argc >= 2 && strcmp(argv[1], "--silent") == 0) ? 1 : 0;
    int rc = 0;
    if (IXSH_EMBEDDED[0].code && IXSH_EMBEDDED[0].code[0]) {{
        rc = ixsh_exec(IXSH_EMBEDDED[0].code, silent, NULL, 0);
    }} else {{
        ixsh_repl_interactive();
    }}
    curl_global_cleanup();
    return rc;
}}"#
        );
    }
    out
}

// ───────── Native Windows x64 Runtime (WinHTTP + CreateProcessW CREATE_NO_WINDOW) ─────────

pub fn emit_ixsh_win_rs_runtime(embedded: &[(String, String)]) -> String {
    let mut out = String::with_capacity(28_000);
    out.push_str(
        r#"// ════════════ IX-Shell (`.ixsh`) Native Windows x64 Runtime (WinHTTP + CREATE_NO_WINDOW) ════════════
#[allow(dead_code, non_snake_case, non_camel_case_types, unused_imports)]
mod ixsh_rt {
    use std::ffi::{c_char, c_void, CString};
    use std::fs;
    use std::io::{self, BufRead, Write};
    use std::path::Path;
    use std::ptr;
    use std::sync::Mutex;

    pub type IxshLogCb = Option<unsafe extern "C" fn(*const c_char, *mut c_void)>;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5; // -11i32 as u32
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
    const WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS: u32 = 2;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[repr(C)]
    struct SECURITY_ATTRIBUTES {
        nLength: u32,
        lpSecurityDescriptor: *mut c_void,
        bInheritHandle: i32,
    }

    #[repr(C)]
    struct STARTUPINFOW {
        cb: u32,
        lpReserved: *mut u16,
        lpDesktop: *mut u16,
        lpTitle: *mut u16,
        dwX: u32,
        dwY: u32,
        dwXSize: u32,
        dwYSize: u32,
        dwXCountChars: u32,
        dwYCountChars: u32,
        dwFillAttribute: u32,
        dwFlags: u32,
        wShowWindow: u16,
        cbReserved2: u16,
        lpReserved2: *mut u8,
        hStdInput: *mut c_void,
        hStdOutput: *mut c_void,
        hStdError: *mut c_void,
    }

    #[repr(C)]
    struct PROCESS_INFORMATION {
        hProcess: *mut c_void,
        hThread: *mut c_void,
        dwProcessId: u32,
        dwThreadId: u32,
    }

    #[repr(C)]
    struct URL_COMPONENTSW {
        dwStructSize: u32,
        lpszScheme: *mut u16,
        dwSchemeLength: u32,
        nScheme: i32,
        lpszHostName: *mut u16,
        dwHostNameLength: u32,
        nPort: u16,
        lpszUserName: *mut u16,
        dwUserNameLength: u32,
        lpszPassword: *mut u16,
        dwPasswordLength: u32,
        lpszUrlPath: *mut u16,
        dwUrlPathLength: u32,
        lpszExtraInfo: *mut u16,
        dwExtraInfoLength: u32,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(ua: *const u16, access_type: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> *mut c_void;
        fn WinHttpCrackUrl(url: *const u16, url_len: u32, flags: u32, comps: *mut URL_COMPONENTSW) -> i32;
        fn WinHttpConnect(session: *mut c_void, server: *const u16, port: u16, reserved: u32) -> *mut c_void;
        fn WinHttpOpenRequest(conn: *mut c_void, verb: *const u16, obj: *const u16, ver: *const u16, ref_: *const u16, accept: *const *const u16, flags: u32) -> *mut c_void;
        fn WinHttpSetTimeouts(h: *mut c_void, resolve: i32, connect: i32, send: i32, recv: i32) -> i32;
        fn WinHttpSetOption(h: *mut c_void, opt: u32, buf: *const c_void, len: u32) -> i32;
        fn WinHttpSendRequest(req: *mut c_void, headers: *const u16, hlen: u32, opt: *const c_void, olen: u32, total: u32, ctx: usize) -> i32;
        fn WinHttpReceiveResponse(req: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(req: *mut c_void, info: u32, name: *const u16, buf: *mut c_void, len: *mut u32, idx: *mut u32) -> i32;
        fn WinHttpQueryDataAvailable(req: *mut c_void, avail: *mut u32) -> i32;
        fn WinHttpReadData(req: *mut c_void, buf: *mut c_void, to_read: u32, read: *mut u32) -> i32;
        fn WinHttpCloseHandle(h: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreatePipe(read_h: *mut *mut c_void, write_h: *mut *mut c_void, sa: *const SECURITY_ATTRIBUTES, sz: u32) -> i32;
        fn SetHandleInformation(h: *mut c_void, mask: u32, flags: u32) -> i32;
        fn CreateProcessW(app: *const u16, cmd: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, cwd: *const u16, si: *const STARTUPINFOW, pi: *mut PROCESS_INFORMATION) -> i32;
        fn ReadFile(h: *mut c_void, buf: *mut c_void, to_read: u32, read: *mut u32, ov: *mut c_void) -> i32;
        fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
        fn GetExitCodeProcess(h: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
    }

    static LAST_OUT: Mutex<String> = Mutex::new(String::new());
    static LAST_ERR: Mutex<String> = Mutex::new(String::new());

    fn set_last_out(s: &str) {
        if let Ok(mut g) = LAST_OUT.lock() { *g = s.to_string(); }
    }
    fn set_last_err(s: &str) {
        if let Ok(mut g) = LAST_ERR.lock() { *g = s.to_string(); }
    }
    pub fn last_out() -> String { LAST_OUT.lock().map(|g| g.clone()).unwrap_or_default() }
    pub fn last_err() -> String { LAST_ERR.lock().map(|g| g.clone()).unwrap_or_default() }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    pub fn enable_ansi_console() {
        unsafe {
            let h = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut mode: u32 = 0;
            if GetConsoleMode(h, &mut mode) != 0 {
                let _ = SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }

    /// Native Windows HTTP/HTTPS GET via WinHTTP (no Python, no PowerShell, no console window).
    pub fn winhttp_get(url: &str, ua: &str) -> Result<Vec<u8>, String> {
        let wide_url = to_wide_nul(url);
        let mut host = vec![0u16; 512];
        let mut path = vec![0u16; 2048];
        let mut extra = vec![0u16; 2048];
        let mut uc = URL_COMPONENTSW {
            dwStructSize: std::mem::size_of::<URL_COMPONENTSW>() as u32,
            lpszScheme: ptr::null_mut(),
            dwSchemeLength: 0,
            nScheme: 0,
            lpszHostName: host.as_mut_ptr(),
            dwHostNameLength: host.len() as u32,
            nPort: 0,
            lpszUserName: ptr::null_mut(),
            dwUserNameLength: 0,
            lpszPassword: ptr::null_mut(),
            dwPasswordLength: 0,
            lpszUrlPath: path.as_mut_ptr(),
            dwUrlPathLength: path.len() as u32,
            lpszExtraInfo: extra.as_mut_ptr(),
            dwExtraInfoLength: extra.len() as u32,
        };
        unsafe {
            if WinHttpCrackUrl(wide_url.as_ptr(), (wide_url.len() - 1) as u32, 0, &mut uc) == 0 {
                return Err(format!("WinHttpCrackUrl failed for {url}"));
            }
            let host_str = String::from_utf16_lossy(&host[..uc.dwHostNameLength as usize]);
            let mut obj_str = String::from_utf16_lossy(&path[..uc.dwUrlPathLength as usize]);
            if uc.dwExtraInfoLength > 0 {
                obj_str.push_str(&String::from_utf16_lossy(&extra[..uc.dwExtraInfoLength as usize]));
            }
            if obj_str.is_empty() { obj_str.push('/'); }
            let is_https = uc.nScheme == 2; // INTERNET_SCHEME_HTTPS
            let w_ua = to_wide_nul(ua);
            let h_sess = WinHttpOpen(w_ua.as_ptr(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, ptr::null(), ptr::null(), 0);
            if h_sess.is_null() { return Err("WinHttpOpen failed".into()); }
            let _ = WinHttpSetTimeouts(h_sess, 10000, 10000, 15000, 60000);
            let w_host = to_wide_nul(&host_str);
            let h_conn = WinHttpConnect(h_sess, w_host.as_ptr(), uc.nPort, 0);
            if h_conn.is_null() {
                WinHttpCloseHandle(h_sess);
                return Err("WinHttpConnect failed".into());
            }
            let w_verb = to_wide_nul("GET");
            let w_obj = to_wide_nul(&obj_str);
            let flags = if is_https { WINHTTP_FLAG_SECURE } else { 0 };
            let h_req = WinHttpOpenRequest(h_conn, w_verb.as_ptr(), w_obj.as_ptr(), ptr::null(), ptr::null(), ptr::null(), flags);
            if h_req.is_null() {
                WinHttpCloseHandle(h_conn);
                WinHttpCloseHandle(h_sess);
                return Err("WinHttpOpenRequest failed".into());
            }
            let redir = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
            let _ = WinHttpSetOption(h_req, WINHTTP_OPTION_REDIRECT_POLICY, &redir as *const u32 as *const c_void, 4);
            let ok_send = WinHttpSendRequest(h_req, ptr::null(), 0, ptr::null(), 0, 0, 0);
            let ok_recv = if ok_send != 0 { WinHttpReceiveResponse(h_req, ptr::null_mut()) } else { 0 };
            if ok_recv == 0 {
                WinHttpCloseHandle(h_req); WinHttpCloseHandle(h_conn); WinHttpCloseHandle(h_sess);
                return Err(format!("WinHTTP request failed for {url}"));
            }
            let mut status: u32 = 0;
            let mut slen: u32 = 4;
            let _ = WinHttpQueryHeaders(h_req, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, ptr::null(), &mut status as *mut u32 as *mut c_void, &mut slen, ptr::null_mut());
            let mut data = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(h_req, &mut avail) == 0 || avail == 0 { break; }
                let mut chunk = vec![0u8; avail as usize];
                let mut read: u32 = 0;
                if WinHttpReadData(h_req, chunk.as_mut_ptr() as *mut c_void, avail, &mut read) == 0 || read == 0 { break; }
                data.extend_from_slice(&chunk[..read as usize]);
            }
            WinHttpCloseHandle(h_req); WinHttpCloseHandle(h_conn); WinHttpCloseHandle(h_sess);
            if status >= 400 {
                return Err(format!("HTTP {status} for {url}"));
            }
            Ok(data)
        }
    }

    /// Execute a command silently via Win32 `CreateProcessW` with `CREATE_NO_WINDOW` (0x08000000).
    pub fn exec_no_window(cmdline: &str) -> (i32, String) {
        let full = format!("cmd.exe /D /S /C \"{cmdline}\"");
        let mut w_cmd = to_wide_nul(&full);
        unsafe {
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: ptr::null_mut(),
                bInheritHandle: 1,
            };
            let mut rd: *mut c_void = ptr::null_mut();
            let mut wr: *mut c_void = ptr::null_mut();
            if CreatePipe(&mut rd, &mut wr, &sa, 0) == 0 {
                return (-1, String::new());
            }
            let _ = SetHandleInformation(rd, HANDLE_FLAG_INHERIT, 0);
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.dwFlags = STARTF_USESTDHANDLES;
            si.hStdOutput = wr;
            si.hStdError = wr;
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = CreateProcessW(
                ptr::null(),
                w_cmd.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1,
                CREATE_NO_WINDOW,
                ptr::null(),
                ptr::null(),
                &si,
                &mut pi,
            );
            CloseHandle(wr);
            if ok == 0 {
                CloseHandle(rd);
                return (-1, format!("CreateProcessW failed for: {cmdline}"));
            }
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let mut got: u32 = 0;
                if ReadFile(rd, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut got, ptr::null_mut()) == 0 || got == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..got as usize]);
            }
            WaitForSingleObject(pi.hProcess, INFINITE);
            let mut code: u32 = 1;
            GetExitCodeProcess(pi.hProcess, &mut code);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            CloseHandle(rd);
            (code as i32, String::from_utf8_lossy(&out).into_owned())
        }
    }

    fn json_get_str(json: &str, key: &str) -> Option<String> {
        let needle = format!("\"{key}\"");
        let mut idx = 0;
        while let Some(pos) = json[idx..].find(&needle) {
            let abs = idx + pos + needle.len();
            let rest = json[abs..].trim_start();
            if let Some(after) = rest.strip_prefix(':') {
                if let Some(s) = after.trim_start().strip_prefix('"') {
                    let mut out = String::new();
                    let mut esc = false;
                    for ch in s.chars() {
                        if esc {
                            match ch { 'n' => out.push('\n'), 't' => out.push('\t'), c => out.push(c) }
                            esc = false;
                        } else if ch == '\\' { esc = true; }
                        else if ch == '"' { return Some(out); }
                        else { out.push(ch); }
                    }
                }
            }
            idx = abs;
        }
        None
    }

    fn url_encode(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { out.push(b as char); }
            else if b == b' ' { out.push('+'); }
            else { out.push_str(&format!("%{b:02X}")); }
        }
        out
    }

    fn url_decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) { out.push(v); i += 3; continue; }
            } else if b[i] == b'+' { out.push(b' '); i += 1; continue; }
            out.push(b[i]); i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub fn install_pkg(pkg: &str, dest: &str, dry_run: bool, silent: bool) -> (i32, String) {
        let lpkg = pkg.to_ascii_lowercase();
        if lpkg == "node.js" || lpkg == "nodejs" || lpkg == "node" {
            let body = match winhttp_get("https://nodejs.org/dist/index.json", "ixsh/1.3.0") {
                Ok(v) => String::from_utf8_lossy(&v).into_owned(),
                Err(e) => { set_last_err(&e); return (1, e); }
            };
            let mut pos = 0;
            let mut found = None;
            while let Some(rel) = body[pos..].find('{') {
                let st = pos + rel;
                let Some(en_r) = body[st..].find('}') else { break; };
                let obj = &body[st..=st + en_r];
                if let Some(lts) = json_get_str(obj, "lts") {
                    if !lts.is_empty() && lts != "false" {
                        if let Some(ver) = json_get_str(obj, "version") { found = Some((ver, lts)); break; }
                    }
                }
                pos = st + en_r + 1;
            }
            let Some((ver, lts)) = found else { return (1, "LTS not found".into()); };
            let msi_url = format!("https://nodejs.org/dist/{ver}/node-{ver}-x64.msi");
            if dry_run { return (0, format!("node.js LTS {ver} ({lts}) -> {msi_url}")); }
            let (wg_rc, _) = exec_no_window("winget install -e --id OpenJS.NodeJS.LTS --silent --accept-package-agreements --accept-source-agreements");
            if wg_rc == 0 { return (0, format!("installed node.js LTS {ver} via winget")); }
            let msi_path = format!("{}\\node_setup.msi", std::env::temp_dir().to_string_lossy());
            match winhttp_get(&msi_url, "ixsh/1.3.0") {
                Ok(bytes) => {
                    if fs::write(&msi_path, &bytes).is_err() { return (1, "write msi failed".into()); }
                    let (rc, out) = exec_no_window(&format!("msiexec.exe /i \"{msi_path}\" /qn /norestart"));
                    let _ = fs::remove_file(&msi_path);
                    let _ = silent;
                    (rc, if rc == 0 { format!("installed node.js {ver}") } else { out })
                }
                Err(e) => { set_last_err(&e); (1, e) }
            }
        } else {
            let npm = if lpkg == "three.js" || lpkg == "threejs" { "three" } else { pkg };
            let (ver, tarball) = if let Some(repo) = pkg.strip_prefix("github:") {
                ("HEAD".to_string(), format!("https://codeload.github.com/{repo}/tar.gz/HEAD"))
            } else {
                let meta = match winhttp_get(&format!("https://registry.npmjs.org/{npm}/latest"), "ixsh/1.3.0") {
                    Ok(v) => String::from_utf8_lossy(&v).into_owned(),
                    Err(e) => { set_last_err(&e); return (1, e); }
                };
                let v = json_get_str(&meta, "version").unwrap_or_else(|| "latest".into());
                let Some(tb) = json_get_str(&meta, "tarball") else { return (1, "missing tarball".into()); };
                (v, tb)
            };
            let out_dir = if dest.is_empty() { format!("vendor\\{}", npm.replace('/', "_")) } else { dest.to_string() };
            if dry_run { return (0, format!("{npm}@{ver} -> {tarball}")); }
            let _ = fs::create_dir_all(&out_dir);
            let tmp = format!("{out_dir}\\_pkg.tgz");
            let bytes = match winhttp_get(&tarball, "ixsh/1.3.0") {
                Ok(b) => b,
                Err(e) => { set_last_err(&e); return (1, e); }
            };
            if fs::write(&tmp, &bytes).is_err() { return (1, "write tarball failed".into()); }
            let (rc, o) = exec_no_window(&format!("tar.exe -xzf \"{tmp}\" -C \"{out_dir}\" --strip-components=1"));
            let _ = fs::remove_file(&tmp);
            (rc, if rc == 0 { format!("installed {npm}@{ver} -> {out_dir}") } else { o })
        }
    }

    pub fn websearch(query: &str) -> (i32, String) {
        let enc = url_encode(query);
        let url = format!("https://html.duckduckgo.com/html/?q={enc}");
        let mut out = String::new();
        let mut found = 0;
        if let Ok(b) = winhttp_get(&url, "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36") {
            let html = String::from_utf8_lossy(&b).into_owned();
            let marker = "class=\"result__a\"";
            let mut idx = 0;
            while found < 8 {
                let Some(pos) = html[idx..].find(marker) else { break; };
                let abs = idx + pos + marker.len();
                let rest = &html[abs..];
                let Some(hp) = rest.find("href=\"") else { break; };
                let hs = hp + 6;
                let Some(he) = rest[hs..].find('"') else { break; };
                let raw = rest[hs..hs + he].replace("&amp;", "&");
                let clean = if let Some(u) = raw.find("uddg=") {
                    let p = &raw[u + 5..];
                    url_decode(&p[..p.find('&').unwrap_or(p.len())])
                } else { raw };
                let after = &rest[hs + he..];
                let Some(gt) = after.find('>') else { break; };
                let Some(lt) = after[gt + 1..].find("</a>") else { break; };
                let title = after[gt + 1..gt + 1 + lt].trim().replace("&amp;", "&");
                if !title.is_empty() && clean.starts_with("http") {
                    out.push_str(&format!("{title}\t{clean}\n"));
                    found += 1;
                }
                idx = abs + hs + he + gt + lt;
            }
        }
        if found == 0 {
            if let Ok(b) = winhttp_get(&format!("https://registry.npmjs.org/-/v1/search?text={enc}&size=6"), "ixsh/1.3.0") {
                let json = String::from_utf8_lossy(&b).into_owned();
                let mut pos = 0;
                while found < 6 {
                    let Some(rel) = json[pos..].find("\"package\":{") else { break; };
                    let st = pos + rel + 11;
                    let chunk = &json[st..(st + 1200).min(json.len())];
                    if let Some(name) = json_get_str(chunk, "name") {
                        let link = json_get_str(chunk, "homepage")
                            .or_else(|| json_get_str(chunk, "npm"))
                            .unwrap_or_else(|| format!("https://www.npmjs.com/package/{name}"));
                        out.push_str(&format!("{name}\t{link}\n"));
                        found += 1;
                    }
                    pos = st;
                }
            }
        }
        if found == 0 { (1, String::new()) } else { set_last_out(&out); (0, out) }
    }

    pub fn fetch_to_file(url: &str, dest: &str) -> (i32, String) {
        match winhttp_get(url, "ixsh/1.3.0") {
            Ok(bytes) => {
                if let Some(p) = Path::new(dest).parent() { let _ = fs::create_dir_all(p); }
                match fs::write(dest, &bytes) {
                    Ok(()) => { let m = format!("downloaded {} bytes -> {dest}", bytes.len()); set_last_out(&m); (0, m) }
                    Err(e) => { let m = e.to_string(); set_last_err(&m); (1, m) }
                }
            }
            Err(e) => { set_last_err(&e); (1, e) }
        }
    }

    fn split_toks(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut q: Option<char> = None;
        for ch in s.chars() {
            if let Some(qc) = q {
                if ch == qc { q = None; } else { cur.push(ch); }
            } else if ch == '"' || ch == '\'' { q = Some(ch); }
            else if ch.is_whitespace() { if !cur.is_empty() { out.push(std::mem::take(&mut cur)); } }
            else { cur.push(ch); }
        }
        if !cur.is_empty() { out.push(cur); }
        out
    }

    pub fn run_script(script: &str, mut silent: bool, cb: IxshLogCb, user: *mut c_void) -> (i32, String) {
        let mut log = String::new();
        let mut vars: Vec<(String, String)> = Vec::new();
        let mut last_code = 0i32;
        let expand = |s: &str, vs: &[(String, String)]| -> String {
            let mut r = s.to_string();
            for (k, v) in vs { r = r.replace(&format!("${{{k}}}"), v); }
            r
        };
        let mut emit = |msg: &str, is_silent: bool| {
            log.push_str(msg);
            if !msg.ends_with('\n') { log.push('\n'); }
            if let Some(f) = cb {
                if let Ok(cs) = CString::new(msg) { unsafe { f(cs.as_ptr(), user); } }
            }
            if !is_silent { println!("{msg}"); }
        };
        for raw in script.lines() {
            let mut line = raw.trim();
            if let Some(p) = line.find("//") { if !line[..p].contains('"') { line = line[..p].trim(); } }
            if let Some(p) = line.find('#') { if !line[..p].contains('"') { line = line[..p].trim(); } }
            let line = line.trim_end_matches(';').trim();
            if line.is_empty() || line == "}" { continue; }
            let (assign, body) = if let Some(rest) = line.strip_prefix("let ") {
                if let Some(eq) = rest.find('=') {
                    (Some(rest[..eq].trim().to_string()), rest[eq + 1..].trim())
                } else { (None, line) }
            } else { (None, line) };
            let body_str = expand(body, &vars);
            let toks = split_toks(&body_str);
            if toks.is_empty() { continue; }
            let (rc, res) = match toks[0].as_str() {
                "silent" => { silent = toks.get(1).map(|s| s != "false" && s != "0").unwrap_or(true); (0, String::new()) }
                "print" | "println" | "echo" => { let m = toks[1..].join(" "); emit(&m, silent); (0, m) }
                "env" if toks.get(1).map(|s| s.as_str()) == Some("set") && toks.len() >= 4 => {
                    std::env::set_var(&toks[2], &toks[3]); vars.push((toks[2].clone(), toks[3].clone())); (0, toks[3].clone())
                }
                "env" if toks.get(1).map(|s| s.as_str()) == Some("get") && toks.len() >= 3 => {
                    let v = std::env::var(&toks[2]).unwrap_or_default(); emit(&v, silent); (0, v)
                }
                "fs" if toks.get(1).map(|s| s.as_str()) == Some("mkdir") && toks.len() >= 3 => {
                    if fs::create_dir_all(&toks[2]).is_ok() { (0, toks[2].clone()) } else { (1, String::new()) }
                }
                "fs" if toks.get(1).map(|s| s.as_str()) == Some("exists") && toks.len() >= 3 => {
                    let ok = Path::new(&toks[2]).exists(); (if ok { 0 } else { 1 }, if ok { "true" } else { "false" }.into())
                }
                "fetch" if toks.len() >= 2 => {
                    if let Some(p) = toks.iter().position(|x| x == "->") {
                        let dst = toks.get(p + 1).map(|s| s.as_str()).unwrap_or("out.bin");
                        let (c, m) = fetch_to_file(&toks[1], dst); emit(&m, silent); (c, m)
                    } else {
                        match winhttp_get(&toks[1], "ixsh/1.3.0") {
                            Ok(b) => { let t = String::from_utf8_lossy(&b).into_owned(); emit(&t, silent); (0, t) }
                            Err(e) => { set_last_err(&e); (1, e) }
                        }
                    }
                }
                "websearch" if toks.len() >= 2 => {
                    let (c, m) = websearch(&toks[1..].join(" ")); emit(&m, silent); (c, m)
                }
                "install" if toks.len() >= 2 => {
                    let dry = toks.iter().any(|x| x == "--dry-run" || x == "--check");
                    let dst = toks.iter().position(|x| x == "->").and_then(|p| toks.get(p + 1)).map(|s| s.as_str()).unwrap_or("");
                    let (c, m) = install_pkg(&toks[1], dst, dry, silent); emit(&m, silent); (c, m)
                }
                "exec" if toks.len() >= 2 => {
                    let (c, m) = exec_no_window(&toks[1..].join(" "));
                    if !m.is_empty() { emit(m.trim_end(), silent); }
                    (c, m)
                }
                "help" => { let m = "IX Shell v1.3.0 (WinHTTP): install | fetch | websearch | exec | env | fs | silent | exit"; emit(m, silent); (0, m.into()) }
                "exit" | "quit" => break,
                _ => {
                    if assign.is_some() { (0, body_str.trim_matches('"').to_string()) }
                    else { let m = format!("unknown ixsh command: {}", toks[0]); emit(&m, silent); (1, m) }
                }
            };
            if let Some(var) = assign { vars.push((var, res.clone())); }
            if !res.is_empty() { set_last_out(&res); }
            last_code = rc;
        }
        if !log.is_empty() { set_last_out(&log); }
        (last_code, log)
    }

    pub fn repl() {
        enable_ansi_console();
        println!("\x1b[1;36mIX Shell (ixsh) v1.3.0\x1b[0m — native WinHTTP CLI (type `help` or `exit`)");
        let stdin = io::stdin();
        loop {
            print!("\x1b[1;32mixsh>\x1b[0m ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 { break; }
            let t = line.trim();
            if t == "exit" || t == "quit" { break; }
            if !t.is_empty() { let _ = run_script(t, false, None, ptr::null_mut()); }
        }
    }

    pub fn find_embedded(name: &str) -> Option<&'static str> {
        for (k, v) in IXSH_EMBEDDED {
            if *k == name { return Some(*v); }
        }
        None
    }

"#,
    );

    let _ = writeln!(out, "    pub const IXSH_EMBEDDED: &[(&str, &str)] = &[");
    for (name, code) in embedded {
        let _ = writeln!(out, "        (\"{}\", \"{}\"),", rs_escape(name), rs_escape(code));
    }
    out.push_str(
        r#"    ];
}

#[no_mangle]
pub extern "C" fn ixsh_version() -> *const std::ffi::c_char {
    b"ixsh 1.3.0\0".as_ptr() as *const std::ffi::c_char
}

#[no_mangle]
pub unsafe extern "C" fn ixsh_exec_cb(
    script: *const std::ffi::c_char,
    silent: std::ffi::c_int,
    cb: ixsh_rt::IxshLogCb,
    user_data: *mut std::ffi::c_void,
) -> std::ffi::c_int {
    if script.is_null() { return -1; }
    let s = std::ffi::CStr::from_ptr(script).to_string_lossy();
    let (rc, _) = ixsh_rt::run_script(&s, silent != 0, cb, user_data);
    rc
}

#[no_mangle]
pub unsafe extern "C" fn ixsh_exec(
    script: *const std::ffi::c_char,
    silent: std::ffi::c_int,
    out_buf: *mut std::ffi::c_char,
    out_cap: usize,
) -> std::ffi::c_int {
    if script.is_null() { return -1; }
    let s = std::ffi::CStr::from_ptr(script).to_string_lossy();
    let (rc, log) = ixsh_rt::run_script(&s, silent != 0, None, std::ptr::null_mut());
    if !out_buf.is_null() && out_cap > 0 {
        let bytes = log.as_bytes();
        let n = bytes.len().min(out_cap - 1);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, n);
        *out_buf.add(n) = 0;
    }
    rc
}

#[no_mangle]
pub unsafe extern "C" fn ixsh_exec_file(
    path: *const std::ffi::c_char,
    silent: std::ffi::c_int,
    out_buf: *mut std::ffi::c_char,
    out_cap: usize,
) -> std::ffi::c_int {
    if path.is_null() { return -1; }
    let p = std::ffi::CStr::from_ptr(path).to_string_lossy();
    match std::fs::read_to_string(p.as_ref()) {
        Ok(src) => {
            let (rc, log) = ixsh_rt::run_script(&src, silent != 0, None, std::ptr::null_mut());
            if !out_buf.is_null() && out_cap > 0 {
                let bytes = log.as_bytes();
                let n = bytes.len().min(out_cap - 1);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, n);
                *out_buf.add(n) = 0;
            }
            rc
        }
        Err(_) => -1,
    }
}
"#,
    );
    out
}

pub fn emit_ixsh_win_rs_ix_wrappers() -> &'static str {
    r#"
fn ix_ixsh_exec_str(script: IxStr) -> IxStr {
    let (_, log) = ixsh_rt::run_script(ix_str_as_str(script), true, None, std::ptr::null_mut());
    ix_str_owned(log)
}
fn ix_ixsh_exec_code(script: IxStr) -> i32 {
    let (rc, _) = ixsh_rt::run_script(ix_str_as_str(script), true, None, std::ptr::null_mut());
    rc
}
fn ix_ixsh_exec_file_str(path: IxStr) -> IxStr {
    match std::fs::read_to_string(ix_str_as_str(path)) {
        Ok(src) => {
            let (_, log) = ixsh_rt::run_script(&src, true, None, std::ptr::null_mut());
            ix_str_owned(log)
        }
        Err(_) => ix_str_lit(""),
    }
}
fn ix_ixsh_run_embedded(name: IxStr) -> IxStr {
    if let Some(code) = ixsh_rt::find_embedded(ix_str_as_str(name)) {
        let (_, log) = ixsh_rt::run_script(code, true, None, std::ptr::null_mut());
        ix_str_owned(log)
    } else {
        ix_str_lit("")
    }
}
fn ix_ixsh_install(pkg: IxStr, dest: IxStr) -> i32 {
    let (rc, _) = ixsh_rt::install_pkg(ix_str_as_str(pkg), ix_str_as_str(dest), false, true);
    rc
}
fn ix_ixsh_fetch(url: IxStr, dest: IxStr) -> i32 {
    let (rc, _) = ixsh_rt::fetch_to_file(ix_str_as_str(url), ix_str_as_str(dest));
    rc
}
fn ix_ixsh_websearch(query: IxStr) -> IxStr {
    let (_, out) = ixsh_rt::websearch(ix_str_as_str(query));
    ix_str_owned(out)
}
fn ix_ixsh_last_output() -> IxStr { ix_str_owned(ixsh_rt::last_out()) }
fn ix_ixsh_last_error() -> IxStr { ix_str_owned(ixsh_rt::last_err()) }
"#
}

pub fn emit_ixsh_standalone_win_rs(script_name: &str, script_code: &str, is_lib: bool) -> String {
    let mut out = emit_ixsh_win_rs_runtime(&[(script_name.to_string(), script_code.to_string())]);
    if !is_lib {
        out.push_str(
            r#"
fn main() {
    ixsh_rt::enable_ansi_console();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--shell" || a == "-i") {
        ixsh_rt::repl();
        return;
    }
    if args.len() >= 2 && args[0] == "-c" {
        let silent = args.iter().any(|a| a == "--silent");
        let (rc, _) = ixsh_rt::run_script(&args[1], silent, None, std::ptr::null_mut());
        std::process::exit(rc);
    }
    let silent = args.iter().any(|a| a == "--silent");
    if let Some((_, code)) = ixsh_rt::IXSH_EMBEDDED.first() {
        if !code.trim().is_empty() {
            let (rc, _) = ixsh_rt::run_script(code, silent, None, std::ptr::null_mut());
            std::process::exit(rc);
        }
    }
    ixsh_rt::repl();
}
"#,
        );
    }
    out
}

