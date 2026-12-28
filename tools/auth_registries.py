#!/usr/bin/env python3
"""Offline generator for canonical 26.4 configuration registry_data bodies (`XAR1`).

Reads `<vanilla-data>/data/synced_registries.json` (extracted locally with
`beichen-vanilla-extract`) and writes a binary archive with no external runtime
dependencies and no network access.

Binary file format (`XAR1`):
  - Bytes 0..4: ASCII magic `b"XAR1"`.
  - Repeating records to EOF (no record count header, no trailer, no other fields):
      - `u32` big-endian length `N` (network byte order)
      - `N` bytes: raw `ClientboundRegistryDataPacket` body
        (NO packet ID prefix, NO VarInt frame length prefix)

Each packet body uses Minecraft Java 26.4 configuration wire encoding with
nameless network NBT (`1.20.2+`) and **always full payloads** (matching
`SynchronizeRegistriesTask` with zero negotiated known packs):
  - `Identifier` registry name (`VarInt` UTF-8 byte length + UTF-8 bytes)
  - `VarInt` entry count
  - For each entry (preserving source JSON order = numeric registry ID order):
      - `Identifier` entry name (`VarInt` UTF-8 byte length + UTF-8 bytes)
      - `bool` `has_data`:
          - `0x01` + nameless network binary NBT tag (when `data` is non-empty SNBT)
          - `0x00` (only when `data == ""`)

Fails closed (non-zero exit, no partial output file) on missing, incomplete,
duplicate, or malformed input data.
"""

from __future__ import annotations

import argparse
import json
import math
import os
from pathlib import Path
import re
import struct
import sys
import tempfile
from typing import Any, Callable, NamedTuple
import uuid


MAGIC = b"XAR1"
MAX_STRING_CHARS = 32767
MAX_FRAME_LEN = 2_097_151
# Reserve 1 byte for the minimum VarInt packet ID when framed on the wire.
MAX_PACKET_BODY_BYTES = MAX_FRAME_LEN - 1
MAX_NBT_DEPTH = 64
MAX_MUTF8_BYTES = 0xFFFF

SUPPORTED_PROTOCOLS = frozenset((778, 779))

IDENT_RE = re.compile(r"\A[a-z0-9._-]+:[a-z0-9._/-]+\Z", re.ASCII)

TAG_END = 0
TAG_BYTE = 1
TAG_SHORT = 2
TAG_INT = 3
TAG_LONG = 4
TAG_FLOAT = 5
TAG_DOUBLE = 6
TAG_BYTE_ARRAY = 7
TAG_STRING = 8
TAG_LIST = 9
TAG_COMPOUND = 10
TAG_INT_ARRAY = 11
TAG_LONG_ARRAY = 12

JAVA_WHITESPACE = frozenset(
    (
        "\t",
        "\n",
        "\x0b",
        "\x0c",
        "\r",
        "\x1c",
        "\x1d",
        "\x1e",
        "\x1f",
        " ",
        "\u1680",
        "\u2000",
        "\u2001",
        "\u2002",
        "\u2003",
        "\u2004",
        "\u2005",
        "\u2006",
        "\u2007",
        "\u2008",
        "\u2009",
        "\u200a",
        "\u2028",
        "\u2029",
        "\u205f",
        "\u3000",
    )
)

PLAIN_ESCAPES = {
    "b": "\x08",
    "s": " ",
    "t": "\t",
    "n": "\n",
    "f": "\x0c",
    "r": "\r",
    "\\": "\\",
    "'": "'",
    '"': '"',
}

SIZE_SUFFIXES = (
    ("b", "B", TAG_BYTE),
    ("s", "S", TAG_SHORT),
    ("i", "I", TAG_INT),
    ("l", "L", TAG_LONG),
)

ARRAY_ALLOWED_TYPES = {
    TAG_BYTE_ARRAY: frozenset((TAG_BYTE,)),
    TAG_INT_ARRAY: frozenset((TAG_BYTE, TAG_SHORT, TAG_INT)),
    TAG_LONG_ARRAY: frozenset((TAG_BYTE, TAG_SHORT, TAG_INT, TAG_LONG)),
}

ARRAY_DEFAULT_TYPE = {
    TAG_BYTE_ARRAY: TAG_BYTE,
    TAG_INT_ARRAY: TAG_INT,
    TAG_LONG_ARRAY: TAG_LONG,
}


class FormatError(ValueError):
    """Raised when input data is missing, incomplete, or malformed."""


class NbtTag(NamedTuple):
    tag_id: int
    value: Any


class _IntLit(NamedTuple):
    neg: bool
    base: int
    digits: str
    signed: bool | None
    ty: int | None


class _FloatParts(NamedTuple):
    whole: str | None
    fraction: str | None
    exp_neg: bool | None
    exp_digits: str | None
    suffix: str | None


def _is_decimal_char(c: str) -> bool:
    return ("0" <= c <= "9") or c == "_"


def _is_hex_digit(c: str) -> bool:
    return ("0" <= c <= "9") or ("a" <= c <= "f") or ("A" <= c <= "F")


def _is_hex_char(c: str) -> bool:
    return _is_hex_digit(c) or c == "_"


def _is_binary_char(c: str) -> bool:
    return c in ("0", "1", "_")


def _can_start_number(c: str) -> bool:
    return ("0" <= c <= "9") or c in ("+", "-", ".")


def _is_unquoted_char(c: str) -> bool:
    return (
        ("0" <= c <= "9")
        or ("a" <= c <= "z")
        or ("A" <= c <= "Z")
        or c in ("_", "-", ".", "+")
    )


def _is_name_char(c: str) -> bool:
    return (
        ("0" <= c <= "9")
        or ("a" <= c <= "z")
        or ("A" <= c <= "Z")
        or c in ("-", " ")
    )


def _to_signed(v: int, bits: int) -> int:
    sign_bit = 1 << (bits - 1)
    return v - (1 << bits) if v >= sign_bit else v


def _parse_int_value(lit: _IntLit, ty: int) -> NbtTag:
    signed = (lit.base == 10) if lit.signed is None else lit.signed
    if not signed and lit.neg:
        raise FormatError("Expected a non-negative number")
    digits = lit.digits.replace("_", "")
    text = f"-{digits}" if lit.neg else digits
    try:
        value = int(text, lit.base)
    except ValueError as exc:
        raise FormatError(f"Failed to parse number: {text!r} base {lit.base}") from exc

    if signed:
        bounds = {
            TAG_BYTE: (-(1 << 7), (1 << 7) - 1),
            TAG_SHORT: (-(1 << 15), (1 << 15) - 1),
            TAG_INT: (-(1 << 31), (1 << 31) - 1),
            TAG_LONG: (-(1 << 63), (1 << 63) - 1),
        }
        lo, hi = bounds[ty]
        if not (lo <= value <= hi):
            raise FormatError(f"Signed integer out of range for tag {ty}: {text}")
        return NbtTag(ty, value)

    bits_by_ty = {
        TAG_BYTE: 8,
        TAG_SHORT: 16,
        TAG_INT: 32,
        TAG_LONG: 64,
    }
    bits = bits_by_ty[ty]
    if not (0 <= value < (1 << bits)):
        raise FormatError(f"Unsigned integer out of range for tag {ty}: {text}")
    return NbtTag(ty, _to_signed(value, bits))


class SnbtParser:
    """Strict SNBT parser matching BeichenMC's `mc_nbt::snbt::grammar`."""

    def __init__(self, text: str) -> None:
        self.s = text
        self.n = len(text)
        self.pos = 0
        self.depth = 0
        self.furthest: int | None = None
        self.error_msg: str | None = None
        self.too_deep: int | None = None

    def _store(self, at: int, msg: str) -> None:
        if self.furthest is not None and at < self.furthest:
            return
        if self.furthest != at:
            self.furthest = at
            self.error_msg = msg

    def _error(self) -> FormatError:
        if self.too_deep is not None:
            return FormatError(f"Tag nesting is too deep at position {self.too_deep}")
        at = self.pos if self.furthest is None else self.furthest
        msg = "Failed to parse SNBT" if self.error_msg is None else self.error_msg
        return FormatError(f"{msg} at position {at}")

    def _skip_ws(self) -> None:
        s = self.s
        n = self.n
        pos = self.pos
        while pos < n and s[pos] in JAVA_WHITESPACE:
            pos += 1
        self.pos = pos

    def _peek_non_ws(self) -> str | None:
        s = self.s
        n = self.n
        pos = self.pos
        while pos < n and s[pos] in JAVA_WHITESPACE:
            pos += 1
        return s[pos] if pos < n else None

    def _chars(self, allowed: str) -> str | None:
        self._skip_ws()
        if self.pos < self.n and self.s[self.pos] in allowed:
            ch = self.s[self.pos]
            self.pos += 1
            return ch
        self._store(self.pos, f"Expected literal {'|'.join(allowed)}")
        return None

    def _ch(self, expected: str) -> bool:
        return self._chars(expected) is not None

    def _attempt(self, fn: Callable[[], Any]) -> Any:
        mark = self.pos
        res = fn()
        if res is None:
            self.pos = mark
        return res

    def _number_run(self, accepts: Callable[[str], bool], no_value_msg: str) -> str | None:
        self._skip_ws()
        start = self.pos
        pos = start
        s = self.s
        n = self.n
        while pos < n and accepts(s[pos]):
            pos += 1
        if pos == start:
            self._store(start, no_value_msg)
            return None
        run = s[start:pos]
        if run.startswith("_") or run.endswith("_"):
            self._store(start, "snbt.parser.underscore_not_allowed")
            return None
        self.pos = pos
        return run

    def _greedy(self, min_len: int, max_len: int | None, accepts: Callable[[str], bool], err: str) -> str | None:
        start = self.pos
        pos = start
        limit = self.n if max_len is None else min(self.n, start + max_len)
        s = self.s
        while pos < limit and accepts(s[pos]):
            pos += 1
        if pos - start < min_len:
            self._store(start, err)
            return None
        self.pos = pos
        return s[start:pos]

    def _sign(self) -> bool | None:
        m = self.pos
        if self._ch("+"):
            return False
        self.pos = m
        if self._ch("-"):
            return True
        self.pos = m
        return None

    def _size_suffix(self) -> int | None:
        m = self.pos
        for lo, hi, ty in SIZE_SUFFIXES:
            if self._chars(lo + hi) is not None:
                return ty
            self.pos = m
        return None

    def _integer_suffix(self) -> tuple[bool | None, int | None]:
        m = self.pos
        for prefix, is_signed in (("uU", False), ("sS", True)):
            if self._chars(prefix) is not None:
                ty = self._size_suffix()
                if ty is not None:
                    return (is_signed, ty)
            self.pos = m
        for lo, hi, ty in SIZE_SUFFIXES:
            if self._chars(lo + hi) is not None:
                return (None, ty)
            self.pos = m
        return (None, None)

    def _zero_numeral(self) -> tuple[int, str] | None:
        m = self.pos
        if self._chars("xX") is not None:
            digits = self._number_run(_is_hex_char, "Expected a hexadecimal number")
            if digits is None:
                return None
            return (16, digits)
        self.pos = m
        if self._chars("bB") is not None:
            digits = self._number_run(_is_binary_char, "Expected a binary number")
            if digits is not None:
                return (2, digits)
        self.pos = m
        if self._number_run(_is_decimal_char, "Expected a decimal number") is not None:
            self._store(self.pos, "Decimal numbers can't start with 0")
            return None
        self.pos = m
        return (10, "0")

    def _integer_numeral(self) -> tuple[int, str] | None:
        m = self.pos
        if self._ch("0"):
            return self._zero_numeral()
        self.pos = m
        digits = self._number_run(_is_decimal_char, "Expected a decimal number")
        if digits is None:
            return None
        return (10, digits)

    def _integer_literal(self) -> _IntLit | None:
        def inner() -> _IntLit | None:
            neg = bool(self._sign())
            numeral = self._integer_numeral()
            if numeral is None:
                return None
            base, digits = numeral
            signed, ty = self._integer_suffix()
            return _IntLit(neg=neg, base=base, digits=digits, signed=signed, ty=ty)

        return self._attempt(inner)

    def _float_exponent(self) -> tuple[bool, str] | None:
        def inner() -> tuple[bool, str] | None:
            if self._chars("eE") is None:
                return None
            exp_neg = bool(self._sign())
            digits = self._number_run(_is_decimal_char, "Expected a decimal number")
            if digits is None:
                return None
            return (exp_neg, digits)

        return self._attempt(inner)

    def _float_suffix(self) -> str | None:
        m = self.pos
        if self._chars("fF") is not None:
            return "f"
        self.pos = m
        if self._chars("dD") is not None:
            return "d"
        self.pos = m
        return None

    def _float_body(self) -> _FloatParts | None:
        m = self.pos

        def whole_dot() -> str | None:
            w = self._number_run(_is_decimal_char, "Expected a decimal number")
            if w is None or not self._ch("."):
                return None
            return w

        whole = self._attempt(whole_dot)
        if whole is not None:
            fraction = self._attempt(lambda: self._number_run(_is_decimal_char, "Expected a decimal number"))
            exp = self._attempt(self._float_exponent)
            suffix = self._attempt(self._float_suffix)
            return _FloatParts(
                whole=whole,
                fraction=fraction,
                exp_neg=None if exp is None else exp[0],
                exp_digits=None if exp is None else exp[1],
                suffix=suffix,
            )

        if self._ch("."):
            fraction = self._number_run(_is_decimal_char, "Expected a decimal number")
            if fraction is None:
                self.pos = m
                return None
            exp = self._attempt(self._float_exponent)
            suffix = self._attempt(self._float_suffix)
            return _FloatParts(
                whole=None,
                fraction=fraction,
                exp_neg=None if exp is None else exp[0],
                exp_digits=None if exp is None else exp[1],
                suffix=suffix,
            )
        self.pos = m

        def whole_exp() -> tuple[str, tuple[bool, str]] | None:
            w = self._number_run(_is_decimal_char, "Expected a decimal number")
            if w is None:
                return None
            e = self._float_exponent()
            if e is None:
                return None
            return (w, e)

        we = self._attempt(whole_exp)
        if we is not None:
            w, e = we
            suffix = self._attempt(self._float_suffix)
            return _FloatParts(whole=w, fraction=None, exp_neg=e[0], exp_digits=e[1], suffix=suffix)

        def whole_suf() -> tuple[str, tuple[bool, str] | None, str] | None:
            w = self._number_run(_is_decimal_char, "Expected a decimal number")
            if w is None:
                return None
            e = self._attempt(self._float_exponent)
            suf = self._float_suffix()
            if suf is None:
                return None
            return (w, e, suf)

        ws = self._attempt(whole_suf)
        if ws is not None:
            w, e, suf = ws
            return _FloatParts(
                whole=w,
                fraction=None,
                exp_neg=None if e is None else e[0],
                exp_digits=None if e is None else e[1],
                suffix=suf,
            )
        return None

    def _create_float(self, neg: bool, parts: _FloatParts) -> NbtTag | None:
        chunks: list[str] = []
        if neg:
            chunks.append("-")
        if parts.whole is not None:
            chunks.append(parts.whole.replace("_", ""))
        if parts.fraction is not None:
            chunks.append(".")
            chunks.append(parts.fraction.replace("_", ""))
        if parts.exp_digits is not None:
            chunks.append("e")
            if parts.exp_neg:
                chunks.append("-")
            chunks.append(parts.exp_digits.replace("_", ""))
        text = "".join(chunks)
        try:
            val = float(text)
        except ValueError:
            self._store(self.pos, "Non-finite numbers are not allowed")
            return None
        if parts.suffix == "f":
            try:
                packed = struct.pack(">f", val)
                f32_val = struct.unpack(">f", packed)[0]
            except OverflowError:
                self._store(self.pos, "Non-finite numbers are not allowed")
                return None
            if not math.isfinite(f32_val):
                self._store(self.pos, "Non-finite numbers are not allowed")
                return None
            return NbtTag(TAG_FLOAT, f32_val)
        if not math.isfinite(val):
            self._store(self.pos, "Non-finite numbers are not allowed")
            return None
        return NbtTag(TAG_DOUBLE, val)

    def _float_literal(self) -> NbtTag | None:
        def inner() -> NbtTag | None:
            neg = bool(self._sign())
            parts = self._float_body()
            if parts is None:
                return None
            return self._create_float(neg, parts)

        return self._attempt(inner)

    def _escape_sequence(self) -> str | None:
        m = self.pos
        for ch, val in PLAIN_ESCAPES.items():
            if self._ch(ch):
                return val
            self.pos = m

        for prefix, size in (("x", 2), ("u", 4), ("U", 8)):
            digits = self._attempt(
                lambda p=prefix, sz=size: (
                    self._greedy(sz, sz, _is_hex_digit, f"Expected a character literal of length {sz}")
                    if self._ch(p)
                    else None
                )
            )
            if digits is not None:
                cp = int(digits, 16)
                if cp > 0x10FFFF:
                    self._store(self.pos, f"Invalid Unicode character value: U+{cp:08X}")
                    return None
                if 0xD800 <= cp <= 0xDFFF:
                    self._store(self.pos, f"Invalid surrogate code point: U+{cp:08X}")
                    return None
                return chr(cp)
            self.pos = m

        named = self._attempt(
            lambda: (
                self._ch("N")
                and self._ch("{")
                and self._greedy(1, None, _is_name_char, "Invalid Unicode character name") is not None
                and self._ch("}")
            )
            or None
        )
        if named is not None:
            self._store(self.pos, "Invalid Unicode character name")
        self.pos = m
        return None

    def _quoted_string_with_delim(self, delim: str, other: str) -> str | None:
        out: list[str] = []
        s = self.s
        n = self.n
        while True:
            start = self.pos
            pos = start
            while pos < n and s[pos] not in ('"', "'", "\\"):
                pos += 1
            if pos > start:
                out.append(s[start:pos])
                self.pos = pos
                continue
            if self.pos >= n:
                return None
            ch = s[self.pos]
            if ch == "\\":
                self.pos += 1
                esc = self._escape_sequence()
                if esc is None:
                    return None
                out.append(esc)
            elif ch == other:
                out.append(other)
                self.pos += 1
            elif ch == delim:
                self.pos += 1
                return "".join(out)
            else:
                return None

    def _quoted_string(self) -> str | None:
        m = self.pos
        if self._ch('"'):
            res = self._quoted_string_with_delim('"', "'")
            if res is not None:
                return res
            self.pos = m
            return None
        self.pos = m
        if self._ch("'"):
            res = self._quoted_string_with_delim("'", '"')
            if res is not None:
                return res
        self.pos = m
        return None

    def _unquoted_string(self) -> str | None:
        self._skip_ws()
        start = self.pos
        pos = start
        s = self.s
        n = self.n
        while pos < n and _is_unquoted_char(s[pos]):
            pos += 1
        if pos == start:
            self._store(start, "Expected a valid unquoted string")
            return None
        self.pos = pos
        return s[start:pos]

    def _separated(self, sep: str, elem_fn: Callable[[], Any]) -> list[Any]:
        items: list[Any] = []
        while True:
            before = self.pos
            if items and not self._ch(sep):
                self.pos = before
                break
            after = self.pos
            val = elem_fn()
            if val is None:
                self.pos = after
                break
            items.append(val)
        return items

    def _builtin(self, name: str, args: list[NbtTag]) -> NbtTag | None:
        if name == "bool" and len(args) == 1:
            arg = args[0]
            if arg.tag_id in (TAG_BYTE, TAG_SHORT, TAG_INT, TAG_LONG, TAG_FLOAT, TAG_DOUBLE):
                return NbtTag(TAG_BYTE, 1 if float(arg.value) != 0.0 else 0)
            self._store(self.pos, "Expected a number or a boolean")
            return None
        if name == "uuid" and len(args) == 1:
            arg = args[0]
            if arg.tag_id != TAG_STRING:
                self._store(self.pos, "Expected a string representing a valid UUID")
                return None
            try:
                parsed = uuid.UUID(arg.value)
            except ValueError:
                self._store(self.pos, "Expected a string representing a valid UUID")
                return None
            raw = parsed.bytes
            msb = int.from_bytes(raw[:8], "big")
            lsb = int.from_bytes(raw[8:], "big")
            return NbtTag(
                TAG_INT_ARRAY,
                [
                    _to_signed((msb >> 32) & 0xFFFFFFFF, 32),
                    _to_signed(msb & 0xFFFFFFFF, 32),
                    _to_signed((lsb >> 32) & 0xFFFFFFFF, 32),
                    _to_signed(lsb & 0xFFFFFFFF, 32),
                ],
            )
        self._store(self.pos, f"No such operation: {name}/{len(args)}")
        return None

    def _unquoted_or_builtin(self) -> NbtTag | None:
        word = self._unquoted_string()
        if word is None:
            return None

        def parse_args() -> list[NbtTag] | None:
            if not self._ch("("):
                return None
            vals = self._separated(",", self._literal)
            if not self._ch(")"):
                return None
            return vals

        args = self._attempt(parse_args)
        if _can_start_number(word[0]):
            self._store(self.pos, "Unquoted strings can't start with digits 0-9, + or -")
            return None
        if args is not None:
            return self._builtin(word, args)
        low = word.lower()
        if low == "true":
            return NbtTag(TAG_BYTE, 1)
        if low == "false":
            return NbtTag(TAG_BYTE, 0)
        return NbtTag(TAG_STRING, word)

    def _map_key(self) -> str | None:
        key = self._attempt(self._quoted_string)
        if key is not None:
            return key
        return self._attempt(self._unquoted_string)

    def _map_entry(self) -> tuple[str, NbtTag] | None:
        def inner() -> tuple[str, NbtTag] | None:
            key = self._map_key()
            if key is None or not self._ch(":"):
                return None
            val = self._literal()
            if val is None:
                return None
            if not key:
                self._store(self.pos, "Key cannot be empty")
                return None
            return (key, val)

        return self._attempt(inner)

    def _map_literal(self) -> NbtTag | None:
        if not self._ch("{"):
            return None
        entries = self._separated(",", self._map_entry)
        if not self._ch("}"):
            return None
        compound: dict[str, NbtTag] = {}
        for k, v in entries:
            compound[k] = v
        return NbtTag(TAG_COMPOUND, compound)

    def _array_prefix(self) -> int | None:
        m = self.pos
        for ch, kind in (("B", TAG_BYTE_ARRAY), ("L", TAG_LONG_ARRAY), ("I", TAG_INT_ARRAY)):
            if self._ch(ch):
                return kind
            self.pos = m
        return None

    def _list_literal(self) -> NbtTag | None:
        if not self._ch("["):
            return None

        def parse_array_header() -> tuple[int, list[_IntLit]] | None:
            kind = self._array_prefix()
            if kind is None or not self._ch(";"):
                return None
            return (kind, self._separated(",", self._integer_literal))

        arr = self._attempt(parse_array_header)
        items: list[NbtTag] = []
        if arr is None:
            items = self._separated(",", self._literal)
        if not self._ch("]"):
            return None
        if arr is None:
            return NbtTag(TAG_LIST, items)

        kind, lits = arr
        allowed = ARRAY_ALLOWED_TYPES[kind]
        default_ty = ARRAY_DEFAULT_TYPE[kind]
        out: list[int] = []
        for lit in lits:
            ty = default_ty if lit.ty is None else lit.ty
            if ty not in allowed:
                self._store(self.pos, "Invalid array element type")
                return None
            tag = _parse_int_value(lit, ty)
            out.append(int(tag.value))
        return NbtTag(kind, out)

    def _literal(self) -> NbtTag | None:
        if self.depth >= MAX_NBT_DEPTH:
            if self.too_deep is None:
                self.too_deep = self.pos
            return None
        self.depth += 1
        try:
            return self._attempt(self._literal_alternatives)
        finally:
            self.depth -= 1

    def _literal_alternatives(self) -> NbtTag | None:
        m = self.pos
        nxt = self._peek_non_ws()
        if nxt is not None and _can_start_number(nxt):
            flt = self._attempt(self._float_literal)
            if flt is not None:
                return flt
            lit = self._attempt(self._integer_literal)
            if lit is not None:
                ty = TAG_INT if lit.ty is None else lit.ty
                return _parse_int_value(lit, ty)
        self.pos = m
        nxt = self._peek_non_ws()
        if nxt in ('"', "'"):
            s = self._quoted_string()
            return None if s is None else NbtTag(TAG_STRING, s)
        if nxt == "{":
            return self._map_literal()
        if nxt == "[":
            return self._list_literal()
        return self._unquoted_or_builtin()

    def parse(self) -> NbtTag:
        tag = self._literal()
        if self.too_deep is not None or tag is None:
            raise self._error()
        self._skip_ws()
        if self.pos != self.n:
            raise FormatError(f"Unexpected trailing data at position {self.pos}")
        return tag


def parse_snbt(text: str) -> NbtTag:
    if not isinstance(text, str):
        raise FormatError("SNBT value must be a string")
    return SnbtParser(text).parse()


def encode_mutf8(s: str) -> bytes:
    """Encode string as Java Modified UTF-8 (DataOutput.writeUTF semantics)."""
    if s.isascii() and "\x00" not in s:
        raw = s.encode("ascii")
        if len(raw) > MAX_MUTF8_BYTES:
            raise FormatError(f"MUTF-8 string exceeds {MAX_MUTF8_BYTES} bytes ({len(raw)})")
        return raw
    out = bytearray()
    for ch in s:
        cp = ord(ch)
        if 0x0001 <= cp <= 0x007F:
            out.append(cp)
        elif cp == 0x0000 or cp <= 0x07FF:
            out.append(0xC0 | (cp >> 6))
            out.append(0x80 | (cp & 0x3F))
        elif cp <= 0xFFFF:
            if 0xD800 <= cp <= 0xDFFF:
                raise FormatError(f"Surrogate code point U+{cp:04X} not allowed in NBT string")
            out.append(0xE0 | (cp >> 12))
            out.append(0x80 | ((cp >> 6) & 0x3F))
            out.append(0x80 | (cp & 0x3F))
        else:
            adj = cp - 0x10000
            hi = 0xD800 | (adj >> 10)
            lo = 0xDC00 | (adj & 0x3FF)
            for unit in (hi, lo):
                out.append(0xE0 | (unit >> 12))
                out.append(0x80 | ((unit >> 6) & 0x3F))
                out.append(0x80 | (unit & 0x3F))
    if len(out) > MAX_MUTF8_BYTES:
        raise FormatError(f"MUTF-8 string exceeds {MAX_MUTF8_BYTES} bytes ({len(out)})")
    return bytes(out)


def _write_nbt_utf(out: bytearray, s: str) -> None:
    raw = encode_mutf8(s)
    out.extend(struct.pack(">H", len(raw)))
    out.extend(raw)


def _write_nbt_payload(tag: NbtTag, out: bytearray, depth: int) -> None:
    if depth > MAX_NBT_DEPTH:
        raise FormatError(f"NBT nesting depth exceeded {MAX_NBT_DEPTH}")
    tid = tag.tag_id
    val = tag.value
    if tid == TAG_BYTE:
        out.extend(struct.pack(">b", val))
    elif tid == TAG_SHORT:
        out.extend(struct.pack(">h", val))
    elif tid == TAG_INT:
        out.extend(struct.pack(">i", val))
    elif tid == TAG_LONG:
        out.extend(struct.pack(">q", val))
    elif tid == TAG_FLOAT:
        out.extend(struct.pack(">f", val))
    elif tid == TAG_DOUBLE:
        out.extend(struct.pack(">d", val))
    elif tid == TAG_BYTE_ARRAY:
        out.extend(struct.pack(">i", len(val)))
        for b in val:
            out.extend(struct.pack(">b", b))
    elif tid == TAG_STRING:
        _write_nbt_utf(out, val)
    elif tid == TAG_LIST:
        elem_id = TAG_END
        for el in val:
            if el.tag_id == TAG_END:
                raise FormatError("TAG_End is not allowed inside TAG_List")
            if elem_id == TAG_END:
                elem_id = el.tag_id
            elif elem_id != el.tag_id:
                elem_id = TAG_COMPOUND
                break
        out.append(elem_id)
        out.extend(struct.pack(">i", len(val)))
        for el in val:
            if elem_id != TAG_COMPOUND:
                _write_nbt_payload(el, out, depth + 1)
            else:
                if el.tag_id == TAG_COMPOUND and not (len(el.value) == 1 and "" in el.value):
                    wrapped = el
                else:
                    wrapped = NbtTag(TAG_COMPOUND, {"": el})
                _write_nbt_payload(wrapped, out, depth + 1)
    elif tid == TAG_COMPOUND:
        for k, v in val.items():
            if v.tag_id == TAG_END:
                raise FormatError(f"TAG_End is not allowed inside TAG_Compound key {k!r}")
            out.append(v.tag_id)
            _write_nbt_utf(out, k)
            _write_nbt_payload(v, out, depth + 1)
        out.append(TAG_END)
    elif tid == TAG_INT_ARRAY:
        out.extend(struct.pack(">i", len(val)))
        for n in val:
            out.extend(struct.pack(">i", n))
    elif tid == TAG_LONG_ARRAY:
        out.extend(struct.pack(">i", len(val)))
        for n in val:
            out.extend(struct.pack(">q", n))
    else:
        raise FormatError(f"Unsupported NBT tag id: {tid}")


def write_network_nbt(tag: NbtTag, out: bytearray) -> None:
    """Write nameless network binary NBT (`NbtIo.writeAnyTag` / 1.20.2+)."""
    if tag.tag_id == TAG_END:
        raise FormatError("Root registry entry NBT cannot be TAG_End")
    out.append(tag.tag_id)
    _write_nbt_payload(tag, out, 0)


def write_varint(out: bytearray, value: int) -> None:
    if value < 0 or value > 0x7FFFFFFF:
        raise FormatError(f"VarInt out of range: {value}")
    while True:
        low = value & 0x7F
        value >>= 7
        if value:
            out.append(low | 0x80)
        else:
            out.append(low)
            return


def write_mc_string(out: bytearray, s: str, max_chars: int = MAX_STRING_CHARS) -> None:
    utf16_len = len(s.encode("utf-16-le")) // 2
    if utf16_len > max_chars:
        raise FormatError(f"String exceeds {max_chars} UTF-16 code units")
    raw = s.encode("utf-8")
    if len(raw) > max_chars * 3:
        raise FormatError(f"String exceeds {max_chars * 3} UTF-8 bytes")
    write_varint(out, len(raw))
    out.extend(raw)


def validate_identifier(name: Any, context: str) -> str:
    if not isinstance(name, str) or not IDENT_RE.match(name):
        raise FormatError(f"{context}: invalid identifier {name!r}")
    if len(name) > MAX_STRING_CHARS:
        raise FormatError(f"{context}: identifier exceeds {MAX_STRING_CHARS} characters")
    return name


def _load_json_strict(path: Path) -> Any:
    def reject_constant(token: str) -> Any:
        raise FormatError(f"{path.name}: invalid JSON constant {token!r}")

    def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        obj: dict[str, Any] = {}
        for k, v in pairs:
            if k in obj:
                raise FormatError(f"{path.name}: duplicate JSON key {k!r}")
            obj[k] = v
        return obj

    try:
        raw = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise FormatError(f"failed to read {path}: {exc}") from exc
    try:
        return json.loads(
            raw,
            parse_constant=reject_constant,
            object_pairs_hook=reject_duplicate_keys,
        )
    except json.JSONDecodeError as exc:
        raise FormatError(f"{path.name}: malformed JSON: {exc}") from exc


def _validate_meta_if_present(data_dir: Path) -> None:
    meta_path = data_dir / "meta.json"
    if not meta_path.exists():
        return
    if not meta_path.is_file():
        raise FormatError("meta.json exists but is not a regular file")
    meta = _load_json_strict(meta_path)
    if not isinstance(meta, dict):
        raise FormatError("meta.json: root must be a JSON object")
    proto = meta.get("protocol_version")
    if proto is not None:
        if type(proto) is not int or proto not in SUPPORTED_PROTOCOLS:
            raise FormatError(
                f"meta.json: unsupported protocol_version {proto!r} "
                f"(expected one of {sorted(SUPPORTED_PROTOCOLS)})"
            )
    ver_id = meta.get("id")
    if ver_id is not None and (not isinstance(ver_id, str) or not ver_id.startswith("26.4")):
        raise FormatError(f"meta.json: unexpected version id {ver_id!r} (expected 26.4*)")


def build_registry_bodies(vanilla_data_dir: Path) -> tuple[list[bytes], int]:
    if not vanilla_data_dir.is_dir():
        raise FormatError(f"--vanilla-data path is not a directory: {vanilla_data_dir}")
    data_dir = vanilla_data_dir / "data"
    if not data_dir.is_dir():
        raise FormatError(f"missing data directory under --vanilla-data: {data_dir}")
    _validate_meta_if_present(data_dir)

    synced_path = data_dir / "synced_registries.json"
    if not synced_path.is_file():
        raise FormatError(f"missing synced_registries.json: {synced_path}")

    doc = _load_json_strict(synced_path)
    if not isinstance(doc, dict):
        raise FormatError("synced_registries.json: root must be a JSON object")
    regs = doc.get("registries")
    if not isinstance(regs, list) or not regs:
        raise FormatError("synced_registries.json: 'registries' must be a non-empty array")

    bodies: list[bytes] = []
    seen_regs: set[str] = set()
    total_entries = 0

    for ri, reg in enumerate(regs):
        if not isinstance(reg, dict):
            raise FormatError(f"registry[{ri}]: expected JSON object")
        reg_name = validate_identifier(reg.get("name"), f"registry[{ri}].name")
        if reg_name in seen_regs:
            raise FormatError(f"duplicate registry name: {reg_name}")
        seen_regs.add(reg_name)

        entries = reg.get("entries")
        if not isinstance(entries, list) or not entries:
            raise FormatError(f"registry {reg_name}: 'entries' must be a non-empty array")

        body = bytearray()
        write_mc_string(body, reg_name)
        write_varint(body, len(entries))

        seen_entries: set[str] = set()
        for ei, entry in enumerate(entries):
            if not isinstance(entry, dict):
                raise FormatError(f"registry {reg_name}[{ei}]: expected JSON object")
            entry_name = validate_identifier(entry.get("name"), f"registry {reg_name}[{ei}].name")
            if entry_name in seen_entries:
                raise FormatError(f"registry {reg_name}: duplicate entry name {entry_name}")
            seen_entries.add(entry_name)

            if "data" not in entry or not isinstance(entry["data"], str):
                raise FormatError(f"registry {reg_name} entry {entry_name}: 'data' must be a string")
            snbt = entry["data"]

            write_mc_string(body, entry_name)
            if snbt == "":
                body.append(0)
            else:
                try:
                    tag = parse_snbt(snbt)
                except FormatError as exc:
                    raise FormatError(
                        f"registry {reg_name} entry {entry_name}: invalid SNBT: {exc}"
                    ) from exc
                body.append(1)
                write_network_nbt(tag, body)

        if len(body) == 0 or len(body) > MAX_PACKET_BODY_BYTES:
            raise FormatError(
                f"registry {reg_name}: encoded body size {len(body)} exceeds "
                f"limit {MAX_PACKET_BODY_BYTES}"
            )
        bodies.append(bytes(body))
        total_entries += len(entries)

    return bodies, total_entries


def write_xar1_atomic(out_path: Path, bodies: list[bytes]) -> int:
    if out_path.exists() and out_path.is_dir():
        raise FormatError(f"--out path is a directory: {out_path}")
    parent = out_path.parent
    parent.mkdir(parents=True, exist_ok=True)

    total_bytes = len(MAGIC)
    tmp_path: str | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb",
            dir=str(parent),
            prefix=".auth-registries.",
            suffix=".tmp",
            delete=False,
        ) as fh:
            tmp_path = fh.name
            fh.write(MAGIC)
            for body in bodies:
                if len(body) == 0 or len(body) > 0xFFFFFFFF:
                    raise FormatError(f"record body length out of u32 bounds: {len(body)}")
                fh.write(struct.pack(">I", len(body)))
                fh.write(body)
                total_bytes += 4 + len(body)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_path, out_path)
        tmp_path = None
    finally:
        if tmp_path is not None:
            try:
                os.unlink(tmp_path)
            except OSError:
                pass
    return total_bytes


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Generate an XAR1 archive of full 26.4 configuration registry_data "
            "packet bodies from local vanilla-data/data/synced_registries.json."
        )
    )
    parser.add_argument(
        "--vanilla-data",
        required=True,
        type=Path,
        help="Path to an already extracted local vanilla-data directory.",
    )
    parser.add_argument(
        "--out",
        required=True,
        type=Path,
        help="Destination path for the generated XAR1 binary file.",
    )
    args = parser.parse_args(argv)

    try:
        bodies, total_entries = build_registry_bodies(args.vanilla_data)
        total_bytes = write_xar1_atomic(args.out, bodies)
    except (FormatError, OSError, struct.error) as exc:
        print(f"auth_registries: error: {exc}", file=sys.stderr)
        return 1

    print(
        f"auth_registries: wrote {len(bodies)} registries "
        f"({total_entries} entries, {total_bytes} bytes) to {args.out}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
