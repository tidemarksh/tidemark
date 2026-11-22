//! CMOS RTC (date and time only).

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Rtc {
    index: u8,
    status_b: u8,
}

fn to_bcd(v: u32) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

/// civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

impl Rtc {
    pub fn new() -> Rtc {
        Rtc {
            index: 0,
            status_b: 0x02,
        }
    }
    pub fn read(&mut self, port: u16, unix_s: u64) -> u8 {
        if port == 0x70 {
            return self.index;
        }
        let days = (unix_s / 86400) as i64;
        let secs = (unix_s % 86400) as u32;
        let (y, mo, d) = civil(days);
        let enc = |v: u32| {
            if self.status_b & 0x04 != 0 {
                v as u8
            } else {
                to_bcd(v)
            }
        };
        match self.index & 0x7f {
            0x00 => enc(secs % 60),
            0x02 => enc((secs / 60) % 60),
            0x04 => enc(secs / 3600),
            0x06 => enc(((days + 4).rem_euclid(7) + 1) as u32),
            0x07 => enc(d),
            0x08 => enc(mo),
            0x09 => enc((y % 100) as u32),
            0x32 => enc((y / 100) as u32),
            0x0a => 0x26,
            0x0b => self.status_b,
            0x0c => 0,
            0x0d => 0x80,
            _ => 0,
        }
    }
    pub fn write(&mut self, port: u16, v: u8) {
        if port == 0x70 {
            self.index = v;
            return;
        }
        if self.index & 0x7f == 0x0b {
            self.status_b = v & 0x7f | 0x02;
        }
    }
}
