// Port of FONIX-GEN1/Fonix/services/machine-id.js.
//
// One stable answer to "which machine is this": `brand-manufacturer-serial` of
// the chosen internal disk, SHA-256, cached in machine-id.json once it is
// trustworthy. Removable disks and serial-less disks are skipped so a USB
// stick can never rename the device. Windows reads the CPU and disk list from
// WMI (what systeminformation did); elsewhere no hardware is read and the
// hostname fallback is used.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const FILE: &str = "machine-id.json";

const ID_LEN: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuInfo {
    pub brand: String,
    pub manufacturer: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskInfo {
    pub device: String,
    pub interface_type: String,
    pub serial_num: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hardware {
    pub cpu: CpuInfo,
    pub disks: Vec<DiskInfo>,
}

pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    state.iter().map(|v| format!("{v:08x}")).collect()
}

fn hash_id(raw: &str) -> String {
    sha256_hex(raw.as_bytes())[..ID_LEN].to_string()
}

fn iso_now() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms % 1000
    )
}

/// Last number in the device path, or `u64::MAX` when there is none.
fn drive_number(disk: &DiskInfo) -> u64 {
    let text = disk.device.trim_end();
    let digits: String = text
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().unwrap_or(u64::MAX)
}

fn is_removable(disk: &DiskInfo) -> bool {
    let kind = disk.interface_type.to_uppercase();
    kind.contains("USB") || kind == "1394" || kind == "SD" || kind == "MMC"
}

fn has_usable_serial(disk: &DiskInfo) -> bool {
    disk.serial_num.trim().len() >= 4
}

/// The disk that can identify this machine: internal with a serial, shortest
/// drive number first; then any serial disk; last, the old behaviour (first).
pub fn pick_disk(disks: &[DiskInfo]) -> Option<&DiskInfo> {
    if disks.is_empty() {
        return None;
    }
    let mut ordered: Vec<&DiskInfo> = disks.iter().collect();
    ordered.sort_by_key(|d| drive_number(d));

    if let Some(disk) = ordered.iter().copied().find(|d| !is_removable(d) && has_usable_serial(d)) {
        return Some(disk);
    }
    if let Some(disk) = ordered.iter().copied().find(|d| has_usable_serial(d)) {
        return Some(disk);
    }
    disks.first()
}

/// The original formula, kept unchanged on purpose: changing it would turn
/// every existing user into a new device. `reliable` = built from a real disk
/// serial, and only such an id is cached.
pub fn hardware_id(cpu: &CpuInfo, disks: &[DiskInfo]) -> (String, bool) {
    let disk = pick_disk(disks);
    let serial = disk.map(|d| d.serial_num.as_str()).unwrap_or("nodisk");
    let raw = format!("{}-{}-{}", cpu.brand, cpu.manufacturer, serial);
    let reliable = disk.map(|d| !d.serial_num.is_empty()).unwrap_or(false);
    (hash_id(&raw), reliable)
}

/// Last resort when hardware cannot be read.
pub fn fallback_id() -> String {
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    // shortcut: PROCESSOR_IDENTIFIER is not os.cpus()[0].model; only reached when WMI fails.
    let cpu_model = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
    hash_id(&format!("{hostname}{cpu_model}"))
}

pub fn read_cached(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join(FILE)).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    let id = data.get("id").and_then(Value::as_str)?;
    let valid = id.len() == ID_LEN && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    valid.then(|| id.to_string())
}

pub fn write_cached(dir: &Path, id: &str) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::write(
        dir.join(FILE),
        json!({ "id": id, "createdAt": iso_now() }).to_string(),
    );
}

#[cfg(windows)]
fn disk_from_json(value: &Value) -> DiskInfo {
    DiskInfo {
        device: value.get("DeviceID").and_then(Value::as_str).unwrap_or("").to_string(),
        interface_type: value.get("InterfaceType").and_then(Value::as_str).unwrap_or("").to_string(),
        serial_num: value.get("SerialNumber").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

/// CPU and disk list via WMI, the same source systeminformation used.
#[cfg(windows)]
fn read_hardware() -> Option<Hardware> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = concat!(
        "$ErrorActionPreference='Stop'; ",
        "$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1 Name,Manufacturer; ",
        "$disks = @(Get-CimInstance Win32_DiskDrive | Select-Object DeviceID,InterfaceType,SerialNumber); ",
        "[pscustomobject]@{ cpu = $cpu; disks = $disks } | ConvertTo-Json -Depth 4 -Compress"
    );

    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let data: Value = serde_json::from_str(text.trim()).ok()?;
    let cpu = data.get("cpu")?;
    if !cpu.is_object() {
        return None;
    }
    let cpu = CpuInfo {
        brand: cpu.get("Name").and_then(Value::as_str).unwrap_or("").to_string(),
        manufacturer: cpu.get("Manufacturer").and_then(Value::as_str).unwrap_or("").to_string(),
    };
    let disks = match data.get("disks") {
        Some(Value::Array(items)) => items.iter().map(disk_from_json).collect(),
        Some(obj @ Value::Object(_)) => vec![disk_from_json(obj)],
        _ => Vec::new(),
    };
    Some(Hardware { cpu, disks })
}

#[cfg(not(windows))]
fn read_hardware() -> Option<Hardware> {
    // shortcut: disk serials are read through WMI only; add a native disk source
    // for macOS/Linux when those platforms need a stable id.
    None
}

/// Cached id first, then hardware, then the hostname fallback.
pub fn get_machine_id(user_data_dir: Option<&Path>) -> String {
    if let Some(dir) = user_data_dir {
        if let Some(cached) = read_cached(dir) {
            return cached;
        }
    }
    let Some(hardware) = read_hardware() else {
        return fallback_id();
    };
    let (id, reliable) = hardware_id(&hardware.cpu, &hardware.disks);
    if reliable {
        if let Some(dir) = user_data_dir {
            write_cached(dir, &id);
        }
    }
    id
}

/// Directory helper for callers that only have a userData root.
pub fn cache_file(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join(FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn removable_and_serial_less_disks_lose_to_internal() {
        let disks = vec![
            DiskInfo { device: r"\\.\PHYSICALDRIVE2".into(), interface_type: "USB".into(), serial_num: "USB12345".into() },
            DiskInfo { device: r"\\.\PHYSICALDRIVE0".into(), interface_type: "IDE".into(), serial_num: "[".into() },
            DiskInfo { device: r"\\.\PHYSICALDRIVE1".into(), interface_type: "SCSI".into(), serial_num: "INTERNAL1".into() },
        ];
        let picked = pick_disk(&disks).unwrap();
        assert_eq!(picked.serial_num, "INTERNAL1");
    }

    #[test]
    fn id_is_32_lower_hex_and_cache_roundtrips() {
        let cpu = CpuInfo { brand: "CPU".into(), manufacturer: "Maker".into() };
        let disks = vec![DiskInfo { device: "disk0".into(), interface_type: "SATA".into(), serial_num: "S1234".into() }];
        let (id, reliable) = hardware_id(&cpu, &disks);
        assert!(reliable);
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        let dir = std::env::temp_dir().join(format!("fonix-machine-{}", std::process::id()));
        write_cached(&dir, &id);
        assert_eq!(read_cached(&dir), Some(id));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
