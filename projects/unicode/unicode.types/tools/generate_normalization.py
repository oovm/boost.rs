#!/usr/bin/env python3
"""生成 `src/tables/normalization.rs`。

只读取仓内入库的 UCD 输入文件（UnicodeData.txt、CompositionExclusions.txt），不联网、
不依赖第三方库，重复运行产出逐字节相同的文件。
用法：`python tools/generate_normalization.py`
"""

import hashlib
import os

GENERATOR_VERSION = 1
UNICODE_VERSION = "18.0.0"

CRATE_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UCD_DIR = os.path.join(CRATE_ROOT, "data", "ucd", UNICODE_VERSION)
UNICODE_DATA_PATH = os.path.join(UCD_DIR, "UnicodeData.txt")
EXCLUSIONS_PATH = os.path.join(UCD_DIR, "CompositionExclusions.txt")
OUTPUT_PATH = os.path.join(CRATE_ROOT, "src", "tables", "normalization.rs")


def read_input(path):
    with open(path, "rb") as handle:
        return handle.read()


def parse_unicode_data(raw):
    combining = {}
    canonical = {}
    compatibility = {}
    for line in raw.decode("utf-8").splitlines():
        if not line:
            continue
        fields = line.split(";")
        if len(fields) < 6:
            raise ValueError("unexpected UnicodeData line: %r" % line)
        name = fields[1]
        if name.endswith(", First>") or name.endswith(", Last>"):
            continue
        code_point = int(fields[0], 16)
        combining_class = int(fields[3])
        if combining_class != 0:
            if not 0 <= combining_class <= 255:
                raise ValueError("combining class out of range on %r" % line)
            combining[code_point] = combining_class
        decomposition = fields[5].strip()
        if not decomposition:
            continue
        if decomposition.startswith("<"):
            tag, _, rest = decomposition.partition(">")
            if not tag or not rest.strip():
                raise ValueError("malformed compatibility decomposition on %r" % line)
            sequence = [int(item, 16) for item in rest.split()]
            compatibility[code_point] = sequence
        else:
            sequence = [int(item, 16) for item in decomposition.split()]
            canonical[code_point] = sequence
    return combining, canonical, compatibility


def parse_exclusions(raw):
    exclusions = set()
    for line in raw.decode("utf-8").splitlines():
        text = line.split("#", 1)[0].strip()
        if not text:
            continue
        exclusions.add(int(text, 16))
    return exclusions


def build_composition(combining, canonical, exclusions):
    full_exclusions = set(exclusions)
    for code_point, sequence in canonical.items():
        if len(sequence) == 1:
            full_exclusions.add(code_point)
        elif sequence and combining.get(sequence[0], 0) != 0:
            full_exclusions.add(code_point)
    pairs = {}
    for code_point, sequence in canonical.items():
        if len(sequence) != 2 or code_point in full_exclusions:
            continue
        key = (sequence[0], sequence[1])
        if key in pairs:
            raise ValueError(
                "duplicate composition pair U+%04X U+%04X" % key
            )
        pairs[key] = code_point
    return pairs, full_exclusions


def format_codepoint(code_point):
    return "0x%04X" % code_point if code_point <= 0xFFFF else "0x%05X" % code_point


def render(combining, canonical, compatibility, composition, unicode_sha, exclusions_sha):
    lines = []
    lines.append("// 本文件由 `tools/generate_normalization.py` 生成，请勿手工修改。")
    lines.append("// 输入文件：`data/ucd/%s/UnicodeData.txt`" % UNICODE_VERSION)
    lines.append("// 输入 SHA-256：%s" % unicode_sha)
    lines.append("// 输入文件：`data/ucd/%s/CompositionExclusions.txt`" % UNICODE_VERSION)
    lines.append("// 输入 SHA-256：%s" % exclusions_sha)
    lines.append("// 生成器版本：%d" % GENERATOR_VERSION)
    lines.append("// Unicode 版本：%s" % UNICODE_VERSION)
    lines.append("")

    lines.append("/// 非零规范组合类（`Canonical_Combining_Class`）表，按码点升序。")
    lines.append("pub const CANONICAL_COMBINING_CLASS: &[(u32, u8)] = &[")
    for code_point in sorted(combining):
        lines.append("    (%s, %d)," % (format_codepoint(code_point), combining[code_point]))
    lines.append("];")
    lines.append("")

    lines.append("/// 规范分解映射表，按码点升序；值为原始映射，运行时继续递归分解。")
    lines.append("pub const CANONICAL_DECOMPOSITION: &[(u32, &[u32])] = &[")
    for code_point in sorted(canonical):
        sequence = ", ".join(format_codepoint(item) for item in canonical[code_point])
        lines.append("    (%s, &[%s])," % (format_codepoint(code_point), sequence))
    lines.append("];")
    lines.append("")

    lines.append("/// 兼容分解映射表，按码点升序；值为去掉标签后的原始映射。")
    lines.append("pub const COMPATIBILITY_DECOMPOSITION: &[(u32, &[u32])] = &[")
    for code_point in sorted(compatibility):
        sequence = ", ".join(format_codepoint(item) for item in compatibility[code_point])
        lines.append("    (%s, &[%s])," % (format_codepoint(code_point), sequence))
    lines.append("];")
    lines.append("")

    lines.append("/// 规范合成对 `(starter, combining, composite)`，按 pair 升序。")
    lines.append("pub const COMPOSITION: &[(u32, u32, u32)] = &[")
    for first, second in sorted(composition):
        lines.append(
            "    (%s, %s, %s),"
            % (format_codepoint(first), format_codepoint(second), format_codepoint(composition[(first, second)]))
        )
    lines.append("];")
    return "\n".join(lines) + "\n"


def main():
    unicode_raw = read_input(UNICODE_DATA_PATH)
    exclusions_raw = read_input(EXCLUSIONS_PATH)
    combining, canonical, compatibility = parse_unicode_data(unicode_raw)
    exclusions = parse_exclusions(exclusions_raw)
    composition, full_exclusions = build_composition(combining, canonical, exclusions)
    text = render(
        combining,
        canonical,
        compatibility,
        composition,
        hashlib.sha256(unicode_raw).hexdigest(),
        hashlib.sha256(exclusions_raw).hexdigest(),
    )
    os.makedirs(os.path.dirname(OUTPUT_PATH), exist_ok=True)
    with open(OUTPUT_PATH, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)
    print(
        "wrote %s (ccc=%d, canonical=%d, compatibility=%d, composition=%d, exclusions=%d)"
        % (
            os.path.relpath(OUTPUT_PATH, CRATE_ROOT),
            len(combining),
            len(canonical),
            len(compatibility),
            len(composition),
            len(full_exclusions),
        )
    )


if __name__ == "__main__":
    main()
