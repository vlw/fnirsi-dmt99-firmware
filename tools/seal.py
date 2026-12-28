#!/usr/bin/env python3
"""Append the CRC32 the firmware checks at start-up (device/src/early.rs) to a raw image.

usage: python3 tools/seal.py RAW.bin SEALED.BIN
"""
import pathlib, struct, sys, zlib

raw = pathlib.Path(sys.argv[1]).read_bytes()
assert len(raw) % 4 == 0, "the image must end on a word"
assert raw[:2] == b"\x6f\x00" and struct.unpack_from("<I", raw, 0x38)[0] == 0x6400, "bad image header"
sealed = raw + struct.pack("<I", zlib.crc32(raw))
assert len(sealed) <= 0x30000 - 0x6400, f"image too large: {len(sealed)} bytes"
pathlib.Path(sys.argv[2]).write_bytes(sealed)
