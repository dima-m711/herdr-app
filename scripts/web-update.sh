#!/bin/bash
# Keeps a fork on top of upstream and reinstalls Herdr Web.app.
#
# The base branch mirrors #1787 (herdrdev/herdr-app pull/1787/head), with a patch branch
# on top. Rebase the base onto origin/master (taking #1787's new head first when it moved),
# then rebase the patch onto the base, stopping on conflicts. Run just check, build and
# install (leaving a running Herdr Web alone), then push both with --force-with-lease.
#
#   scripts/web-update.sh             all of it
#   scripts/web-update.sh --no-push   everything but the push
#
# Settings: WEB_REMOTE (default fork), WEB_BASE_BRANCH (default main),
# WEB_PATCH_BRANCH (default herdr-web). Local branches are named <remote>/<branch>;
# the remote uses the branch names without the prefix. Check out the local patch first.
set -euo pipefail

# The rebase rewrites this file, and bash reads a script as it runs: run from a copy.
if [[ -z ${WEB_UPDATE_COPY:-} ]]; then
  copy=$(mktemp "${TMPDIR:-/tmp}/web-update.XXXXXX")
  cp "$0" "$copy"
  WEB_UPDATE_COPY=1 WEB_UPDATE_SRC=$(cd "$(dirname "$0")/.." && pwd) exec bash "$copy" "$@"
fi

push=1
[[ ${1:-} == --no-push ]] && push=0
src=$WEB_UPDATE_SRC
cd "$src"
remote=${WEB_REMOTE:-fork}
base_branch=${WEB_BASE_BRANCH:-main}
patch_branch=${WEB_PATCH_BRANCH:-herdr-web}
main=$remote/$base_branch
patch=$remote/$patch_branch
known_failures="a_readonly_script_editor_remains_selectable"
log_dir=$src/target/web-app
mkdir -p "$log_dir"

say() { echo "web-update: $*"; }
stop() { echo "web-update: $*" >&2; exit 1; }
sha() { git rev-parse --verify --quiet "$1"; }

[[ $(git symbolic-ref --short HEAD) == "$patch" ]] || stop "check out $patch first"
[[ -z $(git status --porcelain --untracked-files=no) ]] || stop "commit or stash your changes first"

git fetch --quiet origin master
git fetch --quiet origin "+pull/1787/head:refs/remotes/origin/pr-1787"
git fetch --quiet "$remote"
master=$(sha refs/remotes/origin/master)
pr=$(sha refs/remotes/origin/pr-1787)
old_main=$(sha "refs/heads/$main")
old_patch=$(sha "refs/heads/$patch")
remote_main=$(sha "refs/remotes/$remote/$base_branch")
remote_patch=$(sha "refs/remotes/$remote/$patch_branch")
say "origin/master $(git rev-parse --short "$master"), #1787 $(git rev-parse --short "$pr"), $main $(git rev-parse --short "$old_main"), $patch $(git rev-parse --short "$old_patch")"

if ! git merge-base --is-ancestor "$pr" "$old_main" && [[ $(git patch-id --stable < <(git diff "$master...$pr") | cut -d' ' -f1) != $(git patch-id --stable < <(git diff "$master...$old_main") | cut -d' ' -f1) ]]; then
  say "#1787 moved: $main starts again from its head"
  git branch -f "$main" "$pr"
fi

if ! git rebase --quiet "$master" "$main"; then
  stop "conflict rebasing $main onto origin/master. Resolve and git rebase --continue, or git rebase --abort; then git switch $patch and run this again"
fi
new_main=$(sha "refs/heads/$main")
if ! git rebase --quiet --onto "$main" "$old_main" "$patch"; then
  stop "conflict rebasing $patch onto $main (from $(git rev-parse --short "$old_main")). Resolve and git rebase --continue, or git rebase --abort and git branch -f $main $old_main"
fi
new_patch=$(sha "refs/heads/$patch")
if [[ $new_main == "$old_main" && $new_patch == "$old_patch" ]]; then say "already on top of origin/master and #1787"; else say "$main $(git rev-parse --short "$new_main"), $patch $(git rev-parse --short "$new_patch")"; fi

toolchains=$src/../.toolchains
check_log=$log_dir/check.log
say "just check (log: $check_log)"
set +e
ZIG="$toolchains/zig-aarch64-macos-0.16.0/zig" RUSTUP_TOOLCHAIN=1.95.0 \
  PATH="$toolchains/bun-darwin-aarch64:$toolchains/cargo-about/bin:$toolchains/zig-aarch64-macos-0.16.0:$PATH" \
  just check > "$check_log" 2>&1
code=$?
set -e
if [[ $code -ne 0 ]]; then
  failed=$(grep -E '^test .* \.\.\. FAILED$' "$check_log" | sed -E 's/^test (.*) \.\.\. FAILED$/\1/' | sort -u)
  unknown=$(printf '%s\n' "$failed" | grep -v -F -f <(tr ' ' '\n' <<< "$known_failures") | grep . || true)
  [[ -n $failed && -z $unknown ]] || stop "just check failed (exit $code): ${unknown:-see $check_log}"
  say "just check: only the known failure(s): $(tr '\n' ' ' <<< "$failed")"
else
  say "just check: ok"
fi

set +e
scripts/web-build-app.sh
built=$?
set -e
[[ $built -eq 0 || $built -eq 3 ]] || stop "web-build-app failed (exit $built)"

if [[ $push -eq 1 ]]; then
  if [[ $new_main == "$remote_main" && $new_patch == "$remote_patch" ]]; then
    say "$remote remote already has both branches"
  else
    git push --quiet --force-with-lease="refs/heads/$base_branch:$remote_main" --force-with-lease="refs/heads/$patch_branch:$remote_patch" \
      "$remote" "refs/heads/$main:refs/heads/$base_branch" "refs/heads/$patch:refs/heads/$patch_branch"
    say "pushed $base_branch and $patch_branch to $remote"
  fi
fi
[[ $built -eq 3 ]] && say "the new app is built but not installed: quit Herdr Web first, then run scripts/web-build-app.sh"
say "done"
