use std::fs::File;
#[cfg(not(unix))]
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::codec::{dolphin_skip_rate, predictor_is_promising, Codec, MAX_DECODE_POINTS};
use crate::crc::crc32;
use crate::Point;

pub const BLOCK_HEADER_BYTES: usize = 54;
pub const PAYLOAD_CRC_BYTES: usize = 4;
pub const BLOCK_RECORD_OVERHEAD: usize = BLOCK_HEADER_BYTES + PAYLOAD_CRC_BYTES;
pub const DOLPHIN_MIN_SKIP_RATE: f64 = 0.08;
pub const MAX_BLOCK_POINTS: u32 = MAX_DECODE_POINTS as u32;
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub enum Payload {
    Memory(Vec<u8>),
    File {
        file: Arc<File>,
        offset: u64,
        len: u32,
    },
}

impl Payload {
    pub fn len(&self) -> usize {
        match self {
            Self::Memory(b) => b.len(),
            Self::File { len, .. } => *len as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        let mut buf = Vec::new();
        buf.try_reserve_exact(self.len())
            .map_err(|e| format!("alloc: {e}"))?;
        match self {
            Self::Memory(b) => buf.extend_from_slice(b),
            Self::File { file, offset, len } => {
                buf.resize(*len as usize, 0);
                read_at(file, *offset, &mut buf)?;
            }
        }
        Ok(buf)
    }

    pub(crate) fn with_bytes<T>(&self, f: impl FnOnce(&[u8]) -> T) -> Result<T, String> {
        match self {
            Self::Memory(b) => Ok(f(b)),
            Self::File { .. } => Ok(f(&self.bytes()?)),
        }
    }
}

pub(crate) fn read_at(file: &File, offset: u64, buf: &mut [u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
            .map_err(|e| format!("read@{offset}: {e}"))
    }
    #[cfg(not(unix))]
    {
        let mut f = file.try_clone().map_err(|e| e.to_string())?;
        f.seek(SeekFrom::Start(offset))
            .and_then(|_| f.read_exact(buf))
            .map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub codec: Codec,
    pub count: u32,
    pub t_min: i64,
    pub t_max: i64,
    pub v_min: f64,
    pub v_max: f64,
    pub has_nan: bool,
    pub sum: Option<f64>,
    pub payload: Payload,
    pub payload_crc: Option<u32>,
}

fn summarize(pts: &[Point]) -> (i64, i64, f64, f64, bool, Option<f64>) {
    let (mut t0, mut t1) = (pts[0].ts, pts[0].ts);
    let (mut v0, mut v1) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut nan, mut fin, mut sum) = (false, true, 0.0f64);
    for p in pts {
        (t0, t1) = (t0.min(p.ts), t1.max(p.ts));
        if p.value.is_nan() {
            (nan, fin) = (true, false);
        } else {
            (v0, v1) = (v0.min(p.value), v1.max(p.value));
            if p.value.is_finite() {
                sum += p.value;
            } else {
                fin = false;
            }
        }
    }
    (t0, t1, v0, v1, nan, (fin && sum.is_finite()).then_some(sum))
}

impl Block {
    pub fn build(pts: &[Point]) -> Block {
        Self::build_with_gate::<true>(pts, predictor_is_promising)
    }

    pub(crate) fn build_with_gate<const OTHER_GATES: bool>(
        pts: &[Point],
        predictor_gate: impl FnOnce(&[Point]) -> bool,
    ) -> Block {
        assert!(!pts.is_empty(), "cannot build an empty block");
        let (t_min, t_max, v_min, v_max, has_nan, sum) = summarize(pts);
        let (mut best_c, mut best_sz, mut best) = (Codec::Raw, pts.len() * 16, None);
        let use_d = !OTHER_GATES || dolphin_skip_rate(pts) >= DOLPHIN_MIN_SKIP_RATE;
        let use_p = predictor_gate(pts);
        for c in Codec::CANDIDATES {
            let skip = (c == Codec::Dolphin && !use_d)
                || (c == Codec::Predictor && !use_p)
                || (OTHER_GATES
                    && c == Codec::Rle
                    && best_sz <= 1 + 11 * pts.len()
                    && pts
                        .windows(2)
                        .all(|w| w[0].value.to_bits() != w[1].value.to_bits()));
            if !skip {
                if let Some(b) = c.encode(pts).filter(|b| b.len() < best_sz) {
                    (best_sz, best_c, best) = (b.len(), c, Some(b));
                }
            }
        }
        let payload = Payload::Memory(best.unwrap_or_else(|| Codec::Raw.encode(pts).unwrap()));
        Block {
            codec: best_c,
            count: pts.len() as u32,
            t_min,
            t_max,
            v_min,
            v_max,
            has_nan,
            sum,
            payload,
            payload_crc: None,
        }
    }

    pub fn validate_meta(&self) -> Result<(), String> {
        let chk = |ok: bool, m: &str| if ok { Ok(()) } else { Err(m.into()) };
        let plen = self.payload.len();
        chk(self.count > 0, "block with zero points")?;
        chk(
            self.count <= MAX_BLOCK_POINTS && self.t_min <= self.t_max,
            "bad block bounds",
        )?;
        chk(plen > 0 && plen <= MAX_PAYLOAD_BYTES, "bad payload size")?;
        chk(
            !self.v_min.is_nan()
                && !self.v_max.is_nan()
                && (self.has_nan || self.v_min <= self.v_max),
            "bad values",
        )?;
        chk(self.sum.is_none_or(f64::is_finite), "non-finite sum")?;
        chk(
            self.codec != Codec::Raw || plen == (self.count as usize).saturating_mul(16),
            "raw size",
        )
    }

    pub fn decode(&self) -> Result<Vec<Point>, String> {
        self.validate_meta()?;
        self.payload.with_bytes(|b| self.decode_payload(b))?
    }

    fn decode_payload(&self, bytes: &[u8]) -> Result<Vec<Point>, String> {
        if self.payload_crc.is_some_and(|c| crc32(bytes) != c) {
            return Err("payload checksum mismatch".into());
        }
        let pts = self.codec.decode(bytes, self.count as usize)?;
        self.validate_decoded(&pts)?;
        Ok(pts)
    }

    pub(crate) fn validate_snapshot_payload(&self, bytes: &[u8]) -> Result<(), String> {
        let m = summarize(&self.decode_payload(bytes)?);
        let ok = (self.t_min, self.t_max, self.v_min, self.v_max, self.has_nan)
            == (m.0, m.1, m.2, m.3, m.4)
            && self.sum.map(f64::to_bits) == m.5.map(f64::to_bits);
        if ok {
            Ok(())
        } else {
            Err("block metadata mismatch".into())
        }
    }

    pub(crate) fn refresh_v1_metadata(&mut self) -> Result<(), String> {
        (
            self.t_min,
            self.t_max,
            self.v_min,
            self.v_max,
            self.has_nan,
            self.sum,
        ) = summarize(&self.decode()?);
        Ok(())
    }

    pub fn validate_decoded(&self, pts: &[Point]) -> Result<(), String> {
        if pts.len() != self.count as usize {
            return Err("point count mismatch".into());
        }
        let bnd = !self.has_nan || self.v_min <= self.v_max;
        for (i, p) in pts.iter().enumerate() {
            if (i > 0 && p.ts <= pts[i - 1].ts) || p.ts < self.t_min || p.ts > self.t_max {
                return Err("bad point timestamp".into());
            }
            if p.value.is_nan() && !self.has_nan {
                return Err("unexpected NaN".into());
            }
            if !p.value.is_nan() && bnd && (p.value < self.v_min || p.value > self.v_max) {
                return Err("point out of bounds".into());
            }
        }
        Ok(())
    }

    pub fn stored_bytes(&self) -> usize {
        BLOCK_RECORD_OVERHEAD + self.payload.len()
    }
    pub fn raw_bytes(&self) -> u64 {
        u64::from(self.count) * 16
    }
}
