//! Block codecs: Raw, Gorilla, Delta, Rle, GorillaRle, Dolphin, Predictor.

use std::cell::RefCell;

use crate::bits::{BitReader, BitWriter};
use crate::Point;

pub(crate) const MAX_DECODE_POINTS: usize = 1_048_576;
pub const PREDICTOR_SAMPLE_POINTS: usize = 128;
const PRED_SIZE: usize = 1 << 12;
pub const PREDICTOR_SCRATCH_BYTES: usize = 2 * PRED_SIZE * std::mem::size_of::<u64>();
const I64_LIMIT: f64 = 9_223_372_036_854_775_808.0;

fn try_vec<T>(cap: usize) -> Result<Vec<T>, String> {
    let mut v = Vec::new();
    v.try_reserve_exact(cap)
        .map_err(|e| format!("alloc {cap}: {e}"))?;
    Ok(v)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Codec {
    Raw = 0,
    Gorilla = 1,
    Delta = 2,
    Rle = 3,
    GorillaRle = 4,
    Dolphin = 5,
    Predictor = 6,
}

impl Codec {
    pub const ALL: [Codec; 7] = [
        Self::Raw,
        Self::Gorilla,
        Self::Delta,
        Self::Rle,
        Self::GorillaRle,
        Self::Dolphin,
        Self::Predictor,
    ];
    pub const CANDIDATES: [Codec; 6] = [
        Self::GorillaRle,
        Self::Dolphin,
        Self::Predictor,
        Self::Gorilla,
        Self::Delta,
        Self::Rle,
    ];

    pub fn from_u8(v: u8) -> Option<Codec> {
        Self::ALL.get(v as usize).copied()
    }

    pub fn name(self) -> &'static str {
        const NAMES: [&str; 7] = [
            "raw",
            "gorilla",
            "delta-varint",
            "rle",
            "gorilla-rle",
            "dolphin",
            "predictor",
        ];
        NAMES[self as usize]
    }

    pub fn encode(self, pts: &[Point]) -> Option<Vec<u8>> {
        if pts.is_empty() {
            return None;
        }
        Some(match self {
            Self::Raw => raw_enc(pts),
            Self::Gorilla => gorilla_enc(pts),
            Self::Delta => return delta_enc(pts),
            Self::Rle => rle_enc(pts),
            Self::GorillaRle => gr_enc(pts, optimal_xor(pts).as_deref()),
            Self::Dolphin => dolphin_enc(pts),
            Self::Predictor => pred_enc(pts),
        })
    }

    pub fn decode(self, b: &[u8], n: usize) -> Result<Vec<Point>, String> {
        if n == 0 {
            return if b.is_empty() {
                Ok(Vec::new())
            } else {
                Err("non-empty zero".into())
            };
        }
        if n > MAX_DECODE_POINTS {
            return Err("count exceeds limit".into());
        }
        match self {
            Self::Raw => raw_dec(b, n),
            Self::Gorilla => gorilla_dec(b, n),
            Self::Delta => delta_dec(b, n),
            Self::Rle => rle_dec(b, n),
            Self::GorillaRle => {
                let mut w = None;
                dec_framed(b, n, |r, p| dec_xor(r, p, &mut w, false))
            }
            Self::Dolphin => {
                let mut w = None;
                dec_framed(b, n, |r, p| dec_xor(r, p, &mut w, true))
            }
            Self::Predictor => with_pred(|f, d| pred_dec(b, n, f, d)),
        }
    }
}

fn raw_enc(pts: &[Point]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pts.len() * 16);
    for p in pts {
        out.extend_from_slice(&p.ts.to_le_bytes());
        out.extend_from_slice(&p.value.to_bits().to_le_bytes());
    }
    out
}

fn raw_dec(bytes: &[u8], n: usize) -> Result<Vec<Point>, String> {
    if Some(bytes.len()) != n.checked_mul(16) {
        return Err("raw size mismatch".into());
    }
    let mut out = try_vec(n)?;
    for c in bytes.as_chunks::<16>().0 {
        out.push(Point {
            ts: i64::from_le_bytes(c[..8].try_into().unwrap()),
            value: f64::from_bits(u64::from_le_bytes(c[8..].try_into().unwrap())),
        });
    }
    Ok(out)
}

fn gorilla_enc(pts: &[Point]) -> Vec<u8> {
    let mut w = BitWriter::new();
    let (mut pts0, mut pd, mut pb, mut win) = (pts[0].ts, 0i64, pts[0].value.to_bits(), None);
    w.write_bits(pts0 as u64, 64);
    w.write_bits(pb, 64);
    for (i, p) in pts.iter().enumerate().skip(1) {
        let d = p.ts.wrapping_sub(pts0);
        if i == 1 {
            w.write_signed(d, 64);
        } else {
            let dod = d.wrapping_sub(pd);
            let (tag, tb, sb) = match dod {
                0 => (0, 1, 0),
                -64..=63 => (0b10, 2, 7),
                -256..=255 => (0b110, 3, 9),
                -2048..=2047 => (0b1110, 4, 12),
                _ => (0b1111, 4, 64),
            };
            w.write_bits(tag, tb);
            if sb > 0 {
                w.write_signed(dod, sb);
            }
        }
        (pd, pts0) = (d, p.ts);
        let b = p.value.to_bits();
        enc_xor(&mut w, pb, b, &mut win, None, false);
        pb = b;
    }
    w.finish()
}

fn enc_xor(
    w: &mut BitWriter,
    prev: u64,
    bits: u64,
    win: &mut Option<(u32, u32)>,
    force: Option<bool>,
    dolphin: bool,
) {
    let xor = prev ^ bits;
    if xor == 0 {
        w.write_bit(false);
        return;
    }
    w.write_bit(true);
    let (lz, tz) = (xor.leading_zeros().min(31), xor.trailing_zeros());
    let width = 64 - lz - tz;
    let greedy = win.is_some_and(|(plz, ptz)| {
        lz >= plz && tz >= ptz && (dolphin || 64 - plz - ptz <= 11 + width)
    });
    if force.map_or(greedy, |new| !new) {
        let (plz, ptz) = win.unwrap();
        w.write_bit(false);
        w.write_bits(xor >> ptz, 64 - plz - ptz);
    } else if dolphin && lz == 0 && (xor >> 62) != 0 && ((xor >> 55) & 0x7f) == 0 {
        let skip = 55u32.saturating_sub(tz);
        w.write_bits(0b11, 2);
        w.write_bits(xor >> 62, 2);
        w.write_bits(skip as u64, 6);
        if skip > 0 {
            w.write_bits((xor >> tz) & ((1u64 << skip) - 1), skip);
        }
        *win = Some((9, 55 - skip));
    } else {
        w.write_bits(if dolphin { 0b10 } else { 1 }, if dolphin { 2 } else { 1 });
        w.write_bits(lz as u64, 5);
        w.write_bits((width - 1) as u64, 6);
        w.write_bits(xor >> tz, width);
        *win = Some((lz, tz));
    }
}

fn dec_xor(
    r: &mut BitReader,
    prev: u64,
    win: &mut Option<(u32, u32)>,
    dolphin: bool,
) -> Result<u64, String> {
    if !r.read_bit() {
        return Ok(prev);
    }
    if !r.read_bit() {
        let (lz, tz) = win.ok_or("reused empty window")?;
        return Ok(prev ^ (r.read_bits(64 - lz - tz) << tz));
    }
    if dolphin && r.read_bit() {
        let (prefix, skip) = (r.read_bits(2), r.read_bits(6) as u32);
        if skip > 55 {
            return Err("dolphin: invalid skip".into());
        }
        let payload = if skip == 0 { 0 } else { r.read_bits(skip) };
        let tz = 55 - skip;
        *win = Some((9, tz));
        return Ok(prev ^ ((prefix << 62) | (payload << tz)));
    }
    let (lz, width) = (r.read_bits(5) as u32, r.read_bits(6) as u32 + 1);
    if lz + width > 64 {
        return Err("invalid xor window".into());
    }
    let tz = 64 - lz - width;
    *win = Some((lz, tz));
    Ok(prev ^ (r.read_bits(width) << tz))
}

fn optimal_xor(pts: &[Point]) -> Option<Vec<bool>> {
    if pts.len() > 2048 {
        return None;
    }
    let (mut st, mut next, mut steps) =
        (vec![(None::<(u32, u32)>, 0usize)], Vec::new(), Vec::new());
    for i in 1..pts.len() {
        let xor = pts[i - 1].value.to_bits() ^ pts[i].value.to_bits();
        if xor == 0 {
            continue;
        }
        let (lz, tz) = (xor.leading_zeros().min(31), xor.trailing_zeros());
        let tight = (lz, tz);
        let &(pred, best) = st.iter().min_by_key(|s| s.1)?;
        let fresh = best + 13 + (64 - lz - tz) as usize;
        next.clear();
        for &(w, c) in &st {
            if let Some((plz, ptz)) = w.filter(|&(a, b)| lz >= a && tz >= b) {
                next.push((w, c + 2 + (64 - plz - ptz) as usize));
            }
        }
        let mut won = false;
        if let Some(s) = next.iter_mut().find(|s| s.0 == Some(tight)) {
            if fresh < s.1 {
                (s.1, won) = (fresh, true);
            }
        } else {
            next.push((Some(tight), fresh));
            won = true;
        }
        std::mem::swap(&mut st, &mut next);
        steps.push((i, tight, pred, won));
    }
    let mut cur = st.iter().min_by_key(|s| s.1)?.0;
    let mut out = vec![false; pts.len()];
    for &(pt, tgt, pred, won) in steps.iter().rev() {
        if cur == Some(tgt) && won {
            (out[pt], cur) = (true, pred);
        }
    }
    Some(out)
}

fn gorilla_dec(bytes: &[u8], n: usize) -> Result<Vec<Point>, String> {
    let mut r = BitReader::new(bytes);
    let (ts0, v0) = (r.read_bits(64) as i64, r.read_bits(64));
    let mut out = try_vec(n)?;
    out.push(Point {
        ts: ts0,
        value: f64::from_bits(v0),
    });
    if n > 1 {
        let mut pd = r.read_signed(64);
        let (mut ts, mut pb, mut win) = (ts0.wrapping_add(pd), v0, None);
        for i in 1..n {
            if i >= 2 {
                let dod = if !r.read_bit() {
                    0
                } else if !r.read_bit() {
                    r.read_signed(7)
                } else if !r.read_bit() {
                    r.read_signed(9)
                } else if !r.read_bit() {
                    r.read_signed(12)
                } else {
                    r.read_signed(64)
                };
                pd = pd.wrapping_add(dod);
                ts = ts.wrapping_add(pd);
            }
            pb = dec_xor(&mut r, pb, &mut win, false)?;
            out.push(Point {
                ts,
                value: f64::from_bits(pb),
            });
        }
    }
    check_pad(&r, bytes.len())?;
    Ok(out)
}

fn check_pad(r: &BitReader<'_>, len: usize) -> Result<(), String> {
    let tot = len.checked_mul(8).ok_or("size overflow")?;
    let used = r.bits_consumed();
    if r.overrun() || used > tot {
        return Err("truncated bitstream".into());
    }
    let pad = tot - used;
    if pad >= 8 {
        return Err("trailing bytes".into());
    }
    if pad > 0 && r.buf[len - 1] & ((1u8 << pad) - 1) != 0 {
        return Err("nonzero pad".into());
    }
    Ok(())
}

fn enc_ts_rle(pts: &[Point], out: &mut Vec<u8>) {
    put_sv(out, pts[0].ts);
    if pts.len() < 2 {
        return;
    }
    let (mut prev_ts, mut pd) = (pts[1].ts, pts[1].ts.wrapping_sub(pts[0].ts));
    put_sv(out, pd);
    let (mut runs, mut last_dod, mut rlen) = (Vec::new(), 0i64, 0u64);
    for p in &pts[2..] {
        let d = p.ts.wrapping_sub(prev_ts);
        let dod = d.wrapping_sub(pd);
        if dod != last_dod && rlen != 0 {
            runs.push((last_dod, rlen));
            rlen = 0;
        }
        (last_dod, rlen, pd, prev_ts) = (dod, rlen + 1, d, p.ts);
    }
    let last = (rlen != 0).then_some((last_dod, rlen));
    put_uvarint(out, runs.len() as u64 + u64::from(last.is_some()));
    for (dod, len) in runs.into_iter().chain(last) {
        put_sv(out, dod);
        put_uvarint(out, len);
    }
}

fn dec_ts_rle(b: &[u8], pos: &mut usize, n: usize) -> Result<Vec<i64>, String> {
    let ts0 = get_sv(b, pos)?;
    let mut out = try_vec(n)?;
    out.push(ts0);
    if n >= 2 {
        let mut pd = get_sv(b, pos)?;
        let mut ts = ts0.wrapping_add(pd);
        out.push(ts);
        let runs = get_uvarint(b, pos)?;
        if runs > (n - 2) as u64 {
            return Err("too many ts runs".into());
        }
        for _ in 0..runs {
            let (dod, len) = (get_sv(b, pos)?, get_uvarint(b, pos)?);
            if len == 0 || len > (n - out.len()) as u64 {
                return Err("ts run overflow".into());
            }
            for _ in 0..len {
                pd = pd.wrapping_add(dod);
                ts = ts.wrapping_add(pd);
                out.push(ts);
            }
        }
        if out.len() != n {
            return Err("ts count mismatch".into());
        }
    }
    Ok(out)
}

fn enc_framed(pts: &[Point], f: impl FnOnce(&mut BitWriter, u64)) -> Vec<u8> {
    let mut out = Vec::new();
    enc_ts_rle(pts, &mut out);
    let mut w = BitWriter::new();
    let first = pts[0].value.to_bits();
    w.write_bits(first, 64);
    f(&mut w, first);
    out.extend_from_slice(&w.finish());
    out
}

fn dec_framed(
    b: &[u8],
    n: usize,
    mut step: impl FnMut(&mut BitReader<'_>, u64) -> Result<u64, String>,
) -> Result<Vec<Point>, String> {
    let mut pos = 0;
    let tss = dec_ts_rle(b, &mut pos, n)?;
    if pos >= b.len() {
        return Err("missing value stream".into());
    }
    let mut r = BitReader::new(&b[pos..]);
    let mut prev = r.read_bits(64);
    let mut out = try_vec(n)?;
    out.push(Point {
        ts: tss[0],
        value: f64::from_bits(prev),
    });
    for &ts in &tss[1..] {
        prev = step(&mut r, prev)?;
        out.push(Point {
            ts,
            value: f64::from_bits(prev),
        });
    }
    check_pad(&r, b.len() - pos)?;
    Ok(out)
}

fn gr_enc(pts: &[Point], choices: Option<&[bool]>) -> Vec<u8> {
    enc_framed(pts, |w, mut prev| {
        let mut win = None;
        for (i, p) in pts.iter().enumerate().skip(1) {
            let b = p.value.to_bits();
            enc_xor(w, prev, b, &mut win, choices.map(|c| c[i]), false);
            prev = b;
        }
    })
}

pub(crate) fn dolphin_skip_rate(pts: &[Point]) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    let hits = pts
        .windows(2)
        .filter(|w| {
            let x = w[0].value.to_bits() ^ w[1].value.to_bits();
            x != 0 && x.leading_zeros() == 0 && (x >> 62) != 0 && ((x >> 55) & 0x7f) == 0
        })
        .count();
    hits as f64 / (pts.len() - 1) as f64
}

fn dolphin_enc(pts: &[Point]) -> Vec<u8> {
    enc_framed(pts, |w, mut prev| {
        let mut win = None;
        for p in &pts[1..] {
            let b = p.value.to_bits();
            enc_xor(w, prev, b, &mut win, None, true);
            prev = b;
        }
    })
}

pub(crate) fn predictor_is_promising(pts: &[Point]) -> bool {
    let n = pts.len().min(PREDICTOR_SAMPLE_POINTS);
    n >= 8 && {
        let (predictor, greedy_gr) = predictor_sample_sizes(&pts[..n]);
        predictor < greedy_gr
    }
}

pub(crate) fn predictor_sample_sizes(sample: &[Point]) -> (usize, usize) {
    (pred_enc(sample).len(), gr_enc(sample, None).len())
}

fn with_pred<T>(run: impl FnOnce(&mut [u64], &mut [u64]) -> T) -> T {
    thread_local! { static TABLES: RefCell<Vec<u64>> = RefCell::new(vec![0; 2 * PRED_SIZE]); }
    TABLES.with_borrow_mut(|t| {
        t.fill(0);
        let (f, d) = t.split_at_mut(PRED_SIZE);
        run(f, d)
    })
}

struct Pred<'a> {
    fcm: &'a mut [u64],
    dfcm: &'a mut [u64],
    ld: u64,
}
impl<'a> Pred<'a> {
    fn idx(b: u64) -> usize {
        ((b >> 52) as usize) & (PRED_SIZE - 1)
    }
    fn get(&self, prev: u64) -> (u64, u64, usize, usize) {
        let (fi, di) = (Self::idx(prev), Self::idx(self.ld));
        (
            if self.fcm[fi] == 0 {
                prev
            } else {
                self.fcm[fi]
            },
            prev.wrapping_add(self.dfcm[di]),
            fi,
            di,
        )
    }
    fn set(&mut self, prev: u64, act: u64, fi: usize, di: usize) {
        self.ld = act.wrapping_sub(prev);
        (self.fcm[fi], self.dfcm[di]) = (act, self.ld);
    }
}

fn pred_enc(pts: &[Point]) -> Vec<u8> {
    with_pred(|fcm, dfcm| {
        let mut p = Pred { fcm, dfcm, ld: 0 };
        enc_framed(pts, |w, mut prev| {
            let mut win = None;
            for pt in &pts[1..] {
                let act = pt.value.to_bits();
                let (fp, dp, fi, di) = p.get(prev);
                let use_d = (dp ^ act).leading_zeros() > (fp ^ act).leading_zeros();
                w.write_bit(use_d);
                enc_xor(w, if use_d { dp } else { fp }, act, &mut win, None, false);
                p.set(prev, act, fi, di);
                prev = act;
            }
        })
    })
}

fn pred_dec(b: &[u8], n: usize, fcm: &mut [u64], dfcm: &mut [u64]) -> Result<Vec<Point>, String> {
    let (mut p, mut win) = (Pred { fcm, dfcm, ld: 0 }, None);
    dec_framed(b, n, |r, prev| {
        let (fp, dp, fi, di) = p.get(prev);
        let pred = if r.read_bit() { dp } else { fp };
        let act = dec_xor(r, pred, &mut win, false)?;
        p.set(prev, act, fi, di);
        Ok(act)
    })
}

fn delta_enc(pts: &[Point]) -> Option<Vec<u8>> {
    let mut ints = Vec::with_capacity(pts.len());
    for p in pts {
        if !p.value.is_finite()
            || p.value.fract() != 0.0
            || !(-I64_LIMIT..I64_LIMIT).contains(&p.value)
            || p.value.to_bits() == (-0.0f64).to_bits()
        {
            return None;
        }
        ints.push(p.value as i64);
    }
    let mut out = Vec::new();
    put_sv(&mut out, pts[0].ts);
    put_sv(&mut out, ints[0]);
    for i in 1..pts.len() {
        put_sv(&mut out, pts[i].ts.wrapping_sub(pts[i - 1].ts));
        put_sv(&mut out, ints[i].wrapping_sub(ints[i - 1]));
    }
    Some(out)
}

fn delta_dec(b: &[u8], n: usize) -> Result<Vec<Point>, String> {
    let mut pos = 0;
    let (mut ts, mut val) = (get_sv(b, &mut pos)?, get_sv(b, &mut pos)?);
    let mut out = try_vec(n)?;
    out.push(Point {
        ts,
        value: val as f64,
    });
    for _ in 1..n {
        ts = ts.wrapping_add(get_sv(b, &mut pos)?);
        val = val.wrapping_add(get_sv(b, &mut pos)?);
        out.push(Point {
            ts,
            value: val as f64,
        });
    }
    if pos != b.len() {
        return Err("delta: trailing bytes".into());
    }
    Ok(out)
}

fn zigzag(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}
fn unzigzag(u: u64) -> i64 {
    ((u >> 1) as i64) ^ -((u & 1) as i64)
}
fn put_sv(out: &mut Vec<u8>, v: i64) {
    put_uvarint(out, zigzag(v));
}
fn get_sv(b: &[u8], pos: &mut usize) -> Result<i64, String> {
    get_uvarint(b, pos).map(unzigzag)
}

fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_uvarint(b: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    for i in 0..10 {
        let &byte = b.get(*pos).ok_or("varint truncated")?;
        *pos += 1;
        if i == 9 && byte > 1 {
            return Err("varint overflow".into());
        }
        v |= ((byte & 0x7f) as u64) << (i * 7);
        if byte & 0x80 == 0 {
            return if i > 0 && byte == 0 {
                Err("non-minimal varint".into())
            } else {
                Ok(v)
            };
        }
    }
    Err("varint overflow".into())
}

fn rle_enc(pts: &[Point]) -> Vec<u8> {
    let (mut runs, mut i) = (Vec::new(), 0);
    while i < pts.len() {
        let (st, bits) = (pts[i].ts, pts[i].value.to_bits());
        let step = pts.get(i + 1).map_or(0, |n| n.ts.wrapping_sub(st));
        let mut j = i + 1;
        while j < pts.len()
            && pts[j].value.to_bits() == bits
            && pts[j].ts.wrapping_sub(pts[j - 1].ts) == step
        {
            j += 1;
        }
        runs.push((st, step, (j - i) as u64, bits));
        i = j;
    }
    let (mut out, mut prev) = (Vec::new(), 0i64);
    put_uvarint(&mut out, runs.len() as u64);
    for (st, step, len, bits) in runs {
        put_sv(&mut out, st.wrapping_sub(prev));
        prev = st;
        put_sv(&mut out, step);
        put_uvarint(&mut out, len);
        out.extend_from_slice(&bits.to_le_bytes());
    }
    out
}

fn rle_dec(b: &[u8], n: usize) -> Result<Vec<Point>, String> {
    let mut pos = 0;
    let rcnt = get_uvarint(b, &mut pos)?;
    if rcnt > n as u64 {
        return Err("rle: too many runs".into());
    }
    let (mut out, mut prev) = (try_vec(n)?, 0i64);
    for _ in 0..rcnt {
        prev = prev.wrapping_add(get_sv(b, &mut pos)?);
        let (step, len) = (get_sv(b, &mut pos)?, get_uvarint(b, &mut pos)?);
        let vb = b.get(pos..pos.saturating_add(8)).ok_or("rle: truncated")?;
        pos += 8;
        let value = f64::from_bits(u64::from_le_bytes(vb.try_into().unwrap()));
        if len > n.checked_sub(out.len()).ok_or("rle: overflow")? as u64 {
            return Err("rle: runs exceed count".into());
        }
        for k in 0..len as usize {
            out.push(Point {
                ts: prev.wrapping_add((k as i64).wrapping_mul(step)),
                value,
            });
        }
    }
    if out.len() != n || pos != b.len() {
        return Err("rle: mismatch".into());
    }
    Ok(out)
}

#[cfg(kani)]
#[path = "codec_verification.rs"]
mod verification;
