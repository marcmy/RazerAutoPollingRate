#!/usr/bin/env bash
set -euo pipefail

repo_dir="$PWD"
base="$(git rev-parse HEAD)"
upstream="$(git rev-parse "$UPSTREAM_REF^{commit}")"
if git merge-base --is-ancestor "$upstream" "$base"; then
    echo "$FORK_BRANCH already contains $UPSTREAM_NAME."
    exit 0
fi

# These paths carry the fork's CI, maintenance scripts and Dependabot configuration.
protected_paths=(.github/workflows .github/actions .github/scripts .github/dependabot.yml)
branch_prefix="upstream-conflict/$FORK_BRANCH/"
branch="$branch_prefix${upstream:0:12}-${base:0:12}"
tmp="$(mktemp -d)"
probe="$tmp/probe"
candidate="$tmp/candidate"
cleanup() {
    cd "$repo_dir"
    git worktree remove --force "$probe" >/dev/null 2>&1 || true
    git worktree remove --force "$candidate" >/dev/null 2>&1 || true
    rm -rf "$tmp"
}
trap cleanup EXIT

# A sync job can pass its in-progress merge after applying repository-specific fixes.
if git rev-parse --verify -q MERGE_HEAD >/dev/null; then
    test "$(git rev-parse MERGE_HEAD)" = "$upstream"
    git diff --name-only --diff-filter=U -z > "$tmp/unmerged"
else
    git worktree add --quiet --detach "$probe" "$base"
    git -C "$probe" -c user.name=github-actions -c user.email=github-actions@users.noreply.github.com \
        merge --no-commit --no-ff "$upstream" || {
            git -C "$probe" rev-parse --verify -q MERGE_HEAD >/dev/null || exit 1
        }
    git -C "$probe" diff --name-only --diff-filter=U -z > "$tmp/unmerged"
fi

conflicts=()
while IFS= read -r -d '' path; do
    case "$path" in
        .github/workflows|.github/workflows/*|.github/actions|.github/actions/*|.github/scripts|.github/scripts/*|.github/dependabot.yml)
            ;;
        *)
            conflicts+=("$path")
            ;;
    esac
done < "$tmp/unmerged"

if (( ${#conflicts[@]} == 0 )); then
    echo "No upstream source conflicts against $FORK_BRANCH."
    exit 0
fi

# Keep one open PR per target branch and leave any maintainer resolutions intact.
existing="$(gh pr list --repo "$GH_REPO" --state open --base "$FORK_BRANCH" --limit 100 \
    --json headRefName,url | jq -r --arg prefix "$branch_prefix" \
    '[.[] | select(.headRefName | startswith($prefix))][0].url // empty')"
if [[ -n "$existing" ]]; then
    echo "An upstream conflict PR is already open for $FORK_BRANCH: $existing"
    exit 0
fi

# Check out upstream afresh. Switching an aborted merge in place can leave files
# dirty when the two branches use different Git attributes.
git worktree add --quiet --detach "$candidate" "$upstream"
cd "$candidate"
for path in "${protected_paths[@]}"; do
    git rm -r -q -f --ignore-unmatch -- "$path"
    if git cat-file -e "$base:$path" 2>/dev/null; then
        git checkout "$base" -- "$path"
    fi
done
if ! git diff --cached --quiet; then
    # Reuse the same commit after a partial failure so the branch push is retryable.
    timestamp="$(git show -s --format=%cI "$upstream")"
    GIT_AUTHOR_DATE="$timestamp" GIT_COMMITTER_DATE="$timestamp" \
        git -c user.name='github-actions[bot]' \
        -c user.email=41898282+github-actions[bot]@users.noreply.github.com \
        -c commit.gpgsign=false commit --quiet -m "Preserve fork automation for $FORK_BRANCH"
fi
git diff --exit-code "$base" HEAD -- "${protected_paths[@]}"
git -c http.https://github.com/.extraheader= -c credential.helper= \
    -c 'credential.helper=!gh auth git-credential' push origin "HEAD:refs/heads/$branch"

{
    printf 'Merging %s (%s) into %s needs conflict resolution.\n\n' \
        "$UPSTREAM_NAME" "$upstream" "$FORK_BRANCH"
    printf 'Conflicting paths (shell-escaped):\n\n'
    for path in "${conflicts[@]}"; do
        printf '    %q\n' "$path"
    done
    printf '\nResolve the merge on this branch. Use a merge commit when merging the PR to retain upstream ancestry.\n'
} > "$tmp/pr.md"
gh pr create --repo "$GH_REPO" --base "$FORK_BRANCH" --head "$branch" \
    --title "Resolve upstream merge conflicts on $FORK_BRANCH" --body-file "$tmp/pr.md"
