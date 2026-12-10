#!/bin/sh
# Runs the ast-grep rules in scripts/lint/new-code-rules/ on the lines that a
# branch adds. The tree breaks these rules in old code, so a rule reports only a
# match that starts on an added line. Old matches stay until someone fixes them.
#
# Usage: scripts/lint/run-new-code.sh [base] [head]
#   base  defaults to the merge base of origin/main and head
#   head  defaults to HEAD (committed code only, as in scripts/new-definitions.sh,
#         so that CI and a run on a past commit check the same thing)
#
# Prints each match as file:line: rule id: message. Exits 1 if a match has
# severity error.
set -eu
cd "$(git rev-parse --show-toplevel)"
root=$(pwd)
head=${2:-HEAD}
base=${1:-$(git merge-base origin/main "$head")}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git diff -z --name-only --diff-filter=AMR "$base" "$head" -- '*.rs' > "$tmp/files"
[ -s "$tmp/files" ] || exit 0
git diff -U0 --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ "$base" "$head" -- '*.rs' > "$tmp/diff"

# Write the changed files of head into $tmp/tree, through a separate index so
# that the index of the checkout does not change. The rules select files by
# paths relative to the directory that ast-grep runs in.
GIT_INDEX_FILE="$tmp/index" git read-tree "$head"
GIT_INDEX_FILE="$tmp/index" git checkout-index --prefix="$tmp/tree/" -z --stdin < "$tmp/files"

cd "$tmp/tree"
# ast-grep exits 1 and prints a summary when it finds a match with severity
# error, also on lines that the branch does not add. The filter below decides.
# Other text on stderr means that ast-grep failed.
xargs -0 ast-grep scan --config "$root/sgconfig-new-code.yml" --json=stream \
    < "$tmp/files" > "$tmp/matches" 2> "$tmp/stderr" || true
if grep -v -e 'error(s) found in code' -e '^Help: Scan succeeded' -e '^$' "$tmp/stderr" >&2; then
    exit 2
fi
# A line that the diff removes in one place and adds in another only moves. It
# is old code, so a match on it does not count.
python3 -c '
import collections, json, re, sys

added = {}
removed = collections.Counter()
path = None
number = 0
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    if line.startswith("+++ "):
        path = line[6:].rstrip("\n") if line.startswith("+++ b/") else None
    elif line.startswith("--- "):
        pass
    elif line.startswith("@@"):
        number = int(re.match(r"@@ -\S+ \+(\d+)", line).group(1))
    elif line.startswith("+") and path:
        added.setdefault(path, {})[number] = line[1:].strip()
        number += 1
    elif line.startswith("-"):
        removed[line[1:].strip()] += 1
for lines in added.values():
    for number, text in list(lines.items()):
        if removed[text] > 0:
            removed[text] -= 1
            del lines[number]

failed = False
for line in sys.stdin:
    match = json.loads(line)
    number = match["range"]["start"]["line"] + 1
    if number in added.get(match["file"], ()):
        print("%s:%d: %s: %s" % (match["file"], number, match["ruleId"], match["message"]))
        failed = failed or match["severity"] == "error"
sys.exit(1 if failed else 0)
' "$tmp/diff" < "$tmp/matches"
