//! Generate exact, categorized release notes for `akshar` from git history and merged PRs.
//!
//! Adapted from `anchorageoss/visualsign-parser` (`src/tools/release-notes`, Apache-2.0).
//! Everything comes from git (tags, first-parent commits, changed files, co-author trailers)
//! and public PR metadata via `gh` (with an optional `--no-gh` offline git-only mode).

pub mod entries;
pub mod render;
pub mod sources;
