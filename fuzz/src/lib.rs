//! Shared targets for the deterministic smoke suite and libFuzzer.
use shrunk::{Codec, Db, Point, Query};
use std::{fs, path::Path};

pub const MAX_INPUT: usize = 4096;
const MAX_POINTS: usize = 32;

pub fn codec_decode(data: &[u8]) {
    let [codec, count, payload @ ..] = data else {
        return;
    };
    if data.len() <= MAX_INPUT {
        let codec = Codec::ALL[*codec as usize % Codec::ALL.len()];
        let count = *count as usize;
        if let Ok(points) = codec.decode(payload, count) {
            assert_eq!(points.len(), count);
        }
    }
}

fn samples(data: &[u8]) -> Vec<Point> {
    data.as_chunks::<16>()
        .0
        .iter()
        .take(MAX_POINTS)
        .map(|b| {
            Point::new(
                i64::from_le_bytes(b[..8].try_into().unwrap()),
                f64::from_bits(u64::from_le_bytes(b[8..].try_into().unwrap())),
            )
        })
        .collect()
}

pub fn codec_roundtrip(data: &[u8]) {
    let mut points = samples(data);
    points.sort_unstable_by_key(|p| p.ts);
    points.dedup_by_key(|p| p.ts);
    for codec in Codec::ALL {
        if let Some(bytes) = codec.encode(&points) {
            assert_eq!(
                codec.decode(&bytes, points.len()).unwrap(),
                points,
                "{codec:?}"
            );
        }
    }
}

pub fn snapshot(data: &[u8], dir: &Path) {
    if data.len() > MAX_INPUT {
        return;
    }
    let path = dir.join("snapshot");
    fs::write(&path, data).unwrap();
    // Open validates the payload of each block. Avoid collecting a second,
    // potentially much larger copy of all series from a compact snapshot.
    if let Ok(db) = Db::open(&path) {
        assert!((1..=shrunk::FORMAT_VERSION).contains(&db.format_version()));
        assert!(db.series_names().windows(2).all(|pair| pair[0] < pair[1]));
    }
}

pub fn wal_recovery(data: &[u8], dir: &Path) {
    let [cut_lo, cut_hi, batch, rest @ ..] = data else {
        return;
    };
    let path = dir.join("trace");
    let wal = dir.join("trace.wal");
    let mut points = samples(rest);
    points.sort_unstable_by_key(|p| p.ts);
    points.dedup_by_key(|p| p.ts);
    let mut writer = Db::open_rw_with_block_size(&path, 8).unwrap();
    let mut ends = Vec::new();
    let mut count = 0;
    for chunk in points.chunks(1 + *batch as usize % 8) {
        writer.append("trace", chunk).unwrap();
        count += chunk.len();
        ends.push((fs::metadata(&wal).unwrap().len(), count));
    }
    drop(writer);
    let original = fs::read(&wal).unwrap();
    let cut = usize::from(u16::from_le_bytes([*cut_lo, *cut_hi])) % (original.len() + 1);
    fs::write(&wal, &original[..cut]).unwrap();
    let intact = ends
        .iter()
        .take_while(|(end, _)| *end <= cut as u64)
        .last()
        .map_or(0, |(_, n)| *n);
    let expected = &points[..intact];
    let check = |db: Db| {
        assert_eq!(db.point_count() as usize, expected.len());
        if !expected.is_empty() {
            assert_eq!(
                db.query(&Query::new("trace", i64::MIN, i64::MAX))
                    .unwrap()
                    .points,
                expected
            );
        }
    };
    check(Db::open(&path).unwrap());
    assert_eq!(fs::read(&wal).unwrap(), &original[..cut]);
    check(Db::open_rw_with_block_size(&path, 8).unwrap());
    check(Db::open(&path).unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke() {
        let mut data = Vec::new();
        for (i, bits) in [
            (-15_i64, (-0.0f64).to_bits()),
            (-1, 0),
            (9, f64::INFINITY.to_bits()),
            (11, 0x7ff8_0000_0000_1234),
            (12, f64::NEG_INFINITY.to_bits()),
        ] {
            data.extend(i.to_le_bytes());
            data.extend(bits.to_le_bytes());
        }
        codec_roundtrip(&data);
        for codec in Codec::ALL {
            if let Some(bytes) = codec.encode(&samples(&data)) {
                let mut input = vec![codec as u8, 5];
                input.extend(bytes);
                for len in 2..=input.len() {
                    codec_decode(&input[..len]);
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::with_block_size(3);
        db.write_many("v3", &samples(&data)).unwrap();
        let v3 = dir.path().join("v3");
        db.save(&v3).unwrap();
        for bytes in [
            include_bytes!("../../tests/fixtures/v1.shrunk").as_slice(),
            include_bytes!("../../tests/fixtures/v2.shrunk").as_slice(),
            &fs::read(&v3).unwrap(),
        ] {
            for len in [0, 8, bytes.len() / 2, bytes.len() - 1, bytes.len()] {
                snapshot(&bytes[..len], dir.path());
            }
        }
        for cut in [0_u16, 4, 15, 16, 20, 27, 55, 160, u16::MAX] {
            let mut input = cut.to_le_bytes().to_vec();
            input.push(1);
            input.extend(&data);
            wal_recovery(&input, tempfile::tempdir().unwrap().path());
        }
    }
}
