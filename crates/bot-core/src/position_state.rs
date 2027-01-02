//! Status posisi terbuka yang bertahan saat restart (2A.2) dan rekonsiliasi saat start.
//! Tidak menyentuh jaringan: pemanggil yang membaca saldo/order bursa lalu menjalankan aksinya.
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

const MAX_STATE_FILE_BYTES: u64 = 1024 * 1024;
/// Stop dianggap menutup posisi bila qty-nya minimal sebebas ini dari qty bursa.
const STOP_QTY_TOLERANCE: f64 = 0.001;
/// Selisih relatif maksimum antara harga pemicu stop di bursa dan stop tersimpan.
const STOP_PRICE_TOLERANCE: f64 = 0.001;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Nama file pendamping `risk_state.toml` untuk posisi terbuka.
const COMPANION_NAME: &str = "position_state.toml";

fn ensure_regular_or_missing(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!(
                    "gagal menyimpan {}: target bukan file reguler yang aman",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("gagal menyimpan {}: {e}", path.display())),
    }
}

fn create_unique_temp(parent: &Path, path: &Path) -> Result<(PathBuf, File), String> {
    let err = |e: &dyn std::fmt::Display| format!("gagal menyimpan {}: {e}", path.display());
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    for _ in 0..32 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp_path = parent.join(format!(
            ".{file_name}.{}.{nanos}.{seq}.tmp",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(err(&e)),
        }
    }
    Err(err(&"gagal membuat file sementara unik"))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) -> std::io::Result<()> {
    let dir = File::open(parent)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) -> std::io::Result<()> {
    Ok(())
}

/// `Ok(None)` bila file belum ada. Symlink, FIFO, non-file, file > 1 MiB, atau TOML rusak = error.
pub(crate) fn load_toml<T: DeserializeOwned>(path: &Path, what: &str) -> Result<Option<T>, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("gagal membaca {}: {e}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("gagal memeriksa {}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{} bukan file reguler yang aman", path.display()));
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(format!("{what} {} melebihi batas ukuran", path.display()));
    }
    let mut s = String::new();
    file.take(MAX_STATE_FILE_BYTES + 1)
        .read_to_string(&mut s)
        .map_err(|e| format!("gagal membaca {}: {e}", path.display()))?;
    if s.len() as u64 > MAX_STATE_FILE_BYTES {
        return Err(format!("{what} {} melebihi batas ukuran", path.display()));
    }
    toml::from_str(&s)
        .map(Some)
        .map_err(|e| format!("{what} rusak di {}: {e}", path.display()))
}

/// Tulis ke file sementara unik bermode 0600, sync, cek ulang target, rename, lalu fsync
/// direktori induk.
pub(crate) fn save_toml<T: Serialize>(value: &T, path: &Path) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("gagal menyimpan {}: {e}", path.display());
    ensure_regular_or_missing(path)?;
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => {
            std::fs::create_dir_all(dir).map_err(|e| err(&e))?;
            dir
        }
        _ => Path::new("."),
    };
    let text = toml::to_string(value).map_err(|e| err(&e))?;
    let (tmp_path, mut file) = create_unique_temp(parent, path)?;
    let write_res = (|| -> Result<(), String> {
        file.write_all(text.as_bytes()).map_err(|e| err(&e))?;
        file.sync_all().map_err(|e| err(&e))?;
        drop(file);
        // Periksa ulang tepat sebelum rename agar symlink/non-file yang baru dipasang ditolak.
        ensure_regular_or_missing(path)?;
        std::fs::rename(&tmp_path, path).map_err(|e| err(&e))
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res?;
    sync_parent_dir(parent).map_err(|e| err(&e))
}

/// Posisi long spot yang sedang terbuka beserta stop-nya.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenPositionState {
    pub qty: f64,
    pub entry_price: f64,
    pub stop_price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_order_id: Option<String>,
}

fn positive(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

/// Letak `position_state.toml`: sedirektori dengan file state risiko.
pub fn companion_path(risk_state_path: &Path) -> PathBuf {
    match risk_state_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(COMPANION_NAME),
        _ => PathBuf::from(COMPANION_NAME),
    }
}

impl OpenPositionState {
    fn validate(&self, path: &Path) -> Result<(), String> {
        if positive(self.qty) && positive(self.entry_price) && positive(self.stop_price) {
            Ok(())
        } else {
            Err(format!(
                "state posisi di {} berisi nilai tidak valid",
                path.display()
            ))
        }
    }

    /// `Ok(None)` bila file belum ada. File rusak, nilai tidak valid, symlink, FIFO, atau
    /// terlalu besar = error.
    pub fn load(path: impl AsRef<Path>) -> Result<Option<Self>, String> {
        let path = path.as_ref();
        let state: Option<Self> = load_toml(path, "state posisi")?;
        if let Some(s) = &state {
            s.validate(path)?;
        }
        Ok(state)
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        self.validate(path)?;
        save_toml(self, path)
    }

    /// Hapus file bila ada. Symlink, direktori, atau non-file ditolak.
    pub fn clear(path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let err = |e: &dyn std::fmt::Display| format!("gagal menghapus {}: {e}", path.display());
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(err(&"target bukan file reguler yang aman"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(err(&e)),
        }
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(err(&e)),
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync_parent_dir(parent).map_err(|e| err(&e))?;
        }
        Ok(())
    }
}

/// Order stop yang masih aktif di bursa.
#[derive(Debug, Clone, PartialEq)]
pub struct ExchangeStop {
    pub order_id: String,
    pub qty: f64,
    pub trigger_price: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReconcileAction {
    /// Tidak ada posisi. `cancel_order_ids` berisi stop liar yang harus dibatalkan.
    Flat { cancel_order_ids: Vec<String> },
    /// Posisi tersimpan sudah tidak ada di bursa (stop kena saat bot mati): hapus state
    /// dan batalkan stop sisa.
    ClearedFlat { cancel_order_ids: Vec<String> },
    /// Posisi dan satu stop yang cocok ada. Batalkan sisanya.
    Protected {
        state: OpenPositionState,
        cancel_extra_order_ids: Vec<String>,
    },
    /// Posisi tanpa stop valid, harga masih di atas stop: batalkan stop tak valid, pasang stop.
    AttachStop {
        qty: f64,
        entry_price: f64,
        stop_price: f64,
        cancel_order_ids: Vec<String>,
    },
    /// Posisi tanpa stop valid dan harga sudah di stop atau di bawahnya: tutup sekarang.
    CloseImmediately {
        qty: f64,
        cancel_order_ids: Vec<String>,
        reason: &'static str,
    },
    /// Ada BTC di bursa tanpa catatan posisi bot. Entry ditolak, tidak ada yang dijual.
    UntrackedBalance { qty: f64, reason: &'static str },
}

fn is_dust(qty: f64, current_price: f64, dust_usdt: f64, min_qty: f64) -> bool {
    if !qty.is_finite() || qty <= 0.0 || qty < min_qty {
        return true;
    }
    // Tanpa harga valid nilai tidak bisa dihitung; anggap bukan debu agar tidak diabaikan.
    positive(current_price) && qty * current_price < dust_usdt
}

fn stop_is_valid(
    stop: &ExchangeStop,
    qty: f64,
    saved: &OpenPositionState,
    dust_usdt: f64,
    min_qty: f64,
) -> bool {
    // Sisa di bawah satu lot minimum (min_qty) dan bernilai debu tidak bisa dipasang sebagai stop;
    // jangan batalkan dan kirim ulang stop yang identik setiap restart pada posisi kecil.
    let uncovered = qty - stop.qty;
    let sub_lot_gap = min_qty.is_finite()
        && min_qty > 0.0
        && dust_usdt.is_finite()
        && dust_usdt > 0.0
        && uncovered >= 0.0
        && uncovered < min_qty
        && uncovered * saved.stop_price < dust_usdt;
    positive(stop.qty)
        && positive(stop.trigger_price)
        && (stop.qty >= qty * (1.0 - STOP_QTY_TOLERANCE) || sub_lot_gap)
        && (stop.trigger_price - saved.stop_price).abs() <= saved.stop_price * STOP_PRICE_TOLERANCE
}

fn ids<'a>(stops: impl Iterator<Item = &'a ExchangeStop>) -> Vec<String> {
    stops.map(|s| s.order_id.clone()).collect()
}

/// Cocokkan catatan posisi dengan saldo dan order stop di bursa saat start. Murni, tanpa I/O.
/// Masukan tidak finite diperlakukan konservatif: saldo tak valid dianggap nol hanya bila
/// tidak ada catatan posisi; harga tak valid pada posisi tanpa stop berarti tutup.
pub fn reconcile_startup(
    saved: Option<&OpenPositionState>,
    exchange_base_qty: f64,
    open_stops: &[ExchangeStop],
    current_price: f64,
    dust_usdt: f64,
    min_qty: f64,
) -> ReconcileAction {
    let all = || ids(open_stops.iter());
    let dust = is_dust(exchange_base_qty, current_price, dust_usdt, min_qty);

    let Some(saved) = saved else {
        return if dust {
            ReconcileAction::Flat {
                cancel_order_ids: all(),
            }
        } else {
            ReconcileAction::UntrackedBalance {
                qty: exchange_base_qty,
                reason: "ada saldo BTC di bursa tanpa catatan posisi bot",
            }
        };
    };

    if dust {
        return ReconcileAction::ClearedFlat {
            cancel_order_ids: all(),
        };
    }

    let valid = |s: &&ExchangeStop| stop_is_valid(s, exchange_base_qty, saved, dust_usdt, min_qty);
    let keep = saved
        .stop_order_id
        .as_ref()
        .and_then(|id| open_stops.iter().filter(valid).find(|s| &s.order_id == id))
        .or_else(|| open_stops.iter().find(valid));

    if let Some(keep) = keep {
        let mut state = saved.clone();
        state.qty = exchange_base_qty;
        state.stop_order_id = Some(keep.order_id.clone());
        return ReconcileAction::Protected {
            state,
            cancel_extra_order_ids: ids(open_stops.iter().filter(|s| s.order_id != keep.order_id)),
        };
    }

    if !positive(current_price) {
        return ReconcileAction::CloseImmediately {
            qty: exchange_base_qty,
            cancel_order_ids: all(),
            reason: "posisi tanpa stop dan harga saat ini tidak valid",
        };
    }
    if current_price <= saved.stop_price {
        return ReconcileAction::CloseImmediately {
            qty: exchange_base_qty,
            cancel_order_ids: all(),
            reason: "posisi tanpa stop dan harga sudah di bawah stop",
        };
    }
    ReconcileAction::AttachStop {
        qty: exchange_base_qty,
        entry_price: saved.entry_price,
        stop_price: saved.stop_price,
        cancel_order_ids: all(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUST: f64 = 5.0;
    const MIN_QTY: f64 = 0.000_01;

    fn saved() -> OpenPositionState {
        OpenPositionState {
            qty: 0.01,
            entry_price: 60_000.0,
            stop_price: 58_000.0,
            stop_order_id: Some("s1".into()),
        }
    }

    fn stop(id: &str, qty: f64, trigger: f64) -> ExchangeStop {
        ExchangeStop {
            order_id: id.into(),
            qty,
            trigger_price: trigger,
        }
    }

    fn rec(
        s: Option<&OpenPositionState>,
        qty: f64,
        stops: &[ExchangeStop],
        px: f64,
    ) -> ReconcileAction {
        reconcile_startup(s, qty, stops, px, DUST, MIN_QTY)
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bot-core-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn position_with_valid_stop_is_protected() {
        let s = saved();
        let a = rec(Some(&s), 0.01, &[stop("s1", 0.01, 58_000.0)], 61_000.0);
        assert_eq!(
            a,
            ReconcileAction::Protected {
                state: s,
                cancel_extra_order_ids: vec![]
            }
        );
    }

    #[test]
    fn protected_keeps_saved_id_and_cancels_duplicates_and_invalid() {
        let s = saved();
        let stops = [
            stop("a", 0.01, 58_000.0),
            stop("s1", 0.01, 58_000.0),
            stop("wrong_price", 0.01, 50_000.0),
            stop("small", 0.001, 58_000.0),
        ];
        match rec(Some(&s), 0.01, &stops, 61_000.0) {
            ReconcileAction::Protected {
                state,
                cancel_extra_order_ids,
            } => {
                assert_eq!(state.stop_order_id.as_deref(), Some("s1"));
                assert_eq!(cancel_extra_order_ids, vec!["a", "wrong_price", "small"]);
            }
            other => panic!("harus Protected: {other:?}"),
        }
    }

    #[test]
    fn protected_adopts_matching_stop_when_saved_id_is_gone() {
        let s = saved();
        match rec(Some(&s), 0.01, &[stop("new", 0.01, 58_000.0)], 61_000.0) {
            ReconcileAction::Protected { state, .. } => {
                assert_eq!(state.stop_order_id.as_deref(), Some("new"));
            }
            other => panic!("harus Protected: {other:?}"),
        }
    }

    #[test]
    fn protected_keeps_stop_when_uncovered_gap_is_sub_lot_dust() {
        let s = OpenPositionState {
            qty: 0.000_499,
            entry_price: 46_891.7,
            stop_price: 45_953.9,
            stop_order_id: Some("s1".into()),
        };
        // Gap 0.00000092 < min_qty 0.000001 meski > 0,1% dari posisi kecil (~$23).
        match rec(
            Some(&s),
            0.000_499_92,
            &[stop("s1", 0.000_499, 45_953.9)],
            46_900.0,
        ) {
            ReconcileAction::Protected {
                state,
                cancel_extra_order_ids,
            } => {
                assert_eq!(state.stop_order_id.as_deref(), Some("s1"));
                assert!(cancel_extra_order_ids.is_empty());
            }
            other => panic!("harus Protected: {other:?}"),
        }
    }

    #[test]
    fn oversized_min_qty_does_not_pass_as_protected_when_gap_is_above_dust() {
        let s = OpenPositionState {
            qty: 0.002,
            entry_price: 50_000.0,
            stop_price: 49_000.0,
            stop_order_id: Some("s1".into()),
        };
        // Gap 0.0005 BTC (~$24.5 > dust $5) tidak boleh dianggap Protected walau min_qty diset kebesaran.
        match reconcile_startup(
            Some(&s),
            0.002,
            &[stop("s1", 0.0015, 49_000.0)],
            50_000.0,
            5.0,
            0.001,
        ) {
            ReconcileAction::AttachStop { .. } => {}
            other => panic!("harus AttachStop, bukan Protected: {other:?}"),
        }
    }

    #[test]
    fn position_without_stop_above_stop_attaches() {
        let s = saved();
        let a = rec(Some(&s), 0.01, &[], 59_000.0);
        assert_eq!(
            a,
            ReconcileAction::AttachStop {
                qty: 0.01,
                entry_price: 60_000.0,
                stop_price: 58_000.0,
                cancel_order_ids: vec![]
            }
        );
    }

    #[test]
    fn attach_cancels_invalid_stops() {
        let s = saved();
        let a = rec(Some(&s), 0.01, &[stop("bad", 0.01, 40_000.0)], 59_000.0);
        match a {
            ReconcileAction::AttachStop {
                cancel_order_ids, ..
            } => assert_eq!(cancel_order_ids, vec!["bad"]),
            other => panic!("harus AttachStop: {other:?}"),
        }
    }

    #[test]
    fn position_without_stop_at_or_below_stop_closes() {
        let s = saved();
        for px in [58_000.0, 57_999.0] {
            let a = rec(Some(&s), 0.01, &[], px);
            assert!(
                matches!(a, ReconcileAction::CloseImmediately { qty, .. } if qty == 0.01),
                "px {px}: {a:?}"
            );
        }
        assert!(matches!(
            rec(Some(&s), 0.01, &[], 58_000.01),
            ReconcileAction::AttachStop { .. }
        ));
    }

    #[test]
    fn invalid_price_without_stop_closes() {
        let s = saved();
        for px in [f64::NAN, 0.0, -1.0, f64::INFINITY] {
            assert!(matches!(
                rec(Some(&s), 0.01, &[], px),
                ReconcileAction::CloseImmediately { .. }
            ));
        }
    }

    #[test]
    fn stop_filled_while_dead_clears_and_cancels_strays() {
        let s = saved();
        let a = rec(Some(&s), 0.0, &[stop("old", 0.01, 58_000.0)], 57_000.0);
        assert_eq!(
            a,
            ReconcileAction::ClearedFlat {
                cancel_order_ids: vec!["old".into()]
            }
        );
        assert!(matches!(
            rec(Some(&s), f64::NAN, &[], 57_000.0),
            ReconcileAction::ClearedFlat { .. }
        ));
    }

    #[test]
    fn dust_with_saved_position_is_cleared() {
        let s = saved();
        // 0.00005 BTC * 60_000 = 3 USDT < 5 USDT
        assert!(matches!(
            rec(Some(&s), 0.000_05, &[], 60_000.0),
            ReconcileAction::ClearedFlat { .. }
        ));
        // di bawah min_qty
        assert!(matches!(
            rec(Some(&s), 0.000_001, &[], 60_000.0),
            ReconcileAction::ClearedFlat { .. }
        ));
        // tepat di batas debu: bukan debu
        assert!(!matches!(
            rec(Some(&s), 5.0 / 60_000.0 + 1e-9, &[], 60_000.0),
            ReconcileAction::ClearedFlat { .. }
        ));
    }

    #[test]
    fn flat_without_saved_cancels_stray_stops() {
        assert_eq!(
            rec(None, 0.0, &[], 60_000.0),
            ReconcileAction::Flat {
                cancel_order_ids: vec![]
            }
        );
        assert_eq!(
            rec(None, 0.000_05, &[stop("x", 0.01, 1.0)], 60_000.0),
            ReconcileAction::Flat {
                cancel_order_ids: vec!["x".into()]
            }
        );
    }

    #[test]
    fn untracked_balance_fails_closed() {
        let a = rec(None, 0.01, &[stop("x", 0.01, 58_000.0)], 60_000.0);
        assert!(matches!(a, ReconcileAction::UntrackedBalance { qty, .. } if qty == 0.01));
    }

    #[test]
    fn save_load_clear_roundtrip() {
        let dir = tmp_dir("pos-roundtrip");
        let risk = dir.join("risk_state.toml");
        let path = companion_path(&risk);
        assert_eq!(path, dir.join("position_state.toml"));
        assert_eq!(OpenPositionState::load(&path).unwrap(), None);

        let s = saved();
        s.save(&path).unwrap();
        assert_eq!(OpenPositionState::load(&path).unwrap(), Some(s));
        let no_id = OpenPositionState {
            stop_order_id: None,
            ..saved()
        };
        no_id.save(&path).unwrap();
        assert_eq!(OpenPositionState::load(&path).unwrap(), Some(no_id));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let entries = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(entries, 1, "temp harus dibersihkan");

        OpenPositionState::clear(&path).unwrap();
        assert!(!path.exists());
        OpenPositionState::clear(&path).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rejects_invalid_values_and_corrupt_file() {
        let dir = tmp_dir("pos-invalid");
        let path = dir.join("position_state.toml");
        for bad in [f64::NAN, 0.0, -1.0, f64::INFINITY] {
            let s = OpenPositionState {
                qty: bad,
                ..saved()
            };
            assert!(s.save(&path).is_err());
        }
        assert!(!path.exists());
        std::fs::write(&path, "qty = 0.0\nentry_price = 1.0\nstop_price = 1.0\n").unwrap();
        assert!(OpenPositionState::load(&path).is_err());
        std::fs::write(&path, "bukan toml").unwrap();
        assert!(OpenPositionState::load(&path).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rejects_oversize_directory_symlink_and_fifo() {
        let dir = tmp_dir("pos-unsafe");
        let big = dir.join("big.toml");
        std::fs::write(&big, vec![b'a'; (MAX_STATE_FILE_BYTES + 1) as usize]).unwrap();
        assert!(OpenPositionState::load(&big).is_err());

        let d = dir.join("dir.toml");
        std::fs::create_dir_all(&d).unwrap();
        assert!(saved().save(&d).is_err());
        assert!(OpenPositionState::load(&d).is_err());
        assert!(OpenPositionState::clear(&d).is_err());
        assert!(d.is_dir());

        #[cfg(unix)]
        {
            use std::ffi::CString;
            let target = dir.join("victim.toml");
            std::fs::write(&target, "jangan-diubah").unwrap();
            let link = dir.join("link.toml");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(saved().save(&link).is_err());
            assert!(OpenPositionState::load(&link).is_err());
            assert!(OpenPositionState::clear(&link).is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "jangan-diubah");

            let dangling = dir.join("dangling.toml");
            std::os::unix::fs::symlink(dir.join("missing.toml"), &dangling).unwrap();
            assert!(saved().save(&dangling).is_err());
            assert!(OpenPositionState::load(&dangling).is_err());
            assert!(OpenPositionState::clear(&dangling).is_err());
            assert!(!dir.join("missing.toml").exists());

            let fifo = dir.join("state.fifo");
            let c = CString::new(fifo.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert!(OpenPositionState::load(&fifo).is_err());
            assert!(saved().save(&fifo).is_err());
            assert!(OpenPositionState::clear(&fifo).is_err());
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
