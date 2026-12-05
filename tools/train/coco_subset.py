"""Fetch a random subset of COCO train2017 (CC-BY) without the whole 18 GB zip.

Reads the zip's central directory with HTTP range requests, then fetches the
chosen members in parallel. Output: OUT/<name>.jpg. Normal photos only; used as
training negatives / distillation inputs for S16.

    python -I tools/train/coco_subset.py OUT N [--seed 1] [--workers 16]
"""
import argparse, io, random, struct, sys, urllib.request, zipfile, zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

URL = "http://images.cocodataset.org/zips/train2017.zip"


def get(url, start, end):
    req = urllib.request.Request(url, headers={"Range": f"bytes={start}-{end}"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return r.read()


class RangeFile(io.RawIOBase):
    def __init__(self, url):
        req = urllib.request.Request(url, method="HEAD")
        with urllib.request.urlopen(req, timeout=60) as r:
            self.size = int(r.headers["Content-Length"])
        self.url, self.pos = url, 0

    def seekable(self):
        return True

    def readable(self):
        return True

    def seek(self, off, whence=0):
        self.pos = {0: off, 1: self.pos + off, 2: self.size + off}[whence]
        return self.pos

    def tell(self):
        return self.pos

    def read(self, n=-1):
        if n is None or n < 0:
            n = self.size - self.pos
        n = min(n, self.size - self.pos)
        if n <= 0:
            return b""
        b = get(self.url, self.pos, self.pos + n - 1)
        self.pos += len(b)
        return b


def fetch(info, out):
    dest = out / Path(info.filename).name
    if dest.exists():
        return 0
    # local header (30 bytes + name + extra) then data
    for attempt in range(4):
        try:
            hdr = get(URL, info.header_offset, info.header_offset + 29)
            nlen, xlen = struct.unpack("<HH", hdr[26:30])
            start = info.header_offset + 30 + nlen + xlen
            data = get(URL, start, start + info.compress_size - 1)
            if info.compress_type == zipfile.ZIP_DEFLATED:
                data = zlib.decompress(data, -15)
            dest.write_bytes(data)
            return len(data)
        except Exception as e:  # noqa: BLE001
            err = e
    print(f"fail {info.filename}: {err}", file=sys.stderr)
    return 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("n", type=int)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--workers", type=int, default=16)
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    zf = zipfile.ZipFile(RangeFile(URL))
    infos = [i for i in zf.infolist() if i.filename.endswith(".jpg")]
    random.Random(a.seed).shuffle(infos)
    pick = infos[: a.n]
    print(f"{len(infos)} in zip, fetching {len(pick)}", flush=True)
    done = 0
    with ThreadPoolExecutor(a.workers) as ex:
        for i, _ in enumerate(ex.map(lambda x: fetch(x, out), pick)):
            if (i + 1) % 1000 == 0:
                print(f"  {i + 1}", flush=True)
    print("done", flush=True)


if __name__ == "__main__":
    main()
