# Landing pull requests

The Land gate decides on GitHub's servers whether a PR can go in, and the PR's agent merges it by hand once the gate
is green. Auto-merge stays off for this repository (owner's decision, 2026-12-04, #6510). Nobody runs a merge queue on
a Mac, keeps a hold list, or polls GitHub to see whether a PR can go in. The original design is in #5613.

## How a PR lands

1. Open the PR (it closes an issue, as always). Once it's truly done (CI green, threads resolved, its review round and
   any real-input check finished, no owner decision pending), run `scripts/agent/land <pr>`. It adds the `land`
   label, the author's opt-in to the merge queue, then tries GitHub's auto-merge with a squash (two GraphQL calls).
   Here auto-merge is off, so it says the repository merges by hand and queues nothing. It never merges on the spot.
   Once `scripts/agent/land --watch <pr>` or `--status` says "it's green: merge it by hand", merge it with
   `gh pr merge <pr> --squash`.
2. The **Land gate** check (`.github/workflows/land.yml`, `.github/land/gate.cjs`) is green only when all of these hold:
   - the latest run of every other check and status on the head passed or was skipped, and none is running;
   - `Conventions` ran on the head (it runs on every PR, so its run proves the PR's workflows started);
   - only the newest run of each workflow counts, and every workflow run on the head has finished. A run that never
     started fails the gate and names its run ID: look there for a workflow file error or an Actions policy that
     blocks its event;
   - it closes an issue in this repository; one in another repository doesn't count. The gate reads GitHub's
     closing references each time it runs, so editing the description re-checks it. For a PR stacked on another
     branch, where GitHub links none, it reads up to 100 `Closes`, `Fixes` or `Resolves` references from the
     description and counts those that name an issue here. Dependabot's PRs are exempt;
   - the gate could read the head's PRs. When a read fails, the head goes pending and the run fails, so an earlier
     green never stands in for it; the next event or the 15-minute sweep reads it again. The PR board shows a head
     green only once the gate wrote success on it;
   - Vouch labelled the author `vouch:trusted`;
   - Greptile's `Greptile Review` check passed on the head (or the PR has `greptile-waived`);
   - the PR carries `land`, has no `hold` label and isn't a draft;
   - its author isn't unvouched or denounced. An unvouched author's PR lands only by a maintainer's hand, even after
     `run-ci`.
   - When several open PRs share a head, they share the strictest verdict.
3. Nothing merges by itself: auto-merge and the "land on green" ruleset are off. Once the gate is green, the PR's agent
   merges it with `gh pr merge <pr> --squash`.
4. `scripts/agent/land --watch <pr> --deadline 3600`, run with `run_in_background`, reads the PR board and exits:
   - 0 when the PR landed;
   - 3 when it needs you, printing why (it's green and waits for your hand merge, a failed check, a workflow that
     didn't start, no closing issue, a conflict, an open thread, a base that isn't `main`);
   - 4 when it was closed without landing;
   - 124 at the deadline.

   It costs no API quota until the PR leaves the board.

## The events these workflows need

Land, CLA, Vouch and Stale run on `pull_request_target`, which GitHub blocks by default in public repositories
since 2026-12-02. They need it allowed in the repository's Actions policy (Settings, Actions, Policies). The event
is dangerous only when a workflow runs the pull request's code with the repository's token. None of ours does:
each checks out the default branch and reads the PR through the API. `.github/land/gate.test.cjs` fails CI when a
workflow on this or another privileged event checks out anything but the default branch, sets
`allow-unsafe-pr-checkout`, uses an action that isn't on its reviewed pin, runs a shell step that wasn't reviewed,
or calls a script other than its reviewed entry point.

## Opt-in, holds and waivers

- `land`: the author's opt-in. Without it the Land gate fails and the shepherd leaves the PR alone (no stall note,
  no JSON merge, no flake re-run). `scripts/agent/land <pr>` adds it.
- `hold`: overrides `land`. The Land gate fails while it's on. Take it off and the PR lands as soon as it's green.
- `greptile-waived`: land without a passing Greptile review of the head. Use it only when Greptile skipped, failed to
  run or is down.
- A draft never lands. Mark it ready for review.

## The PR shepherd

`.github/workflows/pr-shepherd.yml` runs every 5 minutes on the Actions token, from the default branch. GitHub drops
scheduled runs on this repository (in one 48-hour stretch it ran twice, and the board went 1,167 minutes stale, #6553),
so Land nudges it. On each `pull_request_target` event, Land's `nudge` job fetches `pr-board` anonymously with `git`
and reads `board.json`'s `generatedAt`, the time `scripts/agent/land` measures. When the board is over 5 minutes old
(or unreadable, or dated more than 5 minutes ahead) and no shepherd run started in the last 5 minutes, it dispatches
the shepherd (`.github/land/nudge.cjs`). The job holds only `actions: write` and `contents: read`, checks out only the
default branch and reads no pull request data. It nudges only the shepherd: the Land sweep stays a best-effort
schedule, since the gate already re-runs on pull request, workflow run and check run events. The nudge needs pull
request activity, so during a quiet stretch with no PR events the board can still age until the schedule fires.

- **Landed bases.** A PR whose base branch already landed in `main` is retargeted to `main`.
- **Known flakes.** A failed run is re-run once when every failed job's log matches an entry in
  `.github/land/flaky.json`. An entry names the issue that tracks the flake, its workflow and job, a pattern, and an
  `expires` date at most 14 days after `added`. A flake is a bug: the entry buys time to fix it, not a way around it.

  ```json
  [{ "issue": 5384, "workflow": "GPUI", "job": "GPUI crates", "pattern": "FSEvents watcher timed out",
     "added": "2026-11-30", "expires": "2026-12-14" }]
  ```
- **JSON-only conflicts.** A trusted, same-repository branch whose only conflicts are in
  `crates/ardia-ui/src/settings/whats_sent.json` or `apps/browser/src/boundaries.json` gets `main` merged in by `.github/land/json-merge.cjs`. That three-way merge
  takes keys and list items both sides added, and stops on a key both sides changed. The push uses the ardia-agents
  App token so CI runs on it, and leaves a note: pull before your next push (`git pull --no-rebase`).
- **Stalled PRs.** A team PR that has been quiet for 30 minutes and isn't landing gets the `stalled` label and one
  note naming every reason. Both go away once nothing holds it.
- **The PR board.** It writes `board.json` to the `pr-board` branch: each PR updated in the last 3 days, with its
  head, Land gate verdict and reasons, open threads, conflicts, auto-merge and stalled reasons.
  `scripts/agent/land --board` lists what's stuck. Run the workflow with `dry_run` to see what it would do.

## API budget

The gate and the shepherd run on the repository's Actions token, not the owner's (`.agents/guides/ci-api-budget.md`). Agents
read the board with `git fetch`, which counts against no API limit. `scripts/agent/gh-app-token` gives agents the
ardia-agents App's own token once the owner has created the App (#5613), so they stop sharing the owner's 5,000 calls
an hour.

## Migration

Auto-merge stays off (#6510), so the Land gate, the stalled notes and the board only report: they block nothing,
and agents merge a green PR by hand. If the owner ever turns on auto-merge and the "land on green" ruleset (#5613):

- delete the local merge-queue and stalled-PR scripts;
- replace hold lists with the `hold` label;
- agents use `scripts/agent/land` instead of `gh pr merge` or a merge loop.
