use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufWriter, IsTerminal, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_PORT: u16 = 8000;
const DEFAULT_UPLOAD_DIR: &str = "uploads";
const MAX_HEADER_BYTES: usize = 64 * 1024;
const COPY_BUF_BYTES: usize = 64 * 1024;
const SESSION_COOKIE: &str = "ld_session";
const MAX_LOGIN_BODY_BYTES: u64 = 1024;
// Funnel traffic all reaches us from 127.0.0.1, so the limit is global rather than per client.
const MAX_LOGIN_FAILURES: usize = 5;
const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);

struct Auth {
    pin: String,
    sessions: Mutex<HashSet<String>>,
    recent_failures: Mutex<Vec<Instant>>,
}

struct ServerConfig {
    port: u16,
    upload_dir: PathBuf,
    self_exe_name: Option<String>,
    local_ip: Option<String>,
    tailscale_funnel_url: Option<String>,
    auth: Auth,
}

struct FileEntry {
    name: String,
    size: u64,
    modified: u64,
    mime: &'static str,
    is_image: bool,
    is_video: bool,
}

struct ParsedRequest {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body_prefix: Vec<u8>,
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut port = DEFAULT_PORT;
    let mut dir = env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(DEFAULT_UPLOAD_DIR);

    if args.len() > 1 {
        if args[1] == "-h" || args[1] == "--help" {
            print_usage(&args[0]);
            return;
        }
        match args[1].parse::<u16>() {
            Ok(p) if p > 0 => port = p,
            _ => {
                eprintln!("Invalid port '{}'. Using default port {}.", args[1], DEFAULT_PORT);
                print_usage(&args[0]);
                std::process::exit(1);
            }
        }
    }
    if args.len() > 2 {
        dir = PathBuf::from(&args[2]);
    }

    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("Failed to create upload directory '{}': {}", dir.display(), e);
        std::process::exit(1);
    }
    let upload_dir = fs::canonicalize(&dir).unwrap_or(dir);
    let self_exe_name = env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));

    let mut local_ip = detect_local_ip();
    let tailscale_funnel_url = detect_tailscale_funnel_url(port);
    let loopback_addr = format!("127.0.0.1:{}", port);
    let loopback_listener = match TcpListener::bind(&loopback_addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind to {}: {}", loopback_addr, e);
            eprintln!("Try a different port: {} <port>", args.first().map(String::as_str).unwrap_or("./lan-drop"));
            std::process::exit(1);
        }
    };

    let lan_listener = if let Some(ref ip) = local_ip {
        let addr = format!("{}:{}", ip, port);
        match TcpListener::bind(&addr) {
            Ok(l) => Some(l),
            Err(e) => {
                eprintln!("Warning: could not bind to {}: {} (continuing on 127.0.0.1 only)", addr, e);
                local_ip = None;
                None
            }
        }
    } else {
        None
    };

    let pin = match generate_pin() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to generate sign-in PIN: {}", e);
            std::process::exit(1);
        }
    };

    print_banner(
        port,
        &upload_dir,
        local_ip.as_deref(),
        tailscale_funnel_url.as_deref(),
        &pin,
    );

    let config = Arc::new(ServerConfig {
        port,
        upload_dir,
        self_exe_name,
        local_ip,
        tailscale_funnel_url,
        auth: Auth {
            pin,
            sessions: Mutex::new(HashSet::new()),
            recent_failures: Mutex::new(Vec::new()),
        },
    });

    if let Some(lan) = lan_listener {
        let cfg = Arc::clone(&config);
        thread::spawn(move || accept_loop(loopback_listener, cfg));
        accept_loop(lan, config);
    } else {
        accept_loop(loopback_listener, config);
    }
}

fn accept_loop(listener: TcpListener, config: Arc<ServerConfig>) {
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let cfg = Arc::clone(&config);
                thread::spawn(move || {
                    if let Err(e) = handle_connection(stream, &cfg) {
                        if e.kind() != io::ErrorKind::BrokenPipe
                            && e.kind() != io::ErrorKind::ConnectionReset
                            && e.kind() != io::ErrorKind::TimedOut
                        {
                            eprintln!("[{}] Connection error: {}", now_hms(), e);
                        }
                    }
                });
            }
            Err(e) => eprintln!("[{}] Accept error: {}", now_hms(), e),
        }
    }
}

fn print_usage(bin: &str) {
    println!("Usage: {} [port] [upload_dir]", bin);
    println!("Defaults: port={}, upload_dir=./{}", DEFAULT_PORT, DEFAULT_UPLOAD_DIR);
}

fn local_url_for(local_ip: Option<&str>, port: u16) -> String {
    match local_ip {
        Some(ip) => format!("http://{}:{}", ip, port),
        None => format!("http://127.0.0.1:{}", port),
    }
}

fn print_banner(
    port: u16,
    upload_dir: &Path,
    local_ip: Option<&str>,
    tailscale_funnel_url: Option<&str>,
    pin: &str,
) {
    let local_url = local_url_for(local_ip, port);
    println!("=========================================================");
    println!("  LAN Drop (Rust)");
    println!("  Saving to : {}", upload_dir.display());
    println!("=========================================================");
    println!("  Local     : {}", local_url);
    if let Some(ts_url) = tailscale_funnel_url {
        println!("  Tailscale : {} (PUBLIC FUNNEL)", ts_url);
    }
    println!("  PIN       : {}  (new each run; needed to sign in)", pin);
    println!("=========================================================");
    if let Some(qr) = QrCode::encode(&local_url) {
        println!("Scan on your phone (local Wi-Fi) to open {}:\n", local_url);
        print!("{}", qr.render_terminal(io::stdout().is_terminal()));
        println!();
    }
    if let Some(ts_url) = tailscale_funnel_url {
        if let Some(qr) = QrCode::encode(ts_url) {
            println!("Scan on your phone (Tailscale Funnel - Public) to open {}:\n", ts_url);
            print!("{}", qr.render_terminal(io::stdout().is_terminal()));
            println!();
        }
    }
    println!("Open the URL above (or scan the QR code) on your phone, then enter the PIN.");
    println!("Press Ctrl+C to stop.\n");
}

fn detect_default_ip() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let addr = socket.local_addr().ok()?;
    let ip = addr.ip().to_string();
    if ip == "0.0.0.0" || ip.starts_with("127.") {
        None
    } else {
        Some(ip)
    }
}

fn detect_tailscale_funnel_url(port: u16) -> Option<String> {
    let candidates = [
        "tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ];
    for bin in candidates {
        if let Ok(output) = Command::new(bin).args(["funnel", "status", "--json"]).output() {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Some(url) = parse_funnel_status_json(&stdout, port) {
                    return Some(url);
                }
            }
        }
        if let Ok(output) = Command::new(bin).args(["funnel", "status"]).output() {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Some(url) = parse_funnel_status_text(&stdout, port) {
                    return Some(url);
                }
            }
        }
    }
    None
}

fn hostport_to_funnel_url(hostport: &str, mount_path: &str) -> String {
    let trimmed = hostport.trim();
    let base = if let Some(host) = trimmed.strip_suffix(":443") {
        format!("https://{}", host)
    } else {
        format!("https://{}", trimmed)
    };
    let path = mount_path.trim();
    if path.is_empty() || path == "/" {
        base
    } else if path.starts_with('/') {
        format!("{}{}", base, path)
    } else {
        format!("{}/{}", base, path)
    }
}

fn proxy_matches_port(proxy: &str, port: u16) -> bool {
    let rest = if let Some(r) = proxy.strip_prefix("http://") {
        r
    } else if let Some(r) = proxy.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port_str) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p),
        None => return false,
    };
    let matches_local_host = matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]" | "::1" | "0.0.0.0"
    );
    matches_local_host && port_str.parse::<u16>().ok() == Some(port)
}

fn parse_funnel_status_json(json: &str, port: u16) -> Option<String> {
    let root = JsonParser::new(json).parse_value()?;
    let root_obj = match &root {
        JsonVal::Obj(entries) => entries,
        _ => return None,
    };
    let allow_obj = match obj_get(root_obj, "AllowFunnel") {
        Some(JsonVal::Obj(entries)) => entries,
        _ => return None,
    };
    let web_obj = match obj_get(root_obj, "Web") {
        Some(JsonVal::Obj(entries)) => entries,
        _ => return None,
    };

    let mut fallback_match: Option<String> = None;
    for (hostport, enabled_val) in allow_obj {
        if !matches!(enabled_val, JsonVal::Bool(true)) {
            continue;
        }
        let site_obj = match obj_get(web_obj, hostport) {
            Some(JsonVal::Obj(entries)) => entries,
            _ => continue,
        };
        let handlers_obj = match obj_get(site_obj, "Handlers") {
            Some(JsonVal::Obj(entries)) => entries,
            _ => continue,
        };
        for (mount_path, handler_val) in handlers_obj {
            let handler_obj = match handler_val {
                JsonVal::Obj(entries) => entries,
                _ => continue,
            };
            let proxy = match obj_get(handler_obj, "Proxy") {
                Some(JsonVal::Str(s)) => s,
                _ => continue,
            };
            if proxy_matches_port(proxy, port) {
                let url = hostport_to_funnel_url(hostport, mount_path);
                if mount_path == "/" {
                    return Some(url);
                }
                if fallback_match.is_none() {
                    fallback_match = Some(url);
                }
            }
        }
    }
    fallback_match
}

fn parse_funnel_status_text(text: &str, port: u16) -> Option<String> {
    let mut current_base: Option<String> = None;
    let mut fallback_match: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("https://") {
            if trimmed.contains("(Funnel on)") {
                let base = trimmed.split_whitespace().next().unwrap_or("");
                current_base = Some(base.trim_end_matches('/').to_string());
            } else {
                current_base = None;
            }
            continue;
        }
        if let Some(base) = &current_base {
            if let Some((left, right)) = trimmed.split_once(" proxy ") {
                let proxy = right.split_whitespace().next().unwrap_or("");
                if proxy_matches_port(proxy, port) {
                    let mount = left.trim_start_matches('|').trim_start_matches('-').trim();
                    let url = if mount.is_empty() || mount == "/" {
                        base.clone()
                    } else if mount.starts_with('/') {
                        format!("{}{}", base, mount)
                    } else {
                        format!("{}/{}", base, mount)
                    };
                    if mount.is_empty() || mount == "/" {
                        return Some(url);
                    }
                    if fallback_match.is_none() {
                        fallback_match = Some(url);
                    }
                }
            }
        }
    }
    fallback_match
}

enum JsonVal {
    Obj(Vec<(String, JsonVal)>),
    Str(String),
    Bool(bool),
    Other,
}

fn obj_get<'a>(entries: &'a [(String, JsonVal)], key: &str) -> Option<&'a JsonVal> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn consume(&mut self, lit: &[u8]) -> bool {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        let &b = self.bytes.get(self.pos)?;
        match b {
            b'{' => self.parse_object().map(JsonVal::Obj),
            b'[' => self.skip_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.consume(b"true").then_some(JsonVal::Bool(true)),
            b'f' => self.consume(b"false").then_some(JsonVal::Bool(false)),
            b'n' => self.consume(b"null").then_some(JsonVal::Other),
            b'-' | b'0'..=b'9' => self.skip_number(),
            _ => None,
        }
    }

    fn parse_object(&mut self) -> Option<Vec<(String, JsonVal)>> {
        self.pos += 1; // skip '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Some(entries);
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return None;
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Some(entries);
                }
                _ => return None,
            }
        }
    }

    fn skip_array(&mut self) -> Option<JsonVal> {
        self.pos += 1; // skip '['
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Some(JsonVal::Other);
        }
        loop {
            let _ = self.parse_value()?;
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Some(JsonVal::Other);
                }
                _ => return None,
            }
        }
    }

    fn skip_number(&mut self) -> Option<JsonVal> {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Some(JsonVal::Other)
    }

    fn parse_string(&mut self) -> Option<String> {
        self.pos += 1; // skip opening '"'
        let mut out = Vec::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Some(String::from_utf8_lossy(&out).into_owned()),
                b'\\' => {
                    let &esc = self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' | b'\\' | b'/' => out.push(esc),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let hex = self.bytes.get(self.pos..self.pos + 4)?;
                            let hex_str = std::str::from_utf8(hex).ok()?;
                            let code = u32::from_str_radix(hex_str, 16).ok()?;
                            self.pos += 4;
                            if let Some(ch) = char::from_u32(code) {
                                let mut buf = [0u8; 4];
                                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                            }
                        }
                        _ => return None,
                    }
                }
                _ => out.push(b),
            }
        }
        None
    }
}

fn detect_local_ip() -> Option<String> {
    let default_ip = detect_default_ip();

    if let Ok(output) = Command::new("ifconfig").output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(ip) = pick_primary_lan_ip(&text, default_ip.as_deref()) {
                return Some(ip);
            }
        }
    }

    default_ip.filter(|ip| is_private_lan(ip))
}

fn is_ignored_interface(iface: &str) -> bool {
    let lower = iface.to_ascii_lowercase();
    let prefixes = [
        "lo", "utun", "tun", "tap", "ppp", "wg", "awdl", "llw",
        "bridge", "docker", "veth", "vmnet", "vboxnet", "anpi", "ap",
    ];
    prefixes.iter().any(|p| lower.starts_with(p))
}

fn pick_primary_lan_ip(output: &str, default_ip: Option<&str>) -> Option<String> {
    let mut candidates: Vec<(bool, bool, String, String)> = Vec::new();
    let mut current_iface = String::new();
    let mut current_ips: Vec<String> = Vec::new();
    let mut current_active = false;
    let mut is_loopback = false;

    let flush = |iface: &str,
                 ips: &[String],
                 active: bool,
                 loopback: bool,
                 out: &mut Vec<(bool, bool, String, String)>| {
        if iface.is_empty() || loopback || !active || is_ignored_interface(iface) {
            return;
        }
        let is_en = iface.starts_with("en") || iface.starts_with("eth") || iface.starts_with("wlan");
        for ip in ips {
            if is_private_lan(ip) {
                let is_default = default_ip == Some(ip.as_str());
                out.push((is_default, is_en, iface.to_string(), ip.clone()));
            }
        }
    };

    for line in output.lines() {
        if !line.starts_with('\t') && !line.starts_with(' ') && line.contains(':') {
            flush(&current_iface, &current_ips, current_active, is_loopback, &mut candidates);
            current_iface = line.split(':').next().unwrap_or("").trim().to_string();
            current_ips.clear();
            current_active = line.contains("<UP,") || line.contains(",UP,") || line.contains(",UP>");
            is_loopback = line.contains("LOOPBACK") || current_iface.starts_with("lo");
            continue;
        }

        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("inet ") {
            if let Some(ip) = rest.split_whitespace().next() {
                if is_ipv4(ip) {
                    current_ips.push(ip.to_string());
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("status: ") {
            current_active = rest.trim() == "active";
        }
    }

    flush(&current_iface, &current_ips, current_active, is_loopback, &mut candidates);

    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    candidates.into_iter().next().map(|(_, _, _, ip)| ip)
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok())
}

fn is_private_lan(ip: &str) -> bool {
    if ip.starts_with("192.168.") || ip.starts_with("10.") {
        return true;
    }
    if let Some(rest) = ip.strip_prefix("172.") {
        if let Some(second) = rest.split('.').next().and_then(|s| s.parse::<u8>().ok()) {
            return (16..=31).contains(&second);
        }
    }
    false
}

fn handle_connection(mut stream: TcpStream, cfg: &ServerConfig) -> io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));

    let req = match read_request_head(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(()),
        Err(msg) => return send_json(&mut stream, "400 Bad Request", &format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(msg))),
    };

    let signed_in = is_signed_in(&req, cfg);

    // Only the sign-in page and its stylesheet are reachable without a session.
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/login") => return handle_login_page(&mut stream, &req, signed_in),
        ("POST", "/login") => return handle_login(&mut stream, &req, cfg),
        ("GET", "/styles.css") => {
            return send_bytes(&mut stream, "200 OK", "text/css; charset=utf-8", STYLES_CSS.as_bytes(), None)
        }
        ("HEAD", "/styles.css") => {
            return send_head(&mut stream, "200 OK", "text/css; charset=utf-8", STYLES_CSS.len() as u64)
        }
        _ => {}
    }

    if !signed_in {
        let is_page = matches!(req.method.as_str(), "GET" | "HEAD")
            && matches!(req.path.as_str(), "/" | "/index.html");
        return if is_page {
            send_redirect(&mut stream, "/login", None)
        } else {
            send_json(&mut stream, "401 Unauthorized", r#"{"ok":false,"error":"Sign in required"}"#)
        };
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            send_bytes(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.as_bytes(), None)
        }
        ("HEAD", "/") | ("HEAD", "/index.html") => {
            send_head(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.len() as u64)
        }
        ("POST", "/logout") => handle_logout(&mut stream, &req, cfg),
        ("GET", "/app.js") => {
            send_bytes(&mut stream, "200 OK", "text/javascript; charset=utf-8", APP_JS.as_bytes(), None)
        }
        ("HEAD", "/app.js") => {
            send_head(&mut stream, "200 OK", "text/javascript; charset=utf-8", APP_JS.len() as u64)
        }
        ("GET", "/api/info") => handle_api_info(&mut stream, cfg),
        ("GET", "/api/qr") => handle_qr(&mut stream, &req, cfg),
        ("GET", "/api/files") => handle_list_files(&mut stream, cfg),
        ("POST", "/upload") => handle_upload(&mut stream, &req, cfg),
        ("GET", path) if path.starts_with("/files/") => {
            let raw_name = &path["/files/".len()..];
            let force_download = parse_query_param(&req.query, "download")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            handle_serve_file(&mut stream, raw_name, force_download, cfg)
        }
        ("DELETE", path) if path.starts_with("/api/files/") => {
            let raw_name = &path["/api/files/".len()..];
            handle_delete_file(&mut stream, raw_name, cfg)
        }
        _ => send_json(
            &mut stream,
            "404 Not Found",
            r#"{"ok":false,"error":"Not found"}"#,
        ),
    }
}

fn read_request_head(stream: &mut TcpStream) -> Result<Option<ParsedRequest>, &'static str> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];

    let header_end = loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                } else {
                    return Err("Unexpected end of request headers");
                }
            }
            Ok(n) => n,
            Err(_) => return Ok(None),
        };
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_double_crlf(&buf) {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err("Request headers too large");
        }
    };

    let head_bytes = &buf[..header_end];
    let body_prefix = buf[header_end + 4..].to_vec();
    let head_str = std::str::from_utf8(head_bytes).map_err(|_| "Invalid UTF-8 in headers")?;
    let mut lines = head_str.split("\r\n");

    let request_line = lines.next().ok_or("Missing request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("Missing method")?.to_string();
    let target = parts.next().ok_or("Missing target")?;
    let _version = parts.next().unwrap_or("HTTP/1.1");

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }

    Ok(Some(ParsedRequest {
        method,
        path,
        query,
        headers,
        body_prefix,
    }))
}

fn find_double_crlf(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n")
}

fn get_header<'a>(req: &'a ParsedRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf)
}

fn generate_pin() -> io::Result<String> {
    // Rejection sampling keeps every 8-digit PIN equally likely.
    const LIMIT: u32 = u32::MAX - (u32::MAX % 100_000_000);
    loop {
        let b = random_bytes(4)?;
        let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if v < LIMIT {
            return Ok(format!("{:08}", v % 100_000_000));
        }
    }
}

fn generate_session_token() -> io::Result<String> {
    Ok(random_bytes(32)?.iter().map(|b| format!("{:02x}", b)).collect())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn session_token(req: &ParsedRequest) -> Option<&str> {
    get_header(req, "cookie")?
        .split(';')
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == SESSION_COOKIE)
        .map(|(_, v)| v)
}

fn is_signed_in(req: &ParsedRequest, cfg: &ServerConfig) -> bool {
    match session_token(req) {
        Some(token) => cfg
            .auth
            .sessions
            .lock()
            .map(|s| s.contains(token))
            .unwrap_or(false),
        None => false,
    }
}

fn handle_login_page(stream: &mut TcpStream, req: &ParsedRequest, signed_in: bool) -> io::Result<()> {
    if signed_in {
        return send_redirect(stream, "/", None);
    }
    let message = match parse_query_param(&req.query, "e").as_deref() {
        Some("wrong") => "Wrong PIN. Check the terminal on your Mac.",
        Some("locked") => "Too many wrong attempts. Wait a minute and try again.",
        Some("bad") => "Could not read the sign-in form. Try again.",
        _ => "",
    };
    let page = LOGIN_HTML.replace("<!--ERROR-->", message);
    send_bytes(stream, "200 OK", "text/html; charset=utf-8", page.as_bytes(), Some("no-store"))
}

fn handle_login(stream: &mut TcpStream, req: &ParsedRequest, cfg: &ServerConfig) -> io::Result<()> {
    let body = match read_small_body(stream, req, MAX_LOGIN_BODY_BYTES) {
        Ok(b) => b,
        Err(_) => return send_redirect(stream, "/login?e=bad", None),
    };

    {
        let mut failures = cfg.auth.recent_failures.lock().unwrap_or_else(|e| e.into_inner());
        failures.retain(|t| t.elapsed() < LOGIN_FAILURE_WINDOW);
        if failures.len() >= MAX_LOGIN_FAILURES {
            return send_redirect(stream, "/login?e=locked", None);
        }
    }

    let submitted = parse_query_param(&body, "pin").unwrap_or_default();
    if !constant_time_eq(submitted.trim().as_bytes(), cfg.auth.pin.as_bytes()) {
        cfg.auth
            .recent_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Instant::now());
        eprintln!("[{}] Failed sign-in attempt", now_hms());
        return send_redirect(stream, "/login?e=wrong", None);
    }

    let token = match generate_session_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[{}] Could not create session: {}", now_hms(), e);
            return send_json(
                stream,
                "500 Internal Server Error",
                r#"{"ok":false,"error":"Could not create session"}"#,
            );
        }
    };
    cfg.auth
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(token.clone());
    println!("[{}] Device signed in", now_hms());
    let cookie = format!("{}={}; Path=/; HttpOnly; SameSite=Lax", SESSION_COOKIE, token);
    send_redirect(stream, "/", Some(&cookie))
}

fn handle_logout(stream: &mut TcpStream, req: &ParsedRequest, cfg: &ServerConfig) -> io::Result<()> {
    if let Some(token) = session_token(req) {
        cfg.auth
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", SESSION_COOKIE);
    send_redirect(stream, "/login", Some(&cookie))
}

fn read_small_body(stream: &mut TcpStream, req: &ParsedRequest, max: u64) -> Result<String, ()> {
    let len: u64 = get_header(req, "content-length")
        .and_then(|v| v.parse().ok())
        .ok_or(())?;
    if len > max {
        return Err(());
    }
    let len = len as usize;
    let mut body = req.body_prefix.clone();
    body.truncate(len);
    let mut chunk = [0u8; 1024];
    while body.len() < len {
        let want = (len - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) | Err(_) => return Err(()),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8(body).map_err(|_| ())
}

fn handle_api_info(stream: &mut TcpStream, cfg: &ServerConfig) -> io::Result<()> {
    let folder_name = cfg
        .upload_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| cfg.upload_dir.display().to_string());

    let local_url = local_url_for(cfg.local_ip.as_deref(), cfg.port);

    let tailscale_json = match &cfg.tailscale_funnel_url {
        Some(url) => format!("\"{}\"", json_escape(url)),
        None => "null".to_string(),
    };

    let body = format!(
        r#"{{"port":{},"folder":"{}","local_url":"{}","tailscale_url":{}}}"#,
        cfg.port,
        json_escape(&folder_name),
        json_escape(&local_url),
        tailscale_json
    );
    send_json(stream, "200 OK", &body)
}

fn handle_qr(stream: &mut TcpStream, req: &ParsedRequest, cfg: &ServerConfig) -> io::Result<()> {
    let want_tailscale = parse_query_param(&req.query, "tailscale")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let url = if want_tailscale {
        match &cfg.tailscale_funnel_url {
            Some(u) => u.clone(),
            None => {
                return send_json(
                    stream,
                    "404 Not Found",
                    r#"{"ok":false,"error":"Tailscale Funnel not available"}"#,
                )
            }
        }
    } else {
        local_url_for(cfg.local_ip.as_deref(), cfg.port)
    };

    match QrCode::encode(&url) {
        Some(qr) => {
            let svg = qr.render_svg();
            send_bytes(
                stream,
                "200 OK",
                "image/svg+xml; charset=utf-8",
                svg.as_bytes(),
                Some("no-store"),
            )
        }
        None => send_json(
            stream,
            "500 Internal Server Error",
            r#"{"ok":false,"error":"URL too long for QR code"}"#,
        ),
    }
}

fn handle_list_files(stream: &mut TcpStream, cfg: &ServerConfig) -> io::Result<()> {
    let mut entries = collect_files(cfg);
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));

    let mut json = String::from("[");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            r#"{{"name":"{}","size":{},"modified":{},"mime":"{}","is_image":{},"is_video":{}}}"#,
            json_escape(&e.name),
            e.size,
            e.modified,
            e.mime,
            e.is_image,
            e.is_video
        ));
    }
    json.push(']');

    send_json(stream, "200 OK", &json)
}

fn collect_files(cfg: &ServerConfig) -> Vec<FileEntry> {
    let mut list = Vec::new();
    let rd = match fs::read_dir(&cfg.upload_dir) {
        Ok(r) => r,
        Err(_) => return list,
    };

    for item in rd.flatten() {
        let path = item.path();
        let meta = match fs::metadata(&path) {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let name = item.file_name().to_string_lossy().into_owned();
        if should_hide_file(&name, cfg) {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mime = guess_mime(&name);
        let is_image = mime.starts_with("image/");
        let is_video = mime.starts_with("video/");
        list.push(FileEntry {
            name,
            size: meta.len(),
            modified,
            mime,
            is_image,
            is_video,
        });
    }

    list
}

fn should_hide_file(name: &str, cfg: &ServerConfig) -> bool {
    if name.starts_with('.') || name == "lan_drop.rs" {
        return true;
    }
    if let Some(exe) = &cfg.self_exe_name {
        if name == exe {
            return true;
        }
    }
    false
}

fn handle_upload(stream: &mut TcpStream, req: &ParsedRequest, cfg: &ServerConfig) -> io::Result<()> {
    let content_length: u64 = match get_header(req, "content-length") {
        Some(v) => match v.parse::<u64>() {
            Ok(len) => len,
            Err(_) => {
                return send_json(
                    stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"Invalid Content-Length"}"#,
                )
            }
        },
        None => {
            return send_json(
                stream,
                "411 Length Required",
                r#"{"ok":false,"error":"Content-Length header required"}"#,
            )
        }
    };

    let raw_name = match parse_query_param(&req.query, "name").filter(|n| !n.trim().is_empty()) {
        Some(n) => n,
        None => {
            return send_json(
                stream,
                "400 Bad Request",
                r#"{"ok":false,"error":"Missing file name"}"#,
            )
        }
    };

    if let Some(expect) = get_header(req, "expect") {
        if expect.eq_ignore_ascii_case("100-continue") {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            stream.flush()?;
        }
    }

    let sanitized = sanitize_filename(&raw_name);
    let safe_base = if should_hide_file(&sanitized, cfg) {
        format!("uploaded_{}", sanitized.trim_start_matches('.'))
    } else {
        sanitized
    };

    let (saved_name, dest_path) = unique_destination(&cfg.upload_dir, &safe_base);

    let file = match File::create(&dest_path) {
        Ok(f) => f,
        Err(e) => {
            return send_json(
                stream,
                "500 Internal Server Error",
                &format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&e.to_string())),
            )
        }
    };

    let write_res = (|| -> io::Result<u64> {
        let mut writer = BufWriter::with_capacity(COPY_BUF_BYTES, file);
        let mut remaining = content_length;

        if !req.body_prefix.is_empty() && remaining > 0 {
            let take = (req.body_prefix.len() as u64).min(remaining) as usize;
            writer.write_all(&req.body_prefix[..take])?;
            remaining -= take as u64;
        }

        let mut buf = vec![0u8; COPY_BUF_BYTES];
        while remaining > 0 {
            let to_read = (buf.len() as u64).min(remaining) as usize;
            let n = stream.read(&mut buf[..to_read])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Client disconnected before upload completed",
                ));
            }
            writer.write_all(&buf[..n])?;
            remaining -= n as u64;
        }
        writer.flush()?;
        Ok(content_length)
    })();

    let written = match write_res {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&dest_path);
            eprintln!("[{}] Upload failed for '{}': {}", now_hms(), saved_name, e);
            return send_json(
                stream,
                "400 Bad Request",
                &format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&e.to_string())),
            );
        }
    };

    let modified = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mime = guess_mime(&saved_name);
    let is_image = mime.starts_with("image/");
    let is_video = mime.starts_with("video/");

    println!(
        "[{}] Uploaded: {} ({})",
        now_hms(),
        saved_name,
        format_bytes(written)
    );

    let body = format!(
        r#"{{"ok":true,"name":"{}","size":{},"modified":{},"mime":"{}","is_image":{},"is_video":{}}}"#,
        json_escape(&saved_name),
        written,
        modified,
        mime,
        is_image,
        is_video
    );
    send_json(stream, "200 OK", &body)
}

fn handle_serve_file(
    stream: &mut TcpStream,
    raw_name: &str,
    force_download: bool,
    cfg: &ServerConfig,
) -> io::Result<()> {
    let decoded = percent_decode(raw_name);
    let name = sanitize_filename(&decoded);
    if name != decoded || should_hide_file(&name, cfg) {
        return send_json(stream, "404 Not Found", r#"{"ok":false,"error":"File not found"}"#);
    }

    let path = cfg.upload_dir.join(&name);
    let meta = match fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        _ => return send_json(stream, "404 Not Found", r#"{"ok":false,"error":"File not found"}"#),
    };
    let mut file = match File::open(&path) {
        Ok(f) => f,
        Err(_) => {
            return send_json(stream, "404 Not Found", r#"{"ok":false,"error":"File not found"}"#)
        }
    };

    let mime = guess_mime(&name);
    let disposition = if force_download {
        format!(
            "attachment; filename=\"{}\"",
            name.replace('"', "_").replace('\\', "_")
        )
    } else {
        "inline".to_string()
    };

    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nContent-Disposition: {}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: private, max-age=3600\r\nConnection: close\r\n\r\n",
        mime,
        meta.len(),
        disposition
    );
    stream.write_all(header.as_bytes())?;

    let mut buf = vec![0u8; COPY_BUF_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
    }
    stream.flush()
}

fn handle_delete_file(stream: &mut TcpStream, raw_name: &str, cfg: &ServerConfig) -> io::Result<()> {
    let decoded = percent_decode(raw_name);
    let name = sanitize_filename(&decoded);
    if name != decoded || should_hide_file(&name, cfg) {
        return send_json(stream, "404 Not Found", r#"{"ok":false,"error":"File not found"}"#);
    }

    let path = cfg.upload_dir.join(&name);
    match fs::metadata(&path) {
        Ok(m) if m.is_file() => {}
        _ => return send_json(stream, "404 Not Found", r#"{"ok":false,"error":"File not found"}"#),
    }

    match fs::remove_file(&path) {
        Ok(_) => {
            println!("[{}] Deleted : {}", now_hms(), name);
            send_json(stream, "200 OK", r#"{"ok":true}"#)
        }
        Err(e) => send_json(
            stream,
            "500 Internal Server Error",
            &format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&e.to_string())),
        ),
    }
}

fn send_json(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    send_bytes(
        stream,
        status,
        "application/json; charset=utf-8",
        body.as_bytes(),
        Some("no-store"),
    )
}

fn send_bytes(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    cache_control: Option<&str>,
) -> io::Result<()> {
    let cache = cache_control.unwrap_or("no-cache");
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: {}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len(),
        cache
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn send_redirect(stream: &mut TcpStream, location: &str, set_cookie: Option<&str>) -> io::Result<()> {
    let cookie_line = set_cookie
        .map(|c| format!("Set-Cookie: {}\r\n", c))
        .unwrap_or_default();
    let header = format!(
        "HTTP/1.1 303 See Other\r\nLocation: {}\r\n{}Content-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        location, cookie_line
    );
    stream.write_all(header.as_bytes())?;
    stream.flush()
}

fn send_head(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    content_length: u64,
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        status, content_type, content_length
    );
    stream.write_all(header.as_bytes())?;
    stream.flush()
}

fn parse_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(k) == key {
            return Some(percent_decode(&v.replace('+', " ")));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h1 << 4) | h2);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or("")
        .trim();

    let mut clean: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != '\0')
        .collect();

    clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() || clean == "." || clean == ".." {
        "upload.bin".to_string()
    } else {
        clean
    }
}

fn unique_destination(dir: &Path, filename: &str) -> (String, PathBuf) {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return (filename.to_string(), candidate);
    }

    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (filename, None),
    };

    for idx in 1..10_000 {
        let next_name = match ext {
            Some(e) => format!("{} ({}).{}", stem, idx, e),
            None => format!("{} ({})", stem, idx),
        };
        let next_path = dir.join(&next_name);
        if !next_path.exists() {
            return (next_name, next_path);
        }
    }

    let fallback = format!(
        "{}_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        filename
    );
    (fallback.clone(), dir.join(fallback))
}

fn guess_mime(filename: &str) -> &'static str {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "heic" | "heif" => "image/heic",
        "tif" | "tiff" => "image/tiff",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" | "csv" => "text/plain; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut idx = 0;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} {}", bytes, UNITS[idx])
    } else {
        format!("{:.1} {}", value, UNITS[idx])
    }
}

fn now_hms() -> String {
    // Simple local-ish HH:MM:SS via UTC seconds if `date` isn't invoked.
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{:02}:{:02}:{:02} UTC", h, m, s)
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency QR Code generator (Model 2, Byte mode, EC Level M,
// Versions 1–6; supports payloads up to 106 bytes).
// ---------------------------------------------------------------------------

struct QrVersionSpec {
    version: usize,
    max_bytes: usize,
    data_per_block: usize,
    ec_per_block: usize,
    num_blocks: usize,
    align_pos: &'static [usize],
}

const QR_SPECS_M: [QrVersionSpec; 6] = [
    QrVersionSpec { version: 1, max_bytes: 14,  data_per_block: 16, ec_per_block: 10, num_blocks: 1, align_pos: &[] },
    QrVersionSpec { version: 2, max_bytes: 26,  data_per_block: 28, ec_per_block: 16, num_blocks: 1, align_pos: &[6, 18] },
    QrVersionSpec { version: 3, max_bytes: 42,  data_per_block: 44, ec_per_block: 26, num_blocks: 1, align_pos: &[6, 22] },
    QrVersionSpec { version: 4, max_bytes: 62,  data_per_block: 32, ec_per_block: 18, num_blocks: 2, align_pos: &[6, 26] },
    QrVersionSpec { version: 5, max_bytes: 84,  data_per_block: 43, ec_per_block: 24, num_blocks: 2, align_pos: &[6, 30] },
    QrVersionSpec { version: 6, max_bytes: 106, data_per_block: 27, ec_per_block: 16, num_blocks: 4, align_pos: &[6, 34] },
];

struct QrCode {
    size: usize,
    modules: Vec<bool>, // row-major: true = dark
}

impl QrCode {
    fn encode(text: &str) -> Option<Self> {
        let payload = text.as_bytes();
        let spec = QR_SPECS_M.iter().find(|s| payload.len() <= s.max_bytes)?;
        let size = 17 + 4 * spec.version;
        let total_data = spec.data_per_block * spec.num_blocks;

        // 1. Build bit stream: Byte mode (0100) + 8-bit length + bytes + terminator + pad.
        let mut bits: Vec<bool> = Vec::with_capacity(total_data * 8);
        push_bits(&mut bits, 0b0100, 4);
        push_bits(&mut bits, payload.len() as u32, 8);
        for &b in payload {
            push_bits(&mut bits, b as u32, 8);
        }
        let max_bits = total_data * 8;
        let term = (max_bits - bits.len()).min(4);
        push_bits(&mut bits, 0, term);
        while bits.len() % 8 != 0 {
            bits.push(false);
        }

        let mut data = Vec::with_capacity(total_data);
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for &bit in chunk {
                byte = (byte << 1) | (bit as u8);
            }
            data.push(byte);
        }
        let pads = [0xECu8, 0x11u8];
        let mut p = 0;
        while data.len() < total_data {
            data.push(pads[p % 2]);
            p += 1;
        }

        // 2. Split into blocks, compute Reed-Solomon EC, and interleave.
        let mut data_blocks = Vec::with_capacity(spec.num_blocks);
        let mut ec_blocks = Vec::with_capacity(spec.num_blocks);
        let gen = rs_generator(spec.ec_per_block);
        for b in 0..spec.num_blocks {
            let start = b * spec.data_per_block;
            let block = &data[start..start + spec.data_per_block];
            data_blocks.push(block);
            ec_blocks.push(rs_remainder(block, &gen));
        }

        let mut codewords = Vec::with_capacity((spec.data_per_block + spec.ec_per_block) * spec.num_blocks);
        for i in 0..spec.data_per_block {
            for block in &data_blocks {
                codewords.push(block[i]);
            }
        }
        for i in 0..spec.ec_per_block {
            for ec in &ec_blocks {
                codewords.push(ec[i]);
            }
        }

        // 3. Place function patterns and track which modules are reserved.
        let mut base = vec![false; size * size];
        let mut is_func = vec![false; size * size];
        place_finder(&mut base, &mut is_func, size, 0, 0);
        place_finder(&mut base, &mut is_func, size, size - 7, 0);
        place_finder(&mut base, &mut is_func, size, 0, size - 7);

        // Separators around the three finder patterns.
        for i in 0..8 {
            set_func(&mut base, &mut is_func, size, 7, i, false);
            set_func(&mut base, &mut is_func, size, i, 7, false);
            set_func(&mut base, &mut is_func, size, 7, size - 1 - i, false);
            set_func(&mut base, &mut is_func, size, i, size - 8, false);
            set_func(&mut base, &mut is_func, size, size - 8, i, false);
            set_func(&mut base, &mut is_func, size, size - 1 - i, 7, false);
        }

        // Timing patterns.
        for i in 8..size - 8 {
            let dark = i % 2 == 0;
            set_func(&mut base, &mut is_func, size, 6, i, dark);
            set_func(&mut base, &mut is_func, size, i, 6, dark);
        }

        // Alignment patterns (skip corners overlapping finder patterns).
        for &r in spec.align_pos {
            for &c in spec.align_pos {
                let near_tl = r <= 8 && c <= 8;
                let near_tr = r <= 8 && c >= size - 9;
                let near_bl = r >= size - 9 && c <= 8;
                if near_tl || near_tr || near_bl {
                    continue;
                }
                for dr in -2isize..=2 {
                    for dc in -2isize..=2 {
                        let dist = dr.abs().max(dc.abs());
                        let dark = dist == 2 || dist == 0;
                        set_func(
                            &mut base,
                            &mut is_func,
                            size,
                            (r as isize + dr) as usize,
                            (c as isize + dc) as usize,
                            dark,
                        );
                    }
                }
            }
        }

        // Reserve format information cells + always-dark module.
        for i in 0..=8 {
            if i != 6 {
                is_func[8 * size + i] = true;
                is_func[i * size + 8] = true;
            }
        }
        for i in 0..7 {
            is_func[(size - 1 - i) * size + 8] = true;
        }
        for i in 0..8 {
            is_func[8 * size + (size - 8 + i)] = true;
        }
        set_func(&mut base, &mut is_func, size, size - 8, 8, true);

        // 4. Zig-zag data bit placement.
        let mut bit_idx = 0usize;
        let total_bits = codewords.len() * 8;
        let mut col = size as isize - 1;
        let mut upward = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..size {
                let row = if upward { size - 1 - step } else { step };
                for dc in 0..2 {
                    let c = (col - dc) as usize;
                    let idx = row * size + c;
                    if !is_func[idx] && bit_idx < total_bits {
                        let byte = codewords[bit_idx / 8];
                        let shift = 7 - (bit_idx % 8);
                        base[idx] = ((byte >> shift) & 1) != 0;
                        bit_idx += 1;
                    }
                }
            }
            col -= 2;
            upward = !upward;
        }

        // 5. Try all 8 mask patterns and keep the lowest penalty.
        let mut best_modules = Vec::new();
        let mut best_penalty = u32::MAX;
        for mask in 0..8u8 {
            let mut m = base.clone();
            for r in 0..size {
                for c in 0..size {
                    let idx = r * size + c;
                    if !is_func[idx] && mask_bit(mask, r, c) {
                        m[idx] = !m[idx];
                    }
                }
            }
            apply_format_bits(&mut m, size, mask);
            let penalty = qr_penalty(&m, size);
            if penalty < best_penalty {
                best_penalty = penalty;
                best_modules = m;
            }
        }

        Some(QrCode {
            size,
            modules: best_modules,
        })
    }

    fn is_dark(&self, r: isize, c: isize) -> bool {
        if r < 0 || c < 0 || r >= self.size as isize || c >= self.size as isize {
            return false;
        }
        self.modules[r as usize * self.size + c as usize]
    }

    fn render_terminal(&self, use_ansi: bool) -> String {
        let q: isize = 2; // compact quiet zone (with bright white background)
        let q_ansi: isize = 3;
        let pad = if use_ansi { q_ansi } else { q };
        let total = self.size as isize + 2 * pad;
        let mut out = String::new();

        let mut r = -pad;
        while r < self.size as isize + pad {
            if use_ansi {
                out.push_str("\x1b[30;107m");
            }
            for c in -pad..self.size as isize + pad {
                let top = self.is_dark(r, c);
                let bot = if r + 1 < total - pad {
                    self.is_dark(r + 1, c)
                } else {
                    false
                };
                if use_ansi {
                    // Black foreground on bright-white background: dark module = ink.
                    let ch = match (top, bot) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => ' ',
                    };
                    out.push(ch);
                } else {
                    // Plain Unicode fallback for dark terminals without ANSI.
                    let ch = match (top, bot) {
                        (true, true) => ' ',
                        (true, false) => '▄',
                        (false, true) => '▀',
                        (false, false) => '█',
                    };
                    out.push(ch);
                }
            }
            if use_ansi {
                out.push_str("\x1b[0m");
            }
            out.push('\n');
            r += 2;
        }
        out
    }

    fn render_svg(&self) -> String {
        let q = 4usize;
        let dim = self.size + 2 * q;
        let mut path = String::with_capacity(self.size * self.size * 4);
        for r in 0..self.size {
            for c in 0..self.size {
                if self.modules[r * self.size + c] {
                    path.push_str(&format!("M{},{}h1v1h-1z", c + q, r + q));
                }
            }
        }
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {0} {0}" shape-rendering="crispEdges"><rect width="{0}" height="{0}" fill="#ffffff"/><path d="{1}" fill="#111111"/></svg>"##,
            dim, path
        )
    }
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    res
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &coef) in poly.iter().enumerate() {
            next[i] ^= coef;
            next[i + 1] ^= gf_mul(coef, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let ec_len = gen.len() - 1;
    let mut rem = vec![0u8; ec_len];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        if factor != 0 {
            for i in 0..ec_len {
                rem[i] ^= gf_mul(gen[i + 1], factor);
            }
        }
    }
    rem
}

fn set_func(base: &mut [bool], is_func: &mut [bool], size: usize, r: usize, c: usize, dark: bool) {
    let idx = r * size + c;
    base[idx] = dark;
    is_func[idx] = true;
}

fn place_finder(base: &mut [bool], is_func: &mut [bool], size: usize, top: usize, left: usize) {
    for r in 0..7 {
        for c in 0..7 {
            let border = r == 0 || r == 6 || c == 0 || c == 6;
            let inner = (2..=4).contains(&r) && (2..=4).contains(&c);
            set_func(base, is_func, size, top + r, left + c, border || inner);
        }
    }
}

fn mask_bit(mask: u8, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c) % 2 == 0,
        1 => r % 2 == 0,
        2 => c % 3 == 0,
        3 => (r + c) % 3 == 0,
        4 => ((r / 2) + (c / 3)) % 2 == 0,
        5 => ((r * c) % 2) + ((r * c) % 3) == 0,
        6 => (((r * c) % 2) + ((r * c) % 3)) % 2 == 0,
        7 => (((r + c) % 2) + ((r * c) % 3)) % 2 == 0,
        _ => false,
    }
}

fn apply_format_bits(modules: &mut [bool], size: usize, mask: u8) {
    // EC Level M = 00 (2 bits), followed by 3-bit mask ID.
    let data = (mask & 0b111) as u32;
    let mut rem = data << 10;
    for i in (0..5).rev() {
        if (rem >> (i + 10)) & 1 != 0 {
            rem ^= 0x537 << i;
        }
    }
    let fmt = ((data << 10) | rem) ^ 0x5412;
    let bit = |pos: usize| -> bool { ((fmt >> pos) & 1) != 0 };

    // Copy 1: around top-left finder pattern.
    for i in 0..6 {
        modules[8 * size + i] = bit(14 - i);
    }
    modules[8 * size + 7] = bit(8);
    modules[8 * size + 8] = bit(7);
    modules[7 * size + 8] = bit(6);
    for i in 0..6 {
        modules[(5 - i) * size + 8] = bit(5 - i);
    }

    // Copy 2: bottom-left column and top-right row.
    for i in 0..7 {
        modules[(size - 1 - i) * size + 8] = bit(14 - i);
    }
    for i in 0..8 {
        modules[8 * size + (size - 8 + i)] = bit(7 - i);
    }
}

fn qr_penalty(m: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;

    // Rule 1: runs of 5+ identical modules in rows and columns.
    for r in 0..size {
        let mut run = 1u32;
        for c in 1..size {
            if m[r * size + c] == m[r * size + c - 1] {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for c in 0..size {
        let mut run = 1u32;
        for r in 1..size {
            if m[r * size + c] == m[(r - 1) * size + c] {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }

    // Rule 2: 2x2 blocks of identical modules.
    for r in 0..size - 1 {
        for c in 0..size - 1 {
            let v = m[r * size + c];
            if v == m[r * size + c + 1]
                && v == m[(r + 1) * size + c]
                && v == m[(r + 1) * size + c + 1]
            {
                penalty += 3;
            }
        }
    }

    // Rule 3: finder-like patterns in rows and columns.
    let pat_a = [true, false, true, true, true, false, true, false, false, false, false];
    let pat_b = [false, false, false, false, true, false, true, true, true, false, true];
    if size >= 11 {
        for r in 0..size {
            for c in 0..=size - 11 {
                let mut ma = true;
                let mut mb = true;
                for k in 0..11 {
                    let v = m[r * size + c + k];
                    ma &= v == pat_a[k];
                    mb &= v == pat_b[k];
                }
                if ma || mb {
                    penalty += 40;
                }
            }
        }
        for c in 0..size {
            for r in 0..=size - 11 {
                let mut ma = true;
                let mut mb = true;
                for k in 0..11 {
                    let v = m[(r + k) * size + c];
                    ma &= v == pat_a[k];
                    mb &= v == pat_b[k];
                }
                if ma || mb {
                    penalty += 40;
                }
            }
        }
    }

    // Rule 4: dark module balance.
    let dark = m.iter().filter(|&&b| b).count() as f64;
    let pct = (dark * 100.0) / (size * size) as f64;
    let k = ((pct - 50.0).abs() / 5.0).floor() as u32;
    penalty += k * 10;

    penalty
}

const INDEX_HTML: &str = include_str!("static/index.html");
const STYLES_CSS: &str = include_str!("static/styles.css");
const APP_JS: &str = include_str!("static/app.js");
const LOGIN_HTML: &str = include_str!("static/login.html");
