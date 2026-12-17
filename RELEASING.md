# Releasing

Windows releases are created by the **Release Windows** GitHub Actions workflow.

## Normal patch release

1. Open **Actions** in GitHub.
2. Select **Release Windows**.
3. Choose **Run workflow** on the `main` branch.
4. Leave **Version bump** set to `patch` and run it.

That is the entire release process. The workflow automatically:

- calculates the next version from `Cargo.toml` using the selected `patch`, `minor`, or `major` bump;
- updates `Cargo.toml` and `Cargo.lock`;
- promotes hand-written notes from `## Unreleased` in `CHANGELOG.md`, or generates release notes from changes since the previous tag when `Unreleased` is empty;
- writes the new `## vX.Y.Z` changelog section;
- creates or reuses a `release/vX.Y.Z` branch and release pull request;
- runs the Rust test suite, RustSec dependency audit, and Windows Inno Setup + portable ZIP build on the exact release candidate;
- waits for all repository-required checks and merges the release pull request into protected `main`;
- builds the release artifacts again from the exact merged commit;
- generates `SHA256SUMS.txt`;
- creates the version tag and GitHub release using the versioned changelog section as the release notes;
- uploads every installer artifact and publishes the release;
- dispatches the Scoop bucket update workflow; if the optional cross-repo token is unavailable or invalid, the scheduled Excavator in `marcmy/scoop-bucket` picks up the release automatically.

Rolling CalVer builds published from `main` also use `CHANGELOG.md`. Add user-visible changes under `## Unreleased`; the rolling-release job includes only entries added since the previous rolling tag. If a change reaches `main` without a new changelog entry, the job falls back to meaningful first-parent commit subjects instead of publishing a generic rolling-build message.

Choose `minor` or `major` only when intentionally changing that part of the version.

If a run fails after creating the release branch or pull request, rerun the workflow. It reuses the existing release state instead of creating a conflicting branch. If only the publish job fails, rerunning the failed job retries packaging/publication without needing a separate publishing workflow.

## Authentication

The release workflow uses GitHub Actions' repository-scoped `GITHUB_TOKEN` for all operations inside `RazerAutoPollingRate`, including release branches, pull requests, CI dispatch, merging, tags, and release publication. A personal access token is not required for those operations.

`SCOOP_BUCKET_TOKEN`, `GH_PAT`, or `PAT` is only an optional fast-path for immediately dispatching the Excavator in `marcmy/scoop-bucket`. If that token is missing, expired, or lacks Actions access, the release still succeeds and the bucket's scheduled Excavator picks up the new release automatically.
