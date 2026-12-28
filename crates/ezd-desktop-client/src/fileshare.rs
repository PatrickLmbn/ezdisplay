//! Bidirectional LAN file transfer between this PC and the host PC.
//!
//! Provides two complementary paths:
//! 1. **Built-in LAN File Share server** (`http://<local-ip>:27184`): zero-config dark web page
//!    that stays running while the virtual display is open, letting the host PC upload files to
//!    or download files from this PC's share folder (`~/Downloads/ezdisplay-share`) over the
//!    direct Ethernet cable using constant memory (streaming I/O).
//! 2. **Direct SFTP / `rsync` helpers** (Main PC -> Host PC): one-click native file manager
//!    (`sftp://user@host/`) and drag-and-drop file push with bandwidth limiting so video stays
//!    stutter-free.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Default port for the built-in LAN File Share HTTP server (one above `ezdisplay`'s 27183).
pub const SHARE_PORT: u16 = 27184;

/// Default directory on this PC where shared/received files live.
pub fn default_share_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ezdisplay-share")
}

/// Extracts the bare host/IP from a `host:port` string (handling bracketed IPv6).
pub fn host_only(addr: &str) -> &str {
    let trimmed = addr.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return host;
    }
    match trimmed.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => trimmed,
    }
}

/// Opens `sftp://<user>@<host>/` in the OS file manager (Linux `xdg-open`).
pub fn open_sftp_browser(host_addr: &str, ssh_user: &str) -> Result<String, String> {
    let host = host_only(host_addr);
    if host.is_empty() {
        return Err("Enter a host address first.".into());
    }
    let user = ssh_user.trim();
    let url = if user.is_empty() {
        format!("sftp://{host}/")
    } else {
        format!("sftp://{user}@{host}/home/{user}")
    };
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("failed to launch file manager for {url}: {e}"))?;
        Ok(format!("Opened {url} in file manager."))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(format!(
            "Open {url} in your SFTP client, or use the built-in LAN File Share below."
        ))
    }
}

/// Opens the local share folder in the OS file manager.
pub fn open_local_folder(dir: &Path) -> Result<String, String> {
    fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    #[cfg(target_os = "linux")]
    let bin = "xdg-open";
    #[cfg(target_os = "windows")]
    let bin = "explorer";
    #[cfg(target_os = "macos")]
    let bin = "open";
    std::process::Command::new(bin)
        .arg(dir)
        .spawn()
        .map_err(|e| format!("opening {}: {e}", dir.display()))?;
    Ok(format!("Opened {}.", dir.display()))
}

/// Pushes local files/folders to `<user>@<host>:~/Downloads/` using `rsync` (falling back to
/// `scp`), rate-limited to 80 MB/s so the virtual display stream never stutters.
pub fn push_files_ssh(
    paths: &[PathBuf],
    host_addr: &str,
    ssh_user: &str,
) -> Result<String, String> {
    if paths.is_empty() {
        return Err("No files selected.".into());
    }
    let host = host_only(host_addr);
    if host.is_empty() {
        return Err("Enter a host address first.".into());
    }
    let user = ssh_user.trim();
    let dest = if user.is_empty() {
        format!("{host}:~/Downloads/")
    } else {
        format!("{user}@{host}:~/Downloads/")
    };

    let mut rsync = std::process::Command::new("rsync");
    rsync
        .args([
            "-a",
            "--bwlimit=80000",
            "-e",
            "ssh -o BatchMode=yes -o ConnectTimeout=5",
        ])
        .args(paths)
        .arg(&dest);
    match rsync.output() {
        Ok(out) if out.status.success() => {
            return Ok(format!("Sent {} item(s) to {dest}.", paths.len()));
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if !err.is_empty() {
                return Err(format!("rsync failed: {err}"));
            }
        }
        Err(_) => {
            // Fall back to `scp` when `rsync` is not installed.
            let mut scp = std::process::Command::new("scp");
            scp.args(["-r", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5"])
                .args(paths)
                .arg(&dest);
            let out = scp
                .output()
                .map_err(|e| format!("neither rsync nor scp could be started: {e}"))?;
            if out.status.success() {
                return Ok(format!("Sent {} item(s) to {dest}.", paths.len()));
            }
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                format!("scp exited with {}", out.status)
            } else {
                format!("scp failed: {err}")
            });
        }
    }
    Err("File transfer failed.".into())
}

// ----------------------------------------------------------------------------- Built-in HTTP drop

/// Running handle for the background LAN File Share HTTP server.
pub struct FileShareServer {
    stop: Arc<AtomicBool>,
    port: u16,
    share_dir: PathBuf,
}

impl FileShareServer {
    /// Starts the HTTP file share server on `bind_addr` (e.g. `0.0.0.0:27184` or `127.0.0.1:0`).
    pub fn start(bind_addr: &str, share_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&share_dir)
            .map_err(|e| format!("creating share folder {}: {e}", share_dir.display()))?;
        let listener = TcpListener::bind(bind_addr)
            .map_err(|e| format!("binding file share server on {bind_addr}: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("configuring listener: {e}"))?;
        let port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(SHARE_PORT);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_dir = share_dir.clone();

        std::thread::Builder::new()
            .name("ezd-fileshare".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let dir = thread_dir.clone();
                            std::thread::spawn(move || handle_client(stream, &dir));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(80));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("spawning file share thread: {e}"))?;

        Ok(Self {
            stop,
            port,
            share_dir,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn share_dir(&self) -> &Path {
        &self.share_dir
    }
}

impl Drop for FileShareServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn handle_client(stream: TcpStream, share_dir: &Path) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut writer = stream;

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");

    let mut content_length: u64 = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
            && let Ok(n) = v.trim().parse::<u64>()
        {
            content_length = n;
        }
    }

    match (method, target) {
        ("GET", "/") => serve_index(&mut writer, share_dir),
        ("GET", p) if p.starts_with("/files/") => {
            let encoded = &p["/files/".len()..];
            let decoded = percent_decode(encoded);
            match sanitize_filename(&decoded) {
                Some(name) => serve_file(&mut writer, &share_dir.join(name)),
                None => send_simple(
                    &mut writer,
                    "400 Bad Request",
                    "text/plain",
                    b"Invalid name",
                ),
            }
        }
        ("POST", p) if p.starts_with("/upload") => {
            let query = p.split_once('?').map(|(_, q)| q).unwrap_or("");
            let raw_name = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("name="))
                .map(percent_decode)
                .unwrap_or_default();
            let Some(name) = sanitize_filename(&raw_name) else {
                send_simple(
                    &mut writer,
                    "400 Bad Request",
                    "text/plain",
                    b"Missing or invalid filename",
                );
                return;
            };
            receive_upload(
                &mut reader,
                &mut writer,
                &share_dir.join(name),
                content_length,
            );
        }
        _ => send_simple(&mut writer, "404 Not Found", "text/plain", b"Not found"),
    }
}

fn serve_index(writer: &mut TcpStream, share_dir: &Path) {
    let mut entries: Vec<(String, u64)> = fs::read_dir(share_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            Some((name, meta.len()))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut rows = String::new();
    if entries.is_empty() {
        rows.push_str("<div class=\"empty\">No files in share folder yet. Drop files above to send to the main PC.</div>");
    } else {
        for (name, size) in entries {
            let href = format!("/files/{}", percent_encode(&name));
            let label = html_escape(&name);
            let human = format_bytes(size);
            rows.push_str(&format!(
                "<a class=\"row\" href=\"{href}\"><span class=\"name\">{label}</span><span class=\"size\">{human}</span></a>"
            ));
        }
    }

    let body = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>ezdisplay File Share</title>
<style>
  :root {{ color-scheme: dark; }}
  body {{ margin:0; font-family:system-ui,-apple-system,sans-serif; background:#0f172a; color:#f1f5f9; }}
  .wrap {{ max-width:680px; margin:32px auto; padding:0 18px; }}
  h1 {{ font-size:20px; margin:0 0 6px; }}
  .sub {{ color:#94a3b8; font-size:13px; margin:0 0 20px; }}
  .drop {{ border:2px dashed #334155; border-radius:14px; background:#182338; padding:28px 16px; text-align:center; cursor:pointer; transition:.15s; }}
  .drop.over {{ border-color:#22c58b; background:#152c34; }}
  .btn {{ display:inline-block; margin-top:10px; padding:8px 16px; border-radius:8px; background:#22c58b; color:#06231a; font-weight:600; font-size:13px; }}
  #status {{ margin:14px 0; font-size:13px; color:#22c58b; min-height:18px; }}
  .card {{ background:#182338; border:1px solid #293854; border-radius:12px; overflow:hidden; }}
  .card-h {{ padding:10px 14px; font-size:12px; color:#94a3b8; border-bottom:1px solid #293854; }}
  .row {{ display:flex; justify-content:space-between; padding:11px 14px; color:#f1f5f9; text-decoration:none; border-bottom:1px solid #1e2d48; font-size:14px; }}
  .row:last-child {{ border-bottom:none; }}
  .row:hover {{ background:#212f4a; }}
  .size {{ color:#94a3b8; font-family:monospace; font-size:12px; }}
  .empty {{ padding:18px 14px; color:#64748b; font-size:13px; }}
</style></head>
<body><div class="wrap">
  <h1>ezdisplay LAN File Share</h1>
  <p class="sub">Direct Ethernet transfer between this PC and the main PC.</p>
  <label class="drop" id="drop">
    <div>Drop files here to send to the main PC</div>
    <div class="btn">Choose files</div>
    <input id="picker" type="file" multiple hidden>
  </label>
  <div id="status"></div>
  <div class="card">
    <div class="card-h">Files available to download from main PC</div>
    {rows}
  </div>
</div>
<script>
const drop = document.getElementById('drop');
const picker = document.getElementById('picker');
const status = document.getElementById('status');
async function uploadFiles(files) {{
  for (const f of files) {{
    status.textContent = 'Uploading ' + f.name + ' (' + Math.round(f.size/1024) + ' KB)...';
    const res = await fetch('/upload?name=' + encodeURIComponent(f.name), {{ method: 'POST', body: f }});
    if (!res.ok) {{ status.textContent = 'Upload failed: ' + await res.text(); return; }}
  }}
  status.textContent = 'Uploaded ' + files.length + ' file(s)! Refreshing...';
  setTimeout(() => location.reload(), 400);
}}
picker.addEventListener('change', () => uploadFiles(picker.files));
drop.addEventListener('dragover', e => {{ e.preventDefault(); drop.classList.add('over'); }});
drop.addEventListener('dragleave', () => drop.classList.remove('over'));
drop.addEventListener('drop', e => {{ e.preventDefault(); drop.classList.remove('over'); uploadFiles(e.dataTransfer.files); }});
</script></body></html>"#
    );
    send_simple(
        writer,
        "200 OK",
        "text/html; charset=utf-8",
        body.as_bytes(),
    );
}

fn serve_file(writer: &mut TcpStream, path: &Path) {
    let Ok(mut file) = File::open(path) else {
        send_simple(writer, "404 Not Found", "text/plain", b"File not found");
        return;
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .replace('"', "_");
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nContent-Disposition: attachment; filename=\"{fname}\"\r\nConnection: close\r\n\r\n"
    );
    if writer.write_all(header.as_bytes()).is_err() {
        return;
    }
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if writer.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn receive_upload(
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
    dest: &Path,
    content_length: u64,
) {
    let Ok(mut file) = File::create(dest) else {
        send_simple(
            writer,
            "500 Internal Server Error",
            "text/plain",
            b"Could not create file",
        );
        return;
    };
    let mut remaining = content_length;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        match reader.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                if file.write_all(&buf[..n]).is_err() {
                    send_simple(
                        writer,
                        "500 Internal Server Error",
                        "text/plain",
                        b"Write failed",
                    );
                    return;
                }
                remaining -= n as u64;
            }
            Err(_) => {
                send_simple(
                    writer,
                    "500 Internal Server Error",
                    "text/plain",
                    b"Read failed",
                );
                return;
            }
        }
    }
    send_simple(writer, "200 OK", "text/plain", b"OK");
}

fn send_simple(writer: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = writer.write_all(header.as_bytes());
    let _ = writer.write_all(body);
}

/// Ensures a filename cannot escape the share directory (`..`, `/`, `\`, NUL).
pub fn sanitize_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if base.is_empty() || base == "." || base == ".." || base.contains('\0') {
        return None;
    }
    Some(base.to_string())
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn format_bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let f = n as f64;
    if f >= GB {
        format!("{:.2} GB", f / GB)
    } else if f >= MB {
        format!("{:.1} MB", f / MB)
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{n} B")
    }
}

#[cfg(test)]
mod tests {
    use super::{FileShareServer, host_only, percent_decode, percent_encode, sanitize_filename};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn sanitizes_filenames_and_extracts_hosts() {
        assert_eq!(sanitize_filename("photo.png").as_deref(), Some("photo.png"));
        assert_eq!(
            sanitize_filename("../../etc/passwd").as_deref(),
            Some("passwd")
        );
        assert_eq!(sanitize_filename(".."), None);
        assert_eq!(sanitize_filename(""), None);

        assert_eq!(host_only("10.42.0.44:27183"), "10.42.0.44");
        assert_eq!(host_only("[::1]:27183"), "::1");
        assert_eq!(
            percent_decode(&percent_encode("my file (1).txt")),
            "my file (1).txt"
        );
    }

    #[test]
    fn http_file_share_uploads_and_downloads_round_trip() {
        let dir = std::env::temp_dir().join(format!("ezd-fileshare-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let server = FileShareServer::start("127.0.0.1:0", dir.clone()).unwrap();
        let addr = format!("127.0.0.1:{}", server.port());

        // Upload a file via streaming POST.
        let payload = b"hello over direct ethernet!";
        {
            let mut s = TcpStream::connect(&addr).unwrap();
            let req = format!(
                "POST /upload?name=hello%20world.txt HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
                payload.len()
            );
            s.write_all(req.as_bytes()).unwrap();
            s.write_all(payload).unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        }

        // Download it back.
        {
            let mut s = TcpStream::connect(&addr).unwrap();
            s.write_all(b"GET /files/hello%20world.txt HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .unwrap();
            let mut resp = Vec::new();
            s.read_to_end(&mut resp).unwrap();
            let text = String::from_utf8_lossy(&resp);
            assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
            assert!(text.ends_with("hello over direct ethernet!"), "{text}");
        }

        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
