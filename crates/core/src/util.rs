//! 时间与 ID 小工具（不引 chrono）。

use std::sync::atomic::{AtomicU64, Ordering};

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// 秒级时间戳 → `YYYY-MM-DDTHH:MM:SSZ`（UTC）
pub fn iso(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let rem = ts.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn date(ts: i64) -> String {
    iso(ts)[..10].to_string()
}

// Howard Hinnant 的 civil_from_days
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// 16 位十六进制随机 ID（时间 + 计数 + 进程号混合，足够当会话/任务 ID，不用于安全场景）
pub fn gen_id(prefix: &str) -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut x = t ^ c.wrapping_mul(0x9E3779B97F4A7C15) ^ ((std::process::id() as u64) << 32);
    x ^= x >> 31;
    x = x.wrapping_mul(0x7fb5d329728ea185);
    x ^= x >> 27;
    format!("{prefix}{:016x}", x)[..prefix.len() + 12].to_string()
}

/// 安全随机字节（读 /dev/urandom，失败回退到 gen_id）
pub fn random_hex(bytes: usize) -> String {
    use std::io::Read;
    let mut buf = vec![0u8; bytes];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_ok() {
        return buf.iter().map(|b| format!("{b:02x}")).collect();
    }
    (0..bytes.div_ceil(6)).map(|_| gen_id("")).collect::<String>()[..bytes * 2].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn iso_known() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(gen_id("s_").len(), 14);
        assert_ne!(gen_id("a"), gen_id("a"));
        assert_eq!(random_hex(16).len(), 32);
    }
}
