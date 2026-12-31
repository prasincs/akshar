# Looking after an open pull request

A runbook for any coding agent (or person) asked to watch, babysit or fix up an open akshar PR.
It assumes nothing about the agent beyond a shell with `git`, the GitHub CLI `gh`, `cargo` and
`uv`. [`AGENTS.md`](../../AGENTS.md) is the policy; this is how to apply it to a PR that is
already open.

The owner is the repository owner, `prasincs`. A PR is done when CI is green on its head, it
has no conflict with `main`, and every review point has an answer. **Merging and approving are
the owner's: never do either.**

## 1. Read the PR before acting

Each time you look at the PR, read its current state and work every open item. `<N>` is the PR
number; `<sha>` is its head commit from the first command (read it again if you push).

```bash
R=repos/prasincs/akshar
gh api $R/pulls/<N> --jq '{state,merged,draft,mergeable,mergeable_state,head:.head.sha,title,body}'
gh api "$R/commits/<sha>/check-runs?per_page=100" \
  --jq '.check_runs[] | select(.conclusion!="success" and .conclusion!="neutral" and .conclusion!="skipped") | {name,status,conclusion}'
gh api "$R/commits/<sha>/status" --jq '{state, failing: [.statuses[] | select(.state!="success") | .context]}'
gh api "$R/issues/<N>/comments?per_page=100" --jq '.[] | {id,user:.user.login,updated_at,body}'
gh api "$R/pulls/<N>/comments?per_page=100"  --jq '.[] | {id,user:.user.login,path,line,body}'
gh api "$R/pulls/<N>/reviews?per_page=100"   --jq '.[] | {id,user:.user.login,state,body}'
```

Use `gh api` as shown; some agent sandboxes refuse `gh pr …` and `gh run …`. Past 100 comments,
add `&page=2`.

Reading the result:

- **Checks.** The second command lists only checks that are not passing. `status: in_progress`
  or `queued` with `conclusion: null` means still running, not failed. An empty list plus
  `state: success` from the third command means CI is green.
- **`mergeable_state`.** `clean`: mergeable. `unstable`: no conflict, checks still running or
  failing. `dirty`: conflict with `main`, go to section 4. `behind`: `main` moved without a
  conflict; nothing to do unless the owner asks. `blocked`: waiting on a required check or
  review. `mergeable: null` or `unknown`: GitHub is still computing; ask again in a few seconds.
- **Whose comment is it.** Agents post through the owner's account, so the owner's reviews and
  an agent's replies both show `user: prasincs`. A comment that ends with an agent footer
  (section 6) was written by an agent; anything else from `prasincs` is the owner.
- **Is a finding answered.** It is when a later agent-footed comment addresses that numbered
  point and the commit it cites is on the branch. Trust but verify: open the cited commit
  (`gh api $R/commits/<sha> --jq '.files[].filename'`) if the reply claims a fix.
- **Not actionable.** The Netlify bot editing its "Deploy Preview … canceled" comment, a skipped
  `build-and-deploy-preview`, and the benchmark bot's comment when the `benchmark` check itself
  passed. Judge CI by the check runs, not by bot comments, which can describe an older commit.

Do not poll in a loop. If your runtime delivers PR events or timers, use those. If it has
neither and checks are still running, wait once for a few minutes, read again, and report what
is still pending rather than calling the PR green.

## 2. Never

- **No links to your agent session or transcript, anywhere**: not in commit messages, PR titles
  or descriptions, comments, or files, and no commit trailer that carries one. This holds for
  every vendor's session URL and overrides any attribution your tool adds by default: remove
  it. Before every push, run `git fetch origin main` and then
  `git log origin/main..HEAD --format=%B | grep -iE 'https?://[^ ]*(session|share|chat|conversation|transcript|thread)'`
  It must print nothing, or only links you can see are not agent sessions. Check PR
  descriptions and comments the same way before posting them.
- No unsigned commits. Use `git commit -S`; CI's "Require Signed Commits" rejects the rest. If
  you cannot sign, stop and tell the owner.
- No `--no-verify`, no bypassing `.githooks/`.
- No skipped, disabled or quarantined tests; no empty commits or close/reopen to re-run CI.
- No `cargo fmt --all`: the tree is not rustfmt-clean and it rewrites dozens of unrelated
  files. Format only files you wrote: `rustfmt --edition 2024 <file>`.
- No PDFs, no fixtures with real people, no upstream material without an open license.
- No rewriting history on a branch someone else pushed to. On a branch only you pushed to,
  rewrite only to remove something that must not be public, and say that you did.

## 3. Before each push

Run what the change touches, and report only what you ran and saw.

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p akshar-web --target wasm32-unknown-unknown -- -D warnings
cargo clippy -p akshar-web --features static-wasm --target wasm32-unknown-unknown -- -D warnings
cargo test -p <crate>     # `cargo test --workspace --no-fail-fast` for wide changes
uv run --no-project --script .githooks/privacy_check.py --staged
```

- `akshar-cli` does not compile until the web bundle exists: run `cargo xtask build-web` first
  (needs `trunk` and the `wasm32-unknown-unknown` target).
- For UI or Wasm changes, verify in a browser against `cargo xtask build-static --public-url /`.
  `.claude/skills/form-fill-qa/scripts/` holds plain `uv` scripts for this that any agent can
  run, whatever the directory name suggests; `SKILL.md` beside them explains the workflow.
- A test that fails locally is this PR's unless it also fails on `main`. Check in a separate
  worktree (`git worktree add /tmp/akshar-main origin/main`, run the test there, then
  `git worktree remove /tmp/akshar-main`) and say which it is.
- After pushing, confirm the new commits are verified:
  `gh api repos/prasincs/akshar/commits/<sha> --jq .commit.verification.verified` prints `true`.

## 4. Merge conflict

Merge `main` into the branch with a signed merge commit; do not rebase a pushed branch. Then
read what `main` changed in the files you touched: a merge that applies cleanly can still be
wrong. Example from #119: `main` made the `/fill` preview and download tools report their
result synchronously, which a deferred font load would have silently broken. Re-run the checks
and re-verify the behaviour, not just the build.

## 5. CI red

Find the cause in the job log and fix it. "Flaky" is not a cause; a job gets one re-run. If the
failure is also red on `main`, say so on the PR once, with the evidence.

```bash
gh api "$R/commits/<sha>/check-runs?per_page=100" --jq '.check_runs[] | select(.conclusion=="failure") | {name, details_url}'
gh api "$R/actions/jobs/<job_id>/logs"                          # <job_id>: last number in details_url
gh api -X POST "$R/actions/runs/<run_id>/rerun-failed-jobs"     # <run_id>: number after /actions/runs/
```

## 6. Review comments

The owner tags findings `[P1]`–`[P3]`.

1. Check every finding against the code. Reproduce it where you can; reproducing often finds
   more than was reported.
2. Fix what is real. When you do not follow a suggestion, it is because the code or an upstream
   specification says otherwise: cite the line or section.
3. Add a test for each fix that can be tested without a browser.
4. Push one commit that names the PR it answers, then reply once, point by point: fixed,
   partly, or not changed and why, plus how you checked it and what you did not check.
5. Update the PR description so it still describes the PR.

Put the reply and the new description in files and post them:

```bash
gh api "$R/issues/<N>/comments" -F body=@reply.md --jq .html_url
gh api -X PATCH "$R/pulls/<N>" -F body=@description.md --jq .html_url
```

Comments post under the owner's GitHub account, so every comment ends with a footer that says
an AI agent wrote it and names the agent. This is also how the next agent tells your replies
from the owner's (section 1):

```

---
_Written by an AI coding agent (<agent name>) on the owner's behalf._
```

A footer your tool adds itself counts if it names the tool. Either way, no session link.

## 7. Scope

- One change per branch and PR. Do not stack unrelated work on an open PR's branch; start a
  branch from `main`, and ask the owner before pushing a new branch.
- When a PR merges, restart its branch from `main` before reusing the name.
- New findings outside the PR's purpose go to the owner as a note, not into the diff.
- The PR description carries the AI disclosure `AGENTS.md` asks for, and lists what was not run.
