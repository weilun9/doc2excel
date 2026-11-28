//! Other ways documents arrive: a watched folder and a WIA desktop scanner.
//! Also the LAN addresses for the phone QR code.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::store::Store;
use crate::{config, pages};

// ---------------- watched folder ----------------
/// Polls WATCH_DIR every 2 s while the app is open. A file is imported once
/// its size stops changing, then moved to WATCH_DIR/imported/.
pub struct FolderWatcher {
    stop: Arc<AtomicBool>,
}

impl FolderWatcher {
    pub fn start(store: Store) -> FolderWatcher {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::Builder::new()
            .name("watcher".into())
            .spawn(move || {
                let mut sizes: HashMap<PathBuf, u64> = HashMap::new();
                while !flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(2));
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    poll(&store, &mut sizes);
                }
            })
            .unwrap();
        FolderWatcher { stop }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn poll(store: &Store, sizes: &mut HashMap<PathBuf, u64>) {
    let watch = config::get("WATCH_DIR");
    if watch.is_empty() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(&watch) else { return };
    let mut seen = vec![];
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_file() || !pages::is_supported_ext(&pages::ext_of(&p)) {
            continue;
        }
        seen.push(p.clone());
        let Ok(size) = e.metadata().map(|m| m.len()) else { continue };
        if size > 0 && sizes.get(&p) == Some(&size) {
            import(store, &p);
            sizes.remove(&p);
        } else {
            sizes.insert(p, size);
        }
    }
    sizes.retain(|k, _| seen.contains(k));
}

fn import(store: &Store, p: &Path) {
    let done = p.parent().unwrap_or(Path::new(".")).join("imported");
    if std::fs::create_dir_all(&done).is_err() {
        return;
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = done.join(&name);
    if target.exists() {
        let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let tag = &uuid::Uuid::new_v4().simple().to_string()[..6];
        target = done.join(format!("{stem}_{tag}{}", pages::ext_of(p)));
    }
    store.add_file(p, Some(&name), "folder", false);
    let _ = std::fs::rename(p, &target);
}

// ---------------- WIA scanner ----------------
/// Show the Windows scanner dialog and return the saved image path.
/// Ok(None) if the user cancels; Err if there is no scanner or WIA fails.
/// WIA is a COM automation object; PowerShell drives it so no COM glue is needed.
pub fn scan_with_wia() -> Result<Option<PathBuf>, String> {
    let inbox = config::inbox_dir();
    let _ = std::fs::create_dir_all(&inbox);
    let out = inbox.join(format!("scan_{}.jpg", chrono::Local::now().format("%Y%m%d_%H%M%S")));
    // DeviceType 1 = scanner; Intent 1 = colour; JPEG format GUID
    let script = format!(
        "$ErrorActionPreference='Stop'; try {{ $d = New-Object -ComObject WIA.CommonDialog; \
         $i = $d.ShowAcquireImage(1, 1, 0, '{{B96B3CAE-0728-11D3-9D7B-0000F81EF32E}}', $false, $true, $false); \
         if ($i -eq $null) {{ 'CANCELLED'; exit 0 }}; $i.SaveFile('{}'); 'OK' }} catch {{ 'ERR ' + $_.Exception.HResult + ' ' + $_.Exception.Message }}",
        out.display().to_string().replace('\'', "''")
    );
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let res = cmd.output().map_err(|e| format!("Scanner error: {e}"))?;
    let text = String::from_utf8_lossy(&res.stdout).trim().to_string();
    if text.ends_with("CANCELLED") {
        return Ok(None);
    }
    if text.ends_with("OK") && out.exists() {
        return Ok(Some(out));
    }
    if text.contains("-2145320939") || text.contains("0x80210015") {
        return Err("No scanner found".into());
    }
    Err(format!("Scanner error: {}", text.trim_start_matches("ERR ")))
}

// ---------------- LAN address ----------------
fn is_private(ip: &Ipv4Addr) -> bool {
    ip.is_private()
}

/// Addresses the phone can use, best first:
/// 0 phone hotspot / USB tethering (iPhone 172.20.10.x, Windows hotspot 192.168.137.x),
/// 1 normal LAN addresses, 2 other 172.16-31.x (usually WSL / Hyper-V adapters).
pub fn lan_ips() -> Vec<String> {
    let mut ips: Vec<String> = vec![];
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
        // no packet is sent; this picks the default route's address
        if s.connect("10.255.255.255:1").is_ok() {
            if let Ok(a) = s.local_addr() {
                ips.push(a.ip().to_string());
            }
        }
    }
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into());
    if let Ok(addrs) = (host.as_str(), 0).to_socket_addrs() {
        for a in addrs {
            if let IpAddr::V4(v4) = a.ip() {
                let s = v4.to_string();
                if !ips.contains(&s) {
                    ips.push(s);
                }
            }
        }
    }
    let mut good: Vec<String> = ips
        .into_iter()
        .filter(|ip| {
            ip.parse::<Ipv4Addr>().is_ok_and(|v| is_private(&v)) && !ip.starts_with("127.") && !ip.starts_with("169.254.")
        })
        .collect();
    let rank = |ip: &String| {
        if ip.starts_with("172.20.10.") || ip.starts_with("192.168.137.") {
            0
        } else if ip.starts_with("172.") {
            2
        } else {
            1
        }
    };
    good.sort_by_key(rank); // stable: the default route stays first within a rank
    if good.is_empty() {
        vec!["127.0.0.1".into()]
    } else {
        good
    }
}
