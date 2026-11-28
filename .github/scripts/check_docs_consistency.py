#!/usr/bin/env python3
"""Documentation consistency guards for wagonet.

Every check here exists because a fact was duplicated across files and one copy
silently drifted, shipping a wrong statement to crates.io / docs.rs. The rule is:
each fact lives in exactly one place and everything else links to it. Where a
fact must appear in prose more than once (MSRV, buffer size), these guards make
the drift fail the build instead of the release.

Run locally:  python3 .github/scripts/check_docs_consistency.py
Exit code 0 = all guards pass, 1 = at least one violation (printed to stdout).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Files that ship to the public: the crate, the repo docs, and CI.
PUBLIC_GLOBS = [
    "README.md",
    "SECURITY.md",
    "CONTRIBUTING.md",
    "CODE_OF_CONDUCT.md",
    "TODO.md",
    "CHANGELOG.md",
    "docs/*.md",
    "src/**/*.rs",
    "examples/**/*.rs",
    "tests/**/*.rs",
    ".github/workflows/*.yml",
]

# Async client setters and fallible sync setters. A call to any of these that
# ends in a bare `;` silently drops a future or a `Result`.
GUARDED_CALLS = ("set_keep_alive", "set_timeout_config", "set_max_buffer_size")

# Markers that prove the return value was consumed rather than dropped.
CONSUMED = (".await", "?", "unwrap", "expect", "is_ok", "is_err", "ok()", "unwrap_err")

failures: list[str] = []


def fail(msg: str) -> None:
    failures.append(msg)


def public_files() -> list[Path]:
    files: list[Path] = []
    for pattern in PUBLIC_GLOBS:
        files.extend(p for p in ROOT.glob(pattern) if p.is_file())
    return sorted(set(files))


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


# --------------------------------------------------------------------------
# 1. MSRV: Cargo.toml `rust-version` is the single source of truth.
# --------------------------------------------------------------------------
def check_msrv() -> None:
    cargo = read(ROOT / "Cargo.toml")
    m = re.search(r'^rust-version\s*=\s*"([^"]+)"', cargo, re.MULTILINE)
    if not m:
        fail("Cargo.toml declares no `rust-version`; it is the MSRV source of truth")
        return
    truth = m.group(1)

    prose = {
        "README.md": re.compile(r"Rust\s+(\d+\.\d+)\s+or later"),
        "CONTRIBUTING.md": re.compile(r"Rust\s*>=\s*\*\*(\d+\.\d+)\*\*"),
    }
    for name, pattern in prose.items():
        path = ROOT / name
        if not path.exists():
            continue
        for stated in pattern.findall(read(path)):
            if stated != truth:
                fail(f"{name} states MSRV {stated}, but Cargo.toml rust-version is {truth}")

    # CI must derive the toolchain from Cargo.toml, never hardcode a second copy.
    ci = ROOT / ".github/workflows/ci.yml"
    if ci.exists():
        text = read(ci)
        if re.search(r"rust-toolchain@1\.\d+", text):
            fail(
                "ci.yml hardcodes a Rust toolchain version; read it from Cargo.toml "
                "(rust-version) so the MSRV cannot drift"
            )
        if truth not in text and "rust-version" not in text:
            fail("ci.yml does not reference the declared MSRV at all")


# --------------------------------------------------------------------------
# 2. Units: the buffer default is 10 MiB (10 * 1024 * 1024). "MB" is wrong.
# --------------------------------------------------------------------------
def check_units() -> None:
    # CHANGELOG.md is exempt: it is a historical record and legitimately quotes
    # superseded wording (including the old "10 MB") when describing a fix.
    for path in public_files():
        if path.name == "CHANGELOG.md":
            continue
        for n, line in enumerate(read(path).splitlines(), 1):
            if re.search(r"\b\d+(\.\d+)?\s+MB\b", line):
                fail(f"{path.relative_to(ROOT)}:{n} uses MB; the default is 10 MiB (10 * 1024 * 1024)")


# --------------------------------------------------------------------------
# 3. Internal process must never be referenced from published files.
# --------------------------------------------------------------------------
def check_no_internal_refs() -> None:
    needles = ("AGENTS.md", "docs/tasks", "_AUDIT_REPORT", "open_source_roadmap")
    for path in public_files():
        for n, line in enumerate(read(path).splitlines(), 1):
            for needle in needles:
                if needle in line:
                    fail(f"{path.relative_to(ROOT)}:{n} references internal '{needle}'")


# --------------------------------------------------------------------------
# Doc-comment helpers: group `///` / `//!` lines into blocks and pull out the
# fenced code examples inside them.
# --------------------------------------------------------------------------
def doc_blocks(path: Path) -> list[tuple[int, str]]:
    """Yield (first_line_number, block_text) for each contiguous doc comment."""
    blocks: list[tuple[int, str]] = []
    current: list[str] = []
    start = 0
    for n, line in enumerate(read(path).splitlines(), 1):
        m = re.match(r"\s*(///|//!)\s?(.*)$", line)
        if m:
            if not current:
                start = n
            current.append(m.group(2))
        else:
            if current:
                blocks.append((start, "\n".join(current)))
                current = []
    if current:
        blocks.append((start, "\n".join(current)))
    return blocks


def fenced_code(block: str) -> list[str]:
    """Return the contents of ``` fences inside a doc block."""
    out: list[str] = []
    inside: list[str] | None = None
    for line in block.splitlines():
        if inside is None:
            if line.strip().startswith("```"):
                inside = []
        else:
            if line.strip().startswith("```"):
                out.append("\n".join(inside))
                inside = None
            else:
                inside.append(line)
    return out


def match_paren(text: str, open_idx: int) -> int:
    """Index of the `)` closing the `(` at open_idx, or -1."""
    depth = 0
    for i in range(open_idx, len(text)):
        c = text[i]
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                return i
    return -1


# --------------------------------------------------------------------------
# 4. Dead doc examples: a guarded call must not end in a bare `;`.
# --------------------------------------------------------------------------
def check_dead_examples() -> None:
    for path in public_files():
        if path.suffix != ".rs":
            continue
        rel = path.relative_to(ROOT)
        for start, block in doc_blocks(path):
            for code in fenced_code(block):
                for name in GUARDED_CALLS:
                    for m in re.finditer(rf"\b{name}\s*\(", code):
                        close = match_paren(code, m.end() - 1)
                        if close == -1:
                            continue
                        tail_end = code.find(";", close)
                        if tail_end == -1 or tail_end - close > 200:
                            continue  # prose or unterminated; not a statement
                        tail = code[close + 1 : tail_end].strip()
                        before = code[: m.start()].rstrip()
                        if not tail and before.endswith("="):
                            continue  # assigned, e.g. `let _ = foo.set_x(..);`
                        if not tail or not any(mark in tail for mark in CONSUMED):
                            line = start + code[: m.start()].count("\n")
                            fail(
                                f"{rel}:~{line} `{name}(..)` ends in a bare `;` — the "
                                f"future/Result is dropped, so the call does nothing. "
                                f"Use `.await`, `.await?` or `?`."
                            )


# --------------------------------------------------------------------------
# 5. Duplicated section headings inside one doc block.
# --------------------------------------------------------------------------
def check_duplicate_headings() -> None:
    for path in public_files():
        if path.suffix != ".rs":
            continue
        rel = path.relative_to(ROOT)
        for start, block in doc_blocks(path):
            seen: dict[str, int] = {}
            for offset, line in enumerate(block.splitlines()):
                h = re.match(r"^(#+)\s+(.+?)\s*$", line)
                if h:
                    title = h.group(2).strip().lower()
                    if title in seen:
                        fail(
                            f"{rel}:{start + offset} duplicates the doc heading "
                            f"'{h.group(2)}' first seen at line {seen[title]}"
                        )
                    else:
                        seen[title] = start + offset


# --------------------------------------------------------------------------
# 6. Mermaid: syntax GitHub's renderer rejects outright.
# --------------------------------------------------------------------------
def check_mermaid() -> None:
    for path in public_files():
        if path.suffix != ".md":
            continue
        rel = path.relative_to(ROOT)
        lines = read(path).splitlines()
        inside = False
        is_state = False
        for n, line in enumerate(lines, 1):
            if line.strip().startswith("```mermaid"):
                inside, is_state = True, False
                continue
            if inside and line.strip().startswith("```"):
                inside = False
                continue
            if not inside:
                continue
            if line.strip().startswith("stateDiagram"):
                is_state = True
            # `::` aborts the parse in any diagram type: the first colon opens
            # the label and the second one ends it mid-token.
            if "::" in line:
                fail(f"{rel}:{n} mermaid label contains '::', which breaks the parser")
            # In stateDiagram a transition label may not contain a second colon
            # at all. Sequence diagrams are exempt: their message text may.
            if is_state and "-->" in line and line.count(":") > 1:
                fail(f"{rel}:{n} stateDiagram transition label contains an extra ':'")
            # Inline HTML is rejected by this repo's mermaid tooling.
            if re.search(r"</?[a-zA-Z][^>]*>", line):
                fail(f"{rel}:{n} mermaid block contains inline HTML")


def main() -> int:
    check_msrv()
    check_units()
    check_no_internal_refs()
    check_dead_examples()
    check_duplicate_headings()
    check_mermaid()

    if failures:
        print(f"docs consistency: {len(failures)} violation(s)\n")
        for f in failures:
            print(f"  - {f}")
        return 1
    print("docs consistency: all guards passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
