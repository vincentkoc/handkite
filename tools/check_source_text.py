#!/usr/bin/env python3
"""Check English source and prose while preserving Unicode fixture values."""

import json
from pathlib import Path
import re
import subprocess
import unicodedata


TEXT_SUFFIXES = {
    ".css", ".html", ".js", ".json", ".lock", ".md", ".py", ".rs",
    ".sh", ".svg", ".toml", ".ts", ".txt", ".yaml", ".yml",
}
TEXT_NAMES = {".gitignore", "Caddyfile"}
UNICODE_FIXTURES = {
    "tools/benchmarks/notes-scroll.json",
    "tools/benchmarks/notes-typing.json",
}
OCR_MARKERS = ("\u8bf7\u8f93\u5165\u5bc6\u7801", "\u8f93\u5165\u9501\u5c4f\u5bc6\u7801", "\u9a8c\u8bc1\u7801")
OBSERVED_LABELS = {
    "\u5357\u5c71\u533a", "\u798f\u7530\u533a", "\u7f57\u6e56\u533a", "\u5b9d\u5b89\u533a",
    "\u9f99\u5c97\u533a", "\u9f99\u534e\u533a", "\u576a\u5c71\u533a", "\u5149\u660e\u533a",
    "\u5e7f\u4e1c\u7701", "\u6df1\u5733\u5e02",
}


def rust_comment_has_han(content: str) -> bool:
    tokens = re.compile(
        r"""r(?P<fence>\#*)".*?"(?P=fence)|'(?:\\.|[^'\\\n])'|"""
        r'"(?:\\.|[^"\\])*"|(?P<line>//[^\n]*)|(?P<block>/\*)',
        re.DOTALL,
    )
    offset = 0
    while match := tokens.search(content, offset):
        offset = match.end()
        if match["line"] is not None:
            if has_han(match[0]):
                return True
        elif match["block"] is not None:
            depth = 1
            while depth:
                delimiter = re.search(r"/\*|\*/", content[offset:])
                if delimiter is None:
                    offset = len(content)
                    break
                offset += delimiter.end()
                depth += 1 if delimiter[0] == "/*" else -1
            if has_han(content[match.start():offset]):
                return True
    return False


def mask_ocr_data(content: str) -> str:
    """Inspect named data regions, not arbitrary strings or comments."""
    if rust_comment_has_han(content):
        return content
    regions = (
        (r"(?ms)^pub\(super\) fn safe_context\(rows: &\[Text\]\) -> bool \{\n"
         r"    const BLOCKERS: &\[&str\] = &\[\n(?P<data>.*?)^    \];",
         tuple((marker, rf'(?m)^[ \t]*"{re.escape(marker)}",[ \t]*$')
               for marker in OCR_MARKERS)),
        (r"(?ms)^    fn invalid_results_and_authentication_prompts_refuse\(\) \{\n"
         r"(?P<data>.*?)^    \}\n",
         (("\u5357\u5c71\u533a",
           r'(?m)^[ \t]*text: "\u5357\u5c71\u533a"\.into\(\),[ \t]*$'),)),
    )
    for region, literals in regions:
        matches = list(re.finditer(region, content))
        if len(matches) != 1:
            continue
        match = matches[0]
        data = match["data"]
        for literal, pattern in literals:
            # Duplicate or changed data requires review; it is not a blanket exemption.
            if len(re.findall(pattern, data)) == 1:
                data = re.sub(pattern, lambda m: m[0].replace(literal, ""), data)
        content = content[:match.start("data")] + data + content[match.end("data"):]
    return content


def mask_documented_labels(content: str) -> str:
    def replace(match):
        label = match[1]
        return "" if label in OBSERVED_LABELS else match[0]

    # Keep HTML comments in the inspected text, even when they contain quoted labels.
    return re.sub(r"<!--.*?(?:-->|\Z)|\x60([^\x60\n]+)\x60",
                  replace, content, flags=re.DOTALL)


def has_han(value: str) -> bool:
    return any(
        unicodedata.name(char, "").startswith(
            ("CJK UNIFIED IDEOGRAPH", "CJK COMPATIBILITY IDEOGRAPH")
        )
        for char in value
    )


def unique_object(pairs: list[tuple[str, object]]) -> dict:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate fixture key")
        result[key] = value
    return result


def invalid_constant(_value: str) -> None:
    raise ValueError("invalid JSON constant")


def fixture_value(path: tuple) -> bool:
    if len(path) < 5 or path[:1] != ("cases",) or not isinstance(path[1], int):
        return False
    if path[2] == "measure":
        return path[3:] == ("expect", "text", "value")
    return (
        path[2] in ("prepare", "cleanup")
        and isinstance(path[3], int)
        and path[4:] == ("expect", "text", "value")
    )


def forbidden_han(relative: Path, content: str) -> bool:
    if relative.as_posix() not in UNICODE_FIXTURES:
        if relative.as_posix() == "crates/handkite-host/src/wda_adapter/ocr.rs":
            content = mask_ocr_data(content)
        elif relative.as_posix() == "VALIDATION.md":
            content = mask_documented_labels(content)
        return has_han(content)
    try:
        document = json.loads(content, object_pairs_hook=unique_object,
                              parse_constant=invalid_constant)
    except ValueError:
        return True

    def visit(value: object, path: tuple = ()) -> bool:
        if isinstance(value, dict):
            return any(has_han(key) or visit(child, (*path, key))
                       for key, child in value.items())
        if isinstance(value, list):
            return any(visit(child, (*path, index)) for index, child in enumerate(value))
        return isinstance(value, str) and not fixture_value(path) and has_han(value)

    return visit(document)


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "--stage", "-z"],
        check=True,
        capture_output=True,
    )
    checked = 0
    violations = []
    for entry in result.stdout.split(b"\0"):
        if not entry:
            continue
        metadata, name = entry.split(b"\t", 1)
        mode, object_id, stage = metadata.split(b" ")
        relative = Path(name.decode("utf-8"))
        if stage != b"0" or has_han(relative.as_posix()):
            violations.append(relative)
            continue
        if relative.suffix not in TEXT_SUFFIXES and relative.name not in TEXT_NAMES:
            continue
        path = root / relative
        if mode not in (b"100644", b"100755") or path.is_symlink():
            violations.append(relative)
            continue
        checked += 1
        try:
            staged = subprocess.run(
                ["git", "-C", str(root), "cat-file", "blob", object_id.decode("ascii")],
                check=True,
                capture_output=True,
            ).stdout.decode("utf-8")
            content = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError, subprocess.CalledProcessError):
            violations.append(relative)
            continue
        if forbidden_han(relative, staged) or forbidden_han(relative, content):
            violations.append(relative)
    for path in violations:
        print(f"source_han=found path={path}")
    if violations:
        return 1
    print(f"source_han=none checked={checked}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
