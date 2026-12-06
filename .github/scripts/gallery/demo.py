"""Generate the public sample library used for the release gallery."""

import hashlib
import json
import math
from pathlib import Path
import struct
import subprocess
import sys
import urllib.request
import wave


def run(*args):
    subprocess.run(args, check=True)


def fetch(path, url, sha256):
    with urllib.request.urlopen(url, timeout=90) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != sha256:
        raise ValueError(f"Unexpected checksum for {url}")
    path.write_bytes(data)


def pdf(path):
    stream = (
        b"0.06 0.14 0.24 rg 0 0 480 320 re f\n"
        b"0.30 0.82 0.86 RG 4 w 100 80 m 380 240 l S\n"
        b"1 1 1 rg BT /F 30 Tf 64 160 Td (Orbital field notes) Tj ET\n"
    )
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 480 320] "
        b"/Resources << /Font << /F 5 0 R >> >> /Contents 4 0 R >>",
        f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"endstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    content = bytearray(b"%PDF-1.4\n")
    offsets = []
    for index, obj in enumerate(objects, 1):
        offsets.append(len(content))
        content.extend(f"{index} 0 obj\n".encode() + obj + b"\nendobj\n")
    start = len(content)
    content.extend(b"xref\n0 6\n0000000000 65535 f \n")
    for offset in offsets:
        content.extend(f"{offset:010} 00000 n \n".encode())
    content.extend(f"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n".encode())
    path.write_bytes(content)


def orbit_model(path):
    segments = 32
    rings = 14
    lines = ["v 0 1 0"]
    for row in range(1, rings):
        angle = math.pi * row / rings
        for col in range(segments):
            theta = math.tau * col / segments
            x, y, z = math.sin(angle) * math.cos(theta), math.cos(angle), math.sin(angle) * math.sin(theta)
            lines.append(f"v {x:.6f} {y:.6f} {z:.6f}")
    south = len(lines) + 1
    lines.append("v 0 -1 0")

    def index(row, col):
        return 2 + (row - 1) * segments + col % segments

    for col in range(segments):
        lines.append(f"f 1 {index(1, col + 1)} {index(1, col)}")
        for row in range(1, rings - 1):
            lines.append(f"f {index(row, col)} {index(row, col + 1)} "
                         f"{index(row + 1, col + 1)} {index(row + 1, col)}")
        lines.append(f"f {index(rings - 1, col)} {index(rings - 1, col + 1)} {south}")
    ring_first = south + 1
    for radius in (1.3, 1.8):
        for col in range(segments):
            theta = math.tau * col / segments
            x, z = radius * math.cos(theta), radius * math.sin(theta)
            lines.append(f"v {x:.6f} {z * 0.3:.6f} {z:.6f}")
    for col in range(segments):
        next_col = (col + 1) % segments
        lines.append(f"f {ring_first + col} {ring_first + segments + col} "
                     f"{ring_first + segments + next_col} {ring_first + next_col}")
    path.write_text("\n".join(lines) + "\n", encoding="ascii")


def main(root):
    root.mkdir(parents=True, exist_ok=True)
    vector = root / "Orbit.svg"
    vector.write_text(
        '<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400" viewBox="0 0 640 400">'
        '<rect width="640" height="400" fill="#15243c"/>'
        '<circle cx="320" cy="200" r="115" fill="#f3a56e"/>'
        '<path d="M225 138h190 M207 170h226 M205 203h230 M213 236h214 M237 268h166" '
        'stroke="#e27275" stroke-width="12"/>'
        '<ellipse cx="320" cy="200" rx="226" ry="49" transform="rotate(-24 320 200)" '
        'fill="none" stroke="#81def5" stroke-width="6"/>'
        '<circle cx="487" cy="90" r="19" fill="#fcdeb8"/>'
        '<circle cx="105" cy="112" r="5" fill="#fff"/><circle cx="538" cy="263" r="7" fill="#fff"/>'
        '</svg>', encoding="utf-8"
    )
    raster = root / "Orbit.png"
    run("convert", str(vector), f"PNG32:{raster}")
    run("convert", str(raster), str(root / "Orbit.psd"))
    run("convert", "-delay", "45", str(raster), "(", str(raster), "-modulate", "100,100,115", ")",
        "-loop", "0", str(root / "Orbit.gif"))
    run("convert", str(raster), str(root / "Orbit.hdr"))
    run(
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-loop", "1",
        "-i", str(raster), "-vf", "zoompan=z='1+on/500':d=1:s=640x400:fps=24",
        "-t", "4", "-c:v", "prores_ks", "-pix_fmt", "yuv422p10le", str(root / "Orbit.mov"),
    )
    with wave.open(str(root / "Orbital signal.wav"), "wb") as track:
        track.setparams((1, 2, 22050, 0, "NONE", "not compressed"))
        frames = (
            int(18000 * math.sin(i / 22050 * math.tau * 220) * math.sin(i / 22050 * math.pi) ** 2)
            for i in range(22050 * 4)
        )
        track.writeframes(struct.pack("<88200h", *frames))
    pdf(root / "Orbital field notes.pdf")
    (root / "Orbit.dxf").write_text(
        "0\nSECTION\n2\nENTITIES\n"
        + "".join(f"0\nLINE\n8\n0\n10\n{x}\n20\n0\n11\n{100-x}\n21\n100\n" for x in range(0, 101, 10))
        + "0\nENDSEC\n0\nEOF\n", encoding="ascii"
    )
    orbit_model(root / "Orbit.obj")
    (root / "Orbit.gpl").write_text(
        "GIMP Palette\nName: Orbit\nColumns: 4\n#\n21 36 60 Night\n243 165 110 Copper\n"
        "226 114 117 Rose\n129 222 245 Ice\n", encoding="ascii"
    )
    (root / "Orbit.mtlx").write_text(
        '<?xml version="1.0"?><materialx version="1.38"><standard_surface name="orbit" type="surfaceshader">'
        '<input name="base_color" type="color3" value="0.95, 0.42, 0.21"/>'
        '</standard_surface><surfacematerial name="metal" type="material">'
        '<input name="surfaceshader" type="surfaceshader" nodename="orbit"/>'
        '</surfacematerial></materialx>', encoding="utf-8"
    )
    circle = {"ty": "el", "p": {"a": 0, "k": [160, 100]}, "s": {"a": 0, "k": [115, 115]}}
    fill = {"ty": "fl", "c": {"a": 0, "k": [0.95, 0.58, 0.36, 1]}, "o": {"a": 0, "k": 100}}
    (root / "Orbit.json").write_text(json.dumps({
        "v": "5.12.0", "w": 320, "h": 200, "fr": 30, "ip": 0, "op": 30,
        "layers": [{"ty": 4, "ip": 0, "op": 30, "st": 0, "shapes": [circle, fill]}],
    }), encoding="utf-8")
    pixels = subprocess.check_output(["convert", str(raster), "-depth", "8", "rgba:-"])
    ktx_header = struct.pack("<13I", 0x04030201, 0x1401, 1, 0x1908, 0x8058, 0x1908,
                             640, 400, 0, 0, 1, 1, 0)
    (root / "Orbit.ktx").write_bytes(b"\xabKTX 11\xbb\r\n\x1a\n" + ktx_header
                                    + struct.pack("<I", len(pixels)) + pixels)
    font = subprocess.check_output(
        ["fc-match", "--format", "%{file}", "Open Sans:style=Bold"], text=True
    )
    (root / "Open Sans Bold.ttf").write_bytes(Path(font).read_bytes())
    fetch(
        root / "Sony landscape.ARW",
        "https://raw.pixls.us/getfile.php/1971/nice/Sony%20-%20ILCE-6000%20-%2012bit%2012bit%20compressed%20%283%3A2%29.ARW",
        "ce8b4957281a817d52a07a691e2468567b6c78223bd0b514ffc1c65b002b8d89",
    )


if __name__ == "__main__":
    main(Path(sys.argv[1]))
