#!/usr/bin/env python3
"""Regenerates the understated-length fixtures for issue #1228.

    python3 -I make_understated_length_fixtures.py <fixtures-dir>

Each file is 6 s of a 22,050 Hz mono tone sweep whose container says it is
about 1 s long. A decoder reads all 6 s (about 1.06 MB once converted to 44.1
kHz stereo WAV); nothing but the container's own say-so gives 1 s.

  understated-xing-22k.mp3        a 1 s MP3 with its Xing header, followed by
                                  5 s of MP3 frames (a concatenation)
  understated-duration-22k.m4a    AAC-LC whose `mdhd` duration is 1 s
  understated-duration-22k.ogg    Vorbis (ffmpeg's native encoder, stereo) whose last
                                  page says 1 s; this build has no Ogg reader

Needs ffmpeg with `libmp3lame`, `aac` and `vorbis`.
"""
import os, struct, subprocess, sys, tempfile, zlib

RATE = 22050


def ffmpeg(*args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", *args], check=True)


def tone(path, seconds, start=0):
    expr = "sin(2*PI*(300+80*t)*t)*0.5" if not start else "sin(2*PI*(300+80*(t+%d))*(t+%d))*0.5" % (start, start)
    ffmpeg("-f", "lavfi", "-i", "aevalsrc=%s:s=%d:d=%d" % (expr, RATE, seconds), path)


def mdhd_duration(data, ticks):
    i = data.index(b"mdhd") + 4
    assert data[i] == 0, "version 0 mdhd expected"
    out = bytearray(data)
    out[i + 16:i + 20] = struct.pack(">I", ticks)
    return bytes(out)


def ogg_crc(page):
    crc = 0
    for byte in page:
        crc ^= byte << 24
        for _ in range(8):
            crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else (crc << 1) & 0xFFFFFFFF
    return crc


def ogg_last_granule(data, granule):
    pages, o = [], 0
    while o < len(data):
        n = data[o + 26]
        size = 27 + n + sum(data[o + 27:o + 27 + n])
        pages.append(bytearray(data[o:o + size]))
        o += size
    last = pages[-1]
    last[6:14] = struct.pack("<q", granule)
    last[22:26] = b"\0\0\0\0"
    last[22:26] = struct.pack("<I", ogg_crc(bytes(last)))
    return b"".join(bytes(p) for p in pages)


def main(dest):
    with tempfile.TemporaryDirectory() as tmp:
        short, long_ = os.path.join(tmp, "short.wav"), os.path.join(tmp, "long.wav")
        tone(short, 1)
        tone(long_, 5, start=1)
        head, tail = os.path.join(tmp, "head.mp3"), os.path.join(tmp, "tail.mp3")
        ffmpeg("-i", short, "-c:a", "libmp3lame", "-b:a", "32k", "-write_id3v2", "0", head)
        ffmpeg("-i", long_, "-c:a", "libmp3lame", "-b:a", "32k", "-write_xing", "0", "-write_id3v2", "0", tail)
        with open(os.path.join(dest, "understated-xing-22k.mp3"), "wb") as out:
            out.write(open(head, "rb").read() + open(tail, "rb").read())

        full = os.path.join(tmp, "full.wav")
        tone(full, 6)
        m4a = os.path.join(tmp, "full.m4a")
        ffmpeg("-i", full, "-c:a", "aac", "-b:a", "16k", m4a)
        open(os.path.join(dest, "understated-duration-22k.m4a"), "wb").write(mdhd_duration(open(m4a, "rb").read(), RATE))

        ogg = os.path.join(tmp, "full.ogg")
        ffmpeg("-i", full, "-ac", "2", "-c:a", "vorbis", "-strict", "-2", "-b:a", "32k", ogg)
        open(os.path.join(dest, "understated-duration-22k.ogg"), "wb").write(ogg_last_granule(open(ogg, "rb").read(), RATE))


if __name__ == "__main__":
    main(sys.argv[1])
