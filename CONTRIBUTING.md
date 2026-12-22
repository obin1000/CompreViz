# Contributing

Every change goes from an issue, through a pull request, to a release.

1. **Issue.** Describe the problem or the idea, and when it is done. Small
   mistakes, such as typos, can go straight to a pull request.
2. **Branch.** Start from `main`, with a name that says what it is about, such
   as `format/lz4` or `fix/empty-files`.
3. **Pull request.** Keep it to one issue, and start the description with
   `Closes #12` so that merging closes the issue.
4. **Tests.** Run these before pushing. GitHub runs them again on Windows,
   Linux and macOS:

       cargo fmt --check
       cargo clippy --workspace --all-targets -- -D warnings
       cargo test --workspace

5. **Approval.** The maintainer approves every pull request before it is
   merged. All checks have to pass first.
6. **Release.** Merging does not publish anything. A release does, and has an
   issue and a pull request of its own that raises the version.

## What a change needs

- New behaviour comes with a test, and a fixed bug with a test that failed
  before.
- A new format is compared with an independent decoder, on valid and on randomly
  damaged files. See `crates/core/tests/structure.rs`.
- Commit messages say what changes, and why if that is not obvious.

## Versions

Versions follow [Semantic Versioning](https://semver.org). Before 1.0, new
features raise the second number and fixes the third.
