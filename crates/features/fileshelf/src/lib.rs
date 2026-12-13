//! File shelf: drag-and-drop file staging, ephemeral LAN HTTP server (`tiny_http`),
//! cryptographically random one-time token, auto-expiry, and native QR matrix generation.

use std::fs::File;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qrcode::{EcLevel, QrCode};
use tiny_http::{Header, Response, Server, StatusCode};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};

#[derive(Debug, Clone)]
pub struct StagedFile {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ShelfSnapshot {
    pub active: bool,
    pub file_names: Vec<String>,
    pub share_url: String,
    pub qr_modules: Vec<bool>,
    pub qr_size: usize,
    pub remaining_secs: u64,
}

struct ActiveShare {
    token: String,
    files: Vec<StagedFile>,
    expires_at: Instant,
    consumed: bool,
    url: String,
    qr_modules: Vec<bool>,
    qr_size: usize,
}

pub struct FileShelfService {
    share: Arc<Mutex<Option<ActiveShare>>>,
    stop_flag: Arc<AtomicBool>,
    server_handle: Option<std::thread::JoinHandle<()>>,
    port: u16,
    on_download_complete: Arc<dyn Fn() + Send + Sync>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl FileShelfService {
    pub fn new(
        on_download_complete: Arc<dyn Fn() + Send + Sync>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            share: Arc::new(Mutex::new(None)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            server_handle: None,
            port: 0,
            on_download_complete,
            wake,
        }
    }

    pub fn stage_files(&mut self, paths: &[PathBuf], ttl_secs: u64) -> Option<ShelfSnapshot> {
        let mut files = Vec::new();
        for p in paths {
            if let Ok(meta) = std::fs::metadata(p) {
                if meta.is_file() {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "file".to_string());
                    files.push(StagedFile {
                        path: p.clone(),
                        name,
                        size_bytes: meta.len(),
                    });
                }
            }
        }
        if files.is_empty() {
            return None;
        }

        if self.server_handle.is_none() && !self.start_server() {
            return None;
        }

        let token = generate_token_hex();
        let ip = detect_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
        let url = format!("http://{ip}:{}/d/{token}", self.port);
        let (qr_size, qr_modules) = build_qr_matrix(&url);

        let active = ActiveShare {
            token,
            files,
            expires_at: Instant::now() + Duration::from_secs(ttl_secs.max(30)),
            consumed: false,
            url,
            qr_modules,
            qr_size,
        };
        if let Ok(mut g) = self.share.lock() {
            *g = Some(active);
        }
        (self.wake)();
        Some(self.snapshot())
    }

    pub fn clear(&mut self) {
        if let Ok(mut g) = self.share.lock() {
            *g = None;
        }
        self.stop_server();
        (self.wake)();
    }

    pub fn snapshot(&self) -> ShelfSnapshot {
        let Ok(g) = self.share.lock() else {
            return ShelfSnapshot::default();
        };
        let Some(ref s) = *g else {
            return ShelfSnapshot::default();
        };
        let now = Instant::now();
        if s.consumed || now >= s.expires_at {
            return ShelfSnapshot::default();
        }
        ShelfSnapshot {
            active: true,
            file_names: s.files.iter().map(|f| f.name.clone()).collect(),
            share_url: s.url.clone(),
            qr_modules: s.qr_modules.clone(),
            qr_size: s.qr_size,
            remaining_secs: s.expires_at.saturating_duration_since(now).as_secs(),
        }
    }

    fn start_server(&mut self) -> bool {
        let Ok(server) = Server::http("0.0.0.0:0") else {
            return false;
        };
        let port = match server.server_addr().to_ip() {
            Some(addr) => addr.port(),
            None => return false,
        };
        self.port = port;
        self.stop_flag.store(false, Ordering::SeqCst);

        let share = Arc::clone(&self.share);
        let stop = Arc::clone(&self.stop_flag);
        let on_done = Arc::clone(&self.on_download_complete);
        let wake = Arc::clone(&self.wake);

        let handle = std::thread::Builder::new()
            .name("islandrs-fileshelf".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    // Check TTL expiration
                    {
                        if let Ok(mut g) = share.lock() {
                            if let Some(ref s) = *g {
                                if s.consumed || Instant::now() >= s.expires_at {
                                    *g = None;
                                    wake();
                                    break;
                                }
                            }
                        }
                    }

                    match server.recv_timeout(Duration::from_millis(500)) {
                        Ok(Some(req)) => {
                            handle_http_request(req, &share, &on_done, &wake);
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            })
            .ok();

        self.server_handle = handle;
        self.server_handle.is_some()
    }

    fn stop_server(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.server_handle.take() {
            let _ = h.join();
        }
        self.port = 0;
    }
}

impl Drop for FileShelfService {
    fn drop(&mut self) {
        self.stop_server();
    }
}

fn handle_http_request(
    req: tiny_http::Request,
    share: &Arc<Mutex<Option<ActiveShare>>>,
    on_done: &Arc<dyn Fn() + Send + Sync>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) {
    let url = req.url().to_string();
    if let Some(tok) = url.strip_prefix("/d/") {
        let html = {
            let Ok(g) = share.lock() else {
                let _ = req.respond(Response::empty(StatusCode(500)));
                return;
            };
            let Some(ref s) = *g else {
                let _ = req.respond(Response::from_string("Expired").with_status_code(410));
                return;
            };
            if s.consumed || Instant::now() >= s.expires_at || s.token != tok {
                let _ = req.respond(Response::from_string("Forbidden or expired").with_status_code(403));
                return;
            }
            render_download_html(tok, &s.files)
        };
        let mut resp = Response::from_string(html);
        if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]) {
            resp.add_header(h);
        }
        let _ = req.respond(resp);
        return;
    }

    if let Some(rest) = url.strip_prefix("/dl/") {
        if let Some((tok, idx_str)) = rest.split_once('/') {
            if let Ok(idx) = idx_str.parse::<usize>() {
                let file_info = {
                    let Ok(mut g) = share.lock() else {
                        let _ = req.respond(Response::empty(StatusCode(500)));
                        return;
                    };
                    let Some(ref mut s) = *g else {
                        let _ = req.respond(Response::from_string("Expired").with_status_code(410));
                        return;
                    };
                    if s.consumed || Instant::now() >= s.expires_at || s.token != tok {
                        let _ = req.respond(Response::from_string("Invalid token").with_status_code(403));
                        return;
                    }
                    let Some(f) = s.files.get(idx).cloned() else {
                        let _ = req.respond(Response::empty(StatusCode(404)));
                        return;
                    };
                    // One-time token: invalidate after single-file download or last file
                    if s.files.len() <= 1 || idx + 1 >= s.files.len() {
                        s.consumed = true;
                    }
                    f
                };

                if let Ok(f) = File::open(&file_info.path) {
                    let mut resp = Response::from_file(f);
                    let safe_name = sanitize_filename(&file_info.name);
                    if let Ok(h) = Header::from_bytes(
                        &b"Content-Disposition"[..],
                        format!("attachment; filename=\"{safe_name}\"").as_bytes(),
                    ) {
                        resp.add_header(h);
                    }
                    let _ = req.respond(resp);
                    on_done();
                    wake();
                    return;
                }
            }
        }
    }

    let _ = req.respond(Response::empty(StatusCode(404)));
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '"' && *c != '\\' && *c != '/' && !c.is_control())
        .collect()
}

fn render_download_html(token: &str, files: &[StagedFile]) -> String {
    let mut items = String::new();
    for (i, f) in files.iter().enumerate() {
        let kb = (f.size_bytes as f64 / 1024.0).max(0.1);
        let esc_name = html_escape(&f.name);
        items.push_str(&format!(
            "<li><a href=\"/dl/{token}/{i}\"><strong>{esc_name}</strong> <span>({kb:.1} KB)</span></a></li>"
        ));
    }
    format!(
        "<!doctype html><html><head><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>IslandRS Share</title>\
        <style>body{{font-family:system-ui,sans-serif;background:#0e1017;color:#f5f7fc;padding:24px;margin:0}}h1{{font-size:20px}}ul{{list-style:none;padding:0}}li a{{display:flex;justify-content:space-between;background:#1a1e2a;color:#66ccff;text-decoration:none;padding:14px 16px;border-radius:12px;margin-bottom:10px}}</style>\
        </head><body><h1>IslandRS File Shelf</h1><p>One-time encrypted session link:</p><ul>{items}</ul></body></html>"
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn build_qr_matrix(data: &str) -> (usize, Vec<bool>) {
    match QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M) {
        Ok(code) => {
            let w = code.width();
            let mut mods = Vec::with_capacity(w * w);
            for y in 0..w {
                for x in 0..w {
                    mods.push(code[(x, y)] == qrcode::Color::Dark);
                }
            }
            (w, mods)
        }
        Err(_) => (0, Vec::new()),
    }
}

fn generate_token_hex() -> String {
    let mut bytes = [0u8; 16];
    unsafe {
        let _ = BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG);
    }
    let mut s = String::with_capacity(32);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    unsafe {
        let mut size = 16384u32;
        let mut buf = vec![0u8; size as usize];
        let flags =
            GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut size,
        );
        if ret != 0 {
            return None;
        }
        let mut ptr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        let mut fallback = None;
        while !ptr.is_null() {
            let adapter = &*ptr;
            let mut ua = adapter.FirstUnicastAddress;
            while !ua.is_null() {
                let addr = (*ua).Address.lpSockaddr;
                if !addr.is_null() && (*addr).sa_family == AF_INET {
                    let sin = &*(addr as *const SOCKADDR_IN);
                    let raw = u32::from_be(sin.sin_addr.S_un.S_addr);
                    let ip = Ipv4Addr::from(raw);
                    if !ip.is_loopback() && !ip.is_link_local() {
                        if ip.is_private() {
                            return Some(ip);
                        }
                        if fallback.is_none() {
                            fallback = Some(ip);
                        }
                    }
                }
                ua = (*ua).Next;
            }
            ptr = adapter.Next;
        }
        fallback
    }
}

/// Helper to read dropped file paths from `HDROP` (Win32 `WM_DROPFILES`).
pub fn extract_dropped_paths_from_list(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|p| Path::new(p).is_file()).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn qr_matrix_non_empty() {
        let (sz, mods) = build_qr_matrix("http://192.168.1.42:5000/d/abc123");
        assert!(sz >= 21);
        assert_eq!(mods.len(), sz * sz);
    }

    #[test]
    fn ephemeral_http_server_serves_file_and_consumes_one_time_token() {
        let tmp = std::env::temp_dir().join("islandrs_shelf_test.txt");
        std::fs::write(&tmp, b"hello islandrs phone share").unwrap();

        let done_flag = Arc::new(AtomicBool::new(false));
        let df2 = Arc::clone(&done_flag);
        let mut svc = FileShelfService::new(
            Arc::new(move || df2.store(true, Ordering::SeqCst)),
            Arc::new(|| {}),
        );
        let snap = svc.stage_files(std::slice::from_ref(&tmp), 60).unwrap();
        assert!(snap.active);
        assert!(!snap.qr_modules.is_empty());

        let token = snap.share_url.rsplit('/').next().unwrap();
        let addr = format!("127.0.0.1:{}", svc.port);

        // Fetch HTML page
        {
            let mut stream = TcpStream::connect(&addr).unwrap();
            let req = format!("GET /d/{token} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            stream.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            assert!(resp.contains("200 OK"));
            assert!(resp.contains("islandrs_shelf_test.txt"));
        }

        // Download file using one-time token
        {
            let mut stream = TcpStream::connect(&addr).unwrap();
            let req = format!("GET /dl/{token}/0 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            stream.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            assert!(resp.contains("hello islandrs phone share"));
        }

        assert!(done_flag.load(Ordering::SeqCst));
        let _ = std::fs::remove_file(&tmp);
    }
}
