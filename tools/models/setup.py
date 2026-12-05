"""Fetch, convert and install the runtime + models into models/ (git-ignored).

Usage (repo root):
  py -m venv tools/.venv
  tools/.venv/Scripts/python -m pip install -r tools/models/requirements.txt
  tools/.venv/Scripts/python -I tools/models/setup.py [--gantman-dir DIR]

1. GantMan nsfw_model 1.2.0 (MIT): downloads mobilenet_v2_140_224.1.zip
   (100 MB) from its GitHub release, checks SHA-256, converts to ONNX.
   --gantman-dir skips the download (an already unzipped copy).
2. NudeNet 3.4.2 320n detector (AGPL-3.0, see models/MODELS.md): taken from
   the PyPI wheel (`pip download nudenet==3.4.2 --no-deps`), SHA-256 checked.
3. OpenNSFW2 checker (S16; weights BSD-2-Clause, Keras port MIT): weights
   from the bhky/opennsfw2 v0.1.0 GitHub release, SHA-256 checked, model code
   from `pip install --no-deps opennsfw2==0.19.0`, converted to ONNX
   (models/nsfw_checker.onnx). quantize.py makes the shipped int8.
4. ONNX Runtime 1.24.4 DirectML build (MIT): onnxruntime.dll + DirectML.dll
   copied from the onnxruntime-directml package installed in this venv.
Downloads go to tools/models/downloads/ (git-ignored).
"""
import argparse
import hashlib
import os
import shutil
import subprocess
import sys
import urllib.request
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
MODELS = os.path.join(ROOT, "models")
DL = os.path.join(HERE, "downloads")

GANTMAN_URL = "https://github.com/GantMan/nsfw_model/releases/download/1.2.0/mobilenet_v2_140_224.1.zip"
GANTMAN_ZIP_SHA = "22c0892695929639c16ea302996b8f64df9c52e7a6c1d874c1de1047bfe109f7"
OPENNSFW2_URL = "https://github.com/bhky/opennsfw2/releases/download/v0.1.0/open_nsfw_weights.h5"
OPENNSFW2_SHA = "14ca261f48bdd88c1eecba96a761bd1579b523adae1b749b0a4ffd8b7ed8babe"
NUDENET_SHA = "c15d8273adad2d0a92f014cc69ab2d6c311a06777a55545f2c4eb46f51911f0f"


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def check(path, want):
    got = sha256(path)
    if got != want:
        raise SystemExit(f"SHA-256 mismatch for {path}:\n  got  {got}\n  want {want}")


def gantman(src_dir):
    if not src_dir:
        os.makedirs(DL, exist_ok=True)
        z = os.path.join(DL, "mobilenet_v2_140_224.1.zip")
        if not os.path.isfile(z):
            print(f"downloading {GANTMAN_URL} (100 MB)")
            urllib.request.urlretrieve(GANTMAN_URL, z)
        check(z, GANTMAN_ZIP_SHA)
        out = os.path.join(DL, "gantman")
        with zipfile.ZipFile(z) as f:
            f.extractall(out)
        src_dir = os.path.join(out, "mobilenet_v2_140_224")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "convert_gantman.py"), src_dir], check=True)


def nudenet():
    os.makedirs(DL, exist_ok=True)
    whl = os.path.join(DL, "nudenet-3.4.2-py3-none-any.whl")
    if not os.path.isfile(whl):
        subprocess.run([sys.executable, "-m", "pip", "download", "nudenet==3.4.2", "--no-deps",
                        "-d", DL, "-q"], check=True)
    dst = os.path.join(MODELS, "nudenet_320n.onnx")
    with zipfile.ZipFile(whl) as f, open(dst, "wb") as o:
        o.write(f.read("nudenet/320n.onnx"))
    check(dst, NUDENET_SHA)
    print(f"detector: {dst}")


def checker():
    os.makedirs(DL, exist_ok=True)
    h5 = os.path.join(DL, "open_nsfw_weights.h5")
    if not os.path.isfile(h5):
        print(f"downloading {OPENNSFW2_URL} (24 MB)")
        urllib.request.urlretrieve(OPENNSFW2_URL, h5)
    check(h5, OPENNSFW2_SHA)
    subprocess.run([sys.executable, "-m", "pip", "install", "-q", "--no-deps", "opennsfw2==0.19.0"], check=True)
    dst = os.path.join(MODELS, "nsfw_checker.onnx")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "convert_opennsfw2.py"), h5, dst], check=True)
    print(f"checker: {dst}")


def runtime():
    import onnxruntime
    capi = os.path.join(os.path.dirname(onnxruntime.__file__), "capi")
    for name in ("onnxruntime.dll", "DirectML.dll"):
        shutil.copy2(os.path.join(capi, name), os.path.join(MODELS, name))
        print(f"runtime: {name} (onnxruntime-directml {onnxruntime.__version__}) sha256 {sha256(os.path.join(MODELS, name))}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gantman-dir")
    a = ap.parse_args()
    os.makedirs(MODELS, exist_ok=True)
    runtime()
    nudenet()
    gantman(a.gantman_dir)
    checker()
    print("done. Next: tools/eval (see tools/eval/README.md).")


if __name__ == "__main__":
    main()
