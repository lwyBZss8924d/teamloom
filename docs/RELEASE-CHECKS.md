# Checking an additive release

Use the scanner from a trusted local checkout. Leave the published history
unchanged. Supply the independently confirmed public base commit and the exact
candidate commit. A remote-tracking name alone can be stale.

```bash
export TEAMLOOM_HYGIENE_DENYLIST_FILE=/path/outside/checkouts/terms.txt
./scripts/check-release-range.sh "$published_base" "$candidate"
```

The script scans the repository in the current directory. The candidate
defaults to HEAD. It requires a complete local clone, a nonempty range and a
base that is an ancestor of the candidate. It does not fetch, check out,
rewrite or publish anything. Confirm that the two hashes printed in the report
match the intended branch update. Recheck if either changes.

For every commit in the range, including merged side branches, the scanner
checks raw commit metadata and message, all tracked path names, and file
contents as stored in Git. This includes test fixtures, deleted intermediate
versions and symbolic link text. Identical path/blob pairs are checked once.
Submodules fail closed. Author and committer addresses must use GitHub's
noreply service. Read failure or a finding prevents a pass. Diagnostics give
a commit or blob ID and rule without printing the matching content.

Use a private, nonempty UTF-8 file with one case-insensitive substring per
line. Blank lines and lines beginning with a hash are ignored. Include
private project and organization names, personal names, host aliases and
other identifying strings. Keep it outside both repositories. Give only
trusted release jobs access to this file. A normal `cargo test-all` without
it warns about reduced coverage. Setting `TEAMLOOM_RELEASE=1` requires it for
the working-tree test as well.

The built-in checks flag common credential patterns, personal email, UUIDs,
private IPv4 and shared address space, local hostnames and workstation paths.
Reviewed detector literals and three public rejection fixtures use exact
file and trimmed-line digests. New lines receive the full checks. External
denylist matches always fail, including on those samples.

This is a pattern check. It cannot identify every private name, encoded or
obfuscated secret, embedded archive, or external LFS payload. The scope is
the outgoing commit range only. Earlier published commits, tag objects,
branches outside the range, notes and generated artifacts require separate
review. Keep local proof notes private.
