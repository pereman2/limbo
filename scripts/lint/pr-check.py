#!/usr/bin/env python3
"""Checks the description of a pull request and the subjects of its commits against
the rules of CLAUDE.md ("Commits and pull requests") and .github/pull_request_template.md.

Usage: scripts/lint/pr-check.py --body-file FILE|- [--range BASE..HEAD]

Prints one line per problem, each saying what to do, and exits with status 1 if it
prints a problem.
"""

import argparse
import re
import subprocess
import sys

SECTIONS = ["Background", "Problem", "Solution", "Results"]

# A first word that ends in "ed" or "ing" but is a verb in the imperative mood.
IMPERATIVE_EXCEPTIONS = {
    "bed", "bleed", "breed", "bring", "embed", "exceed", "feed", "fling", "heed", "need",
    "proceed", "ring", "seed", "shed", "sing", "sling", "speed", "spring", "string",
    "succeed", "swing", "weed", "wing",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--body-file", required=True)
    parser.add_argument("--range")
    args = parser.parse_args()
    body = sys.stdin.read() if args.body_file == "-" else open(args.body_file).read()
    problems = check_body(body.replace("\r\n", "\n"))
    if args.range:
        problems += check_commits(args.range)
    for problem in problems:
        print(problem)
    return 1 if problems else 0


def check_body(body):
    problems = []
    if re.search(r"<!--.*?How to write the description.*?-->", body, flags=re.S):
        problems.append(
            "PR body: delete the HTML comment of the template. CLAUDE.md: do not copy the comment."
        )
    body = re.sub(r"<!--.*?-->", "", body, flags=re.S)
    headings = list(re.finditer(r"(?m)^#{1,6}[ \t]*([A-Za-z]+)[ \t]*:?[ \t]*$", body))
    for name in SECTIONS:
        index = next((i for i, h in enumerate(headings) if h.group(1).lower() == name.lower()), None)
        if index is None:
            problems.append("PR body: add the section '## %s' of .github/pull_request_template.md." % name)
            continue
        end = headings[index + 1].start() if index + 1 < len(headings) else len(body)
        if not body[headings[index].end():end].strip():
            problems.append("PR body: write the text of the section '## %s'." % name)
    return problems


def check_commits(revision_range):
    log = subprocess.run(
        ["git", "log", "--no-merges", "--format=%h %s", revision_range],
        check=True, capture_output=True, text=True,
    ).stdout
    commits = [line.split(" ", 1) for line in log.splitlines()]
    subjects = {subject for _, subject in commits}
    problems = []
    for sha, subject in commits:
        revert = re.match(r'Revert "(.*)"$', subject)
        if re.match(r"(fixup|squash|amend)!", subject):
            problems.append("commit %s: fold '%s' into the commit that it fixes (git rebase --autosquash)." % (sha, subject))
        elif revert and revert.group(1) in subjects:
            problems.append("commit %s: drop '%s' and the commit that it reverts. Both are in this PR." % (sha, subject))
        elif not revert:
            problems += ["commit %s: %s" % (sha, p) for p in check_subject(subject)]
    return problems


def check_subject(subject):
    """Checks a subject against `[scope: ]summary`: lowercase, imperative, no period."""
    scope = re.match(r"^([^\s:][^:]*): (.+)$", subject)
    summary = scope.group(2) if scope else subject
    if subject.endswith("."):
        return ["remove the period at the end of '%s'." % subject]
    first = summary.split(" ", 1)[0]
    if first.startswith("`") or is_identifier_or_acronym(first):
        return []
    if first[:1].isupper():
        return ["write the summary in lowercase: '%s'." % subject]
    if re.search(r"(ed|ing)$", first) and first not in IMPERATIVE_EXCEPTIONS:
        return ["write the summary in the imperative mood ('add', not 'added' or 'adding'): '%s'." % subject]
    return []


def is_identifier_or_acronym(word):
    """An all-capital word (SQL, MVCC), or a word with a digit, an underscore, '::' or
    a capital letter after a lowercase one (ParseError, Vec3)."""
    letters = re.sub(r"[^A-Za-z]", "", word)
    if len(letters) >= 2 and letters.isupper():
        return True
    return bool(re.search(r"[0-9_]|::|[a-z][A-Z]", word))


if __name__ == "__main__":
    sys.exit(main())
