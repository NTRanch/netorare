#!/usr/bin/env python3
"""Tiny media fixture for the netorare fine-tune
track's gate control.

Synthesizes a two-second 440 Hz tone with a fade-out
into the output directory, so a job can declare the
estate media-QA gate over a real media artefact it
produced. The fade matters: the QA gate's truncation
check fails a file that stops mid-sound, as it should.

Usage: tone_fixture.py --out DIR
"""

import argparse
import math
import os
import sys
import wave


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    rate = 48000
    count = rate * 2
    fade = rate * 3 // 10
    frames = bytearray()
    for i in range(count):
        gain = 1.0 if i < count - fade else (count - i) / fade
        value = int(0.25 * 32767 * gain * math.sin(2 * math.pi * 440 * i / rate))
        frames += value.to_bytes(2, "little", signed=True)
    os.makedirs(args.out, exist_ok=True)
    path = os.path.join(args.out, "tone.wav")
    with wave.open(path, "wb") as handle:
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(rate)
        handle.writeframes(bytes(frames))
    print(f"tone fixture: wrote {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
