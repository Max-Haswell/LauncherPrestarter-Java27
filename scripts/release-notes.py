#!/usr/bin/env python3
"""Generate GitHub release notes for a Prestarter release.

The commit table contains the changes since the previous release tag. Service
version commits marked with [skip ci] are omitted.
"""
from __future__ import annotations

import argparse
import os
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# Для старых английских commit-сообщений перевод задаётся явно.
RUSSIAN_DESCRIPTIONS = {
    "a95c466e86b38262f8d8a7deb479d5d6ec2805d0": (
        "Технические изменения: опубликовано исправление жизненного цикла Java"
    ),
}

COMMIT_PREFIXES = {
    "feat": "Новая возможность",
    "fix": "Исправление",
    "chore": "Технические изменения",
    "docs": "Документация",
    "refactor": "Рефакторинг",
    "test": "Тесты",
    "build": "Сборка",
    "ci": "Настройки автоматизации",
    "revert": "Откат",
}

CYRILLIC = re.compile(r"[А-Яа-яЁё]")


def russian_description(sha: str, subject: str) -> str:
    """Возвращает описание на русском, не допуская английского текста в релиз."""
    if sha in RUSSIAN_DESCRIPTIONS:
        return RUSSIAN_DESCRIPTIONS[sha]

    # Version commits are the release summary when feature commits use [skip ci].
    # Do not expose service wording or CI markers in the player-facing table.
    subject = re.sub(r"\s*\[skip ci\]\s*$", "", subject, flags=re.IGNORECASE)
    subject = re.sub(r"^Подготовить\s+v\d+\s*:\s*", "", subject, flags=re.IGNORECASE)
    match = re.match(
        r"^(feat|fix|chore|docs|refactor|test|build|ci|revert)(?:\([^)]*\))?!?:\s*(.+)$",
        subject,
        re.IGNORECASE,
    )
    description = match.group(2) if match else subject
    if not CYRILLIC.search(description):
        raise ValueError(
            f"Описание изменения {sha[:7]} должно быть на русском. "
            f"Исправьте сообщение о коммите или добавьте перевод в RUSSIAN_DESCRIPTIONS: {subject}"
        )

    if match:
        prefix = COMMIT_PREFIXES[match.group(1).lower()]
        return f"{prefix}: {description}"
    return subject


def git_output(*args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def resolve_commit(ref: str) -> str:
    return git_output("rev-parse", f"{ref}^{{commit}}")


def is_ancestor(ancestor: str, descendant: str) -> bool:
    result = subprocess.run(
        ["git", "merge-base", "--is-ancestor", ancestor, descendant],
        cwd=ROOT,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.returncode == 0


def tag_major(tag: str) -> int:
    match = re.fullmatch(r"v(\d+)", tag)
    return int(match.group(1)) if match else -1


def previous_release_tag(target: str, current_tag: str | None = None) -> str | None:
    """Return the closest release tag that is an ancestor of target.

    A tag pointing at target itself is not a previous release. This matters when
    notes are regenerated for an already published release.
    """
    target_commit = resolve_commit(target)
    candidates: list[tuple[int, str]] = []
    for tag in git_output("tag", "--list", "v*").splitlines():
        try:
            tag_commit = resolve_commit(tag)
        except subprocess.CalledProcessError:
            continue
        if tag == current_tag or tag_commit == target_commit or not is_ancestor(tag_commit, target_commit):
            continue
        distance = int(git_output("rev-list", "--count", f"{tag_commit}..{target_commit}"))
        candidates.append((distance, tag))
    if not candidates:
        return None
    return min(candidates, key=lambda item: (item[0], -tag_major(item[1]), item[1]))[1]


def repository_name(explicit: str) -> str:
    if explicit:
        return explicit
    if os.environ.get("GITHUB_REPOSITORY"):
        return os.environ["GITHUB_REPOSITORY"]
    try:
        remote = git_output("remote", "get-url", "origin").removesuffix(".git")
    except subprocess.CalledProcessError:
        return ""
    match = re.search(r"github\.com[:/]([^/]+/[^/]+)$", remote)
    return match.group(1) if match else ""


def markdown_cell(value: str) -> str:
    return value.replace("\r", " ").replace("\n", " ").replace("|", "\\|")


def release_commits(target: str, previous_tag: str | None) -> list[tuple[str, str]]:
    revision = f"{previous_tag}..{target}" if previous_tag else target
    output = git_output(
        "log",
        "--no-merges",
        "--reverse",
        "--format=%H%x1f%s",
        revision,
    )
    commits: list[tuple[str, str]] = []
    for line in output.splitlines():
        if not line or "\x1f" not in line:
            continue
        sha, subject = line.split("\x1f", 1)
        # Only service version commits are omitted. Feature/fix commits often carry
        # [skip ci] to avoid a release loop, but their changes still belong in notes.
        if re.match(r"^chore:\s*release\s+v\d+\b", subject, re.IGNORECASE):
            continue
        if "[skip ci]" in subject.casefold() and re.match(
            r"^Подготовить\s+v\d+\s*:", subject, re.IGNORECASE
        ):
            continue
        commits.append((sha, subject))
    return commits


def render_notes(target: str, previous_tag: str | None, repository: str) -> str:
    commits = release_commits(target, previous_tag)
    lines = [
        "## Внесённые изменения",
        "",
        "| # | Описание изменения | Коммит |",
        "| --- | --- | --- |",
    ]
    if not commits:
        lines.append("| 1 | Нет изменений с предыдущего релиза | — |")
    for number, (sha, subject) in enumerate(commits, start=1):
        short_sha = sha[:7]
        if repository:
            commit = f"[{short_sha}](https://github.com/{repository}/commit/{sha})"
        else:
            commit = f"`{short_sha}`"
        description = russian_description(sha, subject)
        lines.append(f"| {number} | {markdown_cell(description)} | {commit} |")

    lines.extend(
        [
            "",
            "## Установка",
            "",
            "1. Скачайте файл для вашей системы: `Prestarter.exe` (Windows x86_64), `Prestarter-arm64.exe` (Windows ARM64) или `Prestarter-linux-x86_64` (Linux x86_64).",
            "2. Поместите выбранный файл в рабочую папку LaunchServer.",
            "3. Выполните `modules load Prestarter` и `build`.",
        ]
    )
    # The Java server address is build configuration, not a player installation step.
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="release tag, for example v13")
    parser.add_argument("--target", required=True, help="commit or ref being released")
    parser.add_argument("--previous-tag", help="previous release tag; detected automatically by default")
    parser.add_argument("--repository", default="", help="GitHub owner/repository; detected by default")
    args = parser.parse_args()

    previous_tag = args.previous_tag or previous_release_tag(args.target, args.tag)
    notes = render_notes(
        args.target,
        previous_tag,
        repository_name(args.repository),
    )
    print(notes, end="")


if __name__ == "__main__":
    main()
