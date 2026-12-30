#!/usr/bin/env python3
"""Fails when the changes since <base> break a repository rule that review used to catch by eye."""

import re
import subprocess
import sys

COMMIT_SUBJECT = re.compile(r"^(feat|fix|perf|refactor|docs|test|build|ci|chore|style|revert)(\([a-z0-9/-]+\))?!?: \S")
MIGRATION = re.compile(r"^migrations/(\d{3})_[a-z0-9_]+\.sql$")


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout.splitlines()


def migration_problems(base):
    shipped = [path for path in git("ls-tree", "--name-only", base, "migrations/") if path.endswith(".sql")]
    highest = max(int(MIGRATION.match(path)[1]) for path in shipped if MIGRATION.match(path))
    changes = [line.split("\t") for line in git("diff", "--name-status", "--no-renames", base, "--", "migrations/")]
    changes += [["A", path] for path in git("ls-files", "--others", "--exclude-standard", "migrations/")]
    problems = []
    for status, path in changes:
        if status != "A":
            problems.append(f"{path}: shipped migrations are never edited or removed; add a new one instead")
        elif not (match := MIGRATION.match(path)):
            problems.append(f"{path}: name it migrations/NNN_snake_case.sql")
        elif int(match[1]) <= highest:
            problems.append(f"{path}: take a number above {highest:03}, the highest on the base branch")
    return problems


def commit_problems(base):
    subjects = git("log", "--no-merges", "--format=%s", f"{base}..HEAD")
    return [
        f'commit "{subject}": write it as a Conventional Commit, such as "fix(bot): ..."'
        for subject in subjects
        if not COMMIT_SUBJECT.match(subject)
    ]


def main():
    base = git("merge-base", sys.argv[1], "HEAD")[0]
    problems = migration_problems(base) + commit_problems(base)
    for problem in problems:
        print(problem, file=sys.stderr)
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
