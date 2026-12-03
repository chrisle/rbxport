#!/usr/bin/env python3
"""Regenerates the MP4/AAC timing fixtures for issue #410.

    python3 -I make_mp4_timing_fixtures.py <fixtures-dir>

Needs ffmpeg (native `aac` encoder). The committed `clicks-22k-aac-priming.m4a`
is the base for the box-edited variants; its original encode command was not
recorded ([UNKNOWN]: ffmpeg native AAC-LC, 22.05 kHz mono, Lavf63.16.100). The
2112 fixtures come from a fresh encode of the same click track with 1,088
extra leading samples, so that a declared priming of 2,112 (1,024 encoder
delay + 1,088) really does end where the first burst is due.

Every fixture is a 22,050 Hz mono click track, a 20 ms 1 kHz burst every half
second, the first at exactly 0.5 s, 2.0 s long. Outputs:

  clicks-22k-aac-itunes-2112.m4a   elst media_time 2112 + iTunSMPB 0x840
  clicks-22k-aac-smpb-only.m4a     the same with the edit list removed
  clicks-22k-aac-empty-edit.m4a    elst: 5,500-tick empty edit, then 1024 start
  clicks-22k-aac-no-edit-list.m4a  the 1024 file with the edit list removed
  clicks-22k.aac                   raw ADTS of the same click track
  clicks-22k-alac.m4a              ALAC of the same click track (observation only)

Removing a box keeps every offset valid by renaming it to `free`.
"""
import math, os, struct, subprocess, sys, tempfile, wave

RATE = 22050
CONTAINERS = {b"moov", b"trak", b"edts", b"mdia", b"minf", b"stbl", b"udta", b"ilst"}


def clicks(lead_silence=0):
    n = RATE * 2
    pcm = [0.0] * n
    for k in (1, 2, 3):
        for i in range(RATE // 50):
            pcm[k * RATE // 2 + i] = 0.8 * math.sin(2 * math.pi * 1000 * i / RATE)
    pcm = [0.0] * lead_silence + pcm
    return b"".join(struct.pack("<h", int(s * 32767)) for s in pcm)


def write_wav(path, pcm):
    with wave.open(path, "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(RATE); w.writeframes(pcm)


def ffmpeg(wav, out, *args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", wav, *args, out], check=True)


def parse(b):
    out, o = [], 0
    while o < len(b):
        size, t = struct.unpack(">I4s", b[o:o + 8])
        payload = b[o + 8:o + size]
        if t in CONTAINERS:
            payload = parse(payload)
        elif t == b"meta":
            payload = [payload[:4], parse(payload[4:])]
        out.append([t, payload])
        o += size
    return out


def build(boxes):
    out = b""
    for t, p in boxes:
        if isinstance(p, list):
            p = (p[0] + build(p[1])) if t == b"meta" else build(p)
        out += struct.pack(">I4s", 8 + len(p), t) + p
    return out


def find(boxes, *path):
    for box in boxes:
        if box[0] == path[0]:
            if len(path) == 1:
                return box
            return find(box[1][1] if box[0] == b"meta" else box[1], *path[1:])
    return None


def rename(box, name):
    box[0] = name


def smpb(delay, padding, length):
    text = " 00000000 %08X %08X %016X 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000" % (delay, padding, length)
    mean = struct.pack(">I4s", 28, b"mean") + b"\0\0\0\0" + b"com.apple.iTunes"
    name = struct.pack(">I4s", 20, b"name") + b"\0\0\0\0" + b"iTunSMPB"
    data = struct.pack(">I4s", 16 + len(text), b"data") + struct.pack(">II", 1, 0) + text.encode()
    return [b"----", mean + name + data]


def with_elst(boxes, entries, movie_ts=RATE):
    """Replace the first track's elst with version-0 `entries` (dur, media_time)."""
    elst = find(boxes, b"moov", b"trak", b"edts", b"elst")
    body = struct.pack(">II", 0, len(entries))
    for dur, mt in entries:
        body += struct.pack(">IiHH", dur, mt, 1, 0)
    elst[1] = body


def add_smpb(boxes, item):
    ilst = find(boxes, b"moov", b"udta", b"meta", b"ilst")
    ilst[1].append(item)


def media_duration(boxes):
    mdhd = find(boxes, b"moov", b"trak", b"mdia", b"mdhd")[1]
    return struct.unpack(">I", mdhd[16:20])[0]


def main(dest):
    base_1024 = parse(open(os.path.join(dest, "clicks-22k-aac-priming.m4a"), "rb").read())
    with tempfile.TemporaryDirectory() as tmp:
        wav = os.path.join(tmp, "clicks.wav")
        write_wav(wav, clicks())
        ffmpeg(wav, os.path.join(dest, "clicks-22k.aac"), "-c:a", "aac", "-b:a", "16k", "-f", "adts")
        ffmpeg(wav, os.path.join(dest, "clicks-22k-alac.m4a"), "-c:a", "alac")

        wav2 = os.path.join(tmp, "shifted.wav")
        write_wav(wav2, clicks(1088))
        raw = os.path.join(tmp, "shifted.m4a")
        ffmpeg(wav2, raw, "-c:a", "aac", "-b:a", "16k")
        itunes = parse(open(raw, "rb").read())
    valid = RATE * 2
    padding = media_duration(itunes) - 2112 - valid
    with_elst(itunes, [(valid, 2112)])
    if find(itunes, b"moov", b"udta") is None:
        raise SystemExit("ffmpeg wrote no udta/meta/ilst; cannot add iTunSMPB")
    add_smpb(itunes, smpb(2112, padding, valid))
    write(dest, "clicks-22k-aac-itunes-2112.m4a", itunes)

    smpb_only = parse(build(itunes))
    rename(find(smpb_only, b"moov", b"trak", b"edts"), b"free")
    write(dest, "clicks-22k-aac-smpb-only.m4a", smpb_only)

    empty = parse(build(base_1024))
    with_elst(empty, [(5500, -1), (valid, 1024)])
    write(dest, "clicks-22k-aac-empty-edit.m4a", empty)

    none = parse(build(base_1024))
    rename(find(none, b"moov", b"trak", b"edts"), b"free")
    write(dest, "clicks-22k-aac-no-edit-list.m4a", none)


def write(dest, name, boxes):
    open(os.path.join(dest, name), "wb").write(build(boxes))


if __name__ == "__main__":
    main(sys.argv[1])
