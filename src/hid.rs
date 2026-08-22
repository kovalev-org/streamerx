//! Vendor-HID transport for RØDE devices.
//!
//! Report layout (usage page 0xFF00) on the Streamer X:
//!
//! | Report ID | Dir | Payload |
//! |-----------|-----|---------|
//! | 1 | OUT | 63  |
//! | 2 | IN  | 63  |
//! | 3 | OUT | 255 |
//! | 4 | IN  | 255 |
//!
//! Application messages ride on the *long* reports (3 out, 4 in):
//!
//! ```text
//! message = u32 LE length-of-body, then body
//! ```
//!
//! The message is split across as many consecutive reports as it needs; only
//! the first report carries the length. Trailing space in the final report is
//! zero padding.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// The short reports (1 OUT / 2 IN) carry the older RØDECaster opcode channel.
// Nothing here uses them: on this device unknown opcodes return silence rather
// than a NAK, everything the protocol needs goes through the ValueTree on the
// long reports, and blind opcode sweeping is prohibited project-wide
// (`docs/protocol.md`). They are named because the report descriptor
// declares them, not because they are a route.
pub const RID_OUT_SHORT: u8 = 1;
pub const RID_IN_SHORT: u8 = 2;
pub const SHORT_PAYLOAD: usize = 63;

pub const RID_OUT_LONG: u8 = 3;
pub const RID_IN_LONG: u8 = 4;
pub const LONG_PAYLOAD: usize = 255;

const O_NONBLOCK: i32 = 0o4000;

/// How quiet the interrupt-IN endpoint has to be before [`Hid::drain`] calls the
/// queue empty. Comfortably longer than the gap between two reports of one push
/// (the endpoint's `bInterval` is 1 ms at high speed), short enough that the
/// common case — nothing queued at all — costs a tenth of what sitting out the
/// old 50 ms cap did.
const DRAIN_IDLE: Duration = Duration::from_millis(5);

/// RØDE's USB vendor id.
pub const VENDOR_RODE: u16 = 0x19f7;

/// The Streamer X's control half — audio + HID + mass storage. The UVC video
/// half is a separate product id, `0x0051`, and speaks a protocol this crate
/// does not decode.
pub const PRODUCT_STREAMER_X: u16 = 0x0038;

/// `HID_QUIRK_ALWAYS_POLL` — `BIT(10)` in the kernel's `hid-quirks.c`. Set for
/// this VID:PID, `usbhid` submits the interrupt-IN URB from probe and keeps it
/// submitted whether or not the node is open, which is what stops a panel event
/// wedging the device (`docs/kernel-quirk.md`).
pub const QUIRK_ALWAYS_POLL: u32 = 0x400;

/// A candidate hidraw node.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    /// True when the report descriptor starts with `06 00 ff`, i.e. this is the
    /// vendor-defined control collection rather than the plain keyboard one.
    pub is_vendor_collection: bool,
}

fn read_uevent(dir: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(dir.join("device/uevent"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            l.split_once('=')
                .map(|(a, b)| (a.to_string(), b.to_string()))
        })
        .collect()
}

/// Enumerate RØDE hidraw nodes.
///
/// Never cache the hidraw *number*: it moves between replugs. Always resolve
/// through this function.
pub fn candidates() -> Vec<Candidate> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/hidraw") else {
        return out;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    dirs.sort();

    for dir in dirs {
        let ue = read_uevent(&dir);
        let get = |k: &str| ue.iter().find(|(a, _)| a == k).map(|(_, b)| b.as_str());

        // HID_ID looks like 0003:000019F7:00000038 (bus:vendor:product)
        let Some(hid_id) = get("HID_ID") else {
            continue;
        };
        let mut f = hid_id.split(':');
        let (_bus, vend, prod) = (f.next(), f.next(), f.next());
        let vendor = vend
            .and_then(|v| u32::from_str_radix(v, 16).ok())
            .unwrap_or(0) as u16;
        let product = prod
            .and_then(|v| u32::from_str_radix(v, 16).ok())
            .unwrap_or(0) as u16;
        if vendor != VENDOR_RODE {
            continue;
        }

        let head = std::fs::read(dir.join("device/report_descriptor"))
            .map(|d| d.into_iter().take(3).collect::<Vec<u8>>())
            .unwrap_or_default();

        out.push(Candidate {
            path: PathBuf::from("/dev").join(dir.file_name().unwrap()),
            vendor,
            product,
            name: get("HID_NAME").unwrap_or("").to_string(),
            is_vendor_collection: head == [0x06, 0x00, 0xff],
        });
    }
    out
}

/// Resolve the vendor control node, preferring the 0xFF00 collection.
pub fn find() -> io::Result<PathBuf> {
    let c = candidates();
    if c.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no RØDE HID device found (unplugged?)",
        ));
    }
    c.iter()
        .find(|c| c.is_vendor_collection)
        .or_else(|| c.first())
        .map(|c| c.path.clone())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no usable node"))
}

pub struct Hid {
    file: File,
    pub path: PathBuf,
    /// Bytes received on the long IN report that have not yet formed a message.
    rx: Vec<u8>,
}

impl Hid {
    pub fn open(path: &Path) -> io::Result<Hid> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NONBLOCK)
            .open(path)?;
        Ok(Hid {
            file,
            path: path.to_path_buf(),
            rx: Vec::new(),
        })
    }

    /// Has the node we hold open been replaced underneath us?
    ///
    /// Comparing paths is not enough: a power cycle often hands the device back
    /// the same hidraw number, so the path still matches while our descriptor
    /// refers to the removed node. udev recreates the node, giving it a new
    /// inode - that is the part that actually changes.
    pub fn is_stale(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let held = match self.file.metadata() {
            Ok(m) => m.ino(),
            Err(_) => return true,
        };
        match std::fs::metadata(&self.path) {
            Ok(m) => m.ino() != held,
            Err(_) => true,
        }
    }

    pub fn open_default() -> io::Result<Hid> {
        Hid::open(&find()?)
    }

    /// Send one application message over the long OUT report, fragmenting as
    /// needed.
    pub fn send(&mut self, body: &[u8]) -> io::Result<()> {
        let mut framed = Vec::with_capacity(4 + body.len());
        framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        framed.extend_from_slice(body);

        for chunk in framed.chunks(LONG_PAYLOAD) {
            let mut report = vec![0u8; 1 + LONG_PAYLOAD];
            report[0] = RID_OUT_LONG;
            report[1..1 + chunk.len()].copy_from_slice(chunk);
            self.file.write_all(&report)?;
        }
        Ok(())
    }

    fn read_report(&mut self, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
        let mut buf = vec![0u8; 1 + LONG_PAYLOAD];
        loop {
            match self.file.read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(n) => {
                    buf.truncate(n);
                    return Ok(Some(buf));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Pull the next complete application message off the long IN report.
    /// Returns `None` on timeout.
    pub fn recv(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(msg) = self.take_message() {
                return Ok(Some(msg));
            }
            let Some(report) = self.read_report(deadline)? else {
                return Ok(None);
            };
            if report.first() == Some(&RID_IN_LONG) {
                self.rx.extend_from_slice(&report[1..]);
            }
            // Short IN reports (ping ACKs) are not part of the message stream.
        }
    }

    fn take_message(&mut self) -> Option<Vec<u8>> {
        if self.rx.len() < 4 {
            return None;
        }
        let len = u32::from_le_bytes(self.rx[..4].try_into().unwrap()) as usize;
        // A run of zero padding at the end of a report decodes as length 0.
        if len == 0 || len > 8 << 20 {
            self.rx.clear();
            return None;
        }
        if self.rx.len() < 4 + len {
            return None;
        }
        let msg = self.rx[4..4 + len].to_vec();
        self.rx.drain(..4 + len);
        if self.rx.iter().all(|&b| b == 0) {
            self.rx.clear();
        }
        Some(msg)
    }

    /// Discard whatever is queued, so a session starts from a known-empty
    /// endpoint. Runs at the head of every [`Streamer::sync`].
    ///
    /// Stops once the endpoint has been quiet for [`DRAIN_IDLE`], bounded by
    /// `cap`. Both halves matter:
    ///
    /// * Each read is **non-blocking** (a deadline of `now()` returns on the
    ///   first `WouldBlock`), so an empty queue — the normal case — costs the
    ///   idle window rather than the whole `cap`. This used to pass the outer
    ///   deadline down and sit out all 50 ms, on every command and twice on
    ///   every write.
    /// * But it must **not** stop at the first `WouldBlock`. A push is ~245
    ///   reports and they arrive spread over the endpoint interval, so one
    ///   momentary gap mid-burst is not the end of the burst. Breaking there
    ///   would leave the tail queued, and the next message would frame on it —
    ///   producing `device did not send its state tree`, which this project
    ///   treats as the panel wedge. A transient race would read as hardware
    ///   damage.
    ///
    /// `drain_returns_promptly_when_nothing_is_queued` pins the first half.
    ///
    /// [`Streamer::sync`]: crate::Streamer::sync
    pub fn drain(&mut self, cap: Duration) {
        let deadline = Instant::now() + cap;
        let mut last_report = Instant::now();
        while Instant::now() < deadline {
            match self.read_report(Instant::now()) {
                Ok(Some(_)) => last_report = Instant::now(),
                Ok(None) => {
                    if last_report.elapsed() >= DRAIN_IDLE {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
        self.rx.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `drain` must not sit out its cap when there is nothing to discard.
    ///
    /// It runs at the head of every `sync()`, so an empty queue that costs the
    /// full 50 ms is 50 ms on every command and 100 ms on every write — for
    /// nothing. A FIFO opened `O_RDWR | O_NONBLOCK` with no writer behaves like
    /// an idle hidraw node: `read` returns `WouldBlock` immediately.
    #[test]
    fn drain_returns_promptly_when_nothing_is_queued() {
        let path =
            std::env::temp_dir().join(format!("streamerx-drain-test-{}.fifo", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !made {
            eprintln!("skipped: mkfifo unavailable");
            return;
        }

        let mut hid = Hid::open(&path).expect("open fifo");
        let cap = Duration::from_millis(500);
        let t0 = Instant::now();
        hid.drain(cap);
        let took = t0.elapsed();
        let _ = std::fs::remove_file(&path);

        assert!(
            took < cap / 5,
            "drain sat out its cap on an empty queue: {took:?} of {cap:?}"
        );
    }
}
