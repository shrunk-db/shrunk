"""Create small initial libFuzzer corpora from repository fixtures and samples."""
from pathlib import Path
from struct import pack

root = Path(__file__).resolve().parent
def seed(target, name, data):
    path = root / "corpus" / target
    path.mkdir(parents=True, exist_ok=True)
    (path / name).write_bytes(data)

for version in (1, 2):
    name = f"v{version}.shrunk"
    seed("snapshot", name, (root.parent / "tests" / "fixtures" / name).read_bytes())

values = (0, 1 << 63, 0x3ff0000000000000, 0x7ff8000000000001,
          0x7ff0000000000000, 0xfff0000000000000)
points = b"".join(pack("<qQ", index - 3, bits) for index, bits in enumerate(values))
seed("codec_roundtrip", "ieee", points)
seed("codec_decode", "raw", bytes([0, len(values)]) + points)
for cut in (0, 15, 16, 53, 99, 155):
    seed("wal_recovery", f"prefix-{cut}", pack("<HB", cut, 1) + points)
